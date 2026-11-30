use crate::acp::auth::LoginSession;
use crate::acp::client::AcpClient;
use crate::acp::protocol::{ConfigOption, ContentBlock, SessionUpdate, SlashCommandInfo};
use crate::app::ephemeral::EphemeralCleaner;
use crate::app::permissions::PermissionBroker;
use crate::config::AppConfig;
use crate::markdown::CapturedTable;
use crate::security::{AccessGuard, SecretRedactor};
use crate::storage::Storage;
use crate::telegram::types::Message;
use lru::LruCache;
use std::collections::{HashMap, HashSet, VecDeque};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use tokio::sync::{Mutex, Notify, mpsc};
use tokio::time::Instant;

#[derive(Debug, Clone, Default)]
pub struct SessionMeta {
    pub acp_gen: u64,
    pub model_id: String,
    pub model_label: String,
    pub effort: String,
    pub effort_label: String,
    pub title: String,
    pub mode_id: String,
    pub config_options: Vec<ConfigOption>,
    pub context_used: u64,
    pub context_size: u64,
    pub available_commands: Vec<SlashCommandInfo>,
}

impl SessionMeta {
    pub fn apply_config_options(&mut self, opts: Vec<ConfigOption>) {
        for o in &opts {
            match o.id.as_str() {
                "model" => {
                    self.model_id = o.current_value.clone();
                    self.model_label = o
                        .options
                        .iter()
                        .find(|c| c.value == o.current_value)
                        .map(|c| c.name.clone())
                        .unwrap_or_else(|| o.current_value.clone());
                }
                "thought_level" => {
                    self.effort = o.current_value.clone();
                    self.effort_label = o
                        .options
                        .iter()
                        .find(|c| c.value == o.current_value)
                        .map(|c| c.name.clone())
                        .unwrap_or_else(|| o.current_value.clone());
                }
                "mode" => {
                    self.mode_id = o.current_value.clone();
                }
                _ => {}
            }
        }
        if self.config_options.is_empty() {
            self.config_options = opts;
        } else {
            for new_opt in opts {
                if let Some(prev) = self.config_options.iter_mut().find(|o| o.id == new_opt.id) {
                    let keep_prev_choices = new_opt.options.len() <= 1 && prev.options.len() > 1;
                    if keep_prev_choices {
                        prev.current_value = new_opt.current_value;
                    } else {
                        *prev = new_opt;
                    }
                } else {
                    self.config_options.push(new_opt);
                }
            }
        }
    }

    pub fn display_model(&self) -> &str {
        if !self.model_label.is_empty() {
            &self.model_label
        } else if !self.model_id.is_empty() {
            &self.model_id
        } else {
            "default"
        }
    }

    pub fn display_effort(&self) -> Option<&str> {
        let raw = self.effort.trim();
        if !raw.is_empty() {
            Some(raw)
        } else {
            let lbl = self.effort_label.trim();
            if lbl.is_empty() { None } else { Some(lbl) }
        }
    }

    pub fn display_model_with_effort(&self) -> String {
        let model = self.display_model();
        if let Some(eff) = self.display_effort()
            && !model_already_contains_effort(model, eff)
        {
            return format!("{model} {eff}");
        }
        model.to_owned()
    }

    pub fn display_mode(&self) -> &str {
        if !self.mode_id.is_empty() {
            &self.mode_id
        } else {
            "default"
        }
    }
}

pub fn model_already_contains_effort(model: &str, effort: &str) -> bool {
    let eff = effort.trim();
    if eff.is_empty() {
        return false;
    }
    model
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '(' | ')' | '/'))
        .any(|tok| tok.eq_ignore_ascii_case(eff))
}

#[derive(Debug, Clone)]
pub struct ActiveTurnEntry {
    pub turn_id: u64,
    pub session_id: String,
    pub placeholder_msg_id: Option<i64>,
    pub draft_id: Option<i64>,
    pub event_tx: mpsc::UnboundedSender<SessionUpdate>,
    pub cancel_requested: Arc<AtomicBool>,
}

#[derive(Debug, Clone)]
pub struct QueuedPrompt {
    pub message_id: i64,
    pub reply_to: Option<i64>,
    pub thread_id: Option<i64>,
    pub blocks: Vec<ContentBlock>,
    pub plain_text: String,
}

pub struct AwaitingAuth {
    pub login_session: LoginSession,
    pub started_at: Instant,
}

#[derive(Debug, Clone)]
pub struct AwaitingRename {
    pub target_thread_id: i64,
    pub prompt_msg_id: i64,
    pub trigger_msg_id: Option<i64>,
    pub started_at: Instant,
}

pub struct PendingIngressBatch {
    pub messages: Vec<Message>,
    pub seq: u64,
}

