use crate::config::TelegramConfig;
use crate::error::AppError;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

pub const CHILD_ENV_DENYLIST: &[&str] = &[
    "TELEGRAM_BOT_TOKEN",
    "INSTABOX_API_KEY",
    "AGY_TG_WEBHOOK_SECRET",
    "AGY_TG_WEBHOOK_PATH_SECRET",
    "AGY_TG_WEBHOOK_URL",
];

pub fn strip_child_env(cmd: &mut tokio::process::Command) {
    for key in CHILD_ENV_DENYLIST {
        cmd.env_remove(key);
    }
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Debug, Clone)]
pub struct AccessGuard {
    allowed_users: HashSet<i64>,
    allowed_chats: Option<HashSet<i64>>,
}

impl AccessGuard {
    pub fn from_config(cfg: &TelegramConfig) -> Result<Self, AppError> {
        if cfg.allowed_user_ids.is_empty() {
            return Err(AppError::Config(
                "telegram.allowed_user_ids cannot be empty".to_owned(),
            ));
        }
        let allowed_users = cfg.allowed_user_ids.iter().copied().collect();
        let allowed_chats = if cfg.allowed_chat_ids.is_empty() {
            None
        } else {
            Some(cfg.allowed_chat_ids.iter().copied().collect())
        };
        Ok(Self {
            allowed_users,
            allowed_chats,
        })
    }

    pub fn is_authorized(&self, user_id: i64, chat_id: i64) -> bool {
        if !self.allowed_users.contains(&user_id) {
            return false;
        }
        if let Some(chats) = &self.allowed_chats {
            return chats.contains(&chat_id);
        }
        true
    }

    pub fn is_chat_allowed(&self, chat_id: i64) -> bool {
        if let Some(chats) = &self.allowed_chats {
            return chats.contains(&chat_id);
        }
        true
    }
}

#[derive(Debug, Clone, Default)]
pub struct SecretRedactor {
    literals: Vec<String>,
}

impl SecretRedactor {
    pub fn new(literals: Vec<String>) -> Self {
        let filtered = literals.into_iter().filter(|s| s.len() >= 8).collect();
        Self { literals: filtered }
    }

    pub fn add_secret(&mut self, secret: String) {
        if secret.len() >= 8 && !self.literals.contains(&secret) {
            self.literals.push(secret);
        }
    }

    pub fn redact(&self, input: &str) -> String {
        let mut out = input.to_owned();
        for lit in &self.literals {
            if out.contains(lit) {
                out = out.replace(lit, "[REDACTED]");
            }
        }
        out = redact_prefixed_token(&out, "ibk_", 16, "[REDACTED_IBK]");
        out = redact_prefixed_token(&out, "ibp_", 16, "[REDACTED_IBP]");
        out = redact_prefixed_token(&out, "AIza", 24, "[REDACTED_GOOGLE_KEY]");
        out = redact_prefixed_token(&out, "ya29.", 20, "[REDACTED_OAUTH_TOKEN]");
        out = redact_prefixed_token(&out, "Bearer ", 16, "Bearer [REDACTED]");
        out = redact_prefixed_token(&out, "bot", 20, "bot[REDACTED]");
        out
    }
}

fn redact_prefixed_token(input: &str, prefix: &str, min_tail: usize, replacement: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = input[cursor..].find(prefix) {
        let start = cursor + rel;
        let tail_start = start + prefix.len();
        let bytes = input.as_bytes();
        let mut end = tail_start;
        while end < bytes.len() && is_token_char(bytes[end]) {
            end += 1;
        }
        let tail_len = end - tail_start;
        if prefix == "bot" {
            let tail = &input[tail_start..end];
            if let Some(colon) = tail.find(':') {
                let left_digits = colon >= 6 && tail[..colon].bytes().all(|b| b.is_ascii_digit());
                let right_ok = tail.len() - colon > 15;
                if left_digits && right_ok {
                    result.push_str(&input[cursor..start]);
                    result.push_str(replacement);
                    cursor = end;
                    continue;
                }
            }
            result.push_str(&input[cursor..tail_start]);
            cursor = tail_start;
            continue;
        }
        if tail_len >= min_tail {
            result.push_str(&input[cursor..start]);
            result.push_str(replacement);
            cursor = end;
        } else {
            result.push_str(&input[cursor..tail_start]);
            cursor = tail_start;
        }
    }
    result.push_str(&input[cursor..]);
    result
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':')
}

