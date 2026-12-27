//! M4-S6 service runs: the read-only `self_test` report and the run manager that
//! `stop_run` drives.
//!
//! ## No wire writes
//!
//! `self_test` is diagnostics, not actuation. It reads the newest published
//! [`TickDto`](crate::dto::TickDto) from [`AppState::store`](crate::engine::AppState)
//! and runs local policy checks. It never opens a handle, never arms, never
//! clears a latch, and never writes a duty frame — there is no `SerialIo` and no
//! `ControlIo` anywhere on its path. The reply therefore carries
//! `writes_emitted: 0` as a fact, not a promise.
//!
//! The legacy bit3 frame (`0/0/0 + 0x08`) is *not* produced here: S6's ruling is
//! that the service self-test is read-only. The downlink check below still
//! exercises [`crate::command::self_test`] locally (shape, validation,
//! synthesis immunity) without putting it on the wire.
//!
//! ## Run manager
//!
//! [`ServiceRuns`] tracks the service jobs (`self_test`, and the S7 `run_bench` /
//! `run_verify` names). Starting and finishing a run is bookkeeping only;
//! [`ServiceRuns::cancel_all`] flips each run's cancellation flag and returns at
//! once, so `stop_run` observes a job promptly even while another command holds
//! the control gate. It sends **no** all-stop or duty frame: the board's 1 s
//! link / 2 s lease fallback stays authoritative.
//!
//! S7's bench worker writes through [`crate::serial_link::SerialIo`]'s scripted
//! `apply` path (the same arm/lease/validate gates as the operator, without the
//! manual-apply auto takeover). The manager deliberately holds no I/O handle, so
//! it cannot become a second writer; `run_verify` has no write path at all.
//!
//! Status is exposed through the existing read-only `engine_mode` reply (an
//! appended `service` object) and the `self_test` / `stop_run` / `run_*` replies.
//! Each running/recent entry carries the S7 progress fields (`phase`, `progress`,
//! `frames`, `writes_emitted`, and for finished runs `ok` / `detail`). The tick
//! keeps its sixteen keys and no new command is added.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::json;

use crate::command;
use crate::dto::TickDto;
use crate::engine::now_ms;
use crate::log::{bounded, LogEvent, LogLevel, Logger};
use crate::snapshot::lock_now;

/// The freshness bound the self-test reports against. Same number the host auto
/// start gate uses for a usable telemetry frame.
pub const SELF_TEST_MAX_AGE_MS: u64 = 250;

/// How many finished runs the status keeps for the UI's result list.
pub const RECENT_RUNS: usize = 8;

/// The service jobs the run manager knows. `Bench` / `Verify` are S7's workers;
/// the manager tracks all three so `stop_run` has one semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceRunKind {
    SelfTest,
    Bench,
    Verify,
}

impl ServiceRunKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            ServiceRunKind::SelfTest => "self_test",
            ServiceRunKind::Bench => "run_bench",
            ServiceRunKind::Verify => "run_verify",
        }
    }
}

/// Per-run progress, shared between the worker and the status projection. The
/// worker is the only writer; `phase` is a small closed set (`preflight`,
/// `ramp_up`, `soak`, `ramp_down`, `baseline`, `arrival`, `sensors`,
/// `state_line`, `report`), and `progress` is 0..=100.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RunProgressDto {
    pub phase: &'static str,
    pub progress: u8,
    pub frames: u64,
    pub writes_emitted: u64,
}

impl Default for RunProgressDto {
    fn default() -> Self {
        Self {
            phase: "pending",
            progress: 0,
            frames: 0,
            writes_emitted: 0,
        }
    }
}

/// One running job. `cancel` is shared with the worker; `stop_run` only flips it.
#[derive(Clone)]
pub struct ServiceRun {
    pub id: u64,
    pub kind: ServiceRunKind,
    pub started_at_ms: u64,
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<RunProgressDto>>,
}

impl ServiceRun {
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// This run's newest progress, as the worker published it.
    pub fn progress(&self) -> RunProgressDto {
        *lock_now(&self.progress)
    }
}

