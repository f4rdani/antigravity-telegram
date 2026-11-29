use crate::app::state::EngineState;
use crate::error::AppError;
use crate::markdown::escape_html;
use crate::security::{constant_time_eq, resolve_agent_send_path};
use crate::telegram::api::TelegramApi;
use crate::telegram::types::{MediaGroupItem, MediaKind, SendFileRequest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinHandle;
use tracing::{info, warn};

static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct IpcBridgeConfig {
    pub socket_path: PathBuf,
    pub token: String,
    pub binary_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcMediaItemReq {
    pub path: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub has_spoiler: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcRequest {
    pub token: String,
    pub action: String,
    pub chat_id: i64,
    #[serde(default)]
    pub thread_id: Option<i64>,
    pub cwd: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub has_spoiler: Option<bool>,
    #[serde(default)]
    pub items: Option<Vec<IpcMediaItemReq>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    #[serde(default)]
    pub message_ids: Vec<i64>,
    #[serde(default)]
    pub sent_as: Option<String>,
    #[serde(default)]
    pub bytes: Option<u64>,
    #[serde(default)]
    pub error: Option<String>,
}

pub fn generate_random_token_hex() -> String {
    let mut buf = [0u8; 32];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom")
        && f.read_exact(&mut buf).is_ok()
    {
        return to_hex(&buf);
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:032x}{:016x}{seq:016x}", std::process::id())
}

fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn build_mcp_server_entry(
    cfg: &IpcBridgeConfig,
    chat_id: i64,
    thread_id: Option<i64>,
    cwd: &str,
) -> Value {
    let thread_s = thread_id.unwrap_or(0).to_string();
    json!({
        "name": "telegram_bridge",
        "command": cfg.binary_path.to_string_lossy(),
        "args": ["mcp-bridge"],
        "env": [
            { "name": "AGY_TG_IPC_SOCKET", "value": cfg.socket_path.to_string_lossy() },
            { "name": "AGY_TG_IPC_TOKEN", "value": cfg.token },
            { "name": "AGY_TG_CHAT_ID", "value": chat_id.to_string() },
            { "name": "AGY_TG_THREAD_ID", "value": thread_s },
            { "name": "AGY_TG_CWD", "value": cwd }
        ]
    })
}

pub fn sniff_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if w > 0 && h > 0 { Some((w, h)) } else { None }
}

pub fn detect_mime_and_kind(
    path: &Path,
    bytes: &[u8],
    requested: MediaKind,
) -> (String, MediaKind) {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    let (mime, detected) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        ("image/png", MediaKind::Photo)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        ("image/jpeg", MediaKind::Photo)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        ("image/gif", MediaKind::Animation)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        ("image/webp", MediaKind::Photo)
    } else if bytes.starts_with(b"%PDF-") {
        ("application/pdf", MediaKind::Document)
    } else if bytes.starts_with(b"OggS") {
        ("audio/ogg", MediaKind::Voice)
    } else if bytes.starts_with(b"ID3")
        || (bytes.len() >= 2 && bytes[0] == 0xff && (bytes[1] & 0xe0) == 0xe0)
    {
        ("audio/mpeg", MediaKind::Audio)
    } else if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        if ext == "m4a" {
            ("audio/mp4", MediaKind::Audio)
        } else {
            ("video/mp4", MediaKind::Video)
        }
    } else {
        match ext.as_str() {
            "png" => ("image/png", MediaKind::Photo),
            "jpg" | "jpeg" => ("image/jpeg", MediaKind::Photo),
            "webp" => ("image/webp", MediaKind::Photo),
            "gif" => ("image/gif", MediaKind::Animation),
            "mp4" => ("video/mp4", MediaKind::Video),
            "mov" => ("video/quicktime", MediaKind::Video),
            "webm" => ("video/webm", MediaKind::Video),
            "mkv" => ("video/x-matroska", MediaKind::Video),
            "mp3" => ("audio/mpeg", MediaKind::Audio),
            "m4a" => ("audio/mp4", MediaKind::Audio),
            "wav" => ("audio/wav", MediaKind::Audio),
            "flac" => ("audio/flac", MediaKind::Audio),
            "ogg" | "oga" | "opus" => ("audio/ogg", MediaKind::Voice),
            "pdf" => ("application/pdf", MediaKind::Document),
            "json" => ("application/json", MediaKind::Document),
            "md" | "txt" | "log" | "csv" | "toml" | "yaml" | "yml" | "rs" | "py" | "ts" | "js"
            | "html" | "css" | "sql" | "sh" => ("text/plain", MediaKind::Document),
            "zip" => ("application/zip", MediaKind::Document),
            _ => ("application/octet-stream", MediaKind::Document),
        }
    };

    let final_kind = if requested == MediaKind::Auto {
        detected
    } else {
        requested
    };
    (mime.to_owned(), final_kind)
}

