use crate::acp::protocol::{ConfigOption, ContentBlock, SessionUpdate};
use crate::app::auth_flow::{ensure_session_for_binding, load_binding, send_html_raw};
use crate::app::ephemeral::{
    EphemeralKind, effective_auto_delete_secs, effective_max_messages, prune_topic_if_needed,
    resolve_ephemeral_ttl, send_ephemeral_html, with_ephemeral_controls,
};
use crate::app::state::{ActiveTurnEntry, EngineState};
use crate::app::turn_runner::{TopicWorkerGuard, release_worker_or_drain_queue};
use crate::config::{PermissionPolicy, TableMode, Verbosity};
use crate::error::AppError;
use crate::markdown::{escape_html, format_tokens};
use crate::storage::BindingRecord;
use crate::telegram::api::TelegramApi;
use crate::telegram::types::{
    EditRichMessageParams, InlineKeyboardButton, InlineKeyboardMarkup, InputRichMessage,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;

pub async fn build_settings_home<T: TelegramApi + 'static>(
    state: &EngineState<T>,
    binding: &BindingRecord,
) -> (String, InlineKeyboardMarkup) {
    let (model_lbl, effort_lbl, mode_lbl) = if let Some(sid) = &binding.session_id {
        let guard = state.sessions.lock().await;
        guard
            .get(sid)
            .map(|m| {
                (
                    m.display_model().to_owned(),
                    m.display_effort().unwrap_or("default").to_owned(),
                    m.display_mode().to_owned(),
                )
            })
            .unwrap_or_else(|| {
                (
                    "default".to_owned(),
                    "default".to_owned(),
                    "default".to_owned(),
                )
            })
    } else {
        (
            "not started".to_owned(),
            "default".to_owned(),
            "default".to_owned(),
        )
    };
    let auto_del = effective_auto_delete_secs(state, binding);
    let auto_del_str = if auto_del == 0 {
        "off".to_owned()
    } else {
        format!("{auto_del}s")
    };
    let max_msgs = effective_max_messages(state, binding);
    let cur_msgs = state
        .storage
        .count_topic_messages(binding.chat_id, binding.thread_id)
        .unwrap_or(0);
    let cap_str = if max_msgs == 0 {
        format!("{cur_msgs} / unlimited")
    } else {
        format!("{cur_msgs} / {max_msgs}")
    };
    let topic_label = if binding.thread_id == 0 {
        "All Messages (General)"
    } else {
        binding
            .topic_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Unnamed Topic")
    };

    let html = format!(
        "<h3>⚙️ Settings</h3>\
        <table bordered striped>\
        <tr><th>Setting</th><th>Value</th></tr>\
        <tr><td><b>Topic</b></td><td>{}</td></tr>\
        <tr><td><b>Model</b></td><td><code>{}</code></td></tr>\
        <tr><td><b>Effort</b></td><td><code>{}</code></td></tr>\
        <tr><td><b>Mode</b></td><td><code>{}</code></td></tr>\
        <tr><td><b>Policy</b></td><td><code>{}</code></td></tr>\
        <tr><td><b>Verbose</b></td><td><code>{}</code></td></tr>\
        <tr><td><b>Table</b></td><td><code>{}</code></td></tr>\
        <tr><td><b>Auto-Delete</b></td><td><code>{}</code></td></tr>\
        <tr><td><b>Max Msgs/Topic</b></td><td><code>{}</code></td></tr>\
        </table>",
        escape_html(topic_label),
        escape_html(&model_lbl),
        escape_html(&effort_lbl),
        escape_html(&mode_lbl),
        escape_html(binding.permission_policy.as_str()),
        escape_html(binding.verbosity.as_str()),
        escape_html(binding.table_mode.as_str()),
        escape_html(&auto_del_str),
        escape_html(&cap_str),
    );

    let mut rows = vec![
        vec![
            InlineKeyboardButton::callback("🤖 Model", "cb:set:menu:model"),
            InlineKeyboardButton::callback("🧠 Effort", "cb:set:menu:effort"),
            InlineKeyboardButton::callback("🎛 Mode", "cb:set:menu:mode"),
        ],
        vec![
            InlineKeyboardButton::callback("🔐 Policy", "cb:set:menu:perms"),
            InlineKeyboardButton::callback("📊 Table", "cb:set:menu:table"),
            InlineKeyboardButton::callback("🔊 Verbose", "cb:set:menu:verbose"),
        ],
    ];
    let mut row3 = vec![
        InlineKeyboardButton::callback("🧹 Auto-Del", "cb:set:menu:autodel"),
        InlineKeyboardButton::callback("📦 Msg Cap", "cb:set:menu:msglimit"),
    ];
    if binding.thread_id > 0 {
        row3.push(InlineKeyboardButton::callback(
            "✏️ Rename",
            format!("cb:rename_start:{}", binding.thread_id),
        ));
    }
    rows.push(row3);
    let markup = with_ephemeral_controls(
        Some(InlineKeyboardMarkup {
            inline_keyboard: rows,
        }),
        true,
    );
    (html, markup)
}

