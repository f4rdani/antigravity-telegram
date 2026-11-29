use crate::acp::auth::LoginSession;
use crate::acp::protocol::NewSessionResult;
use crate::app::state::{AwaitingAuth, EngineState, SessionMeta};
use crate::error::{AppError, VerificationLink};
use crate::markdown::escape_html;
use crate::markdown::rich::{
    RICH_MAX_BLOCKS, RICH_MAX_CHARS, chunk_rich_blocks, normalize_html_to_rich_blocks,
    normalize_html_to_rich_html,
};
use crate::storage::BindingRecord;
use crate::telegram::api::TelegramApi;
use crate::telegram::types::{
    EditRichMessageParams, InlineKeyboardButton, InlineKeyboardMarkup, InputRichMessage, Message,
    ReplyParameters, SendRichMessageParams,
};
use std::path::Path;
use tokio::time::Instant;

pub async fn load_binding<T: TelegramApi>(
    state: &EngineState<T>,
    chat_id: i64,
    thread_key: i64,
) -> Result<BindingRecord, AppError> {
    let extra_dirs: Vec<String> = state
        .config
        .agy
        .extra_dirs
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    state.storage.get_or_init_binding(
        chat_id,
        thread_key,
        &state.config.agy.default_cwd.to_string_lossy(),
        &extra_dirs,
        state.config.rendering.default_verbosity,
        state.config.rendering.default_table_mode,
        state.config.agy.permission_policy,
    )
}

pub async fn send_html<T: TelegramApi + 'static>(
    state: &EngineState<T>,
    chat_id: i64,
    thread_id: Option<i64>,
    reply_to: Option<i64>,
    html: &str,
    markup: Option<InlineKeyboardMarkup>,
) -> Result<Message, AppError> {
    let sent_msgs = send_html_raw(state, chat_id, thread_id, reply_to, html, markup).await?;
    let thread_key = thread_id.unwrap_or(0);
    for m in &sent_msgs {
        let _ = state.storage.record_topic_message(
            chat_id,
            thread_key,
            m.message_id,
            "assistant",
            false,
        );
    }
    crate::app::ephemeral::prune_topic_if_needed(state, chat_id, thread_key).await;
    sent_msgs
        .into_iter()
        .next()
        .ok_or_else(|| AppError::Config("empty message".to_owned()))
}

pub async fn send_html_raw<T: TelegramApi>(
    state: &EngineState<T>,
    chat_id: i64,
    thread_id: Option<i64>,
    reply_to: Option<i64>,
    html: &str,
    markup: Option<InlineKeyboardMarkup>,
) -> Result<Vec<Message>, AppError> {
    let blocks = normalize_html_to_rich_blocks(html);
    let chunks = chunk_rich_blocks(&blocks, RICH_MAX_CHARS, RICH_MAX_BLOCKS);
    let chunks = if chunks.is_empty() {
        let fallback = html.trim();
        if fallback.is_empty() {
            vec!["<p>(empty)</p>".to_owned()]
        } else {
            vec![format!("<p>{}</p>", escape_html(fallback))]
        }
    } else {
        chunks
    };
    let reply_parameters = reply_to.map(|message_id| ReplyParameters {
        message_id,
        allow_sending_without_reply: Some(true),
    });
    let last_idx = chunks.len() - 1;
    let mut sent_msgs = Vec::with_capacity(chunks.len());
    for (idx, chunk) in chunks.into_iter().enumerate() {
        let mk = if idx == last_idx {
            markup.clone()
        } else {
            None
        };
        let sent = state
            .tg
            .send_rich_message(SendRichMessageParams {
                chat_id,
                message_thread_id: thread_id,
                reply_parameters: reply_parameters.clone(),
                rich_message: InputRichMessage::from_html(chunk),
                reply_markup: mk,
            })
            .await?;
        sent_msgs.push(sent);
    }
    Ok(sent_msgs)
}