#[allow(clippy::too_many_arguments)]
pub async fn deliver_file_to_telegram<T: TelegramApi + ?Sized>(
    tg: &T,
    chat_id: i64,
    thread_id: Option<i64>,
    reply_to: Option<i64>,
    path: &Path,
    requested_kind: MediaKind,
    caption: Option<String>,
    has_spoiler: bool,
    max_mb: u64,
) -> Result<(i64, MediaKind, u64), AppError> {
    let meta = tokio::fs::metadata(path).await?;
    let max_bytes = max_mb.max(1) * 1024 * 1024;
    if meta.len() > max_bytes {
        return Err(AppError::Security(format!(
            "file exceeds Telegram {max_mb} MB limit ({} bytes)",
            meta.len()
        )));
    }

    let bytes = tokio::fs::read(path).await?;
    let size = bytes.len() as u64;
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file.bin")
        .to_owned();
    let (mime_type, mut kind) = detect_mime_and_kind(path, &bytes, requested_kind);
    if kind == MediaKind::Photo && bytes.len() > 10 * 1024 * 1024 {
        kind = MediaKind::Document;
    }

    let dims = if mime_type == "image/png" {
        sniff_png_dimensions(&bytes)
    } else {
        None
    };

    let cap_ref = caption.as_deref();
    match kind {
        MediaKind::Photo => {
            match tg
                .send_photo(
                    chat_id,
                    thread_id,
                    reply_to,
                    &fname,
                    bytes.clone(),
                    cap_ref,
                    None,
                )
                .await
            {
                Ok(m) => Ok((m.message_id, MediaKind::Photo, size)),
                Err(AppError::TelegramApi { status: 400, .. }) => {
                    let m = tg
                        .send_document(chat_id, thread_id, reply_to, &fname, bytes, cap_ref)
                        .await?;
                    Ok((m.message_id, MediaKind::Document, size))
                }
                Err(e) => Err(e),
            }
        }
        MediaKind::Video => {
            let m = tg
                .send_video(SendFileRequest {
                    chat_id,
                    thread_id,
                    reply_to,
                    filename: fname,
                    bytes,
                    mime_type,
                    caption,
                    has_spoiler,
                    width: dims.map(|(w, _)| w),
                    height: dims.map(|(_, h)| h),
                    duration: None,
                    title: None,
                    performer: None,
                    markup: None,
                })
                .await?;
            Ok((m.message_id, MediaKind::Video, size))
        }
        MediaKind::Audio => {
            let m = tg
                .send_audio(SendFileRequest {
                    chat_id,
                    thread_id,
                    reply_to,
                    filename: fname,
                    bytes,
                    mime_type,
                    caption,
                    has_spoiler: false,
                    width: None,
                    height: None,
                    duration: None,
                    title: None,
                    performer: None,
                    markup: None,
                })
                .await?;
            Ok((m.message_id, MediaKind::Audio, size))
        }
        MediaKind::Voice => {
            let m = tg
                .send_voice(SendFileRequest {
                    chat_id,
                    thread_id,
                    reply_to,
                    filename: fname,
                    bytes,
                    mime_type,
                    caption,
                    has_spoiler: false,
                    width: None,
                    height: None,
                    duration: None,
                    title: None,
                    performer: None,
                    markup: None,
                })
                .await?;
            Ok((m.message_id, MediaKind::Voice, size))
        }
        MediaKind::Animation => {
            let m = tg
                .send_animation(SendFileRequest {
                    chat_id,
                    thread_id,
                    reply_to,
                    filename: fname,
                    bytes,
                    mime_type,
                    caption,
                    has_spoiler,
                    width: dims.map(|(w, _)| w),
                    height: dims.map(|(_, h)| h),
                    duration: None,
                    title: None,
                    performer: None,
                    markup: None,
                })
                .await?;
            Ok((m.message_id, MediaKind::Animation, size))
        }
        MediaKind::Document | MediaKind::Auto => {
            let m = tg
                .send_document(chat_id, thread_id, reply_to, &fname, bytes, cap_ref)
                .await?;
            Ok((m.message_id, MediaKind::Document, size))
        }
    }
}

