use crate::acp::protocol::ContentBlock;
use crate::app::auth_flow::{
    build_session_mcp_servers, load_binding, register_new_session_meta,
    set_session_config_with_recovery, start_google_login,
};
use crate::app::commands::render_resume_keyboard;
use crate::app::ephemeral::{
    EphemeralKind, effective_auto_delete_secs, prune_topic_if_needed, resolve_ephemeral_ttl,
    track_and_prune_message, without_keep_button,
};
use crate::app::settings::{
    apply_topic_delete, build_settings_home, build_settings_submenu, build_topics_dashboard,
    execute_smart_compact,
};
use crate::app::state::{AwaitingRename, EngineState, QueuedPrompt};
use crate::config::{PermissionPolicy, TableMode, Verbosity};
use crate::error::AppError;
use crate::markdown::escape_html;
use crate::markdown::rich::normalize_html_to_rich_html;
use crate::storage::BindingRecord;
use crate::telegram::api::TelegramApi;
use crate::telegram::types::{
    CallbackQuery, EditRichMessageParams, InlineKeyboardButton, InlineKeyboardMarkup,
    InputRichMessage, Message,
};
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::time::Instant;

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
    let active_any = !state.active_turns.lock().await.is_empty();
    let acp_is_full = state.acp.current_policy().await == PermissionPolicy::Full;
    if active_any && policy != PermissionPolicy::Full && acp_is_full {
        return Err(AppError::Config(
            "Cannot switch off Full permissions while a turn is active. Wait for the turn to finish or send /stop first."
                .to_owned(),
        ));
    }

    binding.permission_policy = policy;
    state.storage.save_binding(binding)?;
    let _ = state.storage.record_audit(
        user_id,
        binding.chat_id,
        "permission_policy_change",
        &format!("{} -> {}", old_policy.as_str(), policy.as_str()),
    );

    if policy == PermissionPolicy::Full {
        if !active_any && !acp_is_full {
            let old_gen = state.acp.generation();
            state
                .acp
                .restart_with_policy(PermissionPolicy::Full)
                .await?;
            state.invalidate_sessions_for_gen(old_gen).await;
            state
                .permissions
                .cancel_for_generation(state.tg.as_ref(), old_gen)
                .await;
        } else if active_any && let Some(sid) = binding.session_id.clone() {
            state
                .permissions
                .approve_for_session(state.tg.as_ref(), &state.acp, &state.storage, &sid, user_id)
                .await;
        }
    } else if !active_any && acp_is_full {
        let old_gen = state.acp.generation();
        state.acp.restart_with_policy(policy).await?;
        state.invalidate_sessions_for_gen(old_gen).await;
        state
            .permissions
            .cancel_for_generation(state.tg.as_ref(), old_gen)
            .await;
    } else if binding.session_id.is_some() {
        let mode = match policy {
            PermissionPolicy::Interactive => "default",
            PermissionPolicy::Auto | PermissionPolicy::Full => "auto",
        };
        if !active_any {
            set_session_config_with_recovery(state, binding, "mode", mode).await?;
        } else if let Some(sid) = binding.session_id.as_deref()
            && let Ok(res) = state.acp.set_config_option(sid, "mode", mode).await
            && let Some(meta) = state.sessions.lock().await.get_mut(sid)
        {
            meta.apply_config_options(res.config_options);
        }
    }
    Ok(())
}