pub async fn build_session_mcp_servers<T>(
    state: &EngineState<T>,
    binding: &BindingRecord,
) -> Vec<serde_json::Value> {
    let guard = state.ipc_bridge.lock().await;
    let Some(cfg) = guard.as_ref() else {
        return Vec::new();
    };
    let thread_id = if binding.thread_id == 0 {
        None
    } else {
        Some(binding.thread_id)
    };
    vec![crate::ipc::build_mcp_server_entry(
        cfg,
        binding.chat_id,
        thread_id,
        &binding.cwd,
    )]
}

pub async fn ensure_session_for_binding<T: TelegramApi>(
    state: &EngineState<T>,
    binding: &mut BindingRecord,
) -> Result<String, AppError> {
    let topic_lock = state
        .topic_session_lock(binding.chat_id, binding.thread_id)
        .await;
    let _topic_guard = topic_lock.lock().await;
    let mcp_servers = build_session_mcp_servers(state, binding).await;
    state.acp.ensure_connected().await?;
    let cur_gen = state.acp.generation();

    if let Some(sid) = binding.session_id.clone() {
        let valid_for_gen = state
            .sessions
            .lock()
            .await
            .get(&sid)
            .is_some_and(|m| m.acp_gen == cur_gen);
        if valid_for_gen && state.acp.is_alive().await {
            state
                .binding_sessions
                .lock()
                .await
                .insert((binding.chat_id, binding.thread_id), sid.clone());
            return Ok(sid);
        }
        match state
            .acp
            .resume_session_with_gen(&sid, Path::new(&binding.cwd), mcp_servers.clone())
            .await
        {
            Ok((res, res_gen)) => {
                return register_new_session_meta(state, binding, res, res_gen).await;
            }
            Err(AppError::AuthRequired) => return Err(AppError::AuthRequired),
            Err(e) if e.is_session_missing() => {
                tracing::warn!(
                    session_id = %sid,
                    error = %e,
                    "persisted session missing on resume; starting fresh session"
                );
                state.evict_session(&sid).await;
                binding.session_id = None;
            }
            Err(e) => {
                state.evict_session(&sid).await;
                return Err(e);
            }
        }
    }

    let extra: Vec<std::path::PathBuf> = binding
        .extra_dirs
        .iter()
        .map(std::path::PathBuf::from)
        .collect();
    let (res, res_gen) = state
        .acp
        .new_session_with_gen(
            Path::new(&binding.cwd),
            &extra,
            &state.config.agy.system_prompt_append,
            mcp_servers,
        )
        .await?;
    register_new_session_meta(state, binding, res, res_gen).await
}

pub async fn set_session_config_with_recovery<T: TelegramApi>(
    state: &EngineState<T>,
    binding: &mut BindingRecord,
    config_id: &str,
    value: &str,
) -> Result<String, AppError> {
    let sid = ensure_session_for_binding(state, binding).await?;
    match state.acp.set_config_option(&sid, config_id, value).await {
        Ok(res) => {
            if let Some(meta) = state.sessions.lock().await.get_mut(&sid) {
                meta.apply_config_options(res.config_options);
            }
            Ok(sid)
        }
        Err(e) if e.is_retryable_session_error() => {
            state.evict_session(&sid).await;
            let sid2 = ensure_session_for_binding(state, binding).await?;
            let res = state.acp.set_config_option(&sid2, config_id, value).await?;
            if let Some(meta) = state.sessions.lock().await.get_mut(&sid2) {
                meta.apply_config_options(res.config_options);
            }
            Ok(sid2)
        }
        Err(e) => Err(e),
    }
}

