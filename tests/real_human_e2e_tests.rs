use agy_tg::acp::client::AcpClient;
use agy_tg::app::BotEngine;
use agy_tg::config::{
    AgyConfig, AppConfig, PermissionPolicy, RenderingConfig, StorageConfig, TelegramConfig,
};
use agy_tg::error::AppError;
use agy_tg::security::{AccessGuard, SecretRedactor};
use agy_tg::storage::Storage;
use agy_tg::telegram::api::TelegramApi;
use agy_tg::telegram::types::*;
use async_trait::async_trait;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use tokio::sync::{Mutex, mpsc};
use tokio::time::{Duration, sleep};

#[derive(Debug, Clone)]
#[allow(dead_code)]
enum RecordedAction {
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
    SendPhoto {
        chat_id: i64,
        filename: String,
        bytes: Vec<u8>,
        caption: Option<String>,
    },
    SendDocument {
        chat_id: i64,
        filename: String,
        bytes: Vec<u8>,
    },
    SendVideo {
        chat_id: i64,
        thread_id: Option<i64>,
        filename: String,
        bytes: Vec<u8>,
    },
    SendAudio {
        chat_id: i64,
        filename: String,
    },
    SendVoice {
        chat_id: i64,
        filename: String,
    },
    SendAnimation {
        chat_id: i64,
        filename: String,
    },
    SendMediaGroup {
        chat_id: i64,
        thread_id: Option<i64>,
        filenames: Vec<String>,
    },
    CreateTopic {
        chat_id: i64,
        thread_id: i64,
        name: String,
    },
    EditTopic {
        chat_id: i64,
        thread_id: i64,
        name: Option<String>,
    },
    DeleteTopic {
        chat_id: i64,
        thread_id: i64,
    },
    SetMySettings(SetMySettingsParams),
    AnswerCallback {
        id: String,
        text: Option<String>,
    },
    SetCommands(Vec<BotCommand>),
    EditReplyMarkup {
        chat_id: i64,
        message_id: i64,
        markup: Option<InlineKeyboardMarkup>,
    },
    DeleteMessages {
        chat_id: i64,
        message_ids: Vec<i64>,
    },
    SendDraft {
        chat_id: i64,
        thread_id: Option<i64>,
        draft_id: i64,
        text: String,
        can_stop: bool,
    },
}

struct MockTelegramApi {
    actions: Mutex<Vec<RecordedAction>>,
    files: Mutex<HashMap<String, (String, Vec<u8>)>>,
    next_id: AtomicI64,
    next_topic_id: AtomicI64,
    panic_next_thinking: AtomicBool,
    fail_next_photo_400: AtomicBool,
    fail_drafts: AtomicBool,
    fail_delete_messages: AtomicBool,
}

impl MockTelegramApi {
    fn new() -> Self {
        Self {
            actions: Mutex::new(Vec::new()),
            files: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(100),
            next_topic_id: AtomicI64::new(900),
            panic_next_thinking: AtomicBool::new(false),
            fail_next_photo_400: AtomicBool::new(false),
            fail_drafts: AtomicBool::new(false),
            fail_delete_messages: AtomicBool::new(false),
        }
    }

    async fn add_file(&self, file_id: &str, file_path: &str, bytes: Vec<u8>) {
        self.files
            .lock()
            .await
            .insert(file_id.to_owned(), (file_path.to_owned(), bytes));
    }

    async fn snapshot_actions(&self) -> Vec<RecordedAction> {
        self.actions.lock().await.clone()
    }

    async fn clear_actions(&self) {
        self.actions.lock().await.clear();
    }
}

#[allow(clippy::too_many_arguments)]
#[async_trait]
impl TelegramApi for MockTelegramApi {
    async fn get_me(&self) -> Result<User, AppError> {
        Ok(User {
            id: 777,
            is_bot: true,
            first_name: "AgyRemote".to_owned(),
            last_name: None,
            username: Some("agy_remote_bot".to_owned()),
            has_topics_enabled: true,
            allows_users_to_create_topics: true,
            has_topic_sidebar: true,
        })
    }

    async fn set_my_settings(&self, params: SetMySettingsParams) -> Result<(), AppError> {
        self.actions
            .lock()
            .await
            .push(RecordedAction::SetMySettings(params));
        Ok(())
    }

    async fn get_updates(
        &self,
        _offset: Option<i64>,
        _timeout_secs: u64,
    ) -> Result<Vec<Update>, AppError> {
        Ok(Vec::new())
    }

    async fn set_my_commands(&self, commands: &[BotCommand]) -> Result<(), AppError> {
        self.actions
            .lock()
            .await
            .push(RecordedAction::SetCommands(commands.to_vec()));
        Ok(())
    }