/// A finished job, as the status reports it. Append-only since S6: the S7
/// fields carry the terminal phase, percent, frame/write counts and an honest
/// result line (`ok: None` means the run did not judge itself, e.g. cancelled).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FinishedRunDto {
    pub id: u64,
    pub kind: &'static str,
    /// `completed` | `cancelled` | `aborted` | `failed`.
    pub state: &'static str,
    pub started_at_ms: u64,
    pub finished_at_ms: u64,
    pub phase: &'static str,
    pub progress: u8,
    pub frames: u64,
    pub writes_emitted: u64,
    pub ok: Option<bool>,
    pub detail: String,
}

/// A running job, as the status reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunningRunDto {
    pub id: u64,
    pub kind: &'static str,
    pub started_at_ms: u64,
    pub cancel_requested: bool,
    pub phase: &'static str,
    pub progress: u8,
    pub frames: u64,
    pub writes_emitted: u64,
}

/// `engine_mode.service` — append-only, not a tick key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ServiceStatusDto {
    pub running: Vec<RunningRunDto>,
    pub recent: Vec<FinishedRunDto>,
}

#[derive(Default)]
struct RunsInner {
    next_id: u64,
    running: Vec<ServiceRun>,
    recent: VecDeque<FinishedRunDto>,
}

/// The process-wide run registry. One mutex, no I/O, no clock dependency beyond
/// `now_ms` stamps. S8 adds a logger handle: start/finish/cancel events are
/// enqueued after the run mutex is released, so a slow disk cannot delay a run.
pub struct ServiceRuns {
    inner: Mutex<RunsInner>,
    logger: Arc<Logger>,
}

impl Default for ServiceRuns {
    fn default() -> Self {
        Self::new()
    }
}

/// What one `stop_run` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CancelOutcome {
    /// Runs whose flag this call was the first to set.
    pub newly_cancelled: usize,
    /// Runs that were already asked to stop.
    pub already_stopping: usize,
}

impl CancelOutcome {
    /// The stable reason word `stop_run` answers with.
    pub const fn reason(self) -> &'static str {
        if self.newly_cancelled > 0 {
            "cancelled"
        } else if self.already_stopping > 0 {
            "already_stopping"
        } else {
            "nothing_running"
        }
    }
}

impl ServiceRuns {
    /// A manager with a disabled logger (unit tests and the no-disk gate).
    pub fn new() -> Self {
        Self::with_logger(Logger::disabled())
    }

    /// The production manager: S8 sits behind this one.
    pub fn with_logger(logger: Arc<Logger>) -> Self {
        Self {
            inner: Mutex::new(RunsInner::default()),
            logger,
        }
    }

    fn log_start(&self, run: &ServiceRun) {
        self.logger.record(
            LogEvent::info(
                "service",
                "started",
                json!({
                    "kind": run.kind.as_str(),
                    "run_id": run.id,
                    "started_at_ms": run.started_at_ms,
                }),
            ),
        );
    }