pub async fn handle_callback_query<T: TelegramApi + 'static>(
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

    if data == "cb:keep" {
        let _ = state.ephemeral.cancel(chat_id, msg.message_id).await;
        let _ = state
            .storage
            .mark_topic_message_permanent(chat_id, thread_key, msg.message_id);
        prune_topic_if_needed(state, chat_id, thread_key).await;
        let updated_mk = without_keep_button(msg.reply_markup.clone());
        let _ = state
            .tg
            .edit_message_reply_markup(chat_id, msg.message_id, Some(updated_mk))
            .await;
        let _ = state
            .tg
            .answer_callback_query(&cb.id, Some("Pinned (auto-delete cancelled)."), false)
            .await;
        return Ok(CallbackOutcome::Done);
    }

    if data == "cb:close" {
        let _ = state.tg.answer_callback_query(&cb.id, None, false).await;
        state
            .ephemeral
            .dismiss_now(
                state.tg.as_ref(),
                &state.storage,
                chat_id,
                thread_key,
                msg.message_id,
                None,
            )
            .await;
        return Ok(CallbackOutcome::Done);
    }

    if data == "cb:rename_cancel" {
        let removed = state
            .awaiting_rename
            .lock()
            .await
            .remove(&(chat_id, thread_key));
        let _ = state
            .tg
            .answer_callback_query(&cb.id, Some("Rename cancelled."), false)
            .await;
        state
            .ephemeral
            .dismiss_now(
                state.tg.as_ref(),
                &state.storage,
                chat_id,
                thread_key,
                msg.message_id,
                removed.and_then(|r| r.trigger_msg_id),
            )
            .await;
        return Ok(CallbackOutcome::Done);
    }

    if let Some(tid_s) = data.strip_prefix("cb:rename_start:") {
        let Ok(target_tid) = tid_s.parse::<i64>() else {
            let _ = state
                .tg
                .answer_callback_query(&cb.id, Some("Invalid topic ID."), true)
                .await;
            return Ok(CallbackOutcome::Done);
        };
        if target_tid <= 0 {
            let _ = state
                .tg
                .answer_callback_query(&cb.id, Some("General cannot be renamed."), true)
                .await;
            return Ok(CallbackOutcome::Done);
        }
        let trigger_msg_id = state
            .ephemeral
            .linked_user_msg(chat_id, msg.message_id)
            .await;
        state.awaiting_rename.lock().await.insert(
            (chat_id, thread_key),
            AwaitingRename {
                target_thread_id: target_tid,
                prompt_msg_id: msg.message_id,
                trigger_msg_id,
                started_at: Instant::now(),
            },
        );
        let markup = InlineKeyboardMarkup {
            inline_keyboard: vec![vec![InlineKeyboardButton::callback(
                "❌ Cancel",
                "cb:rename_cancel",
            )]],
        };
        let _ = state
            .tg
            .edit_rich_message(EditRichMessageParams {
                chat_id,
                message_id: msg.message_id,
                rich_message: InputRichMessage::from_html(format!(
                    "<p>✏️ <b>Rename Topic</b> (ID <code>{target_tid}</code>)<br/>Send the new topic name as your next message.</p>"
                )),
                reply_markup: Some(markup),
            })
            .await;
        let binding = load_binding(state, chat_id, thread_key).await?;
        reschedule_ephemeral_kind(
            state,
            &binding,
            chat_id,
            thread_key,
            msg.message_id,
            EphemeralKind::Picker,
        )
        .await;
        let _ = state
            .tg
            .answer_callback_query(&cb.id, Some("Send the new topic name."), false)
            .await;
        return Ok(CallbackOutcome::Done);
    }

    if data == "cb:set:home" {
        let binding = load_binding(state, chat_id, thread_key).await?;
        let (html, markup) = build_settings_home(state, &binding).await;
        let _ = state
            .tg
            .edit_rich_message(EditRichMessageParams {
                chat_id,
                message_id: msg.message_id,
                rich_message: InputRichMessage::from_html(html),
                reply_markup: Some(markup),
            })
            .await;
        reschedule_ephemeral_kind(
            state,
            &binding,
            chat_id,
            thread_key,
            msg.message_id,
            EphemeralKind::Picker,
        )
        .await;
        let _ = state.tg.answer_callback_query(&cb.id, None, false).await;
        return Ok(CallbackOutcome::Done);
    }

    if let Some(section) = data.strip_prefix("cb:set:menu:") {
        let mut binding = load_binding(state, chat_id, thread_key).await?;
        match build_settings_submenu(state, &mut binding, section).await {
            Ok((html, markup)) => {
                let _ = state
                    .tg
                    .edit_rich_message(EditRichMessageParams {
                        chat_id,
                        message_id: msg.message_id,
                        rich_message: InputRichMessage::from_html(normalize_html_to_rich_html(
                            &html,
                        )),
                        reply_markup: Some(markup),
                    })
                    .await;
                reschedule_ephemeral_kind(
                    state,
                    &binding,
                    chat_id,
                    thread_key,
                    msg.message_id,
                    EphemeralKind::Picker,
                )
                .await;
                let _ = state.tg.answer_callback_query(&cb.id, None, false).await;
            }
            Err(AppError::AuthRequired) => {
                let _ = state
                    .tg
                    .answer_callback_query(&cb.id, Some("Sign in with /login first."), true)
                    .await;
            }
            Err(e) => return Err(e),
        }
        return Ok(CallbackOutcome::Done);
    }

    if let Some(rest) = data.strip_prefix("cb:sa:")
        && let Some((field, val)) = rest.split_once(':')
    {
        return handle_settings_apply(state, cb, msg, field, val).await;
    }

    if let Some(val_s) = data.strip_prefix("cb:autodel:") {
        let secs = val_s
            .parse::<u64>()
            .map_err(|_| AppError::Config("invalid auto-delete seconds".to_owned()))?;
        let mut binding = load_binding(state, chat_id, thread_key).await?;
        binding.auto_delete_secs = Some(secs);
        state.storage.save_binding(&binding)?;
        let label = if secs == 0 {
            "off".to_owned()
        } else {
            format!("{secs}s")
        };
        let _ = state
            .tg
            .edit_rich_message(EditRichMessageParams {
                chat_id,
                message_id: msg.message_id,
                rich_message: InputRichMessage::from_html(format!(
                    "<p>✅ Auto-delete set to <code>{label}</code></p>"
                )),
                reply_markup: None,
            })
            .await;
        reschedule_ephemeral_kind(
            state,
            &binding,
            chat_id,
            thread_key,
            msg.message_id,
            EphemeralKind::Confirmation,
        )
        .await;
        let _ = state
            .tg
            .answer_callback_query(&cb.id, Some("Auto-delete updated."), false)
            .await;
        return Ok(CallbackOutcome::Done);
    }

    if let Some(val_s) = data.strip_prefix("cb:msglimit:") {
        let cap = val_s
            .parse::<usize>()
            .map_err(|_| AppError::Config("invalid message limit".to_owned()))?;
        let mut binding = load_binding(state, chat_id, thread_key).await?;
        binding.max_messages_per_topic = Some(cap);
        state.storage.save_binding(&binding)?;
        prune_topic_if_needed(state, chat_id, thread_key).await;
        let label = if cap == 0 {
            "unlimited".to_owned()
        } else {
            cap.to_string()
        };
        let _ = state
            .tg
            .edit_rich_message(EditRichMessageParams {
                chat_id,
                message_id: msg.message_id,
                rich_message: InputRichMessage::from_html(format!(
                    "<p>✅ Max messages per topic set to <code>{label}</code></p>"
                )),
                reply_markup: None,
            })
            .await;
        reschedule_ephemeral_kind(
            state,
            &binding,
            chat_id,
            thread_key,
            msg.message_id,
            EphemeralKind::Confirmation,
        )
        .await;
        let _ = state
            .tg
            .answer_callback_query(&cb.id, Some("Message cap updated."), false)
            .await;
        return Ok(CallbackOutcome::Done);
    }

    if let Some(tid_s) = data.strip_prefix("cb:topic_del_ask:") {
        let Ok(target_tid) = tid_s.parse::<i64>() else {
            let _ = state
                .tg
                .answer_callback_query(&cb.id, Some("Invalid topic."), true)
                .await;
            return Ok(CallbackOutcome::Done);
        };
        let target_binding = load_binding(state, chat_id, target_tid).await?;
        let tname = target_binding
            .topic_name
            .unwrap_or_else(|| format!("Topic #{target_tid}"));
        let markup = InlineKeyboardMarkup {
            inline_keyboard: vec![vec![
                InlineKeyboardButton::callback(
                    "✅ Confirm Delete",
                    format!("cb:topic_del_confirm:{target_tid}"),
                ),
                InlineKeyboardButton::callback("❌ Cancel", "cb:topic_del_cancel"),
            ]],
        };
        let _ = state
            .tg
            .edit_rich_message(EditRichMessageParams {
                chat_id,
                message_id: msg.message_id,
                rich_message: InputRichMessage::from_html(format!(
                    "<p>⚠️ Delete topic <b>{}</b> (ID <code>{target_tid}</code>) and close its session?</p>",
                    escape_html(&tname)
                )),
                reply_markup: Some(markup),
            })
            .await;
        let cur_binding = load_binding(state, chat_id, thread_key).await?;
        reschedule_ephemeral_kind(
            state,
            &cur_binding,
            chat_id,
            thread_key,
            msg.message_id,
            EphemeralKind::Picker,
        )
        .await;
        let _ = state.tg.answer_callback_query(&cb.id, None, false).await;
        return Ok(CallbackOutcome::Done);
    }

    if let Some(tid_s) = data.strip_prefix("cb:topic_del_confirm:") {
        let Ok(target_tid) = tid_s.parse::<i64>() else {
            let _ = state
                .tg
                .answer_callback_query(&cb.id, Some("Invalid topic."), true)
                .await;
            return Ok(CallbackOutcome::Done);
        };
        apply_topic_delete(state, chat_id, target_tid, user_id).await?;
        let _ = state
            .tg
            .answer_callback_query(&cb.id, Some("Topic deleted."), false)
            .await;
        if thread_key != target_tid {
            let cur_binding = load_binding(state, chat_id, thread_key).await?;
            let (html, markup) = build_topics_dashboard(state, chat_id).await?;
            let _ = state
                .tg
                .edit_rich_message(EditRichMessageParams {
                    chat_id,
                    message_id: msg.message_id,
                    rich_message: InputRichMessage::from_html(html),
                    reply_markup: Some(markup),
                })
                .await;
            reschedule_ephemeral_kind(
                state,
                &cur_binding,
                chat_id,
                thread_key,
                msg.message_id,
                EphemeralKind::ReadOnlyCard,
            )
            .await;
        }
        return Ok(CallbackOutcome::Done);
    }

    if data == "cb:topic_del_cancel" {
        let cur_binding = load_binding(state, chat_id, thread_key).await?;
        let (html, markup) = build_topics_dashboard(state, chat_id).await?;
        let _ = state
            .tg
            .edit_rich_message(EditRichMessageParams {
                chat_id,
                message_id: msg.message_id,
                rich_message: InputRichMessage::from_html(html),
                reply_markup: Some(markup),
            })
            .await;
        reschedule_ephemeral_kind(
            state,
            &cur_binding,
            chat_id,
            thread_key,
            msg.message_id,
            EphemeralKind::ReadOnlyCard,
        )
        .await;
        let _ = state.tg.answer_callback_query(&cb.id, None, false).await;
        return Ok(CallbackOutcome::Done);
    }

    if data == "cb:compact" {
        let _ = state
            .tg
            .answer_callback_query(&cb.id, Some("Compacting context…"), false)
            .await;
        let mut binding = load_binding(state, chat_id, thread_key).await?;
        execute_smart_compact(
            state,
            &mut binding,
            chat_id,
            thread_id,
            thread_key,
            None,
            msg.chat.is_group(),
        )
        .await?;
        return Ok(CallbackOutcome::Done);
    }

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
        let binding = load_binding(state, chat_id, thread_key).await?;
        reschedule_ephemeral_kind(
            state,
            &binding,
            chat_id,
            thread_key,
            msg.message_id,
            EphemeralKind::Picker,
        )
        .await;
        let _ = state.tg.answer_callback_query(&cb.id, None, false).await;
        return Ok(CallbackOutcome::Done);
    }

    if let Some(sid) = data.strip_prefix("cb:resume:") {
        let mut binding = load_binding(state, chat_id, thread_key).await?;
        let mcp_servers = build_session_mcp_servers(state, &binding).await;
        let (res, res_gen) = state
            .acp
            .resume_session_with_gen(sid, Path::new(&binding.cwd), mcp_servers)
            .await?;
        register_new_session_meta(state, &mut binding, res, res_gen).await?;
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
        reschedule_ephemeral_kind(
            state,
            &binding,
            chat_id,
            thread_key,
            msg.message_id,
            EphemeralKind::Confirmation,
        )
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
                        if let Ok(photo_msg) = state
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
                            .await
                        {
                            track_and_prune_message(
                                state,
                                chat_id,
                                thread_key,
                                photo_msg.message_id,
                                "assistant",
                                false,
                            )
                            .await;
                        }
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
        reschedule_ephemeral_kind(
            state,
            &binding,
            chat_id,
            thread_key,
            msg.message_id,
            EphemeralKind::Confirmation,
        )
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

async fn handle_settings_apply<T: TelegramApi + 'static>(
    state: &Arc<EngineState<T>>,
    cb: &CallbackQuery,
    msg: &Message,
    field: &str,
    val: &str,
) -> Result<CallbackOutcome, AppError> {
    let chat_id = msg.chat.id;
    let thread_key = msg.thread_key();
    let user_id = cb.from.id;
    let mut binding = load_binding(state, chat_id, thread_key).await?;
    match field {
        "m" | "e" | "o" => {
            let cfg_id = match field {
                "m" => "model",
                "e" => "thought_level",
                _ => "mode",
            };
            set_session_config_with_recovery(state, &mut binding, cfg_id, val).await?;
        }
        "p" => {
            let policy = PermissionPolicy::from_str(val)?;
            apply_permission_policy(state, &mut binding, policy, user_id).await?;
        }
        "t" => {
            binding.table_mode = TableMode::from_str(val)?;
            state.storage.save_binding(&binding)?;
        }
        "v" => {
            binding.verbosity = Verbosity::from_str(val)?;
            state.storage.save_binding(&binding)?;
        }
        "a" => {
            let secs = val
                .parse::<u64>()
                .map_err(|_| AppError::Config("invalid auto-delete".to_owned()))?;
            binding.auto_delete_secs = Some(secs);
            state.storage.save_binding(&binding)?;
        }
        "l" => {
            let cap = val
                .parse::<usize>()
                .map_err(|_| AppError::Config("invalid msg cap".to_owned()))?;
            binding.max_messages_per_topic = Some(cap);
            state.storage.save_binding(&binding)?;
            prune_topic_if_needed(state, chat_id, thread_key).await;
        }
        _ => {}
    }

    let (html, markup) = build_settings_home(state, &binding).await;
    let _ = state
        .tg
        .edit_rich_message(EditRichMessageParams {
            chat_id,
            message_id: msg.message_id,
            rich_message: InputRichMessage::from_html(html),
            reply_markup: Some(markup),
        })
        .await;
    reschedule_ephemeral_kind(
        state,
        &binding,
        chat_id,
        thread_key,
        msg.message_id,
        EphemeralKind::Picker,
    )
    .await;
    let _ = state
        .tg
        .answer_callback_query(&cb.id, Some("Updated."), false)
        .await;
    Ok(CallbackOutcome::Done)
}