    async fn send_rich_message(&self, params: SendRichMessageParams) -> Result<Message, AppError> {
        let html = params
            .rich_message
            .html
            .clone()
            .or(params.rich_message.markdown.clone())
            .unwrap_or_default();
        if html.contains("Thinking") && self.panic_next_thinking.swap(false, Ordering::SeqCst) {
            panic!("simulated placeholder panic");
        }
        let mid = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.actions.lock().await.push(RecordedAction::SendMessage {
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
        self.actions.lock().await.push(RecordedAction::EditMessage {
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
        self.actions
            .lock()
            .await
            .push(RecordedAction::DeleteMessage {
                chat_id,
                message_id,
            });
        Ok(())
    }

    async fn edit_message_reply_markup(
        &self,
        chat_id: i64,
        message_id: i64,
        reply_markup: Option<InlineKeyboardMarkup>,
    ) -> Result<(), AppError> {
        self.actions
            .lock()
            .await
            .push(RecordedAction::EditReplyMarkup {
                chat_id,
                message_id,
                markup: reply_markup,
            });
        Ok(())
    }

    async fn delete_messages(&self, chat_id: i64, message_ids: &[i64]) -> Result<(), AppError> {
        if self.fail_delete_messages.load(Ordering::SeqCst) {
            return Err(AppError::TelegramApi {
                status: 400,
                description: "simulated batch delete failure".to_owned(),
                retry_after: None,
            });
        }
        self.actions
            .lock()
            .await
            .push(RecordedAction::DeleteMessages {
                chat_id,
                message_ids: message_ids.to_vec(),
            });
        Ok(())
    }

    async fn send_rich_message_draft(
        &self,
        params: SendRichMessageDraftParams,
    ) -> Result<(), AppError> {
        if self.fail_drafts.load(Ordering::SeqCst) {
            return Err(AppError::TelegramApi {
                status: 400,
                description: "simulated draft unsupported".to_owned(),
                retry_after: None,
            });
        }
        let html = params
            .rich_message
            .html
            .clone()
            .or(params.rich_message.markdown.clone())
            .unwrap_or_default();
        self.actions.lock().await.push(RecordedAction::SendDraft {
            chat_id: params.chat_id,
            thread_id: params.message_thread_id,
            draft_id: params.draft_id,
            text: html,
            can_stop: params.can_stop.unwrap_or(false),
        });
        Ok(())
    }

    async fn create_forum_topic(
        &self,
        chat_id: i64,
        name: &str,
        icon_color: Option<i64>,
        icon_custom_emoji_id: Option<&str>,
    ) -> Result<ForumTopic, AppError> {
        let tid = self.next_topic_id.fetch_add(1, Ordering::SeqCst);
        self.actions.lock().await.push(RecordedAction::CreateTopic {
            chat_id,
            thread_id: tid,
            name: name.to_owned(),
        });
        Ok(ForumTopic {
            message_thread_id: tid,
            name: name.to_owned(),
            icon_color,
            icon_custom_emoji_id: icon_custom_emoji_id.map(ToOwned::to_owned),
            is_name_implicit: Some(false),
        })
    }

    async fn edit_forum_topic(
        &self,
        chat_id: i64,
        message_thread_id: i64,
        name: Option<&str>,
        _icon_custom_emoji_id: Option<&str>,
    ) -> Result<(), AppError> {
        self.actions.lock().await.push(RecordedAction::EditTopic {
            chat_id,
            thread_id: message_thread_id,
            name: name.map(ToOwned::to_owned),
        });
        Ok(())
    }

    async fn delete_forum_topic(
        &self,
        chat_id: i64,
        message_thread_id: i64,
    ) -> Result<(), AppError> {
        self.actions.lock().await.push(RecordedAction::DeleteTopic {
            chat_id,
            thread_id: message_thread_id,
        });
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
        _show_alert: bool,
    ) -> Result<(), AppError> {
        self.actions
            .lock()
            .await
            .push(RecordedAction::AnswerCallback {
                id: callback_id.to_owned(),
                text: text.map(ToOwned::to_owned),
            });
        Ok(())
    }

    async fn send_photo(
        &self,
        chat_id: i64,
        thread_id: Option<i64>,
        _reply_to: Option<i64>,
        filename: &str,
        bytes: Vec<u8>,
        caption: Option<&str>,
        _markup: Option<&InlineKeyboardMarkup>,
    ) -> Result<Message, AppError> {
        if self.fail_next_photo_400.swap(false, Ordering::SeqCst) {
            return Err(AppError::TelegramApi {
                status: 400,
                description: "Bad Request: PHOTO_INVALID_DIMENSIONS".to_owned(),
                retry_after: None,
            });
        }
        let mid = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.actions.lock().await.push(RecordedAction::SendPhoto {
            chat_id,
            filename: filename.to_owned(),
            bytes,
            caption: caption.map(ToOwned::to_owned),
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

    async fn send_document(
        &self,
        chat_id: i64,
        thread_id: Option<i64>,
        _reply_to: Option<i64>,
        filename: &str,
        bytes: Vec<u8>,
        _caption: Option<&str>,
    ) -> Result<Message, AppError> {
        let mid = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.actions
            .lock()
            .await
            .push(RecordedAction::SendDocument {
                chat_id,
                filename: filename.to_owned(),
                bytes,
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
        self.actions.lock().await.push(RecordedAction::SendVideo {
            chat_id: req.chat_id,
            thread_id: req.thread_id,
            filename: req.filename,
            bytes: req.bytes,
        });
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
        self.actions.lock().await.push(RecordedAction::SendAudio {
            chat_id: req.chat_id,
            filename: req.filename,
        });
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
        self.actions.lock().await.push(RecordedAction::SendVoice {
            chat_id: req.chat_id,
            filename: req.filename,
        });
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
        self.actions
            .lock()
            .await
            .push(RecordedAction::SendAnimation {
                chat_id: req.chat_id,
                filename: req.filename,
            });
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
        let filenames = items.iter().map(|i| i.filename.clone()).collect();
        self.actions
            .lock()
            .await
            .push(RecordedAction::SendMediaGroup {
                chat_id,
                thread_id,
                filenames,
            });
        let mut out = Vec::with_capacity(items.len());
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
        let guard = self.files.lock().await;
        let (path, bytes) = guard
            .get(file_id)
            .cloned()
            .ok_or_else(|| AppError::TelegramApi {
                status: 404,
                description: format!("missing mock file {file_id}"),
                retry_after: None,
            })?;
        Ok(TelegramFile {
            file_id: file_id.to_owned(),
            file_size: Some(bytes.len() as u64),
            file_path: Some(path),
        })
    }

    async fn download_file(&self, file_path: &str, _max_bytes: usize) -> Result<Vec<u8>, AppError> {
        let guard = self.files.lock().await;
        for (fp, bytes) in guard.values() {
            if fp == file_path {
                return Ok(bytes.clone());
            }
        }
        Err(AppError::TelegramApi {
            status: 404,
            description: format!("missing mock file_path {file_path}"),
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

struct TestEnv {
    dir: PathBuf,
    state_json: PathBuf,
    prompts_log: PathBuf,
    tg: Arc<MockTelegramApi>,
    engine: Arc<BotEngine<MockTelegramApi>>,
    acp: Arc<AcpClient>,
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

async fn setup_test_env(name: &str, authed: bool, verified: bool) -> TestEnv {
    setup_test_env_with(name, authed, verified, |cfg| {
        cfg.telegram.use_rich_drafts = false;
        cfg.telegram.auto_delete_secs = 0;
        cfg.telegram.max_messages_per_topic = 0;
    })
    .await
}

async fn setup_test_env_with<F>(name: &str, authed: bool, verified: bool, customize: F) -> TestEnv
where
    F: FnOnce(&mut AppConfig),
{
    let dir = std::env::temp_dir().join(format!("agy_tg_e2e_{}_{}", name, std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let state_json = dir.join("mock_state.json");
    fs::write(
        &state_json,
        serde_json::json!({"authed": authed, "verified": verified}).to_string(),
    )
    .unwrap();
    let prompts_log = dir.join("prompts.jsonl");
    let acp_log = dir.join("acp.log");
    let db_path = dir.join("state.db");
    let mock_bin = dir.join("mock_agy");

    fs::write(dir.join("sample.txt"), "hello export\n").unwrap();

    let py = format!(
        r##"#!/usr/bin/env python3
import sys, json, os, threading, time

STATE_FILE = {state_file:?}
PROMPTS_LOG = {prompts_log:?}

def read_state():
    with open(STATE_FILE, "r") as f:
        return json.load(f)

def write_state(s):
    with open(STATE_FILE, "w") as f:
        json.dump(s, f)

args = sys.argv[1:]
if args[:2] == ["mcp", "list"]:
    print("codegraph: connected")
    sys.exit(0)
if args[:2] == ["plugin", "list"]:
    print("slint: enabled")
    sys.exit(0)
if args[:1] == ["-p=/usage"]:
    print("Plan: Free | Remaining: 99%")
    sys.exit(0)

if "--login" in args:
    sys.stdout.write("Open this link in a browser to log in with Google:\n\n  https://accounts.google.com/o/oauth2/auth?client_id=test&state=e2e\n\nThen paste the authorization code, or the full URL of the page you land on, and press Enter:\n")
    sys.stdout.flush()
    code = sys.stdin.readline().strip()
    if "ok" in code or "code=" in code:
        st = read_state()
        st["authed"] = True
        write_state(st)
        print("Successfully authenticated!")
        sys.exit(0)
    print("Invalid auth code", file=sys.stderr)
    sys.exit(1)

log_path = None
for i, a in enumerate(args):
    if a == "--log-file" and i + 1 < len(args):
        log_path = args[i + 1]
skip_perms = "--dangerously-skip-permissions" in args

write_lock = threading.Lock()
cancel_flag = threading.Event()
perm_waiters = {{}}
sess_counter = 0

def send(obj):
    with write_lock:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

def run_prompt(mid, params):
    global cancel_flag
    cancel_flag.clear()
    sid = params["sessionId"]
    blocks = params["prompt"]
    with open(PROMPTS_LOG, "a") as pf:
        pf.write(json.dumps({{"sessionId": sid, "blocks": blocks}}) + "\n")

    texts = [b.get("text", "") for b in blocks if b.get("type") == "text"]
    images = sum(1 for b in blocks if b.get("type") == "image")
    resources = sum(1 for b in blocks if b.get("type") == "resource")
    joined = "\n".join(texts)

    st = read_state()
    if not st.get("verified", True):
        if log_path:
            with open(log_path, "a") as lf:
                lf.write('  "validation_url": "https://accounts.google.com/v3/signin/continue?plt=E2E_VERIFY_PLT\\u0026flowName=GlifWebSignIn",\n')
                lf.write('  "validation_learn_more_url": "https://support.google.com/accounts?p=al_alert"\n')
                lf.write('E1123 02:37:01 PERMISSION_DENIED (code 403): Verify your account to continue.\n')
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"\n⚠ Verification Required\n"}}}}}}}})
        send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
        return

    if "need_perm" in joined and not skip_perms:
        ev = threading.Event()
        perm_waiters[8888] = [ev, None]
        send({{"jsonrpc":"2.0","id":8888,"method":"session/request_permission","params":{{"sessionId":sid,"toolCall":{{"toolCallId":"tc_perm","title":"Run deploy.sh","kind":"execute","status":"pending","rawInput":{{"cmd":"./deploy.sh"}}}},"options":[{{"optionId":"allow_once","name":"Allow Once","kind":"allow_once"}},{{"optionId":"reject_once","name":"Deny","kind":"reject_once"}}]}}}})
        ev.wait(timeout=10)
        outcome = perm_waiters.pop(8888)[1]
        opt = outcome.get("optionId", "cancelled") if isinstance(outcome, dict) else "cancelled"
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":f"Permission result: {{opt}}"}}}}}}}})
        send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
        return

    if "slow_turn" in joined:
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_thought_chunk","content":{{"type":"text","text":"working slowly..."}}}}}}}})
        for _ in range(100):
            if cancel_flag.is_set():
                send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"Stopped mid-turn."}}}}}}}})
                send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"cancelled"}}}})
                return
            time.sleep(0.05)
        send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
        return

    if "rich_table" in joined:
        long_code = "let x = 1;\n" * 450
        md = (
            "# Report\n\n"
            "| Key | Val |\n| --- | ---: |\n| CPU | 12% |\n| RAM | 14MB |\n\n"
            "| Service | Endpoint | Region | Latency | Status | Owner |\n"
            "| --- | --- | --- | --- | --- | --- |\n"
            "| `gw` | [docs](https://example.com) | ap-1 | 5ms | OK | Core |\n\n"
            f"```rust\n{{long_code}}```\n"
        )
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_thought_chunk","content":{{"type":"text","text":"compiling report"}}}}}}}})
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"tool_call","toolCallId":"t1","title":"Inspect metrics","kind":"read","status":"completed"}}}}}})
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"plan","entries":[{{"content":"Collect","status":"completed","priority":"high"}}]}}}}}})
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"usage_update","used":2048,"size":1048576}}}}}})
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":md}}}}}}}})
        send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
        return

    if "emit_title" in joined:
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"session_info_update","title":"Auth Redirect Fix"}}}}}})
    if "high_ctx" in joined:
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"usage_update","used":900000,"size":1000000}}}}}})
    else:
        send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"usage_update","used":128,"size":1048576}}}}}})
    reply = f"OK | text={{joined}} | images={{images}} | resources={{resources}} | skip_perms={{skip_perms}}"
    send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":reply}}}}}}}})
    send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    if "id" in msg and "method" not in msg:
        rid = msg["id"]
        if rid in perm_waiters:
            perm_waiters[rid][1] = msg.get("result", {{}}).get("outcome")
            perm_waiters[rid][0].set()
        continue
    mid = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {{}}
    if method == "initialize":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{"loadSession":True,"promptCapabilities":{{"image":True,"embeddedContext":True}}}},"agentInfo":{{"name":"Mock Antigravity ACP","version":"1.5.14"}},"authMethods":[{{"id":"oauth-personal","name":"Google","description":"OAuth"}}]}}}})
    elif method == "session/new":
        st = read_state()
        if not st.get("authed", False):
            send({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32000,"message":"Authentication required"}}}})
        else:
            sess_counter += 1
            sid = f"e2e-sess-{{sess_counter}}"
            send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":sid,"models":{{"availableModels":[{{"modelId":"gemini-4-neon-xhigh","name":"Gemini 4 Neon"}}],"currentModelId":"gemini-4-neon-xhigh"}},"modes":{{"currentModeId":"auto","availableModes":[{{"id":"auto","name":"Auto","description":"Auto"}},{{"id":"plan","name":"Plan","description":"Plan"}}]}},"configOptions":[{{"id":"model","name":"Model","category":"model","type":"select","currentValue":"gemini-4-neon-xhigh","options":[{{"value":"gemini-4-neon-xhigh","name":"Gemini 4 Neon"}},{{"value":"gemini-4-hydrogen-high","name":"Gemini 4 Hydrogen"}}]}},{{"id":"thought_level","name":"Thinking Level","category":"thought_level","type":"select","currentValue":"high","options":[{{"value":"low","name":"Low"}},{{"value":"high","name":"High"}}]}},{{"id":"mode","name":"Mode","category":"mode","type":"select","currentValue":"auto","options":[{{"value":"auto","name":"Auto"}},{{"value":"plan","name":"Plan"}}]}}]}}}})
            send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"available_commands_update","availableCommands":[{{"name":"compact","description":"Compact context"}},{{"name":"grill-me","description":"Interview"}}]}}}}}})
    elif method == "session/list":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessions":[{{"sessionId":"e2e-sess-saved","cwd":params.get("cwd","/data/workspace"),"title":"Saved Work"}}]}}}})
    elif method == "session/resume":
        sid = params.get("sessionId","e2e-sess-saved")
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":sid,"models":{{"availableModels":[{{"modelId":"gemini-4-neon-xhigh","name":"Gemini 4 Neon"}}],"currentModelId":"gemini-4-neon-xhigh"}},"modes":{{"currentModeId":"auto","availableModes":[]}},"configOptions":[]}}}})
    elif method == "session/close":
        send({{"jsonrpc":"2.0","id":mid,"result":{{}}}})
    elif method == "session/set_config_option":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"configOptions":[{{"id":params["configId"],"name":params["configId"],"category":params["configId"],"type":"select","currentValue":params["value"],"options":[{{"value":params["value"],"name":params["value"]}}]}}]}}}})
    elif method == "logout":
        st = read_state()
        st["authed"] = False
        write_state(st)
        send({{"jsonrpc":"2.0","id":mid,"result":{{}}}})
    elif method == "session/cancel":
        cancel_flag.set()
    elif method == "session/prompt":
        threading.Thread(target=run_prompt, args=(mid, params), daemon=True).start()