pub async fn register_new_session_meta<T: TelegramApi>(
    state: &EngineState<T>,
    binding: &mut BindingRecord,
    res: NewSessionResult,
    acp_gen: u64,
) -> Result<String, AppError> {
    let sid = res.session_id.clone();
    let mut meta = SessionMeta {
        acp_gen,
        ..Default::default()
    };
    meta.available_commands = state.known_agy_commands.lock().await.clone();
    if let Some(models) = &res.models {
        meta.model_id = models.current_model_id.clone();
        meta.model_label = models
            .available_models
            .iter()
            .find(|m| m.model_id == models.current_model_id)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| models.current_model_id.clone());
    }
    if let Some(modes) = &res.modes {
        meta.mode_id = modes.current_mode_id.clone();
    }
    meta.apply_config_options(res.config_options);
    state.sessions.lock().await.insert(sid.clone(), meta);
    state
        .binding_sessions
        .lock()
        .await
        .insert((binding.chat_id, binding.thread_id), sid.clone());
    binding.session_id = Some(sid.clone());
    state.storage.save_binding(binding)?;
    Ok(sid)
}

pub async fn send_auth_required_card<T: TelegramApi + 'static>(
    state: &EngineState<T>,
    chat_id: i64,
    thread_id: Option<i64>,
    reply_to: Option<i64>,
) -> Result<(), AppError> {
    let markup = InlineKeyboardMarkup {
        inline_keyboard: vec![
            vec![InlineKeyboardButton::callback(
                "🔐 Login with Google",
                "cb:login",
            )],
            vec![InlineKeyboardButton::callback(
                "🔄 Retry Last Prompt",
                "cb:retry",
            )],
        ],
    };
    let text = "🔐 <b>Antigravity Sign-In Required</b>\n\n\
        <code>agy</code> is not authenticated on this host yet.\n\
        Tap <b>Login with Google</b> below to get an OAuth link directly in Telegram, then paste back the authorization code (or redirect URL).";
    send_html(state, chat_id, thread_id, reply_to, text, Some(markup)).await?;
    Ok(())
}

pub async fn send_verification_required_card<T: TelegramApi + 'static>(
    state: &EngineState<T>,
    chat_id: i64,
    thread_id: Option<i64>,
    placeholder_id: Option<i64>,
    summary: &str,
    links: &[VerificationLink],
) -> Result<(), AppError> {
    let mut rows = Vec::new();
    for link in links.iter().take(4) {
        rows.push(vec![InlineKeyboardButton::url(
            format!("🔗 {}", link.label),
            link.url.clone(),
        )]);
    }
    rows.push(vec![
        InlineKeyboardButton::callback("🔄 Retry Last Prompt", "cb:retry"),
        InlineKeyboardButton::callback("🔐 Switch Account", "cb:login"),
    ]);

    let clean_summary = if summary.trim().is_empty() {
        "Google/Antigravity requires account verification before running turns."
    } else {
        summary.trim()
    };
    let mut body = format!(
        "⚠️ <b>Account Verification Required</b>\n\n{}",
        escape_html(clean_summary)
    );
    if !links.is_empty() {
        body.push_str("\n\n<b>Verification Link(s):</b>");
        for l in links.iter().take(4) {
            body.push_str(&format!(
                "\n• <a href=\"{}\">{}</a>",
                escape_html(&l.url),
                escape_html(&l.label)
            ));
        }
        body.push_str("\n\n<i>After verifying in your browser, tap Retry Last Prompt.</i>");
    }

    let markup = InlineKeyboardMarkup {
        inline_keyboard: rows,
    };

    if let Some(mid) = placeholder_id
        && state
            .tg
            .edit_rich_message(EditRichMessageParams {
                chat_id,
                message_id: mid,
                rich_message: InputRichMessage::from_html(normalize_html_to_rich_html(&body)),
                reply_markup: Some(markup.clone()),
            })
            .await
            .is_ok()
    {
        crate::app::ephemeral::track_and_prune_message(
            state,
            chat_id,
            thread_id.unwrap_or(0),
            mid,
            "assistant",
            false,
        )
        .await;
        return Ok(());
    }

    send_html(state, chat_id, thread_id, None, &body, Some(markup)).await?;
    Ok(())
}

