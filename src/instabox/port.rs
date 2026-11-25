use crate::config::PortAccessMode;
use crate::error::AppError;
use crate::security::strip_child_env;
use serde::Deserialize;
use std::process::Stdio;
use tokio::process::Command;
use tokio::time::{Duration, timeout};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PublishedPortJson {
    #[serde(default)]
    url: String,
    #[serde(default)]
    access: String,
    #[serde(default)]
    token_url: Option<String>,
}

pub fn extract_base_url_from_publish_json(
    raw: &str,
    resolved_access: PortAccessMode,
) -> Result<Option<String>, AppError> {
    let parsed: PublishedPortJson = serde_json::from_str(raw)
        .map_err(|e| AppError::Config(format!("invalid instabox-port JSON: {e}")))?;
    match resolved_access {
        PortAccessMode::Private => {
            if parsed.access == "private" {
                Ok(parsed.token_url.filter(|s| !s.trim().is_empty()))
            } else {
                Ok(None)
            }
        }
        PortAccessMode::Public | PortAccessMode::Auto => {
            if parsed.url.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(parsed.url))
            }
        }
    }
}

pub async fn ensure_published_port(
    port: u16,
    name: &str,
    access: PortAccessMode,
) -> Result<String, AppError> {
    let resolved = access.resolve();
    let mut cmd = Command::new("instabox-port");
    strip_child_env(&mut cmd);
    cmd.arg("publish")
        .arg(port.to_string())
        .arg("--name")
        .arg(name)
        .arg("--json");
    match resolved {
        PortAccessMode::Private | PortAccessMode::Auto => {
            cmd.arg("--private");
        }
        PortAccessMode::Public => {
            cmd.arg("--public");
        }
    }
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = timeout(Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| AppError::Config("instabox-port publish timed out".to_owned()))??;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Config(format!(
            "instabox-port publish failed: {}",
            err.trim()
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    if let Some(url) = extract_base_url_from_publish_json(&stdout, resolved)? {
        return Ok(url);
    }
    if resolved == PortAccessMode::Private {
        let mut rot = Command::new("instabox-port");
        strip_child_env(&mut rot);
        rot.arg("publish")
            .arg(port.to_string())
            .arg("--name")
            .arg(name)
            .arg("--private")
            .arg("--rotate-token")
            .arg("--json")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let rot_out = timeout(Duration::from_secs(20), rot.output())
            .await
            .map_err(|_| AppError::Config("instabox-port rotate timed out".to_owned()))??;
        if rot_out.status.success() {
            let s = String::from_utf8_lossy(&rot_out.stdout);
            if let Some(url) = extract_base_url_from_publish_json(&s, resolved)? {
                return Ok(url);
            }
        }
    }
    Err(AppError::Config(
        "instabox-port publish succeeded without a usable URL".to_owned(),
    ))
}