pub fn start_ipc_server<T: TelegramApi + 'static>(
    state: Arc<EngineState<T>>,
    socket_path: PathBuf,
    token: String,
) -> Result<JoinHandle<()>, AppError> {
    if let Some(parent) = socket_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    if socket_path.exists() {
        let _ = std::fs::remove_file(&socket_path);
    }

    let listener = UnixListener::bind(&socket_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
    }
    info!(socket = %socket_path.display(), "ipc bridge server listening");

    let handle = tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let st = Arc::clone(&state);
                    let tok = token.clone();
                    tokio::spawn(async move {
                        if let Err(e) = handle_ipc_connection(st, stream, &tok).await {
                            warn!(error = %e, "ipc request error");
                        }
                    });
                }
                Err(e) => {
                    warn!(error = %e, "ipc accept failed");
                    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
                }
            }
        }
    });
    Ok(handle)
}

async fn handle_ipc_connection<T: TelegramApi + 'static>(
    state: Arc<EngineState<T>>,
    stream: UnixStream,
    expected_token: &str,
) -> Result<(), AppError> {
    let (reader_half, mut writer_half) = stream.into_split();
    let mut reader = BufReader::new(reader_half);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 || line.len() > 1024 * 1024 {
        return Ok(());
    }

    let resp = match serde_json::from_str::<IpcRequest>(&line) {
        Ok(req) => process_ipc_request(&state, req, expected_token).await,
        Err(e) => IpcResponse {
            ok: false,
            message_ids: Vec::new(),
            sent_as: None,
            bytes: None,
            error: Some(format!("invalid IPC request JSON: {e}")),
        },
    };
    let out = format!("{}\n", serde_json::to_string(&resp)?);
    writer_half.write_all(out.as_bytes()).await?;
    writer_half.flush().await?;
    Ok(())
}

