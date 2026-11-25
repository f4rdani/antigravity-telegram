use crate::error::AppError;
use crate::ipc::{IpcMediaItemReq, IpcRequest, IpcResponse};
use serde_json::{Value, json};
use std::path::Path;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

pub async fn run_mcp_bridge() -> Result<(), AppError> {
    let socket = std::env::var("AGY_TG_IPC_SOCKET")
        .map_err(|_| AppError::Config("missing AGY_TG_IPC_SOCKET".to_owned()))?;
    let token = std::env::var("AGY_TG_IPC_TOKEN")
        .map_err(|_| AppError::Config("missing AGY_TG_IPC_TOKEN".to_owned()))?;
    let chat_id: i64 = std::env::var("AGY_TG_CHAT_ID")
        .map_err(|_| AppError::Config("missing AGY_TG_CHAT_ID".to_owned()))?
        .parse()
        .map_err(|_| AppError::Config("invalid AGY_TG_CHAT_ID".to_owned()))?;
    let thread_id: i64 = std::env::var("AGY_TG_THREAD_ID")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let cwd = std::env::var("AGY_TG_CWD").unwrap_or_else(|_| "/data/workspace".to_owned());

    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin);
    let mut stdout = tokio::io::stdout();
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(id) = req.get("id").cloned() else {
            continue;
        };
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        let resp = match method {
            "server/discover" | "initialize" => ok_rpc(
                id,
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "telegram_bridge",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            ),
            "ping" => ok_rpc(id, json!({})),
            "tools/list" => ok_rpc(id, tools_list_payload()),
            "tools/call" => {
                let result =
                    handle_tool_call(&socket, &token, chat_id, thread_id, &cwd, params).await;
                ok_rpc(id, result)
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32601,
                    "message": format!("Method not found: {method}")
                }
            }),
        };

        let out = format!("{}\n", serde_json::to_string(&resp)?);
        stdout.write_all(out.as_bytes()).await?;
        stdout.flush().await?;
    }
    Ok(())
}

fn ok_rpc(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

pub fn tools_list_payload() -> Value {
    json!({
        "tools": [
            {
                "name": "telegram_send_file",
                "description": "Send a local file, image, chart, video, audio, voice note, GIF, or archive directly to the user's current Telegram chat or project topic.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "File path relative to workspace CWD or absolute file path."
                        },
                        "kind": {
                            "type": "string",
                            "enum": ["auto", "document", "photo", "video", "audio", "voice", "animation"],
                            "description": "Delivery media kind. Defaults to auto (MIME + extension detection)."
                        },
                        "caption": {
                            "type": "string",
                            "description": "Optional short caption for the media/document."
                        },
                        "has_spoiler": {
                            "type": "boolean",
                            "description": "Optional spoiler blur flag for visual media."
                        }
                    },
                    "required": ["path"]
                }
            },
            {
                "name": "telegram_send_media_group",
                "description": "Send 2 to 10 local files or photos/videos as a Telegram media album in the user's current chat or project topic.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "items": {
                            "type": "array",
                            "minItems": 2,
                            "maxItems": 10,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "path": { "type": "string" },
                                    "kind": {
                                        "type": "string",
                                        "enum": ["auto", "document", "photo", "video", "audio"]
                                    },
                                    "caption": { "type": "string" },
                                    "has_spoiler": { "type": "boolean" }
                                },
                                "required": ["path"]
                            }
                        }
                    },
                    "required": ["items"]
                }
            }
        ]
    })
}

async fn handle_tool_call(
    socket: &str,
    token: &str,
    chat_id: i64,
    thread_id: i64,
    cwd: &str,
    params: Value,
) -> Value {
    let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let ipc_req = match tool_name {
        "telegram_send_file" => {
            let Some(path) = args.get("path").and_then(Value::as_str) else {
                return mcp_text_result("missing required 'path' argument", true);
            };
            IpcRequest {
                token: token.to_owned(),
                action: "send_file".to_owned(),
                chat_id,
                thread_id: if thread_id == 0 {
                    None
                } else {
                    Some(thread_id)
                },
                cwd: cwd.to_owned(),
                path: Some(path.to_owned()),
                kind: args
                    .get("kind")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                caption: args
                    .get("caption")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                has_spoiler: args.get("has_spoiler").and_then(Value::as_bool),
                items: None,
            }
        }
        "telegram_send_media_group" => {
            let Some(raw_items) = args.get("items") else {
                return mcp_text_result("missing required 'items' array", true);
            };
            let parsed: Vec<IpcMediaItemReq> = match serde_json::from_value(raw_items.clone()) {
                Ok(v) => v,
                Err(e) => return mcp_text_result(format!("invalid 'items': {e}"), true),
            };
            IpcRequest {
                token: token.to_owned(),
                action: "send_media_group".to_owned(),
                chat_id,
                thread_id: if thread_id == 0 {
                    None
                } else {
                    Some(thread_id)
                },
                cwd: cwd.to_owned(),
                path: None,
                kind: None,
                caption: None,
                has_spoiler: None,
                items: Some(parsed),
            }
        }
        other => {
            return mcp_text_result(format!("unknown tool: {other}"), true);
        }
    };

    match send_ipc_request(Path::new(socket), &ipc_req).await {
        Ok(resp) if resp.ok => {
            let text = format!(
                "Sent to Telegram (as={}, bytes={}, message_ids={:?})",
                resp.sent_as.as_deref().unwrap_or("file"),
                resp.bytes.unwrap_or(0),
                resp.message_ids
            );
            mcp_text_result(text, false)
        }
        Ok(resp) => mcp_text_result(
            resp.error
                .unwrap_or_else(|| "IPC file delivery failed".to_owned()),
            true,
        ),
        Err(e) => mcp_text_result(format!("IPC error: {e}"), true),
    }
}

fn mcp_text_result(text: impl Into<String>, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": text.into() }],
        "isError": is_error
    })
}

pub async fn send_ipc_request(socket: &Path, req: &IpcRequest) -> Result<IpcResponse, AppError> {
    let stream = UnixStream::connect(socket).await?;
    let (reader_half, mut writer_half) = stream.into_split();
    let payload = format!("{}\n", serde_json::to_string(req)?);
    writer_half.write_all(payload.as_bytes()).await?;
    writer_half.flush().await?;

    let mut reader = BufReader::new(reader_half);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        return Err(AppError::Config("IPC server closed connection".to_owned()));
    }
    let parsed: IpcResponse = serde_json::from_str(&line)?;
    Ok(parsed)
}
