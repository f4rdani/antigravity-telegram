use crate::app::auth_flow::{
    ensure_session_for_binding, load_binding, send_auth_required_card, send_html,
    start_google_login,
};
use crate::app::callbacks::apply_permission_policy;
use crate::app::commands::{
    collect_host_status, normalize_tg_command_name, render_config_keyboard, render_help_html,
    render_resume_keyboard, run_host_command,
};
use crate::app::state::EngineState;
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

pub enum CommandDispatch {
    Handled,
    ForwardToAgy(String),
}

pub async fn handle_bridge_command<T: TelegramApi>(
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
            send_html(state, chat_id, thread_id, Some(msg.message_id), &help, None).await?;
            Ok(CommandDispatch::Handled)
        }
        "login" | "auth" => {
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
                .awaiting_auth
                .lock()
                .await
                .remove(&(chat_id, thread_key))
            {
                pending.login_session.cancel().await;
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "⏹ Login cancelled.",
                    None,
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
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "⏹ Interrupt signal sent to active turn.",
                    None,
                )
                .await?;
            } else {
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "ℹ️ No active turn is currently running.",
                    None,
                )
                .await?;
            }
            Ok(CommandDispatch::Handled)
        }
        "new" | "clear" => {
            if !args.is_empty() {
                let target = resolve_dir_path(Path::new(&binding.cwd), args)?;
                binding.cwd = target.to_string_lossy().into_owned();
            }
            if let Some(old_sid) = binding.session_id.take() {
                let _ = state.acp.close_session(&old_sid).await;
                state.sessions.lock().await.remove(&old_sid);
            }
            state.storage.save_binding(&binding)?;
            match ensure_session_for_binding(state, &mut binding).await {
                Ok(new_sid) => {
                    send_html(
                        state,
                        chat_id,
                        thread_id,
                        Some(msg.message_id),
                        &format!(
                            "✨ <b>New session started</b>\n• ID: <code>{}</code>\n• CWD: <code>{}</code>",
                            escape_html(&new_sid),
                            escape_html(&binding.cwd)
                        ),
                        None,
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
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "ℹ️ No saved sessions found.",
                    None,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            }
            let (text, markup) = render_resume_keyboard(&list.sessions, 0);
            send_html(
                state,
                chat_id,
                thread_id,
                Some(msg.message_id),
                &text,
                Some(markup),
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "model" | "effort" | "thinking" | "mode" => {
            let sid = match ensure_session_for_binding(state, &mut binding).await {
                Ok(s) => s,
                Err(AppError::AuthRequired) => {
                    send_auth_required_card(state, chat_id, thread_id, Some(msg.message_id))
                        .await?;
                    return Ok(CommandDispatch::Handled);
                }
                Err(e) => return Err(e),
            };
            let config_id = match cmd {
                "model" => "model",
                "effort" | "thinking" => "thought_level",
                _ => "mode",
            };
            if !args.is_empty() {
                let res = state.acp.set_config_option(&sid, config_id, args).await?;
                if let Some(meta) = state.sessions.lock().await.get_mut(&sid) {
                    meta.apply_config_options(res.config_options);
                }
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "✅ Set <code>{config_id}</code> → <code>{}</code>",
                        escape_html(args)
                    ),
                    None,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            }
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
                    send_html(
                        state,
                        chat_id,
                        thread_id,
                        Some(msg.message_id),
                        &txt,
                        Some(markup),
                    )
                    .await?;
                }
                _ => {
                    send_html(
                        state,
                        chat_id,
                        thread_id,
                        Some(msg.message_id),
                        &format!("ℹ️ No interactive choices exposed for <code>{config_id}</code>."),
                        None,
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
            send_html(
                state,
                chat_id,
                thread_id,
                Some(msg.message_id),
                &format!("<b>📊 Context Window</b>\n{bar}"),
                None,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "cwd" => {
            if args.is_empty() {
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "📂 <b>Active CWD:</b> <code>{}</code>",
                        escape_html(&binding.cwd)
                    ),
                    None,
                )
                .await?;
            } else {
                let target = resolve_dir_path(Path::new(&binding.cwd), args)?;
                binding.cwd = target.to_string_lossy().into_owned();
                if let Some(old_sid) = binding.session_id.take() {
                    let _ = state.acp.close_session(&old_sid).await;
                    state.sessions.lock().await.remove(&old_sid);
                }
                state.storage.save_binding(&binding)?;
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "📂 <b>CWD updated:</b> <code>{}</code>\n<i>Next message starts an agy session here.</i>",
                        escape_html(&binding.cwd)
                    ),
                    None,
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
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!("📁 <b>Extra Dirs:</b> <code>{}</code>", escape_html(&list)),
                    None,
                )
                .await?;
            } else {
                let target = resolve_dir_path(Path::new(&binding.cwd), args)?;
                let target_s = target.to_string_lossy().into_owned();
                if !binding.extra_dirs.contains(&target_s) {
                    binding.extra_dirs.push(target_s.clone());
                }
                if let Some(old_sid) = binding.session_id.take() {
                    let _ = state.acp.close_session(&old_sid).await;
                }
                state.storage.save_binding(&binding)?;
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "📁 Added workspace directory: <code>{}</code>.",
                        escape_html(&target_s)
                    ),
                    None,
                )
                .await?;
            }
            Ok(CommandDispatch::Handled)
        }
        "verbose" => {
            if args.is_empty() {
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "🔊 Current verbosity: <code>{}</code>\nUsage: <code>/verbose [low|medium|high]</code>",
                        binding.verbosity.as_str()
                    ),
                    None,
                )
                .await?;
            } else {
                binding.verbosity = Verbosity::from_str(args)?;
                state.storage.save_binding(&binding)?;
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "✅ Verbosity set to <code>{}</code>",
                        binding.verbosity.as_str()
                    ),
                    None,
                )
                .await?;
            }
            Ok(CommandDispatch::Handled)
        }
        "table" => {
            if args.is_empty() {
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "📊 Current table mode: <code>{}</code>\nUsage: <code>/table [rich|auto|box|cards|image]</code>",
                        binding.table_mode.as_str()
                    ),
                    None,
                )
                .await?;
            } else {
                binding.table_mode = TableMode::from_str(args)?;
                state.storage.save_binding(&binding)?;
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "✅ Table mode set to <code>{}</code>",
                        binding.table_mode.as_str()
                    ),
                    None,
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
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "🔐 <b>Permission Policy:</b> <code>{}</code>",
                        binding.permission_policy.as_str()
                    ),
                    Some(markup),
                )
                .await?;
            } else {
                let policy = PermissionPolicy::from_str(args)?;
                apply_permission_policy(state, &mut binding, policy, user_id).await?;
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    &format!(
                        "✅ Permission policy set to <code>{}</code>",
                        policy.as_str()
                    ),
                    None,
                )
                .await?;
            }
            Ok(CommandDispatch::Handled)
        }
        "diff" => {
            let diff_args: Vec<&str> = if args.is_empty() {
                vec!["diff"]
            } else {
                let mut v = vec!["diff"];
                v.extend(args.split_whitespace());
                v
            };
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
                state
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
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "Usage: <code>/project &lt;name_or_path&gt; [path]</code>",
                    None,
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
            let _bot_user = state.bot_username.lock().await.clone();
            send_html(
                state,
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
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "rename" => {
            let Some(tid) = thread_id else {
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "ℹ️ Run <code>/rename &lt;name&gt;</code> inside a project topic.",
                    None,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            };
            let new_name: String = args.trim().chars().take(128).collect();
            if new_name.is_empty() {
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "Usage: <code>/rename &lt;name&gt;</code>",
                    None,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            }
            state
                .tg
                .edit_forum_topic(chat_id, tid, Some(&new_name), None)
                .await?;
            binding.topic_name = Some(new_name.clone());
            binding.topic_name_implicit = false;
            state.storage.save_binding(&binding)?;
            send_html(
                state,
                chat_id,
                thread_id,
                Some(msg.message_id),
                &format!("✅ Topic renamed to <b>{}</b>", escape_html(&new_name)),
                None,
            )
            .await?;
            Ok(CommandDispatch::Handled)
        }
        "deltopic" => {
            let Some(tid) = thread_id else {
                send_html(
                    state,
                    chat_id,
                    thread_id,
                    Some(msg.message_id),
                    "ℹ️ Run <code>/deltopic</code> inside a project topic to delete it.",
                    None,
                )
                .await?;
                return Ok(CommandDispatch::Handled);
            };
            if let Some(turn) = state
                .active_turns
                .lock()
                .await
                .get(&(chat_id, thread_key))
                .cloned()
            {
                turn.cancel_requested.store(true, Ordering::SeqCst);
                let _ = state.acp.cancel(&turn.session_id).await;
                state
                    .permissions
                    .cancel_for_session(state.tg.as_ref(), &state.acp, &turn.session_id)
                    .await;
            }
            if let Some(sid) = binding.session_id.take() {
                let _ = state.acp.close_session(&sid).await;
                state.sessions.lock().await.remove(&sid);
            }
            state
                .binding_sessions
                .lock()
                .await
                .remove(&(chat_id, thread_key));
            state.storage.delete_binding(chat_id, thread_key)?;
            let _ = state.storage.record_audit(
                user_id,
                chat_id,
                "project_topic_delete",
                &format!("thread={tid}"),
            );
            state.tg.delete_forum_topic(chat_id, tid).await?;
            Ok(CommandDispatch::Handled)
        }
        "file" => {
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
            crate::ipc::deliver_file_to_telegram(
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
            Ok(CommandDispatch::Handled)
        }
        "shell" => {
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
            let (model_lbl, mode_lbl) = if let Some(sid) = &binding.session_id {
                let guard = state.sessions.lock().await;
                guard
                    .get(sid)
                    .map(|m| (m.display_model().to_owned(), m.display_mode().to_owned()))
                    .unwrap_or_else(|| ("default".to_owned(), "default".to_owned()))
            } else {
                ("none".to_owned(), "default".to_owned())
            };
            let txt = collect_host_status(&state.acp, &binding, &model_lbl, &mode_lbl).await;
            send_html(state, chat_id, thread_id, Some(msg.message_id), &txt, None).await?;
            Ok(CommandDispatch::Handled)
        }
        "mcp" | "plugins" | "usage" => {
            let agy_bin = state.config.agy.binary.to_string_lossy().into_owned();
            let (title, sub_args): (&str, Vec<&str>) = match cmd {
                "mcp" => ("🔌 MCP Servers", vec!["mcp", "list"]),
                "plugins" => ("🧩 Installed Plugins", vec!["plugin", "list"]),
                _ => ("📈 agy Usage / Quota", vec!["-p=/usage"]),
            };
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
            send_html(state, chat_id, thread_id, Some(msg.message_id), &html, None).await?;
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
            send_html(
                state,
                chat_id,
                thread_id,
                Some(msg.message_id),
                &format!(
                    "<b>🛡 Recent Security Audit</b>\n<pre>{}</pre>",
                    escape_html(&body)
                ),
                None,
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