#[derive(Debug, Clone, Default)]
pub struct WebhookRuntimeStatus {
    pub mode: String,
    pub listening: bool,
    pub pending_update_count: Option<i64>,
    pub last_error: Option<String>,
    pub last_checked_epoch: Option<i64>,
}

impl WebhookRuntimeStatus {
    pub fn format_summary(&self) -> String {
        let mode = if self.mode.is_empty() {
            "polling"
        } else {
            self.mode.as_str()
        };
        if mode == "polling" {
            return if self.listening {
                "polling \u{2705}".to_owned()
            } else {
                "polling".to_owned()
            };
        }
        let icon = if self.listening && self.last_error.is_none() {
            "\u{2705}"
        } else if self.listening {
            "\u{26a0}\u{fe0f}"
        } else {
            "\u{23f3}"
        };
        let pending = self
            .pending_update_count
            .map(|c| format!("pending {c}"))
            .unwrap_or_else(|| "pending -".to_owned());
        match &self.last_error {
            Some(err) => {
                let short: String = err.chars().take(60).collect();
                format!("webhook {icon} \u{00b7} {pending} \u{00b7} err: {short}")
            }
            None => format!("webhook {icon} \u{00b7} {pending} \u{00b7} last err -"),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LeaseStatusSnapshot {
    pub enabled: bool,
    pub phase: String,
    pub held_since_epoch: Option<i64>,
    pub reason: Option<String>,
    pub last_error: Option<String>,
    pub max_run_remaining_mins: Option<i64>,
}

impl LeaseStatusSnapshot {
    pub fn format_summary(&self) -> String {
        if !self.enabled {
            return match &self.last_error {
                Some(e) => format!("disabled ({e})"),
                None => "disabled".to_owned(),
            };
        }
        let mut out = match self.phase.as_str() {
            "held" => {
                let mins = self
                    .held_since_epoch
                    .map(|ts| ((chrono::Utc::now().timestamp() - ts).max(0)) / 60)
                    .unwrap_or(0);
                let reason = self.reason.as_deref().unwrap_or("active");
                format!("held {mins}m ({reason})")
            }
            "grace" => "grace (releasing soon)".to_owned(),
            "cap_reached" => "cap reached (released)".to_owned(),
            _ => "idle (released)".to_owned(),
        };
        if let Some(rem) = self.max_run_remaining_mins {
            out.push_str(&format!(" \u{00b7} ~{rem}m run left"));
        }
        if let Some(err) = &self.last_error {
            let short: String = err.chars().take(48).collect();
            out.push_str(&format!(" \u{00b7} err: {short}"));
        }
        out
    }
}

pub struct BridgeJobGuard {
    counter: Arc<AtomicUsize>,
}

impl BridgeJobGuard {
    pub fn acquire<T>(state: &EngineState<T>) -> Self {
        let counter = Arc::clone(&state.active_bridge_jobs);
        counter.fetch_add(1, Ordering::SeqCst);
        Self { counter }
    }
}

impl Drop for BridgeJobGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

pub type QueuedPromptMap = Arc<Mutex<HashMap<(i64, i64), VecDeque<QueuedPrompt>>>>;
pub type IngressBatchMap = Arc<Mutex<HashMap<(i64, i64, i64), PendingIngressBatch>>>;
pub type SessionInitLockMap = Arc<Mutex<HashMap<(i64, i64), Arc<Mutex<()>>>>>;

pub struct EngineState<T> {
    pub config: AppConfig,
    pub tg: Arc<T>,
    pub acp: Arc<AcpClient>,
    pub storage: Storage,
    pub guard: AccessGuard,
    pub redactor: Arc<SecretRedactor>,
    pub permissions: Arc<PermissionBroker>,
    pub ephemeral: Arc<EphemeralCleaner>,
    pub table_cache: Arc<Mutex<LruCache<String, CapturedTable>>>,
    pub sessions: Arc<Mutex<HashMap<String, SessionMeta>>>,
    pub binding_sessions: Arc<Mutex<HashMap<(i64, i64), String>>>,
    pub active_turns: Arc<Mutex<HashMap<(i64, i64), ActiveTurnEntry>>>,
    pub active_workers: Arc<Mutex<HashSet<(i64, i64)>>>,
    pub queued_prompts: QueuedPromptMap,
    pub awaiting_auth: Arc<Mutex<HashMap<(i64, i64), AwaitingAuth>>>,
    pub awaiting_rename: Arc<Mutex<HashMap<(i64, i64), AwaitingRename>>>,
    pub pending_batches: IngressBatchMap,
    pub next_turn_id: AtomicU64,
    pub synced_commands: Arc<Mutex<Vec<String>>>,
    pub known_agy_commands: Arc<Mutex<Vec<SlashCommandInfo>>>,
    pub bot_username: Arc<Mutex<Option<String>>>,
    pub ipc_bridge: Arc<Mutex<Option<crate::ipc::IpcBridgeConfig>>>,
    pub media_sent_turns: Arc<Mutex<HashSet<(i64, i64)>>>,
    pub last_acp_event_at: Mutex<Option<Instant>>,
    pub active_bridge_jobs: Arc<AtomicUsize>,
    pub webhook_status: Mutex<WebhookRuntimeStatus>,
    pub lease_status: Mutex<LeaseStatusSnapshot>,
    pub config_dir: Mutex<Option<PathBuf>>,
    pub turn_done_notify: Arc<Notify>,
    pub session_init_locks: SessionInitLockMap,
}

impl<T> EngineState<T> {
    pub fn new(
        config: AppConfig,
        tg: Arc<T>,
        acp: Arc<AcpClient>,
        storage: Storage,
        guard: AccessGuard,
        redactor: Arc<SecretRedactor>,
    ) -> Self {
        Self {
            config,
            tg,
            acp,
            storage,
            guard,
            redactor,
            permissions: Arc::new(PermissionBroker::new()),
            ephemeral: Arc::new(EphemeralCleaner::new()),
            table_cache: Arc::new(Mutex::new(LruCache::new(NonZeroUsize::new(64).unwrap()))),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            binding_sessions: Arc::new(Mutex::new(HashMap::new())),
            active_turns: Arc::new(Mutex::new(HashMap::new())),
            active_workers: Arc::new(Mutex::new(HashSet::new())),
            queued_prompts: Arc::new(Mutex::new(HashMap::new())),
            awaiting_auth: Arc::new(Mutex::new(HashMap::new())),
            awaiting_rename: Arc::new(Mutex::new(HashMap::new())),
            pending_batches: Arc::new(Mutex::new(HashMap::new())),
            next_turn_id: AtomicU64::new(1),
            synced_commands: Arc::new(Mutex::new(Vec::new())),
            known_agy_commands: Arc::new(Mutex::new(Vec::new())),
            bot_username: Arc::new(Mutex::new(None)),
            ipc_bridge: Arc::new(Mutex::new(None)),
            media_sent_turns: Arc::new(Mutex::new(HashSet::new())),
            last_acp_event_at: Mutex::new(None),
            active_bridge_jobs: Arc::new(AtomicUsize::new(0)),
            webhook_status: Mutex::new(WebhookRuntimeStatus::default()),
            lease_status: Mutex::new(LeaseStatusSnapshot::default()),
            config_dir: Mutex::new(None),
            turn_done_notify: Arc::new(Notify::new()),
            session_init_locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn set_config_dir(&self, dir: PathBuf) {
        *self.config_dir.lock().await = Some(dir);
    }

    pub async fn mark_media_sent(&self, chat_id: i64, thread_key: i64) {
        self.media_sent_turns
            .lock()
            .await
            .insert((chat_id, thread_key));
    }

    pub async fn has_media_sent(&self, chat_id: i64, thread_key: i64) -> bool {
        self.media_sent_turns
            .lock()
            .await
            .contains(&(chat_id, thread_key))
    }

    pub async fn take_media_sent(&self, chat_id: i64, thread_key: i64) -> bool {
        self.media_sent_turns
            .lock()
            .await
            .remove(&(chat_id, thread_key))
    }

    pub async fn topic_session_lock(&self, chat_id: i64, thread_key: i64) -> Arc<Mutex<()>> {
        let mut guard = self.session_init_locks.lock().await;
        Arc::clone(
            guard
                .entry((chat_id, thread_key))
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    pub async fn invalidate_sessions_for_gen(&self, max_gen: u64) {
        let stale_ids: HashSet<String> = {
            let mut guard = self.sessions.lock().await;
            let to_remove: HashSet<String> = guard
                .iter()
                .filter(|(_, m)| m.acp_gen <= max_gen)
                .map(|(k, _)| k.clone())
                .collect();
            for sid in &to_remove {
                guard.remove(sid);
            }
            to_remove
        };
        if !stale_ids.is_empty() {
            let mut bmap = self.binding_sessions.lock().await;
            bmap.retain(|_, sid| !stale_ids.contains(sid));
        }
    }

    pub async fn evict_session(&self, sid: &str) {
        self.sessions.lock().await.remove(sid);
        self.binding_sessions
            .lock()
            .await
            .retain(|_, v| v.as_str() != sid);
    }

    pub async fn set_bot_username(&self, username: Option<String>) {
        *self.bot_username.lock().await = username;
    }

    pub async fn set_ipc_bridge(&self, cfg: crate::ipc::IpcBridgeConfig) {
        *self.ipc_bridge.lock().await = Some(cfg);
    }

    pub async fn record_acp_activity(&self) {
        *self.last_acp_event_at.lock().await = Some(Instant::now());
    }
}