async fn handle_config_callback<T: TelegramApi + 'static>(
    state: &Arc<EngineState<T>>,
    cb: &CallbackQuery,
    msg: &Message,
    config_id: &str,
    val: &str,
) -> Result<CallbackOutcome, AppError> {
    let chat_id = msg.chat.id;
    let thread_key = msg.thread_key();
    let mut binding = load_binding(state, chat_id, thread_key).await?;
    set_session_config_with_recovery(state, &mut binding, config_id, val).await?;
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
    reschedule_ephemeral_kind(
        state,
        &binding,
        chat_id,
        thread_key,
        msg.message_id,
        EphemeralKind::Confirmation,
    )
    .await;
    let _ = state
        .tg
        .answer_callback_query(&cb.id, Some("Updated."), false)
        .await;
    Ok(CallbackOutcome::Done)
}

async fn reschedule_ephemeral_kind<T: TelegramApi + 'static>(
    state: &Arc<EngineState<T>>,
    binding: &BindingRecord,
    chat_id: i64,
    thread_key: i64,
    msg_id: i64,
    kind: EphemeralKind,
) {
    if let Some(secs) = resolve_ephemeral_ttl(effective_auto_delete_secs(state, binding), kind) {
        state
            .ephemeral
            .reschedule_after_callback(
                Arc::clone(&state.tg),
                state.storage.clone(),
                chat_id,
                thread_key,
                msg_id,
                secs,
            )
            .await;
    } else {
        let _ = state.ephemeral.cancel(chat_id, msg_id).await;
        let _ = state
            .storage
            .mark_topic_message_permanent(chat_id, thread_key, msg_id);
        prune_topic_if_needed(state, chat_id, thread_key).await;
    }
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
