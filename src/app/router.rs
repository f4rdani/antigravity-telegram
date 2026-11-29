use crate::acp::client::{AcpClient, AcpEvent};
use crate::acp::protocol::ContentBlock;
use crate::app::auth_flow::{handle_auth_code_input, load_binding, send_html};
use crate::app::callbacks::{CallbackOutcome, handle_callback_query, make_queued_item};
use crate::app::cmd_exec::{CommandDispatch, handle_bridge_command};
use crate::app::commands::{build_bot_commands, parse_slash_command};
use crate::app::ephemeral::{EphemeralKind, send_ephemeral_html, track_and_prune_message};
use crate::app::settings::apply_topic_rename;
use crate::app::state::{EngineState, PendingIngressBatch, WebhookRuntimeStatus};
use crate::app::turn_runner::{apply_meta_update, spawn_turn_worker};
use crate::config::{AppConfig, IngressMode, PermissionPolicy};
use crate::error::AppError;
use crate::instabox::port::ensure_published_port;
use crate::security::{AccessGuard, SecretRedactor};
use crate::storage::Storage;
use crate::telegram::api::{TelegramApi, allowed_updates_vec};
use crate::telegram::media::extract_batch_context;
use crate::telegram::types::{
    CallbackQuery, InlineKeyboardButton, InlineKeyboardMarkup, Message, MessageGenerationStopped,
    MessageReactionUpdated, Update,
};
use crate::telegram::webhook::{
    WebhookSecrets, WebhookServerState, compose_webhook_url, serve_webhook,
};
use chrono::Utc;
use secrecy::ExposeSecret;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Duration, sleep};
use tracing::{error, info, warn};

pub struct BotEngine<T: TelegramApi + 'static> {
    pub state: Arc<EngineState<T>>,
}