pub async fn process_ipc_request<T: TelegramApi + 'static>(
    state: &Arc<EngineState<T>>,
    req: IpcRequest,
    expected_token: &str,
) -> IpcResponse {
    if !constant_time_eq(req.token.as_bytes(), expected_token.as_bytes()) {
        return err_resp("unauthorized IPC token");
    }
    if req.chat_id == 0 {
        return err_resp("invalid chat_id");
    }
    if !state.config.telegram.allowed_chat_ids.is_empty()
        && !state
            .config
            .telegram
            .allowed_chat_ids
            .contains(&req.chat_id)
    {
        return err_resp("target chat_id is not in allowlist");
    }

    let db_path = &state.config.storage.db_path;
    let acp_log_file = &state.config.agy.acp_log_file;
    let mut blocked_paths = vec![
        PathBuf::from("/data/config/agy-tg"),
        db_path.clone(),
        PathBuf::from(format!("{}-wal", db_path.display())),
        PathBuf::from(format!("{}-shm", db_path.display())),
        acp_log_file.clone(),
        PathBuf::from(format!("{}.1", acp_log_file.display())),
    ];
    if let Some(cfg_dir) = state.config_dir.lock().await.clone() {
        blocked_paths.push(cfg_dir.join("env"));
        blocked_paths.push(cfg_dir.join(".env"));
        blocked_paths.push(cfg_dir.join("config.toml"));
        let home_dir = std::env::var_os("HOME").map(PathBuf::from);
        let is_shared_root = cfg_dir == Path::new("/")
            || cfg_dir == Path::new("/tmp")
            || cfg_dir == Path::new("/data")
            || cfg_dir == Path::new("/home")
            || home_dir.as_deref() == Some(cfg_dir.as_path());
        if !is_shared_root {
            blocked_paths.push(cfg_dir);
        }
    }
    if let Some(ipc_cfg) = state.ipc_bridge.lock().await.as_ref() {
        blocked_paths.push(ipc_cfg.socket_path.clone());
    }
    let cwd = if req.cwd.trim().is_empty() {
        state.config.agy.default_cwd.as_path()
    } else {
        Path::new(&req.cwd)
    };
    let thread_id = req.thread_id.filter(|&t| t != 0);
    let thread_key = thread_id.unwrap_or(0);
    let max_mb = state.config.storage.max_send_file_mb;

    let _bridge_job = crate::app::state::BridgeJobGuard::acquire(state);
    match req.action.as_str() {
        "send_file" => {
            let Some(path_str) = req.path.as_deref() else {
                return err_resp("missing path parameter");
            };
            let resolved = match resolve_agent_send_path(cwd, path_str, &blocked_paths) {
                Ok(p) => p,
                Err(e) => return err_resp(state.redactor.redact(&e.to_string())),
            };
            let kind = req
                .kind
                .as_deref()
                .map(MediaKind::from_str_lossy)
                .unwrap_or(MediaKind::Auto);
            let caption = req.caption.as_deref().map(escape_html);
            let has_spoiler = req.has_spoiler.unwrap_or(false);
            match deliver_file_to_telegram(
                &*state.tg,
                req.chat_id,
                thread_id,
                None,
                &resolved,
                kind,
                caption,
                has_spoiler,
                max_mb,
            )
            .await
            {
                Ok((mid, sent_kind, size)) => {
                    let _ = state.storage.record_audit(
                        0,
                        req.chat_id,
                        "agent_send_file",
                        &format!(
                            "{} ({}, {} bytes)",
                            resolved.display(),
                            sent_kind.as_str(),
                            size
                        ),
                    );
                    crate::app::ephemeral::track_and_prune_message(
                        state,
                        req.chat_id,
                        thread_key,
                        mid,
                        "assistant",
                        false,
                    )
                    .await;
                    state.mark_media_sent(req.chat_id, thread_key).await;
                    IpcResponse {
                        ok: true,
                        message_ids: vec![mid],
                        sent_as: Some(sent_kind.as_str().to_owned()),
                        bytes: Some(size),
                        error: None,
                    }
                }
                Err(e) => err_resp(state.redactor.redact(&e.to_string())),
            }
        }
        "send_media_group" => {
            let Some(items) = req.items else {
                return err_resp("missing items array");
            };
            if items.len() < 2 || items.len() > 10 {
                return err_resp("media group requires between 2 and 10 items");
            }
            let max_bytes = max_mb.max(1) * 1024 * 1024;
            let mut prepared = Vec::with_capacity(items.len());
            let mut total_bytes = 0u64;
            for item in items {
                let resolved = match resolve_agent_send_path(cwd, &item.path, &blocked_paths) {
                    Ok(p) => p,
                    Err(e) => return err_resp(state.redactor.redact(&e.to_string())),
                };
                let meta = match tokio::fs::metadata(&resolved).await {
                    Ok(m) => m,
                    Err(e) => return err_resp(e.to_string()),
                };
                if meta.len() > max_bytes {
                    return err_resp(format!(
                        "file '{}' exceeds {} MB limit",
                        resolved.display(),
                        max_mb
                    ));
                }
                let bytes = match tokio::fs::read(&resolved).await {
                    Ok(b) => b,
                    Err(e) => return err_resp(e.to_string()),
                };
                total_bytes += bytes.len() as u64;
                let req_kind = item
                    .kind
                    .as_deref()
                    .map(MediaKind::from_str_lossy)
                    .unwrap_or(MediaKind::Auto);
                let (mime_type, mut kind) = detect_mime_and_kind(&resolved, &bytes, req_kind);
                if kind == MediaKind::Photo && bytes.len() > 10 * 1024 * 1024 {
                    kind = MediaKind::Document;
                }
                kind = match kind {
                    MediaKind::Photo
                    | MediaKind::Video
                    | MediaKind::Audio
                    | MediaKind::Document => kind,
                    MediaKind::Animation => MediaKind::Video,
                    MediaKind::Voice | MediaKind::Auto => MediaKind::Document,
                };
                let fname = resolved
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("file.bin")
                    .to_owned();
                prepared.push(MediaGroupItem {
                    kind,
                    filename: fname,
                    bytes,
                    mime_type,
                    caption: item.caption.as_deref().map(escape_html),
                    has_spoiler: item.has_spoiler.unwrap_or(false),
                });
            }
            match state
                .tg
                .send_media_group(req.chat_id, thread_id, None, prepared)
                .await
            {
                Ok(msgs) => {
                    let ids: Vec<i64> = msgs.iter().map(|m| m.message_id).collect();
                    let _ = state.storage.record_audit(
                        0,
                        req.chat_id,
                        "agent_send_media_group",
                        &format!("{} files ({} bytes)", ids.len(), total_bytes),
                    );
                    for &mid in &ids {
                        crate::app::ephemeral::track_and_prune_message(
                            state,
                            req.chat_id,
                            thread_key,
                            mid,
                            "assistant",
                            false,
                        )
                        .await;
                    }
                    state.mark_media_sent(req.chat_id, thread_key).await;
                    IpcResponse {
                        ok: true,
                        message_ids: ids,
                        sent_as: Some("media_group".to_owned()),
                        bytes: Some(total_bytes),
                        error: None,
                    }
                }
                Err(e) => err_resp(state.redactor.redact(&e.to_string())),
            }
        }
        other => err_resp(format!("unsupported IPC action: {other}")),
    }
}

fn err_resp(msg: impl Into<String>) -> IpcResponse {
    IpcResponse {
        ok: false,
        message_ids: Vec::new(),
        sent_as: None,
        bytes: None,
        error: Some(msg.into()),
    }
}
