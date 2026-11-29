use crate::acp::auth::file_len_or_zero;
use crate::acp::protocol::*;
use crate::config::{AgyConfig, PermissionPolicy};
use crate::error::AppError;
use crate::security::SecretRedactor;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, RwLock, mpsc, oneshot};
use tokio::time::{Duration, timeout};
use tracing::{debug, info, warn};

#[derive(Debug, Clone)]
pub enum AcpEvent {
    SessionUpdate {
        acp_gen: u64,
        session_id: String,
        update: SessionUpdate,
    },
    PermissionRequest {
        acp_gen: u64,
        rpc_id: Value,
        params: RequestPermissionParams,
    },
    ProcessExited {
        acp_gen: u64,
        reason: String,
    },
}

type PendingRpcMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>>;

struct ActiveConnection {
    conn_gen: u64,
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: PendingRpcMap,
    alive: Arc<AtomicBool>,
}

pub struct AcpClient {
    config: RwLock<AgyConfig>,
    redactor: Arc<SecretRedactor>,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
    next_id: AtomicU64,
    conn_gen: AtomicU64,
    lifecycle_lock: Mutex<()>,
    conn: Mutex<Option<ActiveConnection>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    init_info: RwLock<Option<InitializeResult>>,
    log_start_offset: AtomicU64,
    child_pid: Arc<AtomicU32>,
}

impl AcpClient {
    pub fn new(
        config: AgyConfig,
        redactor: Arc<SecretRedactor>,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
    ) -> Self {
        Self {
            config: RwLock::new(config),
            redactor,
            event_tx,
            next_id: AtomicU64::new(1),
            conn_gen: AtomicU64::new(0),
            lifecycle_lock: Mutex::new(()),
            conn: Mutex::new(None),
            stderr_tail: Arc::new(Mutex::new(VecDeque::with_capacity(64))),
            init_info: RwLock::new(None),
            log_start_offset: AtomicU64::new(0),
            child_pid: Arc::new(AtomicU32::new(0)),
        }
    }

    pub fn generation(&self) -> u64 {
        self.conn_gen.load(Ordering::SeqCst)
    }

    pub async fn current_policy(&self) -> PermissionPolicy {
        self.config.read().await.permission_policy
    }

    pub async fn connect_and_initialize(&self) -> Result<InitializeResult, AppError> {
        let _lifecycle = self.lifecycle_lock.lock().await;
        self.connect_and_initialize_locked().await
    }