impl<T: TelegramApi + 'static> BotEngine<T> {
    pub fn new(
        config: AppConfig,
        tg: Arc<T>,
        acp: Arc<AcpClient>,
        storage: Storage,
        guard: AccessGuard,
        redactor: Arc<SecretRedactor>,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(EngineState::new(config, tg, acp, storage, guard, redactor)),
        })
    }

    pub fn start_event_loop(
        self: &Arc<Self>,
        mut rx: mpsc::UnboundedReceiver<AcpEvent>,
    ) -> JoinHandle<()> {
        let state = Arc::clone(&self.state);
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                match ev {
                    AcpEvent::SessionUpdate {
                        acp_gen,
                        session_id,
                        update,
                    } => {
                        if acp_gen != state.acp.generation() {
                            continue;
                        }
                        state.record_acp_activity().await;
                        apply_meta_update(&state, acp_gen, &session_id, &update).await;
                        let tx_opt = {
                            let guard = state.active_turns.lock().await;
                            guard
                                .values()
                                .find(|t| t.session_id == session_id)
                                .map(|t| t.event_tx.clone())
                        };
                        if let Some(tx) = tx_opt {
                            let _ = tx.send(update);
                        }
                    }
                    AcpEvent::PermissionRequest {
                        acp_gen,
                        rpc_id,
                        params,
                    } => {
                        if acp_gen != state.acp.generation() {
                            continue;
                        }
                        state.record_acp_activity().await;
                        let target = {
                            let turns = state.active_turns.lock().await;
                            turns
                                .iter()
                                .find(|(_, t)| t.session_id == params.session_id)
                                .map(|((cid, tk), _)| (*cid, *tk))
                        };
                        let binding_target = match target {
                            Some(t) => Some(t),
                            None => {
                                let bs = state.binding_sessions.lock().await;
                                bs.iter()
                                    .find(|(_, sid)| **sid == params.session_id)
                                    .map(|((cid, tk), _)| (*cid, *tk))
                            }
                        };
                        if let Some((chat_id, thread_key)) = binding_target {
                            let policy_opt = load_binding(&state, chat_id, thread_key)
                                .await
                                .ok()
                                .map(|b| b.permission_policy);
                            let full_policy = policy_opt == Some(PermissionPolicy::Full);
                            let is_bridge_mcp = params
                                .tool_call
                                .title
                                .contains("mcp_telegram_bridge_telegram_send_file")
                                || params
                                    .tool_call
                                    .title
                                    .contains("mcp_telegram_bridge_telegram_send_media_group");
                            let auto_approve = full_policy
                                || (is_bridge_mcp
                                    && policy_opt
                                        .is_some_and(|p| p != PermissionPolicy::Interactive));
                            if auto_approve {
                                let option_id = params
                                    .options
                                    .iter()
                                    .find(|o| {
                                        let k = o.kind.to_ascii_lowercase();
                                        !k.contains("reject") && !k.contains("deny")
                                    })
                                    .map(|o| o.option_id.clone())
                                    .unwrap_or_else(|| "allow".to_owned());
                                let _ = state
                                    .acp
                                    .respond_permission_for_gen(
                                        acp_gen,
                                        rpc_id,
                                        crate::acp::protocol::PermissionOutcome::Selected {
                                            option_id,
                                        },
                                    )
                                    .await;
                                let audit_kind = if full_policy {
                                    "auto_approved_full_policy"
                                } else {
                                    "auto_approved_mcp_bridge"
                                };
                                let _ = state.storage.record_audit(
                                    0,
                                    chat_id,
                                    audit_kind,
                                    &params.tool_call.title,
                                );
                                continue;
                            }
                            let thread_id = if thread_key == 0 {
                                None
                            } else {
                                Some(thread_key)
                            };
                            state
                                .permissions
                                .present_request(
                                    Arc::clone(&state.tg) as Arc<dyn TelegramApi>,
                                    Arc::clone(&state.acp),
                                    acp_gen,
                                    rpc_id,
                                    params,
                                    chat_id,
                                    thread_id,
                                    state.config.agy.permission_timeout_secs,
                                )
                                .await;
                        } else {
                            let _ = state
                                .acp
                                .respond_permission_for_gen(
                                    acp_gen,
                                    rpc_id,
                                    crate::acp::protocol::PermissionOutcome::Cancelled,
                                )
                                .await;
                        }
                    }
                    AcpEvent::ProcessExited { acp_gen, reason } => {
                        warn!(acp_gen, %reason, "acp process exited");
                        state.invalidate_sessions_for_gen(acp_gen).await;
                        state
                            .permissions
                            .cancel_for_generation(state.tg.as_ref(), acp_gen)
                            .await;
                    }
                }
            }
        })
    }

    pub async fn dispatch_update(self: &Arc<Self>, upd: Update) {
        if let Err(e) = self.state.storage.set_last_update_id(upd.update_id) {
            warn!(error = %e, "failed to persist last_update_id");
        }
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(e) = engine.handle_update(upd).await {
                error!(error = %e, "failed handling telegram update");
            }
        });
    }

    async fn sync_initial_commands(&self) {
        let initial_cmds = build_bot_commands(&[]);
        if let Err(e) = self.state.tg.set_my_commands(&initial_cmds).await {
            warn!(error = %e, "failed to sync initial bot commands");
        } else {
            *self.state.synced_commands.lock().await =
                initial_cmds.into_iter().map(|c| c.command).collect();
        }
    }

    pub async fn run_polling(self: &Arc<Self>) -> Result<(), AppError> {
        self.run_with_shutdown(shutdown_signal()).await
    }

    pub async fn run_with_shutdown<F>(self: &Arc<Self>, shutdown_fut: F) -> Result<(), AppError>
    where
        F: Future<Output = ()>,
    {
        self.sync_initial_commands().await;
        let res = match self.state.config.telegram.ingress {
            IngressMode::Polling => self.run_polling_loop(shutdown_fut).await,
            IngressMode::Webhook => self.run_webhook_loop(shutdown_fut).await,
        };
        self.state.acp.shutdown().await;
        res
    }

    async fn run_polling_loop<F>(self: &Arc<Self>, shutdown_fut: F) -> Result<(), AppError>
    where
        F: Future<Output = ()>,
    {
        if let Err(e) = self.state.tg.delete_webhook(false).await {
            warn!(error = %e, "deleteWebhook failed before polling; continuing");
        }
        *self.state.webhook_status.lock().await = WebhookRuntimeStatus {
            mode: "polling".to_owned(),
            listening: true,
            pending_update_count: None,
            last_error: None,
            last_checked_epoch: Some(Utc::now().timestamp()),
        };

        let mut offset = self.state.storage.get_last_update_id()?.map(|id| id + 1);
        let timeout_secs = self.state.config.telegram.poll_timeout_secs;
        tokio::pin!(shutdown_fut);

        info!("agy-tg polling started");
        loop {
            tokio::select! {
                _ = &mut shutdown_fut => {
                    info!("shutdown signal received");
                    break;
                }
                res = self.state.tg.get_updates(offset, timeout_secs) => {
                    match res {
                        Ok(updates) => {
                            for upd in updates {
                                offset = Some(upd.update_id + 1);
                                self.dispatch_update(upd).await;
                            }
                        }
                        Err(e) => {
                            warn!(error = %e, "getUpdates error; backing off");
                            sleep(Duration::from_secs(2)).await;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    async fn run_webhook_loop<F>(self: &Arc<Self>, shutdown_fut: F) -> Result<(), AppError>
    where
        F: Future<Output = ()>,
    {
        let cfg = &self.state.config.webhook;
        let path_secret = cfg
            .path_secret
            .as_ref()
            .map(|s| s.expose_secret().to_owned())
            .ok_or_else(|| AppError::Config("missing AGY_TG_WEBHOOK_PATH_SECRET".to_owned()))?;
        let secret_token = cfg
            .secret_token
            .as_ref()
            .map(|s| s.expose_secret().to_owned())
            .ok_or_else(|| AppError::Config("missing AGY_TG_WEBHOOK_SECRET".to_owned()))?;

        let listen_sock: std::net::SocketAddr = cfg
            .listen_addr
            .parse()
            .map_err(|e| AppError::Config(format!("invalid webhook.listen_addr: {e}")))?;

        let base_url = if !cfg.public_url.trim().is_empty() {
            cfg.public_url.trim().to_owned()
        } else {
            ensure_published_port(listen_sock.port(), "agy-tg-webhook", cfg.port_access).await?
        };
        let full_url = compose_webhook_url(&base_url, &path_secret)?;

        let (update_tx, mut update_rx) = mpsc::channel(256);
        let (srv_shutdown_tx, srv_shutdown_rx) = watch::channel(false);
        let srv_state = WebhookServerState::new(
            WebhookSecrets {
                path_secret,
                secret_token: secret_token.clone(),
            },
            cfg.max_body_bytes,
            Duration::from_secs(cfg.request_timeout_secs.max(1)),
            cfg.max_concurrent_requests,
            cfg.rate_limit_rps,
            cfg.rate_limit_burst,
            self.state.storage.clone(),
            Arc::clone(&self.state.redactor),
            update_tx,
        );

        let listen_addr = cfg.listen_addr.clone();
        let mut srv_handle =
            tokio::spawn(
                async move { serve_webhook(&listen_addr, srv_state, srv_shutdown_rx).await },
            );

        let reg_res = ensure_telegram_webhook(
            self.state.tg.as_ref(),
            &full_url,
            &secret_token,
            cfg.max_connections,
        )
        .await;
        match reg_res {
            Ok(info_res) => {
                let clean_err = info_res
                    .last_error_message
                    .as_deref()
                    .map(|s| self.state.redactor.redact(s));
                *self.state.webhook_status.lock().await = WebhookRuntimeStatus {
                    mode: "webhook".to_owned(),
                    listening: true,
                    pending_update_count: Some(info_res.pending_update_count),
                    last_error: clean_err,
                    last_checked_epoch: Some(Utc::now().timestamp()),
                };
            }
            Err(e) => {
                let _ = srv_shutdown_tx.send(true);
                let _ = tokio::time::timeout(Duration::from_secs(3), &mut srv_handle).await;
                return Err(e);
            }
        }

        let health_secs = cfg.health_check_interval_secs.max(60);
        let mut health_tick = tokio::time::interval(Duration::from_secs(health_secs));
        health_tick.tick().await;

        tokio::pin!(shutdown_fut);
        info!(listen = %cfg.listen_addr, "agy-tg webhook ingress active");

        loop {
            tokio::select! {
                _ = &mut shutdown_fut => {
                    info!("shutdown signal received; keeping webhook registered for queued delivery");
                    break;
                }
                srv_res = &mut srv_handle => {
                    match srv_res {
                        Ok(Ok(())) => return Err(AppError::Io(std::io::Error::other("webhook server exited unexpectedly"))),
                        Ok(Err(e)) => return Err(e),
                        Err(e) => return Err(AppError::Io(std::io::Error::other(format!("webhook task panicked: {e}")))),
                    }
                }
                maybe_upd = update_rx.recv() => {
                    match maybe_upd {
                        Some(upd) => self.dispatch_update(upd).await,
                        None => break,
                    }
                }
                _ = health_tick.tick() => {
                    match ensure_telegram_webhook(
                        self.state.tg.as_ref(),
                        &full_url,
                        &secret_token,
                        cfg.max_connections,
                    ).await {
                        Ok(info_res) => {
                            let clean_err = info_res
                                .last_error_message
                                .as_deref()
                                .map(|s| self.state.redactor.redact(s));
                            *self.state.webhook_status.lock().await = WebhookRuntimeStatus {
                                mode: "webhook".to_owned(),
                                listening: true,
                                pending_update_count: Some(info_res.pending_update_count),
                                last_error: clean_err,
                                last_checked_epoch: Some(Utc::now().timestamp()),
                            };
                        }
                        Err(e) => {
                            let clean = self.state.redactor.redact(&e.to_string());
                            warn!(error = %clean, "periodic webhook health check failed");
                            self.state.webhook_status.lock().await.last_error = Some(clean);
                        }
                    }
                }
            }
        }

        let _ = srv_shutdown_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(5), srv_handle).await;
        Ok(())
    }

    pub async fn handle_update(self: &Arc<Self>, update: Update) -> Result<(), AppError> {
        if let Some(msg) = update.message {
            return self.on_message(msg).await;
        }
        if let Some(edited) = update.edited_message {
            return self.on_edited_message(edited).await;
        }
        if let Some(cb) = update.callback_query {
            return self.on_callback_query(cb).await;
        }
        if let Some(reaction) = update.message_reaction {
            return self.on_reaction(reaction).await;
        }
        if let Some(stopped) = update.stopped_message_generation {
            return self.on_stopped_generation(stopped).await;
        }
        Ok(())
    }

    async fn on_message(self: &Arc<Self>, msg: Message) -> Result<(), AppError> {
        let user_id = msg.from.as_ref().map(|u| u.id).unwrap_or(0);
        let chat_id = msg.chat.id;
        if !self.state.guard.is_authorized(user_id, chat_id) {
            let _ = self.state.storage.record_audit(
                user_id,
                chat_id,
                "unauthorized_message",
                "silently dropped",
            );
            return Ok(());
        }

        let thread_id = msg.message_thread_id;
        let thread_key = msg.thread_key();
        let text_trim = msg.text_or_caption().trim().to_owned();

        if let Some(created) = &msg.forum_topic_created {
            let mut binding = load_binding(&self.state, chat_id, thread_key).await?;
            let clean_name = created.name.trim().to_owned();
            let implicit = created.is_name_implicit.unwrap_or(false);
            binding.topic_name = Some(clean_name.clone());
            binding.topic_name_implicit = implicit;
            if !clean_name.is_empty()
                && !implicit
                && !clean_name.contains('/')
                && !clean_name.contains('\\')
                && !clean_name.starts_with('.')
            {
                let cand = self.state.config.agy.default_cwd.join(&clean_name);
                if let Ok(canon) = std::fs::canonicalize(&cand)
                    && canon.is_dir()
                {
                    binding.cwd = canon.to_string_lossy().into_owned();
                }
            }
            self.state.storage.save_binding(&binding)?;
            let label = if clean_name.is_empty() {
                "New Topic"
            } else {
                clean_name.as_str()
            };
            let _ = send_html(
                &self.state,
                chat_id,
                thread_id,
                None,
                &format!(
                    "<p>📁 <b>Topic ready:</b> {}<br/><b>CWD:</b> <code>{}</code><br/><i>Send your prompt or use <code>/cwd &lt;path&gt;</code> to change workspace.</i></p>",
                    crate::markdown::escape_html(label),
                    crate::markdown::escape_html(&binding.cwd)
                ),
                None,
            )
            .await;
            return Ok(());
        }

        if let Some(edited) = &msg.forum_topic_edited {
            if let Some(name) = &edited.name {
                let clean: String = name.trim().chars().take(128).collect();
                let mut binding = load_binding(&self.state, chat_id, thread_key).await?;
                binding.topic_name = Some(clean.clone());
                binding.topic_name_implicit = false;
                self.state.storage.save_binding(&binding)?;
                if let Some(sid) = &binding.session_id
                    && let Some(meta) = self.state.sessions.lock().await.get_mut(sid)
                {
                    meta.title = clean.clone();
                }
                let _ = self.state.storage.record_audit(
                    user_id,
                    chat_id,
                    "topic_renamed_ui",
                    &format!("thread={thread_key} name={clean}"),
                );
            }
            return Ok(());
        }

        if text_trim.is_empty() && !msg.has_media() && !msg.is_forwarded() {
            return Ok(());
        }

        let awaiting = self
            .state
            .awaiting_auth
            .lock()
            .await
            .contains_key(&(chat_id, thread_key));
        if awaiting && !text_trim.is_empty() && !text_trim.starts_with('/') {
            return handle_auth_code_input(&self.state, &msg, &text_trim).await;
        }

        let rename_pending = {
            let mut guard = self.state.awaiting_rename.lock().await;
            if let Some(entry) = guard.get(&(chat_id, thread_key))
                && entry.started_at.elapsed().as_secs() > 120
            {
                guard.remove(&(chat_id, thread_key));
                None
            } else if !text_trim.is_empty() && !text_trim.starts_with('/') {
                guard.remove(&(chat_id, thread_key))
            } else {
                None
            }
        };
        if let Some(pending) = rename_pending {
            let new_name = apply_topic_rename(
                &self.state,
                chat_id,
                pending.target_thread_id,
                &text_trim,
                user_id,
            )
            .await?;
            self.state
                .ephemeral
                .dismiss_now(
                    self.state.tg.as_ref(),
                    &self.state.storage,
                    chat_id,
                    thread_key,
                    pending.prompt_msg_id,
                    pending.trigger_msg_id,
                )
                .await;
            let _ = self.state.tg.delete_message(chat_id, msg.message_id).await;
            let binding = load_binding(&self.state, chat_id, thread_key).await?;
            send_ephemeral_html(
                &self.state,
                &binding,
                chat_id,
                thread_id,
                None,
                &format!(
                    "✅ Topic renamed to <b>{}</b>",
                    crate::markdown::escape_html(&new_name)
                ),
                None,
                EphemeralKind::Confirmation,
            )
            .await?;
            return Ok(());
        }

        if !msg.has_media() && !msg.is_forwarded() {
            if let Some(shell_cmd) = text_trim.strip_prefix('!')
                && !shell_cmd.trim().is_empty()
            {
                if let Err(e) =
                    handle_bridge_command(&self.state, &msg, "shell", shell_cmd.trim()).await
                {
                    self.report_command_error(&msg, &e).await;
                }
                return Ok(());
            }
            if let Some((cmd, args)) = parse_slash_command(&text_trim) {
                match handle_bridge_command(&self.state, &msg, &cmd, &args).await {
                    Ok(CommandDispatch::Handled) => return Ok(()),
                    Ok(CommandDispatch::ForwardToAgy(normalized)) => {
                        track_and_prune_message(
                            &self.state,
                            chat_id,
                            thread_key,
                            msg.message_id,
                            "user",
                            false,
                        )
                        .await;
                        let blocks = vec![ContentBlock::Text {
                            text: normalized.clone(),
                        }];
                        self.enqueue_or_start_turn(
                            chat_id,
                            thread_id,
                            thread_key,
                            msg.message_id,
                            msg.chat.is_group(),
                            blocks,
                            normalized,
                        )
                        .await;
                        return Ok(());
                    }
                    Err(e) => {
                        self.report_command_error(&msg, &e).await;
                        return Ok(());
                    }
                }
            }
        }

        let batch_key = (chat_id, thread_key, user_id);
        let (seq, is_rich) = {
            let mut guard = self.state.pending_batches.lock().await;
            let entry = guard
                .entry(batch_key)
                .or_insert_with(|| PendingIngressBatch {
                    messages: Vec::new(),
                    seq: 0,
                });
            entry.seq += 1;
            entry.messages.push(msg);
            let rich = entry.messages.iter().any(Message::is_rich_batch_item);
            (entry.seq, rich)
        };
        let wait_ms = if is_rich {
            self.state
                .config
                .telegram
                .media_group_debounce_ms
                .max(self.state.config.telegram.text_burst_debounce_ms)
        } else {
            self.state.config.telegram.text_burst_debounce_ms
        };
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            sleep(Duration::from_millis(wait_ms)).await;
            let batch = {
                let mut guard = engine.state.pending_batches.lock().await;
                if guard.get(&batch_key).map(|b| b.seq) == Some(seq) {
                    guard.remove(&batch_key).map(|b| b.messages)
                } else {
                    None
                }
            };
            if let Some(msgs) = batch {
                let err_target = msgs
                    .first()
                    .map(|m| (m.chat.id, m.message_thread_id, m.message_id));
                if let Err(e) = engine.process_message_batch(msgs).await {
                    let clean = engine.state.redactor.redact(&e.to_string());
                    error!(error = %clean, "ingress batch failed");
                    if let Some((cid, tid, mid)) = err_target {
                        let _ = send_html(
                            &engine.state,
                            cid,
                            tid,
                            Some(mid),
                            &format!(
                                "❌ <b>Message Error:</b>\n<code>{}</code>",
                                crate::markdown::escape_html(&clean)
                            ),
                            None,
                        )
                        .await;
                    }
                }
                engine.state.turn_done_notify.notify_waiters();
            }
        });
        Ok(())
    }

    pub async fn process_message_batch(
        self: &Arc<Self>,
        mut messages: Vec<Message>,
    ) -> Result<(), AppError> {
        messages.sort_by_key(|m| m.message_id);
        let Some(first) = messages.first() else {
            return Ok(());
        };
        let chat_id = first.chat.id;
        let thread_id = first.message_thread_id;
        let thread_key = first.thread_key();
        let is_group = first.chat.is_group();
        let last_msg_id = messages
            .last()
            .map(|m| m.message_id)
            .unwrap_or(first.message_id);

        let binding = load_binding(&self.state, chat_id, thread_key).await?;
        let prepared = extract_batch_context(
            &messages,
            &self.state.storage,
            self.state.tg.as_ref(),
            Path::new(&binding.cwd),
            &self.state.config.storage.upload_dir,
            self.state.config.storage.max_upload_mb,
        )
        .await?;

        if prepared.prompt_blocks.is_empty() {
            return Ok(());
        }

        let _ = self.state.storage.record_message(
            chat_id,
            thread_key,
            last_msg_id,
            "user",
            &prepared.plain_text,
            &prepared.media_summary,
            &prepared.saved_files,
        );
        for m in &messages {
            track_and_prune_message(
                &self.state,
                chat_id,
                thread_key,
                m.message_id,
                "user",
                false,
            )
            .await;
        }

        self.enqueue_or_start_turn(
            chat_id,
            thread_id,
            thread_key,
            last_msg_id,
            is_group,
            prepared.prompt_blocks,
            prepared.plain_text,
        )
        .await;

        Ok(())
    }

    async fn on_edited_message(self: &Arc<Self>, msg: Message) -> Result<(), AppError> {
        let user_id = msg.from.as_ref().map(|u| u.id).unwrap_or(0);
        let chat_id = msg.chat.id;
        if !self.state.guard.is_authorized(user_id, chat_id) {
            let _ = self.state.storage.record_audit(
                user_id,
                chat_id,
                "unauthorized_edit",
                "silently dropped",
            );
            return Ok(());
        }

        let thread_id = msg.message_thread_id;
        let thread_key = msg.thread_key();
        let new_text = msg.text_or_caption().trim().to_owned();
        if new_text.is_empty() {
            return Ok(());
        }

        let updated_in_pending = {
            let mut bmap = self.state.pending_batches.lock().await;
            let mut found = false;
            for ((cid, tk, _), batch) in bmap.iter_mut() {
                if *cid == chat_id
                    && *tk == thread_key
                    && let Some(item) = batch
                        .messages
                        .iter_mut()
                        .find(|m| m.message_id == msg.message_id)
                {
                    if item.caption.is_some() && item.text.is_none() {
                        item.caption = Some(new_text.clone());
                    } else {
                        item.text = Some(new_text.clone());
                    }
                    found = true;
                    break;
                }
            }
            found
        };

        let updated_in_queue = if updated_in_pending {
            true
        } else {
            let mut qmap = self.state.queued_prompts.lock().await;
            if let Some(q) = qmap.get_mut(&(chat_id, thread_key))
                && let Some(item) = q.iter_mut().find(|i| i.message_id == msg.message_id)
            {
                item.plain_text = new_text.clone();
                if let Some(ContentBlock::Text { text }) = item
                    .blocks
                    .iter_mut()
                    .find(|b| matches!(b, ContentBlock::Text { .. }))
                {
                    *text = new_text.clone();
                } else {
                    item.blocks.insert(
                        0,
                        ContentBlock::Text {
                            text: new_text.clone(),
                        },
                    );
                }
                true
            } else {
                false
            }
        };

        if updated_in_queue {
            let _ = self.state.storage.record_message(
                chat_id,
                thread_key,
                msg.message_id,
                "user",
                &new_text,
                "",
                &[],
            );
            send_html(
                &self.state,
                chat_id,
                thread_id,
                Some(msg.message_id),
                "✏️ Updated queued message before execution.",
                None,
            )
            .await?;
            return Ok(());
        }

        let old = self.state.storage.get_message(chat_id, msg.message_id)?;
        let _ = self.state.storage.record_message(
            chat_id,
            thread_key,
            msg.message_id,
            "user",
            &new_text,
            "",
            &[],
        );

        let contextual = match old {
            Some(prev) if !prev.text_content.trim().is_empty() => format!(
                "[User edited message #{} (earlier text: \"{}\") to:]\n{}",
                msg.message_id,
                prev.text_content.trim(),
                new_text
            ),
            _ => format!(
                "[User edited message #{} to:]\n{}",
                msg.message_id, new_text
            ),
        };

        self.enqueue_or_start_turn(
            chat_id,
            thread_id,
            thread_key,
            msg.message_id,
            msg.chat.is_group(),
            vec![ContentBlock::Text {
                text: contextual.clone(),
            }],
            contextual,
        )
        .await;

        Ok(())
    }

    async fn on_callback_query(self: &Arc<Self>, cb: CallbackQuery) -> Result<(), AppError> {
        let chat_id = cb.message.as_ref().map(|m| m.chat.id).unwrap_or(0);
        let user_id = cb.from.id;
        if !self.state.guard.is_authorized(user_id, chat_id) {
            let _ = self.state.storage.record_audit(
                user_id,
                chat_id,
                "unauthorized_callback",
                "silently dropped",
            );
            return Ok(());
        }
        let is_group = cb
            .message
            .as_ref()
            .map(|m| m.chat.is_group())
            .unwrap_or(false);

        let outcome = match handle_callback_query(&self.state, &cb).await {
            Ok(o) => o,
            Err(e) => {
                let clean = self.state.redactor.redact(&e.to_string());
                let short: String = clean.chars().take(180).collect();
                warn!(error = %clean, "callback query failed");
                let _ = self
                    .state
                    .tg
                    .answer_callback_query(&cb.id, Some(&short), true)
                    .await;
                return Ok(());
            }
        };
        match outcome {
            CallbackOutcome::Done => {}
            CallbackOutcome::EnqueuePrompt {
                chat_id,
                thread_id,
                thread_key,
                blocks,
                plain_text,
            } => {
                self.enqueue_or_start_turn(
                    chat_id, thread_id, thread_key, 0, is_group, blocks, plain_text,
                )
                .await;
            }
            CallbackOutcome::InterruptAndRun {
                chat_id,
                thread_key,
            } => {
                let active = self
                    .state
                    .active_turns
                    .lock()
                    .await
                    .get(&(chat_id, thread_key))
                    .cloned();
                if let Some(turn) = active {
                    turn.cancel_requested.store(true, Ordering::SeqCst);
                    let _ = self.state.acp.cancel(&turn.session_id).await;
                    self.state
                        .permissions
                        .cancel_for_session(
                            self.state.tg.as_ref(),
                            &self.state.acp,
                            &turn.session_id,
                        )
                        .await;
                }
            }
        }
        Ok(())
    }

    async fn on_reaction(
        self: &Arc<Self>,
        reaction: MessageReactionUpdated,
    ) -> Result<(), AppError> {
        let user_id = reaction.user.as_ref().map(|u| u.id).unwrap_or(0);
        if !self.state.guard.is_authorized(user_id, reaction.chat.id) {
            return Ok(());
        }
        let is_stop = reaction
            .new_reaction
            .iter()
            .any(|r| matches!(r.emoji.as_deref(), Some("🛑") | Some("❌") | Some("⛔")));
        if !is_stop {
            return Ok(());
        }
        let target = {
            let guard = self.state.active_turns.lock().await;
            guard
                .values()
                .find(|t| t.placeholder_msg_id == Some(reaction.message_id))
                .cloned()
        };
        if let Some(turn) = target {
            turn.cancel_requested.store(true, Ordering::SeqCst);
            let _ = self.state.acp.cancel(&turn.session_id).await;
            self.state
                .permissions
                .cancel_for_session(self.state.tg.as_ref(), &self.state.acp, &turn.session_id)
                .await;
        }
        Ok(())
    }

    async fn on_stopped_generation(
        self: &Arc<Self>,
        stopped: MessageGenerationStopped,
    ) -> Result<(), AppError> {
        let chat_id = stopped.chat.id;
        if !self.state.guard.is_chat_allowed(chat_id) {
            return Ok(());
        }
        let thread_key = stopped.message_thread_id.unwrap_or(0);
        let active = self
            .state
            .active_turns
            .lock()
            .await
            .get(&(chat_id, thread_key))
            .cloned();
        if let Some(turn) = active
            && turn.draft_id == Some(stopped.draft_id)
        {
            turn.cancel_requested.store(true, Ordering::SeqCst);
            let _ = self.state.acp.cancel(&turn.session_id).await;
            self.state
                .permissions
                .cancel_for_session(self.state.tg.as_ref(), &self.state.acp, &turn.session_id)
                .await;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn enqueue_or_start_turn(
        self: &Arc<Self>,
        chat_id: i64,
        thread_id: Option<i64>,
        thread_key: i64,
        message_id: i64,
        is_group: bool,
        blocks: Vec<ContentBlock>,
        plain_text: String,
    ) {
        let item = make_queued_item(message_id, thread_id, blocks, plain_text);
        let to_spawn = {
            let mut workers = self.state.active_workers.lock().await;
            if !workers.insert((chat_id, thread_key)) {
                let mut qmap = self.state.queued_prompts.lock().await;
                qmap.entry((chat_id, thread_key))
                    .or_default()
                    .push_back(item);
                None
            } else {
                Some(item)
            }
        };
        let Some(item) = to_spawn else {
            let markup = InlineKeyboardMarkup {
                inline_keyboard: vec![vec![InlineKeyboardButton::callback(
                    "⚡ Interrupt & Send Now",
                    "cb:interrupt_now",
                )]],
            };
            let _ = send_html(
                &self.state,
                chat_id,
                thread_id,
                if message_id > 0 {
                    Some(message_id)
                } else {
                    None
                },
                "📥 <b>Queued</b> (agent turn is active).",
                Some(markup),
            )
            .await;
            return;
        };

        spawn_turn_worker(
            Arc::clone(&self.state),
            chat_id,
            thread_id,
            thread_key,
            is_group,
            item,
        );
    }

    pub async fn wait_until_idle(&self, chat_id: i64, thread_key: i64) {
        loop {
            let worker_active = self
                .state
                .active_workers
                .lock()
                .await
                .contains(&(chat_id, thread_key));
            let active = worker_active
                || self
                    .state
                    .active_turns
                    .lock()
                    .await
                    .contains_key(&(chat_id, thread_key));
            let queued = self
                .state
                .queued_prompts
                .lock()
                .await
                .get(&(chat_id, thread_key))
                .map(|q| !q.is_empty())
                .unwrap_or(false);
            let pending = self
                .state
                .pending_batches
                .lock()
                .await
                .keys()
                .any(|(cid, tk, _)| *cid == chat_id && *tk == thread_key);
            if !active && !queued && !pending {
                break;
            }
            self.state.turn_done_notify.notified().await;
        }
    }

    async fn report_command_error(&self, msg: &Message, err: &AppError) {
        track_and_prune_message(
            &self.state,
            msg.chat.id,
            msg.thread_key(),
            msg.message_id,
            "user",
            false,
        )
        .await;
        let safe = self.state.redactor.redact(&err.to_string());
        warn!(error = %safe, "bridge command failed");
        let body = format!(
            "<b>⚠️ Command failed</b>\n<code>{}</code>",
            crate::markdown::escape_html(&safe)
        );
        let _ = send_html(
            &self.state,
            msg.chat.id,
            msg.message_thread_id,
            Some(msg.message_id),
            &body,
            None,
        )
        .await;
    }
}

pub async fn ensure_telegram_webhook(
    tg: &dyn TelegramApi,
    full_url: &str,
    secret_token: &str,
    max_connections: u8,
) -> Result<crate::telegram::types::WebhookInfo, AppError> {
    let cur = tg.get_webhook_info().await?;
    let needs_set = cur.url != full_url
        || cur.max_connections != Some(u32::from(max_connections))
        || cur.last_error_message.is_some();
    if needs_set {
        tg.set_webhook(crate::telegram::types::SetWebhookParams {
            url: full_url.to_owned(),
            secret_token: Some(secret_token.to_owned()),
            max_connections: Some(max_connections),
            allowed_updates: allowed_updates_vec(),
            drop_pending_updates: Some(false),
        })
        .await?;
        tg.get_webhook_info().await
    } else {
        Ok(cur)
    }
}

pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
