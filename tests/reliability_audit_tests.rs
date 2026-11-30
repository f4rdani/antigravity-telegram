use agy_tg::acp::client::AcpClient;
use agy_tg::app::BotEngine;
use agy_tg::config::{
    AgyConfig, AppConfig, PermissionPolicy, RenderingConfig, StorageConfig, TableMode,
    TelegramConfig, Verbosity,
};
use agy_tg::error::AppError;
use agy_tg::ipc::{IpcRequest, start_ipc_server};
use agy_tg::mcp_bridge::send_ipc_request;
use agy_tg::security::{AccessGuard, SecretRedactor};
use agy_tg::storage::Storage;
use agy_tg::telegram::api::TelegramApi;
use agy_tg::telegram::types::*;
use async_trait::async_trait;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command as StdCommand;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use tokio::sync::{Mutex, mpsc};
use tokio::time::{Duration, sleep};

#[derive(Debug, Clone)]
#[allow(dead_code)]
enum RecAction {
    SendMessage {
        chat_id: i64,
        thread_id: Option<i64>,
        message_id: i64,
        text: String,
        markup: Option<InlineKeyboardMarkup>,
    },
    EditMessage {
        chat_id: i64,
        message_id: i64,
        text: String,
        markup: Option<InlineKeyboardMarkup>,
    },
    DeleteMessage {
        chat_id: i64,
        message_id: i64,
    },
    SendDocument {
        chat_id: i64,
        filename: String,
    },
    AnswerCallback {
        id: String,
        text: Option<String>,
        show_alert: bool,
    },
}

struct StrictMockTg {
    actions: Mutex<Vec<RecAction>>,
    next_id: AtomicI64,
}

impl StrictMockTg {
    fn new() -> Self {
        Self {
            actions: Mutex::new(Vec::new()),
            next_id: AtomicI64::new(1000),
        }
    }

    async fn snapshot(&self) -> Vec<RecAction> {
        self.actions.lock().await.clone()
    }

    async fn clear(&self) {
        self.actions.lock().await.clear();
    }
}

#[async_trait]
impl TelegramApi for StrictMockTg {
    async fn get_me(&self) -> Result<User, AppError> {
        Ok(User {
            id: 777,
            is_bot: true,
            first_name: "StrictBot".to_owned(),
            username: Some("strict_bot".to_owned()),
            has_topics_enabled: true,
            allows_users_to_create_topics: true,
            has_topic_sidebar: true,
            ..Default::default()
        })
    }

    async fn set_my_settings(&self, _params: SetMySettingsParams) -> Result<(), AppError> {
        Ok(())
    }

    async fn get_updates(
        &self,
        _offset: Option<i64>,
        _timeout_secs: u64,
    ) -> Result<Vec<Update>, AppError> {
        Ok(Vec::new())
    }

    async fn set_my_commands(&self, _commands: &[BotCommand]) -> Result<(), AppError> {
        Ok(())
    }

    async fn send_rich_message(&self, params: SendRichMessageParams) -> Result<Message, AppError> {
        let html = params
            .rich_message
            .html
            .clone()
            .or(params.rich_message.markdown.clone())
            .unwrap_or_default();
        let mid = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.actions.lock().await.push(RecAction::SendMessage {
            chat_id: params.chat_id,
            thread_id: params.message_thread_id,
            message_id: mid,
            text: html.clone(),
            markup: params.reply_markup.clone(),
        });
        Ok(Message {
            message_id: mid,
            message_thread_id: params.message_thread_id,
            chat: Chat {
                id: params.chat_id,
                kind: "private".to_owned(),
                ..Default::default()
            },
            rich_message: Some(serde_json::json!({ "html": html })),
            reply_markup: params.reply_markup,
            text: Some(html),
            ..Default::default()
        })
    }

    async fn edit_rich_message(
        &self,
        params: EditRichMessageParams,
    ) -> Result<Option<Message>, AppError> {
        let html = params
            .rich_message
            .html
            .clone()
            .or(params.rich_message.markdown.clone())
            .unwrap_or_default();
        self.actions.lock().await.push(RecAction::EditMessage {
            chat_id: params.chat_id,
            message_id: params.message_id,
            text: html.clone(),
            markup: params.reply_markup.clone(),
        });
        Ok(Some(Message {
            message_id: params.message_id,
            chat: Chat {
                id: params.chat_id,
                kind: "private".to_owned(),
                ..Default::default()
            },
            rich_message: Some(serde_json::json!({ "html": html })),
            reply_markup: params.reply_markup,
            text: Some(html),
            ..Default::default()
        }))
    }

    async fn delete_message(&self, chat_id: i64, message_id: i64) -> Result<(), AppError> {
        self.actions.lock().await.push(RecAction::DeleteMessage {
            chat_id,
            message_id,
        });
        Ok(())
    }