pub async fn start_google_login<T: TelegramApi + 'static>(
    state: &EngineState<T>,
    chat_id: i64,
    thread_id: Option<i64>,
    thread_key: i64,
    reply_to: Option<i64>,
) -> Result<(), AppError> {
    if let Some(prev) = state
        .awaiting_auth
        .lock()
        .await
        .remove(&(chat_id, thread_key))
    {
        prev.login_session.cancel().await;
    }

    let session = LoginSession::start(&state.config.agy.binary).await?;
    let url = session.auth_url.clone();
    state.awaiting_auth.lock().await.insert(
        (chat_id, thread_key),
        AwaitingAuth {
            login_session: session,
            started_at: Instant::now(),
        },
    );

    let markup = InlineKeyboardMarkup {
        inline_keyboard: vec![vec![InlineKeyboardButton::url(
            "🔑 Open Google Sign-In",
            url.clone(),
        )]],
    };
    let text = format!(
        "🔐 <b>Google Sign-In for Antigravity</b>\n\n\
        1. Tap the button below and complete Google sign-in.\n\
        2. Copy the <b>authorization code</b> (or the full redirect URL) you land on.\n\
        3. Paste it back in this chat (your code message will be auto-deleted after submission).\n\n\
        <a href=\"{}\">Direct Sign-In Link</a>\n\
        <i>Send <code>/cancel</code> to abort login.</i>",
        escape_html(&url)
    );
    send_html(state, chat_id, thread_id, reply_to, &text, Some(markup)).await?;
    Ok(())
}

pub async fn handle_auth_code_input<T: TelegramApi + 'static>(
    state: &EngineState<T>,
    msg: &Message,
    code_input: &str,
) -> Result<(), AppError> {
    let chat_id = msg.chat.id;
    let thread_id = msg.message_thread_id;
    let thread_key = msg.thread_key();

    let Some(pending) = state
        .awaiting_auth
        .lock()
        .await
        .remove(&(chat_id, thread_key))
    else {
        return Ok(());
    };
    if pending.started_at.elapsed().as_secs() > 600 {
        pending.login_session.cancel().await;
        send_html(
            state,
            chat_id,
            thread_id,
            None,
            "⏱ Login session expired (>10 min). Send <code>/login</code> to start a new one.",
            None,
        )
        .await?;
        return Ok(());
    }

    let _ = state.tg.delete_message(chat_id, msg.message_id).await;
    match pending.login_session.submit_code(code_input).await {
        Ok(output) => {
            let old_gen = state.acp.generation();
            state.storage.clear_all_session_ids()?;
            state.sessions.lock().await.clear();
            state.binding_sessions.lock().await.clear();
            let _ = state
                .acp
                .restart_with_policy(state.config.agy.permission_policy)
                .await;
            state
                .permissions
                .cancel_for_generation(state.tg.as_ref(), old_gen)
                .await;
            let user_id = msg.from.as_ref().map(|u| u.id).unwrap_or(0);
            let _ =
                state
                    .storage
                    .record_audit(user_id, chat_id, "auth_login", "agy login succeeded");
            let has_retry = load_binding(state, chat_id, thread_key)
                .await
                .ok()
                .and_then(|b| b.last_prompt_json)
                .is_some();
            let markup = if has_retry {
                Some(InlineKeyboardMarkup {
                    inline_keyboard: vec![vec![InlineKeyboardButton::callback(
                        "🔄 Retry Last Prompt",
                        "cb:retry",
                    )]],
                })
            } else {
                None
            };
            let clean = state.redactor.redact(&output);
            send_html(
                state,
                chat_id,
                thread_id,
                None,
                &format!(
                    "✅ <b>Antigravity signed in!</b>\n<code>{}</code>",
                    escape_html(&clean)
                ),
                markup,
            )
            .await?;
        }
        Err(e) => {
            let clean = state.redactor.redact(&e.to_string());
            send_html(
                state,
                chat_id,
                thread_id,
                None,
                &format!(
                    "❌ <b>Login failed:</b>\n<code>{}</code>\n\nSend <code>/login</code> to try again.",
                    escape_html(&clean)
                ),
                None,
            )
            .await?;
        }
    }
    Ok(())
}
