use crate::app::auth_flow::{
    ensure_session_for_binding, load_binding, send_auth_required_card, send_html,
    set_session_config_with_recovery, start_google_login,
};
use crate::app::callbacks::apply_permission_policy;
use crate::app::commands::{
    collect_host_status, normalize_tg_command_name, render_config_keyboard, render_help_html,
    render_resume_keyboard, run_host_command,
};
use crate::app::ephemeral::{
    EphemeralKind, effective_auto_delete_secs, effective_max_messages, prune_topic_if_needed,
    send_ephemeral_html, track_and_prune_message,
};
use crate::app::settings::{
    apply_topic_delete, apply_topic_rename, build_settings_home, build_topics_dashboard,
    execute_smart_compact_with_hint, render_autodel_rows, render_msglimit_rows,
};
use crate::app::state::{AwaitingRename, EngineState};
use crate::config::{PermissionPolicy, TableMode, Verbosity};
use crate::error::AppError;
use crate::markdown::{escape_html, format_context_bar};
use crate::security::resolve_export_path;
use crate::telegram::api::TelegramApi;
use crate::telegram::types::{InlineKeyboardButton, InlineKeyboardMarkup, Message};
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::time::Instant;

async fn cancel_active_turn_for_topic<T: TelegramApi + 'static>(
    state: &Arc<EngineState<T>>,
    chat_id: i64,
    thread_key: i64,
) {
    let active = state
        .active_turns
        .lock()
        .await
        .get(&(chat_id, thread_key))
        .cloned();
    if let Some(turn) = active {
        turn.cancel_requested.store(true, Ordering::SeqCst);
        let _ = state.acp.cancel(&turn.session_id).await;
        state
            .permissions
            .cancel_for_session(state.tg.as_ref(), &state.acp, &turn.session_id)
            .await;
    }
}

pub enum CommandDispatch {
    Handled,
    ForwardToAgy(String),
}