    async fn edit_message_reply_markup(
        &self,
        _chat_id: i64,
        _message_id: i64,
        _reply_markup: Option<InlineKeyboardMarkup>,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn delete_messages(&self, _chat_id: i64, _message_ids: &[i64]) -> Result<(), AppError> {
        Ok(())
    }

    async fn create_forum_topic(
        &self,
        _chat_id: i64,
        name: &str,
        icon_color: Option<i64>,
        icon_custom_emoji_id: Option<&str>,
    ) -> Result<ForumTopic, AppError> {
        Ok(ForumTopic {
            message_thread_id: 999,
            name: name.to_owned(),
            icon_color,
            icon_custom_emoji_id: icon_custom_emoji_id.map(ToOwned::to_owned),
            is_name_implicit: Some(false),
        })
    }

    async fn edit_forum_topic(
        &self,
        _chat_id: i64,
        _message_thread_id: i64,
        _name: Option<&str>,
        _icon_custom_emoji_id: Option<&str>,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn delete_forum_topic(
        &self,
        _chat_id: i64,
        _message_thread_id: i64,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn send_chat_action(
        &self,
        _chat_id: i64,
        _thread_id: Option<i64>,
        _action: &str,
    ) -> Result<(), AppError> {
        Ok(())
    }

    async fn answer_callback_query(
        &self,
        callback_id: &str,
        text: Option<&str>,
        show_alert: bool,
    ) -> Result<(), AppError> {
        self.actions.lock().await.push(RecAction::AnswerCallback {
            id: callback_id.to_owned(),
            text: text.map(ToOwned::to_owned),
            show_alert,
        });
        Ok(())
    }

    async fn send_photo(
        &self,
        chat_id: i64,
        thread_id: Option<i64>,
        _reply_to: Option<i64>,
        _filename: &str,
        _bytes: Vec<u8>,
        _caption: Option<&str>,
        _markup: Option<&InlineKeyboardMarkup>,
    ) -> Result<Message, AppError> {
        let mid = self.next_id.fetch_add(1, Ordering::SeqCst);
        Ok(Message {
            message_id: mid,
            message_thread_id: thread_id,
            chat: Chat {
                id: chat_id,
                ..Default::default()
            },
            ..Default::default()
        })
    }

    async fn send_document(
        &self,
        chat_id: i64,
        thread_id: Option<i64>,
        _reply_to: Option<i64>,
        filename: &str,
        _bytes: Vec<u8>,
        _caption: Option<&str>,
    ) -> Result<Message, AppError> {
        let mid = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.actions.lock().await.push(RecAction::SendDocument {
            chat_id,
            filename: filename.to_owned(),
        });
        Ok(Message {
            message_id: mid,
            message_thread_id: thread_id,
            chat: Chat {
                id: chat_id,
                ..Default::default()
            },
            ..Default::default()
        })
    }

    async fn send_video(&self, req: SendFileRequest) -> Result<Message, AppError> {
        let mid = self.next_id.fetch_add(1, Ordering::SeqCst);
        Ok(Message {
            message_id: mid,
            message_thread_id: req.thread_id,
            chat: Chat {
                id: req.chat_id,
                ..Default::default()
            },
            ..Default::default()
        })
    }

    async fn send_audio(&self, req: SendFileRequest) -> Result<Message, AppError> {
        let mid = self.next_id.fetch_add(1, Ordering::SeqCst);
        Ok(Message {
            message_id: mid,
            message_thread_id: req.thread_id,
            chat: Chat {
                id: req.chat_id,
                ..Default::default()
            },
            ..Default::default()
        })
    }

    async fn send_voice(&self, req: SendFileRequest) -> Result<Message, AppError> {
        let mid = self.next_id.fetch_add(1, Ordering::SeqCst);
        Ok(Message {
            message_id: mid,
            message_thread_id: req.thread_id,
            chat: Chat {
                id: req.chat_id,
                ..Default::default()
            },
            ..Default::default()
        })
    }

    async fn send_animation(&self, req: SendFileRequest) -> Result<Message, AppError> {
        let mid = self.next_id.fetch_add(1, Ordering::SeqCst);
        Ok(Message {
            message_id: mid,
            message_thread_id: req.thread_id,
            chat: Chat {
                id: req.chat_id,
                ..Default::default()
            },
            ..Default::default()
        })
    }

    async fn send_media_group(
        &self,
        chat_id: i64,
        thread_id: Option<i64>,
        _reply_to: Option<i64>,
        items: Vec<MediaGroupItem>,
    ) -> Result<Vec<Message>, AppError> {
        let mut out = Vec::new();
        for _ in items {
            let mid = self.next_id.fetch_add(1, Ordering::SeqCst);
            out.push(Message {
                message_id: mid,
                message_thread_id: thread_id,
                chat: Chat {
                    id: chat_id,
                    ..Default::default()
                },
                ..Default::default()
            });
        }
        Ok(out)
    }

    async fn get_file(&self, file_id: &str) -> Result<TelegramFile, AppError> {
        Err(AppError::TelegramApi {
            status: 404,
            description: format!("missing file {file_id}"),
            retry_after: None,
        })
    }

    async fn download_file(&self, file_path: &str, _max_bytes: usize) -> Result<Vec<u8>, AppError> {
        Err(AppError::TelegramApi {
            status: 404,
            description: format!("missing path {file_path}"),
            retry_after: None,
        })
    }

    async fn set_message_reaction(
        &self,
        _chat_id: i64,
        _message_id: i64,
        _emoji: &str,
    ) -> Result<(), AppError> {
        Ok(())
    }
}

struct StrictEnv {
    dir: PathBuf,
    control_json: PathBuf,
    rpc_log: PathBuf,
    tg: Arc<StrictMockTg>,
    engine: Arc<BotEngine<StrictMockTg>>,
    acp: Arc<AcpClient>,
}

impl Drop for StrictEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

async fn setup_strict_env(name: &str) -> StrictEnv {
    let dir = std::env::temp_dir().join(format!("agy_tg_reg_{}_{}", name, std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let control_json = dir.join("control.json");
    fs::write(
        &control_json,
        serde_json::json!({
            "persisted_sessions": [],
            "next_sess": 1,
            "fail_resume_transient_once": false,
            "fail_resume_missing": false,
            "crash_first_prompt_before_output": false,
            "compact_delay_ms": 0
        })
        .to_string(),
    )
    .unwrap();
    let rpc_log = dir.join("rpc_log.jsonl");
    let acp_log = dir.join("acp.log");
    let db_path = dir.join("state.db");
    let mock_bin = dir.join("strict_mock_agy");
    fs::write(dir.join("sample.txt"), "safe workspace sample\n").unwrap();

    let py = format!(
        r##"#!/usr/bin/env python3
import sys, json, os, threading, time

CONTROL_FILE = {control_file:?}
RPC_LOG = {rpc_log:?}

ctrl_lock = threading.Lock()
write_lock = threading.Lock()
loaded_sessions = set()
cancel_flag = threading.Event()
perm_waiters = {{}}
perm_seq = 0

def read_ctrl():
    with open(CONTROL_FILE, "r") as f:
        return json.load(f)

def write_ctrl(data):
    tmp = CONTROL_FILE + ".tmp"
    with open(tmp, "w") as f:
        json.dump(data, f)
    os.replace(tmp, CONTROL_FILE)

args = sys.argv[1:]
skip_perms = "--dangerously-skip-permissions" in args

def log_rpc(entry):
    entry["pid"] = os.getpid()
    entry["skip_perms"] = skip_perms
    with write_lock:
        with open(RPC_LOG, "a") as f:
            f.write(json.dumps(entry) + "\n")

def send(obj):
    with write_lock:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

def run_prompt(mid, params):
    global perm_seq
    cancel_flag.clear()
    sid = params["sessionId"]
    blocks = params["prompt"]
    texts = [b.get("text", "") for b in blocks if b.get("type") == "text"]
    joined = "\n".join(texts)

    with ctrl_lock:
        c = read_ctrl()
        if c.get("crash_first_prompt_before_output"):
            c["crash_first_prompt_before_output"] = False
            write_ctrl(c)
            os._exit(1)
        compact_delay = int(c.get("compact_delay_ms", 0))

    if "[COMPACT REQUEST]" in joined:
        if compact_delay > 0:
            time.sleep(compact_delay / 1000.0)
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"COMPACT_SUMMARY_OK"}}}}}}}})
        send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
        return

    if "[Compacted prior" in joined:
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"Ready."}}}}}}}})
        send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
        return

    if "need_perm" in joined and not skip_perms:
        perm_seq += 1
        rid = 9100 + perm_seq
        ev = threading.Event()
        perm_waiters[rid] = [ev, None]
        send({{"jsonrpc":"2.0","id":rid,"method":"session/request_permission","params":{{"sessionId":sid,"toolCall":{{"toolCallId":f"tc_{{rid}}","title":"StrictTool","kind":"execute","status":"pending","rawInput":{{"cmd":"echo strict"}}}},"options":[{{"optionId":"allow_once","name":"Allow Once","kind":"allow_once"}},{{"optionId":"reject_once","name":"Deny","kind":"reject_once"}}]}}}})
        ev.wait(timeout=10)
        outcome = perm_waiters.pop(rid)[1]
        opt = outcome.get("optionId", "cancelled") if isinstance(outcome, dict) else "cancelled"
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":f"PERM_OK:{{opt}}:pid={{os.getpid()}}:skip={{skip_perms}}"}}}}}}}})
        send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
        return

    if "slow_turn" in joined:
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_thought_chunk","content":{{"type":"text","text":"working slowly"}}}}}}}})
        for _ in range(16):
            if cancel_flag.is_set():
                send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"cancelled"}}}})
                return
            time.sleep(0.05)

    reply = f"OK:{{joined}}:sid={{sid}}:pid={{os.getpid()}}:skip={{skip_perms}}"
    send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":reply}}}}}}}})
    send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if "id" in msg and "method" not in msg:
        rid = msg["id"]
        log_rpc({{"direction":"client_response","id":rid,"result":msg.get("result")}})
        if rid in perm_waiters:
            perm_waiters[rid][1] = msg.get("result", {{}}).get("outcome")
            perm_waiters[rid][0].set()
        continue

    mid = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {{}}
    log_rpc({{"direction":"request","method":method,"id":mid,"params":params}})

    if method == "initialize":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{"loadSession":True,"promptCapabilities":{{"image":True,"embeddedContext":True}}}},"agentInfo":{{"name":"Strict Mock ACP","version":"2.0"}},"authMethods":[{{"id":"oauth-personal","name":"Google","description":"OAuth"}}]}}}})
    elif method == "session/new":
        with ctrl_lock:
            c = read_ctrl()
            n = int(c.get("next_sess", 1))
            c["next_sess"] = n + 1
            sid = f"strict-sess-{{n}}"
            c.setdefault("persisted_sessions", []).append(sid)
            write_ctrl(c)
        loaded_sessions.add(sid)
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":sid,"models":{{"availableModels":[{{"modelId":"gemini-4-neon-xhigh","name":"Gemini 4 Neon"}},{{"modelId":"gemini-3.8-flash","name":"Gemini 3.8 Flash"}}],"currentModelId":"gemini-4-neon-xhigh"}},"modes":{{"currentModeId":"auto","availableModes":[{{"id":"auto","name":"Auto","description":"Auto"}}]}},"configOptions":[{{"id":"model","name":"Model","category":"model","type":"select","currentValue":"gemini-4-neon-xhigh","options":[{{"value":"gemini-4-neon-xhigh","name":"Gemini 4 Neon"}},{{"value":"gemini-3.8-flash","name":"Gemini 3.8 Flash"}}]}},{{"id":"mode","name":"Mode","category":"mode","type":"select","currentValue":"auto","options":[{{"value":"auto","name":"Auto"}},{{"value":"default","name":"Default"}}]}}]}}}})
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"available_commands_update","availableCommands":[{{"name":"compact","description":"Compact"}},{{"name":"grill-me","description":"Interview"}}]}}}}}})
    elif method in ("session/resume", "session/load"):
        sid = params.get("sessionId", "")
        with ctrl_lock:
            c = read_ctrl()
            if c.get("fail_resume_transient_once"):
                c["fail_resume_transient_once"] = False
                write_ctrl(c)
                send({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32000,"message":"temporary upstream failure"}}}})
                continue
            if c.get("fail_resume_missing") or sid not in c.get("persisted_sessions", []):
                send({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32002,"message":f"session not found: {{sid}}"}}}})
                continue
        loaded_sessions.add(sid)
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":sid,"models":{{"availableModels":[{{"modelId":"gemini-4-neon-xhigh","name":"Gemini 4 Neon"}}],"currentModelId":"gemini-4-neon-xhigh"}},"modes":{{"currentModeId":"auto","availableModes":[]}},"configOptions":[]}}}})
    elif method == "session/close":
        loaded_sessions.discard(params.get("sessionId", ""))
        send({{"jsonrpc":"2.0","id":mid,"result":{{}}}})
    elif method == "session/set_config_option":
        sid = params.get("sessionId", "")
        if sid not in loaded_sessions:
            send({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32002,"message":f"session not found: {{sid}}"}}}})
            continue
        send({{"jsonrpc":"2.0","id":mid,"result":{{"configOptions":[{{"id":params["configId"],"name":params["configId"],"category":params["configId"],"type":"select","currentValue":params["value"],"options":[{{"value":params["value"],"name":params["value"]}}]}}]}}}})
    elif method == "session/cancel":
        cancel_flag.set()
    elif method == "session/prompt":
        sid = params.get("sessionId", "")
        if sid not in loaded_sessions:
            send({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32002,"message":f"session not found: {{sid}}"}}}})
            continue
        threading.Thread(target=run_prompt, args=(mid, params), daemon=True).start()
