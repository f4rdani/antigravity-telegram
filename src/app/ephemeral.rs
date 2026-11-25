use crate::app::auth_flow::{load_binding, send_html_raw};
use crate::app::state::EngineState;
use crate::error::AppError;
use crate::storage::{BindingRecord, Storage};
use crate::telegram::api::TelegramApi;
use crate::telegram::types::{InlineKeyboardButton, InlineKeyboardMarkup, Message};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::{Duration, sleep};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EphemeralKind {
    Confirmation,
    ReadOnlyCard,
    Picker,
}

pub fn resolve_ephemeral_ttl(base_secs: u64, kind: EphemeralKind) -> Option<u64> {
    if base_secs == 0 {
        return None;
    }
    match kind {
        EphemeralKind::Confirmation | EphemeralKind::ReadOnlyCard => Some(base_secs),
        EphemeralKind::Picker => Some(base_secs.max(60)),
    }
}

struct EphemeralEntry {
    thread_key: i64,
    user_msg_id: Option<i64>,
    nonce: u64,
    handle: JoinHandle<()>,
}

#[derive(Default)]
pub struct EphemeralCleaner {
    entries: Arc<Mutex<HashMap<(i64, i64), EphemeralEntry>>>,
    next_nonce: AtomicU64,
}

impl EphemeralCleaner {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn schedule<T: TelegramApi + 'static>(
        &self,
        tg: Arc<T>,
        storage: Storage,
        chat_id: i64,
        thread_key: i64,
        bot_msg_id: i64,
        user_msg_id: Option<i64>,
        ttl_secs: u64,
    ) {
        if ttl_secs == 0 || bot_msg_id <= 0 {
            return;
        }
        let nonce = self.next_nonce.fetch_add(1, Ordering::Relaxed) + 1;
        let entries = Arc::clone(&self.entries);
        let entries_task = Arc::clone(&entries);
        let handle = tokio::spawn(async move {
            sleep(Duration::from_secs(ttl_secs)).await;
            let should_delete = {
                let mut guard = entries_task.lock().await;
                match guard.get(&(chat_id, bot_msg_id)) {
                    Some(cur) if cur.nonce == nonce => {
                        guard.remove(&(chat_id, bot_msg_id));
                        true
                    }
                    _ => false,
                }
            };
            if !should_delete {
                return;
            }
            let mut ids = vec![bot_msg_id];
            if let Some(uid) = user_msg_id
                && uid > 0
                && uid != thread_key
            {
                ids.push(uid);
            }
            delete_ids_resilient(tg.as_ref(), chat_id, &ids).await;
            let _ = storage.remove_topic_messages(chat_id, thread_key, &ids);
        });
        let prev = self.entries.lock().await.insert(
            (chat_id, bot_msg_id),
            EphemeralEntry {
                thread_key,
                user_msg_id,
                nonce,
                handle,
            },
        );
        if let Some(old) = prev {
            old.handle.abort();
        }
    }

    pub async fn reschedule_after_callback<T: TelegramApi + 'static>(
        &self,
        tg: Arc<T>,
        storage: Storage,
        chat_id: i64,
        thread_key: i64,
        bot_msg_id: i64,
        ttl_secs: u64,
    ) {
        let preserved_user_msg = {
            let guard = self.entries.lock().await;
            guard
                .get(&(chat_id, bot_msg_id))
                .and_then(|e| e.user_msg_id)
        };
        self.schedule(
            tg,
            storage,
            chat_id,
            thread_key,
            bot_msg_id,
            preserved_user_msg,
            ttl_secs,
        )
        .await;
    }

    pub async fn linked_user_msg(&self, chat_id: i64, bot_msg_id: i64) -> Option<i64> {
        let guard = self.entries.lock().await;
        guard
            .get(&(chat_id, bot_msg_id))
            .and_then(|e| e.user_msg_id)
    }

    pub async fn cancel(&self, chat_id: i64, bot_msg_id: i64) -> Option<(i64, Option<i64>)> {
        let prev = self.entries.lock().await.remove(&(chat_id, bot_msg_id))?;
        prev.handle.abort();
        Some((prev.thread_key, prev.user_msg_id))
    }

    pub async fn dismiss_now<T: TelegramApi + ?Sized>(
        &self,
        tg: &T,
        storage: &Storage,
        chat_id: i64,
        thread_key: i64,
        bot_msg_id: i64,
        extra_user_msg_id: Option<i64>,
    ) {
        let mut ids = vec![bot_msg_id];
        if let Some((_tk, uid)) = self.cancel(chat_id, bot_msg_id).await
            && let Some(u) = uid
            && u > 0
            && u != thread_key
        {
            ids.push(u);
        }
        if let Some(u) = extra_user_msg_id
            && u > 0
            && u != thread_key
        {
            ids.push(u);
        }
        delete_ids_resilient(tg, chat_id, &ids).await;
        let _ = storage.remove_topic_messages(chat_id, thread_key, &ids);
    }
}

pub async fn delete_ids_resilient<T: TelegramApi + ?Sized>(tg: &T, chat_id: i64, ids: &[i64]) {
    let mut clean = Vec::new();
    for &id in ids {
        if id > 0 && !clean.contains(&id) {
            clean.push(id);
        }
    }
    if clean.is_empty() {
        return;
    }
    for chunk in clean.chunks(100) {
        if tg.delete_messages(chat_id, chunk).await.is_err() {
            for &mid in chunk {
                let _ = tg.delete_message(chat_id, mid).await;
            }
        }
    }
}

