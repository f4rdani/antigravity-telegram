use crate::error::{AppError, VerificationLink};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::{Duration, timeout};

pub struct LoginSession {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: ChildStdout,
    stderr_task: Option<tokio::task::JoinHandle<String>>,
    pub auth_url: String,
}

impl LoginSession {
    pub async fn start(agy_binary: &Path) -> Result<Self, AppError> {
        let mut cmd = Command::new(agy_binary);
        crate::security::strip_child_env(&mut cmd);
        let mut child = cmd
            .args(["acp", "--login"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;

        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().ok_or_else(|| {
            AppError::AcpDisconnected("missing stdout on login process".to_owned())
        })?;
        let stderr_task = child.stderr.take().map(|mut err_pipe| {
            tokio::spawn(async move {
                let mut err_buf = Vec::new();
                let mut chunk = [0u8; 2048];
                while let Ok(n) = err_pipe.read(&mut chunk).await {
                    if n == 0 {
                        break;
                    }
                    if err_buf.len() < 65_536 {
                        let room = 65_536 - err_buf.len();
                        err_buf.extend_from_slice(&chunk[..n.min(room)]);
                    }
                }
                String::from_utf8_lossy(&err_buf).into_owned()
            })
        });

        let mut collected = String::new();
        let mut buf = [0u8; 2048];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(12);

        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline - now;
            match timeout(remaining, stdout.read(&mut buf)).await {
                Ok(Ok(0)) => break,
                Ok(Ok(n)) => {
                    collected.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if collected.contains("https://") && collected.contains("Enter:") {
                        break;
                    }
                    if collected.contains("https://") && collected.contains('\n') {
                        tokio::time::sleep(Duration::from_millis(120)).await;
                        if let Ok(Ok(m)) =
                            timeout(Duration::from_millis(150), stdout.read(&mut buf)).await
                            && m > 0
                        {
                            collected.push_str(&String::from_utf8_lossy(&buf[..m]));
                        }
                        break;
                    }
                }
                Ok(Err(e)) => return Err(AppError::Io(e)),
                Err(_) => break,
            }
        }

        let links = extract_urls_from_text(&collected);
        let auth_url = links
            .into_iter()
            .find(|l| l.url.contains("accounts.google.com") || l.url.starts_with("https://"))
            .map(|l| l.url)
            .ok_or_else(|| AppError::AcpRpc {
                code: -32000,
                message: format!("failed to extract login URL from agy output: {collected}"),
            })?;

        Ok(Self {
            child,
            stdin,
            stdout,
            stderr_task,
            auth_url,
        })
    }

    pub async fn submit_code(mut self, code_or_url: &str) -> Result<String, AppError> {
        let trimmed = code_or_url.trim();
        if trimmed.is_empty() {
            return Err(AppError::Config(
                "authorization code cannot be empty".to_owned(),
            ));
        }
        if let Some(mut stdin) = self.stdin.take() {
            stdin.write_all(trimmed.as_bytes()).await?;
            stdin.write_all(b"\n").await?;
            stdin.flush().await?;
            drop(stdin);
        }

        let mut out = String::new();
        let mut buf = [0u8; 2048];
        let wait_fut = async {
            while let Ok(n) = self.stdout.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                out.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            self.child.wait().await
        };

        let status = timeout(Duration::from_secs(30), wait_fut)
            .await
            .map_err(|_| AppError::AcpRpc {
                code: -32000,
                message: "login confirmation timed out after 30s".to_owned(),
            })??;

        let err_text = if let Some(handle) = self.stderr_task.take() {
            match timeout(Duration::from_secs(2), handle).await {
                Ok(Ok(s)) => s,
                _ => String::new(),
            }
        } else {
            String::new()
        };

        if status.success() {
            let msg = out.trim();
            if msg.is_empty() {
                Ok("Sign-in succeeded.".to_owned())
            } else {
                Ok(msg.to_owned())
            }
        } else {
            let combined = if err_text.trim().is_empty() {
                out.trim().to_owned()
            } else {
                format!("{}\n{}", out.trim(), err_text.trim())
            };
            Err(AppError::AcpRpc {
                code: -32000,
                message: combined,
            })
        }
    }

    pub async fn cancel(mut self) {
        let _ = self.child.kill().await;
        if let Some(h) = self.stderr_task.take() {
            h.abort();
        }
    }
}

pub fn file_len_or_zero(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

pub fn detect_verification_needed(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("verification required")
        || lower.contains("verify your account")
        || lower.contains("eligibility check failed")
        || lower.contains("permission_denied (code 403)")
        || lower.contains("validation_url")
}

pub fn extract_verification_links_from_log(
    log_path: &Path,
    since_offset: u64,
) -> Vec<VerificationLink> {
    let Ok(mut file) = std::fs::File::open(log_path) else {
        return Vec::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = if len < since_offset { 0 } else { since_offset };
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let slice = if bytes.len() > 262_144 {
        &bytes[bytes.len() - 262_144..]
    } else {
        &bytes[..]
    };
    let text = String::from_utf8_lossy(slice);
    parse_verification_links_from_log_text(&text)
}

pub fn extract_verification_links_with_fallback(
    log_path: &Path,
    turn_offset: u64,
    process_start_offset: u64,
) -> Vec<VerificationLink> {
    let primary = extract_verification_links_from_log(log_path, turn_offset);
    if !primary.is_empty() {
        return primary;
    }
    let current_len = file_len_or_zero(log_path);
    let effective_proc = if current_len < process_start_offset || turn_offset < process_start_offset
    {
        0
    } else {
        process_start_offset
    };
    if effective_proc >= turn_offset {
        return primary;
    }
    extract_verification_links_from_log(log_path, effective_proc)
}

pub fn parse_verification_links_from_log_text(text: &str) -> Vec<VerificationLink> {
    let mut links = Vec::new();

    for key in ["\"validation_url\"", "\"validation_learn_more_url\""] {
        let mut key_matches = Vec::new();
        let mut cursor = 0;
        while let Some(rel) = text[cursor..].find(key) {
            let idx = cursor + rel + key.len();
            if let Some(val) = extract_json_string_value(&text[idx..]) {
                let unescaped = unescape_json_url(&val);
                if unescaped.starts_with("https://") {
                    let label = if key.contains("learn_more") {
                        "Learn More".to_owned()
                    } else {
                        "Verify Your Account".to_owned()
                    };
                    key_matches.push(VerificationLink {
                        label,
                        url: unescaped,
                    });
                }
            }
            cursor = idx;
        }
        for item in key_matches.into_iter().rev() {
            push_unique_link(&mut links, item);
        }
    }

    let mut link_blocks = Vec::new();
    let mut cursor = 0;
    while let Some(rel) = text[cursor..].find("\"links\"") {
        let idx = cursor + rel + 7;
        if let Some(arr_start) = text[idx..].find('[')
            && let Some(arr_end) = find_matching_bracket(&text[idx + arr_start..])
        {
            let json_arr = &text[idx + arr_start..idx + arr_start + arr_end + 1];
            if let Ok(items) = serde_json::from_str::<Vec<Value>>(json_arr) {
                let mut block = Vec::new();
                for item in items {
                    if let Some(url) = item.get("url").and_then(Value::as_str) {
                        let clean = unescape_json_url(url);
                        if clean.starts_with("https://") {
                            let label = item
                                .get("description")
                                .and_then(Value::as_str)
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or("Open Link")
                                .to_owned();
                            block.push(VerificationLink { label, url: clean });
                        }
                    }
                }
                if !block.is_empty() {
                    link_blocks.push(block);
                }
            }
        }
        cursor = idx;
    }
    for block in link_blocks.into_iter().rev() {
        for item in block {
            push_unique_link(&mut links, item);
        }
    }

    if links.is_empty() {
        for link in extract_urls_from_text(text) {
            if link.url.contains("accounts.google.com") || link.url.contains("support.google.com") {
                push_unique_link(&mut links, link);
            }
        }
    }

    links
}

pub fn extract_urls_from_text(text: &str) -> Vec<VerificationLink> {
    let normalized = text.replace("\\u0026", "&").replace("\\/", "/");
    let mut links = Vec::new();
    let mut cursor = 0;
    while let Some(rel) = normalized[cursor..].find("https://") {
        let start = cursor + rel;
        let rest = &normalized[start..];
        let mut end = 0;
        for (idx, ch) in rest.char_indices() {
            if ch.is_whitespace() || matches!(ch, '"' | '\'' | '<' | '>' | ')' | ']') {
                break;
            }
            end = idx + ch.len_utf8();
        }
        let raw = rest[..end].trim_end_matches(['.', ',', ';']);
        if raw.len() > "https://".len() {
            let label = if raw.contains("accounts.google.com/v3/signin") {
                "Verify Your Account".to_owned()
            } else if raw.contains("accounts.google.com/o/oauth2") {
                "Login with Google".to_owned()
            } else if raw.contains("support.google.com") {
                "Learn More".to_owned()
            } else {
                "Open Link".to_owned()
            };
            push_unique_link(
                &mut links,
                VerificationLink {
                    label,
                    url: raw.to_owned(),
                },
            );
        }
        cursor = start + end.max(1);
    }
    links
}

fn push_unique_link(target: &mut Vec<VerificationLink>, candidate: VerificationLink) {
    if let Some(existing) = target.iter_mut().find(|l| l.url == candidate.url) {
        if existing.label == "Open Link" && candidate.label != "Open Link" {
            existing.label = candidate.label;
        }
        return;
    }
    target.push(candidate);
}

fn extract_json_string_value(rest: &str) -> Option<String> {
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    if !after.starts_with('"') {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    for ch in after[1..].chars() {
        if escaped {
            out.push('\\');
            out.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            return Some(out);
        }
        out.push(ch);
    }
    None
}

fn find_matching_bracket(s: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn unescape_json_url(raw: &str) -> String {
    raw.replace("\\u0026", "&")
        .replace("\\u003d", "=")
        .replace("\\/", "/")
}