"##,
        control_file = control_json.to_string_lossy(),
        rpc_log = rpc_log.to_string_lossy()
    );
    fs::write(&mock_bin, py).unwrap();
    let mut perms = fs::metadata(&mock_bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&mock_bin, perms).unwrap();

    let cfg = AppConfig {
        telegram: TelegramConfig {
            allowed_user_ids: vec![111],
            dm_edit_interval_ms: 40,
            group_edit_interval_ms: 40,
            media_group_debounce_ms: 50,
            text_burst_debounce_ms: 50,
            use_rich_drafts: false,
            auto_delete_secs: 0,
            max_messages_per_topic: 0,
            ..Default::default()
        },
        agy: AgyConfig {
            binary: mock_bin,
            default_cwd: dir.clone(),
            permission_policy: PermissionPolicy::Auto,
            permission_timeout_secs: 30,
            acp_log_file: acp_log,
            ..Default::default()
        },
        rendering: RenderingConfig::default(),
        storage: StorageConfig {
            db_path,
            upload_dir: ".agy-tg-uploads".to_owned(),
            max_upload_mb: 10,
            ..Default::default()
        },
        ..Default::default()
    };

    let redactor = Arc::new(SecretRedactor::default());
    let guard = AccessGuard::from_config(&cfg.telegram).unwrap();
    let storage = Storage::open(&cfg.storage.db_path).unwrap();
    let tg = Arc::new(StrictMockTg::new());
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let acp = Arc::new(AcpClient::new(
        cfg.agy.clone(),
        Arc::clone(&redactor),
        ev_tx,
    ));
    acp.connect_and_initialize().await.unwrap();

    let engine = BotEngine::new(
        cfg,
        Arc::clone(&tg),
        Arc::clone(&acp),
        storage,
        guard,
        redactor,
    );
    let _ev_handle = engine.start_event_loop(ev_rx);

    StrictEnv {
        dir,
        control_json,
        rpc_log,
        tg,
        engine,
        acp,
    }
}