    async fn connect_and_initialize_locked(&self) -> Result<InitializeResult, AppError> {
        self.spawn_process_locked().await?;
        let params = InitializeParams {
            protocol_version: 1,
            client_capabilities: json!({
                "_meta": { "terminal-auth": true }
            }),
            client_info: ClientInfo {
                name: "agy-tg".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        };
        let init: InitializeResult = match self
            .call("initialize", params, Duration::from_secs(20))
            .await
        {
            Ok(i) => i,
            Err(e) => {
                self.shutdown_locked().await;
                return Err(e);
            }
        };
        *self.init_info.write().await = Some(init.clone());
        info!(
            agent = %init.agent_info.name,
            version = %init.agent_info.version,
            "connected to agy acp"
        );
        Ok(init)
    }

    pub async fn ensure_connected(&self) -> Result<(), AppError> {
        if self.is_alive().await {
            return Ok(());
        }
        let _lifecycle = self.lifecycle_lock.lock().await;
        if self.is_alive().await {
            return Ok(());
        }
        let mut backoff_ms = 250u64;
        let mut last_err = None;
        for _ in 0..3 {
            match self.connect_and_initialize_locked().await {
                Ok(_) => return Ok(()),
                Err(e) => {
                    last_err = Some(e);
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    backoff_ms *= 2;
                }
            }
        }
        Err(last_err
            .unwrap_or_else(|| AppError::AcpDisconnected("failed to start agy acp".to_owned())))
    }

    pub async fn is_alive(&self) -> bool {
        let guard = self.conn.lock().await;
        match &*guard {
            Some(c) => c.alive.load(Ordering::SeqCst),
            None => false,
        }
    }

    pub async fn restart_with_policy(
        &self,
        policy: PermissionPolicy,
    ) -> Result<InitializeResult, AppError> {
        let _lifecycle = self.lifecycle_lock.lock().await;
        {
            let mut cfg = self.config.write().await;
            cfg.permission_policy = policy;
        }
        self.shutdown_locked().await;
        self.connect_and_initialize_locked().await
    }

    pub fn child_pid(&self) -> Option<u32> {
        let pid = self.child_pid.load(Ordering::Relaxed);
        if pid == 0 { None } else { Some(pid) }
    }

    pub async fn shutdown(&self) {
        let _lifecycle = self.lifecycle_lock.lock().await;
        self.shutdown_locked().await;
    }

    async fn shutdown_locked(&self) {
        self.child_pid.store(0, Ordering::SeqCst);
        let existing = self.conn.lock().await.take();
        if let Some(mut c) = existing {
            c.alive.store(false, Ordering::SeqCst);
            let _ = c.child.kill().await;
        }
    }

    pub async fn new_session_with_gen(
        &self,
        cwd: &Path,
        extra_dirs: &[PathBuf],
        system_prompt_append: &str,
        mcp_servers: Vec<Value>,
    ) -> Result<(NewSessionResult, u64), AppError> {
        self.ensure_connected().await?;
        let meta = if system_prompt_append.trim().is_empty() {
            None
        } else {
            Some(json!({
                "antigravity": {
                    "systemPrompt": {
                        "append": system_prompt_append
                    }
                }
            }))
        };
        let params = NewSessionParams {
            cwd: cwd.to_string_lossy().into_owned(),
            mcp_servers,
            additional_directories: extra_dirs
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            meta,
        };
        self.call_with_gen("session/new", params, Duration::from_secs(30))
            .await
    }

    pub async fn new_session(
        &self,
        cwd: &Path,
        extra_dirs: &[PathBuf],
        system_prompt_append: &str,
        mcp_servers: Vec<Value>,
    ) -> Result<NewSessionResult, AppError> {
        let (res, _) = self
            .new_session_with_gen(cwd, extra_dirs, system_prompt_append, mcp_servers)
            .await?;
        Ok(res)
    }

    pub async fn list_sessions(&self) -> Result<ListSessionsResult, AppError> {
        self.ensure_connected().await?;
        self.call("session/list", json!({}), Duration::from_secs(15))
            .await
    }

    pub async fn resume_session_with_gen(
        &self,
        session_id: &str,
        cwd: &Path,
        mcp_servers: Vec<Value>,
    ) -> Result<(NewSessionResult, u64), AppError> {
        self.ensure_connected().await?;
        let params = ResumeSessionParams {
            session_id: session_id.to_owned(),
            cwd: cwd.to_string_lossy().into_owned(),
            mcp_servers,
        };
        match self
            .call_with_gen("session/resume", params.clone(), Duration::from_secs(45))
            .await
        {
            Ok(res) => Ok(res),
            Err(AppError::AcpRpc { code: -32601, .. }) => {
                self.call_with_gen("session/load", params, Duration::from_secs(45))
                    .await
            }
            Err(e) => Err(e),
        }
    }

    pub async fn resume_session(
        &self,
        session_id: &str,
        cwd: &Path,
        mcp_servers: Vec<Value>,
    ) -> Result<NewSessionResult, AppError> {
        let (res, _) = self
            .resume_session_with_gen(session_id, cwd, mcp_servers)
            .await?;
        Ok(res)
    }

    pub async fn close_session(&self, session_id: &str) -> Result<(), AppError> {
        if !self.is_alive().await {
            return Ok(());
        }
        let _: Value = self
            .call(
                "session/close",
                CloseSessionParams {
                    session_id: session_id.to_owned(),
                },
                Duration::from_secs(10),
            )
            .await?;
        Ok(())
    }

    pub async fn prompt(
        &self,
        session_id: &str,
        prompt: Vec<ContentBlock>,
    ) -> Result<PromptResult, AppError> {
        self.ensure_connected().await?;
        self.call(
            "session/prompt",
            PromptParams {
                session_id: session_id.to_owned(),
                prompt,
            },
            Duration::from_secs(3600),
        )
        .await
    }

    pub async fn set_config_option(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<SetConfigOptionResult, AppError> {
        self.ensure_connected().await?;
        self.call(
            "session/set_config_option",
            SetConfigOptionParams {
                session_id: session_id.to_owned(),
                config_id: config_id.to_owned(),
                value: value.to_owned(),
            },
            Duration::from_secs(15),
        )
        .await
    }

    pub async fn set_mode(&self, session_id: &str, mode_id: &str) -> Result<(), AppError> {
        self.ensure_connected().await?;
        let _: Value = self
            .call(
                "session/set_mode",
                SetModeParams {
                    session_id: session_id.to_owned(),
                    mode_id: mode_id.to_owned(),
                },
                Duration::from_secs(15),
            )
            .await?;
        Ok(())
    }

    pub async fn cancel(&self, session_id: &str) -> Result<(), AppError> {
        self.notify(
            "session/cancel",
            CancelParams {
                session_id: session_id.to_owned(),
            },
        )
        .await
    }

    pub async fn respond_permission(
        &self,
        rpc_id: Value,
        outcome: PermissionOutcome,
    ) -> Result<(), AppError> {
        let resp = RpcResponse {
            jsonrpc: "2.0",
            id: rpc_id,
            result: RequestPermissionResponse { outcome },
        };
        let line = serde_json::to_string(&resp)?;
        self.write_raw_line(&line).await
    }

    pub async fn respond_permission_for_gen(
        &self,
        expected_gen: u64,
        rpc_id: Value,
        outcome: PermissionOutcome,
    ) -> Result<(), AppError> {
        let resp = RpcResponse {
            jsonrpc: "2.0",
            id: rpc_id,
            result: RequestPermissionResponse { outcome },
        };
        let line = serde_json::to_string(&resp)?;
        let stdin = {
            let guard = self.conn.lock().await;
            let active = guard
                .as_ref()
                .ok_or_else(|| AppError::AcpDisconnected("not connected".to_owned()))?;
            if active.conn_gen != expected_gen || !active.alive.load(Ordering::SeqCst) {
                return Err(AppError::AcpDisconnected("stale acp generation".to_owned()));
            }
            Arc::clone(&active.stdin)
        };
        let mut w = stdin.lock().await;
        w.write_all(line.as_bytes()).await?;
        w.write_all(
            b"
",
        )
        .await?;
        w.flush().await?;
        Ok(())
    }

    pub async fn logout(&self) -> Result<(), AppError> {
        self.ensure_connected().await?;
        let res: Result<Value, AppError> = self
            .call("logout", json!({}), Duration::from_secs(15))
            .await;
        match res {
            Ok(_) => Ok(()),
            Err(AppError::AcpRpc { code: -32601, .. }) => {
                let _: Value = self
                    .call("auth/logout", json!({}), Duration::from_secs(15))
                    .await?;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    pub async fn agent_info(&self) -> Option<AgentInfo> {
        self.init_info
            .read()
            .await
            .as_ref()
            .map(|i| i.agent_info.clone())
    }

    pub async fn auth_methods(&self) -> Vec<AuthMethod> {
        self.init_info
            .read()
            .await
            .as_ref()
            .map(|i| i.auth_methods.clone())
            .unwrap_or_default()
    }

    pub async fn acp_log_path(&self) -> PathBuf {
        self.config.read().await.acp_log_file.clone()
    }

    pub async fn acp_log_offset(&self) -> u64 {
        let path = self.acp_log_path().await;
        file_len_or_zero(&path)
    }

    pub fn acp_process_log_start_offset(&self) -> u64 {
        self.log_start_offset.load(Ordering::Relaxed)
    }

    pub async fn recent_stderr(&self) -> Vec<String> {
        self.stderr_tail.lock().await.iter().cloned().collect()
    }

    async fn spawn_process_locked(&self) -> Result<(), AppError> {
        self.shutdown_locked().await;
        let cfg = self.config.read().await.clone();
        if let Some(parent) = cfg.acp_log_file.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        if file_len_or_zero(&cfg.acp_log_file) > 10 * 1024 * 1024 {
            let rotated = PathBuf::from(format!("{}.1", cfg.acp_log_file.display()));
            let _ = std::fs::rename(&cfg.acp_log_file, rotated);
        }
        let _ = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&cfg.acp_log_file);
        self.log_start_offset
            .store(file_len_or_zero(&cfg.acp_log_file), Ordering::Relaxed);
        let conn_gen = self.conn_gen.fetch_add(1, Ordering::SeqCst) + 1;

        let mut cmd = Command::new(&cfg.binary);
        crate::security::strip_child_env(&mut cmd);
        cmd.arg("acp");
        cmd.arg("--log-file").arg(&cfg.acp_log_file);
        if cfg.permission_policy == PermissionPolicy::Full {
            cmd.arg("--dangerously-skip-permissions");
        }
        if cfg.sandbox {
            cmd.arg("--sandbox");
        }
        if cfg.process_per_session {
            cmd.arg("--process-per-session");
        }
        for dir in &cfg.extra_dirs {
            cmd.arg("--add-dir").arg(dir);
        }

        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                AppError::AcpDisconnected(format!("failed to spawn {}: {e}", cfg.binary.display()))
            })?;
        let spawned_pid = child.id().unwrap_or(0);
        self.child_pid.store(spawned_pid, Ordering::SeqCst);

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AppError::AcpDisconnected("missing acp stdin".to_owned()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AppError::AcpDisconnected("missing acp stdout".to_owned()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| AppError::AcpDisconnected("missing acp stderr".to_owned()))?;

        let pending: PendingRpcMap = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));

        let reader_pending = Arc::clone(&pending);
        let reader_alive = Arc::clone(&alive);
        let reader_pid = Arc::clone(&self.child_pid);
        let reader_tx = self.event_tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<IncomingWireMessage>(trimmed) {
                    Ok(msg) => {
                        if let Some(method) = msg.method {
                            if let Some(rpc_id) = msg.id {
                                if method == "session/request_permission" {
                                    let params = msg
                                        .params
                                        .and_then(|v| {
                                            serde_json::from_value::<RequestPermissionParams>(v)
                                                .ok()
                                        })
                                        .unwrap_or_default();
                                    let _ = reader_tx.send(AcpEvent::PermissionRequest {
                                        acp_gen: conn_gen,
                                        rpc_id,
                                        params,
                                    });
                                } else {
                                    debug!(%method, "unhandled server-to-client rpc request");
                                }
                            } else if method == "session/update"
                                && let Some(params_val) = msg.params
                                && let Ok(notif) =
                                    serde_json::from_value::<SessionUpdateNotification>(params_val)
                                && let Some(update) = notif.update
                            {
                                let _ = reader_tx.send(AcpEvent::SessionUpdate {
                                    acp_gen: conn_gen,
                                    session_id: notif.session_id,
                                    update,
                                });
                            }
                        } else if let Some(id_val) = msg.id
                            && let Some(id_num) = id_val.as_u64()
                        {
                            let tx = reader_pending.lock().await.remove(&id_num);
                            if let Some(sender) = tx {
                                if let Some(err) = msg.error {
                                    let _ = sender.send(Err(err));
                                } else {
                                    let _ = sender.send(Ok(msg.result.unwrap_or(Value::Null)));
                                }
                            }
                        }
                    }
                    Err(e) => {
                        warn!(error = %e, "ignoring malformed acp stdout line");
                    }
                }
            }
            if spawned_pid != 0 {
                let _ =
                    reader_pid.compare_exchange(spawned_pid, 0, Ordering::SeqCst, Ordering::SeqCst);
            }
            reader_alive.store(false, Ordering::SeqCst);
            let mut map = reader_pending.lock().await;
            for (_, sender) in map.drain() {
                let _ = sender.send(Err(RpcError {
                    code: -32099,
                    message: "acp stdout closed".to_owned(),
                    data: None,
                }));
            }
            let _ = reader_tx.send(AcpEvent::ProcessExited {
                acp_gen: conn_gen,
                reason: "agy acp stdout closed".to_owned(),
            });
        });

        let stderr_tail = Arc::clone(&self.stderr_tail);
        let redactor = Arc::clone(&self.redactor);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let clean = redactor.redact(&line);
                if !clean.trim().is_empty() {
                    debug!(stderr = %clean, "agy acp stderr");
                    let mut tail = stderr_tail.lock().await;
                    if tail.len() >= 64 {
                        tail.pop_front();
                    }
                    tail.push_back(clean);
                }
            }
        });

        let active = ActiveConnection {
            conn_gen,
            child,
            stdin: Arc::new(Mutex::new(stdin)),
            pending,
            alive,
        };
        *self.conn.lock().await = Some(active);
        Ok(())
    }

    async fn call<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &'static str,
        params: P,
        wait: Duration,
    ) -> Result<R, AppError> {
        let (res, _) = self.call_with_gen(method, params, wait).await?;
        Ok(res)
    }

    async fn call_with_gen<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &'static str,
        params: P,
        wait: Duration,
    ) -> Result<(R, u64), AppError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let req = RpcRequest {
            jsonrpc: "2.0",
            id,
            method,
            params,
        };
        let line = serde_json::to_string(&req)?;
        let (tx, rx) = oneshot::channel();

        let (stdin, pending, conn_gen) = {
            let guard = self.conn.lock().await;
            let active = guard
                .as_ref()
                .ok_or_else(|| AppError::AcpDisconnected("not connected".to_owned()))?;
            if !active.alive.load(Ordering::SeqCst) {
                return Err(AppError::AcpDisconnected("process exited".to_owned()));
            }
            (
                Arc::clone(&active.stdin),
                Arc::clone(&active.pending),
                active.conn_gen,
            )
        };

        pending.lock().await.insert(id, tx);
        {
            let mut w = stdin.lock().await;
            if let Err(e) = w.write_all(line.as_bytes()).await {
                pending.lock().await.remove(&id);
                return Err(AppError::AcpDisconnected(e.to_string()));
            }
            if let Err(e) = w.write_all(b"\n").await {
                pending.lock().await.remove(&id);
                return Err(AppError::AcpDisconnected(e.to_string()));
            }
            if let Err(e) = w.flush().await {
                pending.lock().await.remove(&id);
                return Err(AppError::AcpDisconnected(e.to_string()));
            }
        }

        let outcome = match timeout(wait, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => {
                return Err(AppError::AcpDisconnected(
                    "response channel dropped".to_owned(),
                ));
            }
            Err(_) => {
                pending.lock().await.remove(&id);
                return Err(AppError::AcpRpc {
                    code: -32001,
                    message: format!("rpc timeout on {method}"),
                });
            }
        };

        match outcome {
            Ok(val) => serde_json::from_value::<R>(val)
                .map(|r| (r, conn_gen))
                .map_err(AppError::Json),
            Err(err) => {
                if err.code == -32099 {
                    return Err(AppError::AcpDisconnected(err.message));
                }
                if err.code == -32000 && err.message.to_ascii_lowercase().contains("authentication")
                {
                    return Err(AppError::AuthRequired);
                }
                Err(AppError::AcpRpc {
                    code: err.code,
                    message: err.message,
                })
            }
        }
    }

    async fn notify<P: Serialize>(&self, method: &'static str, params: P) -> Result<(), AppError> {
        let note = RpcNotification {
            jsonrpc: "2.0",
            method,
            params,
        };
        let line = serde_json::to_string(&note)?;
        self.write_raw_line(&line).await
    }

    async fn write_raw_line(&self, line: &str) -> Result<(), AppError> {
        let stdin = {
            let guard = self.conn.lock().await;
            let active = guard
                .as_ref()
                .ok_or_else(|| AppError::AcpDisconnected("not connected".to_owned()))?;
            Arc::clone(&active.stdin)
        };
        let mut w = stdin.lock().await;
        w.write_all(line.as_bytes()).await?;
        w.write_all(b"\n").await?;
        w.flush().await?;
        Ok(())
    }
}
