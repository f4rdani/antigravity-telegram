use crate::acp::client::AcpClient;
use crate::acp::protocol::{PermissionOption, PermissionOutcome, RequestPermissionParams};
use crate::markdown::escape_html;
use crate::markdown::rich::normalize_html_to_rich_html;
use crate::storage::Storage;
use crate::telegram::api::TelegramApi;
use crate::telegram::types::{
    EditRichMessageParams, InlineKeyboardButton, InlineKeyboardMarkup, InputRichMessage,
    SendRichMessageParams,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Mutex;
use tokio::time::Duration;

#[derive(Debug, Clone)]
struct PendingPermission {
    acp_gen: u64,
    rpc_id: Value,
    session_id: String,
    chat_id: i64,
    message_id: i64,
    options: Vec<PermissionOption>,
}

pub struct PermissionBroker {
    next_token: AtomicU64,
    pending: Arc<Mutex<HashMap<String, PendingPermission>>>,
    prompted_sessions: Arc<Mutex<HashSet<String>>>,
}

impl PermissionBroker {
    pub fn new() -> Self {
        Self {
            next_token: AtomicU64::new(1),
            pending: Arc::new(Mutex::new(HashMap::new())),
            prompted_sessions: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub async fn has_pending_for_session(&self, session_id: &str) -> bool {
        self.pending
            .lock()
            .await
            .values()
            .any(|p| p.session_id == session_id)
    }

    pub async fn has_had_prompt(&self, session_id: &str) -> bool {
        self.prompted_sessions.lock().await.contains(session_id)
    }

    pub async fn take_had_prompt(&self, session_id: &str) -> bool {
        self.prompted_sessions.lock().await.remove(session_id)
    }

    pub async fn pending_count(&self) -> usize {
        self.pending.lock().await.len()
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn present_request(
        self: &Arc<Self>,
        tg: Arc<dyn TelegramApi>,
        acp: Arc<AcpClient>,
        acp_gen: u64,
        rpc_id: Value,
        params: RequestPermissionParams,
        chat_id: i64,
        thread_id: Option<i64>,
        timeout_secs: u64,
    ) {
        let token = format!("p{}", self.next_token.fetch_add(1, Ordering::SeqCst));
        let title = if params.tool_call.title.is_empty() {
            params.tool_call.kind.clone()
        } else {
            params.tool_call.title.clone()
        };
        let input_preview = params
            .tool_call
            .raw_input
            .as_ref()
            .and_then(|v| serde_json::to_string_pretty(v).ok())
            .unwrap_or_default();
        let clipped: String = input_preview.chars().take(700).collect();
        let body = if clipped.is_empty() {
            format!(
                "🔐 <b>Permission Required</b>\n<b>Action:</b> {}",
                escape_html(&title)
            )
        } else {
            format!(
                "🔐 <b>Permission Required</b>\n<b>Action:</b> {}\n<pre>{}</pre>",
                escape_html(&title),
                escape_html(&clipped)
            )
        };

        let mut rows = Vec::new();
        let mut cur_row = Vec::new();
        for opt in &params.options {
            let icon = if opt.kind.contains("reject") || opt.kind.contains("deny") {
                "❌"
            } else if opt.kind.contains("always") {
                "⚡"
            } else {
                "✅"
            };
            cur_row.push(InlineKeyboardButton::callback(
                format!("{icon} {}", opt.name),
                format!("cb:perm:{token}:{}", opt.option_id),
            ));
            if cur_row.len() == 2 {
                rows.push(std::mem::take(&mut cur_row));
            }
        }
        if !cur_row.is_empty() {
            rows.push(cur_row);
        }
        if rows.is_empty() {
            rows.push(vec![
                InlineKeyboardButton::callback("✅ Allow", format!("cb:perm:{token}:allow")),
                InlineKeyboardButton::callback("❌ Deny", format!("cb:perm:{token}:deny")),
            ]);
        }

        let sent = tg
            .send_rich_message(SendRichMessageParams {
                chat_id,
                message_thread_id: thread_id,
                reply_parameters: None,
                rich_message: InputRichMessage::from_html(normalize_html_to_rich_html(&body)),
                reply_markup: Some(InlineKeyboardMarkup {
                    inline_keyboard: rows,
                }),
            })
            .await;

        let Ok(msg) = sent else {
            let _ = acp
                .respond_permission_for_gen(acp_gen, rpc_id, PermissionOutcome::Cancelled)
                .await;
            return;
        };

        self.prompted_sessions
            .lock()
            .await
            .insert(params.session_id.clone());
        self.pending.lock().await.insert(
            token.clone(),
            PendingPermission {
                acp_gen,
                rpc_id,
                session_id: params.session_id,
                chat_id,
                message_id: msg.message_id,
                options: params.options,
            },
        );

        let broker = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(timeout_secs.max(30))).await;
            let expired = broker.pending.lock().await.remove(&token);
            if let Some(item) = expired {
                let _ = acp
                    .respond_permission_for_gen(
                        item.acp_gen,
                        item.rpc_id,
                        PermissionOutcome::Cancelled,
                    )
                    .await;
                cleanup_permission_message(
                    tg.as_ref(),
                    item.chat_id,
                    item.message_id,
                    "⏱ <b>Permission request timed out (cancelled).</b>".to_owned(),
                )
                .await;
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn handle_callback(
        &self,
        tg: &dyn TelegramApi,
        acp: &AcpClient,
        storage: &Storage,
        token: &str,
        option_id: &str,
        user_id: i64,
    ) -> Result<&'static str, crate::error::AppError> {
        let entry = self.pending.lock().await.remove(token);
        let Some(item) = entry else {
            return Ok("Permission request expired or already handled.");
        };

        if item.acp_gen != acp.generation() {
            cleanup_permission_message(
                tg,
                item.chat_id,
                item.message_id,
                "⏹ <b>Permission expired (ACP restarted).</b>".to_owned(),
            )
            .await;
            return Ok("Permission expired (ACP restarted).");
        }

        let chosen_label = item
            .options
            .iter()
            .find(|o| o.option_id == option_id)
            .map(|o| o.name.clone())
            .unwrap_or_else(|| option_id.to_owned());

        let outcome = if option_id == "cancel" {
            PermissionOutcome::Cancelled
        } else {
            PermissionOutcome::Selected {
                option_id: option_id.to_owned(),
            }
        };
        acp.respond_permission_for_gen(item.acp_gen, item.rpc_id, outcome)
            .await?;
        let _ = storage.record_audit(
            user_id,
            item.chat_id,
            "permission_decision",
            &format!(
                "session={} option={} ({})",
                item.session_id, option_id, chosen_label
            ),
        );

        cleanup_permission_message(
            tg,
            item.chat_id,
            item.message_id,
            format!(
                "🔐 <b>Permission Decision:</b> {}",
                escape_html(&chosen_label)
            ),
        )
        .await;

        Ok("Decision recorded.")
    }

    pub async fn cancel_for_session(
        &self,
        tg: &dyn TelegramApi,
        acp: &AcpClient,
        session_id: &str,
    ) {
        let keys: Vec<String> = {
            let guard = self.pending.lock().await;
            guard
                .iter()
                .filter(|(_, v)| v.session_id == session_id)
                .map(|(k, _)| k.clone())
                .collect()
        };
        for key in keys {
            if let Some(item) = self.pending.lock().await.remove(&key) {
                let _ = acp
                    .respond_permission_for_gen(
                        item.acp_gen,
                        item.rpc_id,
                        PermissionOutcome::Cancelled,
                    )
                    .await;
                cleanup_permission_message(
                    tg,
                    item.chat_id,
                    item.message_id,
                    "⏹ <b>Permission cancelled (turn stopped).</b>".to_owned(),
                )
                .await;
            }
        }
    }

    pub async fn cancel_for_generation(&self, tg: &dyn TelegramApi, max_gen: u64) {
        let keys: Vec<String> = {
            let guard = self.pending.lock().await;
            guard
                .iter()
                .filter(|(_, v)| v.acp_gen <= max_gen)
                .map(|(k, _)| k.clone())
                .collect()
        };
        for key in keys {
            if let Some(item) = self.pending.lock().await.remove(&key) {
                cleanup_permission_message(
                    tg,
                    item.chat_id,
                    item.message_id,
                    "⏹ <b>Permission cancelled (ACP restarted).</b>".to_owned(),
                )
                .await;
            }
        }
    }

    pub async fn approve_for_session(
        &self,
        tg: &dyn TelegramApi,
        acp: &AcpClient,
        storage: &Storage,
        session_id: &str,
        user_id: i64,
    ) {
        let cur_gen = acp.generation();
        let keys: Vec<String> = {
            let guard = self.pending.lock().await;
            guard
                .iter()
                .filter(|(_, v)| v.session_id == session_id && v.acp_gen == cur_gen)
                .map(|(k, _)| k.clone())
                .collect()
        };
        for key in keys {
            if let Some(item) = self.pending.lock().await.remove(&key) {
                let option_id = item
                    .options
                    .iter()
                    .find(|o| {
                        let k = o.kind.to_ascii_lowercase();
                        !k.contains("reject") && !k.contains("deny")
                    })
                    .map(|o| o.option_id.clone())
                    .unwrap_or_else(|| "allow".to_owned());
                if acp
                    .respond_permission_for_gen(
                        item.acp_gen,
                        item.rpc_id,
                        PermissionOutcome::Selected {
                            option_id: option_id.clone(),
                        },
                    )
                    .await
                    .is_ok()
                {
                    let _ = storage.record_audit(
                        user_id,
                        item.chat_id,
                        "auto_approved_full_policy",
                        &format!("session={} option={}", item.session_id, option_id),
                    );
                    cleanup_permission_message(
                        tg,
                        item.chat_id,
                        item.message_id,
                        "⚡ <b>Auto-approved (Full policy enabled).</b>".to_owned(),
                    )
                    .await;
                }
            }
        }
    }
}

async fn cleanup_permission_message(
    tg: &dyn TelegramApi,
    chat_id: i64,
    message_id: i64,
    fallback_html: String,
) {
    if tg.delete_message(chat_id, message_id).await.is_err() {
        let _ = tg
            .edit_rich_message(EditRichMessageParams {
                chat_id,
                message_id,
                rich_message: InputRichMessage::from_html(normalize_html_to_rich_html(
                    &fallback_html,
                )),
                reply_markup: None,
            })
            .await;
    }
}

impl Default for PermissionBroker {
    fn default() -> Self {
        Self::new()
    }
}