pub fn effective_auto_delete_secs<T>(state: &EngineState<T>, binding: &BindingRecord) -> u64 {
    binding
        .auto_delete_secs
        .unwrap_or(state.config.telegram.auto_delete_secs)
}

pub fn effective_max_messages<T>(state: &EngineState<T>, binding: &BindingRecord) -> usize {
    binding
        .max_messages_per_topic
        .unwrap_or(state.config.telegram.max_messages_per_topic)
}

pub async fn track_and_prune_message<T: TelegramApi + 'static>(
    state: &EngineState<T>,
    chat_id: i64,
    thread_key: i64,
    message_id: i64,
    sender_role: &str,
    is_ephemeral: bool,
) {
    let _ = state.storage.record_topic_message(
        chat_id,
        thread_key,
        message_id,
        sender_role,
        is_ephemeral,
    );
    if !is_ephemeral {
        prune_topic_if_needed(state, chat_id, thread_key).await;
    }
}

pub async fn prune_topic_if_needed<T: TelegramApi + 'static>(
    state: &EngineState<T>,
    chat_id: i64,
    thread_key: i64,
) {
    let Ok(binding) = load_binding(state, chat_id, thread_key).await else {
        return;
    };
    let limit = effective_max_messages(state, &binding);
    if limit == 0 {
        return;
    }
    let Ok(excess) = state
        .storage
        .pop_excess_topic_messages(chat_id, thread_key, limit)
    else {
        return;
    };
    if !excess.is_empty() {
        delete_ids_resilient(state.tg.as_ref(), chat_id, &excess).await;
    }
}

pub fn with_ephemeral_controls(
    markup: Option<InlineKeyboardMarkup>,
    include_keep: bool,
) -> InlineKeyboardMarkup {
    let mut rows = markup.map(|m| m.inline_keyboard).unwrap_or_default();
    let has_close = rows.iter().flatten().any(|b| {
        matches!(
            b.callback_data.as_deref(),
            Some("cb:close") | Some("cb:rename_cancel")
        )
    });
    if !has_close {
        let mut ctrl = Vec::new();
        if include_keep {
            ctrl.push(InlineKeyboardButton::callback("📌 Keep", "cb:keep"));
        }
        ctrl.push(InlineKeyboardButton::callback("🗑 Close", "cb:close"));
        rows.push(ctrl);
    }
    InlineKeyboardMarkup {
        inline_keyboard: rows,
    }
}

pub fn without_keep_button(markup: Option<InlineKeyboardMarkup>) -> InlineKeyboardMarkup {
    let rows = markup
        .map(|m| {
            m.inline_keyboard
                .into_iter()
                .map(|row| {
                    row.into_iter()
                        .filter(|b| b.callback_data.as_deref() != Some("cb:keep"))
                        .collect::<Vec<_>>()
                })
                .filter(|row| !row.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    InlineKeyboardMarkup {
        inline_keyboard: rows,
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn send_ephemeral_html<T: TelegramApi + 'static>(
    state: &EngineState<T>,
    binding: &BindingRecord,
    chat_id: i64,
    thread_id: Option<i64>,
    user_msg_id: Option<i64>,
    html: &str,
    markup: Option<InlineKeyboardMarkup>,
    kind: EphemeralKind,
) -> Result<Message, AppError> {
    let ttl = resolve_ephemeral_ttl(effective_auto_delete_secs(state, binding), kind);
    let thread_key = thread_id.unwrap_or(0);
    let final_markup = match (ttl, kind) {
        (Some(_), EphemeralKind::ReadOnlyCard) => Some(with_ephemeral_controls(markup, true)),
        (Some(_), EphemeralKind::Picker) => Some(with_ephemeral_controls(markup, false)),
        _ => markup,
    };
    let sent_msgs =
        send_html_raw(state, chat_id, thread_id, user_msg_id, html, final_markup).await?;
    let is_eph = ttl.is_some();
    if let Some(uid) = user_msg_id
        && state.config.telegram.auto_delete_user_commands
    {
        let _ = state
            .storage
            .record_topic_message(chat_id, thread_key, uid, "user", is_eph);
    }
    for m in &sent_msgs {
        let _ = state.storage.record_topic_message(
            chat_id,
            thread_key,
            m.message_id,
            "assistant",
            is_eph,
        );
    }
    if let Some(secs) = ttl {
        for (idx, m) in sent_msgs.iter().enumerate() {
            let linked_user = if idx == 0 && state.config.telegram.auto_delete_user_commands {
                user_msg_id
            } else {
                None
            };
            state
                .ephemeral
                .schedule(
                    Arc::clone(&state.tg),
                    state.storage.clone(),
                    chat_id,
                    thread_key,
                    m.message_id,
                    linked_user,
                    secs,
                )
                .await;
        }
    } else {
        prune_topic_if_needed(state, chat_id, thread_key).await;
    }
    sent_msgs
        .into_iter()
        .next()
        .ok_or_else(|| AppError::Config("empty message".to_owned()))
}
