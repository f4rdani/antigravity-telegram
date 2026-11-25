use crate::acp::auth::{
    detect_verification_needed, extract_urls_from_text, extract_verification_links_with_fallback,
};
use crate::acp::protocol::SessionUpdate;
use crate::app::auth_flow::{
    ensure_session_for_binding, load_binding, send_auth_required_card, send_html,
    send_verification_required_card,
};
use crate::app::commands::build_bot_commands;
use crate::app::ephemeral::track_and_prune_message;
use crate::app::state::{ActiveTurnEntry, EngineState, QueuedPrompt, SessionMeta};
use crate::error::AppError;
use crate::markdown::rich::normalize_html_to_rich_html;
use crate::markdown::{RenderOptions, escape_html};
use crate::telegram::api::TelegramApi;
use crate::telegram::streamer::TurnStreamer;
use crate::telegram::types::{
    EditRichMessageParams, InlineKeyboardButton, InlineKeyboardMarkup, InputRichMessage,
};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Notify, mpsc};
use tokio::time::{Duration, interval, sleep};
use tracing::error;

struct WorkerGuard<T: TelegramApi + 'static> {
    state: Arc<EngineState<T>>,
    notify: Arc<Notify>,
    chat_id: i64,
    thread_key: i64,
    armed: bool,
}

impl<T: TelegramApi + 'static> WorkerGuard<T> {
    fn new(state: Arc<EngineState<T>>, notify: Arc<Notify>, chat_id: i64, thread_key: i64) -> Self {
        Self {
            state,
            notify,
            chat_id,
            thread_key,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl<T: TelegramApi + 'static> Drop for WorkerGuard<T> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let state = Arc::clone(&self.state);
        let notify = Arc::clone(&self.notify);
        let chat_id = self.chat_id;
        let thread_key = self.thread_key;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                state
                    .active_turns
                    .lock()
                    .await
                    .remove(&(chat_id, thread_key));
                state
                    .active_workers
                    .lock()
                    .await
                    .remove(&(chat_id, thread_key));
                notify.notify_waiters();
            });
        }
    }
}

pub async fn run_turn_worker<T: TelegramApi + 'static>(
    state: Arc<EngineState<T>>,
    notify: Arc<Notify>,
    chat_id: i64,
    thread_id: Option<i64>,
    thread_key: i64,
    is_group: bool,
    mut current: QueuedPrompt,
) {
    let mut guard = WorkerGuard::new(Arc::clone(&state), Arc::clone(&notify), chat_id, thread_key);
    loop {
        let reply_to = current.reply_to;
        let st = Arc::clone(&state);
        let join = tokio::spawn(async move {
            execute_single_turn(&st, chat_id, thread_id, thread_key, is_group, &current).await
        });
        match join.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                error!(error = %e, chat_id, thread_key, "turn execution error");
            }
            Err(join_err) => {
                error!(error = %join_err, chat_id, thread_key, "turn task panicked or aborted");
                let stale = state
                    .active_turns
                    .lock()
                    .await
                    .remove(&(chat_id, thread_key));
                if let Some(turn) = stale {
                    let _ = state.acp.cancel(&turn.session_id).await;
                    state
                        .permissions
                        .cancel_for_session(state.tg.as_ref(), &state.acp, &turn.session_id)
                        .await;
                }
                let _ = send_html(
                    &state,
                    chat_id,
                    thread_id,
                    reply_to,
                    "❌ <b>Internal turn error</b> (recovered; chat unlocked).",
                    None,
                )
                .await;
            }
        }
        let next = {
            let mut workers = state.active_workers.lock().await;
            let mut qmap = state.queued_prompts.lock().await;
            if let Some(item) = qmap
                .get_mut(&(chat_id, thread_key))
                .and_then(VecDeque::pop_front)
            {
                Some(item)
            } else {
                state
                    .active_turns
                    .lock()
                    .await
                    .remove(&(chat_id, thread_key));
                workers.remove(&(chat_id, thread_key));
                None
            }
        };
        match next {
            Some(item) => current = item,
            None => {
                guard.disarm();
                notify.notify_waiters();
                break;
            }
        }
    }
}

