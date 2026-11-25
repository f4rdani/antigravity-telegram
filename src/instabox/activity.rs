use crate::app::auth_flow::send_html;
use crate::app::state::{EngineState, LeaseStatusSnapshot};
use crate::config::InstaboxConfig;
use crate::instabox::api::{InstaboxApi, InstaboxApiError};
use crate::telegram::api::TelegramApi;
use chrono::{DateTime, Utc};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Duration, Instant};
use tracing::{error, info, warn};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeasePolicy {
    pub lease_ttl: Duration,
    pub renew_interval: Duration,
    pub idle_grace: Duration,
    pub cpu_busy_ticks_per_min: u64,
    pub max_lease_duration: Duration,
    pub max_run_warning_mins: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkSignals {
    pub active_turns: usize,
    pub last_acp_event_age_secs: Option<u64>,
    pub cpu_ticks_per_min: u64,
    pub active_child_procs: usize,
    pub pending_permissions: usize,
    pub active_bridge_jobs: usize,
}

impl WorkSignals {
    pub fn busy_reason(&self, policy: &LeasePolicy) -> Option<&'static str> {
        if self.active_turns > 0 {
            return Some("active turn");
        }
        if let Some(age) = self.last_acp_event_age_secs
            && age <= policy.idle_grace.as_secs()
        {
            return Some("acp stream");
        }
        if self.cpu_ticks_per_min >= policy.cpu_busy_ticks_per_min {
            return Some("agy cpu");
        }
        if self.active_child_procs > 0 {
            return Some("child process");
        }
        if self.pending_permissions > 0 {
            return Some("pending permission");
        }
        if self.active_bridge_jobs > 0 {
            return Some("bridge job");
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeasePhase {
    Released,
    Held {
        acquired_at: Instant,
        last_renewed_at: Instant,
        reason: &'static str,
    },
    Grace {
        acquired_at: Instant,
        last_renewed_at: Instant,
        idle_since: Instant,
    },
    CapReached,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseAction {
    Noop,
    Acquire,
    Renew,
    Release,
    ReleaseCapReached,
}

pub fn decide_lease_action(
    now: Instant,
    signals: &WorkSignals,
    phase: &mut LeasePhase,
    policy: &LeasePolicy,
) -> LeaseAction {
    if matches!(phase, LeasePhase::Disabled) {
        return LeaseAction::Noop;
    }

    if let Some(reason) = signals.busy_reason(policy) {
        match *phase {
            LeasePhase::Released => {
                *phase = LeasePhase::Held {
                    acquired_at: now,
                    last_renewed_at: now,
                    reason,
                };
                LeaseAction::Acquire
            }
            LeasePhase::Held {
                acquired_at,
                last_renewed_at,
                ..
            }
            | LeasePhase::Grace {
                acquired_at,
                last_renewed_at,
                ..
            } => {
                if now.duration_since(acquired_at) >= policy.max_lease_duration {
                    *phase = LeasePhase::CapReached;
                    return LeaseAction::ReleaseCapReached;
                }
                if now.duration_since(last_renewed_at) >= policy.renew_interval {
                    *phase = LeasePhase::Held {
                        acquired_at,
                        last_renewed_at: now,
                        reason,
                    };
                    LeaseAction::Renew
                } else {
                    *phase = LeasePhase::Held {
                        acquired_at,
                        last_renewed_at,
                        reason,
                    };
                    LeaseAction::Noop
                }
            }
            LeasePhase::CapReached | LeasePhase::Disabled => LeaseAction::Noop,
        }
    } else {
        match *phase {
            LeasePhase::Released | LeasePhase::Disabled => LeaseAction::Noop,
            LeasePhase::CapReached => {
                *phase = LeasePhase::Released;
                LeaseAction::Noop
            }
            LeasePhase::Held {
                acquired_at,
                last_renewed_at,
                ..
            } => {
                if now.duration_since(acquired_at) >= policy.max_lease_duration {
                    *phase = LeasePhase::Released;
                    return LeaseAction::ReleaseCapReached;
                }
                *phase = LeasePhase::Grace {
                    acquired_at,
                    last_renewed_at,
                    idle_since: now,
                };
                if now.duration_since(last_renewed_at) >= policy.renew_interval {
                    *phase = LeasePhase::Grace {
                        acquired_at,
                        last_renewed_at: now,
                        idle_since: now,
                    };
                    LeaseAction::Renew
                } else {
                    LeaseAction::Noop
                }
            }
            LeasePhase::Grace {
                acquired_at,
                last_renewed_at,
                idle_since,
            } => {
                if now.duration_since(idle_since) >= policy.idle_grace {
                    *phase = LeasePhase::Released;
                    return LeaseAction::Release;
                }
                if now.duration_since(last_renewed_at) >= policy.renew_interval {
                    *phase = LeasePhase::Grace {
                        acquired_at,
                        last_renewed_at: now,
                        idle_since,
                    };
                    LeaseAction::Renew
                } else {
                    LeaseAction::Noop
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProcessTreeSample {
    pub total_ticks: u64,
    pub non_bridge_children: usize,
}

pub fn parse_proc_stat_line(line: &str) -> Option<(u32, u32, u64)> {
    let lparen = line.find('(')?;
    let rparen = line.rfind(')')?;
    if rparen <= lparen {
        return None;
    }
    let pid: u32 = line[..lparen].trim().parse().ok()?;
    let rest = line[rparen + 1..].split_whitespace().collect::<Vec<_>>();
    if rest.len() < 13 {
        return None;
    }
    let ppid: u32 = rest[1].parse().ok()?;
    let utime: u64 = rest[11].parse().ok()?;
    let stime: u64 = rest[12].parse().ok()?;
    Some((pid, ppid, utime.saturating_add(stime)))
}

fn is_mcp_bridge_cmdline(raw: &[u8]) -> bool {
    let args: Vec<String> = raw
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    args.iter().any(|a| a == "mcp-bridge")
}

pub fn sample_process_tree(root_pid: u32) -> ProcessTreeSample {
    let Ok(entries) = fs::read_dir(Path::new("/proc")) else {
        return ProcessTreeSample::default();
    };
    let mut stats: HashMap<u32, (u32, u64)> = HashMap::new();
    let mut children_map: HashMap<u32, Vec<u32>> = HashMap::new();
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Ok(_pid) = fname.to_string_lossy().parse::<u32>() else {
            continue;
        };
        let stat_path = entry.path().join("stat");
        let Ok(raw) = fs::read_to_string(&stat_path) else {
            continue;
        };
        if let Some((parsed_pid, ppid, ticks)) = parse_proc_stat_line(&raw) {
            stats.insert(parsed_pid, (ppid, ticks));
            children_map.entry(ppid).or_default().push(parsed_pid);
        }
    }
    let Some((_, root_ticks)) = stats.get(&root_pid).copied() else {
        return ProcessTreeSample::default();
    };
    let mut total_ticks = root_ticks;
    let mut non_bridge_children = 0usize;
    let mut queue = VecDeque::new();
    if let Some(kids) = children_map.get(&root_pid) {
        queue.extend(kids.iter().copied());
    }
    let mut visited = Vec::new();
    visited.push(root_pid);
    while let Some(pid) = queue.pop_front() {
        if visited.contains(&pid) {
            continue;
        }
        visited.push(pid);
        if let Some((_, t)) = stats.get(&pid).copied() {
            total_ticks = total_ticks.saturating_add(t);
        }
        let cmdline_path = Path::new("/proc").join(pid.to_string()).join("cmdline");
        let is_bridge = fs::read(&cmdline_path)
            .map(|bytes| is_mcp_bridge_cmdline(&bytes))
            .unwrap_or(false);
        if !is_bridge {
            non_bridge_children += 1;
        }
        if let Some(kids) = children_map.get(&pid) {
            queue.extend(kids.iter().copied());
        }
    }
    ProcessTreeSample {
        total_ticks,
        non_bridge_children,
    }
}

#[derive(Debug, Default)]
pub struct CpuRateTracker {
    last_pid: Option<u32>,
    last_ticks: u64,
    deltas: VecDeque<(Instant, u64)>,
}

impl CpuRateTracker {
    pub fn record_sample(&mut self, now: Instant, pid: Option<u32>, total_ticks: u64) -> u64 {
        let Some(p) = pid else {
            self.last_pid = None;
            self.last_ticks = 0;
            self.deltas.clear();
            return 0;
        };
        if self.last_pid != Some(p) {
            self.last_pid = Some(p);
            self.last_ticks = total_ticks;
            self.deltas.clear();
            return 0;
        }
        let delta = total_ticks.saturating_sub(self.last_ticks);
        self.last_ticks = total_ticks;
        if delta > 0 {
            self.deltas.push_back((now, delta));
        }
        let cutoff = now.checked_sub(Duration::from_secs(60));
        while let Some(&(ts, _)) = self.deltas.front() {
            if cutoff.map(|c| ts < c).unwrap_or(false) {
                self.deltas.pop_front();
            } else {
                break;
            }
        }
        self.deltas.iter().map(|(_, d)| *d).sum()
    }
}

#[derive(Debug, Clone, Default)]
pub struct MaxRunTracker {
    last_run_started_at: Option<DateTime<Utc>>,
    warned_run_started_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaxRunObservation {
    None,
    ResumedNewRun {
        run_started_at: DateTime<Utc>,
    },
    WarningDue {
        run_started_at: DateTime<Utc>,
        remaining_mins: i64,
    },
}

impl MaxRunTracker {
    pub fn observe(
        &mut self,
        now_utc: DateTime<Utc>,
        max_run_minutes: i64,
        run_started_at: Option<DateTime<Utc>>,
        warning_mins: u64,
    ) -> MaxRunObservation {
        let Some(started) = run_started_at else {
            return MaxRunObservation::None;
        };
        let mut resumed = false;
        if self.last_run_started_at != Some(started) {
            resumed = self.last_run_started_at.is_some();
            self.last_run_started_at = Some(started);
            self.warned_run_started_at = None;
        }
        if max_run_minutes >= 480 {
            let deadline = started + chrono::Duration::minutes(max_run_minutes);
            let remaining = (deadline - now_utc).num_minutes();
            if (0..=(warning_mins as i64)).contains(&remaining)
                && self.warned_run_started_at != Some(started)
            {
                self.warned_run_started_at = Some(started);
                return MaxRunObservation::WarningDue {
                    run_started_at: started,
                    remaining_mins: remaining,
                };
            }
        }
        if resumed {
            MaxRunObservation::ResumedNewRun {
                run_started_at: started,
            }
        } else {
            MaxRunObservation::None
        }
    }
}

pub fn next_backoff(current_secs: u64) -> u64 {
    if current_secs == 0 {
        5
    } else {
        (current_secs * 2).min(60)
    }
}

pub async fn execute_lease_action(
    api: &dyn InstaboxApi,
    task_id: &str,
    ttl_secs: u64,
    action: LeaseAction,
) -> Result<(), InstaboxApiError> {
    match action {
        LeaseAction::Noop => Ok(()),
        LeaseAction::Acquire | LeaseAction::Renew => {
            api.put_activity_lease(task_id, ttl_secs).await
        }
        LeaseAction::Release | LeaseAction::ReleaseCapReached => {
            api.delete_activity_lease(task_id).await
        }
    }
}

const LEASE_TASK_ID: &str = "agy-tg-work";

pub fn build_lease_policy(cfg: &InstaboxConfig) -> LeasePolicy {
    LeasePolicy {
        lease_ttl: Duration::from_secs(cfg.lease_ttl_secs.clamp(30, 3600)),
        renew_interval: Duration::from_secs(cfg.lease_renew_secs.max(10)),
        idle_grace: Duration::from_secs(cfg.idle_grace_secs.max(15)),
        cpu_busy_ticks_per_min: cfg.cpu_busy_ticks_per_min,
        max_lease_duration: Duration::from_secs(cfg.max_lease_hours.max(1) * 3600),
        max_run_warning_mins: cfg.max_run_warning_mins,
    }
}

pub async fn notify_primary_chat<T: TelegramApi + 'static>(state: &EngineState<T>, html: &str) {
    let target = {
        let turns = state.active_turns.lock().await;
        turns.keys().next().copied().map(|(cid, tk)| {
            let tid = if tk == 0 { None } else { Some(tk) };
            (cid, tid)
        })
    }
    .or_else(|| {
        state
            .config
            .telegram
            .allowed_chat_ids
            .first()
            .copied()
            .or_else(|| state.config.telegram.allowed_user_ids.first().copied())
            .map(|cid| (cid, None))
    });

    if let Some((chat_id, thread_id)) = target {
        let _ = send_html(state, chat_id, thread_id, None, html, None).await;
    }
}

pub fn format_lease_snapshot(
    phase: &LeasePhase,
    last_error: Option<&str>,
    max_run_remaining_mins: Option<i64>,
) -> LeaseStatusSnapshot {
    let now_epoch = Utc::now().timestamp();
    match phase {
        LeasePhase::Disabled => LeaseStatusSnapshot {
            enabled: false,
            phase: "disabled".to_owned(),
            held_since_epoch: None,
            reason: None,
            last_error: last_error.map(ToOwned::to_owned),
            max_run_remaining_mins,
        },
        LeasePhase::Released => LeaseStatusSnapshot {
            enabled: true,
            phase: "released".to_owned(),
            held_since_epoch: None,
            reason: None,
            last_error: last_error.map(ToOwned::to_owned),
            max_run_remaining_mins,
        },
        LeasePhase::CapReached => LeaseStatusSnapshot {
            enabled: true,
            phase: "cap_reached".to_owned(),
            held_since_epoch: None,
            reason: Some("max continuous cap reached".to_owned()),
            last_error: last_error.map(ToOwned::to_owned),
            max_run_remaining_mins,
        },
        LeasePhase::Held {
            acquired_at,
            reason,
            ..
        } => {
            let held_secs = Instant::now()
                .saturating_duration_since(*acquired_at)
                .as_secs() as i64;
            LeaseStatusSnapshot {
                enabled: true,
                phase: "held".to_owned(),
                held_since_epoch: Some(now_epoch.saturating_sub(held_secs)),
                reason: Some((*reason).to_owned()),
                last_error: last_error.map(ToOwned::to_owned),
                max_run_remaining_mins,
            }
        }
        LeasePhase::Grace { acquired_at, .. } => {
            let held_secs = Instant::now()
                .saturating_duration_since(*acquired_at)
                .as_secs() as i64;
            LeaseStatusSnapshot {
                enabled: true,
                phase: "grace".to_owned(),
                held_since_epoch: Some(now_epoch.saturating_sub(held_secs)),
                reason: Some("idle grace".to_owned()),
                last_error: last_error.map(ToOwned::to_owned),
                max_run_remaining_mins,
            }
        }
    }
}

pub fn spawn_lease_keeper<T: TelegramApi + 'static>(
    state: Arc<EngineState<T>>,
    api: Arc<dyn InstaboxApi>,
    shutdown_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        run_lease_keeper(state, api, shutdown_rx).await;
    })
}

pub async fn run_lease_keeper<T: TelegramApi + 'static>(
    state: Arc<EngineState<T>>,
    api: Arc<dyn InstaboxApi>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let cfg = state.config.instabox.clone();
    let policy = build_lease_policy(&cfg);
    let poll_dur = Duration::from_secs(cfg.poll_interval_secs.max(1));
    let ttl_secs = cfg.lease_ttl_secs.clamp(30, 3600);

    let mut phase = LeasePhase::Released;
    let mut cpu_tracker = CpuRateTracker::default();
    let mut max_run_tracker = MaxRunTracker::default();
    let mut backoff_secs = 0u64;
    let mut backoff_until: Option<Instant> = None;
    let mut last_machine_check: Option<Instant> = None;
    let mut cap_warned_this_streak = false;
    let mut auth_notified = false;
    let mut last_error: Option<String> = None;
    let mut last_remaining_mins: Option<i64> = None;

    {
        *state.lease_status.lock().await =
            format_lease_snapshot(&phase, last_error.as_deref(), last_remaining_mins);
    }

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = tokio::time::sleep(poll_dur) => {}
        }

        let now = Instant::now();
        let active_turns = {
            let t = state.active_turns.lock().await.len();
            let w = state.active_workers.lock().await.len();
            t.max(w)
        };
        let last_acp_event_age_secs = {
            let g = state.last_acp_event_at.lock().await;
            g.map(|t| now.saturating_duration_since(t).as_secs())
        };
        let agy_pid = state.acp.child_pid();
        let (cpu_ticks_per_min, active_child_procs) = match agy_pid {
            Some(pid) => {
                let sample = sample_process_tree(pid);
                let rate = cpu_tracker.record_sample(now, Some(pid), sample.total_ticks);
                (rate, sample.non_bridge_children)
            }
            None => (cpu_tracker.record_sample(now, None, 0), 0),
        };
        let pending_permissions = state.permissions.pending_count().await;
        let active_bridge_jobs = state
            .active_bridge_jobs
            .load(std::sync::atomic::Ordering::Relaxed);

        let signals = WorkSignals {
            active_turns,
            last_acp_event_age_secs,
            cpu_ticks_per_min,
            active_child_procs,
            pending_permissions,
            active_bridge_jobs,
        };
        let is_busy = signals.busy_reason(&policy).is_some();
        if !is_busy {
            cap_warned_this_streak = false;
        }

        let can_call_api = backoff_until.map(|u| now >= u).unwrap_or(true);
        let prev_phase = phase.clone();
        let action = decide_lease_action(now, &signals, &mut phase, &policy);

        if action != LeaseAction::Noop {
            if !can_call_api {
                phase = prev_phase;
            } else {
                match execute_lease_action(api.as_ref(), LEASE_TASK_ID, ttl_secs, action).await {
                    Ok(()) => {
                        backoff_secs = 0;
                        backoff_until = None;
                        last_error = None;
                        match action {
                            LeaseAction::Acquire => {
                                info!(reason = ?signals.busy_reason(&policy), "instabox activity lease acquired");
                            }
                            LeaseAction::Renew => {}
                            LeaseAction::Release => {
                                info!("instabox activity lease released after idle grace");
                            }
                            LeaseAction::ReleaseCapReached => {
                                warn!(
                                    max_hours = cfg.max_lease_hours,
                                    "instabox activity lease released at max continuous cap"
                                );
                                if !cap_warned_this_streak {
                                    cap_warned_this_streak = true;
                                    notify_primary_chat(
                                        &state,
                                        &format!(
                                            "\u{23f8}\u{fe0f} <b>Activity lease dilepas otomatis</b> setelah {} jam kerja nonstop.",
                                            cfg.max_lease_hours
                                        ),
                                    )
                                    .await;
                                }
                            }
                            LeaseAction::Noop => {}
                        }
                    }
                    Err(InstaboxApiError::Unauthorized) => {
                        phase = LeasePhase::Disabled;
                        last_error = Some("INSTABOX_API_KEY unauthorized (401/403)".to_owned());
                        error!("instabox API returned 401/403; disabling activity lease keeper");
                        if !auth_notified {
                            auth_notified = true;
                            notify_primary_chat(
                                &state,
                                "\u{26a0}\u{fe0f} <b>Instabox API key ditolak (401/403).</b> Activity lease dinonaktifkan; perbarui <code>INSTABOX_API_KEY</code> lalu restart service.",
                            )
                            .await;
                        }
                    }
                    Err(InstaboxApiError::Cooldown { retry_after }) => {
                        phase = prev_phase;
                        backoff_secs = retry_after.max(5);
                        backoff_until = Some(now + Duration::from_secs(backoff_secs));
                        last_error = Some(format!("cooldown ({retry_after}s)"));
                    }
                    Err(e) => {
                        phase = prev_phase;
                        backoff_secs = next_backoff(backoff_secs);
                        backoff_until = Some(now + Duration::from_secs(backoff_secs));
                        last_error = Some(e.to_string());
                        warn!(error = %e, backoff_secs, "instabox lease request failed; backing off");
                    }
                }
            }
        }

        let machine_due = !matches!(phase, LeasePhase::Released | LeasePhase::Disabled)
            && last_machine_check
                .map(|t| now.duration_since(t) >= Duration::from_secs(300))
                .unwrap_or(true);
        if machine_due && can_call_api {
            last_machine_check = Some(now);
            match api.get_machine().await {
                Ok(info_res) => {
                    if let Some(started) = info_res.run_started_at {
                        let deadline =
                            started + chrono::Duration::minutes(info_res.max_run_minutes.max(0));
                        last_remaining_mins = Some((deadline - Utc::now()).num_minutes());
                    }
                    match max_run_tracker.observe(
                        Utc::now(),
                        info_res.max_run_minutes,
                        info_res.run_started_at,
                        cfg.max_run_warning_mins,
                    ) {
                        MaxRunObservation::ResumedNewRun { run_started_at } => {
                            info!(%run_started_at, "detected sandbox resume / new run");
                        }
                        MaxRunObservation::WarningDue { remaining_mins, .. } => {
                            notify_primary_chat(
                                &state,
                                &format!(
                                    "\u{26a0}\u{fe0f} <b>Instabox akan mem-pause sandbox dalam ~{remaining_mins} menit</b> (batas maksimal run 8 jam Free plan). Turn yang masih berjalan bisa terpotong; setelah bangun bisa lanjut pakai tombol \u{1f504} Retry."
                                ),
                            )
                            .await;
                        }
                        MaxRunObservation::None => {}
                    }
                }
                Err(InstaboxApiError::Unauthorized) => {
                    phase = LeasePhase::Disabled;
                    last_error = Some("INSTABOX_API_KEY unauthorized (401/403)".to_owned());
                    if !auth_notified {
                        auth_notified = true;
                        notify_primary_chat(
                            &state,
                            "\u{26a0}\u{fe0f} <b>Instabox API key ditolak (401/403).</b> Activity lease dinonaktifkan; perbarui <code>INSTABOX_API_KEY</code> lalu restart service.",
                        )
                        .await;
                    }
                }
                Err(e) => {
                    warn!(error = %e, "failed checking instabox machine status");
                }
            }
        }

        *state.lease_status.lock().await =
            format_lease_snapshot(&phase, last_error.as_deref(), last_remaining_mins);
    }

    if matches!(phase, LeasePhase::Held { .. } | LeasePhase::Grace { .. }) {
        info!("releasing instabox activity lease on shutdown");
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            api.delete_activity_lease(LEASE_TASK_ID),
        )
        .await;
    }
    phase = LeasePhase::Released;
    *state.lease_status.lock().await =
        format_lease_snapshot(&phase, last_error.as_deref(), last_remaining_mins);
}
