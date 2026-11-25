use agy_tg::acp::client::AcpClient;
use agy_tg::app::state::EngineState;
use agy_tg::config::PortAccessMode;
use agy_tg::config::{AgyConfig, AppConfig, InstaboxConfig, StorageConfig, TelegramConfig};
use agy_tg::error::AppError;
use agy_tg::instabox::activity::{
    CpuRateTracker, LeaseAction, LeasePhase, LeasePolicy, MaxRunObservation, MaxRunTracker,
    WorkSignals, decide_lease_action, parse_proc_stat_line, run_lease_keeper,
};
use agy_tg::instabox::api::{InstaboxApi, InstaboxApiError, MachineRunInfo};
use agy_tg::instabox::port::extract_base_url_from_publish_json;
use agy_tg::security::{AccessGuard, SecretRedactor};
use agy_tg::storage::Storage;
use agy_tg::telegram::api::TelegramApi;
use agy_tg::telegram::types::*;
use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc, watch};
use tokio::time::{Duration, Instant};

fn test_policy() -> LeasePolicy {
    LeasePolicy {
        lease_ttl: Duration::from_secs(300),
        renew_interval: Duration::from_secs(120),
        idle_grace: Duration::from_secs(180),
        cpu_busy_ticks_per_min: 30,
        max_lease_duration: Duration::from_secs(8 * 3600),
        max_run_warning_mins: 10,
    }
}

#[test]
fn test_decide_lease_all_six_work_signals_and_intervals() {
    let policy = test_policy();
    let t0 = Instant::now();
    let mut phase = LeasePhase::Released;

    assert_eq!(
        decide_lease_action(t0, &WorkSignals::default(), &mut phase, &policy),
        LeaseAction::Noop
    );

    let sig_turn = WorkSignals {
        active_turns: 1,
        ..Default::default()
    };
    assert_eq!(
        decide_lease_action(t0, &sig_turn, &mut phase, &policy),
        LeaseAction::Acquire
    );
    assert!(matches!(
        phase,
        LeasePhase::Held {
            reason: "active turn",
            ..
        }
    ));

    let t60 = t0 + Duration::from_secs(60);
    assert_eq!(
        decide_lease_action(t60, &sig_turn, &mut phase, &policy),
        LeaseAction::Noop
    );

    let t120 = t0 + Duration::from_secs(120);
    let sig_acp_subagent = WorkSignals {
        last_acp_event_age_secs: Some(15),
        ..Default::default()
    };
    assert_eq!(
        decide_lease_action(t120, &sig_acp_subagent, &mut phase, &policy),
        LeaseAction::Renew
    );
    assert!(matches!(
        phase,
        LeasePhase::Held {
            reason: "acp stream",
            ..
        }
    ));

    let sig_cpu = WorkSignals {
        cpu_ticks_per_min: 42,
        ..Default::default()
    };
    assert_eq!(sig_cpu.busy_reason(&policy), Some("agy cpu"));
    let sig_child = WorkSignals {
        active_child_procs: 1,
        ..Default::default()
    };
    assert_eq!(sig_child.busy_reason(&policy), Some("child process"));
    let sig_perm = WorkSignals {
        pending_permissions: 1,
        ..Default::default()
    };
    assert_eq!(sig_perm.busy_reason(&policy), Some("pending permission"));
    let sig_bridge = WorkSignals {
        active_bridge_jobs: 1,
        ..Default::default()
    };
    assert_eq!(sig_bridge.busy_reason(&policy), Some("bridge job"));
}