async fn execute_single_turn<T: TelegramApi + 'static>(
    state: &Arc<EngineState<T>>,
    chat_id: i64,
    thread_id: Option<i64>,
    thread_key: i64,
    is_group: bool,
    item: &QueuedPrompt,
) -> Result<(), AppError> {
    let mut binding = load_binding(state, chat_id, thread_key).await?;
    binding.last_prompt_json = serde_json::to_string(&item.blocks).ok();
    if binding.topic_name_implicit
        && let Some(tid) = thread_id
        && !item.plain_text.trim().is_empty()
    {
        let title = derive_topic_title(&item.plain_text);
        let _ = state
            .tg
            .edit_forum_topic(chat_id, tid, Some(&title), None)
            .await;
        binding.topic_name = Some(title);
    }
    state.storage.save_binding(&binding)?;

    let session_id = match ensure_session_for_binding(state, &mut binding).await {
        Ok(sid) => sid,
        Err(AppError::AuthRequired) => {
            send_auth_required_card(state, chat_id, thread_id, item.reply_to).await?;
            return Ok(());
        }
        Err(e) => {
            let clean = state.redactor.redact(&e.to_string());
            send_html(
                state,
                chat_id,
                thread_id,
                item.reply_to,
                &format!(
                    "❌ <b>Session Error:</b>\n<code>{}</code>",
                    escape_html(&clean)
                ),
                None,
            )
            .await?;
            return Ok(());
        }
    };

    let turn_id = state.next_turn_id.fetch_add(1, Ordering::SeqCst);
    let mut streamer = TurnStreamer::new();
    let try_draft = !is_group && state.config.telegram.use_rich_drafts;
    let _ = streamer
        .start_streaming(
            state.tg.as_ref(),
            chat_id,
            thread_id,
            item.reply_to,
            turn_id,
            try_draft,
        )
        .await;

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let cancel_flag = Arc::new(AtomicBool::new(false));
    state.active_turns.lock().await.insert(
        (chat_id, thread_key),
        ActiveTurnEntry {
            turn_id,
            session_id: session_id.clone(),
            placeholder_msg_id: streamer.placeholder_msg_id,
            draft_id: streamer.draft_id,
            event_tx: ev_tx,
            cancel_requested: Arc::clone(&cancel_flag),
        },
    );

    let log_offset = state.acp.acp_log_offset().await;
    let log_path = state.acp.acp_log_path().await;

    let min_edit_interval = Duration::from_millis(if is_group {
        state.config.telegram.group_edit_interval_ms
    } else {
        state.config.telegram.dm_edit_interval_ms
    });

    let acp = Arc::clone(&state.acp);
    let sid_for_prompt = session_id.clone();
    let blocks = item.blocks.clone();
    let prompt_fut = acp.prompt(&sid_for_prompt, blocks);
    tokio::pin!(prompt_fut);

    let draft_interval =
        Duration::from_millis(state.config.telegram.draft_edit_interval_ms.max(200));
    let mut typing_tick = interval(Duration::from_secs(4));
    let mut flush_tick = interval(Duration::from_millis(500));
    let prompt_result: Result<crate::acp::protocol::PromptResult, AppError>;

    loop {
        tokio::select! {
            res = &mut prompt_fut => {
                prompt_result = res;
                break;
            }
            Some(upd) = ev_rx.recv() => {
                streamer.apply_update(upd);
                if !state.permissions.has_pending_for_session(&session_id).await {
                    streamer
                        .flush_if_due(
                            state.tg.as_ref(),
                            chat_id,
                            thread_id,
                            binding.verbosity,
                            min_edit_interval,
                            draft_interval,
                            turn_id,
                        )
                        .await;
                }
            }
            _ = typing_tick.tick() => {
                if !state.permissions.has_pending_for_session(&session_id).await {
                    let _ = state.tg.send_chat_action(chat_id, thread_id, "typing").await;
                }
            }
            _ = flush_tick.tick() => {
                if !state.permissions.has_pending_for_session(&session_id).await {
                    streamer
                        .flush_if_due(
                            state.tg.as_ref(),
                            chat_id,
                            thread_id,
                            binding.verbosity,
                            min_edit_interval,
                            draft_interval,
                            turn_id,
                        )
                        .await;
                }
            }
        }
    }

    sleep(Duration::from_millis(50)).await;
    while let Ok(upd) = ev_rx.try_recv() {
        streamer.apply_update(upd);
    }

    state
        .active_turns
        .lock()
        .await
        .remove(&(chat_id, thread_key));
    state
        .permissions
        .cancel_for_session(state.tg.as_ref(), &state.acp, &session_id)
        .await;
    let had_prompt = state.permissions.take_had_prompt(&session_id).await;
    let had_media = state.take_media_sent(chat_id, thread_key).await;
    if (had_prompt || had_media)
        && let Some(old_pid) = streamer.placeholder_msg_id.take()
    {
        if state.tg.delete_message(chat_id, old_pid).await.is_err() {
            streamer.placeholder_msg_id = Some(old_pid);
        } else {
            let _ = state
                .storage
                .remove_topic_messages(chat_id, thread_key, &[old_pid]);
        }
    }

    let (model_with_effort, mode_lbl) = {
        let guard = state.sessions.lock().await;
        guard
            .get(&session_id)
            .map(|m| (m.display_model_with_effort(), m.display_mode().to_owned()))
            .unwrap_or_else(|| ("default".to_owned(), "default".to_owned()))
    };

    let err_text = match &prompt_result {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    };
    let combined_diag = format!("{}\n{err_text}", streamer.answer_text);

    if detect_verification_needed(&combined_diag) {
        let proc_offset = state.acp.acp_process_log_start_offset();
        let mut links =
            extract_verification_links_with_fallback(&log_path, log_offset, proc_offset);
        for extra in extract_urls_from_text(&combined_diag) {
            if !links.iter().any(|l| l.url == extra.url) {
                links.push(extra);
            }
        }
        send_verification_required_card(
            state,
            chat_id,
            thread_id,
            streamer.placeholder_msg_id,
            streamer.answer_text.trim(),
            &links,
        )
        .await?;
        return Ok(());
    }

    match prompt_result {
        Err(AppError::AuthRequired) => {
            if let Some(mid) = streamer.placeholder_msg_id {
                let _ = state.tg.delete_message(chat_id, mid).await;
                let _ = state
                    .storage
                    .remove_topic_messages(chat_id, thread_key, &[mid]);
            }
            send_auth_required_card(state, chat_id, thread_id, item.reply_to).await?;
        }
        Err(e) => {
            let clean = state.redactor.redact(&e.to_string());
            let markup = InlineKeyboardMarkup {
                inline_keyboard: vec![vec![InlineKeyboardButton::callback(
                    "🔄 Retry Last Prompt",
                    "cb:retry",
                )]],
            };
            let body = format!(
                "❌ <b>Turn Error:</b>\n<code>{}</code>",
                escape_html(&clean)
            );
            if let Some(mid) = streamer.placeholder_msg_id
                && state
                    .tg
                    .edit_rich_message(EditRichMessageParams {
                        chat_id,
                        message_id: mid,
                        rich_message: InputRichMessage::from_html(normalize_html_to_rich_html(
                            &body,
                        )),
                        reply_markup: Some(markup.clone()),
                    })
                    .await
                    .is_ok()
            {
                track_and_prune_message(state, chat_id, thread_key, mid, "assistant", false).await;
            } else {
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    item.reply_to,
                    &body,
                    Some(markup),
                )
                .await?;
            }
        }
        Ok(res) => {
            let render_opts = RenderOptions {
                table_mode: binding.table_mode,
                max_box_width: state.config.rendering.max_box_table_width,
                max_utf16: 3950,
            };
            let finalized = streamer
                .finalize(
                    state.tg.as_ref(),
                    chat_id,
                    thread_id,
                    item.reply_to,
                    &render_opts,
                    binding.verbosity,
                    &model_with_effort,
                    &mode_lbl,
                    &res.stop_reason,
                    &state.table_cache,
                    state.config.rendering.enable_table_png_button,
                )
                .await?;
            if let Some(pmid) = finalized.primary_message_id {
                let _ = state.storage.record_message(
                    chat_id,
                    thread_key,
                    pmid,
                    "assistant",
                    &finalized.plain_summary,
                    "",
                    &[],
                );
            }
            for &mid in &finalized.sent_message_ids {
                track_and_prune_message(state, chat_id, thread_key, mid, "assistant", false).await;
            }
        }
    }

    Ok(())
}

