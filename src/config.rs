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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum IngressMode {
    #[default]
    Polling,
    Webhook,
}

impl IngressMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Polling => "polling",
            Self::Webhook => "webhook",
        }
    }
}

impl fmt::Display for IngressMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for IngressMode {
    type Err = AppError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "polling" | "poll" => Ok(Self::Polling),
            "webhook" | "hook" => Ok(Self::Webhook),
            other => Err(AppError::Config(format!("invalid ingress mode: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PortAccessMode {
    #[default]
    Auto,
    Private,
    Public,
}

impl PortAccessMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Private => "private",
            Self::Public => "public",
        }
    }

    pub fn resolve(self) -> Self {
        match self {
            Self::Auto => Self::Private,
            other => other,
        }
    }
}

impl fmt::Display for PortAccessMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PortAccessMode {
    type Err = AppError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "private" => Ok(Self::Private),
            "public" => Ok(Self::Public),
            other => Err(AppError::Config(format!(
                "invalid port access mode: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct TelegramConfig {
    pub ingress: IngressMode,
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
            ingress: IngressMode::Polling,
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

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct WebhookConfig {
    pub listen_addr: String,
    pub public_url: String,
    pub port_access: PortAccessMode,
    pub max_connections: u8,
    pub max_body_bytes: usize,
    pub request_timeout_secs: u64,
    pub max_concurrent_requests: usize,
    pub rate_limit_rps: u32,
    pub rate_limit_burst: u32,
    pub health_check_interval_secs: u64,
    #[serde(skip)]
    pub path_secret: Option<SecretString>,
    #[serde(skip)]
    pub secret_token: Option<SecretString>,
}

impl Default for WebhookConfig {
    fn default() -> Self {
        Self {
            listen_addr: "127.0.0.1:8787".to_owned(),
            public_url: String::new(),
            port_access: PortAccessMode::Auto,
            max_connections: 1,
            max_body_bytes: 1_048_576,
            request_timeout_secs: 10,
            max_concurrent_requests: 32,
            rate_limit_rps: 20,
            rate_limit_burst: 40,
            health_check_interval_secs: 600,
            path_secret: None,
            secret_token: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct InstaboxConfig {
    pub activity_lease_enabled: bool,
    pub api_base_url: String,
    pub machine_id: String,
    pub lease_ttl_secs: u64,
    pub lease_renew_secs: u64,
    pub idle_grace_secs: u64,
    pub poll_interval_secs: u64,
    pub cpu_busy_ticks_per_min: u64,
    pub max_lease_hours: u64,
    pub max_run_warning_mins: u64,
    #[serde(skip)]
    pub api_key: Option<SecretString>,
}

impl Default for InstaboxConfig {
    fn default() -> Self {
        Self {
            activity_lease_enabled: false,
            api_base_url: "https://api.instabox.sh".to_owned(),
            machine_id: String::new(),
            lease_ttl_secs: 300,
            lease_renew_secs: 120,
            idle_grace_secs: 180,
            poll_interval_secs: 15,
            cpu_busy_ticks_per_min: 30,
            max_lease_hours: 8,
            max_run_warning_mins: 10,
            api_key: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub telegram: TelegramConfig,
    pub webhook: WebhookConfig,
    pub instabox: InstaboxConfig,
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
        if let Ok(ingress) = std::env::var("TELEGRAM_INGRESS") {
            let trimmed = ingress.trim();
            if !trimmed.is_empty() {
                cfg.telegram.ingress = IngressMode::from_str(trimmed)?;
            }
        }
        if let Ok(url) = std::env::var("AGY_TG_WEBHOOK_URL") {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                cfg.webhook.public_url = trimmed.to_owned();
            }
        }
        if let Ok(path_secret) = std::env::var("AGY_TG_WEBHOOK_PATH_SECRET") {
            let trimmed = path_secret.trim();
            if !trimmed.is_empty() {
                cfg.webhook.path_secret = Some(SecretString::from(trimmed.to_owned()));
            }
        }
        if let Ok(secret) = std::env::var("AGY_TG_WEBHOOK_SECRET") {
            let trimmed = secret.trim();
            if !trimmed.is_empty() {
                cfg.webhook.secret_token = Some(SecretString::from(trimmed.to_owned()));
            }
        }
        if let Ok(key) = std::env::var("INSTABOX_API_KEY") {
            let trimmed = key.trim();
            if !trimmed.is_empty() {
                cfg.instabox.api_key = Some(SecretString::from(trimmed.to_owned()));
            }
        }
        if let Ok(api_url) = std::env::var("INSTABOX_API_URL") {
            let trimmed = api_url.trim();
            if !trimmed.is_empty() {
                cfg.instabox.api_base_url = trimmed.trim_end_matches('/').to_owned();
            }
        }
        if let Ok(mid) = std::env::var("INSTABOX_MACHINE_ID") {
            let trimmed = mid.trim();
            if !trimmed.is_empty() {
                cfg.instabox.machine_id = trimmed.to_owned();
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

    pub fn validate_webhook(&self) -> Result<(), AppError> {
        if self.telegram.ingress != IngressMode::Webhook {
            return Ok(());
        }
        self.webhook
            .listen_addr
            .parse::<std::net::SocketAddr>()
            .map_err(|e| {
                AppError::Config(format!(
                    "invalid webhook.listen_addr '{}': {e}",
                    self.webhook.listen_addr
                ))
            })?;
        let path_secret = self
            .webhook
            .path_secret
            .as_ref()
            .map(|s| s.expose_secret())
            .unwrap_or("");
        if path_secret.len() < 32
            || !path_secret
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(AppError::Config(
                "AGY_TG_WEBHOOK_PATH_SECRET must be >=32 chars of [A-Za-z0-9_-] when ingress=webhook"
                    .to_owned(),
            ));
        }
        let secret_token = self
            .webhook
            .secret_token
            .as_ref()
            .map(|s| s.expose_secret())
            .unwrap_or("");
        if secret_token.len() < 32
            || secret_token.len() > 256
            || !secret_token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(AppError::Config(
                "AGY_TG_WEBHOOK_SECRET must be 32..=256 chars of [A-Za-z0-9_-] when ingress=webhook"
                    .to_owned(),
            ));
        }
        if self.webhook.max_body_bytes < 1024 {
            return Err(AppError::Config(
                "webhook.max_body_bytes must be at least 1024".to_owned(),
            ));
        }
        if !(1..=100).contains(&self.webhook.max_connections) {
            return Err(AppError::Config(
                "webhook.max_connections must be in 1..=100".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn validate_instabox(&self) -> Result<(), AppError> {
        if !self.instabox.activity_lease_enabled {
            return Ok(());
        }
        if !(30..=3600).contains(&self.instabox.lease_ttl_secs) {
            return Err(AppError::Config(
                "instabox.lease_ttl_secs must be in 30..=3600".to_owned(),
            ));
        }
        if self.instabox.lease_renew_secs == 0
            || self.instabox.lease_renew_secs >= self.instabox.lease_ttl_secs
        {
            return Err(AppError::Config(
                "instabox.lease_renew_secs must be in 1..instabox.lease_ttl_secs".to_owned(),
            ));
        }
        if self.instabox.idle_grace_secs == 0 || self.instabox.poll_interval_secs == 0 {
            return Err(AppError::Config(
                "instabox.idle_grace_secs and poll_interval_secs must be >= 1".to_owned(),
            ));
        }
        if self.instabox.max_lease_hours == 0 {
            return Err(AppError::Config(
                "instabox.max_lease_hours must be >= 1".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn secret_literals(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(t) = &self.telegram.bot_token {
            out.push(t.expose_secret().to_owned());
        }
        if let Some(s) = &self.webhook.path_secret {
            out.push(s.expose_secret().to_owned());
        }
        if let Some(s) = &self.webhook.secret_token {
            out.push(s.expose_secret().to_owned());
        }
        if let Some(k) = &self.instabox.api_key {
            out.push(k.expose_secret().to_owned());
        }
        if let Some(idx) = self.webhook.public_url.find("_token=") {
            let tok = &self.webhook.public_url[idx + "_token=".len()..];
            let end = tok.find('&').unwrap_or(tok.len());
            if end >= 8 {
                out.push(tok[..end].to_owned());
            }
        }
        out
    }

    pub fn validate_for_run(&self) -> Result<(), AppError> {
        self.validate_allowlist()?;
        self.require_bot_token()?;
        self.validate_webhook()?;
        self.validate_instabox()?;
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