fn user_msg(id: i64, chat_id: i64, user_id: i64, thread_id: Option<i64>, text: &str) -> Message {
    Message {
        message_id: id,
        message_thread_id: thread_id,
        from: Some(User {
            id: user_id,
            first_name: "Human".to_owned(),
            username: Some("human".to_owned()),
            ..Default::default()
        }),
        chat: Chat {
            id: chat_id,
            kind: "private".to_owned(),
            ..Default::default()
        },
        text: Some(text.to_owned()),
        ..Default::default()
    }
}

fn cb_upd(
    uid: i64,
    user_id: i64,
    chat_id: i64,
    thread_id: Option<i64>,
    msg_id: i64,
    data: &str,
) -> Update {
    Update {
        update_id: uid,
        callback_query: Some(CallbackQuery {
            id: format!("cbq_{uid}"),
            from: User {
                id: user_id,
                first_name: "Human".to_owned(),
                ..Default::default()
            },
            message: Some(Box::new(Message {
                message_id: msg_id,
                message_thread_id: thread_id,
                chat: Chat {
                    id: chat_id,
                    kind: "private".to_owned(),
                    ..Default::default()
                },
                ..Default::default()
            })),
            data: Some(data.to_owned()),
        }),
        ..Default::default()
    }
}

fn update_control(env: &StrictEnv, f: impl FnOnce(&mut Value)) {
    let mut val: Value =
        serde_json::from_str(&fs::read_to_string(&env.control_json).unwrap()).unwrap();
    f(&mut val);
    fs::write(&env.control_json, val.to_string()).unwrap();
}

