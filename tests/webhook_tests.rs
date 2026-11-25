use agy_tg::acp::client::AcpClient;
use agy_tg::app::BotEngine;
use agy_tg::config::{
    AgyConfig, AppConfig, IngressMode, PortAccessMode, StorageConfig, TelegramConfig, WebhookConfig,
};
use agy_tg::error::AppError;
use agy_tg::security::{AccessGuard, SecretRedactor};
use agy_tg::storage::Storage;
use agy_tg::telegram::api::{ALLOWED_UPDATES, TelegramApi};
use agy_tg::telegram::types::*;
use agy_tg::telegram::webhook::{
    WebhookSecrets, WebhookServerState, WebhookVerdict, authorize_webhook_request,
    build_webhook_router, compose_webhook_url,
};
use async_trait::async_trait;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use tokio::sync::{Mutex, mpsc};
use tokio::time::{Duration, sleep};
use tower::ServiceExt;

const PATH_SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const HEADER_SECRET: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

fn test_secrets() -> WebhookSecrets {
    WebhookSecrets {
        path_secret: PATH_SECRET.to_owned(),
        secret_token: HEADER_SECRET.to_owned(),
    }
}

fn temp_db(tag: &str) -> (PathBuf, Storage) {
    let dir = std::env::temp_dir().join(format!(
        "agy_tg_wh_{tag}_{}_{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let db = dir.join("state.db");
    let storage = Storage::open(&db).unwrap();
    (dir, storage)
}

fn sample_update_json(update_id: i64, user_id: i64, text: &str) -> String {
    serde_json::json!({
        "update_id": update_id,
        "message": {
            "message_id": 100 + update_id,
            "chat": { "id": user_id, "type": "private" },
            "from": { "id": user_id, "is_bot": false, "first_name": "Tester" },
            "text": text
        }
    })
    .to_string()
}

struct MockWebhookTgApi {
    calls: Mutex<Vec<String>>,
    webhook_info: Mutex<WebhookInfo>,
    next_msg_id: AtomicI64,
    get_updates_done: Arc<tokio::sync::Notify>,
}

impl MockWebhookTgApi {
    fn new(initial_info: WebhookInfo) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            webhook_info: Mutex::new(initial_info),
            next_msg_id: AtomicI64::new(500),
            get_updates_done: Arc::new(tokio::sync::Notify::new()),
        }
    }

    async fn recorded_calls(&self) -> Vec<String> {
        self.calls.lock().await.clone()
    }
}

#[async_trait]
impl TelegramApi for MockWebhookTgApi {
    async fn get_me(&self) -> Result<User, AppError> {
        Ok(User {
            id: 1,
            is_bot: true,
            first_name: "Bot".to_owned(),
            ..Default::default()
        })
    }

    async fn set_my_settings(&self, _params: SetMySettingsParams) -> Result<(), AppError> {
        Ok(())
    }

    async fn get_updates(
        &self,
        _offset: Option<i64>,
        _timeout_secs: u64,
    ) -> Result<Vec<Update>, AppError> {
        self.calls.lock().await.push("getUpdates".to_owned());
        self.get_updates_done.notify_one();
        sleep(Duration::from_secs(60)).await;
        Ok(Vec::new())
    }

    async fn set_my_commands(&self, _commands: &[BotCommand]) -> Result<(), AppError> {
        self.calls.lock().await.push("setMyCommands".to_owned());
        Ok(())
    }

    async fn set_webhook(&self, params: SetWebhookParams) -> Result<(), AppError> {
        self.calls
            .lock()
            .await
            .push(format!("setWebhook:{}", params.url));
        let mut g = self.webhook_info.lock().await;
        g.url = params.url;
        g.max_connections = params.max_connections.map(u32::from);
        g.last_error_message = None;
        Ok(())
    }

    async fn delete_webhook(&self, _drop_pending_updates: bool) -> Result<(), AppError> {
        self.calls.lock().await.push("deleteWebhook".to_owned());
        self.webhook_info.lock().await.url.clear();
        Ok(())
    }

    async fn get_webhook_info(&self) -> Result<WebhookInfo, AppError> {
        self.calls.lock().await.push("getWebhookInfo".to_owned());
        Ok(self.webhook_info.lock().await.clone())
    }