#[test]
fn test_decide_lease_grace_180s_and_8h_cap_no_reacquire_loop() {
    let policy = test_policy();
    let t0 = Instant::now();
    let mut phase = LeasePhase::Released;
    let busy = WorkSignals {
        active_turns: 1,
        ..Default::default()
    };
    assert_eq!(
        decide_lease_action(t0, &busy, &mut phase, &policy),
        LeaseAction::Acquire
    );

    let idle = WorkSignals::default();
    let t10 = t0 + Duration::from_secs(10);
    assert_eq!(
        decide_lease_action(t10, &idle, &mut phase, &policy),
        LeaseAction::Noop
    );
    assert!(matches!(phase, LeasePhase::Grace { .. }));

    let t189 = t10 + Duration::from_secs(179);
    assert_eq!(
        decide_lease_action(t189, &idle, &mut phase, &policy),
        LeaseAction::Renew
    );
    assert!(matches!(phase, LeasePhase::Grace { .. }));

    let t190 = t10 + Duration::from_secs(180);
    assert_eq!(
        decide_lease_action(t190, &idle, &mut phase, &policy),
        LeaseAction::Release
    );
    assert_eq!(phase, LeasePhase::Released);

    let start2 = t190 + Duration::from_secs(5);
    assert_eq!(
        decide_lease_action(start2, &busy, &mut phase, &policy),
        LeaseAction::Acquire
    );
    let at_cap = start2 + Duration::from_secs(8 * 3600);
    assert_eq!(
        decide_lease_action(at_cap, &busy, &mut phase, &policy),
        LeaseAction::ReleaseCapReached
    );
    assert_eq!(phase, LeasePhase::CapReached);

    let after_cap = at_cap + Duration::from_secs(15);
    assert_eq!(
        decide_lease_action(after_cap, &busy, &mut phase, &policy),
        LeaseAction::Noop
    );
    assert_eq!(phase, LeasePhase::CapReached);

    assert_eq!(
        decide_lease_action(
            after_cap + Duration::from_secs(15),
            &idle,
            &mut phase,
            &policy
        ),
        LeaseAction::Noop
    );
    assert_eq!(phase, LeasePhase::Released);
}

#[test]
fn test_proc_stat_parser_cpu_tracker_max_run_and_port_json() {
    let line =
        "4210 (Web Content (1)) S 100 4210 4210 0 -1 4194304 100 0 0 0 250 50 0 0 20 0 4 0 12345";
    let (pid, ppid, ticks) = parse_proc_stat_line(line).unwrap();
    assert_eq!(pid, 4210);
    assert_eq!(ppid, 100);
    assert_eq!(ticks, 300);

    let mut tracker = CpuRateTracker::default();
    let base = Instant::now();
    assert_eq!(tracker.record_sample(base, Some(100), 500), 0);
    assert_eq!(
        tracker.record_sample(base + Duration::from_secs(15), Some(100), 545),
        45
    );
    assert_eq!(
        tracker.record_sample(base + Duration::from_secs(90), Some(100), 550),
        5
    );

    let mut mr = MaxRunTracker::default();
    let started = Utc.with_ymd_and_hms(2026, 11, 25, 0, 0, 0).unwrap();
    assert_eq!(
        mr.observe(
            started + chrono::Duration::minutes(100),
            120,
            Some(started),
            10
        ),
        MaxRunObservation::None
    );
    let warn_time = started + chrono::Duration::minutes(472);
    assert_eq!(
        mr.observe(warn_time, 480, Some(started), 10),
        MaxRunObservation::WarningDue {
            run_started_at: started,
            remaining_mins: 8
        }
    );
    assert_eq!(
        mr.observe(
            warn_time + chrono::Duration::minutes(2),
            480,
            Some(started),
            10
        ),
        MaxRunObservation::None
    );
    let started2 = started + chrono::Duration::hours(9);
    assert_eq!(
        mr.observe(
            started2 + chrono::Duration::minutes(5),
            120,
            Some(started2),
            10
        ),
        MaxRunObservation::ResumedNewRun {
            run_started_at: started2
        }
    );

    let priv_json = r#"{"access":"private","url":"https://8787-x.instabox.tech","tokenUrl":"https://8787-x.instabox.tech?_token=ibp_1234567890"}"#;
    assert_eq!(
        extract_base_url_from_publish_json(priv_json, PortAccessMode::Private).unwrap(),
        Some("https://8787-x.instabox.tech?_token=ibp_1234567890".to_owned())
    );
    let priv_rotated_empty = r#"{"access":"private","url":"https://8787-x.instabox.tech"}"#;
    assert_eq!(
        extract_base_url_from_publish_json(priv_rotated_empty, PortAccessMode::Private).unwrap(),
        None
    );
}