pub async fn build_settings_submenu<T: TelegramApi + 'static>(
    state: &EngineState<T>,
    binding: &mut BindingRecord,
    section: &str,
) -> Result<(String, InlineKeyboardMarkup), AppError> {
    match section {
        "model" | "effort" | "mode" => {
            let sid = ensure_session_for_binding(state, binding).await?;
            let (cfg_id, field_key, label) = match section {
                "model" => ("model", "m", "Model"),
                "effort" => ("thought_level", "e", "Thinking Effort"),
                _ => ("mode", "o", "Mode"),
            };
            let opt = {
                let guard = state.sessions.lock().await;
                guard
                    .get(&sid)
                    .and_then(|m| m.config_options.iter().find(|o| o.id == cfg_id).cloned())
            };
            let Some(opt) = opt else {
                let markup = settings_back_keyboard(vec![]);
                return Ok((
                    format!("ℹ️ No interactive choices exposed for <code>{cfg_id}</code>."),
                    markup,
                ));
            };
            let html = format!(
                "<b>Select {}</b>\nCurrent: <code>{}</code>",
                escape_html(label),
                escape_html(&opt.current_value)
            );
            let rows = render_option_rows(&opt, &format!("cb:sa:{field_key}"));
            Ok((html, settings_back_keyboard(rows)))
        }
        "perms" => {
            let cur = binding.permission_policy;
            let choices = [
                ("🛡 Auto", PermissionPolicy::Auto),
                ("🔐 Interactive", PermissionPolicy::Interactive),
                ("⚡ Full Access", PermissionPolicy::Full),
            ];
            let row = choices
                .into_iter()
                .map(|(lbl, pol)| {
                    let mark = if cur == pol { "✓ " } else { "" };
                    InlineKeyboardButton::callback(
                        format!("{mark}{lbl}"),
                        format!("cb:sa:p:{}", pol.as_str()),
                    )
                })
                .collect();
            Ok((
                format!(
                    "🔐 <b>Permission Policy</b>\nCurrent: <code>{}</code>",
                    cur.as_str()
                ),
                settings_back_keyboard(vec![row]),
            ))
        }
        "table" => {
            let cur = binding.table_mode;
            let choices = [
                TableMode::Rich,
                TableMode::Auto,
                TableMode::Box,
                TableMode::Cards,
                TableMode::Image,
            ];
            let mut rows = Vec::new();
            let mut row = Vec::new();
            for mode in choices {
                let mark = if cur == mode { "✓ " } else { "" };
                row.push(InlineKeyboardButton::callback(
                    format!("{mark}{}", mode.as_str()),
                    format!("cb:sa:t:{}", mode.as_str()),
                ));
                if row.len() == 3 {
                    rows.push(std::mem::take(&mut row));
                }
            }
            if !row.is_empty() {
                rows.push(row);
            }
            Ok((
                format!(
                    "📊 <b>Table Render Mode</b>\nCurrent: <code>{}</code>",
                    cur.as_str()
                ),
                settings_back_keyboard(rows),
            ))
        }
        "verbose" => {
            let cur = binding.verbosity;
            let choices = [Verbosity::Low, Verbosity::Medium, Verbosity::High];
            let row = choices
                .into_iter()
                .map(|v| {
                    let mark = if cur == v { "✓ " } else { "" };
                    InlineKeyboardButton::callback(
                        format!("{mark}{}", v.as_str()),
                        format!("cb:sa:v:{}", v.as_str()),
                    )
                })
                .collect();
            Ok((
                format!(
                    "🔊 <b>Response Verbosity</b>\nCurrent: <code>{}</code>",
                    cur.as_str()
                ),
                settings_back_keyboard(vec![row]),
            ))
        }
        "autodel" => {
            let cur = effective_auto_delete_secs(state, binding);
            let rows = render_autodel_rows(cur, "cb:sa:a");
            let label = if cur == 0 {
                "off".to_owned()
            } else {
                format!("{cur}s")
            };
            Ok((
                format!("🧹 <b>Auto-Delete Settings/Info</b>\nCurrent: <code>{label}</code>"),
                settings_back_keyboard(rows),
            ))
        }
        "msglimit" => {
            let cur = effective_max_messages(state, binding);
            let rows = render_msglimit_rows(cur, "cb:sa:l");
            let label = if cur == 0 {
                "unlimited".to_owned()
            } else {
                cur.to_string()
            };
            Ok((
                format!("📦 <b>Max Messages Per Topic</b>\nCurrent: <code>{label}</code>"),
                settings_back_keyboard(rows),
            ))
        }
        _ => Ok(build_settings_home(state, binding).await),
    }
}