    async fn send_rich_message(&self, params: SendRichMessageParams) -> Result<Message, AppError> {
        let mid = self.next_msg_id.fetch_add(1, Ordering::Relaxed);
        self.calls
            .lock()
            .await
            .push(format!("sendRichMessage:{}", params.chat_id));
        Ok(Message {
            message_id: mid,
            chat: Chat {
                id: params.chat_id,
                kind: "private".to_owned(),
                ..Default::default()
            },
            ..Default::default()
        })
    }

    async fn edit_rich_message(
        &self,
        _params: EditRichMessageParams,
    ) -> Result<Option<Message>, AppError> {
        Ok(None)
    }

    async fn delete_message(&self, _chat_id: i64, _message_id: i64) -> Result<(), AppError> {
        Ok(())
    }

    async fn create_forum_topic(
        &self,
        chat_id: i64,
        name: &str,
        _icon_color: Option<i64>,
        _icon_custom_emoji_id: Option<&str>,
    ) -> Result<ForumTopic, AppError> {
        let _ = chat_id;
        Ok(ForumTopic {
            message_thread_id: 1,
            name: name.to_owned(),
            ..Default::default()
        })
    }

    async fn edit_forum_topic(
        &self,
        _chat_id: i64,
        _message_thread_id: i64,
        _name: Option<&str>,
        _icon_custom_emoji_id: Option<&str>,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn delete_forum_topic(
        &self,
        _chat_id: i64,
        _message_thread_id: i64,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn send_chat_action(
        &self,
        _chat_id: i64,
        _thread_id: Option<i64>,
        _action: &str,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn answer_callback_query(
        &self,
        _callback_query_id: &str,
        _text: Option<&str>,
        _show_alert: bool,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn get_file(&self, _file_id: &str) -> Result<TelegramFile, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }

    async fn download_file(
        &self,
        _file_path: &str,
        _max_bytes: usize,
    ) -> Result<Vec<u8>, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }

    async fn send_photo(
        &self,
        _chat_id: i64,
        _thread_id: Option<i64>,
        _reply_to: Option<i64>,
        _filename: &str,
        _bytes: Vec<u8>,
        _caption: Option<&str>,
        _markup: Option<&InlineKeyboardMarkup>,
    ) -> Result<Message, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }

    async fn send_document(
        &self,
        _chat_id: i64,
        _thread_id: Option<i64>,
        _reply_to: Option<i64>,
        _filename: &str,
        _bytes: Vec<u8>,
        _caption: Option<&str>,
    ) -> Result<Message, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }

    async fn send_video(&self, _req: SendFileRequest) -> Result<Message, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }

    async fn send_audio(&self, _req: SendFileRequest) -> Result<Message, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }

    async fn send_voice(&self, _req: SendFileRequest) -> Result<Message, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }

    async fn send_animation(&self, _req: SendFileRequest) -> Result<Message, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }

    async fn set_message_reaction(
        &self,
        _chat_id: i64,
        _message_id: i64,
        _emoji: &str,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn send_media_group(
        &self,
        _chat_id: i64,
        _thread_id: Option<i64>,
        _reply_to: Option<i64>,
        _items: Vec<MediaGroupItem>,
    ) -> Result<Vec<Message>, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }
}