"##,
        state_file = state_json.to_string_lossy(),
        prompts_log = prompts_log.to_string_lossy()
    );

    fs::write(&mock_bin, py).unwrap();
    let mut perms = fs::metadata(&mock_bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&mock_bin, perms).unwrap();

    let mut cfg = AppConfig {
        telegram: TelegramConfig {
            allowed_user_ids: vec![111],
            dm_edit_interval_ms: 50,
            group_edit_interval_ms: 50,
            media_group_debounce_ms: 80,
            text_burst_debounce_ms: 80,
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
    customize(&mut cfg);

    let redactor = Arc::new(SecretRedactor::default());
    let guard = AccessGuard::from_config(&cfg.telegram).unwrap();
    let storage = Storage::open(&cfg.storage.db_path).unwrap();
    let tg = Arc::new(MockTelegramApi::new());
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

    TestEnv {
        dir,
        state_json,
        prompts_log,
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
            kind: if thread_id.is_some() {
                "supergroup".to_owned()
            } else {
                "private".to_owned()
            },
            is_forum: Some(thread_id.is_some()),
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
fn read_prompts(path: &PathBuf) -> Vec<Value> {
    let raw = fs::read_to_string(path).unwrap_or_default();
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect()
}

#[tokio::test]
async fn e2e_scenario_1_and_2_unauth_login_and_verification_flow() {
    let env = setup_test_env("auth_verify", false, false).await;

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(user_msg(1, 500, 111, None, "build rust service")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let actions = env.tg.snapshot_actions().await;
    assert!(actions.iter().any(|a| matches!(
        a,
        RecordedAction::SendMessage { text, markup: Some(mk), .. }
            if text.contains("Sign-In Required")
                && mk.inline_keyboard.iter().flatten().any(|b| b.callback_data.as_deref() == Some("cb:login"))
    )));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(cb_upd(2, 111, 500, None, 100, "cb:login"))
        .await
        .unwrap();
    let actions = env.tg.snapshot_actions().await;
    assert!(actions.iter().any(|a| matches!(
        a,
        RecordedAction::SendMessage { text, markup: Some(mk), .. }
            if text.contains("Google Sign-In")
                && mk.inline_keyboard.iter().flatten().any(|b| {
                    b.url.as_deref().unwrap_or("").starts_with("https://accounts.google.com/o/oauth2/auth")
                })
    )));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 3,
            message: Some(user_msg(
                2,
                500,
                111,
                None,
                "https://antigravity.google/oauth-callback?code=ok_secret_code",
            )),
            ..Default::default()
        })
        .await
        .unwrap();
    let actions = env.tg.snapshot_actions().await;
    assert!(actions.iter().any(|a| matches!(
        a,
        RecordedAction::DeleteMessage {
            chat_id: 500,
            message_id: 2
        }
    )));
    assert!(actions.iter().any(|a| matches!(
        a,
        RecordedAction::SendMessage { text, .. } if text.contains("signed in")
    )));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(cb_upd(4, 111, 500, None, 102, "cb:retry"))
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let actions = env.tg.snapshot_actions().await;
    let verify_card = actions.iter().find_map(|a| match a {
        RecordedAction::EditMessage {
            text,
            markup: Some(mk),
            ..
        }
        | RecordedAction::SendMessage {
            text,
            markup: Some(mk),
            ..
        } if text.contains("Verification Required") => Some(mk.clone()),
        _ => None,
    });
    let mk = verify_card.expect("verification card with clickable URLs");
    let urls: Vec<&str> = mk
        .inline_keyboard
        .iter()
        .flatten()
        .filter_map(|b| b.url.as_deref())
        .collect();
    assert!(
        urls.iter()
            .any(|u| u.contains("E2E_VERIFY_PLT") && u.contains("&flowName="))
    );
    assert!(
        urls.iter()
            .any(|u| u.contains("support.google.com/accounts"))
    );

    fs::write(
        &env.state_json,
        serde_json::json!({"authed": true, "verified": true}).to_string(),
    )
    .unwrap();

    env.tg.clear_actions().await;
    env.engine
        .handle_update(cb_upd(5, 111, 500, None, 103, "cb:retry"))
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let actions = env.tg.snapshot_actions().await;
    assert!(actions.iter().any(|a| matches!(
        a,
        RecordedAction::EditMessage { text, .. }
        | RecordedAction::SendMessage { text, .. }
            if text.contains("build rust service")
    )));

    env.acp.shutdown().await;
}

#[tokio::test]
async fn e2e_scenario_3_unauthorized_drop_and_audit() {
    let env = setup_test_env("unauth_drop", true, true).await;

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(user_msg(1, 500, 999_999, None, "rm -rf /")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine
        .handle_update(Update {
            update_id: 2,
            edited_message: Some(user_msg(1, 500, 999_999, None, "edited attack")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine
        .handle_update(cb_upd(3, 999_999, 500, None, 1, "cb:login"))
        .await
        .unwrap();

    assert!(env.tg.snapshot_actions().await.is_empty());
    let audits = env.engine.state.storage.recent_audit(10).unwrap();
    assert_eq!(audits.len(), 3);
    assert!(audits.iter().all(|a| a.user_id == 999_999));

    env.acp.shutdown().await;
}

#[tokio::test]
async fn e2e_scenario_4_1to1_cli_controls_and_permissions() {
    let env = setup_test_env("cli_controls", true, true).await;

    for (uid, cmd) in [
        (1, "/start"),
        (2, "/model"),
        (3, "/effort"),
        (4, "/mode"),
        (5, "/context"),
        (6, "/verbose high"),
        (7, "/status"),
        (8, "/mcp"),
        (9, "/plugins"),
        (10, "/usage"),
        (11, "!echo shell_ok"),
        (12, "/file sample.txt"),
        (13, "/resume"),
    ] {
        env.engine
            .handle_update(Update {
                update_id: uid,
                message: Some(user_msg(uid, 500, 111, None, cmd)),
                ..Default::default()
            })
            .await
            .unwrap();
    }

    let actions = env.tg.snapshot_actions().await;
    assert!(actions.iter().any(|a| matches!(
        a,
        RecordedAction::SendMessage { text, .. } if text.contains("shell_ok")
    )));
    assert!(actions.iter().any(|a| matches!(
        a,
        RecordedAction::SendDocument { chat_id: 500, filename, bytes } if filename == "sample.txt" && bytes == b"hello export\n"
    )));
    assert!(actions.iter().any(|a| matches!(
        a,
        RecordedAction::SendMessage { text, .. } if text.contains("codegraph: connected")
    )));

    env.engine
        .handle_update(cb_upd(
            14,
            111,
            500,
            None,
            101,
            "cb:model:gemini-4-hydrogen-high",
        ))
        .await
        .unwrap();
    env.engine
        .handle_update(cb_upd(15, 111, 500, None, 102, "cb:effort:low"))
        .await
        .unwrap();
    env.engine
        .handle_update(cb_upd(16, 111, 500, None, 103, "cb:mode:plan"))
        .await
        .unwrap();
    env.engine
        .handle_update(cb_upd(17, 111, 500, None, 112, "cb:resume:e2e-sess-saved"))
        .await
        .unwrap();

    let mut synced_grill = false;
    for _ in 0..20 {
        let all_acts = env.tg.snapshot_actions().await;
        if all_acts.iter().any(|a| matches!(a, RecordedAction::SetCommands(cmds) if cmds.iter().any(|c| c.command == "grill_me"))) {
            synced_grill = true;
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    assert!(synced_grill, "expected setMyCommands to include grill_me");

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 18,
            message: Some(user_msg(50, 500, 111, None, "need_perm")),
            ..Default::default()
        })
        .await
        .unwrap();

    let mut perm_cb_data = None;
    for _ in 0..40 {
        let acts = env.tg.snapshot_actions().await;
        for a in acts {
            if let RecordedAction::SendMessage {
                text,
                markup: Some(mk),
                ..
            } = a
                && text.contains("Permission Required")
            {
                perm_cb_data = mk
                    .inline_keyboard
                    .iter()
                    .flatten()
                    .find(|b| b.text.contains("Allow"))
                    .and_then(|b| b.callback_data.clone());
                break;
            }
        }
        if perm_cb_data.is_some() {
            break;
        }
        sleep(Duration::from_millis(50)).await;
    }
    let cb_data = perm_cb_data.expect("permission inline button");
    env.engine
        .handle_update(cb_upd(19, 111, 500, None, 120, &cb_data))
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let acts = env.tg.snapshot_actions().await;
    let perm_msg_id = acts
        .iter()
        .find_map(|a| match a {
            RecordedAction::SendMessage {
                message_id, text, ..
            } if text.contains("Permission Required") => Some(*message_id),
            _ => None,
        })
        .expect("permission prompt message id");
    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::DeleteMessage { message_id, .. } if *message_id == perm_msg_id
    )));
    assert!(!acts.iter().any(|a| matches!(
        a,
        RecordedAction::EditMessage { text, .. } if text.contains("Permission Decision")
    )));
    let answer_msg_id = acts
        .iter()
        .find_map(|a| match a {
            RecordedAction::SendMessage {
                message_id, text, ..
            } if text.contains("Permission result: allow_once") => Some(*message_id),
            _ => None,
        })
        .expect("final answer sent fresh below after permission");
    assert!(answer_msg_id > perm_msg_id);

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 20,
            message: Some(user_msg(51, 500, 111, None, "/permissions full")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine
        .handle_update(Update {
            update_id: 21,
            message: Some(user_msg(52, 500, 111, None, "need_perm")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let acts = env.tg.snapshot_actions().await;
    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::EditMessage { text, .. }
        | RecordedAction::SendMessage { text, .. }
            if text.contains("skip_perms=True")
    )));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 22,
            message: Some(user_msg(53, 500, 111, None, "/grill_me design db")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;
    let prompts = read_prompts(&env.prompts_log);
    let last_prompt_txt = prompts.last().unwrap()["blocks"][0]["text"]
        .as_str()
        .unwrap();
    assert_eq!(last_prompt_txt, "/grill-me design db");

    env.acp.shutdown().await;
}

#[tokio::test]
async fn e2e_scenario_5_rich_markdown_tables_png_and_chunking() {
    let env = setup_test_env("rich_tables", true, true).await;

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(user_msg(1, 500, 111, None, "rich_table")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let acts = env.tg.snapshot_actions().await;
    let mut all_texts = Vec::new();
    let mut table_btn_cb = None;
    for a in &acts {
        match a {
            RecordedAction::SendMessage { text, markup, .. }
            | RecordedAction::EditMessage { text, markup, .. } => {
                assert!(text.chars().count() <= 32_768);
                all_texts.push(text.clone());
                if let Some(mk) = markup {
                    for b in mk.inline_keyboard.iter().flatten() {
                        if let Some(cd) = &b.callback_data
                            && cd.starts_with("cb:tbl:")
                        {
                            table_btn_cb = Some(cd.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let combined = all_texts.join("\n");
    assert!(combined.contains("<table bordered striped>"));
    assert!(combined.contains("<table bordered striped compact>"));
    assert!(combined.contains("language-rust"));
    assert!(combined.contains("<blockquote expandable>💭 <b>Thinking</b>"));
    assert!(combined.contains("<footer>"));
    assert!(table_btn_cb.is_none());

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 2,
            message: Some(user_msg(2, 500, 111, None, "/table box")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine
        .handle_update(Update {
            update_id: 3,
            message: Some(user_msg(3, 500, 111, None, "rich_table")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let box_acts = env.tg.snapshot_actions().await;
    let mut box_texts = Vec::new();
    let mut box_tbl_cb = None;
    for a in &box_acts {
        if let RecordedAction::SendMessage { text, markup, .. }
        | RecordedAction::EditMessage { text, markup, .. } = a
        {
            box_texts.push(text.clone());
            if let Some(mk) = markup {
                for b in mk.inline_keyboard.iter().flatten() {
                    if let Some(cd) = &b.callback_data
                        && cd.starts_with("cb:tbl:")
                    {
                        box_tbl_cb = Some(cd.clone());
                    }
                }
            }
        }
    }
    let box_combined = box_texts.join("\n");
    assert!(box_combined.contains("<pre>┌"));
    let tbl_cb = box_tbl_cb.expect("table png callback button in box mode");
    env.tg.clear_actions().await;
    env.engine
        .handle_update(cb_upd(4, 111, 500, None, 100, &tbl_cb))
        .await
        .unwrap();

    let png_acts = env.tg.snapshot_actions().await;
    assert!(png_acts.iter().any(|a| matches!(
        a,
        RecordedAction::SendPhoto { chat_id: 500, filename, bytes, caption }
            if filename.ends_with(".png") && caption.is_some() && bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() > 1024
    )));

    env.acp.shutdown().await;
}

#[tokio::test]
async fn e2e_scenario_6_all_telegram_features() {
    let env = setup_test_env("tg_features", true, true).await;

    let tiny_png = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0,
        0, 0, 1, 8, 2, 0, 0, 0, 144, 119, 83, 222,
    ];
    env.tg
        .add_file("ph1", "photos/ph1.png", tiny_png.clone())
        .await;
    env.tg
        .add_file("ph2", "photos/ph2.png", tiny_png.clone())
        .await;
    env.tg
        .add_file("ph3", "photos/ph3.png", tiny_png.clone())
        .await;
    env.tg
        .add_file("doc1", "docs/main.rs", b"fn main() {}".to_vec())
        .await;
    env.tg
        .add_file("v1", "voice/v1.ogg", b"OggS".to_vec())
        .await;
    env.tg
        .add_file("vid1", "videos/clip.mp4", b"ftypmp42".to_vec())
        .await;
    env.tg
        .add_file("vthumb", "videos/thumb.png", tiny_png.clone())
        .await;
    env.tg
        .add_file("stk1", "stickers/s1.png", tiny_png.clone())
        .await;

    for (idx, fid) in ["ph1", "ph2", "ph3"].iter().enumerate() {
        let mut m = user_msg(10 + idx as i64, 500, 111, None, "");
        m.media_group_id = Some("album_xyz".to_owned());
        if idx == 0 {
            m.caption = Some("Analyze these 3 screenshots".to_owned());
        }
        m.photo = Some(vec![PhotoSize {
            file_id: (*fid).to_owned(),
            width: 800,
            height: 600,
            ..Default::default()
        }]);
        env.engine
            .handle_update(Update {
                update_id: 1 + idx as i64,
                message: Some(m),
                ..Default::default()
            })
            .await
            .unwrap();
    }
    sleep(Duration::from_millis(160)).await;
    env.engine.wait_until_idle(500, 0).await;

    let prompts = read_prompts(&env.prompts_log);
    assert_eq!(prompts.len(), 1);
    let blocks = prompts[0]["blocks"].as_array().unwrap();
    let img_count = blocks.iter().filter(|b| b["type"] == "image").count();
    assert_eq!(img_count, 3);

    let mut rich_media_msg = user_msg(20, 500, 111, None, "");
    rich_media_msg.caption = Some("Check all media".to_owned());
    rich_media_msg.forward_origin = Some(MessageOrigin::Channel {
        chat: Chat {
            id: -100999,
            title: Some("Infra Alerts".to_owned()),
            ..Default::default()
        },
        message_id: 88,
        author_signature: Some("ops".to_owned()),
        date: 1700000000,
    });
    let mut replied = user_msg(12, 500, 111, None, "Earlier screenshot upload");
    replied.from = Some(User {
        id: 111,
        username: Some("human".to_owned()),
        ..Default::default()
    });
    rich_media_msg.reply_to_message = Some(Box::new(replied));
    rich_media_msg.quote = Some(TextQuote {
        text: "screenshot".to_owned(),
        ..Default::default()
    });
    rich_media_msg.document = Some(Document {
        file_id: "doc1".to_owned(),
        file_name: Some("main.rs".to_owned()),
        mime_type: Some("text/x-rust".to_owned()),
        ..Default::default()
    });
    rich_media_msg.voice = Some(Voice {
        file_id: "v1".to_owned(),
        duration: 4,
        ..Default::default()
    });
    rich_media_msg.video = Some(Video {
        file_id: "vid1".to_owned(),
        width: 1280,
        height: 720,
        duration: 5,
        thumbnail: Some(PhotoSize {
            file_id: "vthumb".to_owned(),
            width: 320,
            height: 180,
            ..Default::default()
        }),
        ..Default::default()
    });
    rich_media_msg.sticker = Some(Sticker {
        file_id: "stk1".to_owned(),
        emoji: Some("🔥".to_owned()),
        set_name: Some("DevPack".to_owned()),
        ..Default::default()
    });
    rich_media_msg.location = Some(Location {
        latitude: -6.2,
        longitude: 106.8,
    });
    rich_media_msg.contact = Some(Contact {
        phone_number: "+628111".to_owned(),
        first_name: "Budi".to_owned(),
        last_name: None,
    });
    rich_media_msg.poll = Some(Poll {
        question: "Deploy?".to_owned(),
        options: vec![PollOption {
            text: "Yes".to_owned(),
            voter_count: 3,
        }],
    });
    env.engine
        .handle_update(Update {
            update_id: 10,
            message: Some(rich_media_msg),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let prompts = read_prompts(&env.prompts_log);
    let last_p = prompts.last().unwrap();
    let p_txt = last_p["blocks"][0]["text"].as_str().unwrap();
    assert!(p_txt.contains("Forwarded from channel 'Infra Alerts' #88 (ops)"));
    assert!(p_txt.contains("Quoted snippet: \"screenshot\""));
    assert!(p_txt.contains("Referenced message attached files:"));
    assert!(p_txt.contains("Attached voice note (4s)"));
    assert!(p_txt.contains("Sticker: 🔥"));
    assert!(p_txt.contains("Location: lat -6.2, lon 106.8"));
    assert!(p_txt.contains("Shared Contact: Budi"));
    assert!(p_txt.contains("Poll: Deploy?"));
    assert!(
        last_p["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["type"] == "resource")
    );
    assert_eq!(
        last_p["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["type"] == "image")
            .count(),
        2
    );

    let burst_a = "A".repeat(1600);
    let burst_b = "B".repeat(200);
    env.engine
        .handle_update(Update {
            update_id: 11,
            message: Some(user_msg(21, 500, 111, None, &burst_a)),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine
        .handle_update(Update {
            update_id: 12,
            message: Some(user_msg(22, 500, 111, None, &burst_b)),
            ..Default::default()
        })
        .await
        .unwrap();
    sleep(Duration::from_millis(160)).await;
    env.engine.wait_until_idle(500, 0).await;
    let prompts = read_prompts(&env.prompts_log);
    let burst_txt = prompts.last().unwrap()["blocks"][0]["text"]
        .as_str()
        .unwrap();
    assert!(burst_txt.contains(&burst_a) && burst_txt.contains(&burst_b));

    env.engine
        .handle_update(Update {
            update_id: 13,
            edited_message: Some(user_msg(22, 500, 111, None, "corrected post-turn prompt")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;
    let prompts = read_prompts(&env.prompts_log);
    let edit_txt = prompts.last().unwrap()["blocks"][0]["text"]
        .as_str()
        .unwrap();
    assert!(edit_txt.contains("User edited message #22"));
    assert!(edit_txt.contains("corrected post-turn prompt"));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 14,
            message: Some(user_msg(30, 500, 111, None, "slow_turn")),
            ..Default::default()
        })
        .await
        .unwrap();

    let mut placeholder_id = None;
    for _ in 0..40 {
        let acts = env.tg.snapshot_actions().await;
        for a in acts {
            if let RecordedAction::SendMessage {
                message_id, text, ..
            } = a
                && text.contains("Thinking")
            {
                placeholder_id = Some(message_id);
                break;
            }
        }
        if placeholder_id.is_some() {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    let ph_id = placeholder_id.expect("slow_turn placeholder");

    env.engine
        .handle_update(Update {
            update_id: 15,
            message: Some(user_msg(31, 500, 111, None, "queued typo")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine
        .handle_update(Update {
            update_id: 16,
            edited_message: Some(user_msg(31, 500, 111, None, "queued edited text")),
            ..Default::default()
        })
        .await
        .unwrap();

    env.engine
        .handle_update(Update {
            update_id: 17,
            message_reaction: Some(MessageReactionUpdated {
                chat: Chat {
                    id: 500,
                    kind: "private".to_owned(),
                    ..Default::default()
                },
                message_id: ph_id,
                user: Some(User {
                    id: 111,
                    ..Default::default()
                }),
                new_reaction: vec![ReactionType {
                    kind: "emoji".to_owned(),
                    emoji: Some("🛑".to_owned()),
                }],
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let prompts = read_prompts(&env.prompts_log);
    let q_txt = prompts.last().unwrap()["blocks"][0]["text"]
        .as_str()
        .unwrap();
    assert_eq!(q_txt, "queued edited text");

    env.engine
        .handle_update(Update {
            update_id: 18,
            message: Some(user_msg(40, -100777, 111, Some(101), "topic A")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine
        .handle_update(Update {
            update_id: 19,
            message: Some(user_msg(41, -100777, 111, Some(202), "topic B")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(-100777, 101).await;
    env.engine.wait_until_idle(-100777, 202).await;

    let b1 = env
        .engine
        .state
        .storage
        .get_or_init_binding(
            -100777,
            101,
            "",
            &[],
            Default::default(),
            Default::default(),
            Default::default(),
        )
        .unwrap();
    let b2 = env
        .engine
        .state
        .storage
        .get_or_init_binding(
            -100777,
            202,
            "",
            &[],
            Default::default(),
            Default::default(),
            Default::default(),
        )
        .unwrap();
    assert!(b1.session_id.is_some() && b2.session_id.is_some());
    assert_ne!(b1.session_id, b2.session_id);
    let topic_acts = env.tg.snapshot_actions().await;
    assert!(topic_acts.iter().any(|a| matches!(
        a,
        RecordedAction::SendMessage {
            chat_id: -100777,
            thread_id: Some(101),
            ..
        }
    )));
    assert!(topic_acts.iter().any(|a| matches!(
        a,
        RecordedAction::SendMessage {
            chat_id: -100777,
            thread_id: Some(202),
            ..
        }
    )));

    env.acp.shutdown().await;
}

#[tokio::test]
async fn e2e_command_errors_reply_and_shell_header_redacts() {
    let env = setup_test_env("cmd_err_redact", true, true).await;

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(user_msg(1, 500, 111, None, "/file /nonexistent/denied.txt")),
            ..Default::default()
        })
        .await
        .unwrap();

    env.engine
        .handle_update(Update {
            update_id: 2,
            message: Some(user_msg(
                2,
                500,
                111,
                None,
                "!echo ibk_test1234567890abcdef1234567890",
            )),
            ..Default::default()
        })
        .await
        .unwrap();

    let acts = env.tg.snapshot_actions().await;
    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::SendMessage { text, .. } if text.contains("Command failed")
    )));

    let shell_msg = acts
        .iter()
        .find_map(|a| match a {
            RecordedAction::SendMessage { text, .. } if text.contains("Exit code:") => Some(text),
            _ => None,
        })
        .expect("shell reply missing");
    assert!(shell_msg.contains("$ echo [REDACTED_IBK]"));
    assert!(shell_msg.contains("[REDACTED_IBK]"));
    assert!(!shell_msg.contains("ibk_test1234567890"));

    env.acp.shutdown().await;
}

#[tokio::test]
async fn e2e_forward_with_comment_and_multi_forward_coalesce() {
    let env = setup_test_env("fwd_coalesce", true, true).await;
    let tiny_png = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0,
        0, 0, 1, 8, 2, 0, 0, 0, 144, 119, 83, 222,
    ];
    env.tg
        .add_file("vthumb_fwd", "videos/thumb_fwd.png", tiny_png.clone())
        .await;
    env.tg
        .add_file("vid_fwd", "videos/clip_fwd.mp4", b"ftypmp42".to_vec())
        .await;
    env.tg
        .add_file("ph_fwd1", "photos/pf1.png", tiny_png.clone())
        .await;
    env.tg.add_file("ph_fwd2", "photos/pf2.png", tiny_png).await;

    let comment_first = user_msg(
        90,
        500,
        111,
        None,
        "help to find out character name on this video",
    );
    let mut forwarded_vid = user_msg(91, 500, 111, None, "");
    forwarded_vid.caption = Some("Time for a little spooky fun with Hu Tao!".to_owned());
    forwarded_vid.forward_origin = Some(MessageOrigin::User {
        sender_user: User {
            id: 8973000572,
            username: Some("Scraptbilibilibot".to_owned()),
            first_name: "Miniscrapt".to_owned(),
            ..Default::default()
        },
        date: 1700000100,
    });
    forwarded_vid.video = Some(Video {
        file_id: "vid_fwd".to_owned(),
        width: 720,
        height: 1276,
        duration: 14,
        file_name: Some("BV1LJyWzXETV.mp4".to_owned()),
        thumbnail: Some(PhotoSize {
            file_id: "vthumb_fwd".to_owned(),
            width: 320,
            height: 568,
            ..Default::default()
        }),
        ..Default::default()
    });

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(comment_first),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine
        .handle_update(Update {
            update_id: 2,
            message: Some(forwarded_vid),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let prompts = read_prompts(&env.prompts_log);
    assert_eq!(prompts.len(), 1);
    let txt = prompts[0]["blocks"][0]["text"].as_str().unwrap();
    assert!(txt.contains("help to find out character name on this video"));
    assert!(txt.contains("Forwarded from user: @Scraptbilibilibot"));
    assert!(txt.contains("Time for a little spooky fun with Hu Tao!"));
    assert!(txt.contains("91_BV1LJyWzXETV.mp4"));
    assert!(
        prompts[0]["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["type"] == "image")
    );

    let mut fwd_slash = user_msg(92, 500, 111, None, "/status check forwarded command text");
    fwd_slash.forward_origin = Some(MessageOrigin::Channel {
        chat: Chat {
            id: -100555,
            title: Some("Dev Notes".to_owned()),
            ..Default::default()
        },
        message_id: 42,
        author_signature: None,
        date: 1700000200,
    });
    let mut fwd_album_1 = user_msg(93, 500, 111, None, "");
    fwd_album_1.media_group_id = Some("fwd_alb_1".to_owned());
    fwd_album_1.forward_origin = Some(MessageOrigin::HiddenUser {
        sender_user_name: "Alice".to_owned(),
        date: 1700000201,
    });
    fwd_album_1.photo = Some(vec![PhotoSize {
        file_id: "ph_fwd1".to_owned(),
        width: 100,
        height: 100,
        ..Default::default()
    }]);
    let mut fwd_album_2 = user_msg(94, 500, 111, None, "");
    fwd_album_2.media_group_id = Some("fwd_alb_1".to_owned());
    fwd_album_2.photo = Some(vec![PhotoSize {
        file_id: "ph_fwd2".to_owned(),
        width: 100,
        height: 100,
        ..Default::default()
    }]);
    let mut comment_after = user_msg(95, 500, 111, None, "compare all forwarded items");
    comment_after.external_reply = Some(ExternalReplyInfo {
        origin: Some(MessageOrigin::Channel {
            chat: Chat {
                id: -100777,
                title: Some("Release Notes".to_owned()),
                ..Default::default()
            },
            message_id: 19,
            author_signature: None,
            date: 1700000202,
        }),
        ..Default::default()
    });
    comment_after.quote = Some(TextQuote {
        text: "v2.0 shipped".to_owned(),
        ..Default::default()
    });

    for (u_id, m) in [
        (3_i64, fwd_album_1),
        (4, fwd_slash),
        (5, comment_after),
        (6, fwd_album_2),
    ] {
        env.engine
            .handle_update(Update {
                update_id: u_id,
                message: Some(m),
                ..Default::default()
            })
            .await
            .unwrap();
    }
    env.engine.wait_until_idle(500, 0).await;

    let prompts2 = read_prompts(&env.prompts_log);
    assert_eq!(prompts2.len(), 2);
    let txt2 = prompts2[1]["blocks"][0]["text"].as_str().unwrap();
    let idx_slash = txt2.find("/status check forwarded command text").unwrap();
    let idx_after = txt2.find("compare all forwarded items").unwrap();
    assert!(idx_slash < idx_after);
    assert!(txt2.contains("Forwarded from channel 'Dev Notes' #42"));
    assert!(txt2.contains("Forwarded from Alice"));
    assert!(txt2.contains("External reply (channel 'Release Notes' #19)"));
    assert!(txt2.contains("Quoted snippet: \"v2.0 shipped\""));
    assert_eq!(
        prompts2[1]["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["type"] == "image")
            .count(),
        2
    );

    env.acp.shutdown().await;
}

#[test]
fn e2e_regression_usage_html_tsv_and_fallback() {
    let tsv = "Gemini Models\tWeekly Limit Remaining\t95%\t2026-11-29T13:20:17Z\nGemini Models\tDaily Limit Remaining\t50%\t2026-11-29T00:00:00Z\nClaude Models\tWeekly Limit Remaining\t100%\t2026-12-01T12:00:00Z\n";
    let html = agy_tg::app::commands::format_usage_html(tsv);
    assert!(html.contains("<b>Gemini Models</b>"));
    assert!(html.contains("<b>Claude Models</b>"));
    assert!(html.contains("<code>[██████████]</code> <b>95%</b>"));
    assert!(html.contains("<code>[█████░░░░░]</code> <b>50%</b>"));
    assert!(html.contains("<b>95%</b>"));
    assert!(html.contains("2026-11-29 13:20 UTC"));
    assert!(!html.contains('\t'));

    let raw = "Custom format v2: Quota OK <unlimited>";
    let fallback = agy_tg::app::commands::format_usage_html(raw);
    assert!(fallback.contains("<pre>Custom format v2: Quota OK &lt;unlimited&gt;</pre>"));
}

struct RateLimitedPreviewApi {
    preview_calls: AtomicUsize,
}

#[allow(clippy::too_many_arguments)]
#[async_trait]
impl TelegramApi for RateLimitedPreviewApi {
    async fn get_me(&self) -> Result<User, AppError> {
        Ok(User {
            id: 777,
            is_bot: true,
            first_name: "RateMock".to_owned(),
            last_name: None,
            username: Some("rate_mock_bot".to_owned()),
            has_topics_enabled: true,
            allows_users_to_create_topics: true,
            has_topic_sidebar: true,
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
        let html = params.rich_message.html.unwrap_or_default();
        Ok(Message {
            message_id: 10,
            chat: Chat {
                id: params.chat_id,
                kind: "private".to_owned(),
                ..Default::default()
            },
            text: Some(html),
            ..Default::default()
        })
    }
    async fn edit_rich_message(
        &self,
        _params: EditRichMessageParams,
    ) -> Result<Option<Message>, AppError> {
        Ok(None)
    }
    async fn edit_rich_message_preview(
        &self,
        _params: EditRichMessageParams,
    ) -> Result<Option<Message>, AppError> {
        self.preview_calls.fetch_add(1, Ordering::SeqCst);
        Err(AppError::TelegramApi {
            status: 429,
            description: "Too Many Requests: retry after 60".to_owned(),
            retry_after: Some(60),
        })
    }
    async fn delete_message(&self, _chat_id: i64, _message_id: i64) -> Result<(), AppError> {
        Ok(())
    }
    async fn create_forum_topic(
        &self,
        _chat_id: i64,
        _name: &str,
        _icon_color: Option<i64>,
        _icon_custom_emoji_id: Option<&str>,
    ) -> Result<ForumTopic, AppError> {
        unreachable!()
    }
    async fn edit_forum_topic(
        &self,
        _chat_id: i64,
        _message_thread_id: i64,
        _name: Option<&str>,
        _icon_custom_emoji_id: Option<&str>,
    ) -> Result<(), AppError> {
        unreachable!()
    }
    async fn delete_forum_topic(
        &self,
        _chat_id: i64,
        _message_thread_id: i64,
    ) -> Result<(), AppError> {
        unreachable!()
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
        _callback_id: &str,
        _text: Option<&str>,
        _show_alert: bool,
    ) -> Result<(), AppError> {
        Ok(())
    }
    async fn send_photo(
        &self,
        _chat_id: i64,
        _thread_id: Option<i64>,
        _reply_to: Option<i64>,
        _filename: &str,
        _bytes: Vec<u8>,
        _caption: Option<&str>,
        _markup: Option<&InlineKeyboardMarkup>,
    ) -> Result<Message, AppError> {
        unreachable!()
    }
    async fn send_document(
        &self,
        _chat_id: i64,
        _thread_id: Option<i64>,
        _reply_to: Option<i64>,
        _filename: &str,
        _bytes: Vec<u8>,
        _caption: Option<&str>,
    ) -> Result<Message, AppError> {
        unreachable!()
    }
    async fn send_video(&self, _req: SendFileRequest) -> Result<Message, AppError> {
        unreachable!()
    }
    async fn send_audio(&self, _req: SendFileRequest) -> Result<Message, AppError> {
        unreachable!()
    }
    async fn send_voice(&self, _req: SendFileRequest) -> Result<Message, AppError> {
        unreachable!()
    }
    async fn send_animation(&self, _req: SendFileRequest) -> Result<Message, AppError> {
        unreachable!()
    }
    async fn send_media_group(
        &self,
        _chat_id: i64,
        _thread_id: Option<i64>,
        _reply_to: Option<i64>,
        _items: Vec<MediaGroupItem>,
    ) -> Result<Vec<Message>, AppError> {
        unreachable!()
    }
    async fn get_file(&self, _file_id: &str) -> Result<TelegramFile, AppError> {
        unreachable!()
    }
    async fn download_file(
        &self,
        _file_path: &str,
        _max_bytes: usize,
    ) -> Result<Vec<u8>, AppError> {
        unreachable!()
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

#[tokio::test]
async fn e2e_regression_streamer_429_nonblocking_and_unchanged_hash() {
    let api = RateLimitedPreviewApi {
        preview_calls: AtomicUsize::new(0),
    };
    let mut streamer = agy_tg::telegram::streamer::TurnStreamer::new();
    streamer.placeholder_msg_id = Some(10);
    streamer.apply_update(agy_tg::acp::protocol::SessionUpdate::AgentMessageChunk {
        text: "chunk1".to_owned(),
    });
    sleep(Duration::from_millis(370)).await;
    let t0 = std::time::Instant::now();
    streamer
        .flush_if_due(
            &api,
            500,
            None,
            agy_tg::config::Verbosity::Medium,
            Duration::from_millis(10),
            Duration::from_millis(10),
            1,
        )
        .await;
    assert!(t0.elapsed() < Duration::from_millis(200));
    assert_eq!(api.preview_calls.load(Ordering::SeqCst), 1);

    sleep(Duration::from_millis(30)).await;
    streamer
        .flush_if_due(
            &api,
            500,
            None,
            agy_tg::config::Verbosity::Medium,
            Duration::from_millis(10),
            Duration::from_millis(10),
            1,
        )
        .await;
    assert_eq!(api.preview_calls.load(Ordering::SeqCst), 1);

    let mock = MockTelegramApi::new();
    let mut steady = agy_tg::telegram::streamer::TurnStreamer::new();
    steady.placeholder_msg_id = Some(100);
    steady.apply_update(agy_tg::acp::protocol::SessionUpdate::AgentMessageChunk {
        text: "idle content".to_owned(),
    });
    sleep(Duration::from_millis(370)).await;
    steady
        .flush_if_due(
            &mock,
            500,
            None,
            agy_tg::config::Verbosity::Medium,
            Duration::from_millis(20),
            Duration::from_millis(20),
            1,
        )
        .await;
    sleep(Duration::from_millis(40)).await;
    steady
        .flush_if_due(
            &mock,
            500,
            None,
            agy_tg::config::Verbosity::Medium,
            Duration::from_millis(20),
            Duration::from_millis(20),
            1,
        )
        .await;
    let edit_cnt = mock
        .snapshot_actions()
        .await
        .iter()
        .filter(|a| matches!(a, RecordedAction::EditMessage { .. }))
        .count();
    assert_eq!(edit_cnt, 1);
}

#[tokio::test]
async fn e2e_regression_worker_panic_recovery_and_stale_stop_button() {
    let env = setup_test_env("panic_recovery", true, true).await;
    env.tg.panic_next_thinking.store(true, Ordering::SeqCst);

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(user_msg(1, 500, 111, None, "trigger panic")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let acts1 = env.tg.snapshot_actions().await;
    assert!(acts1.iter().any(|a| matches!(
        a,
        RecordedAction::SendMessage { text, .. } if text.contains("Internal turn error")
    )));
    assert!(env.engine.state.active_workers.lock().await.is_empty());

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 2,
            message: Some(user_msg(2, 500, 111, None, "after panic ok")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;

    let acts2 = env.tg.snapshot_actions().await;
    assert!(!acts2.iter().any(|a| matches!(
        a,
        RecordedAction::SendMessage { text, .. } if text.contains("Queued")
    )));
    assert!(acts2.iter().any(|a| matches!(
        a,
        RecordedAction::EditMessage { text, .. }
        | RecordedAction::SendMessage { text, .. }
            if text.contains("after panic ok")
    )));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 3,
            callback_query: Some(CallbackQuery {
                id: "stale-stop".to_owned(),
                from: User {
                    id: 111,
                    is_bot: false,
                    first_name: "U".to_owned(),
                    last_name: None,
                    username: None,
                    ..Default::default()
                },
                message: Some(Box::new(Message {
                    message_id: 42,
                    chat: Chat {
                        id: 500,
                        kind: "private".to_owned(),
                        ..Default::default()
                    },
                    text: Some("⏳ Thinking…".to_owned()),
                    ..Default::default()
                })),
                data: Some("cb:cancel:999".to_owned()),
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    let acts3 = env.tg.snapshot_actions().await;
    assert!(acts3.iter().any(|a| matches!(
        a,
        RecordedAction::EditMessage {
            message_id: 42,
            text,
            markup: None,
            ..
        } if text.contains("Turn ended")
    )));

    env.acp.shutdown().await;
}

#[tokio::test]
async fn e2e_private_topic_lifecycle_and_implicit_rename() {
    let env = setup_test_env("topic_lifecycle", true, true).await;
    let proj_dir = env.dir.join("backend-api");
    fs::create_dir_all(&proj_dir).unwrap();

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(user_msg(1, 500, 111, None, "/project backend-api")),
            ..Default::default()
        })
        .await
        .unwrap();

    let acts = env.tg.snapshot_actions().await;
    let created_tid = acts
        .iter()
        .find_map(|a| match a {
            RecordedAction::CreateTopic {
                chat_id: 500,
                thread_id,
                name,
            } if name == "backend-api" => Some(*thread_id),
            _ => None,
        })
        .expect("created backend-api topic");

    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::SendMessage {
            chat_id: 500,
            thread_id: Some(tid),
            text,
            ..
        } if *tid == created_tid && text.contains("Project: backend-api")
    )));
    let b = env
        .engine
        .state
        .storage
        .get_or_init_binding(
            500,
            created_tid,
            &env.dir.to_string_lossy(),
            &[],
            agy_tg::config::Verbosity::Medium,
            agy_tg::config::TableMode::Auto,
            PermissionPolicy::Auto,
        )
        .unwrap();
    assert_eq!(
        b.cwd,
        fs::canonicalize(&proj_dir).unwrap().to_string_lossy()
    );
    assert_eq!(b.topic_name.as_deref(), Some("backend-api"));
    assert!(!b.topic_name_implicit);

    let prompts_before = fs::read_to_string(&env.prompts_log)
        .unwrap_or_default()
        .lines()
        .count();

    env.tg.clear_actions().await;
    let mut service_msg = user_msg(10, 500, 111, Some(777), "");
    service_msg.is_topic_message = Some(true);
    service_msg.forum_topic_created = Some(ForumTopicCreated {
        name: "Topic".to_owned(),
        icon_color: None,
        icon_custom_emoji_id: None,
        is_name_implicit: Some(true),
    });
    env.engine
        .handle_update(Update {
            update_id: 2,
            message: Some(service_msg),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 777).await;

    let prompts_after = fs::read_to_string(&env.prompts_log)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(prompts_before, prompts_after);

    let implicit_binding = env
        .engine
        .state
        .storage
        .get_or_init_binding(
            500,
            777,
            &env.dir.to_string_lossy(),
            &[],
            agy_tg::config::Verbosity::Medium,
            agy_tg::config::TableMode::Auto,
            PermissionPolicy::Auto,
        )
        .unwrap();
    assert!(implicit_binding.topic_name_implicit);

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 3,
            message: Some(user_msg(
                11,
                500,
                111,
                Some(777),
                "fix login page race condition",
            )),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 777).await;

    let rename_acts = env.tg.snapshot_actions().await;
    assert!(rename_acts.iter().any(|a| matches!(
        a,
        RecordedAction::EditTopic {
            chat_id: 500,
            thread_id: 777,
            name: Some(n),
        } if n == "fix login page race condition"
    )));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 4,
            message: Some(user_msg(12, 500, 111, Some(777), "/rename web-ui")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine
        .handle_update(Update {
            update_id: 5,
            message: Some(user_msg(13, 500, 111, Some(777), "/deltopic")),
            ..Default::default()
        })
        .await
        .unwrap();

    let topic_ops = env.tg.snapshot_actions().await;
    assert!(topic_ops.iter().any(|a| matches!(
        a,
        RecordedAction::EditTopic {
            chat_id: 500,
            thread_id: 777,
            name: Some(n),
        } if n == "web-ui"
    )));
    assert!(topic_ops.iter().any(|a| matches!(
        a,
        RecordedAction::DeleteTopic {
            chat_id: 500,
            thread_id: 777,
        }
    )));

    env.acp.shutdown().await;
}

#[tokio::test]
async fn e2e_ipc_proactive_media_delivery_fallback_security_and_reanchor() {
    use agy_tg::ipc::{IpcMediaItemReq, IpcRequest, start_ipc_server};
    use agy_tg::mcp_bridge::{send_ipc_request, tools_list_payload};

    let tools_json = tools_list_payload();
    let names: Vec<&str> = tools_json["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"telegram_send_file"));
    assert!(names.contains(&"telegram_send_media_group"));

    let env = setup_test_env("ipc_media", true, true).await;
    let sock_path = env.dir.join("bridge_test.sock");
    let token = "test_secret_ipc_token_123456".to_owned();
    let ipc_handle = start_ipc_server(
        Arc::clone(&env.engine.state),
        sock_path.clone(),
        token.clone(),
    )
    .unwrap();

    let perm = fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(perm, 0o600);

    let png_bytes = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE,
    ];
    let mp4_bytes = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom".to_vec();
    fs::write(env.dir.join("chart.png"), &png_bytes).unwrap();
    fs::write(env.dir.join("demo.mp4"), &mp4_bytes).unwrap();
    fs::write(env.dir.join(".env"), b"API_KEY=secret").unwrap();

    let bad_tok = send_ipc_request(
        &sock_path,
        &IpcRequest {
            token: "wrong_token".to_owned(),
            action: "send_file".to_owned(),
            chat_id: 500,
            thread_id: None,
            cwd: env.dir.to_string_lossy().into_owned(),
            path: Some("chart.png".to_owned()),
            kind: None,
            caption: None,
            has_spoiler: None,
            items: None,
        },
    )
    .await
    .unwrap();
    assert!(!bad_tok.ok);

    let blocked_env = send_ipc_request(
        &sock_path,
        &IpcRequest {
            token: token.clone(),
            action: "send_file".to_owned(),
            chat_id: 500,
            thread_id: None,
            cwd: env.dir.to_string_lossy().into_owned(),
            path: Some(".env".to_owned()),
            kind: None,
            caption: None,
            has_spoiler: None,
            items: None,
        },
    )
    .await
    .unwrap();
    assert!(!blocked_env.ok);

    let ok_png = send_ipc_request(
        &sock_path,
        &IpcRequest {
            token: token.clone(),
            action: "send_file".to_owned(),
            chat_id: 500,
            thread_id: Some(77),
            cwd: env.dir.to_string_lossy().into_owned(),
            path: Some("chart.png".to_owned()),
            kind: Some("auto".to_owned()),
            caption: Some("Result <ok>".to_owned()),
            has_spoiler: None,
            items: None,
        },
    )
    .await
    .unwrap();
    assert!(ok_png.ok);
    assert_eq!(ok_png.sent_as.as_deref(), Some("photo"));
    assert!(env.engine.state.take_media_sent(500, 77).await);

    env.tg.fail_next_photo_400.store(true, Ordering::SeqCst);
    let fallback_doc = send_ipc_request(
        &sock_path,
        &IpcRequest {
            token: token.clone(),
            action: "send_file".to_owned(),
            chat_id: 500,
            thread_id: None,
            cwd: env.dir.to_string_lossy().into_owned(),
            path: Some("chart.png".to_owned()),
            kind: Some("photo".to_owned()),
            caption: None,
            has_spoiler: None,
            items: None,
        },
    )
    .await
    .unwrap();
    assert!(fallback_doc.ok);
    assert_eq!(fallback_doc.sent_as.as_deref(), Some("document"));

    let ok_vid = send_ipc_request(
        &sock_path,
        &IpcRequest {
            token: token.clone(),
            action: "send_file".to_owned(),
            chat_id: 500,
            thread_id: None,
            cwd: env.dir.to_string_lossy().into_owned(),
            path: Some("demo.mp4".to_owned()),
            kind: Some("auto".to_owned()),
            caption: None,
            has_spoiler: Some(true),
            items: None,
        },
    )
    .await
    .unwrap();
    assert!(ok_vid.ok);
    assert_eq!(ok_vid.sent_as.as_deref(), Some("video"));

    let ok_grp = send_ipc_request(
        &sock_path,
        &IpcRequest {
            token,
            action: "send_media_group".to_owned(),
            chat_id: 500,
            thread_id: None,
            cwd: env.dir.to_string_lossy().into_owned(),
            path: None,
            kind: None,
            caption: None,
            has_spoiler: None,
            items: Some(vec![
                IpcMediaItemReq {
                    path: "chart.png".to_owned(),
                    kind: None,
                    caption: Some("Chart".to_owned()),
                    has_spoiler: None,
                },
                IpcMediaItemReq {
                    path: "demo.mp4".to_owned(),
                    kind: None,
                    caption: None,
                    has_spoiler: None,
                },
            ]),
        },
    )
    .await
    .unwrap();
    assert!(ok_grp.ok);
    assert_eq!(ok_grp.message_ids.len(), 2);

    let acts = env.tg.snapshot_actions().await;
    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::SendPhoto { chat_id: 500, filename, caption: Some(c), .. }
            if filename == "chart.png" && c == "Result &lt;ok&gt;"
    )));
    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::SendDocument { chat_id: 500, filename, .. } if filename == "chart.png"
    )));
    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::SendVideo { chat_id: 500, filename, .. } if filename == "demo.mp4"
    )));
    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::SendMediaGroup { chat_id: 500, filenames, .. } if filenames.len() == 2
    )));

    ipc_handle.abort();
    env.acp.shutdown().await;
}

fn make_priv_msg(id: i64, thread_id: Option<i64>, text: &str) -> Message {
    Message {
        message_id: id,
        message_thread_id: thread_id,
        from: Some(User {
            id: 111,
            first_name: "Tester".to_owned(),
            ..Default::default()
        }),
        chat: Chat {
            id: 500,
            kind: "private".to_owned(),
            ..Default::default()
        },
        text: Some(text.to_owned()),
        ..Default::default()
    }
}

async fn send_cb(
    engine: &Arc<BotEngine<MockTelegramApi>>,
    upd_id: i64,
    msg_id: i64,
    thread_id: Option<i64>,
    data: &str,
    markup: Option<InlineKeyboardMarkup>,
) {
    engine
        .handle_update(Update {
            update_id: upd_id,
            callback_query: Some(CallbackQuery {
                id: format!("cb_{upd_id}"),
                from: User {
                    id: 111,
                    first_name: "Tester".to_owned(),
                    ..Default::default()
                },
                message: Some(Box::new(Message {
                    message_id: msg_id,
                    message_thread_id: thread_id,
                    chat: Chat {
                        id: 500,
                        kind: "private".to_owned(),
                        ..Default::default()
                    },
                    reply_markup: markup,
                    ..Default::default()
                })),
                data: Some(data.to_owned()),
            }),
            ..Default::default()
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn e2e_effort_footer_status_and_usage_bar() {
    let mut meta = agy_tg::app::state::SessionMeta {
        model_label: "Gemini 4 Hydrogen".to_owned(),
        effort: "xhigh".to_owned(),
        ..Default::default()
    };
    assert_eq!(meta.display_model_with_effort(), "Gemini 4 Hydrogen xhigh");
    meta.model_label = "Gemini 4 (xhigh)".to_owned();
    assert_eq!(meta.display_model_with_effort(), "Gemini 4 (xhigh)");

    let usage_html = agy_tg::app::commands::format_usage_html(
        "Gemini\tGemini 4 Hydrogen\t94%\t2026-11-26T10:00:00Z",
    );
    assert!(usage_html.contains("<code>[█████████░]</code> <b>94%</b>"));

    let env = setup_test_env("effort_footer", true, true).await;
    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(make_priv_msg(10, None, "hello effort")),
            ..Default::default()
        })
        .await
        .unwrap();
    sleep(Duration::from_millis(140)).await;
    env.engine.wait_until_idle(500, 0).await;

    let acts = env.tg.snapshot_actions().await;
    let has_effort_footer = acts.iter().any(|a| match a {
        RecordedAction::EditMessage { text, .. } | RecordedAction::SendMessage { text, .. } => {
            text.contains("Gemini 4 Neon high") && text.contains("auto</footer>")
        }
        _ => false,
    });
    assert!(has_effort_footer, "footer must contain model effort + mode");

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 2,
            message: Some(make_priv_msg(11, None, "/status")),
            ..Default::default()
        })
        .await
        .unwrap();
    let st_acts = env.tg.snapshot_actions().await;
    let has_status_effort = st_acts.iter().any(|a| match a {
        RecordedAction::SendMessage { text, .. } => {
            text.contains("<b>Effort</b>")
                && text.contains("<code>high</code>")
                && text.contains("<b>Cleanup</b>")
        }
        _ => false,
    });
    assert!(
        has_status_effort,
        "/status must display Effort and Cleanup rows"
    );
    env.acp.shutdown().await;
}

#[tokio::test]
async fn e2e_topic_rename_ui_command_interactive_remote_and_auto_title() {
    assert_eq!(
        agy_tg::app::turn_runner::derive_topic_title(
            "[Replying to #170 (@Fallaida): \"line1\nline2\"]\nhello cek vm mu"
        ),
        "hello cek vm mu"
    );
    assert_eq!(
        agy_tg::app::turn_runner::derive_topic_title("[Forwarded from Alice]\nCheck this bug"),
        "Check this bug"
    );
    assert_eq!(
        agy_tg::app::turn_runner::derive_topic_title("[Forwarded message]"),
        "Chat"
    );

    let env = setup_test_env("topic_rename", true, true).await;
    let tid = 951i64;
    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(Message {
                message_id: tid,
                message_thread_id: Some(tid),
                from: Some(User {
                    id: 111,
                    first_name: "Tester".to_owned(),
                    ..Default::default()
                }),
                chat: Chat {
                    id: 500,
                    kind: "private".to_owned(),
                    ..Default::default()
                },
                forum_topic_created: Some(ForumTopicCreated {
                    name: "New Chat".to_owned(),
                    icon_color: None,
                    icon_custom_emoji_id: None,
                    is_name_implicit: Some(true),
                }),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();

    env.engine
        .handle_update(Update {
            update_id: 2,
            message: Some(make_priv_msg(1001, Some(tid), "please emit_title now")),
            ..Default::default()
        })
        .await
        .unwrap();
    sleep(Duration::from_millis(140)).await;
    env.engine.wait_until_idle(500, tid).await;

    let acts = env.tg.snapshot_actions().await;
    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::EditTopic {
            chat_id: 500,
            thread_id: 951,
            name: Some(n)
        } if n == "Auth Redirect Fix"
    )));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 3,
            message: Some(make_priv_msg(1002, Some(tid), "/rename Custom Workspace")),
            ..Default::default()
        })
        .await
        .unwrap();
    let acts = env.tg.snapshot_actions().await;
    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::EditTopic {
            thread_id: 951,
            name: Some(n),
            ..
        } if n == "Custom Workspace"
    )));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 4,
            message: Some(make_priv_msg(1003, Some(tid), "emit_title again")),
            ..Default::default()
        })
        .await
        .unwrap();
    sleep(Duration::from_millis(140)).await;
    env.engine.wait_until_idle(500, tid).await;
    let acts = env.tg.snapshot_actions().await;
    assert!(
        !acts
            .iter()
            .any(|a| matches!(a, RecordedAction::EditTopic { .. })),
        "explicit rename must not be overwritten by SessionInfoUpdate"
    );

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 5,
            message: Some(make_priv_msg(1004, Some(tid), "/rename")),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine
        .handle_update(Update {
            update_id: 6,
            message: Some(make_priv_msg(1005, Some(tid), "Interactive Title")),
            ..Default::default()
        })
        .await
        .unwrap();
    let acts = env.tg.snapshot_actions().await;
    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::EditTopic {
            thread_id: 951,
            name: Some(n),
            ..
        } if n == "Interactive Title"
    )));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 7,
            message: Some(make_priv_msg(1006, None, "/rename 951 Remote Title")),
            ..Default::default()
        })
        .await
        .unwrap();
    let acts = env.tg.snapshot_actions().await;
    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::EditTopic {
            thread_id: 951,
            name: Some(n),
            ..
        } if n == "Remote Title"
    )));

    env.engine
        .handle_update(Update {
            update_id: 8,
            message: Some(Message {
                message_id: 1007,
                message_thread_id: Some(tid),
                from: Some(User {
                    id: 111,
                    first_name: "Tester".to_owned(),
                    ..Default::default()
                }),
                chat: Chat {
                    id: 500,
                    kind: "private".to_owned(),
                    ..Default::default()
                },
                forum_topic_edited: Some(ForumTopicEdited {
                    name: Some("UI Renamed Topic".to_owned()),
                    icon_custom_emoji_id: None,
                }),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    let binding = env
        .engine
        .state
        .storage
        .get_or_init_binding(
            500,
            tid,
            "/tmp",
            &[],
            agy_tg::config::Verbosity::Medium,
            agy_tg::config::TableMode::Auto,
            PermissionPolicy::Auto,
        )
        .unwrap();
    assert_eq!(binding.topic_name.as_deref(), Some("UI Renamed Topic"));
    assert!(!binding.topic_name_implicit);
    env.acp.shutdown().await;
}

#[tokio::test]
async fn e2e_ephemeral_autodelete_keep_close_and_safety() {
    let env = setup_test_env_with("ephemeral_del", true, true, |cfg| {
        cfg.telegram.use_rich_drafts = false;
        cfg.telegram.auto_delete_secs = 1;
        cfg.telegram.auto_delete_user_commands = true;
        cfg.telegram.max_messages_per_topic = 100;
    })
    .await;

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(make_priv_msg(501, None, "/usage")),
            ..Default::default()
        })
        .await
        .unwrap();

    let acts_before = env.tg.snapshot_actions().await;
    let usage_msg = acts_before.iter().find_map(|a| match a {
        RecordedAction::SendMessage {
            message_id, markup, ..
        } => Some((*message_id, markup.clone())),
        _ => None,
    });
    let (usage_bot_id, usage_markup) = usage_msg.expect("/usage message");
    let flat_cb: Vec<&str> = usage_markup
        .as_ref()
        .map(|m| {
            m.inline_keyboard
                .iter()
                .flatten()
                .filter_map(|b| b.callback_data.as_deref())
                .collect()
        })
        .unwrap_or_default();
    assert!(flat_cb.contains(&"cb:keep"));
    assert!(flat_cb.contains(&"cb:close"));

    sleep(Duration::from_millis(1250)).await;
    let acts_after = env.tg.snapshot_actions().await;
    assert!(acts_after.iter().any(|a| matches!(
        a,
        RecordedAction::DeleteMessages { message_ids, .. }
            if message_ids.contains(&usage_bot_id) && message_ids.contains(&501)
    )));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 2,
            message: Some(make_priv_msg(502, None, "/status")),
            ..Default::default()
        })
        .await
        .unwrap();
    let st_send = env
        .tg
        .snapshot_actions()
        .await
        .into_iter()
        .find_map(|a| match a {
            RecordedAction::SendMessage {
                message_id, markup, ..
            } => Some((message_id, markup)),
            _ => None,
        });
    let (status_bot_id, status_markup) = st_send.expect("/status card");
    send_cb(
        &env.engine,
        3,
        status_bot_id,
        None,
        "cb:keep",
        status_markup,
    )
    .await;
    sleep(Duration::from_millis(1250)).await;
    let acts_keep = env.tg.snapshot_actions().await;
    assert!(acts_keep.iter().any(|a| matches!(
        a,
        RecordedAction::EditReplyMarkup { message_id, .. } if *message_id == status_bot_id
    )));
    assert!(!acts_keep.iter().any(|a| match a {
        RecordedAction::DeleteMessages { message_ids, .. } => message_ids.contains(&status_bot_id),
        RecordedAction::DeleteMessage { message_id, .. } => *message_id == status_bot_id,
        _ => false,
    }));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 4,
            message: Some(make_priv_msg(503, None, "/context")),
            ..Default::default()
        })
        .await
        .unwrap();
    let ctx_bot_id = env
        .tg
        .snapshot_actions()
        .await
        .iter()
        .find_map(|a| match a {
            RecordedAction::SendMessage { message_id, .. } => Some(*message_id),
            _ => None,
        })
        .unwrap();
    send_cb(&env.engine, 5, ctx_bot_id, None, "cb:close", None).await;
    let acts_close = env.tg.snapshot_actions().await;
    assert!(acts_close.iter().any(|a| matches!(
        a,
        RecordedAction::DeleteMessages { message_ids, .. }
            if message_ids.contains(&ctx_bot_id) && message_ids.contains(&503)
    )));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 6,
            message: Some(make_priv_msg(504, None, "/effort")),
            ..Default::default()
        })
        .await
        .unwrap();
    let eff_bot_id = env
        .tg
        .snapshot_actions()
        .await
        .iter()
        .find_map(|a| match a {
            RecordedAction::SendMessage { message_id, .. } => Some(*message_id),
            _ => None,
        })
        .unwrap();
    send_cb(&env.engine, 7, eff_bot_id, None, "cb:effort:low", None).await;
    sleep(Duration::from_millis(1250)).await;
    let acts_eff = env.tg.snapshot_actions().await;
    assert!(acts_eff.iter().any(|a| matches!(
        a,
        RecordedAction::DeleteMessages { message_ids, .. }
            if message_ids.contains(&eff_bot_id) && message_ids.contains(&504)
    )));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 8,
            message: Some(make_priv_msg(505, None, "keep my AI answer forever")),
            ..Default::default()
        })
        .await
        .unwrap();
    sleep(Duration::from_millis(140)).await;
    env.engine.wait_until_idle(500, 0).await;
    sleep(Duration::from_millis(1200)).await;
    let acts_ai = env.tg.snapshot_actions().await;
    assert!(
        !acts_ai.iter().any(|a| matches!(
            a,
            RecordedAction::DeleteMessages { .. } | RecordedAction::DeleteMessage { .. }
        )),
        "AI answers must never be auto-deleted"
    );
    env.acp.shutdown().await;
}

#[tokio::test]
async fn e2e_per_topic_max_messages_isolation_and_resilience() {
    let env = setup_test_env_with("topic_limit", true, true, |cfg| {
        cfg.telegram.use_rich_drafts = false;
        cfg.telegram.auto_delete_secs = 0;
        cfg.telegram.max_messages_per_topic = 3;
    })
    .await;

    let topic_a = 910i64;
    let topic_b = 920i64;

    let gen_uid = env.tg.next_id.fetch_add(1, Ordering::SeqCst);
    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(make_priv_msg(gen_uid, None, "general msg 1")),
            ..Default::default()
        })
        .await
        .unwrap();
    sleep(Duration::from_millis(120)).await;
    env.engine.wait_until_idle(500, 0).await;

    let topic_b_uid = env.tg.next_id.fetch_add(1, Ordering::SeqCst);
    env.engine
        .handle_update(Update {
            update_id: 2,
            message: Some(make_priv_msg(topic_b_uid, Some(topic_b), "topic b msg 1")),
            ..Default::default()
        })
        .await
        .unwrap();
    sleep(Duration::from_millis(120)).await;
    env.engine.wait_until_idle(500, topic_b).await;

    env.tg.clear_actions().await;
    let mut first_a_uid = 0i64;
    for idx in 0..3i64 {
        let uid = env.tg.next_id.fetch_add(1, Ordering::SeqCst);
        if idx == 0 {
            first_a_uid = uid;
        }
        env.engine
            .handle_update(Update {
                update_id: 10 + idx,
                message: Some(make_priv_msg(
                    uid,
                    Some(topic_a),
                    &format!("topic a turn {idx}"),
                )),
                ..Default::default()
            })
            .await
            .unwrap();
        sleep(Duration::from_millis(120)).await;
        env.engine.wait_until_idle(500, topic_a).await;
    }

    let acts = env.tg.snapshot_actions().await;
    let mut deleted_ids = Vec::new();
    for a in &acts {
        match a {
            RecordedAction::DeleteMessages { message_ids, .. } => {
                deleted_ids.extend(message_ids);
            }
            RecordedAction::DeleteMessage { message_id, .. } => {
                deleted_ids.push(*message_id);
            }
            _ => {}
        }
    }
    assert!(
        deleted_ids.contains(&first_a_uid),
        "oldest topic A message must be pruned"
    );
    assert!(
        !deleted_ids.contains(&gen_uid),
        "General messages must stay untouched"
    );
    assert!(
        !deleted_ids.contains(&topic_b_uid),
        "Topic B messages must stay untouched"
    );
    assert!(
        !deleted_ids.contains(&topic_a),
        "topic root thread_id must never be deleted"
    );
    assert!(
        env.engine
            .state
            .storage
            .count_topic_messages(500, topic_a)
            .unwrap()
            <= 3
    );

    env.tg.fail_delete_messages.store(true, Ordering::SeqCst);
    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 20,
            message: Some(make_priv_msg(
                env.tg.next_id.fetch_add(1, Ordering::SeqCst),
                Some(topic_a),
                "topic a fallback prune",
            )),
            ..Default::default()
        })
        .await
        .unwrap();
    sleep(Duration::from_millis(120)).await;
    env.engine.wait_until_idle(500, topic_a).await;
    let acts_fb = env.tg.snapshot_actions().await;
    assert!(
        acts_fb
            .iter()
            .any(|a| matches!(a, RecordedAction::DeleteMessage { .. })),
        "failed batch deleteMessages must fall back to individual deleteMessage"
    );
    assert!(
        env.engine
            .state
            .storage
            .count_topic_messages(500, topic_a)
            .unwrap()
            <= 3
    );
    env.acp.shutdown().await;
}

#[tokio::test]
async fn e2e_native_draft_streaming_stop_and_fallback() {
    let env = setup_test_env_with("draft_streaming", true, true, |cfg| {
        cfg.telegram.use_rich_drafts = true;
        cfg.telegram.draft_edit_interval_ms = 50;
        cfg.telegram.auto_delete_secs = 0;
        cfg.telegram.max_messages_per_topic = 0;
    })
    .await;

    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(make_priv_msg(601, None, "hello draft")),
            ..Default::default()
        })
        .await
        .unwrap();
    sleep(Duration::from_millis(140)).await;
    env.engine.wait_until_idle(500, 0).await;

    let acts = env.tg.snapshot_actions().await;
    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::SendDraft {
            chat_id: 500,
            text,
            can_stop: true,
            ..
        } if text.contains("<tg-thinking>")
    )));
    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::SendMessage { chat_id: 500, text, .. } if text.contains("OK | text=hello draft")
    )));

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 2,
            message: Some(make_priv_msg(602, None, "slow_turn draft")),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut active_draft_id = None;
    for _ in 0..30 {
        sleep(Duration::from_millis(40)).await;
        if let Some(did) = env
            .tg
            .snapshot_actions()
            .await
            .iter()
            .find_map(|a| match a {
                RecordedAction::SendDraft { draft_id, .. } => Some(*draft_id),
                _ => None,
            })
        {
            active_draft_id = Some(did);
            break;
        }
    }
    let did = active_draft_id.expect("active draft_id during slow_turn");
    env.engine
        .handle_update(Update {
            update_id: 3,
            stopped_message_generation: Some(MessageGenerationStopped {
                chat: Chat {
                    id: 500,
                    kind: "private".to_owned(),
                    ..Default::default()
                },
                message_thread_id: None,
                draft_id: did,
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    env.engine.wait_until_idle(500, 0).await;
    let acts_stop = env.tg.snapshot_actions().await;
    assert!(acts_stop.iter().any(|a| matches!(
        a,
        RecordedAction::SendMessage { text, .. } if text.contains("Stopped mid-turn.")
    )));

    env.tg.clear_actions().await;
    env.tg.fail_drafts.store(true, Ordering::SeqCst);
    env.engine
        .handle_update(Update {
            update_id: 4,
            message: Some(make_priv_msg(603, None, "hello fallback")),
            ..Default::default()
        })
        .await
        .unwrap();
    sleep(Duration::from_millis(140)).await;
    env.engine.wait_until_idle(500, 0).await;
    let acts_fb = env.tg.snapshot_actions().await;
    assert!(acts_fb.iter().any(|a| matches!(
        a,
        RecordedAction::SendMessage { text, .. } if text.contains("Thinking")
    )));
    env.acp.shutdown().await;
}

#[tokio::test]
async fn e2e_settings_topics_and_compact() {
    let env = setup_test_env("settings_compact", true, true).await;
    env.engine
        .handle_update(Update {
            update_id: 1,
            message: Some(make_priv_msg(701, None, "/settings")),
            ..Default::default()
        })
        .await
        .unwrap();
    let settings_msg_id = env
        .tg
        .snapshot_actions()
        .await
        .iter()
        .find_map(|a| match a {
            RecordedAction::SendMessage {
                message_id, text, ..
            } if text.contains("<h3>⚙️ Settings</h3>") => Some(*message_id),
            _ => None,
        })
        .expect("/settings card");

    send_cb(
        &env.engine,
        2,
        settings_msg_id,
        None,
        "cb:set:menu:effort",
        None,
    )
    .await;
    send_cb(&env.engine, 3, settings_msg_id, None, "cb:sa:e:low", None).await;
    let acts = env.tg.snapshot_actions().await;
    assert!(acts.iter().any(|a| matches!(
        a,
        RecordedAction::EditMessage { message_id, text, .. }
            if *message_id == settings_msg_id && text.contains("<code>low</code>")
    )));
    send_cb(&env.engine, 4, settings_msg_id, None, "cb:close", None).await;

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 5,
            message: Some(make_priv_msg(702, None, "check high_ctx warning")),
            ..Default::default()
        })
        .await
        .unwrap();
    sleep(Duration::from_millis(140)).await;
    env.engine.wait_until_idle(500, 0).await;
    let acts_high = env.tg.snapshot_actions().await;
    assert!(acts_high.iter().any(|a| match a {
        RecordedAction::SendMessage { text, markup, .. }
        | RecordedAction::EditMessage { text, markup, .. } => {
            text.contains("⚠️ high ctx (/compact)")
                && markup
                    .as_ref()
                    .map(|m| {
                        m.inline_keyboard
                            .iter()
                            .flatten()
                            .any(|b| b.callback_data.as_deref() == Some("cb:compact"))
                    })
                    .unwrap_or(false)
        }
        _ => false,
    }));

    env.tg.clear_actions().await;
    send_cb(&env.engine, 6, 799, None, "cb:compact", None).await;
    let acts_cmp = env.tg.snapshot_actions().await;
    assert!(acts_cmp.iter().any(|a| matches!(
        a,
        RecordedAction::EditMessage { text, .. } if text.contains("Context compacted") && text.contains("e2e-sess-2")
    )));

    env.engine
        .handle_update(Update {
            update_id: 7,
            message: Some(make_priv_msg(703, None, "/project demo_proj")),
            ..Default::default()
        })
        .await
        .unwrap();
    let new_tid = env
        .tg
        .snapshot_actions()
        .await
        .iter()
        .find_map(|a| match a {
            RecordedAction::CreateTopic { thread_id, .. } => Some(*thread_id),
            _ => None,
        })
        .expect("created topic id");

    env.tg.clear_actions().await;
    env.engine
        .handle_update(Update {
            update_id: 8,
            message: Some(make_priv_msg(704, None, "/topics")),
            ..Default::default()
        })
        .await
        .unwrap();
    let topics_msg_id = env
        .tg
        .snapshot_actions()
        .await
        .iter()
        .find_map(|a| match a {
            RecordedAction::SendMessage {
                message_id, text, ..
            } if text.contains("Topics &amp; Workspaces") => Some(*message_id),
            _ => None,
        })
        .expect("/topics card");
    send_cb(
        &env.engine,
        9,
        topics_msg_id,
        None,
        &format!("cb:topic_del_ask:{new_tid}"),
        None,
    )
    .await;
    send_cb(
        &env.engine,
        10,
        topics_msg_id,
        None,
        &format!("cb:topic_del_confirm:{new_tid}"),
        None,
    )
    .await;
    let acts_top = env.tg.snapshot_actions().await;
    assert!(acts_top.iter().any(|a| matches!(
        a,
        RecordedAction::DeleteTopic { thread_id, .. } if *thread_id == new_tid
    )));

    env.acp.shutdown().await;
}
