use crate::acp::protocol::ContentBlock;
use crate::app::auth_flow::{
    build_session_mcp_servers, ensure_session_for_binding, load_binding, register_new_session_meta,
    start_google_login,
};
use crate::app::commands::render_resume_keyboard;
use crate::app::state::{EngineState, QueuedPrompt};
use crate::config::PermissionPolicy;
use crate::error::AppError;
use crate::markdown::escape_html;
use crate::markdown::rich::normalize_html_to_rich_html;
use crate::storage::BindingRecord;
use crate::telegram::api::TelegramApi;
use crate::telegram::types::{CallbackQuery, EditRichMessageParams, InputRichMessage, Message};
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub enum CallbackOutcome {
    Done,
    EnqueuePrompt {
        chat_id: i64,
        thread_id: Option<i64>,
        thread_key: i64,
        blocks: Vec<ContentBlock>,
        plain_text: String,
    },
    InterruptAndRun {
        chat_id: i64,
        thread_key: i64,
    },
}

pub async fn apply_permission_policy<T: TelegramApi>(
    state: &EngineState<T>,
    binding: &mut BindingRecord,
    policy: PermissionPolicy,
    user_id: i64,
) -> Result<(), AppError> {
    let old_policy = binding.permission_policy;
    binding.permission_policy = policy;
    state.storage.save_binding(binding)?;
    let _ = state.storage.record_audit(
        user_id,
        binding.chat_id,
        "permission_policy_change",
        &format!("{} -> {}", old_policy.as_str(), policy.as_str()),
    );
    if (old_policy == PermissionPolicy::Full) != (policy == PermissionPolicy::Full) {
        let _ = state.acp.restart_with_policy(policy).await;
    } else if let Some(sid) = &binding.session_id {
        let mode = match policy {
            PermissionPolicy::Interactive => "default",
            PermissionPolicy::Auto | PermissionPolicy::Full => "auto",
        };
        let _ = state.acp.set_config_option(sid, "mode", mode).await;
    }
    Ok(())
}

