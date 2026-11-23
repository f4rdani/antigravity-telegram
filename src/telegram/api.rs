use crate::error::AppError;
use crate::markdown::strip_html_tags;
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

#[allow(clippy::too_many_arguments)]
#[async_trait]
pub trait TelegramApi: Send + Sync {
    async fn get_me(&self) -> Result<User, AppError>;
    async fn get_updates(
        &self,
        offset: Option<i64>,
        timeout_secs: u64,
    ) -> Result<Vec<Update>, AppError>;
    async fn set_my_commands(&self, commands: &[BotCommand]) -> Result<(), AppError>;
    async fn send_message(&self, params: SendMessageParams) -> Result<Message, AppError>;
    async fn edit_message_text(
        &self,
        params: EditMessageTextParams,
    ) -> Result<Option<Message>, AppError>;
    async fn edit_message_preview(
        &self,
        params: EditMessageTextParams,
    ) -> Result<Option<Message>, AppError> {
        self.edit_message_text(params).await
    }
    async fn delete_message(&self, chat_id: i64, message_id: i64) -> Result<(), AppError>;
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
        let mut attempts = 0u8;
        loop {
            attempts += 1;
            let resp = self.http.post(&url).json(body).send().await.map_err(|e| {
                AppError::TelegramApi {
                    status: 0,
                    description: self.redactor.redact(&e.to_string()),
                    retry_after: None,
                }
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
                if attempts <= max_429_retries {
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

    async fn edit_message_inner(
        &self,
        params: EditMessageTextParams,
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
            }) if description.contains("parse entities") => {
                let mut plain = params;
                plain.parse_mode = None;
                plain.text = strip_html_tags(&plain.text);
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
}

#[allow(clippy::too_many_arguments)]
#[async_trait]
impl TelegramApi for ReqwestTelegramApi {
    async fn get_me(&self) -> Result<User, AppError> {
        self.post_json("getMe", &json!({})).await
    }

    async fn get_updates(
        &self,
        offset: Option<i64>,
        timeout_secs: u64,
    ) -> Result<Vec<Update>, AppError> {
        let body = json!({
            "offset": offset,
            "timeout": timeout_secs,
            "allowed_updates": ["message", "edited_message", "callback_query", "message_reaction"]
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
                    .redact(&format!("invalid getUpdates json: {e}")),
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
                        .unwrap_or_else(|| "getUpdates failed".to_owned()),
                ),
                retry_after: parsed.parameters.and_then(|p| p.retry_after),
            })
        }
    }

    async fn set_my_commands(&self, commands: &[BotCommand]) -> Result<(), AppError> {
        let capped: Vec<&BotCommand> = commands.iter().take(100).collect();
        let _: bool = self
            .post_json("setMyCommands", &json!({ "commands": capped }))
            .await?;
        Ok(())
    }

    async fn send_message(&self, params: SendMessageParams) -> Result<Message, AppError> {
        let cid = params.chat_id;
        self.wait_chat_backoff(cid).await;
        self.pace_chat(cid).await;
        match self
            .post_json_with_retry("sendMessage", &params, Some(cid), 3)
            .await
        {
            Ok(msg) => Ok(msg),
            Err(AppError::TelegramApi {
                status: 400,
                ref description,
                ..
            }) if description.contains("parse entities") => {
                let mut plain = params;
                plain.parse_mode = None;
                plain.text = strip_html_tags(&plain.text);
                self.post_json_with_retry("sendMessage", &plain, Some(cid), 3)
                    .await
            }
            Err(e) => Err(e),
        }
    }

    async fn edit_message_text(
        &self,
        params: EditMessageTextParams,
    ) -> Result<Option<Message>, AppError> {
        self.wait_chat_backoff(params.chat_id).await;
        self.pace_chat(params.chat_id).await;
        self.edit_message_inner(params, 3).await
    }

    async fn edit_message_preview(
        &self,
        params: EditMessageTextParams,
    ) -> Result<Option<Message>, AppError> {
        if let Some(rem) = self.chat_backoff_remaining(params.chat_id).await {
            return Err(AppError::TelegramApi {
                status: 429,
                description: "Too Many Requests: active chat backoff".to_owned(),
                retry_after: Some(rem.as_secs().max(1)),
            });
        }
        self.pace_chat(params.chat_id).await;
        self.edit_message_inner(params, 0).await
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
        self.pace_chat(chat_id).await;
        let part = Part::bytes(bytes)
            .file_name(filename.to_owned())
            .mime_str("image/png")
            .map_err(|e| AppError::Config(e.to_string()))?;
        let mut form = Form::new()
            .text("chat_id", chat_id.to_string())
            .part("photo", part);
        if let Some(tid) = thread_id {
            form = form.text("message_thread_id", tid.to_string());
        }
        if let Some(rep) = reply_to {
            form = form.text("reply_to_message_id", rep.to_string());
        }
        if let Some(cap) = caption {
            form = form
                .text("caption", cap.to_owned())
                .text("parse_mode", "HTML");
        }
        if let Some(mk) = markup {
            form = form.text("reply_markup", serde_json::to_string(mk)?);
        }
        self.send_multipart("sendPhoto", form).await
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
        self.pace_chat(chat_id).await;
        let part = Part::bytes(bytes).file_name(filename.to_owned());
        let mut form = Form::new()
            .text("chat_id", chat_id.to_string())
            .part("document", part);
        if let Some(tid) = thread_id {
            form = form.text("message_thread_id", tid.to_string());
        }
        if let Some(rep) = reply_to {
            form = form.text("reply_to_message_id", rep.to_string());
        }
        if let Some(cap) = caption {
            form = form
                .text("caption", cap.to_owned())
                .text("parse_mode", "HTML");
        }
        self.send_multipart("sendDocument", form).await
    }

    async fn get_file(&self, file_id: &str) -> Result<TelegramFile, AppError> {
        self.post_json("getFile", &json!({ "file_id": file_id }))
            .await
    }

    async fn download_file(&self, file_path: &str, max_bytes: usize) -> Result<Vec<u8>, AppError> {
        let url = self.file_endpoint(file_path);
        let resp = self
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
        let bytes = resp.bytes().await.map_err(|e| AppError::TelegramApi {
            status,
            description: self.redactor.redact(&e.to_string()),
            retry_after: None,
        })?;
        if bytes.len() > max_bytes {
            return Err(AppError::Security(format!(
                "downloaded file exceeds {} byte limit",
                max_bytes
            )));
        }
        Ok(bytes.to_vec())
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

impl ReqwestTelegramApi {
    async fn send_multipart(&self, method: &str, form: Form) -> Result<Message, AppError> {
        let url = self.endpoint(method);
        let resp = self
            .http
            .post(&url)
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
        let parsed: TelegramResponse<Message> =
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
                description: "telegram multipart ok=true without message".to_owned(),
                retry_after: None,
            })
        } else {
            Err(AppError::TelegramApi {
                status: parsed.error_code.unwrap_or(status),
                description: self.redactor.redact(
                    &parsed
                        .description
                        .unwrap_or_else(|| "multipart failed".to_owned()),
                ),
                retry_after: parsed.parameters.and_then(|p| p.retry_after),
            })
        }
    }
}