#[test]
fn test_webhook_compose_url_and_pure_authorization() {
    let pub_u = compose_webhook_url("https://8787-box.instabox.tech/", PATH_SECRET).unwrap();
    assert_eq!(
        pub_u,
        format!("https://8787-box.instabox.tech/tg/{PATH_SECRET}")
    );

    let priv_u = compose_webhook_url(
        "https://8787-box.instabox.tech/?_token=ibp_secret_token_value",
        PATH_SECRET,
    )
    .unwrap();
    assert_eq!(
        priv_u,
        format!("https://8787-box.instabox.tech/tg/{PATH_SECRET}?_token=ibp_secret_token_value")
    );

    assert!(compose_webhook_url("http://insecure.example", PATH_SECRET).is_err());
    assert!(compose_webhook_url("https://ok.example", "too_short").is_err());

    let secrets = test_secrets();
    let mut hdrs = HeaderMap::new();
    hdrs.insert(
        "x-telegram-bot-api-secret-token",
        HeaderValue::from_static(HEADER_SECRET),
    );
    hdrs.insert("content-type", HeaderValue::from_static("application/json"));

    let path = format!("/tg/{PATH_SECRET}");
    assert_eq!(
        authorize_webhook_request(&Method::POST, &path, &hdrs, 200, 1024, &secrets, true),
        WebhookVerdict::Accept
    );
    assert_eq!(
        authorize_webhook_request(&Method::POST, &path, &hdrs, 200, 1024, &secrets, false),
        WebhookVerdict::RateLimited
    );
    assert_eq!(
        authorize_webhook_request(&Method::GET, &path, &hdrs, 0, 1024, &secrets, true),
        WebhookVerdict::MethodNotAllowed
    );
    assert_eq!(
        authorize_webhook_request(&Method::POST, "/tg/wrong", &hdrs, 10, 1024, &secrets, true),
        WebhookVerdict::NotFound
    );
    assert_eq!(
        authorize_webhook_request(&Method::POST, &path, &hdrs, 2048, 1024, &secrets, true),
        WebhookVerdict::PayloadTooLarge
    );
}