fn read_rpc_log(env: &StrictEnv) -> Vec<Value> {
    fs::read_to_string(&env.rpc_log)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect()
}

fn all_texts(actions: &[RecAction]) -> Vec<String> {
    actions
        .iter()
        .filter_map(|a| match a {
            RecAction::SendMessage { text, .. } | RecAction::EditMessage { text, .. } => {
                Some(text.clone())
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn test_reg_1_nov27_policy_switch_idle_and_midturn_strict_session() {
    let env = setup_strict_env("reg1").await;

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(user_msg(1, 500, 111, None, "hello one")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;
    let texts = all_texts(&env.tg.snapshot().await);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("OK:hello one:sid=strict-sess-1") && t.contains("skip=False"))
    );

    env.tg.clear().await;
    env.engine
        .handle_update(Update {
            update_id: 2,
            message: Some(user_msg(2, 500, 111, None, "/permissions full")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine
        .handle_update(Update {
            update_id: 3,
            message: Some(user_msg(3, 500, 111, None, "/permissions auto")),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(env.acp.current_policy().await, PermissionPolicy::Auto);

    env.engine
        .handle_update(Update {
            update_id: 4,
            message: Some(user_msg(4, 500, 111, None, "hello two")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;
    let texts = all_texts(&env.tg.snapshot().await);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("OK:hello two:sid=strict-sess-1") && t.contains("skip=False"))
    );
    assert!(!texts.iter().any(|t| t.contains("Turn Error")));

    env.tg.clear().await;
    env.engine
        .handle_update(cb_upd(5, 111, 500, None, 1000, "cb:retry"))
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;
    let texts = all_texts(&env.tg.snapshot().await);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("OK:hello two:sid=strict-sess-1"))
    );
    assert!(!texts.iter().any(|t| t.contains("Turn Error")));

    env.tg.clear().await;
    let pid_before_midturn = env.acp.child_pid().unwrap();
    env.engine
        .handle_update(Update {
            update_id: 6,
            message: Some(user_msg(6, 500, 111, None, "need_perm midturn")),
            ..Default::default()
        })
        .await
        .unwrap();

    let mut saw_perm_req = false;
    for _ in 0..80 {
        if all_texts(&env.tg.snapshot().await)
            .iter()
            .any(|t| t.contains("Permission Required"))
        {
            saw_perm_req = true;
            break;
        }
        sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_perm_req);

    env.engine
        .handle_update(Update {
            update_id: 7,
            message: Some(user_msg(7, 500, 111, None, "/permissions full")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    assert_eq!(env.acp.child_pid(), Some(pid_before_midturn));
    let texts = all_texts(&env.tg.snapshot().await);
    assert!(texts.iter().any(|t| t.contains("PERM_OK:allow_once")));
    assert!(!texts.iter().any(|t| t.contains("Turn Error")));

    let audit = env.engine.state.storage.recent_audit(20).unwrap();
    assert!(
        audit
            .iter()
            .any(|a| a.event_type == "auto_approved_full_policy")
    );

    env.tg.clear().await;
    env.engine
        .handle_update(Update {
            update_id: 8,
            message: Some(user_msg(8, 500, 111, None, "/permissions full")),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(env.acp.current_policy().await, PermissionPolicy::Full);

    env.engine
        .handle_update(Update {
            update_id: 9,
            message: Some(user_msg(9, 500, 111, None, "slow_turn")),
            ..Default::default()
        })
        .await
        .unwrap();

    let mut turn_active = false;
    for _ in 0..80 {
        if env
            .engine
            .state
            .active_turns
            .lock()
            .await
            .contains_key(&(500, 0))
        {
            turn_active = true;
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    assert!(turn_active);

    env.engine
        .handle_update(Update {
            update_id: 10,
            message: Some(user_msg(10, 500, 111, None, "/permissions auto")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let texts = all_texts(&env.tg.snapshot().await);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("Cannot switch off Full permissions while a turn is active"))
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("OK:slow_turn:sid=strict-sess-1:pid="))
    );

    env.acp.shutdown().await;
}

#[tokio::test]
async fn test_reg_2_external_acp_crash_process_exited_and_auto_recovery() {
    let env = setup_strict_env("reg2").await;

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(user_msg(1, 500, 111, None, "warm up")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let killed_pid = env.acp.child_pid().unwrap();
    let status = StdCommand::new("kill")
        .args(["-9", &killed_pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());

    for _ in 0..80 {
        if !env.acp.is_alive().await && env.engine.state.sessions.lock().await.is_empty() {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }

    env.tg.clear().await;
    env.engine
        .handle_update(Update {
            update_id: 2,
            message: Some(user_msg(2, 500, 111, None, "after kill")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;
    let texts = all_texts(&env.tg.snapshot().await);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("OK:after kill:sid=strict-sess-1"))
    );
    assert!(!texts.iter().any(|t| t.contains("Turn Error")));

    update_control(&env, |v| {
        v["crash_first_prompt_before_output"] = serde_json::json!(true);
    });
    env.tg.clear().await;
    env.engine
        .handle_update(Update {
            update_id: 3,
            message: Some(user_msg(3, 500, 111, None, "recover me")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;
    let texts = all_texts(&env.tg.snapshot().await);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("OK:recover me:sid=strict-sess-1"))
    );
    assert!(!texts.iter().any(|t| t.contains("Turn Error")));

    env.acp.shutdown().await;
}

#[tokio::test]
async fn test_reg_3_resume_transient_error_preserves_db_session_id() {
    let env = setup_strict_env("reg3").await;

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(user_msg(1, 500, 111, None, "init db session")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let binding_before = env
        .engine
        .state
        .storage
        .list_bindings_for_chat(
            500,
            Verbosity::Medium,
            TableMode::Auto,
            PermissionPolicy::Auto,
        )
        .unwrap()
        .into_iter()
        .find(|b| b.thread_id == 0)
        .unwrap();
    assert_eq!(binding_before.session_id.as_deref(), Some("strict-sess-1"));

    env.acp.shutdown().await;
    update_control(&env, |v| {
        v["fail_resume_transient_once"] = serde_json::json!(true);
    });

    env.tg.clear().await;
    env.engine
        .handle_update(Update {
            update_id: 2,
            message: Some(user_msg(2, 500, 111, None, "should fail once")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let texts = all_texts(&env.tg.snapshot().await);
    assert!(texts.iter().any(|t| t.contains("Session Error")));
    let binding_after_transient = env
        .engine
        .state
        .storage
        .list_bindings_for_chat(
            500,
            Verbosity::Medium,
            TableMode::Auto,
            PermissionPolicy::Auto,
        )
        .unwrap()
        .into_iter()
        .find(|b| b.thread_id == 0)
        .unwrap();
    assert_eq!(
        binding_after_transient.session_id.as_deref(),
        Some("strict-sess-1")
    );

    env.tg.clear().await;
    env.engine
        .handle_update(Update {
            update_id: 3,
            message: Some(user_msg(3, 500, 111, None, "after transient")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;
    let texts = all_texts(&env.tg.snapshot().await);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("OK:after transient:sid=strict-sess-1"))
    );

    env.acp.shutdown().await;
    update_control(&env, |v| {
        v["fail_resume_missing"] = serde_json::json!(true);
    });

    env.tg.clear().await;
    env.engine
        .handle_update(Update {
            update_id: 4,
            message: Some(user_msg(4, 500, 111, None, "after missing")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;
    let texts = all_texts(&env.tg.snapshot().await);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("OK:after missing:sid=strict-sess-2"))
    );

    env.acp.shutdown().await;
}

#[tokio::test]
async fn test_reg_4_stale_permission_from_old_generation_ignored() {
    let env = setup_strict_env("reg4").await;

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(user_msg(1, 500, 111, None, "need_perm")),
            ..Default::default()
        })
        .await
        .unwrap();

    let mut perm_cb: Option<(i64, String)> = None;
    for _ in 0..80 {
        for act in env.tg.snapshot().await {
            if let RecAction::SendMessage {
                message_id,
                text,
                markup: Some(mk),
                ..
            } = act
                && text.contains("Permission Required")
                && let Some(btn) = mk.inline_keyboard.iter().flatten().next()
                && let Some(data) = &btn.callback_data
            {
                perm_cb = Some((message_id, data.clone()));
                break;
            }
        }
        if perm_cb.is_some() {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    let (perm_msg_id, perm_data) = perm_cb.expect("captured permission callback");
    let pid_gen1 = env.acp.child_pid().unwrap();

    env.acp
        .restart_with_policy(PermissionPolicy::Auto)
        .await
        .unwrap();
    let pid_gen2 = env.acp.child_pid().unwrap();
    assert_ne!(pid_gen1, pid_gen2);
    sleep(Duration::from_millis(120)).await;

    env.tg.clear().await;
    env.engine
        .handle_update(cb_upd(2, 111, 500, None, perm_msg_id, &perm_data))
        .await
        .unwrap();

    let actions = env.tg.snapshot().await;
    assert!(actions.iter().any(|a| matches!(
        a,
        RecAction::AnswerCallback { text: Some(txt), .. }
            if txt.contains("Permission request expired") || txt.contains("Permission expired")
    )));

    let rpcs = read_rpc_log(&env);
    assert!(!rpcs.iter().any(|r| {
        r.get("pid").and_then(Value::as_u64) == Some(u64::from(pid_gen2))
            && r.get("direction").and_then(Value::as_str) == Some("client_response")
    }));

    env.engine.wait_until_idle(500, 0).await;
    env.acp.shutdown().await;
}

#[tokio::test]
async fn test_reg_5_concurrent_ensure_connected_and_pid_no_race() {
    let env = setup_strict_env("reg5").await;
    env.acp.shutdown().await;
    assert_eq!(env.acp.child_pid(), None);

    let mut handles = Vec::new();
    for _ in 0..5 {
        let acp = Arc::clone(&env.acp);
        handles.push(tokio::spawn(async move { acp.ensure_connected().await }));
    }
    for h in handles {
        h.await.unwrap().unwrap();
    }

    assert!(env.acp.is_alive().await);
    let pid1 = env
        .acp
        .child_pid()
        .expect("live pid after concurrent ensure");

    let rpcs = read_rpc_log(&env);
    let init_count_gen2 = rpcs
        .iter()
        .filter(|r| {
            r.get("method").and_then(Value::as_str) == Some("initialize")
                && r.get("pid").and_then(Value::as_u64) == Some(u64::from(pid1))
        })
        .count();
    assert_eq!(init_count_gen2, 1);

    env.acp
        .restart_with_policy(PermissionPolicy::Auto)
        .await
        .unwrap();
    sleep(Duration::from_millis(150)).await;

    let pid2 = env
        .acp
        .child_pid()
        .expect("new pid must not be zeroed by old reader EOF");
    assert_ne!(pid1, pid2);
    assert!(env.acp.is_alive().await);

    env.acp.shutdown().await;
}

#[tokio::test]
async fn test_reg_6_compact_after_acp_restart_and_queue_drain() {
    let env = setup_strict_env("reg6").await;

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(user_msg(1, 500, 111, None, "seed conversation")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    env.acp
        .restart_with_policy(PermissionPolicy::Auto)
        .await
        .unwrap();
    update_control(&env, |v| {
        v["compact_delay_ms"] = serde_json::json!(350);
    });

    env.tg.clear().await;
    let engine_bg = Arc::clone(&env.engine);
    let compact_task = tokio::spawn(async move {
        engine_bg
            .handle_update(Update {
                update_id: 2,
                message: Some(user_msg(2, 500, 111, None, "/compact")),
                ..Default::default()
            })
            .await
    });

    let mut worker_held = false;
    for _ in 0..80 {
        if env
            .engine
            .state
            .active_workers
            .lock()
            .await
            .contains(&(500, 0))
        {
            worker_held = true;
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    assert!(worker_held);

    env.engine
        .handle_update(Update {
            update_id: 3,
            message: Some(user_msg(3, 500, 111, None, "queued during compact")),
            ..Default::default()
        })
        .await
        .unwrap();

    compact_task.await.unwrap().unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let texts = all_texts(&env.tg.snapshot().await);
    assert!(texts.iter().any(|t| t.contains("Context compacted")));
    assert!(
        texts
            .iter()
            .any(|t| t.contains("OK:queued during compact:sid=strict-sess-2"))
    );
    assert!(
        !env.engine
            .state
            .active_workers
            .lock()
            .await
            .contains(&(500, 0))
    );

    env.acp.shutdown().await;
}

#[tokio::test]
async fn test_reg_7_vps_ipc_blocks_custom_config_dir_and_acp_log() {
    let env = setup_strict_env("reg7").await;
    let cfg_dir = env.dir.join("vps_config");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("env"), "TELEGRAM_BOT_TOKEN=999:secret\n").unwrap();
    fs::write(
        cfg_dir.join("config.toml"),
        "[telegram]\ningress='polling'\n",
    )
    .unwrap();
    fs::write(
        &env.engine.state.config.agy.acp_log_file,
        "acp log secret\n",
    )
    .unwrap();

    env.engine.state.set_config_dir(cfg_dir.clone()).await;

    let sock_path = env.dir.join("vps_ipc.sock");
    let token = "reg7_ipc_secret_token".to_owned();
    let ipc_handle = start_ipc_server(
        Arc::clone(&env.engine.state),
        sock_path.clone(),
        token.clone(),
    )
    .unwrap();
    env.engine
        .state
        .set_ipc_bridge(agy_tg::ipc::IpcBridgeConfig {
            socket_path: sock_path.clone(),
            token: token.clone(),
            binary_path: PathBuf::from("/usr/bin/true"),
        })
        .await;

    let make_req = |path: PathBuf| IpcRequest {
        token: token.clone(),
        action: "send_file".to_owned(),
        chat_id: 500,
        thread_id: None,
        cwd: env.dir.to_string_lossy().into_owned(),
        path: Some(path.to_string_lossy().into_owned()),
        kind: None,
        caption: None,
        has_spoiler: None,
        items: None,
    };

    let r_env = send_ipc_request(&sock_path, &make_req(cfg_dir.join("env")))
        .await
        .unwrap();
    assert!(!r_env.ok);

    let r_cfg = send_ipc_request(&sock_path, &make_req(cfg_dir.join("config.toml")))
        .await
        .unwrap();
    assert!(!r_cfg.ok);

    let r_log = send_ipc_request(
        &sock_path,
        &make_req(env.engine.state.config.agy.acp_log_file.clone()),
    )
    .await
    .unwrap();
    assert!(!r_log.ok);

    let r_ok = send_ipc_request(&sock_path, &make_req(env.dir.join("sample.txt")))
        .await
        .unwrap();
    assert!(r_ok.ok);

    ipc_handle.abort();
    env.acp.shutdown().await;
}

#[tokio::test]
async fn test_reg_14_compact_overrides_native_model_fuzzy_deltopic_and_audit_menu() {
    let cmds = agy_tg::app::commands::build_bot_commands(&[]);
    assert!(cmds.iter().any(|c| c.command == "audit"));

    let env = setup_strict_env("reg14").await;

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(user_msg(10, 500, 111, None, "seed")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    env.tg.clear().await;
    env.engine
        .handle_update(Update {
            update_id: 2,
            message: Some(user_msg(11, 500, 111, None, "/model 2")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine
        .handle_update(Update {
            update_id: 3,
            message: Some(user_msg(12, 500, 111, None, "/model neon")),
            ..Default::default()
        })
        .await
        .unwrap();
    let model_texts = all_texts(&env.tg.snapshot().await);
    assert!(
        model_texts
            .iter()
            .any(|t| t.contains("Set <code>model</code> → <code>gemini-3.8-flash</code>"))
    );
    assert!(
        model_texts
            .iter()
            .any(|t| t.contains("Set <code>model</code> → <code>gemini-4-neon-xhigh</code>"))
    );

    env.tg.clear().await;
    env.engine
        .handle_update(Update {
            update_id: 4,
            message: Some(user_msg(13, 500, 111, None, "/compact focus on auth")),
            ..Default::default()
        })
        .await
        .unwrap();
    let compact_texts = all_texts(&env.tg.snapshot().await);
    assert!(
        compact_texts
            .iter()
            .any(|t| t.contains("Context compacted"))
    );
    let rpcs = fs::read_to_string(&env.rpc_log).unwrap();
    assert!(rpcs.contains("Prioritize: focus on auth."));

    env.tg.clear().await;
    env.engine
        .handle_update(Update {
            update_id: 5,
            message: Some(user_msg(14, 500, 111, Some(777), "/deltopic")),
            ..Default::default()
        })
        .await
        .unwrap();
    let actions = env.tg.snapshot().await;
    assert!(actions.iter().any(|a| matches!(
        a,
        RecAction::DeleteMessage {
            chat_id: 500,
            message_id: 14,
        }
    )));

    env.tg.clear().await;
    env.engine
        .handle_update(Update {
            update_id: 6,
            message: Some(user_msg(15, 500, 111, None, "/deltopic 888")),
            ..Default::default()
        })
        .await
        .unwrap();
    let del_texts = all_texts(&env.tg.snapshot().await);
    assert!(
        del_texts
            .iter()
            .any(|t| t.contains("Topic #<code>888</code> deleted"))
    );
    let audits = env.engine.state.storage.recent_audit(10).unwrap();
    assert!(
        audits
            .iter()
            .any(|a| a.event_type == "project_topic_delete" && a.detail == "thread=777")
    );
    assert!(
        audits
            .iter()
            .any(|a| a.event_type == "project_topic_delete" && a.detail == "thread=888")
    );

    env.acp.shutdown().await;
}