    /// Register one running job. Bookkeeping only: the caller owns the work and
    /// must call [`ServiceRuns::finish`] when it ends.
    pub fn start(&self, kind: ServiceRunKind) -> ServiceRun {
        let mut inner = lock_now(&self.inner);
        inner.next_id += 1;
        let run = ServiceRun {
            id: inner.next_id,
            kind,
            started_at_ms: now_ms(),
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Mutex::new(RunProgressDto::default())),
        };
        inner.running.push(run.clone());
        drop(inner);
        self.log_start(&run);
        run
    }

    /// Start a job only when the manager is idle. The mutex makes the test and
    /// the insertion one step, so two `run_*` commands cannot both win a slot.
    pub fn try_start(&self, kind: ServiceRunKind) -> Option<ServiceRun> {
        let mut inner = lock_now(&self.inner);
        if !inner.running.is_empty() {
            return None;
        }
        inner.next_id += 1;
        let run = ServiceRun {
            id: inner.next_id,
            kind,
            started_at_ms: now_ms(),
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Mutex::new(RunProgressDto::default())),
        };
        inner.running.push(run.clone());
        drop(inner);
        self.log_start(&run);
        Some(run)
    }

    /// Publish one progress step. The worker is the only writer; a late update
    /// after `finish` lands on the worker's own clone and never resurrects the
    /// run, because the status reads `inner.running`/`inner.recent`.
    pub fn update(&self, run: &ServiceRun, progress: RunProgressDto) {
        *lock_now(&run.progress) = progress;
    }

    /// Move one job to the recent list. Unknown/duplicate ids are ignored, so a
    /// worker that ends twice cannot corrupt the status.
    pub fn finish(&self, id: u64, state: &'static str) {
        self.finish_with(id, state, "", None);
    }

    /// Finish a job with its terminal detail. `ok: None` means "this run does not
    /// claim a verdict" (cancelled/aborted); a failed write is `Some(false)`.
    pub fn finish_with(&self, id: u64, state: &'static str, detail: &str, ok: Option<bool>) {
        let finished = {
            let mut inner = lock_now(&self.inner);
            let Some(index) = inner.running.iter().position(|run| run.id == id) else {
                return;
            };
            let run = inner.running.remove(index);
            let progress = run.progress();
            let finished = FinishedRunDto {
                id: run.id,
                kind: run.kind.as_str(),
                state,
                started_at_ms: run.started_at_ms,
                finished_at_ms: now_ms(),
                phase: progress.phase,
                progress: progress.progress,
                frames: progress.frames,
                writes_emitted: progress.writes_emitted,
                ok,
                detail: detail.to_string(),
            };
            inner.recent.push_front(finished.clone());
            while inner.recent.len() > RECENT_RUNS {
                inner.recent.pop_back();
            }
            finished
        };
        let level = if matches!(finished.state, "completed" | "cancelled") {
            LogLevel::Info
        } else {
            LogLevel::Warn
        };
        self.logger.record(LogEvent::new(
            level,
            "service",
            "finished",
            json!({
                "kind": finished.kind,
                "run_id": finished.id,
                "state": finished.state,
                "phase": finished.phase,
                "progress": finished.progress,
                "frames": finished.frames,
                "writes_emitted": finished.writes_emitted,
                "ok": finished.ok,
                "detail": bounded(&finished.detail),
            }),
        ));
    }

    /// Flip every running run's cancellation flag and return immediately.
    pub fn cancel_all(&self) -> CancelOutcome {
        let outcome = {
            let inner = lock_now(&self.inner);
            let mut outcome = CancelOutcome {
                newly_cancelled: 0,
                already_stopping: 0,
            };
            for run in &inner.running {
                if run.cancel.swap(true, Ordering::Relaxed) {
                    outcome.already_stopping += 1;
                } else {
                    outcome.newly_cancelled += 1;
                }
            }
            outcome
        };
        if outcome.newly_cancelled > 0 || outcome.already_stopping > 0 {
            self.logger.record(LogEvent::info(
                "service",
                "cancel_requested",
                json!({
                    "newly_cancelled": outcome.newly_cancelled,
                    "already_stopping": outcome.already_stopping,
                }),
            ));
        }
        outcome
    }

    pub fn status(&self) -> ServiceStatusDto {
        let inner = lock_now(&self.inner);
        ServiceStatusDto {
            running: inner
                .running
                .iter()
                .map(|run| {
                    let progress = run.progress();
                    RunningRunDto {
                        id: run.id,
                        kind: run.kind.as_str(),
                        started_at_ms: run.started_at_ms,
                        cancel_requested: run.is_cancelled(),
                        phase: progress.phase,
                        progress: progress.progress,
                        frames: progress.frames,
                        writes_emitted: progress.writes_emitted,
                    }
                })
                .collect(),
            recent: inner.recent.iter().cloned().collect(),
        }
    }

    #[cfg(test)]
    pub fn running_ids(&self) -> Vec<u64> {
        lock_now(&self.inner).running.iter().map(|run| run.id).collect()
    }
}

/// One self-test check. `status` is the closed `pass | fail | unsupported` set:
/// a check that cannot be judged says so instead of borrowing a pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Fail,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SelfTestCheck {
    pub id: &'static str,
    pub status: CheckStatus,
    pub detail: String,
}