pub async fn handle_callback_query<T: TelegramApi>(
    state: &Arc<EngineState<T>>,
    cb: &CallbackQuery,
) -> Result<CallbackOutcome, AppError> {
    let Some(data) = &cb.data else {
        let _ = state.tg.answer_callback_query(&cb.id, None, false).await;
        return Ok(CallbackOutcome::Done);
    };
    let Some(msg) = &cb.message else {
        let _ = state.tg.answer_callback_query(&cb.id, None, false).await;
        return Ok(CallbackOutcome::Done);
    };
    let chat_id = msg.chat.id;
    let thread_id = msg.message_thread_id;
    let thread_key = msg.thread_key();
    let user_id = cb.from.id;

    if let Some(rest) = data.strip_prefix("cb:perm:") {
        if let Some((token, opt_id)) = rest.split_once(':') {
            let notice = state
                .permissions
                .handle_callback(
                    state.tg.as_ref(),
                    &state.acp,
                    &state.storage,
                    token,
                    opt_id,
                    user_id,
                )
                .await?;
            let _ = state
                .tg
                .answer_callback_query(&cb.id, Some(notice), false)
                .await;
        }
        return Ok(CallbackOutcome::Done);
    }

    if let Some(turn_id_s) = data.strip_prefix("cb:cancel:") {
        let target_tid = turn_id_s.parse::<u64>().ok();
        let active = state
            .active_turns
            .lock()
            .await
            .get(&(chat_id, thread_key))
            .cloned();
        if let Some(turn) = active
            && (target_tid.is_none() || target_tid == Some(turn.turn_id))
        {
            turn.cancel_requested.store(true, Ordering::SeqCst);
            let _ = state.acp.cancel(&turn.session_id).await;
            state
                .permissions
                .cancel_for_session(state.tg.as_ref(), &state.acp, &turn.session_id)
                .await;
            let _ = state
                .tg
                .answer_callback_query(&cb.id, Some("Stopping turn…"), false)
                .await;
        } else {
            let _ = state
                .tg
                .answer_callback_query(&cb.id, Some("Turn already finished."), false)
                .await;
            let is_pending_preview = msg
                .text
                .as_deref()
                .is_some_and(|t| t.contains("Thinking") || t.contains("Streaming"))
                || msg
                    .rich_message
                    .as_ref()
                    .and_then(|v| v.get("html"))
                    .and_then(|v| v.as_str())
                    .is_some_and(|h| h.contains("Thinking") || h.contains("Streaming"));
            if is_pending_preview {
                let _ = state
                    .tg
                    .edit_rich_message(EditRichMessageParams {
                        chat_id,
                        message_id: msg.message_id,
                        rich_message: InputRichMessage::from_html("<p>⏹ <b>Turn ended.</b></p>"),
                        reply_markup: None,
                    })
                    .await;
            }
        }
        return Ok(CallbackOutcome::Done);
    }

    if let Some(val) = data.strip_prefix("cb:model:") {
        return handle_config_callback(state, cb, msg, "model", val).await;
    }
    if let Some(val) = data.strip_prefix("cb:effort:") {
        return handle_config_callback(state, cb, msg, "thought_level", val).await;
    }
    if let Some(val) = data.strip_prefix("cb:mode:") {
        return handle_config_callback(state, cb, msg, "mode", val).await;
    }

    if let Some(page_s) = data.strip_prefix("cb:resume_page:") {
        let page = page_s.parse::<usize>().unwrap_or(0);
        let list = state.acp.list_sessions().await?;
        let (text, markup) = render_resume_keyboard(&list.sessions, page);
        let _ = state
            .tg
            .edit_rich_message(EditRichMessageParams {
                chat_id,
                message_id: msg.message_id,
                rich_message: InputRichMessage::from_html(normalize_html_to_rich_html(&text)),
                reply_markup: Some(markup),
            })
            .await;
        let _ = state.tg.answer_callback_query(&cb.id, None, false).await;
        return Ok(CallbackOutcome::Done);
    }

    if let Some(sid) = data.strip_prefix("cb:resume:") {
        let mut binding = load_binding(state, chat_id, thread_key).await?;
        let mcp_servers = build_session_mcp_servers(state, &binding).await;
        let res = state
            .acp
            .resume_session(sid, Path::new(&binding.cwd), mcp_servers)
            .await?;
        register_new_session_meta(state, &mut binding, res).await?;
        let _ = state
            .tg
            .edit_rich_message(EditRichMessageParams {
                chat_id,
                message_id: msg.message_id,
                rich_message: InputRichMessage::from_html(format!(
                    "<p>✅ Resumed session <code>{}</code></p>",
                    escape_html(sid)
                )),
                reply_markup: None,
            })
            .await;
        let _ = state
            .tg
            .answer_callback_query(&cb.id, Some("Session resumed."), false)
            .await;
        return Ok(CallbackOutcome::Done);
    }

    if let Some(hash) = data.strip_prefix("cb:tbl:") {
        #[cfg(feature = "table-image")]
        {
            let table_opt = state.table_cache.lock().await.get(hash).cloned();
            if let Some(tbl) = table_opt {
                match crate::markdown::table_image::render_table_png(&tbl) {
                    Ok(png) => {
                        let _ = state
                            .tg
                            .send_photo(
                                chat_id,
                                thread_id,
                                Some(msg.message_id),
                                &format!("table_{hash}.png"),
                                png,
                                Some("🖼 Rendered Table"),
                                None,
                            )
                            .await;
                        let _ = state
                            .tg
                            .answer_callback_query(&cb.id, Some("PNG sent."), false)
                            .await;
                    }
                    Err(e) => {
                        let _ = state
                            .tg
                            .answer_callback_query(
                                &cb.id,
                                Some(&format!("Render error: {e}")),
                                true,
                            )
                            .await;
                    }
                }
            } else {
                let _ = state
                    .tg
                    .answer_callback_query(&cb.id, Some("Table expired from cache."), true)
                    .await;
            }
        }
        #[cfg(not(feature = "table-image"))]
        {
            let _ = hash;
            let _ = state
                .tg
                .answer_callback_query(&cb.id, Some("PNG feature disabled."), true)
                .await;
        }
        return Ok(CallbackOutcome::Done);
    }

    if data == "cb:login" {
        let _ = state
            .tg
            .answer_callback_query(&cb.id, Some("Starting OAuth…"), false)
            .await;
        start_google_login(state, chat_id, thread_id, thread_key, Some(msg.message_id)).await?;
        return Ok(CallbackOutcome::Done);
    }

    if data == "cb:retry" {
        let binding = load_binding(state, chat_id, thread_key).await?;
        if let Some(raw_json) = binding.last_prompt_json
            && let Ok(blocks) = serde_json::from_str::<Vec<ContentBlock>>(&raw_json)
        {
            let _ = state
                .tg
                .answer_callback_query(&cb.id, Some("Retrying last prompt…"), false)
                .await;
            let plain = blocks
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            return Ok(CallbackOutcome::EnqueuePrompt {
                chat_id,
                thread_id,
                thread_key,
                blocks,
                plain_text: plain,
            });
        }
        let _ = state
            .tg
            .answer_callback_query(&cb.id, Some("No saved prompt to retry."), true)
            .await;
        return Ok(CallbackOutcome::Done);
    }

    if let Some(pol_s) = data.strip_prefix("cb:perm_policy:") {
        let mut binding = load_binding(state, chat_id, thread_key).await?;
        let policy = PermissionPolicy::from_str(pol_s)?;
        apply_permission_policy(state, &mut binding, policy, user_id).await?;
        let _ = state
            .tg
            .edit_rich_message(EditRichMessageParams {
                chat_id,
                message_id: msg.message_id,
                rich_message: InputRichMessage::from_html(format!(
                    "<p>✅ Permission policy updated to <code>{}</code></p>",
                    policy.as_str()
                )),
                reply_markup: None,
            })
            .await;
        let _ = state
            .tg
            .answer_callback_query(&cb.id, Some("Policy updated."), false)
            .await;
        return Ok(CallbackOutcome::Done);
    }

    if data == "cb:interrupt_now" {
        let _ = state
            .tg
            .answer_callback_query(&cb.id, Some("Interrupting current turn…"), false)
            .await;
        return Ok(CallbackOutcome::InterruptAndRun {
            chat_id,
            thread_key,
        });
    }

    let _ = state.tg.answer_callback_query(&cb.id, None, false).await;
    Ok(CallbackOutcome::Done)
}

