use crate::error::AppError;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PermissionPolicy {
    #[default]
    Auto,
    Interactive,
    Full,
}

impl PermissionPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Interactive => "interactive",
            Self::Full => "full",
        }
    }
}

impl fmt::Display for PermissionPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PermissionPolicy {
    type Err = AppError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "interactive" | "ask" => Ok(Self::Interactive),
            "full" | "dangerously-skip-permissions" => Ok(Self::Full),
            other => Err(AppError::Config(format!(
                "invalid permission policy: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Verbosity {
    Low,
    #[default]
    Medium,
    High,
}

impl Verbosity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

impl fmt::Display for Verbosity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Verbosity {
    type Err = AppError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" => Ok(Self::Low),
            "medium" | "med" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            other => Err(AppError::Config(format!("invalid verbosity: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TableMode {
    #[default]
    Auto,
    Rich,
    Box,
    Cards,
    Image,
}

impl TableMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Rich => "rich",
            Self::Box => "box",
            Self::Cards => "cards",
            Self::Image => "image",
        }
    }

    pub fn uses_rich_tables(self) -> bool {
        matches!(self, Self::Auto | Self::Rich)
    }
}

impl fmt::Display for TableMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TableMode {
    type Err = AppError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "box" => Ok(Self::Box),
            "cards" | "card" => Ok(Self::Cards),
            "rich" | "native" => Ok(Self::Rich),
            "image" | "png" => Ok(Self::Image),
            other => Err(AppError::Config(format!("invalid table mode: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct TelegramConfig {
    pub allowed_user_ids: Vec<i64>,
    pub allowed_chat_ids: Vec<i64>,
    pub poll_timeout_secs: u64,
    pub dm_edit_interval_ms: u64,
    pub group_edit_interval_ms: u64,
    pub media_group_debounce_ms: u64,
    pub text_burst_debounce_ms: u64,
    pub enable_private_topics: bool,
    pub allow_user_create_topics: bool,
    pub enable_topic_sidebar: bool,
    pub auto_delete_secs: u64,
    pub auto_delete_user_commands: bool,
    pub max_messages_per_topic: usize,
    pub use_rich_drafts: bool,
    pub draft_edit_interval_ms: u64,
    pub api_base_url: String,
    #[serde(skip)]
    pub bot_token: Option<SecretString>,
}

impl Default for TelegramConfig {
    fn default() -> Self {
        Self {
            allowed_user_ids: Vec::new(),
            allowed_chat_ids: Vec::new(),
            poll_timeout_secs: 30,
            dm_edit_interval_ms: 2000,
            group_edit_interval_ms: 3000,
            media_group_debounce_ms: 850,
            text_burst_debounce_ms: 500,
            enable_private_topics: true,
            allow_user_create_topics: true,
            enable_topic_sidebar: true,
            auto_delete_secs: 10,
            auto_delete_user_commands: true,
            max_messages_per_topic: 100,
            use_rich_drafts: true,
            draft_edit_interval_ms: 650,
            api_base_url: "https://api.telegram.org".to_owned(),
            bot_token: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct AgyConfig {
    pub binary: PathBuf,
    pub default_cwd: PathBuf,
    pub extra_dirs: Vec<PathBuf>,
    pub permission_policy: PermissionPolicy,
    pub sandbox: bool,
    pub process_per_session: bool,
    pub permission_timeout_secs: u64,
    pub acp_log_file: PathBuf,
    pub system_prompt_append: String,
}

impl Default for AgyConfig {
    fn default() -> Self {
        Self {
            binary: PathBuf::from("/data/home/.local/bin/agy"),
            default_cwd: PathBuf::from("/data/workspace"),
            extra_dirs: Vec::new(),
            permission_policy: PermissionPolicy::Auto,
            sandbox: false,
            process_per_session: false,
            permission_timeout_secs: 300,
            acp_log_file: PathBuf::from("/data/state/agy-tg/acp.log"),
            system_prompt_append: "Responses are rendered as Telegram Rich Messages (native bordered/striped Markdown tables, headings, code blocks, checklists, math, and <details>). When the user asks to receive or download any file, image, video, audio, or artifact, call the telegram_send_file or telegram_send_media_group MCP tool directly instead of only printing local paths.".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct RenderingConfig {
    pub default_verbosity: Verbosity,
    pub default_table_mode: TableMode,
    pub max_box_table_width: usize,
    pub enable_table_png_button: bool,
}

impl Default for RenderingConfig {
    fn default() -> Self {
        Self {
            default_verbosity: Verbosity::Medium,
            default_table_mode: TableMode::Auto,
            max_box_table_width: 48,
            enable_table_png_button: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    pub db_path: PathBuf,
    pub upload_dir: String,
    pub max_upload_mb: u64,
    pub max_send_file_mb: u64,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            db_path: PathBuf::from("/data/state/agy-tg/state.db"),
            upload_dir: ".agy-tg-uploads".to_owned(),
            max_upload_mb: 20,
            max_send_file_mb: 49,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub telegram: TelegramConfig,
    pub agy: AgyConfig,
    pub rendering: RenderingConfig,
    pub storage: StorageConfig,
}

impl AppConfig {
    pub fn load(path: Option<&Path>) -> Result<Self, AppError> {
        let mut cfg = match path {
            Some(p) => {
                let raw = std::fs::read_to_string(p).map_err(|e| {
                    AppError::Config(format!("failed to read config {}: {e}", p.display()))
                })?;
                toml::from_str::<Self>(&raw)
                    .map_err(|e| AppError::Config(format!("failed to parse config: {e}")))?
            }
            None => Self::default(),
        };

        if let Ok(token) = std::env::var("TELEGRAM_BOT_TOKEN") {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                cfg.telegram.bot_token = Some(SecretString::from(trimmed.to_owned()));
            }
        }
        if let Ok(raw_users) = std::env::var("TELEGRAM_ALLOWED_USER_IDS") {
            let parsed = parse_i64_list(&raw_users)?;
            if !parsed.is_empty() {
                cfg.telegram.allowed_user_ids = parsed;
            }
        }
        if let Ok(raw_chats) = std::env::var("TELEGRAM_ALLOWED_CHAT_IDS") {
            let parsed = parse_i64_list(&raw_chats)?;
            if !parsed.is_empty() {
                cfg.telegram.allowed_chat_ids = parsed;
            }
        }
        if let Ok(api_base) = std::env::var("TELEGRAM_API_BASE_URL") {
            let trimmed = api_base.trim();
            if !trimmed.is_empty() {
                cfg.telegram.api_base_url = trimmed.trim_end_matches('/').to_owned();
            }
        }
        if let Ok(bin) = std::env::var("AGY_BIN") {
            let trimmed = bin.trim();
            if !trimmed.is_empty() {
                cfg.agy.binary = PathBuf::from(trimmed);
            }
        }
        if let Ok(cwd) = std::env::var("AGY_DEFAULT_CWD") {
            let trimmed = cwd.trim();
            if !trimmed.is_empty() {
                cfg.agy.default_cwd = PathBuf::from(trimmed);
            }
        }
        if let Ok(policy) = std::env::var("AGY_PERMISSION_POLICY") {
            let trimmed = policy.trim();
            if !trimmed.is_empty() {
                cfg.agy.permission_policy = PermissionPolicy::from_str(trimmed)?;
            }
        }
        Ok(cfg)
    }

    pub fn validate_allowlist(&self) -> Result<(), AppError> {
        if self.telegram.allowed_user_ids.is_empty() {
            return Err(AppError::Config(
                "telegram.allowed_user_ids must not be empty (fail-closed security requirement)"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    pub fn require_bot_token(&self) -> Result<&SecretString, AppError> {
        let token = self
            .telegram
            .bot_token
            .as_ref()
            .ok_or_else(|| AppError::Config("TELEGRAM_BOT_TOKEN is not set".to_owned()))?;
        let val = token.expose_secret();
        if val.is_empty() || val.contains("REPLACE_WITH") || !val.contains(':') {
            return Err(AppError::Config(
                "TELEGRAM_BOT_TOKEN is missing or still a placeholder".to_owned(),
            ));
        }
        Ok(token)
    }

    pub fn validate_for_run(&self) -> Result<(), AppError> {
        self.validate_allowlist()?;
        self.require_bot_token()?;
        if !self.agy.default_cwd.is_dir() {
            return Err(AppError::Config(format!(
                "agy.default_cwd does not exist: {}",
                self.agy.default_cwd.display()
            )));
        }
        Ok(())
    }
}

fn parse_i64_list(raw: &str) -> Result<Vec<i64>, AppError> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let id = trimmed.parse::<i64>().map_err(|e| {
            AppError::Config(format!("invalid numeric telegram id '{trimmed}': {e}"))
        })?;
        out.push(id);
    }
    Ok(out)
}
