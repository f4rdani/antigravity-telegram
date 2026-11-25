use crate::error::AppError;
use crate::security::{SecretRedactor, constant_time_eq};
use crate::storage::Storage;
use crate::telegram::types::Update;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, Semaphore, mpsc, watch};
use tokio::time::{Duration, Instant, timeout};
use tracing::{info, warn};

const TELEGRAM_SECRET_HEADER: &str = "x-telegram-bot-api-secret-token";
const SEEN_UPDATE_RETENTION_SECS: i64 = 48 * 3600;

#[derive(Clone)]
pub struct WebhookSecrets {
    pub path_secret: String,
    pub secret_token: String,
}

impl WebhookSecrets {
    pub fn expected_path(&self) -> String {
        format!("/tg/{}", self.path_secret)
    }
}

impl fmt::Debug for WebhookSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookSecrets")
            .field("path_secret", &"[REDACTED]")
            .field("secret_token", &"[REDACTED]")
            .finish()
    }
}

pub fn compose_webhook_url(base_url: &str, path_secret: &str) -> Result<String, AppError> {
    let trimmed = base_url.trim();
    if !trimmed.starts_with("https://") {
        return Err(AppError::Config(
            "webhook base URL must use https://".to_owned(),
        ));
    }
    if path_secret.len() < 32
        || !path_secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(AppError::Config(
            "webhook path_secret must be >=32 chars of [A-Za-z0-9_-]".to_owned(),
        ));
    }
    let (base_no_query, query) = match trimmed.split_once('?') {
        Some((left, right)) => (left, Some(right)),
        None => (trimmed, None),
    };
    let clean_base = base_no_query.trim_end_matches('/');
    let suffix = format!("/tg/{path_secret}");
    let with_path = if clean_base.ends_with(&suffix) {
        clean_base.to_owned()
    } else {
        format!("{clean_base}{suffix}")
    };
    match query {
        Some(q) if !q.is_empty() => Ok(format!("{with_path}?{q}")),
        _ => Ok(with_path),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebhookVerdict {
    Accept,
    NotFound,
    MethodNotAllowed,
    UnsupportedMediaType,
    PayloadTooLarge,
    RateLimited,
}

pub fn authorize_webhook_head(
    method: &Method,
    path: &str,
    headers: &HeaderMap,
    expected: &WebhookSecrets,
    rate_allowed: bool,
) -> WebhookVerdict {
    if !rate_allowed {
        return WebhookVerdict::RateLimited;
    }
    let expected_path = expected.expected_path();
    if !constant_time_eq(path.as_bytes(), expected_path.as_bytes()) {
        return WebhookVerdict::NotFound;
    }
    if method != Method::POST {
        return WebhookVerdict::MethodNotAllowed;
    }
    let presented = headers
        .get(TELEGRAM_SECRET_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if presented.is_empty()
        || !constant_time_eq(presented.as_bytes(), expected.secret_token.as_bytes())
    {
        return WebhookVerdict::NotFound;
    }
    if let Some(ct) = headers.get(axum::http::header::CONTENT_TYPE) {
        let ok = ct
            .to_str()
            .map(|s| {
                s.split(';')
                    .next()
                    .map(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if !ok {
            return WebhookVerdict::UnsupportedMediaType;
        }
    } else {
        return WebhookVerdict::UnsupportedMediaType;
    }
    WebhookVerdict::Accept
}

pub fn authorize_webhook_request(
    method: &Method,
    path: &str,
    headers: &HeaderMap,
    body_len: usize,
    max_body_bytes: usize,
    expected: &WebhookSecrets,
    rate_allowed: bool,
) -> WebhookVerdict {
    let head = authorize_webhook_head(method, path, headers, expected, rate_allowed);
    if head != WebhookVerdict::Accept {
        return head;
    }
    if body_len > max_body_bytes {
        return WebhookVerdict::PayloadTooLarge;
    }
    WebhookVerdict::Accept
}

#[derive(Debug)]
pub struct TokenBucket {
    tokens: f64,
    burst: f64,
    rps: f64,
    last_refill: Instant,
}

impl TokenBucket {
    pub fn new(rps: u32, burst: u32) -> Self {
        let b = burst.max(1) as f64;
        Self {
            tokens: b,
            burst: b,
            rps: rps.max(1) as f64,
            last_refill: Instant::now(),
        }
    }

    pub fn try_acquire(&mut self, now: Instant) -> bool {
        let elapsed = now.duration_since(self.last_refill).as_secs_f64();
        self.last_refill = now;
        self.tokens = (self.tokens + elapsed * self.rps).min(self.burst);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

pub struct WebhookServerState {
    pub secrets: WebhookSecrets,
    pub max_body_bytes: usize,
    pub request_timeout: Duration,
    pub concurrency: Arc<Semaphore>,
    pub rate_limiter: Mutex<TokenBucket>,
    pub storage: Storage,
    pub redactor: Arc<SecretRedactor>,
    pub update_tx: mpsc::Sender<Update>,
    auth_failures: AtomicU64,
    accepted_count: AtomicU64,
}

impl WebhookServerState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        secrets: WebhookSecrets,
        max_body_bytes: usize,
        request_timeout: Duration,
        max_concurrent_requests: usize,
        rate_limit_rps: u32,
        rate_limit_burst: u32,
        storage: Storage,
        redactor: Arc<SecretRedactor>,
        update_tx: mpsc::Sender<Update>,
    ) -> Arc<Self> {
        Arc::new(Self {
            secrets,
            max_body_bytes,
            request_timeout,
            concurrency: Arc::new(Semaphore::new(max_concurrent_requests.max(1))),
            rate_limiter: Mutex::new(TokenBucket::new(rate_limit_rps, rate_limit_burst)),
            storage,
            redactor,
            update_tx,
            auth_failures: AtomicU64::new(0),
            accepted_count: AtomicU64::new(0),
        })
    }

    fn record_auth_failure(&self, method: &Method) {
        let count = self.auth_failures.fetch_add(1, Ordering::Relaxed) + 1;
        if count <= 5 || count.is_power_of_two() || count.is_multiple_of(100) {
            warn!(
                total_failures = count,
                %method,
                "rejected unauthorized or invalid webhook probe"
            );
        }
    }
}

pub fn build_webhook_router(state: Arc<WebhookServerState>) -> Router {
    Router::new()
        .fallback(handle_webhook_request)
        .layer(DefaultBodyLimit::disable())
        .with_state(state)
}

async fn handle_webhook_request(
    State(state): State<Arc<WebhookServerState>>,
    req: Request<Body>,
) -> Response {
    let rate_allowed = {
        let mut bucket = state.rate_limiter.lock().await;
        bucket.try_acquire(Instant::now())
    };
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let headers = req.headers().clone();

    match authorize_webhook_head(&method, &path, &headers, &state.secrets, rate_allowed) {
        WebhookVerdict::RateLimited => {
            return (StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded").into_response();
        }
        WebhookVerdict::NotFound => {
            state.record_auth_failure(&method);
            return (StatusCode::NOT_FOUND, "not found").into_response();
        }
        WebhookVerdict::MethodNotAllowed => {
            return (StatusCode::METHOD_NOT_ALLOWED, "method not allowed").into_response();
        }
        WebhookVerdict::UnsupportedMediaType => {
            return (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "expected application/json",
            )
                .into_response();
        }
        WebhookVerdict::PayloadTooLarge => {
            return (StatusCode::PAYLOAD_TOO_LARGE, "payload too large").into_response();
        }
        WebhookVerdict::Accept => {}
    }

    if let Some(len_hdr) = headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        && let Ok(declared) = len_hdr.trim().parse::<usize>()
        && declared > state.max_body_bytes
    {
        return (StatusCode::PAYLOAD_TOO_LARGE, "payload too large").into_response();
    }

    let Ok(_permit) = state.concurrency.clone().try_acquire_owned() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "server busy").into_response();
    };

    let read_res = timeout(
        state.request_timeout,
        to_bytes(req.into_body(), state.max_body_bytes),
    )
    .await;
    let body = match read_res {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => {
            return (StatusCode::PAYLOAD_TOO_LARGE, "payload too large").into_response();
        }
        Err(_) => {
            return (StatusCode::REQUEST_TIMEOUT, "request body timeout").into_response();
        }
    };

    let update: Update = match serde_json::from_slice(&body) {
        Ok(u) => u,
        Err(e) => {
            let clean = state.redactor.redact(&e.to_string());
            warn!(error = %clean, "malformed webhook update JSON");
            return (StatusCode::BAD_REQUEST, "invalid json").into_response();
        }
    };

    let now_epoch = Utc::now().timestamp();
    match state.storage.mark_update_seen(update.update_id, now_epoch) {
        Ok(true) => {}
        Ok(false) => {
            return (StatusCode::OK, "duplicate").into_response();
        }
        Err(e) => {
            let clean = state.redactor.redact(&e.to_string());
            warn!(error = %clean, "failed recording seen update");
            return (StatusCode::INTERNAL_SERVER_ERROR, "storage error").into_response();
        }
    }

    let _ = state.storage.set_last_update_id(update.update_id);
    let seq = state.accepted_count.fetch_add(1, Ordering::Relaxed) + 1;
    if seq.is_multiple_of(200) {
        let cutoff = now_epoch - SEEN_UPDATE_RETENTION_SECS;
        let _ = state.storage.prune_seen_updates(cutoff);
    }

    if state.update_tx.send(update).await.is_err() {
        return (StatusCode::SERVICE_UNAVAILABLE, "engine shutting down").into_response();
    }

    (StatusCode::OK, "ok").into_response()
}

pub async fn serve_webhook(
    listen_addr: &str,
    state: Arc<WebhookServerState>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), AppError> {
    let addr: SocketAddr = listen_addr.parse().map_err(|e| {
        AppError::Config(format!(
            "invalid webhook listen address '{listen_addr}': {e}"
        ))
    })?;
    let listener = TcpListener::bind(addr).await?;
    info!(listen = %addr, "telegram webhook listener bound");
    let app = build_webhook_router(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            while !*shutdown_rx.borrow() {
                if shutdown_rx.changed().await.is_err() {
                    break;
                }
            }
        })
        .await
        .map_err(AppError::Io)
}