pub async fn apply_meta_update<T: TelegramApi + 'static>(
    state: &Arc<EngineState<T>>,
    session_id: &str,
    update: &SessionUpdate,
) {
    let mut new_commands = None;
    let mut info_title_update = None;
    {
        let mut guard = state.sessions.lock().await;
        let meta = guard
            .entry(session_id.to_owned())
            .or_insert_with(SessionMeta::default);
        match update {
            SessionUpdate::UsageUpdate { used, size } => {
                meta.context_used = *used;
                meta.context_size = *size;
            }
            SessionUpdate::CurrentModeUpdate { current_mode_id } => {
                meta.mode_id = current_mode_id.clone();
            }
            SessionUpdate::ConfigOptionUpdate { config_options } => {
                meta.apply_config_options(config_options.clone());
            }
            SessionUpdate::AvailableCommandsUpdate { commands } => {
                meta.available_commands = commands.clone();
                new_commands = Some(commands.clone());
            }
            SessionUpdate::SessionInfoUpdate {
                title: Some(raw_title),
            } => {
                let clean: String = raw_title
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(128)
                    .collect();
                if !clean.is_empty() {
                    meta.title = clean.clone();
                    info_title_update = Some(clean);
                }
            }
            _ => {}
        }
    }

    if let Some(clean_title) = info_title_update {
        let targets: Vec<(i64, i64)> = {
            let bmap = state.binding_sessions.lock().await;
            bmap.iter()
                .filter(|(_, sid)| sid.as_str() == session_id)
                .map(|((cid, tk), _)| (*cid, *tk))
                .collect()
        };
        for (cid, tk) in targets {
            if tk > 0
                && let Ok(mut binding) = load_binding(state, cid, tk).await
                && binding.topic_name_implicit
            {
                let _ = state
                    .tg
                    .edit_forum_topic(cid, tk, Some(&clean_title), None)
                    .await;
                binding.topic_name = Some(clean_title.clone());
                binding.topic_name_implicit = false;
                let _ = state.storage.save_binding(&binding);
            }
        }
    }

    if let Some(cmds) = new_commands {
        *state.known_agy_commands.lock().await = cmds.clone();
        let built = build_bot_commands(&cmds);
        let names: Vec<String> = built.iter().map(|c| c.command.clone()).collect();
        let should_sync = {
            let mut synced = state.synced_commands.lock().await;
            if *synced != names {
                *synced = names;
                true
            } else {
                false
            }
        };
        if should_sync {
            let tg = Arc::clone(&state.tg);
            tokio::spawn(async move {
                let _ = tg.set_my_commands(&built).await;
            });
        }
    }
}

pub fn derive_topic_title(prompt: &str) -> String {
    let stripped = strip_ingress_prefixes(prompt);
    let collapsed: String = stripped
        .trim()
        .trim_start_matches('/')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let clipped: String = collapsed.chars().take(48).collect();
    if clipped.trim().is_empty() {
        "Chat".to_owned()
    } else {
        clipped.trim().to_owned()
    }
}

fn strip_ingress_prefixes(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_start();
        let lower = trimmed.to_ascii_lowercase();
        let is_meta = [
            "[replying to",
            "[forwarded ",
            "[external reply",
            "[quoted text:",
            "[referenced message",
            "[user edited message",
            "[attached ",
            "[compacted ",
        ]
        .iter()
        .any(|p| lower.starts_with(p));
        if !is_meta {
            return trimmed;
        }
        let mut consumed = None;
        let mut offset = 0usize;
        for line in trimmed.split_inclusive('\n') {
            offset += line.len();
            let line_trim = line.trim_end_matches(['\r', '\n', ' ']);
            if line_trim.ends_with(']') {
                consumed = Some(offset);
                break;
            }
        }
        match consumed {
            Some(end) => s = &trimmed[end..],
            None => return "",
        }
    }
}
