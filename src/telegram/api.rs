use crate::error::AppError;
use crate::markdown::{escape_html, strip_html_tags};
use crate::security::SecretRedactor;
use crate::telegram::types::*;
use async_trait::async_trait;
use reqwest::Client;
use reqwest::multipart::{Form, Part};
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::time::{Duration, Instant};
use tracing::warn;

pub const ALLOWED_UPDATES: &[&str] = &[
    "message",
    "edited_message",
    "callback_query",
    "message_reaction",
    "stopped_message_generation",
];

pub fn allowed_updates_vec() -> Vec<String> {
    ALLOWED_UPDATES.iter().map(|s| (*s).to_owned()).collect()
}

#[allow(clippy::too_many_arguments)]
#[async_trait]
pub trait TelegramApi: Send + Sync {
    async fn get_me(&self) -> Result<User, AppError>;
    async fn set_my_settings(&self, params: SetMySettingsParams) -> Result<(), AppError>;
    async fn get_updates(
        &self,
        offset: Option<i64>,
        timeout_secs: u64,
    ) -> Result<Vec<Update>, AppError>;
    async fn set_webhook(&self, _params: SetWebhookParams) -> Result<(), AppError> {
        Ok(())
    }
    async fn delete_webhook(&self, _drop_pending_updates: bool) -> Result<(), AppError> {
        Ok(())
    }
    async fn get_webhook_info(&self) -> Result<WebhookInfo, AppError> {
        Ok(WebhookInfo::default())
    }
    async fn set_my_commands(&self, commands: &[BotCommand]) -> Result<(), AppError>;
    async fn send_rich_message(&self, params: SendRichMessageParams) -> Result<Message, AppError>;
    async fn edit_rich_message(
        &self,
        params: EditRichMessageParams,
    ) -> Result<Option<Message>, AppError>;
    async fn edit_rich_message_preview(
        &self,
        params: EditRichMessageParams,
    ) -> Result<Option<Message>, AppError> {
        self.edit_rich_message(params).await
    }
    async fn delete_message(&self, chat_id: i64, message_id: i64) -> Result<(), AppError>;
    async fn edit_message_reply_markup(
        &self,
        _chat_id: i64,
        _message_id: i64,
        _reply_markup: Option<InlineKeyboardMarkup>,
    ) -> Result<(), AppError> {
        Ok(())
    }
    async fn delete_messages(&self, chat_id: i64, message_ids: &[i64]) -> Result<(), AppError> {
        for &mid in message_ids {
            if mid > 0 {
                let _ = self.delete_message(chat_id, mid).await;
            }
        }
        Ok(())
    }
    async fn send_rich_message_draft(
        &self,
        _params: SendRichMessageDraftParams,
    ) -> Result<(), AppError> {
        Err(AppError::Config(
            "sendRichMessageDraft unsupported".to_owned(),
        ))
    }
    async fn create_forum_topic(
        &self,
        chat_id: i64,
        name: &str,
        icon_color: Option<i64>,
        icon_custom_emoji_id: Option<&str>,
    ) -> Result<ForumTopic, AppError>;
    async fn edit_forum_topic(
        &self,
        chat_id: i64,
        message_thread_id: i64,
        name: Option<&str>,
        icon_custom_emoji_id: Option<&str>,
    ) -> Result<(), AppError>;
    async fn delete_forum_topic(
        &self,
        chat_id: i64,
        message_thread_id: i64,
    ) -> Result<(), AppError>;
    async fn send_chat_action(
        &self,
        chat_id: i64,
        thread_id: Option<i64>,
        action: &str,
    ) -> Result<(), AppError>;
    async fn answer_callback_query(
        &self,
        callback_id: &str,
        text: Option<&str>,
        show_alert: bool,
    ) -> Result<(), AppError>;
    async fn send_photo(
        &self,
        chat_id: i64,
        thread_id: Option<i64>,
        reply_to: Option<i64>,
        filename: &str,
        bytes: Vec<u8>,
        caption: Option<&str>,
        markup: Option<&InlineKeyboardMarkup>,
    ) -> Result<Message, AppError>;
    async fn send_document(
        &self,
        chat_id: i64,
        thread_id: Option<i64>,
        reply_to: Option<i64>,
        filename: &str,
        bytes: Vec<u8>,
        caption: Option<&str>,
    ) -> Result<Message, AppError>;
    async fn send_video(&self, req: SendFileRequest) -> Result<Message, AppError>;
    async fn send_audio(&self, req: SendFileRequest) -> Result<Message, AppError>;
    async fn send_voice(&self, req: SendFileRequest) -> Result<Message, AppError>;
    async fn send_animation(&self, req: SendFileRequest) -> Result<Message, AppError>;
    async fn send_media_group(
        &self,
        chat_id: i64,
        thread_id: Option<i64>,
        reply_to: Option<i64>,
        items: Vec<MediaGroupItem>,
    ) -> Result<Vec<Message>, AppError>;
    async fn get_file(&self, file_id: &str) -> Result<TelegramFile, AppError>;
    async fn download_file(&self, file_path: &str, max_bytes: usize) -> Result<Vec<u8>, AppError>;
    async fn set_message_reaction(
        &self,
        chat_id: i64,
        message_id: i64,
        emoji: &str,
    ) -> Result<(), AppError>;
}

