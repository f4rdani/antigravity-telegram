use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationLink {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Error)]
pub enum AppError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("authentication required")]
    AuthRequired,
    #[error("account verification required: {summary}")]
    VerificationRequired {
        summary: String,
        links: Vec<VerificationLink>,
    },
    #[error("acp rpc error ({code}): {message}")]
    AcpRpc { code: i64, message: String },
    #[error("acp process disconnected: {0}")]
    AcpDisconnected(String),
    #[error("telegram api error ({status}): {description}")]
    TelegramApi {
        status: u16,
        description: String,
        retry_after: Option<u64>,
    },
    #[error("storage error: {0}")]
    Storage(String),
    #[error("security error: {0}")]
    Security(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}