struct MockInstaboxApi {
    put_results: Mutex<VecDeque<Result<(), InstaboxApiError>>>,
    delete_results: Mutex<VecDeque<Result<(), InstaboxApiError>>>,
    calls: Mutex<Vec<String>>,
    machine_info: Mutex<MachineRunInfo>,
}

impl MockInstaboxApi {
    fn new(
        puts: Vec<Result<(), InstaboxApiError>>,
        deletes: Vec<Result<(), InstaboxApiError>>,
    ) -> Self {
        Self {
            put_results: Mutex::new(puts.into()),
            delete_results: Mutex::new(deletes.into()),
            calls: Mutex::new(Vec::new()),
            machine_info: Mutex::new(MachineRunInfo {
                state: "running".to_owned(),
                max_run_minutes: 120,
                run_started_at: Some(Utc::now()),
                auto_suspend_after_seconds: Some(1800),
            }),
        }
    }

    async fn calls(&self) -> Vec<String> {
        self.calls.lock().await.clone()
    }
}

#[async_trait]
impl InstaboxApi for MockInstaboxApi {
    async fn put_activity_lease(
        &self,
        task_id: &str,
        ttl_secs: u64,
    ) -> Result<(), InstaboxApiError> {
        self.calls
            .lock()
            .await
            .push(format!("PUT:{task_id}:{ttl_secs}"));
        self.put_results.lock().await.pop_front().unwrap_or(Ok(()))
    }

    async fn delete_activity_lease(&self, task_id: &str) -> Result<(), InstaboxApiError> {
        self.calls.lock().await.push(format!("DELETE:{task_id}"));
        self.delete_results
            .lock()
            .await
            .pop_front()
            .unwrap_or(Ok(()))
    }

    async fn get_machine(&self) -> Result<MachineRunInfo, InstaboxApiError> {
        self.calls.lock().await.push("GET_MACHINE".to_owned());
        Ok(self.machine_info.lock().await.clone())
    }
}

struct NotifyTgApi {
    sent_texts: Mutex<Vec<String>>,
}

impl NotifyTgApi {
    fn new() -> Self {
        Self {
            sent_texts: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl TelegramApi for NotifyTgApi {
    async fn get_me(&self) -> Result<User, AppError> {
        Ok(User::default())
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
        self.sent_texts
            .lock()
            .await
            .push(params.rich_message.html.unwrap_or_default());
        Ok(Message {
            message_id: 99,
            chat: Chat {
                id: params.chat_id,
                kind: "private".to_owned(),
                ..Default::default()
            },
            ..Default::default()
        })
    }
    async fn edit_rich_message(
        &self,
        _params: EditRichMessageParams,
    ) -> Result<Option<Message>, AppError> {
        Ok(None)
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
        Ok(ForumTopic::default())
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
        _callback_query_id: &str,
        _text: Option<&str>,
        _show_alert: bool,
    ) -> Result<(), AppError> {
        Ok(())
    }
    async fn get_file(&self, _file_id: &str) -> Result<TelegramFile, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }
    async fn download_file(
        &self,
        _file_path: &str,
        _max_bytes: usize,
    ) -> Result<Vec<u8>, AppError> {
        Err(AppError::Config("unused".to_owned()))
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
        Err(AppError::Config("unused".to_owned()))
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
        Err(AppError::Config("unused".to_owned()))
    }
    async fn send_video(&self, _req: SendFileRequest) -> Result<Message, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }
    async fn send_audio(&self, _req: SendFileRequest) -> Result<Message, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }
    async fn send_voice(&self, _req: SendFileRequest) -> Result<Message, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }
    async fn send_animation(&self, _req: SendFileRequest) -> Result<Message, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }
    async fn set_message_reaction(
        &self,
        _chat_id: i64,
        _message_id: i64,
        _emoji: &str,
    ) -> Result<(), AppError> {
        Ok(())
    }
    async fn send_media_group(
        &self,
        _chat_id: i64,
        _thread_id: Option<i64>,
        _reply_to: Option<i64>,
        _items: Vec<MediaGroupItem>,
    ) -> Result<Vec<Message>, AppError> {
        Err(AppError::Config("unused".to_owned()))
    }
}