pub fn render_autodel_rows(current: u64, prefix: &str) -> Vec<Vec<InlineKeyboardButton>> {
    let vals = [0u64, 5, 10, 20, 30, 60];
    let mut rows = Vec::new();
    let mut row = Vec::new();
    for v in vals {
        let mark = if current == v { "✓ " } else { "" };
        let lbl = if v == 0 {
            format!("{mark}Off")
        } else {
            format!("{mark}{v}s")
        };
        row.push(InlineKeyboardButton::callback(lbl, format!("{prefix}:{v}")));
        if row.len() == 3 {
            rows.push(std::mem::take(&mut row));
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

pub fn render_msglimit_rows(current: usize, prefix: &str) -> Vec<Vec<InlineKeyboardButton>> {
    let vals = [0usize, 50, 100, 200, 500];
    let mut rows = Vec::new();
    let mut row = Vec::new();
    for v in vals {
        let mark = if current == v { "✓ " } else { "" };
        let lbl = if v == 0 {
            format!("{mark}Unlimited")
        } else {
            format!("{mark}{v}")
        };
        row.push(InlineKeyboardButton::callback(lbl, format!("{prefix}:{v}")));
        if row.len() == 3 {
            rows.push(std::mem::take(&mut row));
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

fn render_option_rows(opt: &ConfigOption, prefix: &str) -> Vec<Vec<InlineKeyboardButton>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    for choice in &opt.options {
        let mark = if choice.value == opt.current_value {
            "✓ "
        } else {
            ""
        };
        row.push(InlineKeyboardButton::callback(
            format!("{mark}{}", choice.name),
            format!("{prefix}:{}", choice.value),
        ));
        if row.len() == 2 || choice.name.len() > 20 {
            rows.push(std::mem::take(&mut row));
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

fn settings_back_keyboard(mut rows: Vec<Vec<InlineKeyboardButton>>) -> InlineKeyboardMarkup {
    rows.push(vec![
        InlineKeyboardButton::callback("⬅️ Back", "cb:set:home"),
        InlineKeyboardButton::callback("🗑 Close", "cb:close"),
    ]);
    InlineKeyboardMarkup {
        inline_keyboard: rows,
    }
}

pub async fn build_topics_dashboard<T: TelegramApi + 'static>(
    state: &EngineState<T>,
    chat_id: i64,
) -> Result<(String, InlineKeyboardMarkup), AppError> {
    let bindings = state.storage.list_bindings_for_chat(
        chat_id,
        state.config.rendering.default_verbosity,
        state.config.rendering.default_table_mode,
        state.config.agy.permission_policy,
    )?;
    if bindings.is_empty() {
        let html = "<p>ℹ️ No topics or workspace bindings recorded yet.</p>".to_owned();
        let markup = with_ephemeral_controls(None, true);
        return Ok((html, markup));
    }

    let mut counts = HashMap::new();
    for b in &bindings {
        let c = state
            .storage
            .count_topic_messages(chat_id, b.thread_id)
            .unwrap_or(0);
        counts.insert(b.thread_id, c);
    }

    let mut html = String::from(
        "<h3>🗂 Topics &amp; Workspaces</h3>\
        <table bordered striped>\
        <tr><th>Topic</th><th>Folder</th><th>Msgs</th><th>Session</th></tr>",
    );
    let mut rows = Vec::new();

    for b in bindings.iter().take(20) {
        let title = if b.thread_id == 0 {
            "General".to_owned()
        } else {
            b.topic_name
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("Topic #{}", b.thread_id))
        };
        let folder = short_folder_name(&b.cwd);
        let cnt = counts.get(&b.thread_id).copied().unwrap_or(0);
        let cap = effective_max_messages(state, b);
        let msg_str = if cap == 0 {
            format!("{cnt}/∞")
        } else {
            format!("{cnt}/{cap}")
        };
        let sess: String = b
            .session_id
            .as_deref()
            .map(|s| s.chars().take(8).collect())
            .unwrap_or_else(|| "-".to_owned());

        html.push_str(&format!(
            "<tr><td><b>{}</b></td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td></tr>",
            escape_html(&clip_label(&title, 24)),
            escape_html(&folder),
            escape_html(&msg_str),
            escape_html(&sess),
        ));

        if b.thread_id > 0 && rows.len() < 6 {
            let short = clip_label(&title, 18);
            rows.push(vec![
                InlineKeyboardButton::callback(
                    format!("✏️ {short}"),
                    format!("cb:rename_start:{}", b.thread_id),
                ),
                InlineKeyboardButton::callback(
                    format!("🗑 {short}"),
                    format!("cb:topic_del_ask:{}", b.thread_id),
                ),
            ]);
        }
    }
    html.push_str("</table>");
    let markup = with_ephemeral_controls(
        Some(InlineKeyboardMarkup {
            inline_keyboard: rows,
        }),
        true,
    );
    Ok((html, markup))
}

fn short_folder_name(cwd: &str) -> String {
    std::path::Path::new(cwd)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(cwd)
        .to_owned()
}

fn clip_label(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_owned();
    }
    let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{head}…")
}

pub async fn apply_topic_rename<T: TelegramApi + 'static>(
    state: &EngineState<T>,
    chat_id: i64,
    target_tid: i64,
    raw_name: &str,
    user_id: i64,
) -> Result<String, AppError> {
    let clean: String = raw_name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(128)
        .collect();
    if clean.is_empty() {
        return Err(AppError::Config("topic name cannot be empty".to_owned()));
    }
    state
        .tg
        .edit_forum_topic(chat_id, target_tid, Some(&clean), None)
        .await?;
    let mut binding = load_binding(state, chat_id, target_tid).await?;
    binding.topic_name = Some(clean.clone());
    binding.topic_name_implicit = false;
    state.storage.save_binding(&binding)?;
    if let Some(sid) = &binding.session_id
        && let Some(meta) = state.sessions.lock().await.get_mut(sid)
    {
        meta.title = clean.clone();
    }
    let _ = state.storage.record_audit(
        user_id,
        chat_id,
        "topic_rename",
        &format!("thread={target_tid} name={clean}"),
    );
    Ok(clean)
}

pub async fn apply_topic_delete<T: TelegramApi + 'static>(
    state: &EngineState<T>,
    chat_id: i64,
    target_tid: i64,
    user_id: i64,
) -> Result<(), AppError> {
    if let Some(turn) = state
        .active_turns
        .lock()
        .await
        .get(&(chat_id, target_tid))
        .cloned()
    {
        turn.cancel_requested.store(true, Ordering::SeqCst);
        let _ = state.acp.cancel(&turn.session_id).await;
        state
            .permissions
            .cancel_for_session(state.tg.as_ref(), &state.acp, &turn.session_id)
            .await;
    }
    state
        .queued_prompts
        .lock()
        .await
        .remove(&(chat_id, target_tid));
    state
        .pending_batches
        .lock()
        .await
        .retain(|(cid, tk, _), _| !(*cid == chat_id && *tk == target_tid));
    if let Some(auth_pending) = state
        .awaiting_auth
        .lock()
        .await
        .remove(&(chat_id, target_tid))
    {
        auth_pending.login_session.cancel().await;
    }
    state
        .awaiting_rename
        .lock()
        .await
        .remove(&(chat_id, target_tid));

    let mut binding = load_binding(state, chat_id, target_tid).await?;
    if let Some(sid) = binding.session_id.take() {
        let _ = state.acp.close_session(&sid).await;
        state.evict_session(&sid).await;
    }
    state
        .binding_sessions
        .lock()
        .await
        .remove(&(chat_id, target_tid));
    state.storage.clear_topic_messages(chat_id, target_tid)?;
    state.storage.delete_binding(chat_id, target_tid)?;
    let _ = state.storage.record_audit(
        user_id,
        chat_id,
        "project_topic_delete",
        &format!("thread={target_tid}"),
    );
    match state.tg.delete_forum_topic(chat_id, target_tid).await {
        Ok(()) => {}
        Err(AppError::TelegramApi {
            status: 400,
            ref description,
            ..
        }) => {
            let lower = description.to_ascii_lowercase();
            if lower.contains("not found")
                || lower.contains("message thread")
                || lower.contains("topic")
                || lower.contains("deleted")
            {
                tracing::debug!(
                    chat_id,
                    target_tid,
                    desc = %description,
                    "telegram forum topic already removed"
                );
            } else {
                return Err(AppError::TelegramApi {
                    status: 400,
                    description: description.clone(),
                    retry_after: None,
                });
            }
        }
        Err(e) => return Err(e),
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_smart_compact<T: TelegramApi + 'static>(
    state: &Arc<EngineState<T>>,
    binding: &mut BindingRecord,
    chat_id: i64,
    thread_id: Option<i64>,
    thread_key: i64,
    user_msg_id: Option<i64>,
    is_group: bool,
) -> Result<(), AppError> {
    execute_smart_compact_with_hint(
        state,
        binding,
        chat_id,
        thread_id,
        thread_key,
        user_msg_id,
        is_group,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_smart_compact_with_hint<T: TelegramApi + 'static>(
    state: &Arc<EngineState<T>>,
    binding: &mut BindingRecord,
    chat_id: i64,
    thread_id: Option<i64>,
    thread_key: i64,
    user_msg_id: Option<i64>,
    is_group: bool,
    focus_hint: Option<&str>,
) -> Result<(), AppError> {
    if state
        .active_turns
        .lock()
        .await
        .contains_key(&(chat_id, thread_key))
    {
        send_ephemeral_html(
            state,
            binding,
            chat_id,
            thread_id,
            user_msg_id,
            "⏳ Wait for the active turn to finish or run <code>/stop</code> first.",
            None,
            EphemeralKind::Confirmation,
        )
        .await?;
        return Ok(());
    }
    let Some(old_sid) = binding.session_id.clone() else {
        send_ephemeral_html(
            state,
            binding,
            chat_id,
            thread_id,
            user_msg_id,
            "ℹ️ No active session in this topic to compact.",
            None,
            EphemeralKind::Confirmation,
        )
        .await?;
        return Ok(());
    };
    if !state
        .active_workers
        .lock()
        .await
        .insert((chat_id, thread_key))
    {
        send_ephemeral_html(
            state,
            binding,
            chat_id,
            thread_id,
            user_msg_id,
            "⏳ Another turn is starting in this topic; try again shortly.",
            None,
            EphemeralKind::Confirmation,
        )
        .await?;
        return Ok(());
    }

    let mut worker_guard = TopicWorkerGuard::new(Arc::clone(state), chat_id, thread_key, is_group);
    let res = run_compact_inner(
        state,
        binding,
        &old_sid,
        chat_id,
        thread_id,
        thread_key,
        user_msg_id,
        focus_hint,
    )
    .await;
    worker_guard.disarm();
    release_worker_or_drain_queue(state, chat_id, thread_key, is_group).await;
    res
}

#[allow(clippy::too_many_arguments)]
async fn run_compact_inner<T: TelegramApi + 'static>(
    state: &Arc<EngineState<T>>,
    binding: &mut BindingRecord,
    old_sid: &str,
    chat_id: i64,
    thread_id: Option<i64>,
    thread_key: i64,
    user_msg_id: Option<i64>,
    focus_hint: Option<&str>,
) -> Result<(), AppError> {
    let (old_used, old_size, old_model, old_effort, old_mode) = {
        let guard = state.sessions.lock().await;
        guard
            .get(old_sid)
            .map(|m| {
                (
                    m.context_used,
                    m.context_size,
                    m.model_id.clone(),
                    m.effort.clone(),
                    m.mode_id.clone(),
                )
            })
            .unwrap_or((0, 0, String::new(), String::new(), String::new()))
    };

    let status_msgs = send_html_raw(
        state,
        chat_id,
        thread_id,
        user_msg_id,
        "<p>🗜 <b>Compacting session context…</b></p>",
        None,
    )
    .await?;
    let status_msg_id = status_msgs
        .first()
        .map(|m| m.message_id)
        .ok_or_else(|| AppError::Config("empty compact status message".to_owned()))?;
    let _ =
        state
            .storage
            .record_topic_message(chat_id, thread_key, status_msg_id, "assistant", true);

    let compact_prompt = match focus_hint.map(str::trim).filter(|h| !h.is_empty()) {
        Some(hint) => format!(
            "[COMPACT REQUEST] Summarize this conversation into a concise, structured handoff note (under 1000 words) covering: 1. Goal & requirements, 2. Key decisions & constraints, 3. Completed edits/commands with exact file paths, 4. Open issues & next steps. Prioritize: {hint}. Output ONLY the handoff summary."
        ),
        None => "[COMPACT REQUEST] Summarize this conversation into a concise, structured handoff note (under 1000 words) covering: 1. Goal & requirements, 2. Key decisions & constraints, 3. Completed edits/commands with exact file paths, 4. Open issues & next steps. Output ONLY the handoff summary.".to_owned(),
    };
    let (active_sid, summary) = match ensure_session_for_binding(state, binding).await {
        Ok(sid) => {
            let first =
                collect_prompt_text(state, chat_id, thread_key, &sid, &compact_prompt).await;
            match first {
                Err(e) if e.is_retryable_session_error() => {
                    state.evict_session(&sid).await;
                    match ensure_session_for_binding(state, binding).await {
                        Ok(sid2) => {
                            let second = collect_prompt_text(
                                state,
                                chat_id,
                                thread_key,
                                &sid2,
                                &compact_prompt,
                            )
                            .await;
                            (sid2, second)
                        }
                        Err(e2) => (sid, Err(e2)),
                    }
                }
                other => (sid, other),
            }
        }
        Err(e) => (old_sid.to_owned(), Err(e)),
    };

    let final_html = match summary {
        Ok(text) if !text.trim().is_empty() => {
            let _ = state.acp.close_session(&active_sid).await;
            state.evict_session(&active_sid).await;
            state
                .binding_sessions
                .lock()
                .await
                .remove(&(chat_id, thread_key));
            binding.session_id = None;
            state.storage.save_binding(binding)?;

            let new_sid = ensure_session_for_binding(state, binding).await?;
            for (cid, val) in [
                ("model", old_model.as_str()),
                ("thought_level", old_effort.as_str()),
                ("mode", old_mode.as_str()),
            ] {
                if !val.trim().is_empty()
                    && let Ok(res) = state.acp.set_config_option(&new_sid, cid, val).await
                    && let Some(meta) = state.sessions.lock().await.get_mut(&new_sid)
                {
                    meta.apply_config_options(res.config_options);
                }
            }

            let seed = format!(
                "[Compacted prior session context — acknowledge briefly with \"Ready.\"]\n\n{}",
                text.trim()
            );
            let _ = collect_prompt_text(state, chat_id, thread_key, &new_sid, &seed).await;

            if old_size > 0 {
                format!(
                    "<p>✅ <b>Context compacted</b> (old: {}/{} → fresh session <code>{}</code> ready)</p>",
                    format_tokens(old_used),
                    format_tokens(old_size),
                    escape_html(&new_sid)
                )
            } else {
                format!(
                    "<p>✅ <b>Context compacted</b> → fresh session <code>{}</code> ready</p>",
                    escape_html(&new_sid)
                )
            }
        }
        Ok(_) => "❌ <b>Compact failed:</b> empty handoff summary returned.".to_owned(),
        Err(e) => {
            let clean = state.redactor.redact(&e.to_string());
            format!(
                "❌ <b>Compact failed:</b> <code>{}</code>",
                escape_html(&clean)
            )
        }
    };

    let ttl = resolve_ephemeral_ttl(
        effective_auto_delete_secs(state, binding),
        EphemeralKind::ReadOnlyCard,
    );
    let markup = if ttl.is_some() {
        Some(with_ephemeral_controls(None, true))
    } else {
        None
    };
    let _ = state
        .tg
        .edit_rich_message(EditRichMessageParams {
            chat_id,
            message_id: status_msg_id,
            rich_message: InputRichMessage::from_html(final_html),
            reply_markup: markup,
        })
        .await;
    if let Some(secs) = ttl {
        let linked = if state.config.telegram.auto_delete_user_commands {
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
                status_msg_id,
                linked,
                secs,
            )
            .await;
    } else {
        let _ = state
            .storage
            .mark_topic_message_permanent(chat_id, thread_key, status_msg_id);
        prune_topic_if_needed(state, chat_id, thread_key).await;
    }
    Ok(())
}

async fn collect_prompt_text<T: TelegramApi + 'static>(
    state: &Arc<EngineState<T>>,
    chat_id: i64,
    thread_key: i64,
    session_id: &str,
    prompt_text: &str,
) -> Result<String, AppError> {
    let turn_id = state.next_turn_id.fetch_add(1, Ordering::SeqCst);
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    state.active_turns.lock().await.insert(
        (chat_id, thread_key),
        ActiveTurnEntry {
            turn_id,
            session_id: session_id.to_owned(),
            placeholder_msg_id: None,
            draft_id: None,
            event_tx: ev_tx,
            cancel_requested: Arc::new(AtomicBool::new(false)),
        },
    );

    let acp = Arc::clone(&state.acp);
    let blocks = vec![ContentBlock::Text {
        text: prompt_text.to_owned(),
    }];
    let prompt_fut = acp.prompt(session_id, blocks);
    tokio::pin!(prompt_fut);
    let mut buf = String::new();
    let res = loop {
        tokio::select! {
            r = &mut prompt_fut => break r,
            Some(upd) = ev_rx.recv() => {
                if let SessionUpdate::AgentMessageChunk { text } = upd {
                    buf.push_str(&text);
                }
            }
        }
    };
    while let Ok(upd) = ev_rx.try_recv() {
        if let SessionUpdate::AgentMessageChunk { text } = upd {
            buf.push_str(&text);
        }
    }
    state
        .active_turns
        .lock()
        .await
        .remove(&(chat_id, thread_key));
    state
        .permissions
        .cancel_for_session(state.tg.as_ref(), &state.acp, session_id)
        .await;
    res?;
    Ok(buf)
}