pub fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("upload.bin");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "upload.bin".to_owned()
    } else if trimmed.len() > 160 {
        trimmed[..160].to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn safe_join_under(root: &Path, relative: &str) -> Result<PathBuf, AppError> {
    if relative.contains('\0') {
        return Err(AppError::Security("null byte in path".to_owned()));
    }
    let rel_path = Path::new(relative);
    if rel_path.is_absolute() {
        return Err(AppError::Security(
            "absolute path not allowed here".to_owned(),
        ));
    }
    let mut clean = PathBuf::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AppError::Security(
                    "path traversal outside root is forbidden".to_owned(),
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(AppError::Security("empty relative path".to_owned()));
    }
    let root_canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let candidate = root_canon.join(&clean);
    if candidate.exists() {
        let cand_canon = std::fs::canonicalize(&candidate)?;
        if !cand_canon.starts_with(&root_canon) {
            return Err(AppError::Security(
                "symlink escapes workspace root".to_owned(),
            ));
        }
        return Ok(cand_canon);
    }
    Ok(candidate)
}

pub fn resolve_export_path(cwd: &Path, input: &str) -> Result<PathBuf, AppError> {
    if input.contains('\0') {
        return Err(AppError::Security("null byte in path".to_owned()));
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(AppError::Security("empty file path".to_owned()));
    }
    let target = Path::new(trimmed);
    let candidate = if target.is_absolute() {
        target.to_path_buf()
    } else {
        cwd.join(target)
    };
    let canon = std::fs::canonicalize(&candidate).map_err(|e| {
        AppError::Security(format!("cannot access file '{}': {e}", candidate.display()))
    })?;
    if !canon.is_file() {
        return Err(AppError::Security(format!(
            "not a regular file: {}",
            canon.display()
        )));
    }
    Ok(canon)
}

pub fn resolve_agent_send_path(
    cwd: &Path,
    input: &str,
    blocked_paths: &[PathBuf],
) -> Result<PathBuf, AppError> {
    if input.contains('\0') {
        return Err(AppError::Security("null byte in path".to_owned()));
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(AppError::Security("empty file path".to_owned()));
    }
    let target = Path::new(trimmed);
    let candidate = if target.is_absolute() {
        target.to_path_buf()
    } else {
        cwd.join(target)
    };
    let canon = std::fs::canonicalize(&candidate).map_err(|e| {
        AppError::Security(format!("cannot access file '{}': {e}", candidate.display()))
    })?;
    if !canon.is_file() {
        return Err(AppError::Security(format!(
            "not a regular file: {}",
            canon.display()
        )));
    }

    if let Some(fname) = canon.file_name().and_then(|s| s.to_str()) {
        if fname == ".env" || fname.starts_with(".env.") {
            return Err(AppError::Security(
                "sending .env secret files is forbidden".to_owned(),
            ));
        }
        if matches!(fname, "shadow" | "gshadow") && canon.starts_with("/etc") {
            return Err(AppError::Security(
                "sending system shadow files is forbidden".to_owned(),
            ));
        }
    }

    for comp in canon.components() {
        if let Component::Normal(part) = comp
            && let Some(pstr) = part.to_str()
            && matches!(pstr, ".ssh" | ".gnupg")
        {
            return Err(AppError::Security(format!(
                "sending files from {pstr} is forbidden"
            )));
        }
    }

    for fixed in [
        Path::new("/data/config/agy-tg"),
        Path::new("/proc"),
        Path::new("/sys"),
    ] {
        let fixed_canon = std::fs::canonicalize(fixed).unwrap_or_else(|_| fixed.to_path_buf());
        if canon.starts_with(&fixed_canon) {
            return Err(AppError::Security(format!(
                "sending files from '{}' is forbidden",
                fixed.display()
            )));
        }
    }

    for blk in blocked_paths {
        let blk_canon = std::fs::canonicalize(blk).unwrap_or_else(|_| blk.clone());
        if canon == blk_canon || canon.starts_with(&blk_canon) {
            return Err(AppError::Security(
                "sending bridge internal config or database files is forbidden".to_owned(),
            ));
        }
    }

    Ok(canon)
}
