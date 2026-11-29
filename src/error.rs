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

impl AppError {
    pub fn is_session_missing(&self) -> bool {
        match self {
            Self::AcpRpc { code, message } => {
                if *code == -32002 {
                    return true;
                }
                let m = message.to_ascii_lowercase();
                m.contains("session not found")
                    || m.contains("unknown session")
                    || m.contains("no such session")
                    || m.contains("invalid session")
                    || m.contains("session does not exist")
                    || m.contains("session closed")
                    || m.contains("session expired")
            }
            _ => false,
        }
    }

    pub fn is_transient_acp_disconnect(&self) -> bool {
        match self {
            Self::AcpDisconnected(_) => true,
            Self::AcpRpc { code, message } => {
                if *code == -32099 {
                    return true;
                }
                let m = message.to_ascii_lowercase();
                (*code == -32001 && m.contains("rpc timeout"))
                    || m.contains("stdout closed")
                    || m.contains("not connected")
                    || m.contains("broken pipe")
            }
            _ => false,
        }
    }

    pub fn is_retryable_session_error(&self) -> bool {
        self.is_session_missing() || self.is_transient_acp_disconnect()
    }
}