pub struct ReqwestTelegramApi {
    http: Client,
    api_base: String,
    token: SecretString,
    redactor: Arc<SecretRedactor>,
    chat_last_send: Mutex<HashMap<i64, Instant>>,
    chat_backoff_until: Mutex<HashMap<i64, Instant>>,
}

impl ReqwestTelegramApi {
    pub fn new(
        api_base: String,
        token: SecretString,
        redactor: Arc<SecretRedactor>,
    ) -> Result<Self, AppError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .pool_idle_timeout(Duration::from_secs(15))
            .tcp_keepalive(Duration::from_secs(20))
            .build()
            .map_err(|e| AppError::TelegramApi {
                status: 0,
                description: e.to_string(),
                retry_after: None,
            })?;
        Ok(Self {
            http,
            api_base: api_base.trim_end_matches('/').to_owned(),
            token,
            redactor,
            chat_last_send: Mutex::new(HashMap::new()),
            chat_backoff_until: Mutex::new(HashMap::new()),
        })
    }

    fn endpoint(&self, method: &str) -> String {
        format!(
            "{}/bot{}/{method}",
            self.api_base,
            self.token.expose_secret()
        )
    }

    fn file_endpoint(&self, file_path: &str) -> String {
        format!(
            "{}/file/bot{}/{}",
            self.api_base,
            self.token.expose_secret(),
            file_path.trim_start_matches('/')
        )
    }

    async fn pace_chat(&self, chat_id: i64) {
        let mut guard = self.chat_last_send.lock().await;
        let now = Instant::now();
        if let Some(prev) = guard.get(&chat_id).copied() {
            let elapsed = now.saturating_duration_since(prev);
            let min_gap = Duration::from_millis(60);
            if elapsed < min_gap {
                drop(guard);
                tokio::time::sleep(min_gap - elapsed).await;
                self.chat_last_send
                    .lock()
                    .await
                    .insert(chat_id, Instant::now());
                return;
            }
        }
        guard.insert(chat_id, now);
    }

    async fn record_chat_backoff(&self, chat_id: i64, retry_after: u64) {
        let until = Instant::now() + Duration::from_secs(retry_after.max(1));
        let mut guard = self.chat_backoff_until.lock().await;
        guard
            .entry(chat_id)
            .and_modify(|prev| {
                if until > *prev {
                    *prev = until;
                }
            })
            .or_insert(until);
    }

    async fn chat_backoff_remaining(&self, chat_id: i64) -> Option<Duration> {
        let guard = self.chat_backoff_until.lock().await;
        guard
            .get(&chat_id)
            .copied()
            .and_then(|until| until.checked_duration_since(Instant::now()))
    }

    async fn wait_chat_backoff(&self, chat_id: i64) {
        if let Some(rem) = self.chat_backoff_remaining(chat_id).await {
            tokio::time::sleep(rem.min(Duration::from_secs(35))).await;
        }
    }

    async fn post_json<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        body: &P,
    ) -> Result<R, AppError> {
        self.post_json_with_retry(method, body, None, 3).await
    }

    async fn post_json_with_retry<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        body: &P,
        chat_id: Option<i64>,
        max_429_retries: u8,
    ) -> Result<R, AppError> {
        let url = self.endpoint(method);
        let mut rate_limit_retries = 0u8;
        let mut transport_retried = false;
        loop {
            let resp = match self.http.post(&url).json(body).send().await {
                Ok(r) => r,
                Err(e) => {
                    if !transport_retried
                        && (is_idempotent_telegram_method(method) || e.is_connect())
                    {
                        transport_retried = true;
                        warn!(%method, "telegram transport error; retrying once");
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        continue;
                    }
                    return Err(AppError::TelegramApi {
                        status: 0,
                        description: self.redactor.redact(&e.to_string()),
                        retry_after: None,
                    });
                }
            };
            let status = resp.status().as_u16();
            let text = resp.text().await.map_err(|e| AppError::TelegramApi {
                status,
                description: self.redactor.redact(&e.to_string()),
                retry_after: None,
            })?;
            let parsed: TelegramResponse<R> =
                serde_json::from_str(&text).map_err(|e| AppError::TelegramApi {
                    status,
                    description: self
                        .redactor
                        .redact(&format!("invalid telegram json ({e}): {text}")),
                    retry_after: None,
                })?;
            if parsed.ok {
                if let Some(res) = parsed.result {
                    return Ok(res);
                }
                return Err(AppError::TelegramApi {
                    status,
                    description: "telegram response ok=true without result".to_owned(),
                    retry_after: None,
                });
            }
            let retry_after = parsed.parameters.and_then(|p| p.retry_after);
            let desc = parsed
                .description
                .unwrap_or_else(|| "unknown telegram api error".to_owned());
            let code = parsed.error_code.unwrap_or(status);
            if code == 429 {
                if let Some(cid) = chat_id {
                    self.record_chat_backoff(cid, retry_after.unwrap_or(2))
                        .await;
                }
                rate_limit_retries += 1;
                if rate_limit_retries <= max_429_retries {
                    let wait_secs = retry_after.unwrap_or(2).min(30) + 1;
                    warn!(%method, wait_secs, "telegram rate limited; sleeping");
                    tokio::time::sleep(Duration::from_secs(wait_secs)).await;
                    continue;
                }
            }
            return Err(AppError::TelegramApi {
                status: code,
                description: self.redactor.redact(&desc),
                retry_after,
            });
        }
    }

    async fn edit_rich_message_inner(
        &self,
        params: EditRichMessageParams,
        max_429_retries: u8,
    ) -> Result<Option<Message>, AppError> {
        let cid = params.chat_id;
        match self
            .post_json_with_retry::<_, Message>(
                "editMessageText",
                &params,
                Some(cid),
                max_429_retries,
            )
            .await
        {
            Ok(msg) => Ok(Some(msg)),
            Err(AppError::TelegramApi {
                status: 400,
                ref description,
                ..
            }) if description.contains("message is not modified") => Ok(None),
            Err(AppError::TelegramApi {
                status: 400,
                ref description,
                ..
            }) if is_rich_parse_error(description) => {
                let mut plain = params;
                if let Some(raw_html) = plain.rich_message.html.as_deref() {
                    plain.rich_message.html = Some(plain_rich_fallback_html(raw_html));
                }
                match self
                    .post_json_with_retry::<_, Message>(
                        "editMessageText",
                        &plain,
                        Some(cid),
                        max_429_retries,
                    )
                    .await
                {
                    Ok(msg) => Ok(Some(msg)),
                    Err(AppError::TelegramApi {
                        status: 400,
                        ref description,
                        ..
                    }) if description.contains("message is not modified") => Ok(None),
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        }
    }

    async fn send_media_single(
        &self,
        method: &str,
        field: &str,
        req: SendFileRequest,
    ) -> Result<Message, AppError> {
        let cid = req.chat_id;
        let part = Part::bytes(req.bytes)
            .file_name(req.filename.clone())
            .mime_str(&req.mime_type)
            .map_err(|e| AppError::Config(e.to_string()))?;
        let mut form = Form::new()
            .text("chat_id", cid.to_string())
            .part(field.to_owned(), part);
        if let Some(tid) = req.thread_id {
            form = form.text("message_thread_id", tid.to_string());
        }
        if let Some(rep) = req.reply_to {
            form = form.text(
                "reply_parameters",
                serde_json::to_string(&ReplyParameters {
                    message_id: rep,
                    allow_sending_without_reply: Some(true),
                })?,
            );
        }
        if let Some(cap) = req.caption {
            let clipped: String = cap.chars().take(1024).collect();
            form = form.text("caption", clipped).text("parse_mode", "HTML");
        }
        if req.has_spoiler && matches!(field, "photo" | "video" | "animation") {
            form = form.text("has_spoiler", "true");
        }
        if field == "video" {
            form = form.text("supports_streaming", "true");
        }
        if let Some(w) = req.width {
            form = form.text("width", w.to_string());
        }
        if let Some(h) = req.height {
            form = form.text("height", h.to_string());
        }
        if let Some(d) = req.duration {
            form = form.text("duration", d.to_string());
        }
        if let Some(t) = req.title {
            form = form.text("title", t);
        }
        if let Some(p) = req.performer {
            form = form.text("performer", p);
        }
        if let Some(mk) = req.markup {
            form = form.text("reply_markup", serde_json::to_string(&mk)?);
        }
        self.send_multipart(cid, method, form).await
    }

    async fn send_multipart<R: DeserializeOwned>(
        &self,
        chat_id: i64,
        method: &str,
        form: Form,
    ) -> Result<R, AppError> {
        self.wait_chat_backoff(chat_id).await;
        self.pace_chat(chat_id).await;
        let url = self.endpoint(method);
        let resp = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(180))
            .multipart(form)
            .send()
            .await
            .map_err(|e| AppError::TelegramApi {
                status: 0,
                description: self.redactor.redact(&e.to_string()),
                retry_after: None,
            })?;
        let status = resp.status().as_u16();
        let text = resp.text().await.map_err(|e| AppError::TelegramApi {
            status,
            description: self.redactor.redact(&e.to_string()),
            retry_after: None,
        })?;
        let parsed: TelegramResponse<R> =
            serde_json::from_str(&text).map_err(|e| AppError::TelegramApi {
                status,
                description: self
                    .redactor
                    .redact(&format!("invalid multipart json ({e}): {text}")),
                retry_after: None,
            })?;
        if parsed.ok {
            parsed.result.ok_or_else(|| AppError::TelegramApi {
                status,
                description: "telegram multipart ok=true without result".to_owned(),
                retry_after: None,
            })
        } else {
            let code = parsed.error_code.unwrap_or(status);
            let retry_after = parsed.parameters.and_then(|p| p.retry_after);
            if code == 429 {
                self.record_chat_backoff(chat_id, retry_after.unwrap_or(2))
                    .await;
            }
            Err(AppError::TelegramApi {
                status: code,
                description: self.redactor.redact(
                    &parsed
                        .description
                        .unwrap_or_else(|| "multipart failed".to_owned()),
                ),
                retry_after,
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[async_trait]
impl TelegramApi for ReqwestTelegramApi {
    async fn get_me(&self) -> Result<User, AppError> {
        self.post_json("getMe", &json!({})).await
    }

    async fn set_my_settings(&self, params: SetMySettingsParams) -> Result<(), AppError> {
        let _: bool = self.post_json("setMySettings", &params).await?;
        Ok(())
    }

    async fn get_updates(
        &self,
        offset: Option<i64>,
        timeout_secs: u64,
    ) -> Result<Vec<Update>, AppError> {
        let body = json!({
            "offset": offset,
            "timeout": timeout_secs,
            "allowed_updates": ALLOWED_UPDATES
        });
        let url = self.endpoint("getUpdates");
        let resp = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(timeout_secs + 15))
            .json(&body)
            .send()
            .await
            .map_err(|e| AppError::TelegramApi {
                status: 0,
                description: self.redactor.redact(&e.to_string()),
                retry_after: None,
            })?;
        let status = resp.status().as_u16();
        let text = resp.text().await.map_err(|e| AppError::TelegramApi {
            status,
            description: self.redactor.redact(&e.to_string()),
            retry_after: None,
        })?;
        let parsed: TelegramResponse<Vec<Update>> =
            serde_json::from_str(&text).map_err(|e| AppError::TelegramApi {
                status,
                description: self
                    .redactor
                    .redact(&format!("invalid getUpdates json ({e})")),
                retry_after: None,
            })?;
        if parsed.ok {
            Ok(parsed.result.unwrap_or_default())
        } else {
            Err(AppError::TelegramApi {
                status: parsed.error_code.unwrap_or(status),
                description: self.redactor.redact(
                    &parsed
                        .description
                        .unwrap_or_else(|| "getUpdates error".to_owned()),
                ),
                retry_after: parsed.parameters.and_then(|p| p.retry_after),
            })
        }
    }

    async fn set_webhook(&self, params: SetWebhookParams) -> Result<(), AppError> {
        let _: bool = self.post_json("setWebhook", &params).await?;
        Ok(())
    }

    async fn delete_webhook(&self, drop_pending_updates: bool) -> Result<(), AppError> {
        let _: bool = self
            .post_json(
                "deleteWebhook",
                &json!({ "drop_pending_updates": drop_pending_updates }),
            )
            .await?;
        Ok(())
    }

    async fn get_webhook_info(&self) -> Result<WebhookInfo, AppError> {
        self.post_json("getWebhookInfo", &json!({})).await
    }

    async fn set_my_commands(&self, commands: &[BotCommand]) -> Result<(), AppError> {
        let capped: Vec<&BotCommand> = commands.iter().take(100).collect();
        let _: bool = self
            .post_json("setMyCommands", &json!({ "commands": capped }))
            .await?;
        Ok(())
    }

    async fn send_rich_message(&self, params: SendRichMessageParams) -> Result<Message, AppError> {
        let cid = params.chat_id;
        self.wait_chat_backoff(cid).await;
        self.pace_chat(cid).await;
        match self
            .post_json_with_retry("sendRichMessage", &params, Some(cid), 3)
            .await
        {
            Ok(msg) => Ok(msg),
            Err(AppError::TelegramApi {
                status: 400,
                ref description,
                ..
            }) if is_rich_parse_error(description) => {
                let mut plain = params;
                if let Some(raw_html) = plain.rich_message.html.as_deref() {
                    plain.rich_message.html = Some(plain_rich_fallback_html(raw_html));
                }
                self.post_json_with_retry("sendRichMessage", &plain, Some(cid), 3)
                    .await
            }
            Err(e) => Err(e),
        }
    }

    async fn edit_rich_message(
        &self,
        params: EditRichMessageParams,
    ) -> Result<Option<Message>, AppError> {
        self.wait_chat_backoff(params.chat_id).await;
        self.pace_chat(params.chat_id).await;
        self.edit_rich_message_inner(params, 3).await
    }

    async fn edit_rich_message_preview(
        &self,
        params: EditRichMessageParams,
    ) -> Result<Option<Message>, AppError> {
        if let Some(rem) = self.chat_backoff_remaining(params.chat_id).await {
            return Err(AppError::TelegramApi {
                status: 429,
                description: "Too Many Requests: active chat backoff".to_owned(),
                retry_after: Some(rem.as_secs().max(1)),
            });
        }
        self.pace_chat(params.chat_id).await;
        self.edit_rich_message_inner(params, 0).await
    }

    async fn delete_message(&self, chat_id: i64, message_id: i64) -> Result<(), AppError> {
        let _: bool = self
            .post_json_with_retry(
                "deleteMessage",
                &json!({ "chat_id": chat_id, "message_id": message_id }),
                Some(chat_id),
                1,
            )
            .await?;
        Ok(())
    }

    async fn edit_message_reply_markup(
        &self,
        chat_id: i64,
        message_id: i64,
        reply_markup: Option<InlineKeyboardMarkup>,
    ) -> Result<(), AppError> {
        let markup = reply_markup.unwrap_or_default();
        let body = json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "reply_markup": markup
        });
        let _ = self
            .post_json_with_retry::<_, serde_json::Value>(
                "editMessageReplyMarkup",
                &body,
                Some(chat_id),
                1,
            )
            .await?;
        Ok(())
    }

    async fn delete_messages(&self, chat_id: i64, message_ids: &[i64]) -> Result<(), AppError> {
        let clean: Vec<i64> = message_ids.iter().copied().filter(|&id| id > 0).collect();
        if clean.is_empty() {
            return Ok(());
        }
        for chunk in clean.chunks(100) {
            self.wait_chat_backoff(chat_id).await;
            self.pace_chat(chat_id).await;
            let _: bool = self
                .post_json_with_retry(
                    "deleteMessages",
                    &json!({ "chat_id": chat_id, "message_ids": chunk }),
                    Some(chat_id),
                    1,
                )
                .await?;
        }
        Ok(())
    }

    async fn send_rich_message_draft(
        &self,
        params: SendRichMessageDraftParams,
    ) -> Result<(), AppError> {
        let cid = params.chat_id;
        if let Some(rem) = self.chat_backoff_remaining(cid).await {
            return Err(AppError::TelegramApi {
                status: 429,
                description: "Too Many Requests: active chat backoff".to_owned(),
                retry_after: Some(rem.as_secs().max(1)),
            });
        }
        self.pace_chat(cid).await;
        match self
            .post_json_with_retry::<_, bool>("sendRichMessageDraft", &params, Some(cid), 0)
            .await
        {
            Ok(_) => Ok(()),
            Err(AppError::TelegramApi {
                status: 400,
                ref description,
                ..
            }) if is_rich_parse_error(description) => {
                let mut plain = params;
                if let Some(raw_html) = plain.rich_message.html.as_deref() {
                    plain.rich_message.html = Some(plain_rich_fallback_html(raw_html));
                }
                let _: bool = self
                    .post_json_with_retry("sendRichMessageDraft", &plain, Some(cid), 0)
                    .await?;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    async fn create_forum_topic(
        &self,
        chat_id: i64,
        name: &str,
        icon_color: Option<i64>,
        icon_custom_emoji_id: Option<&str>,
    ) -> Result<ForumTopic, AppError> {
        let mut body = json!({ "chat_id": chat_id, "name": name });
        if let Some(c) = icon_color {
            body["icon_color"] = json!(c);
        }
        if let Some(e) = icon_custom_emoji_id {
            body["icon_custom_emoji_id"] = json!(e);
        }
        self.post_json_with_retry("createForumTopic", &body, Some(chat_id), 2)
            .await
    }

    async fn edit_forum_topic(
        &self,
        chat_id: i64,
        message_thread_id: i64,
        name: Option<&str>,
        icon_custom_emoji_id: Option<&str>,
    ) -> Result<(), AppError> {
        let mut body = json!({
            "chat_id": chat_id,
            "message_thread_id": message_thread_id
        });
        if let Some(n) = name {
            body["name"] = json!(n);
        }
        if let Some(e) = icon_custom_emoji_id {
            body["icon_custom_emoji_id"] = json!(e);
        }
        let _: bool = self
            .post_json_with_retry("editForumTopic", &body, Some(chat_id), 2)
            .await?;
        Ok(())
    }

    async fn delete_forum_topic(
        &self,
        chat_id: i64,
        message_thread_id: i64,
    ) -> Result<(), AppError> {
        let _: bool = self
            .post_json_with_retry(
                "deleteForumTopic",
                &json!({
                    "chat_id": chat_id,
                    "message_thread_id": message_thread_id
                }),
                Some(chat_id),
                2,
            )
            .await?;
        Ok(())
    }

    async fn send_chat_action(
        &self,
        chat_id: i64,
        thread_id: Option<i64>,
        action: &str,
    ) -> Result<(), AppError> {
        if self.chat_backoff_remaining(chat_id).await.is_some() {
            return Ok(());
        }
        let mut body = json!({ "chat_id": chat_id, "action": action });
        if let Some(tid) = thread_id {
            body["message_thread_id"] = json!(tid);
        }
        let _: bool = self
            .post_json_with_retry("sendChatAction", &body, Some(chat_id), 0)
            .await?;
        Ok(())
    }

    async fn answer_callback_query(
        &self,
        callback_id: &str,
        text: Option<&str>,
        show_alert: bool,
    ) -> Result<(), AppError> {
        let mut body = json!({
            "callback_query_id": callback_id,
            "show_alert": show_alert
        });
        if let Some(t) = text {
            body["text"] = json!(t);
        }
        let _: bool = self.post_json("answerCallbackQuery", &body).await?;
        Ok(())
    }

    async fn send_photo(
        &self,
        chat_id: i64,
        thread_id: Option<i64>,
        reply_to: Option<i64>,
        filename: &str,
        bytes: Vec<u8>,
        caption: Option<&str>,
        markup: Option<&InlineKeyboardMarkup>,
    ) -> Result<Message, AppError> {
        let mime = infer_photo_mime(filename);
        self.send_media_single(
            "sendPhoto",
            "photo",
            SendFileRequest {
                chat_id,
                thread_id,
                reply_to,
                filename: filename.to_owned(),
                bytes,
                mime_type: mime.to_owned(),
                caption: caption.map(ToOwned::to_owned),
                has_spoiler: false,
                width: None,
                height: None,
                duration: None,
                title: None,
                performer: None,
                markup: markup.cloned(),
            },
        )
        .await
    }

    async fn send_document(
        &self,
        chat_id: i64,
        thread_id: Option<i64>,
        reply_to: Option<i64>,
        filename: &str,
        bytes: Vec<u8>,
        caption: Option<&str>,
    ) -> Result<Message, AppError> {
        self.send_media_single(
            "sendDocument",
            "document",
            SendFileRequest {
                chat_id,
                thread_id,
                reply_to,
                filename: filename.to_owned(),
                bytes,
                mime_type: "application/octet-stream".to_owned(),
                caption: caption.map(ToOwned::to_owned),
                has_spoiler: false,
                width: None,
                height: None,
                duration: None,
                title: None,
                performer: None,
                markup: None,
            },
        )
        .await
    }

    async fn send_video(&self, req: SendFileRequest) -> Result<Message, AppError> {
        self.send_media_single("sendVideo", "video", req).await
    }

    async fn send_audio(&self, req: SendFileRequest) -> Result<Message, AppError> {
        self.send_media_single("sendAudio", "audio", req).await
    }

    async fn send_voice(&self, req: SendFileRequest) -> Result<Message, AppError> {
        self.send_media_single("sendVoice", "voice", req).await
    }

    async fn send_animation(&self, req: SendFileRequest) -> Result<Message, AppError> {
        self.send_media_single("sendAnimation", "animation", req)
            .await
    }

    async fn send_media_group(
        &self,
        chat_id: i64,
        thread_id: Option<i64>,
        reply_to: Option<i64>,
        items: Vec<MediaGroupItem>,
    ) -> Result<Vec<Message>, AppError> {
        if items.len() < 2 || items.len() > 10 {
            return Err(AppError::Config(
                "send_media_group requires 2..=10 items".to_owned(),
            ));
        }
        let mut form = Form::new().text("chat_id", chat_id.to_string());
        if let Some(tid) = thread_id {
            form = form.text("message_thread_id", tid.to_string());
        }
        if let Some(rep) = reply_to {
            form = form.text(
                "reply_parameters",
                serde_json::to_string(&ReplyParameters {
                    message_id: rep,
                    allow_sending_without_reply: Some(true),
                })?,
            );
        }
        let mut descriptor = Vec::with_capacity(items.len());
        for (idx, item) in items.into_iter().enumerate() {
            let attach_key = format!("file_{idx}");
            let media_type = match item.kind {
                MediaKind::Photo => "photo",
                MediaKind::Video => "video",
                MediaKind::Audio => "audio",
                MediaKind::Document | MediaKind::Auto | MediaKind::Voice | MediaKind::Animation => {
                    "document"
                }
            };
            let part = Part::bytes(item.bytes)
                .file_name(item.filename)
                .mime_str(&item.mime_type)
                .map_err(|e| AppError::Config(e.to_string()))?;
            form = form.part(attach_key.clone(), part);
            let mut obj = json!({
                "type": media_type,
                "media": format!("attach://{attach_key}")
            });
            if let Some(cap) = item.caption {
                let clipped: String = cap.chars().take(1024).collect();
                obj["caption"] = json!(clipped);
                obj["parse_mode"] = json!("HTML");
            }
            if item.has_spoiler && matches!(media_type, "photo" | "video") {
                obj["has_spoiler"] = json!(true);
            }
            if media_type == "video" {
                obj["supports_streaming"] = json!(true);
            }
            descriptor.push(obj);
        }
        form = form.text("media", serde_json::to_string(&descriptor)?);
        self.send_multipart(chat_id, "sendMediaGroup", form).await
    }

    async fn get_file(&self, file_id: &str) -> Result<TelegramFile, AppError> {
        self.post_json("getFile", &json!({ "file_id": file_id }))
            .await
    }

    async fn download_file(&self, file_path: &str, max_bytes: usize) -> Result<Vec<u8>, AppError> {
        let url = self.file_endpoint(file_path);
        let mut resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| AppError::TelegramApi {
                status: 0,
                description: self.redactor.redact(&e.to_string()),
                retry_after: None,
            })?;
        let status = resp.status().as_u16();
        if status >= 400 {
            return Err(AppError::TelegramApi {
                status,
                description: format!("file download failed with HTTP {status}"),
                retry_after: None,
            });
        }
        if let Some(cl) = resp.content_length()
            && cl > max_bytes as u64
        {
            return Err(AppError::Security(format!(
                "file size ({cl} bytes) exceeds {} byte limit",
                max_bytes
            )));
        }
        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| AppError::TelegramApi {
            status,
            description: self.redactor.redact(&e.to_string()),
            retry_after: None,
        })? {
            if buf.len().saturating_add(chunk.len()) > max_bytes {
                return Err(AppError::Security(format!(
                    "downloaded file exceeds {} byte limit",
                    max_bytes
                )));
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(buf)
    }

    async fn set_message_reaction(
        &self,
        chat_id: i64,
        message_id: i64,
        emoji: &str,
    ) -> Result<(), AppError> {
        let body = json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "reaction": [{ "type": "emoji", "emoji": emoji }]
        });
        let _: bool = self.post_json("setMessageReaction", &body).await?;
        Ok(())
    }
}

fn is_idempotent_telegram_method(method: &str) -> bool {
    matches!(
        method,
        "getMe"
            | "getWebhookInfo"
            | "getUpdates"
            | "getFile"
            | "setMyCommands"
            | "setMySettings"
            | "deleteWebhook"
            | "setWebhook"
            | "answerCallbackQuery"
            | "sendChatAction"
            | "editMessageText"
            | "editMessageReplyMarkup"
            | "editRichMessage"
            | "sendMessageDraft"
            | "sendRichMessageDraft"
            | "deleteMessage"
            | "deleteMessages"
            | "setMessageReaction"
    )
}

fn is_rich_parse_error(desc: &str) -> bool {
    let d = desc.to_ascii_lowercase();
    d.contains("parse") || d.contains("tag") || d.contains("entity") || d.contains("rich")
}

fn plain_rich_fallback_html(raw_html: &str) -> String {
    let stripped = strip_html_tags(raw_html);
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return "<p>.</p>".to_owned();
    }
    let clipped: String = trimmed.chars().take(28_000).collect();
    let escaped = escape_html(&clipped).replace('\n', "<br/>");
    format!("<p>{escaped}</p>")
}

fn infer_photo_mime(filename: &str) -> &'static str {
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else {
        "image/png"
    }
}
