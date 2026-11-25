use crate::security::SecretRedactor;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;

const IDENTITY_FILE: &str = "/etc/instabox/identity";

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineRunInfo {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub max_run_minutes: i64,
    #[serde(default)]
    pub run_started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub auto_suspend_after_seconds: Option<u64>,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum InstaboxApiError {
    #[error("instabox api unauthorized or missing permissions")]
    Unauthorized,
    #[error("instabox sandbox in cooldown for {retry_after}s")]
    Cooldown { retry_after: u64 },
    #[error("instabox api transient error: {0}")]
    Transient(String),
    #[error("instabox api error: {0}")]
    Other(String),
}

#[async_trait]
pub trait InstaboxApi: Send + Sync {
    async fn put_activity_lease(
        &self,
        task_id: &str,
        ttl_secs: u64,
    ) -> Result<(), InstaboxApiError>;
    async fn delete_activity_lease(&self, task_id: &str) -> Result<(), InstaboxApiError>;
    async fn get_machine(&self) -> Result<MachineRunInfo, InstaboxApiError>;
}

pub fn resolve_machine_id(configured: &str) -> Option<String> {
    resolve_machine_id_from_file(configured, Path::new(IDENTITY_FILE))
}

pub fn resolve_machine_id_from_file(configured: &str, path: &Path) -> Option<String> {
    let clean = configured.trim();
    if !clean.is_empty() {
        return Some(clean.to_owned());
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

pub struct HttpInstaboxApi {
    http: Client,
    base_url: String,
    machine_id: String,
    api_key: String,
    redactor: Arc<SecretRedactor>,
}

impl HttpInstaboxApi {
    pub fn new(
        base_url: String,
        machine_id: String,
        api_key: String,
        redactor: Arc<SecretRedactor>,
    ) -> Result<Self, InstaboxApiError> {
        let mut builder = Client::builder().timeout(Duration::from_secs(20));
        if let Ok(ca_path) = std::env::var("SSL_CERT_FILE")
            && let Ok(pem) = std::fs::read(&ca_path)
            && let Ok(certs) = reqwest::Certificate::from_pem_bundle(&pem)
        {
            for cert in certs {
                builder = builder.add_root_certificate(cert);
            }
        }
        let http = builder
            .build()
            .map_err(|e| InstaboxApiError::Other(redactor.redact(&e.to_string())))?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            machine_id,
            api_key,
            redactor,
        })
    }

    fn machine_url(&self, suffix: &str) -> String {
        format!(
            "{}/v1/machines/{}{}",
            self.base_url, self.machine_id, suffix
        )
    }

    fn classify_status(&self, status: u16, body: &str) -> InstaboxApiError {
        let clean = self.redactor.redact(body);
        match status {
            401 | 403 => InstaboxApiError::Unauthorized,
            409 => {
                let retry_after = serde_json::from_str::<serde_json::Value>(body)
                    .ok()
                    .and_then(|v| v.get("retryAfterSeconds").and_then(|x| x.as_u64()))
                    .unwrap_or(60);
                InstaboxApiError::Cooldown { retry_after }
            }
            429 | 500..=599 => InstaboxApiError::Transient(format!("HTTP {status}: {clean}")),
            _ => InstaboxApiError::Other(format!("HTTP {status}: {clean}")),
        }
    }
}

#[async_trait]
impl InstaboxApi for HttpInstaboxApi {
    async fn put_activity_lease(
        &self,
        task_id: &str,
        ttl_secs: u64,
    ) -> Result<(), InstaboxApiError> {
        let url = self.machine_url(&format!("/activity-leases/{task_id}"));
        let resp = self
            .http
            .put(&url)
            .header("X-API-Key", &self.api_key)
            .json(&json!({ "ttlSeconds": ttl_secs }))
            .send()
            .await
            .map_err(|e| InstaboxApiError::Transient(self.redactor.redact(&e.to_string())))?;
        let status = resp.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(());
        }
        let body = resp.text().await.unwrap_or_default();
        Err(self.classify_status(status, &body))
    }

    async fn delete_activity_lease(&self, task_id: &str) -> Result<(), InstaboxApiError> {
        let url = self.machine_url(&format!("/activity-leases/{task_id}"));
        let resp = self
            .http
            .delete(&url)
            .header("X-API-Key", &self.api_key)
            .send()
            .await
            .map_err(|e| InstaboxApiError::Transient(self.redactor.redact(&e.to_string())))?;
        let status = resp.status().as_u16();
        if (200..300).contains(&status) || status == 404 {
            return Ok(());
        }
        let body = resp.text().await.unwrap_or_default();
        Err(self.classify_status(status, &body))
    }

    async fn get_machine(&self) -> Result<MachineRunInfo, InstaboxApiError> {
        let url = self.machine_url("");
        let resp = self
            .http
            .get(&url)
            .header("X-API-Key", &self.api_key)
            .send()
            .await
            .map_err(|e| InstaboxApiError::Transient(self.redactor.redact(&e.to_string())))?;
        let status = resp.status().as_u16();
        let body = resp
            .text()
            .await
            .map_err(|e| InstaboxApiError::Transient(self.redactor.redact(&e.to_string())))?;
        if !(200..300).contains(&status) {
            return Err(self.classify_status(status, &body));
        }
        serde_json::from_str::<MachineRunInfo>(&body)
            .map_err(|e| InstaboxApiError::Other(self.redactor.redact(&e.to_string())))
    }
}