async fn handle_config_callback<T: TelegramApi>(
    state: &EngineState<T>,
    cb: &CallbackQuery,
    msg: &Message,
    config_id: &str,
    val: &str,
) -> Result<CallbackOutcome, AppError> {
    let chat_id = msg.chat.id;
    let thread_key = msg.thread_key();
    let mut binding = load_binding(state, chat_id, thread_key).await?;
    let sid = ensure_session_for_binding(state, &mut binding).await?;
    let res = state.acp.set_config_option(&sid, config_id, val).await?;
    if let Some(meta) = state.sessions.lock().await.get_mut(&sid) {
        meta.apply_config_options(res.config_options);
    }
    let _ = state
        .tg
        .edit_rich_message(EditRichMessageParams {
            chat_id,
            message_id: msg.message_id,
            rich_message: InputRichMessage::from_html(format!(
                "<p>✅ Updated <code>{}</code> → <code>{}</code></p>",
                escape_html(config_id),
                escape_html(val)
            )),
            reply_markup: None,
        })
        .await;
    let _ = state
        .tg
        .answer_callback_query(&cb.id, Some("Updated."), false)
        .await;
    Ok(CallbackOutcome::Done)
}

pub fn make_queued_item(
    message_id: i64,
    thread_id: Option<i64>,
    blocks: Vec<ContentBlock>,
    plain_text: String,
) -> QueuedPrompt {
    QueuedPrompt {
        message_id,
        reply_to: if message_id > 0 {
            Some(message_id)
        } else {
            None
        },
        thread_id,
        blocks,
        plain_text,
    }
}