fn make_test_state(tag: &str, tg: Arc<NotifyTgApi>) -> (PathBuf, Arc<EngineState<NotifyTgApi>>) {
    let dir = std::env::temp_dir().join(format!(
        "agy_tg_lease_{tag}_{}_{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let cfg = AppConfig {
        telegram: TelegramConfig {
            allowed_user_ids: vec![777],
            ..Default::default()
        },
        instabox: InstaboxConfig {
            activity_lease_enabled: true,
            lease_ttl_secs: 300,
            lease_renew_secs: 60,
            idle_grace_secs: 180,
            poll_interval_secs: 10,
            ..Default::default()
        },
        agy: AgyConfig {
            default_cwd: dir.clone(),
            ..Default::default()
        },
        storage: StorageConfig {
            db_path: dir.join("state.db"),
            ..Default::default()
        },
        ..Default::default()
    };
    let redactor = Arc::new(SecretRedactor::default());
    let guard = AccessGuard::from_config(&cfg.telegram).unwrap();
    let storage = Storage::open(&cfg.storage.db_path).unwrap();
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let acp = Arc::new(AcpClient::new(
        cfg.agy.clone(),
        Arc::clone(&redactor),
        ev_tx,
    ));
    (
        dir,
        Arc::new(EngineState::new(cfg, tg, acp, storage, guard, redactor)),
    )
}

#[tokio::test(start_paused = true)]
async fn test_lease_keeper_backoff_shutdown_delete_and_401_disable() {
    let tg1 = Arc::new(NotifyTgApi::new());
    let (dir1, st1) = make_test_state("ok_shutdown", Arc::clone(&tg1));
    st1.active_bridge_jobs
        .store(1, std::sync::atomic::Ordering::Relaxed);

    let api1 = Arc::new(MockInstaboxApi::new(
        vec![
            Err(InstaboxApiError::Transient("HTTP 500".to_owned())),
            Ok(()),
        ],
        vec![Ok(())],
    ));
    let (tx1, rx1) = watch::channel(false);
    let st1_run = Arc::clone(&st1);
    let api1_dyn: Arc<dyn InstaboxApi> = api1.clone();
    let handle1 = tokio::spawn(async move {
        run_lease_keeper(st1_run, api1_dyn, rx1).await;
    });

    tokio::task::yield_now().await;
    for _ in 0..3 {
        tokio::time::advance(Duration::from_secs(10)).await;
        tokio::task::yield_now().await;
    }
    let calls1 = api1.calls().await;
    assert!(calls1.iter().filter(|c| c.starts_with("PUT:")).count() >= 2);
    assert_eq!(st1.lease_status.lock().await.phase, "held");

    let _ = tx1.send(true);
    handle1.await.unwrap();
    let calls_after = api1.calls().await;
    assert!(calls_after.iter().any(|c| c == "DELETE:agy-tg-work"));

    let tg2 = Arc::new(NotifyTgApi::new());
    let (dir2, st2) = make_test_state("401_disable", Arc::clone(&tg2));
    st2.active_bridge_jobs
        .store(1, std::sync::atomic::Ordering::Relaxed);
    let api2 = Arc::new(MockInstaboxApi::new(
        vec![Err(InstaboxApiError::Unauthorized)],
        vec![],
    ));
    let (tx2, rx2) = watch::channel(false);
    let st2_run = Arc::clone(&st2);
    let api2_dyn: Arc<dyn InstaboxApi> = api2.clone();
    let handle2 = tokio::spawn(async move {
        run_lease_keeper(st2_run, api2_dyn, rx2).await;
    });

    tokio::task::yield_now().await;
    for _ in 0..4 {
        tokio::time::advance(Duration::from_secs(10)).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(st2.lease_status.lock().await.phase, "disabled");
    assert_eq!(tg2.sent_texts.lock().await.len(), 1);
    assert_eq!(
        api2.calls()
            .await
            .iter()
            .filter(|c| c.starts_with("PUT:"))
            .count(),
        1
    );

    let _ = tx2.send(true);
    handle2.await.unwrap();
    let _ = fs::remove_dir_all(&dir1);
    let _ = fs::remove_dir_all(&dir2);
}