/// The structured `self_test` reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SelfTestDto {
    pub run_id: u64,
    pub kind: &'static str,
    /// `completed` | `cancelled`.
    pub state: &'static str,
    /// Every check passed and every check was judgeable.
    pub ok: bool,
    /// No check was unsupported (a failed check still means the run completed).
    pub complete: bool,
    pub passes: usize,
    pub failures: usize,
    pub unsupported: usize,
    /// Always 0: this command has no write path.
    pub writes_emitted: u64,
    pub started_at_ms: u64,
    pub finished_at_ms: u64,
    pub checks: Vec<SelfTestCheck>,
}

type CheckFn = fn(Option<&TickDto>) -> (CheckStatus, String);

/// The check order is the reply's order. Eight read-only checks, one of which is
/// a local policy probe (no handle, no bytes).
const CHECKS: [(&str, CheckFn); 8] = [
    ("link_open", check_link_open),
    ("telemetry_decoded", check_telemetry_decoded),
    ("telemetry_fresh", check_telemetry_fresh),
    ("sensors_valid", check_sensors_valid),
    ("latch_clear", check_latch_clear),
    ("state_line", check_state_line),
    ("frame_integrity", check_frame_integrity),
    ("downlink_policy", check_downlink_policy),
];

/// Build the report. Cancellation is observed **between** checks, so a
/// `stop_run` that lands during the run shortens it instead of waiting for an
/// answer nobody wants.
pub fn self_test_report(run: &ServiceRun, snapshot: Option<&TickDto>) -> SelfTestDto {
    let mut checks = Vec::with_capacity(CHECKS.len());
    let mut cancelled = false;
    for (id, check) in CHECKS {
        if run.is_cancelled() {
            cancelled = true;
            break;
        }
        let (status, detail) = check(snapshot);
        checks.push(SelfTestCheck {
            id,
            status,
            detail,
        });
    }
    let passes = checks
        .iter()
        .filter(|check| check.status == CheckStatus::Pass)
        .count();
    let failures = checks
        .iter()
        .filter(|check| check.status == CheckStatus::Fail)
        .count();
    let unsupported = checks
        .iter()
        .filter(|check| check.status == CheckStatus::Unsupported)
        .count();
    let state = if cancelled { "cancelled" } else { "completed" };
    SelfTestDto {
        run_id: run.id,
        kind: run.kind.as_str(),
        state,
        ok: state == "completed" && failures == 0 && unsupported == 0,
        complete: state == "completed" && unsupported == 0,
        passes,
        failures,
        unsupported,
        writes_emitted: 0,
        started_at_ms: run.started_at_ms,
        finished_at_ms: now_ms(),
        checks,
    }
}

fn check_link_open(snapshot: Option<&TickDto>) -> (CheckStatus, String) {
    let Some(tick) = snapshot else {
        return (
            CheckStatus::Unsupported,
            "尚无 tick 快照：无法判断链路；本命令不会尝试连接。".to_string(),
        );
    };
    if tick.link.open {
        let port = if tick.link.port.is_empty() {
            "—".to_string()
        } else {
            tick.link.port.clone()
        };
        (
            CheckStatus::Pass,
            format!("链路打开（port={port} baud={}）。", tick.link.baud),
        )
    } else {
        (
            CheckStatus::Fail,
            "链路未打开；本项只读判断，不会打开端口或写任何帧。".to_string(),
        )
    }
}

fn check_telemetry_decoded(snapshot: Option<&TickDto>) -> (CheckStatus, String) {
    match snapshot.and_then(|tick| tick.telemetry.as_ref()) {
        Some(telemetry) => (
            CheckStatus::Pass,
            format!("遥测帧已解码（frame_index={}）。", telemetry.frame_index),
        ),
        None => (
            CheckStatus::Unsupported,
            "快照里没有遥测帧：无法判断解码与传感器。".to_string(),
        ),
    }
}