#[tokio::test]
async fn test_webhook_router_security_limits_and_dedupe_across_reopen() {
    let (dir, storage) = temp_db("router");
    let (tx, mut rx) = mpsc::channel(16);
    let srv_state = WebhookServerState::new(
        test_secrets(),
        1024,
        Duration::from_secs(5),
        8,
        50,
        50,
        storage,
        Arc::new(SecretRedactor::default()),
        tx,
    );
    let app = build_webhook_router(srv_state);
    let valid_uri = format!("/tg/{PATH_SECRET}");

    let req_ok = Request::builder()
        .method("POST")
        .uri(&valid_uri)
        .header("content-type", "application/json")
        .header("x-telegram-bot-api-secret-token", HEADER_SECRET)
        .body(Body::from(sample_update_json(101, 42, "hello")))
        .unwrap();
    let resp_ok = app.clone().oneshot(req_ok).await.unwrap();
    assert_eq!(resp_ok.status(), StatusCode::OK);
    let received = rx.try_recv().unwrap();
    assert_eq!(received.update_id, 101);

    let req_dup = Request::builder()
        .method("POST")
        .uri(&valid_uri)
        .header("content-type", "application/json")
        .header("x-telegram-bot-api-secret-token", HEADER_SECRET)
        .body(Body::from(sample_update_json(101, 42, "hello")))
        .unwrap();
    let resp_dup = app.clone().oneshot(req_dup).await.unwrap();
    assert_eq!(resp_dup.status(), StatusCode::OK);
    assert!(rx.try_recv().is_err());

    let req_bad_secret = Request::builder()
        .method("POST")
        .uri(&valid_uri)
        .header("content-type", "application/json")
        .header("x-telegram-bot-api-secret-token", "wrong-secret")
        .body(Body::from(sample_update_json(102, 42, "no")))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req_bad_secret).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    let req_no_secret = Request::builder()
        .method("POST")
        .uri(&valid_uri)
        .header("content-type", "application/json")
        .body(Body::from(sample_update_json(103, 42, "no")))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req_no_secret).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    let req_wrong_path = Request::builder()
        .method("POST")
        .uri("/tg/wrong_path")
        .header("content-type", "application/json")
        .header("x-telegram-bot-api-secret-token", HEADER_SECRET)
        .body(Body::from(sample_update_json(104, 42, "no")))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req_wrong_path).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    let req_get = Request::builder()
        .method("GET")
        .uri(&valid_uri)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req_get).await.unwrap().status(),
        StatusCode::METHOD_NOT_ALLOWED
    );

    let big_body = format!("{{\"update_id\":105,\"pad\":\"{}\"}}", "x".repeat(2048));
    let req_big = Request::builder()
        .method("POST")
        .uri(&valid_uri)
        .header("content-type", "application/json")
        .header("x-telegram-bot-api-secret-token", HEADER_SECRET)
        .body(Body::from(big_body))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req_big).await.unwrap().status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );

    let req_bad_json = Request::builder()
        .method("POST")
        .uri(&valid_uri)
        .header("content-type", "application/json")
        .header("x-telegram-bot-api-secret-token", HEADER_SECRET)
        .body(Body::from("{not-json"))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req_bad_json).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert!(rx.try_recv().is_err());

    let reopened = Storage::open(&dir.join("state.db")).unwrap();
    let (tx2, mut rx2) = mpsc::channel(8);
    let app2 = build_webhook_router(WebhookServerState::new(
        test_secrets(),
        1024,
        Duration::from_secs(5),
        8,
        50,
        50,
        reopened,
        Arc::new(SecretRedactor::default()),
        tx2,
    ));
    let req_replay = Request::builder()
        .method("POST")
        .uri(&valid_uri)
        .header("content-type", "application/json")
        .header("x-telegram-bot-api-secret-token", HEADER_SECRET)
        .body(Body::from(sample_update_json(101, 42, "hello")))
        .unwrap();
    assert_eq!(
        app2.oneshot(req_replay).await.unwrap().status(),
        StatusCode::OK
    );
    assert!(rx2.try_recv().is_err());

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_webhook_rate_limit_and_unauthorized_user_drop() {
    let (dir, storage) = temp_db("rate_auth");
    let (tx, mut rx) = mpsc::channel(16);
    let srv_state = WebhookServerState::new(
        test_secrets(),
        4096,
        Duration::from_secs(5),
        8,
        1,
        2,
        storage.clone(),
        Arc::new(SecretRedactor::default()),
        tx,
    );
    let app = build_webhook_router(srv_state);
    let valid_uri = format!("/tg/{PATH_SECRET}");

    let mut statuses = Vec::new();
    for uid in [201i64, 202, 203] {
        let req = Request::builder()
            .method("POST")
            .uri(&valid_uri)
            .header("content-type", "application/json")
            .header("x-telegram-bot-api-secret-token", HEADER_SECRET)
            .body(Body::from(sample_update_json(uid, 999999, "intruder")))
            .unwrap();
        statuses.push(app.clone().oneshot(req).await.unwrap().status());
    }
    assert_eq!(statuses[0], StatusCode::OK);
    assert_eq!(statuses[1], StatusCode::OK);
    assert_eq!(statuses[2], StatusCode::TOO_MANY_REQUESTS);

    let cfg = AppConfig {
        telegram: TelegramConfig {
            allowed_user_ids: vec![111],
            ..Default::default()
        },
        agy: AgyConfig {
            default_cwd: dir.clone(),
            ..Default::default()
        },
        storage: StorageConfig {
            db_path: dir.join("state.db"),
            ..Default::default()
        },
        ..Default::default()
    };
    let redactor = Arc::new(SecretRedactor::default());
    let guard = AccessGuard::from_config(&cfg.telegram).unwrap();
    let tg = Arc::new(MockWebhookTgApi::new(WebhookInfo::default()));
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let acp = Arc::new(AcpClient::new(
        cfg.agy.clone(),
        Arc::clone(&redactor),
        ev_tx,
    ));
    let engine = BotEngine::new(cfg, Arc::clone(&tg), acp, storage.clone(), guard, redactor);

    let intruder_upd = rx.try_recv().unwrap();
    engine.handle_update(intruder_upd).await.unwrap();
    assert!(tg.recorded_calls().await.is_empty());
    let audits = storage.recent_audit(5).unwrap();
    assert_eq!(audits[0].event_type, "unauthorized_message");

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_polling_deletes_webhook_and_ensure_webhook_idempotency() {
    let (dir, storage) = temp_db("poll_mode");
    let cfg = AppConfig {
        telegram: TelegramConfig {
            ingress: IngressMode::Polling,
            allowed_user_ids: vec![111],
            ..Default::default()
        },
        agy: AgyConfig {
            default_cwd: dir.clone(),
            ..Default::default()
        },
        storage: StorageConfig {
            db_path: dir.join("state.db"),
            ..Default::default()
        },
        ..Default::default()
    };
    let redactor = Arc::new(SecretRedactor::default());
    let guard = AccessGuard::from_config(&cfg.telegram).unwrap();
    let tg = Arc::new(MockWebhookTgApi::new(WebhookInfo {
        url: "https://old.example/tg/abc".to_owned(),
        ..Default::default()
    }));
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let acp = Arc::new(AcpClient::new(
        cfg.agy.clone(),
        Arc::clone(&redactor),
        ev_tx,
    ));
    let engine = BotEngine::new(cfg, Arc::clone(&tg), acp, storage, guard, redactor);

    let notify = Arc::clone(&tg.get_updates_done);
    let shut = Arc::new(tokio::sync::Notify::new());
    let shut_wait = Arc::clone(&shut);
    let task = tokio::spawn(async move {
        engine
            .run_with_shutdown(async move {
                shut_wait.notified().await;
            })
            .await
    });
    notify.notified().await;
    shut.notify_one();
    task.await.unwrap().unwrap();

    let calls = tg.recorded_calls().await;
    let del_pos = calls.iter().position(|c| c == "deleteWebhook").unwrap();
    let get_pos = calls.iter().position(|c| c == "getUpdates").unwrap();
    assert!(del_pos < get_pos);

    let full_url = format!("https://8787-box.instabox.tech/tg/{PATH_SECRET}");
    let info1 =
        agy_tg::app::router::ensure_telegram_webhook(tg.as_ref(), &full_url, HEADER_SECRET, 1)
            .await
            .unwrap();
    assert_eq!(info1.url, full_url);
    assert_eq!(ALLOWED_UPDATES.len(), 5);

    let before = tg.recorded_calls().await.len();
    let info2 =
        agy_tg::app::router::ensure_telegram_webhook(tg.as_ref(), &full_url, HEADER_SECRET, 1)
            .await
            .unwrap();
    assert_eq!(info2.url, full_url);
    let after_calls = &tg.recorded_calls().await[before..];
    assert!(after_calls.iter().all(|c| !c.starts_with("setWebhook:")));

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_webhook_mode_registers_and_keeps_webhook_on_shutdown() {
    let (dir, storage) = temp_db("wh_shutdown");
    let cfg = AppConfig {
        telegram: TelegramConfig {
            ingress: IngressMode::Webhook,
            allowed_user_ids: vec![111],
            ..Default::default()
        },
        webhook: WebhookConfig {
            listen_addr: "127.0.0.1:0".to_owned(),
            public_url: "https://8787-box.instabox.tech?_token=ibp_1234567890abcdef".to_owned(),
            port_access: PortAccessMode::Private,
            path_secret: Some(secrecy::SecretString::from(PATH_SECRET.to_owned())),
            secret_token: Some(secrecy::SecretString::from(HEADER_SECRET.to_owned())),
            ..Default::default()
        },
        agy: AgyConfig {
            default_cwd: dir.clone(),
            ..Default::default()
        },
        storage: StorageConfig {
            db_path: dir.join("state.db"),
            ..Default::default()
        },
        ..Default::default()
    };
    let redactor = Arc::new(SecretRedactor::new(cfg.secret_literals()));
    let guard = AccessGuard::from_config(&cfg.telegram).unwrap();
    let tg = Arc::new(MockWebhookTgApi::new(WebhookInfo::default()));
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let acp = Arc::new(AcpClient::new(
        cfg.agy.clone(),
        Arc::clone(&redactor),
        ev_tx,
    ));
    let engine = BotEngine::new(cfg, Arc::clone(&tg), acp, storage, guard, redactor);
    let state_ref = Arc::clone(&engine.state);

    let shut = Arc::new(tokio::sync::Notify::new());
    let shut_wait = Arc::clone(&shut);
    let task = tokio::spawn(async move {
        engine
            .run_with_shutdown(async move {
                shut_wait.notified().await;
            })
            .await
    });

    for _ in 0..40 {
        if state_ref.webhook_status.lock().await.listening {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    assert!(state_ref.webhook_status.lock().await.listening);
    shut.notify_one();
    task.await.unwrap().unwrap();

    let calls = tg.recorded_calls().await;
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("setWebhook:https://8787-box.instabox.tech/tg/"))
    );
    assert!(calls.iter().all(|c| c != "deleteWebhook"));

    let _ = fs::remove_dir_all(&dir);
}
