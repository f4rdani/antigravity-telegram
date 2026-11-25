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
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};
use tokio::sync::{Mutex, mpsc};
use tokio::time::Instant;

#[derive(Debug, Clone, Default)]
pub struct SessionMeta {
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
        self.config_options = opts;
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

pub type QueuedPromptMap = Arc<Mutex<HashMap<(i64, i64), VecDeque<QueuedPrompt>>>>;
pub type IngressBatchMap = Arc<Mutex<HashMap<(i64, i64, i64), PendingIngressBatch>>>;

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
        }
    }

    pub async fn mark_media_sent(&self, chat_id: i64, thread_key: i64) {
        self.media_sent_turns
            .lock()
            .await
            .insert((chat_id, thread_key));
    }

    pub async fn take_media_sent(&self, chat_id: i64, thread_key: i64) -> bool {
        self.media_sent_turns
            .lock()
            .await
            .remove(&(chat_id, thread_key))
    }

    pub async fn set_bot_username(&self, username: Option<String>) {
        *self.bot_username.lock().await = username;
    }

    pub async fn set_ipc_bridge(&self, cfg: crate::ipc::IpcBridgeConfig) {
        *self.ipc_bridge.lock().await = Some(cfg);
    }
}