fn check_telemetry_fresh(snapshot: Option<&TickDto>) -> (CheckStatus, String) {
    let Some(telemetry) = snapshot.and_then(|tick| tick.telemetry.as_ref()) else {
        return (
            CheckStatus::Unsupported,
            "没有遥测帧：无法判断龄期。".to_string(),
        );
    };
    if telemetry.age_ms <= SELF_TEST_MAX_AGE_MS {
        (
            CheckStatus::Pass,
            format!(
                "age_ms={} ≤ {}：读数新鲜。",
                telemetry.age_ms, SELF_TEST_MAX_AGE_MS
            ),
        )
    } else {
        (
            CheckStatus::Fail,
            format!(
                "age_ms={} > {}：读数已过期，自检结论不代表当前板况。",
                telemetry.age_ms, SELF_TEST_MAX_AGE_MS
            ),
        )
    }
}

fn check_sensors_valid(snapshot: Option<&TickDto>) -> (CheckStatus, String) {
    let Some(telemetry) = snapshot.and_then(|tick| tick.telemetry.as_ref()) else {
        return (
            CheckStatus::Unsupported,
            "没有遥测帧：无法判断 adc_ok / aht_ok / ina_ok。".to_string(),
        );
    };
    let mut invalid = Vec::new();
    if !telemetry.adc_ok {
        invalid.push("adc_ok=0");
    }
    if !telemetry.aht_ok {
        invalid.push("aht_ok=0");
    }
    if !telemetry.ina_ok {
        invalid.push("ina_ok=0");
    }
    if invalid.is_empty() {
        (
            CheckStatus::Pass,
            "adc_ok / aht_ok / ina_ok 全部为 1。".to_string(),
        )
    } else {
        (
            CheckStatus::Fail,
            format!("传感器有效位未全通过：{}。", invalid.join(" ")),
        )
    }
}

fn check_latch_clear(snapshot: Option<&TickDto>) -> (CheckStatus, String) {
    let Some(telemetry) = snapshot.and_then(|tick| tick.telemetry.as_ref()) else {
        return (
            CheckStatus::Unsupported,
            "没有遥测帧：无法判断 oc_latched。".to_string(),
        );
    };
    if telemetry.oc_latched {
        (
            CheckStatus::Fail,
            "oc_latched=1：板侧过流锁存仍在；本命令不会清锁存（清锁存是 clear_latch 的整字节形状）。"
                .to_string(),
        )
    } else {
        (
            CheckStatus::Pass,
            "oc_latched=0：板侧未报过流锁存。".to_string(),
        )
    }
}

fn check_state_line(snapshot: Option<&TickDto>) -> (CheckStatus, String) {
    let Some(state) = snapshot.and_then(|tick| tick.state.as_ref()) else {
        return (
            CheckStatus::Unsupported,
            "尚无 st 状态行：无法判断板侧 applied 状态。".to_string(),
        );
    };
    if state.stale {
        (
            CheckStatus::Fail,
            format!("st 行已过期（age_ms={}）：applied 读数不可信。", state.age_ms),
        )
    } else {
        (
            CheckStatus::Pass,
            format!(
                "st 行新鲜（owner={} pa/pb/fn={}/{}/{} sw=0x{:02X}）。",
                state.owner, state.pa, state.pb, state.fn_duty, state.sw
            ),
        )
    }
}

fn check_frame_integrity(snapshot: Option<&TickDto>) -> (CheckStatus, String) {
    let Some(tick) = snapshot else {
        return (
            CheckStatus::Unsupported,
            "尚无 tick 快照：没有计数器可读。".to_string(),
        );
    };
    if tick.counters.rx_frames == 0 {
        return (
            CheckStatus::Unsupported,
            "rx_frames=0：尚未收到帧，完整性无样本。".to_string(),
        );
    }
    if tick.counters.rx_checksum_errors == 0 {
        (
            CheckStatus::Pass,
            format!(
                "rx_frames={} rx_checksum_errors=0。",
                tick.counters.rx_frames
            ),
        )
    } else {
        (
            CheckStatus::Fail,
            format!(
                "rx_frames={} rx_checksum_errors={}：收到过校验失败帧。",
                tick.counters.rx_frames, tick.counters.rx_checksum_errors
            ),
        )
    }
}