pub async fn handle_bridge_command<T: TelegramApi + 'static>(
    state: &Arc<EngineState<T>>,
    msg: &Message,
    cmd: &str,
    args: &str,
) -> Result<CommandDispatch, AppError> {
    let chat_id = msg.chat.id;
    let thread_id = msg.message_thread_id;
    let thread_key = msg.thread_key();
    let user_id = msg.from.as_ref().map(|u| u.id).unwrap_or(0);
    let mut binding = load_binding(state, chat_id, thread_key).await?;

    match cmd {
        "start" | "help" => {
            let dynamic = if let Some(sid) = &binding.session_id {
                state
                    .sessions
                    .lock()
                    .await
                    .get(sid)
                    .map(|m| m.available_commands.clone())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let help = render_help_html(&dynamic);
            send_ephemeral_html(
                state,
                &binding,
                chat_id,
                thread_id,
                Some(msg.message_id),
                &help,
                None,
                EphemeralKind::ReadOnlyCard,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "settings" => {
            let (html, markup) = build_settings_home(state, &binding).await;
            send_ephemeral_html(
                state,
                &binding,
                chat_id,
                thread_id,
                Some(msg.message_id),
                &html,
                Some(markup),
                EphemeralKind::Picker,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "topics" => {
            let (html, markup) = build_topics_dashboard(state, chat_id).await?;
            send_ephemeral_html(
                state,
                &binding,
                chat_id,
                thread_id,
                Some(msg.message_id),
                &html,
                Some(markup),
                EphemeralKind::ReadOnlyCard,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "autodelete" => {
            if args.is_empty() {
                let cur = effective_auto_delete_secs(state, &binding);
                let label = if cur == 0 {
                    "off".to_owned()
                } else {
                    format!("{cur}s")
                };
                let markup = InlineKeyboardMarkup {
                    inline_keyboard: render_autodel_rows(cur, "cb:autodel"),
                };
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!("🧹 <b>Auto-Delete Settings/Info</b>\nCurrent: <code>{label}</code>"),
                    Some(markup),
                    EphemeralKind::Picker,
                )
                .await?;
            } else {
                let secs = parse_autodelete_arg(args)?;
                binding.auto_delete_secs = Some(secs);
                state.storage.save_binding(&binding)?;
                let label = if secs == 0 {
                    "off".to_owned()
                } else {
                    format!("{secs}s")
                };
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!("✅ Auto-delete set to <code>{label}</code>"),
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
            }
            Ok(CommandDispatch::Handled)
        }
        "msglimit" => {
            if args.is_empty() {
                let cur = effective_max_messages(state, &binding);
                let label = if cur == 0 {
                    "unlimited".to_owned()
                } else {
                    cur.to_string()
                };
                let markup = InlineKeyboardMarkup {
                    inline_keyboard: render_msglimit_rows(cur, "cb:msglimit"),
                };
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!("📦 <b>Max Messages Per Topic</b>\nCurrent: <code>{label}</code>"),
                    Some(markup),
                    EphemeralKind::Picker,
                )
                .await?;
            } else {
                let cap = parse_msglimit_arg(args)?;
                binding.max_messages_per_topic = Some(cap);
                state.storage.save_binding(&binding)?;
                prune_topic_if_needed(state, chat_id, thread_key).await;
                let label = if cap == 0 {
                    "unlimited".to_owned()
                } else {
                    cap.to_string()
                };
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!("✅ Max messages per topic set to <code>{label}</code>"),
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
            }
            Ok(CommandDispatch::Handled)
        }
        "compact" => {
            let hint = (!args.trim().is_empty()).then_some(args.trim());
            execute_smart_compact_with_hint(
                state,
                &mut binding,
                chat_id,
                thread_id,
                thread_key,
                Some(msg.message_id),
                msg.chat.is_group(),
                hint,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "login" | "auth" => {
            track_and_prune_message(state, chat_id, thread_key, msg.message_id, "user", false)
                .await;
            if args.eq_ignore_ascii_case("status") {
                let alive = state.acp.is_alive().await;
                let info = state.acp.agent_info().await;
                let msg_txt = format!(
                    "🔐 <b>Auth Status</b>\nACP alive: <code>{}</code>\nAgent: <code>{}</code>\nSession: <code>{}</code>",
                    alive,
                    info.map(|i| format!("{} {}", i.name, i.version))
                        .unwrap_or_else(|| "none".to_owned()),
                    binding.session_id.as_deref().unwrap_or("none")
                );
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &msg_txt,
                    None,
                )
                .await?;
            } else {
                start_google_login(state, chat_id, thread_id, thread_key, Some(msg.message_id))
                    .await?;
            }
            Ok(CommandDispatch::Handled)
        }
        "logout" => {
            track_and_prune_message(state, chat_id, thread_key, msg.message_id, "user", false)
                .await;
            let _ = state.acp.logout().await;
            state.storage.clear_all_session_ids()?;
            state.sessions.lock().await.clear();
            state.binding_sessions.lock().await.clear();
            let _ = state
                .storage
                .record_audit(user_id, chat_id, "auth_logout", "logged out");
            send_html(
                state,
                chat_id,
                thread_id,
                Some(msg.message_id),
                "👋 <b>Signed out of Antigravity.</b> Use <code>/login</code> to authenticate again.",
                None,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "stop" | "cancel" => {
            if let Some(pending) = state
                .awaiting_rename
                .lock()
                .await
                .remove(&(chat_id, thread_key))
            {
                state
                    .ephemeral
                    .dismiss_now(
                        state.tg.as_ref(),
                        &state.storage,
                        chat_id,
                        thread_key,
                        pending.prompt_msg_id,
                        pending.trigger_msg_id,
                    )
                    .await;
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "⏹ Rename cancelled.",
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            }
            if let Some(pending) = state
                .awaiting_auth
                .lock()
                .await
                .remove(&(chat_id, thread_key))
            {
                pending.login_session.cancel().await;
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "⏹ Login cancelled.",
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            }
            let active = state
                .active_turns
                .lock()
                .await
                .get(&(chat_id, thread_key))
                .cloned();
            if let Some(turn) = active {
                turn.cancel_requested.store(true, Ordering::SeqCst);
                let _ = state.acp.cancel(&turn.session_id).await;
                state
                    .permissions
                    .cancel_for_session(state.tg.as_ref(), &state.acp, &turn.session_id)
                    .await;
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "⏹ Interrupt signal sent to active turn.",
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
            } else {
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "ℹ️ No active turn is currently running.",
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
            }
            Ok(CommandDispatch::Handled)
        }
        "new" | "clear" => {
            cancel_active_turn_for_topic(state, chat_id, thread_key).await;
            if !args.is_empty() {
                let target = resolve_dir_path(Path::new(&binding.cwd), args)?;
                binding.cwd = target.to_string_lossy().into_owned();
            }
            if let Some(old_sid) = binding.session_id.take() {
                let _ = state.acp.close_session(&old_sid).await;
                state.evict_session(&old_sid).await;
            }
            state
                .binding_sessions
                .lock()
                .await
                .remove(&(chat_id, thread_key));
            state.storage.save_binding(&binding)?;
            match ensure_session_for_binding(state, &mut binding).await {
                Ok(new_sid) => {
                    send_ephemeral_html(
                        state,
                        &binding,
                        chat_id,
                        thread_id,
                        Some(msg.message_id),
                        &format!(
                            "✨ <b>New session started</b>\n• ID: <code>{}</code>\n• CWD: <code>{}</code>",
                            escape_html(&new_sid),
                            escape_html(&binding.cwd)
                        ),
                        None,
                        EphemeralKind::Confirmation,
                    )
                    .await?;
                }
                Err(AppError::AuthRequired) => {
                    send_auth_required_card(state, chat_id, thread_id, Some(msg.message_id))
                        .await?;
                }
                Err(e) => return Err(e),
            }
            Ok(CommandDispatch::Handled)
        }
        "resume" | "sessions" => {
            let list = match state.acp.list_sessions().await {
                Ok(l) => l,
                Err(AppError::AuthRequired) => {
                    send_auth_required_card(state, chat_id, thread_id, Some(msg.message_id))
                        .await?;
                    return Ok(CommandDispatch::Handled);
                }
                Err(e) => return Err(e),
            };
            if list.sessions.is_empty() {
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "ℹ️ No saved sessions found.",
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            }
            let (text, markup) = render_resume_keyboard(&list.sessions, 0);
            send_ephemeral_html(
                state,
                &binding,
                chat_id,
                thread_id,
                Some(msg.message_id),
                &text,
                Some(markup),
                EphemeralKind::Picker,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "model" | "effort" | "thinking" | "mode" => {
            let config_id = match cmd {
                "model" => "model",
                "effort" | "thinking" => "thought_level",
                _ => "mode",
            };
            if !args.is_empty() {
                let resolved_val = match resolve_config_arg(state, &mut binding, config_id, args)
                    .await
                {
                    Ok(v) => v,
                    Err(AppError::AuthRequired) => {
                        send_auth_required_card(state, chat_id, thread_id, Some(msg.message_id))
                            .await?;
                        return Ok(CommandDispatch::Handled);
                    }
                    Err(e) => return Err(e),
                };
                match set_session_config_with_recovery(
                    state,
                    &mut binding,
                    config_id,
                    &resolved_val,
                )
                .await
                {
                    Ok(_) => {}
                    Err(AppError::AuthRequired) => {
                        send_auth_required_card(state, chat_id, thread_id, Some(msg.message_id))
                            .await?;
                        return Ok(CommandDispatch::Handled);
                    }
                    Err(e) => return Err(e),
                }
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "✅ Set <code>{config_id}</code> → <code>{}</code>",
                        escape_html(&resolved_val)
                    ),
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            }
            let sid = match ensure_session_for_binding(state, &mut binding).await {
                Ok(s) => s,
                Err(AppError::AuthRequired) => {
                    send_auth_required_card(state, chat_id, thread_id, Some(msg.message_id))
                        .await?;
                    return Ok(CommandDispatch::Handled);
                }
                Err(e) => return Err(e),
            };
            let opt = {
                let guard = state.sessions.lock().await;
                guard
                    .get(&sid)
                    .and_then(|m| m.config_options.iter().find(|o| o.id == config_id).cloned())
            };
            match opt {
                Some(o) if !o.options.is_empty() => {
                    let prefix = match config_id {
                        "model" => "model",
                        "thought_level" => "effort",
                        _ => "mode",
                    };
                    let markup = render_config_keyboard(&o, prefix);
                    let txt = format!(
                        "<b>Select {}</b>\nCurrent: <code>{}</code>",
                        escape_html(&o.name),
                        escape_html(&o.current_value)
                    );
                    send_ephemeral_html(
                        state,
                        &binding,
                        chat_id,
                        thread_id,
                        Some(msg.message_id),
                        &txt,
                        Some(markup),
                        EphemeralKind::Picker,
                    )
                    .await?;
                }
                _ => {
                    send_ephemeral_html(
                        state,
                        &binding,
                        chat_id,
                        thread_id,
                        Some(msg.message_id),
                        &format!("ℹ️ No interactive choices exposed for <code>{config_id}</code>."),
                        None,
                        EphemeralKind::Confirmation,
                    )
                    .await?;
                }
            }
            Ok(CommandDispatch::Handled)
        }
        "context" => {
            let bar = if let Some(sid) = &binding.session_id {
                let guard = state.sessions.lock().await;
                guard
                    .get(sid)
                    .map(|m| format_context_bar(m.context_used, m.context_size))
                    .unwrap_or_else(|| format_context_bar(0, 0))
            } else {
                format_context_bar(0, 0)
            };
            send_ephemeral_html(
                state,
                &binding,
                chat_id,
                thread_id,
                Some(msg.message_id),
                &format!("<b>📊 Context Window</b>\n{bar}"),
                None,
                EphemeralKind::ReadOnlyCard,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "cwd" => {
            if args.is_empty() {
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "📂 <b>Active CWD:</b> <code>{}</code>",
                        escape_html(&binding.cwd)
                    ),
                    None,
                    EphemeralKind::ReadOnlyCard,
                )
                .await?;
            } else {
                cancel_active_turn_for_topic(state, chat_id, thread_key).await;
                let target = resolve_dir_path(Path::new(&binding.cwd), args)?;
                binding.cwd = target.to_string_lossy().into_owned();
                if let Some(old_sid) = binding.session_id.take() {
                    let _ = state.acp.close_session(&old_sid).await;
                    state.evict_session(&old_sid).await;
                }
                state
                    .binding_sessions
                    .lock()
                    .await
                    .remove(&(chat_id, thread_key));
                state.storage.save_binding(&binding)?;
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "📂 <b>CWD updated:</b> <code>{}</code>\n<i>Next message starts an agy session here.</i>",
                        escape_html(&binding.cwd)
                    ),
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
            }
            Ok(CommandDispatch::Handled)
        }
        "adddir" => {
            if args.is_empty() {
                let list = if binding.extra_dirs.is_empty() {
                    "none".to_owned()
                } else {
                    binding.extra_dirs.join(", ")
                };
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!("📁 <b>Extra Dirs:</b> <code>{}</code>", escape_html(&list)),
                    None,
                    EphemeralKind::ReadOnlyCard,
                )
                .await?;
            } else {
                cancel_active_turn_for_topic(state, chat_id, thread_key).await;
                let target = resolve_dir_path(Path::new(&binding.cwd), args)?;
                let target_s = target.to_string_lossy().into_owned();
                if !binding.extra_dirs.contains(&target_s) {
                    binding.extra_dirs.push(target_s.clone());
                }
                if let Some(old_sid) = binding.session_id.take() {
                    let _ = state.acp.close_session(&old_sid).await;
                    state.evict_session(&old_sid).await;
                }
                state
                    .binding_sessions
                    .lock()
                    .await
                    .remove(&(chat_id, thread_key));
                state.storage.save_binding(&binding)?;
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "📁 Added workspace directory: <code>{}</code>.",
                        escape_html(&target_s)
                    ),
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
            }
            Ok(CommandDispatch::Handled)
        }
        "verbose" => {
            if args.is_empty() {
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "🔊 Current verbosity: <code>{}</code>\nUsage: <code>/verbose [low|medium|high]</code>",
                        binding.verbosity.as_str()
                    ),
                    None,
                    EphemeralKind::ReadOnlyCard,
                )
                .await?;
            } else {
                binding.verbosity = Verbosity::from_str(args)?;
                state.storage.save_binding(&binding)?;
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "✅ Verbosity set to <code>{}</code>",
                        binding.verbosity.as_str()
                    ),
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
            }
            Ok(CommandDispatch::Handled)
        }
        "table" => {
            if args.is_empty() {
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "📊 Current table mode: <code>{}</code>\nUsage: <code>/table [rich|auto|box|cards|image]</code>",
                        binding.table_mode.as_str()
                    ),
                    None,
                    EphemeralKind::ReadOnlyCard,
                )
                .await?;
            } else {
                binding.table_mode = TableMode::from_str(args)?;
                state.storage.save_binding(&binding)?;
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "✅ Table mode set to <code>{}</code>",
                        binding.table_mode.as_str()
                    ),
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
            }
            Ok(CommandDispatch::Handled)
        }
        "permissions" => {
            if args.is_empty() {
                let markup = InlineKeyboardMarkup {
                    inline_keyboard: vec![vec![
                        InlineKeyboardButton::callback("🛡 Auto", "cb:perm_policy:auto"),
                        InlineKeyboardButton::callback(
                            "🔐 Interactive",
                            "cb:perm_policy:interactive",
                        ),
                        InlineKeyboardButton::callback("⚡ Full Access", "cb:perm_policy:full"),
                    ]],
                };
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "🔐 <b>Permission Policy:</b> <code>{}</code>",
                        binding.permission_policy.as_str()
                    ),
                    Some(markup),
                    EphemeralKind::Picker,
                )
                .await?;
            } else {
                let policy = PermissionPolicy::from_str(args)?;
                apply_permission_policy(state, &mut binding, policy, user_id).await?;
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "✅ Permission policy set to <code>{}</code>",
                        policy.as_str()
                    ),
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
            }
            Ok(CommandDispatch::Handled)
        }
        "diff" => {
            track_and_prune_message(state, chat_id, thread_key, msg.message_id, "user", false)
                .await;
            let diff_args: Vec<&str> = if args.is_empty() {
                vec!["diff"]
            } else {
                let mut v = vec!["diff"];
                v.extend(args.split_whitespace());
                v
            };
            let _bridge_job = crate::app::state::BridgeJobGuard::acquire(state);
            let (_, stat) = run_host_command(
                Path::new(&binding.cwd),
                "git",
                &["diff", "--stat"],
                15,
                &state.redactor,
            )
            .await?;
            let (_, full) = run_host_command(
                Path::new(&binding.cwd),
                "git",
                &diff_args,
                15,
                &state.redactor,
            )
            .await?;
            if full.trim().is_empty() && stat.trim().is_empty() {
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "ℹ️ Working tree has no uncommitted diff.",
                    None,
                )
                .await?;
            } else if full.len() > 3200 {
                let summary = format!(
                    "<b>📝 Git Diff Summary</b>\n<pre>{}</pre>",
                    escape_html(stat.trim())
                );
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &summary,
                    None,
                )
                .await?;
                let doc_msg = state
                    .tg
                    .send_document(
                        chat_id,
                        thread_id,
                        Some(msg.message_id),
                        "changes.diff",
                        full.into_bytes(),
                        Some("Full git diff patch"),
                    )
                    .await?;
                track_and_prune_message(
                    state,
                    chat_id,
                    thread_key,
                    doc_msg.message_id,
                    "assistant",
                    false,
                )
                .await;
            } else {
                let body = format!(
                    "<b>📝 Git Diff</b>\n<pre><code class=\"language-diff\">{}</code></pre>",
                    escape_html(full.trim())
                );
                send_html(state, chat_id, thread_id, Some(msg.message_id), &body, None).await?;
            }
            Ok(CommandDispatch::Handled)
        }
        "project" | "topic" => {
            if args.is_empty() {
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "Usage: <code>/project &lt;name_or_path&gt; [path]</code>",
                    None,
                    EphemeralKind::ReadOnlyCard,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            }
            let (raw_name, target_cwd) = resolve_project_target(
                &state.config.agy.default_cwd,
                Path::new(&binding.cwd),
                args,
            );
            let topic_name: String = raw_name.trim().chars().take(128).collect();
            if topic_name.is_empty() {
                return Err(AppError::Config("topic name cannot be empty".to_owned()));
            }
            let created = state
                .tg
                .create_forum_topic(chat_id, &topic_name, None, None)
                .await?;
            let mut topic_binding = load_binding(state, chat_id, created.message_thread_id).await?;
            topic_binding.cwd = target_cwd.clone();
            topic_binding.session_id = None;
            topic_binding.topic_name = Some(topic_name.clone());
            topic_binding.topic_name_implicit = false;
            state.storage.save_binding(&topic_binding)?;
            let _ = state.storage.record_audit(
                user_id,
                chat_id,
                "project_topic_create",
                &format!(
                    "thread={} name={} cwd={target_cwd}",
                    created.message_thread_id, topic_name
                ),
            );
            let _ = send_html(
                state,
                chat_id,
                Some(created.message_thread_id),
                None,
                &format!(
                    "<h3>📁 Project: {}</h3><p><b>CWD:</b> <code>{}</code><br/><i>Isolated agy session ready in this topic.</i></p>",
                    escape_html(&topic_name),
                    escape_html(&target_cwd)
                ),
                None,
            )
            .await;
            send_ephemeral_html(
                state,
                &binding,
                chat_id,
                thread_id,
                Some(msg.message_id),
                &format!(
                    "<p>✅ Created project topic <b>{}</b> (id <code>{}</code>)<br/><b>CWD:</b> <code>{}</code></p>",
                    escape_html(&topic_name),
                    created.message_thread_id,
                    escape_html(&target_cwd)
                ),
                None,
                EphemeralKind::Confirmation,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "rename" => {
            if let Some(tid) = thread_id {
                if args.trim().is_empty() {
                    let markup = InlineKeyboardMarkup {
                        inline_keyboard: vec![vec![InlineKeyboardButton::callback(
                            "❌ Cancel",
                            "cb:rename_cancel",
                        )]],
                    };
                    let prompt_msg = send_ephemeral_html(
                        state,
                        &binding,
                        chat_id,
                        thread_id,
                        Some(msg.message_id),
                        "<p>✏️ <b>Rename Topic</b><br/>Send the new topic name as your next message.</p>",
                        Some(markup),
                        EphemeralKind::Picker,
                    )
                    .await?;
                    state.awaiting_rename.lock().await.insert(
                        (chat_id, thread_key),
                        AwaitingRename {
                            target_thread_id: tid,
                            prompt_msg_id: prompt_msg.message_id,
                            trigger_msg_id: Some(msg.message_id),
                            started_at: Instant::now(),
                        },
                    );
                    return Ok(CommandDispatch::Handled);
                }
                let clean = apply_topic_rename(state, chat_id, tid, args, user_id).await?;
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!("✅ Topic renamed to <b>{}</b>", escape_html(&clean)),
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            }
            if let Some((tid_s, rest)) = args.trim().split_once(char::is_whitespace)
                && let Ok(target_tid) = tid_s.parse::<i64>()
                && target_tid > 0
                && !rest.trim().is_empty()
            {
                let clean = apply_topic_rename(state, chat_id, target_tid, rest, user_id).await?;
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "✅ Topic #<code>{target_tid}</code> renamed to <b>{}</b>",
                        escape_html(&clean)
                    ),
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            }
            send_ephemeral_html(
                state,
                &binding,
                chat_id,
                thread_id,
                Some(msg.message_id),
                "ℹ️ Run <code>/rename &lt;name&gt;</code> inside a topic, or <code>/rename &lt;thread_id&gt; &lt;name&gt;</code> from General (use <code>/topics</code> to view IDs).",
                None,
                EphemeralKind::ReadOnlyCard,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "deltopic" => {
            if let Some(tid) = thread_id {
                let _ = state.tg.delete_message(chat_id, msg.message_id).await;
                apply_topic_delete(state, chat_id, tid, user_id).await?;
                return Ok(CommandDispatch::Handled);
            }
            if let Ok(target_tid) = args.trim().parse::<i64>()
                && target_tid > 0
            {
                apply_topic_delete(state, chat_id, target_tid, user_id).await?;
                send_ephemeral_html(
                    state,
                    &binding,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!("🗑 Topic #<code>{target_tid}</code> deleted."),
                    None,
                    EphemeralKind::Confirmation,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            }
            send_ephemeral_html(
                state,
                &binding,
                chat_id,
                thread_id,
                Some(msg.message_id),
                "ℹ️ Run <code>/deltopic</code> inside a project topic to delete it, or <code>/deltopic &lt;thread_id&gt;</code> from General.",
                None,
                EphemeralKind::ReadOnlyCard,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "file" => {
            track_and_prune_message(state, chat_id, thread_key, msg.message_id, "user", false)
                .await;
            if args.is_empty() {
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "Usage: <code>/file [--photo|--video|--audio|--voice|--animation|--doc] &lt;path&gt;</code>",
                    None,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            }
            let (kind, path_arg) = parse_file_cmd_args(args);
            if path_arg.is_empty() {
                return Err(AppError::Config("missing file path after flag".to_owned()));
            }
            let path = resolve_export_path(Path::new(&binding.cwd), path_arg)?;
            let cap = format!("<code>{}</code>", escape_html(&path.to_string_lossy()));
            let (sent_mid, _, _) = crate::ipc::deliver_file_to_telegram(
                &*state.tg,
                chat_id,
                thread_id,
                Some(msg.message_id),
                &path,
                kind,
                Some(cap),
                false,
                state.config.storage.max_send_file_mb,
            )
            .await?;
            track_and_prune_message(state, chat_id, thread_key, sent_mid, "assistant", false).await;
            Ok(CommandDispatch::Handled)
        }
        "shell" => {
            track_and_prune_message(state, chat_id, thread_key, msg.message_id, "user", false)
                .await;
            if args.is_empty() {
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "Usage: <code>/shell &lt;command&gt;</code> or <code>!&lt;command&gt;</code>",
                    None,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            }
            let safe_cmd = state.redactor.redact(args);
            let _ = state
                .storage
                .record_audit(user_id, chat_id, "direct_shell", &safe_cmd);
            let _bridge_job = crate::app::state::BridgeJobGuard::acquire(state);
            let (code, output) = run_host_command(
                Path::new(&binding.cwd),
                "bash",
                &["-lc", args],
                60,
                &state.redactor,
            )
            .await?;
            let clipped: String = output.chars().take(3400).collect();
            let body = if clipped.trim().is_empty() {
                format!(
                    "<code>$ {}</code>\n<i>Exit code: {code} (no output)</i>",
                    escape_html(&safe_cmd)
                )
            } else {
                format!(
                    "<code>$ {}</code>\n<pre>{}</pre>\n<i>Exit code: {code}</i>",
                    escape_html(&safe_cmd),
                    escape_html(&clipped)
                )
            };
            send_html(state, chat_id, thread_id, Some(msg.message_id), &body, None).await?;
            Ok(CommandDispatch::Handled)
        }
        "status" => {
            let (model_lbl, effort_lbl, mode_lbl) = if let Some(sid) = &binding.session_id {
                let guard = state.sessions.lock().await;
                guard
                    .get(sid)
                    .map(|m| {
                        (
                            m.display_model().to_owned(),
                            m.display_effort().map(ToOwned::to_owned),
                            m.display_mode().to_owned(),
                        )
                    })
                    .unwrap_or_else(|| ("default".to_owned(), None, "default".to_owned()))
            } else {
                ("none".to_owned(), None, "default".to_owned())
            };
            let auto_del = effective_auto_delete_secs(state, &binding);
            let msg_limit = effective_max_messages(state, &binding);
            let msg_count = state
                .storage
                .count_topic_messages(chat_id, thread_key)
                .unwrap_or(0);
            let ingress_summary = state.webhook_status.lock().await.format_summary();
            let lease_summary = state.lease_status.lock().await.format_summary();
            let txt = collect_host_status(
                &state.acp,
                &binding,
                &model_lbl,
                effort_lbl.as_deref(),
                &mode_lbl,
                auto_del,
                msg_count,
                msg_limit,
                &ingress_summary,
                &lease_summary,
            )
            .await;
            send_ephemeral_html(
                state,
                &binding,
                chat_id,
                thread_id,
                Some(msg.message_id),
                &txt,
                None,
                EphemeralKind::ReadOnlyCard,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "mcp" | "plugins" | "usage" => {
            let agy_bin = state.config.agy.binary.to_string_lossy().into_owned();
            let (title, sub_args): (&str, Vec<&str>) = match cmd {
                "mcp" => ("🔌 MCP Servers", vec!["mcp", "list"]),
                "plugins" => ("🧩 Installed Plugins", vec!["plugin", "list"]),
                _ => ("📈 agy Usage / Quota", vec!["-p=/usage"]),
            };
            let _bridge_job = crate::app::state::BridgeJobGuard::acquire(state);
            let (_, out) = run_host_command(
                Path::new(&binding.cwd),
                &agy_bin,
                &sub_args,
                20,
                &state.redactor,
            )
            .await?;
            let html = if cmd == "usage" {
                crate::app::commands::format_usage_html(&out)
            } else {
                let clipped: String = out.chars().take(3400).collect();
                format!("<b>{title}</b>\n<pre>{}</pre>", escape_html(clipped.trim()))
            };
            send_ephemeral_html(
                state,
                &binding,
                chat_id,
                thread_id,
                Some(msg.message_id),
                &html,
                None,
                EphemeralKind::ReadOnlyCard,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "audit" => {
            let entries = state.storage.recent_audit(15)?;
            let lines: Vec<String> = entries
                .into_iter()
                .map(|e| {
                    format!(
                        "{} [u:{}] {}: {}",
                        e.ts.chars().take(19).collect::<String>(),
                        e.user_id,
                        e.event_type,
                        e.detail
                    )
                })
                .collect();
            let body = if lines.is_empty() {
                "No audit entries.".to_owned()
            } else {
                lines.join("\n")
            };
            send_ephemeral_html(
                state,
                &binding,
                chat_id,
                thread_id,
                Some(msg.message_id),
                &format!(
                    "<b>🛡 Recent Security Audit</b>\n<pre>{}</pre>",
                    escape_html(&body)
                ),
                None,
                EphemeralKind::ReadOnlyCard,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        _ => {
            let session_cmd = if let Some(sid) = &binding.session_id {
                let guard = state.sessions.lock().await;
                guard.get(sid).and_then(|m| {
                    m.available_commands
                        .iter()
                        .find(|c| normalize_tg_command_name(&c.name) == cmd || c.name == cmd)
                        .map(|c| c.name.clone())
                })
            } else {
                None
            };
            let resolved = match session_cmd {
                Some(name) => name,
                None => state
                    .known_agy_commands
                    .lock()
                    .await
                    .iter()
                    .find(|c| normalize_tg_command_name(&c.name) == cmd || c.name == cmd)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| cmd.to_owned()),
            };
            let prompt_line = if args.is_empty() {
                format!("/{resolved}")
            } else {
                format!("/{resolved} {args}")
            };
            Ok(CommandDispatch::ForwardToAgy(prompt_line))
        }
    }
}

async fn resolve_config_arg<T: TelegramApi + 'static>(
    state: &EngineState<T>,
    binding: &mut crate::storage::BindingRecord,
    config_id: &str,
    raw_arg: &str,
) -> Result<String, AppError> {
    let trimmed = raw_arg.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let sid = ensure_session_for_binding(state, binding).await?;
    let opt = {
        let guard = state.sessions.lock().await;
        guard
            .get(&sid)
            .and_then(|m| m.config_options.iter().find(|o| o.id == config_id).cloned())
    };
    let Some(opt) = opt else {
        return Ok(trimmed.to_owned());
    };
    if let Some(c) = opt
        .options
        .iter()
        .find(|c| c.value.eq_ignore_ascii_case(trimmed) || c.name.eq_ignore_ascii_case(trimmed))
    {
        return Ok(c.value.clone());
    }
    if let Ok(idx) = trimmed.parse::<usize>()
        && idx >= 1
        && idx <= opt.options.len()
    {
        return Ok(opt.options[idx - 1].value.clone());
    }
    let lower = trimmed.to_ascii_lowercase();
    let matches: Vec<&str> = opt
        .options
        .iter()
        .filter(|c| {
            c.value.to_ascii_lowercase().contains(&lower)
                || c.name.to_ascii_lowercase().contains(&lower)
        })
        .map(|c| c.value.as_str())
        .collect();
    if matches.len() == 1 {
        return Ok(matches[0].to_owned());
    }
    Ok(trimmed.to_owned())
}

fn parse_autodelete_arg(raw: &str) -> Result<u64, AppError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if matches!(trimmed.as_str(), "off" | "disable" | "none" | "0") {
        return Ok(0);
    }
    let clean = trimmed.trim_end_matches('s');
    let secs = clean
        .parse::<u64>()
        .map_err(|_| AppError::Config(format!("invalid auto-delete duration: {raw}")))?;
    if secs > 3600 {
        return Err(AppError::Config(
            "auto-delete duration max is 3600s".to_owned(),
        ));
    }
    Ok(secs)
}

fn parse_msglimit_arg(raw: &str) -> Result<usize, AppError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if matches!(trimmed.as_str(), "off" | "unlimited" | "none" | "0") {
        return Ok(0);
    }
    let cap = trimmed
        .parse::<usize>()
        .map_err(|_| AppError::Config(format!("invalid message limit: {raw}")))?;
    if !(10..=10_000).contains(&cap) {
        return Err(AppError::Config(
            "message limit must be 0 (unlimited) or between 10 and 10000".to_owned(),
        ));
    }
    Ok(cap)
}

fn resolve_dir_path(base: &Path, input: &str) -> Result<std::path::PathBuf, AppError> {
    let p = Path::new(input.trim());
    let cand = if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    };
    let canon = std::fs::canonicalize(&cand).map_err(|e| {
        AppError::Config(format!(
            "directory '{}' not accessible: {e}",
            cand.display()
        ))
    })?;
    if !canon.is_dir() {
        return Err(AppError::Config(format!(
            "not a directory: {}",
            canon.display()
        )));
    }
    Ok(canon)
}

fn parse_file_cmd_args(raw: &str) -> (crate::telegram::types::MediaKind, &str) {
    let trimmed = raw.trim();
    if let Some((first, rest)) = trimmed.split_once(char::is_whitespace)
        && first.starts_with("--")
    {
        let kind = crate::telegram::types::MediaKind::from_str_lossy(first.trim_start_matches('-'));
        return (kind, rest.trim());
    }
    (crate::telegram::types::MediaKind::Auto, trimmed)
}

fn resolve_project_target(default_cwd: &Path, current_cwd: &Path, args: &str) -> (String, String) {
    let trimmed = args.trim();
    if let Some((first, second)) = trimmed.split_once(char::is_whitespace) {
        let cand_path = second.trim();
        if let Ok(resolved) = resolve_dir_path(current_cwd, cand_path)
            .or_else(|_| resolve_dir_path(default_cwd, cand_path))
        {
            return (
                first.trim().to_owned(),
                resolved.to_string_lossy().into_owned(),
            );
        }
    }
    if let Ok(resolved) =
        resolve_dir_path(current_cwd, trimmed).or_else(|_| resolve_dir_path(default_cwd, trimmed))
    {
        let name = resolved
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(trimmed)
            .to_owned();
        return (name, resolved.to_string_lossy().into_owned());
    }
    if !trimmed.contains('/') && !trimmed.contains('\\') && !trimmed.starts_with('.') {
        let sub = default_cwd.join(trimmed);
        if let Ok(canon) = std::fs::canonicalize(&sub)
            && canon.is_dir()
        {
            return (trimmed.to_owned(), canon.to_string_lossy().into_owned());
        }
    }
    (
        trimmed.to_owned(),
        current_cwd.to_string_lossy().into_owned(),
    )
}