/// A local check of the downlink policy: the dedicated self-test frame is legal
/// (`0/0/0 + 0x08`), is not the all-stop shape, and synthesis never touches it.
/// Nothing here opens a handle or writes a byte — it proves the policy the
/// command deliberately does not exercise on the wire.
fn check_downlink_policy(_snapshot: Option<&TickDto>) -> (CheckStatus, String) {
    let probe = command::self_test(0);
    let shape_ok = probe.pump_a == 0
        && probe.pump_b == 0
        && probe.fan == 0
        && probe.switches == command::SWITCH_SELFTEST
        && probe.self_test;
    let validate_ok = command::validate(&probe).is_ok();
    let not_all_stop = !command::is_all_stop(&probe);
    let synthesized = command::synthesize(
        &probe,
        Some(command::FeedMix {
            pump: 0.5,
            fan: 0.5,
        }),
    );
    if shape_ok && validate_ok && not_all_stop && synthesized == probe {
        (
            CheckStatus::Pass,
            "本地校验：0/0/0 + 0x08 合法、不是全停形状、前馈不叠加；本命令不发送该帧。"
                .to_string(),
        )
    } else {
        (
            CheckStatus::Fail,
            "本地下行策略校验失败：自检帧形状、validate、全停判定或 synthesis 免疫被改动。"
                .to_string(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::{CountersDto, Engine, LinkDto, StateDto, TelemetryDto};

    fn tick() -> TickDto {
        let mut tick = TickDto::idle(Engine::Serial);
        tick.link = LinkDto {
            open: true,
            port: "COM9".to_string(),
            baud: 115200,
            alive: true,
            stale: false,
            error: None,
            heartbeat: Default::default(),
        };
        tick.telemetry = Some(TelemetryDto {
            frame_index: 42,
            age_ms: 50,
            t_water_in_c: 24.8,
            t_water_out_c: 31.2,
            t_ambient_c: 23.1,
            delta_t_c: 6.4,
            rpm_pump_a: 1800,
            rpm_pump_b: 1800,
            rpm_fan: 780,
            flow_lpm: 1.42,
            current_ma: 820,
            adc_ok: true,
            aht_ok: true,
            ina_ok: true,
            oc_latched: false,
            sw_pump_a: true,
            sw_pump_b: true,
            sw_fan: true,
            status_flags: 0x3F,
            owner: 1,
            owner_name: "host",
            applied_pump_a_duty: 30,
            applied_pump_b_duty: 30,
            applied_fan_duty: 20,
        });
        tick.state = Some(StateDto {
            owner: "host".to_string(),
            ocp: 0,
            arm: 1,
            pa: 30,
            pb: 30,
            fn_duty: 20,
            sw: 0x07,
            cur: 820,
            age_ms: 100,
            stale: false,
        });
        tick.counters = CountersDto {
            rx_frames: 500,
            rx_checksum_errors: 0,
            ..CountersDto::default()
        };
        tick
    }

    #[test]
    fn a_healthy_snapshot_passes_every_check_and_claims_zero_writes() {
        let runs = ServiceRuns::new();
        let run = runs.start(ServiceRunKind::SelfTest);
        let report = self_test_report(&run, Some(&tick()));
        assert_eq!(report.state, "completed");
        assert!(report.ok);
        assert!(report.complete);
        assert_eq!(report.passes, CHECKS.len());
        assert_eq!(report.failures, 0);
        assert_eq!(report.unsupported, 0);
        assert_eq!(report.writes_emitted, 0);
        assert_eq!(
            report.checks.iter().map(|check| check.id).collect::<Vec<_>>(),
            CHECKS.iter().map(|(id, _)| *id).collect::<Vec<_>>()
        );
        assert!(report
            .checks
            .iter()
            .all(|check| check.status == CheckStatus::Pass));
    }

    #[test]
    fn no_snapshot_is_unsupported_rather_than_a_borrowed_pass() {
        let runs = ServiceRuns::new();
        let run = runs.start(ServiceRunKind::SelfTest);
        let report = self_test_report(&run, None);
        assert_eq!(report.state, "completed");
        assert!(!report.ok, "an unjudgeable run must not claim ok");
        assert!(!report.complete);
        assert_eq!(report.failures, 0);
        assert!(report.unsupported > 0);
        // The local policy check is always judgeable; the network/telemetry ones are not.
        assert_eq!(
            report
                .checks
                .iter()
                .find(|check| check.id == "downlink_policy")
                .map(|check| check.status),
            Some(CheckStatus::Pass)
        );
        assert_eq!(report.writes_emitted, 0);
    }

    #[test]
    fn stale_telemetry_and_a_latched_board_are_reported_as_failures() {
        let mut tick = tick();
        let telemetry = tick.telemetry.as_mut().expect("sample telemetry");
        telemetry.age_ms = SELF_TEST_MAX_AGE_MS + 1;
        telemetry.oc_latched = true;
        telemetry.aht_ok = false;
        let runs = ServiceRuns::new();
        let run = runs.start(ServiceRunKind::SelfTest);
        let report = self_test_report(&run, Some(&tick));
        assert!(!report.ok);
        assert!(report.complete, "every check was judgeable; three simply failed");
        assert!(report.failures >= 3);
        assert_eq!(report.writes_emitted, 0);
    }

    #[test]
    fn a_pre_cancelled_run_stops_between_checks_and_says_so() {
        let runs = ServiceRuns::new();
        let run = runs.start(ServiceRunKind::SelfTest);
        let outcome = runs.cancel_all();
        assert_eq!(outcome.newly_cancelled, 1);
        assert!(run.is_cancelled());
        let report = self_test_report(&run, Some(&tick()));
        assert_eq!(report.state, "cancelled");
        assert!(!report.ok);
        assert!(!report.complete);
        assert!(report.checks.is_empty(), "a cancelled run kept judging checks");
        assert_eq!(report.writes_emitted, 0);
    }

    #[test]
    fn cancel_all_is_idempotent_and_covers_bench_and_verify() {
        let runs = ServiceRuns::new();
        let bench = runs.start(ServiceRunKind::Bench);
        let verify = runs.start(ServiceRunKind::Verify);
        assert_eq!(runs.running_ids(), vec![bench.id, verify.id]);
        let first = runs.cancel_all();
        assert_eq!(first.newly_cancelled, 2);
        assert_eq!(first.reason(), "cancelled");
        assert!(bench.is_cancelled() && verify.is_cancelled());
        let second = runs.cancel_all();
        assert_eq!(second.newly_cancelled, 0);
        assert_eq!(second.already_stopping, 2);
        assert_eq!(second.reason(), "already_stopping");

        let status = runs.status();
        assert_eq!(status.running.len(), 2);
        assert!(status.running.iter().all(|run| run.cancel_requested));
    }

    #[test]
    fn an_empty_manager_answers_nothing_running_and_status_is_empty() {
        let runs = ServiceRuns::new();
        let outcome = runs.cancel_all();
        assert_eq!(outcome.newly_cancelled, 0);
        assert_eq!(outcome.already_stopping, 0);
        assert_eq!(outcome.reason(), "nothing_running");
        let status = runs.status();
        assert!(status.running.is_empty());
        assert!(status.recent.is_empty());
    }

    #[test]
    fn a_finished_run_moves_to_the_recent_list_and_is_capped() {
        let runs = ServiceRuns::new();
        for _ in 0..(RECENT_RUNS + 3) {
            let run = runs.start(ServiceRunKind::SelfTest);
            runs.finish(run.id, "completed");
        }
        assert!(runs.running_ids().is_empty());
        let status = runs.status();
        assert_eq!(status.recent.len(), RECENT_RUNS);
        assert!(status.recent.iter().all(|run| run.state == "completed"));
        // A second finish is ignored rather than duplicated.
        let id = status.recent[0].id;
        runs.finish(id, "cancelled");
        assert_eq!(runs.status().recent.len(), RECENT_RUNS);
    }
}
