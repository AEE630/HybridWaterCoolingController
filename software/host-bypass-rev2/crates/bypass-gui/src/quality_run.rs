//! M4-S7 service runs: the scripted `run_bench` writer and the read-only
//! `run_verify` walk.
//!
//! ## Gates
//!
//! Both commands are reachable only through the service panel (D12: never in the
//! first-level navigation). The backend has no mode switch (M2-CONTRACT §7.7), so
//! the explicit in-panel two-step confirmation is carried as `confirm: true`; a
//! false value is refused as `service-mode-required`. On top of that attestation
//! every start and every worker step re-reads the published snapshot and requires
//! `link.open`, `authority.armed && !released`, fresh telemetry (`age_ms <= 250`),
//! valid sensors, a clear latch, a non-running host auto, the three switch bits
//! closed and `owner <= 1`. Any loss aborts the worker **before its next write**;
//! `stop_run` flips the shared cancellation flag and is observed at the same
//! boundary. No all-stop, latch clear, auto takeover or bypass of the lease is
//! performed here: the worker calls the engine's scripted `apply`, which is the
//! same authority/lease/validate path the operator uses.
//!
//! ## Writes
//!
//! `run_bench` writes the scripted sequence (ramp up, soak, ramp down to the
//! applied baseline) at the blueprint's 1 ms cadence. Every frame uses switches
//! `0x07` and duties clamped to 0..=100. `run_verify` has **no write path at
//! all**: it walks read-only phases and carries `writes_emitted: 0` as a fact.
//!
//! ## Stop priority (R-A1/R-A2)
//!
//! The run captures the engine's stop epoch at start. Every iteration checks it (an
//! operator all-stop or `stop_run` advances it) and the scripted writer presents it
//! again under the session lock, so a duty frame can never land after a stop even if
//! the 20 Hz projection the worker samples missed the all-stop. The cancelled run's
//! last scripted frame is also not renewable: the engine's heartbeat ties a scripted
//! candidate to the epoch it was written in.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::command;
use crate::control::ControlIo;
use crate::dto::{CommandDto, TickDto};
use crate::serial_link::SCRIPTED_STOP_REFUSAL;
use crate::service_run::{
    CheckStatus, RunProgressDto, SelfTestCheck, ServiceRun, ServiceRuns,
};

/// The blueprint's bench cadence (1 ms between frames).
pub const BENCH_INTERVAL: Duration = Duration::from_millis(1);
/// The blueprint writes 1000 frames per commanded second.
pub const BENCH_FRAMES_PER_SECOND: u64 = 1_000;
/// Bounds: one second is the smallest script that still ramps; sixty seconds is
/// the largest before the operator must re-authorise the run.
pub const BENCH_MIN_DURATION_S: u64 = 1;
pub const BENCH_MAX_DURATION_S: u64 = 60;
/// The ramp legs are capped so a long soak still spends most of its time at the
/// requested duty.
pub const BENCH_RAMP_FRAMES: u64 = 1_000;
/// The bench frame's switch byte. Never bit3, never 0x00: a bench is not the
/// all-stop gesture and not the latch-clear gesture.
pub const BENCH_SWITCHES: u8 = 0x07;
/// The default for a channel the caller omitted (the blueprint's explicit frame).
pub const BENCH_DEFAULT_DUTY: u8 = 50;
/// Same freshness bound the self-test and host auto use.
pub const RUN_MAX_AGE_MS: u64 = 250;

pub const REASON_ACCEPTED: &str = "accepted";
pub const REASON_SERVICE_MODE: &str = "service-mode-required";
pub const REASON_BENCH_DUTY: &str = "bench-duty-invalid";
pub const REASON_BENCH_DURATION: &str = "bench-duration-invalid";
pub const REASON_NO_CHANNEL: &str = "no-command-channel";
pub const REASON_RUN_IN_PROGRESS: &str = "run-in-progress";
pub const REASON_LINK_NOT_OPEN: &str = "link-not-open";
pub const REASON_NOT_ARMED: &str = "not-armed";
pub const REASON_RELEASED: &str = "released";
pub const REASON_TELEMETRY_MISSING: &str = "telemetry-missing";
pub const REASON_TELEMETRY_STALE: &str = "telemetry-stale";
pub const REASON_SENSORS: &str = "sensors-invalid";
pub const REASON_LATCH: &str = "latch-set";
pub const REASON_AUTO_ACTIVE: &str = "auto-active";
pub const REASON_AUTO_UNKNOWN: &str = "auto-unknown";
pub const REASON_SWITCHES: &str = "switches-open";
pub const REASON_OWNER: &str = "owner-fallback";
pub const REASON_ALL_STOP: &str = "all-stop-observed";
pub const REASON_SESSION: &str = "session-changed";
pub const REASON_WRITE_FAILED: &str = "write-failed";

/// The `run_bench` / `run_verify` reply, exactly the M1-CONTRACT shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunAccepted {
    pub accepted: bool,
    pub reason: &'static str,
    pub run_id: Option<u64>,
}

impl RunAccepted {
    pub fn accepted(run_id: u64) -> Self {
        Self {
            accepted: true,
            reason: REASON_ACCEPTED,
            run_id: Some(run_id),
        }
    }

    pub fn refused(reason: &'static str) -> Self {
        Self {
            accepted: false,
            reason,
            run_id: None,
        }
    }
}

/// The optional duty object. Missing channels take [`BENCH_DEFAULT_DUTY`]; an
/// entirely absent object is a refusal, never "run the defaults".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchDuty {
    pub pa: Option<u8>,
    pub pb: Option<u8>,
    pub fn_duty: Option<u8>,
    pub sw: Option<u8>,
}

impl BenchDuty {
    pub fn has_any_channel(self) -> bool {
        self.pa.is_some() || self.pb.is_some() || self.fn_duty.is_some() || self.sw.is_some()
    }
}

/// A validated request: the three target duties and the fixed switch byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BenchRequest {
    pub pump_a: u8,
    pub pump_b: u8,
    pub fan: u8,
}

/// Validate the caller's duty/duration before anything is registered.
pub fn parse_bench(
    duty: Option<BenchDuty>,
    duration_s: u64,
) -> Result<(BenchRequest, u64), &'static str> {
    let Some(duty) = duty else {
        return Err(REASON_BENCH_DUTY);
    };
    if !duty.has_any_channel() {
        return Err(REASON_BENCH_DUTY);
    }
    if let Some(sw) = duty.sw {
        if sw != BENCH_SWITCHES {
            // This refuses both the all-stop byte (0x00) and bit3 (0x08): the run
            // commands may not borrow either gesture.
            return Err(REASON_BENCH_DUTY);
        }
    }
    for value in [duty.pa, duty.pb, duty.fn_duty].into_iter().flatten() {
        if value > 100 {
            return Err(REASON_BENCH_DUTY);
        }
    }
    if !(BENCH_MIN_DURATION_S..=BENCH_MAX_DURATION_S).contains(&duration_s) {
        return Err(REASON_BENCH_DURATION);
    }
    Ok((
        BenchRequest {
            pump_a: duty.pa.unwrap_or(BENCH_DEFAULT_DUTY),
            pump_b: duty.pb.unwrap_or(BENCH_DEFAULT_DUTY),
            fan: duty.fn_duty.unwrap_or(BENCH_DEFAULT_DUTY),
        },
        duration_s,
    ))
}

/// The scripted plan plus the facts its gate was opened with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BenchPlan {
    pub request: BenchRequest,
    pub frames: u64,
    pub ramp_frames: u64,
    pub baseline: (u8, u8, u8),
    pub session_id: u64,
    /// The seq of the command already on the wire when the run started. A stale
    /// all-stop from before the run is not an all-stop observed *during* it.
    pub last_seq: Option<u8>,
    /// The engine's stop epoch at start. A different value means an operator all-stop
    /// or `stop_run` landed and the run must abort before its next duty frame (R-A1).
    pub stop_epoch: u64,
}

impl BenchPlan {
    pub fn new(
        request: BenchRequest,
        duration_s: u64,
        baseline: (u8, u8, u8),
        session_id: u64,
        last_seq: Option<u8>,
        stop_epoch: u64,
    ) -> Self {
        let frames = duration_s.saturating_mul(BENCH_FRAMES_PER_SECOND);
        let ramp = (frames / 4).clamp(1, BENCH_RAMP_FRAMES);
        Self {
            request,
            frames,
            ramp_frames: ramp,
            baseline,
            session_id,
            last_seq,
            stop_epoch,
        }
    }

    /// The duty triple of one scripted frame. Ramp up, hold, ramp down to the
    /// applied baseline; the last frame is exactly the baseline.
    pub fn frame_at(&self, index: u64) -> (u8, u8, u8) {
        let (ba, bb, bf) = self.baseline;
        let (ta, tb, tf) = (
            self.request.pump_a,
            self.request.pump_b,
            self.request.fan,
        );
        let ramp = self.ramp_frames;
        if self.frames == 0 {
            return self.baseline;
        }
        if index < ramp {
            let step = ramp.min(self.frames);
            return (
                lerp(ba, ta, index + 1, step),
                lerp(bb, tb, index + 1, step),
                lerp(bf, tf, index + 1, step),
            );
        }
        if index + ramp < self.frames {
            return (ta, tb, tf);
        }
        let down_index = (index - (self.frames - ramp)) + 1;
        (
            lerp(ta, ba, down_index, ramp),
            lerp(tb, bb, down_index, ramp),
            lerp(tf, bf, down_index, ramp),
        )
    }

    pub fn phase_at(&self, index: u64) -> &'static str {
        if index < self.ramp_frames {
            "ramp_up"
        } else if index + self.ramp_frames < self.frames {
            "soak"
        } else {
            "ramp_down"
        }
    }

    pub fn progress_at(&self, written: u64) -> u8 {
        if self.frames == 0 {
            return 0;
        }
        ((written.saturating_mul(100) / self.frames).min(100)) as u8
    }
}

fn lerp(from: u8, to: u8, step: u64, steps: u64) -> u8 {
    if steps == 0 {
        return to;
    }
    let from = i64::from(from);
    let to = i64::from(to);
    let value = from + (to - from) * step as i64 / steps as i64;
    value.clamp(0, 100) as u8
}

/// The shared start gate. `attestation` is the service panel's explicit
/// two-step confirmation (`confirm: true`); the backend has no mode switch.
pub fn start_refusal(
    tick: Option<&TickDto>,
    auto_active: Option<bool>,
    attestation: bool,
) -> Option<&'static str> {
    if !attestation {
        return Some(REASON_SERVICE_MODE);
    }
    let Some(tick) = tick else {
        return Some(REASON_TELEMETRY_MISSING);
    };
    common_refusal(tick, auto_active)
}

/// The per-frame gate. `last_seq` is the seq this run last wrote (or the seq
/// already on the wire at start); a *different* all-stop command means the
/// operator took the board down and the run must not write over it.
pub fn step_refusal(
    tick: Option<&TickDto>,
    auto_active: Option<bool>,
    session_id: u64,
    last_seq: Option<u8>,
) -> Option<&'static str> {
    let Some(tick) = tick else {
        return Some(REASON_TELEMETRY_MISSING);
    };
    if tick.session_id != session_id {
        return Some(REASON_SESSION);
    }
    if let Some(command) = tick.command {
        if command::is_all_stop(&command) && Some(command.seq) != last_seq {
            return Some(REASON_ALL_STOP);
        }
    }
    common_refusal(tick, auto_active)
}

fn common_refusal(tick: &TickDto, auto_active: Option<bool>) -> Option<&'static str> {
    if !tick.link.open {
        return Some(REASON_LINK_NOT_OPEN);
    }
    if !tick.authority.armed {
        return Some(REASON_NOT_ARMED);
    }
    if tick.authority.released {
        return Some(REASON_RELEASED);
    }
    let Some(telemetry) = tick.telemetry.as_ref() else {
        return Some(REASON_TELEMETRY_MISSING);
    };
    if telemetry.age_ms > RUN_MAX_AGE_MS {
        return Some(REASON_TELEMETRY_STALE);
    }
    if !telemetry.adc_ok || !telemetry.aht_ok {
        return Some(REASON_SENSORS);
    }
    if telemetry.oc_latched {
        return Some(REASON_LATCH);
    }
    match auto_active {
        Some(true) => return Some(REASON_AUTO_ACTIVE),
        // An engine that cannot answer is not allowed to claim auto is off.
        None => return Some(REASON_AUTO_UNKNOWN),
        Some(false) => {}
    }
    if !telemetry.sw_pump_a || !telemetry.sw_pump_b || !telemetry.sw_fan {
        return Some(REASON_SWITCHES);
    }
    // A fresh run may start from a clear board only, and a board that falls to
    // failsafe mid-run is a condition for the operator, not a workaround for a
    // script. The step gate reads this too: `owner <= 1` is not just a start check.
    if telemetry.owner > 1 {
        return Some(REASON_OWNER);
    }
    None
}

/// One bench run's terminal answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchOutcome {
    pub state: &'static str,
    pub detail: String,
    pub writes: u64,
    pub ok: Option<bool>,
}

/// Run the scripted bench to completion or the first lost gate.
pub fn run_bench_worker(
    run: &ServiceRun,
    runs: &ServiceRuns,
    plan: &BenchPlan,
    io: &dyn ControlIo,
    latest: &dyn Fn() -> Option<Arc<TickDto>>,
    auto_active: &dyn Fn() -> Option<bool>,
    interval: Duration,
) -> BenchOutcome {
    let mut writes = 0u64;
    let mut last_seq = plan.last_seq;
    for index in 0..plan.frames {
        if run.is_cancelled() {
            return finish(
                run,
                runs,
                plan,
                writes,
                "cancelled",
                format!(
                    "已取消：写出 {writes}/{} 帧，stop_run 在下一帧前生效；本命令不发送全停，租约与兜底仍是权威。该轮最后一帧不再由心跳续租。",
                    plan.frames
                ),
                None,
            );
        }
        // R-A1: the direct stop priority. This is not the 20 Hz projection: the epoch is
        // advanced by `stop_run` and by every operator all-stop under the session lock, so a
        // missed snapshot can no longer let a scripted frame overwrite the all-stop.
        if io.stop_epoch() != plan.stop_epoch {
            return finish(
                run,
                runs,
                plan,
                writes,
                "aborted",
                format!(
                    "运行中止（{REASON_ALL_STOP}）：操作员的全停/清锁存或 stop_run 已在本轮开始后发生；\
                     写出 {writes}/{} 帧后停手，之后不再写任何占空比帧。",
                    plan.frames
                ),
                None,
            );
        }
        let tick = latest();
        if let Some(reason) = step_refusal(
            tick.as_deref(),
            auto_active(),
            plan.session_id,
            last_seq,
        ) {
            return finish(
                run,
                runs,
                plan,
                writes,
                "aborted",
                format!("运行中止（{reason}）：写出 {writes}/{} 帧后停手，之后不再写任何占空比帧。", plan.frames),
                None,
            );
        }
        let (pump_a, pump_b, fan) = plan.frame_at(index);
        let cmd = CommandDto {
            pump_a,
            pump_b,
            fan,
            switches: BENCH_SWITCHES,
            seq: index as u8,
            self_test: false,
        };
        match io.apply_scripted(&cmd, plan.stop_epoch) {
            Ok(()) => {
                writes += 1;
                last_seq = Some(cmd.seq);
            }
            Err(error) if error == SCRIPTED_STOP_REFUSAL => {
                // The stop landed between the epoch read above and the session lock. The
                // engine refused the frame under that lock, so nothing was written.
                return finish(
                    run,
                    runs,
                    plan,
                    writes,
                    "aborted",
                    format!(
                        "运行中止（{REASON_ALL_STOP}）：全停/stop_run 与这一帧同时到达，引擎在会话锁内拒绝了写入；\
                         写出 {writes}/{} 帧，之后不再写任何占空比帧。",
                        plan.frames
                    ),
                    None,
                );
            }
            Err(error) => {
                return finish(
                    run,
                    runs,
                    plan,
                    writes,
                    "failed",
                    format!(
                        "运行失败（{REASON_WRITE_FAILED}）：写出 {writes}/{} 帧后引擎拒绝/写失败：{error}",
                        plan.frames
                    ),
                    Some(false),
                );
            }
        }
        runs.update(
            run,
            RunProgressDto {
                phase: plan.phase_at(index),
                progress: plan.progress_at(writes),
                frames: writes,
                writes_emitted: writes,
            },
        );
        if !interval.is_zero() {
            std::thread::sleep(interval);
        }
    }
    finish(
        run,
        runs,
        plan,
        writes,
        "completed",
        format!(
            "基准完成：目标 {}/{}/{}，{} 帧，写出 {writes} 帧；最后一帧回到起始 applied 档 ({} / {} / {})。",
            plan.request.pump_a,
            plan.request.pump_b,
            plan.request.fan,
            plan.frames,
            plan.baseline.0,
            plan.baseline.1,
            plan.baseline.2
        ),
        Some(true),
    )
}

fn finish(
    run: &ServiceRun,
    runs: &ServiceRuns,
    plan: &BenchPlan,
    writes: u64,
    state: &'static str,
    detail: String,
    ok: Option<bool>,
) -> BenchOutcome {
    let phase = if state == "completed" {
        "done"
    } else {
        run.progress().phase
    };
    runs.update(
        run,
        RunProgressDto {
            phase,
            progress: if state == "completed" {
                100
            } else {
                plan.progress_at(writes)
            },
            frames: writes,
            writes_emitted: writes,
        },
    );
    runs.finish_with(run.id, state, &detail, ok);
    BenchOutcome {
        state,
        detail,
        writes,
        ok,
    }
}

/// `run_verify` timings. Production keeps the blueprint's baseline/arrival
/// windows; tests use [`VerifyTimings::fast`] without changing the read-only
/// sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyTimings {
    pub settle_ms: u64,
    pub arrival_ms: u64,
    pub poll_ms: u64,
}

impl VerifyTimings {
    pub const fn production() -> Self {
        Self {
            settle_ms: 500,
            arrival_ms: 1_000,
            poll_ms: 10,
        }
    }

    #[cfg(test)]
    pub const fn fast() -> Self {
        Self {
            settle_ms: 0,
            arrival_ms: 20,
            poll_ms: 2,
        }
    }
}

/// What one read-only verify found. `writes_emitted` is not a field: the type has
/// no I/O handle, so zero is the only value the command can report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyOutcome {
    pub state: &'static str,
    pub ok: Option<bool>,
    pub detail: String,
    pub checks: Vec<SelfTestCheck>,
}

/// Walk the read-only verification phases. No I/O handle, no frame, no seq.
pub fn run_verify_worker(
    run: &ServiceRun,
    runs: &ServiceRuns,
    latest: &dyn Fn() -> Option<Arc<TickDto>>,
    auto_active: &dyn Fn() -> Option<bool>,
    timings: VerifyTimings,
) -> VerifyOutcome {
    let mut checks: Vec<SelfTestCheck> = Vec::new();
    let start = latest();
    let session_id = start.as_deref().map_or(0, |tick| tick.session_id);
    let start_seq = start.as_deref().and_then(|tick| tick.command.map(|cmd| cmd.seq));
    let phases: [(&str, u8); 5] = [
        ("baseline", 10),
        ("arrival", 35),
        ("sensors", 60),
        ("state_line", 80),
        ("report", 95),
    ];
    for (phase, progress) in phases {
        runs.update(
            run,
            RunProgressDto {
                phase,
                progress,
                frames: 0,
                writes_emitted: 0,
            },
        );
        if run.is_cancelled() {
            return verify_finish(run, runs, "cancelled", None, checks, "验证已取消；写出 0 帧。");
        }
        let tick = latest();
        if let Some(reason) = step_refusal(tick.as_deref(), auto_active(), session_id, start_seq) {
            let completed = checks.len();
            return verify_finish(
                run,
                runs,
                "aborted",
                None,
                checks,
                &format!("验证中止（{reason}）：未写任何帧；已完成 {completed} 项检查。"),
            );
        }
        let Some(tick) = tick else {
            return verify_finish(
                run,
                runs,
                "aborted",
                None,
                checks,
                "验证中止（telemetry-missing）：无快照。",
            );
        };
        match phase {
            "baseline" => {
                checks.push(link_check(&tick));
                checks.push(standby_check(&tick));
                wait(run, runs, timings.settle_ms, timings.poll_ms);
            }
            "arrival" => {
                let first = tick.telemetry.as_ref().map(|t| t.frame_index).unwrap_or(0);
                wait(run, runs, timings.arrival_ms, timings.poll_ms);
                let last = latest()
                    .and_then(|next| next.telemetry.as_ref().map(|t| t.frame_index))
                    .unwrap_or(first);
                checks.push(arrival_check(first, last, timings.arrival_ms));
                checks.push(integrity_check(&tick));
            }
            "sensors" => checks.push(sensors_check(&tick)),
            "state_line" => checks.push(state_check(&tick)),
            _ => {}
        }
        if run.is_cancelled() {
            return verify_finish(run, runs, "cancelled", None, checks, "验证已取消；写出 0 帧。");
        }
    }
    let failures = checks.iter().filter(|c| c.status == CheckStatus::Fail).count();
    let unsupported = checks
        .iter()
        .filter(|c| c.status == CheckStatus::Unsupported)
        .count();
    let passes = checks.len() - failures - unsupported;
    let ok = failures == 0 && unsupported == 0;
    let detail = format!(
        "验证完成：通过 {passes} / 失败 {failures} / 无法判断 {unsupported}；写出 0 帧。"
    );
    verify_finish(run, runs, "completed", Some(ok), checks, &detail)
}

fn verify_finish(
    run: &ServiceRun,
    runs: &ServiceRuns,
    state: &'static str,
    ok: Option<bool>,
    checks: Vec<SelfTestCheck>,
    detail: &str,
) -> VerifyOutcome {
    runs.update(
        run,
        RunProgressDto {
            phase: if state == "completed" { "done" } else { run.progress().phase },
            progress: if state == "completed" { 100 } else { run.progress().progress },
            frames: 0,
            writes_emitted: 0,
        },
    );
    runs.finish_with(run.id, state, detail, ok);
    VerifyOutcome {
        state,
        ok,
        detail: detail.to_string(),
        checks,
    }
}

/// Cancel-aware wait in small slices. The watcher never writes; the only thing a
/// tick doing here is observing whether the run is still allowed to exist.
fn wait(run: &ServiceRun, runs: &ServiceRuns, total_ms: u64, poll_ms: u64) {
    let poll = poll_ms.max(1);
    let mut waited = 0;
    while waited < total_ms {
        if run.is_cancelled() {
            return;
        }
        let step = poll.min(total_ms - waited);
        std::thread::sleep(Duration::from_millis(step));
        waited += step;
        let progress = run.progress();
        runs.update(
            run,
            RunProgressDto {
                frames: progress.frames,
                writes_emitted: 0,
                ..progress
            },
        );
    }
}

fn check(id: &'static str, ok: bool, detail: String) -> SelfTestCheck {
    SelfTestCheck {
        id,
        status: if ok {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        },
        detail,
    }
}

fn link_check(tick: &TickDto) -> SelfTestCheck {
    check(
        "link_open",
        tick.link.open,
        if tick.link.open {
            format!("链路打开（port={}）。", if tick.link.port.is_empty() { "—" } else { &tick.link.port })
        } else {
            "链路未打开。".to_string()
        },
    )
}

fn standby_check(tick: &TickDto) -> SelfTestCheck {
    let Some(telemetry) = tick.telemetry.as_ref() else {
        return SelfTestCheck {
            id: "standby_current",
            status: CheckStatus::Unsupported,
            detail: "没有遥测帧：无法判断待机电流。".to_string(),
        };
    };
    let ma = i32::from(telemetry.current_ma).abs();
    check(
        "standby_current",
        ma <= 500,
        format!("|current_ma|={ma} ≤ 500（10 点均值轨；原始轨仍归固件 5 A 跳闸）。"),
    )
}

fn arrival_check(first: u64, last: u64, window_ms: u64) -> SelfTestCheck {
    let advanced = last > first;
    let rate = if window_ms == 0 {
        None
    } else {
        Some((last.saturating_sub(first)) as f64 * 1000.0 / window_ms as f64)
    };
    check(
        "telemetry_arrival",
        advanced,
        match rate {
            Some(rate) if advanced => format!(
                "frame_index {first}→{last}，约 {rate:.1} 帧/秒（窗口 {window_ms} ms）。"
            ),
            _ => format!("frame_index 未前进（{first}→{last}）：没有新遥测。"),
        },
    )
}

fn integrity_check(tick: &TickDto) -> SelfTestCheck {
    if tick.counters.rx_frames == 0 {
        return SelfTestCheck {
            id: "frame_integrity",
            status: CheckStatus::Unsupported,
            detail: "rx_frames=0：没有完整性样本。".to_string(),
        };
    }
    check(
        "frame_integrity",
        tick.counters.rx_checksum_errors == 0,
        format!(
            "rx_frames={} rx_checksum_errors={}。",
            tick.counters.rx_frames, tick.counters.rx_checksum_errors
        ),
    )
}

fn sensors_check(tick: &TickDto) -> SelfTestCheck {
    let Some(telemetry) = tick.telemetry.as_ref() else {
        return SelfTestCheck {
            id: "sensors_valid",
            status: CheckStatus::Unsupported,
            detail: "没有遥测帧：无法判断传感器。".to_string(),
        };
    };
    check(
        "sensors_valid",
        telemetry.adc_ok && telemetry.aht_ok && telemetry.ina_ok,
        format!(
            "adc_ok={} aht_ok={} ina_ok={}；latch={}。",
            telemetry.adc_ok, telemetry.aht_ok, telemetry.ina_ok,
            if telemetry.oc_latched { "set" } else { "clear" }
        ),
    )
}

fn state_check(tick: &TickDto) -> SelfTestCheck {
    match tick.state.as_ref() {
        Some(state) if !state.stale => check(
            "state_line",
            true,
            format!(
                "st 新鲜（owner={} pa/pb/fn={}/{}/{} sw=0x{:02X}）。",
                state.owner, state.pa, state.pb, state.fn_duty, state.sw
            ),
        ),
        Some(state) => check(
            "state_line",
            false,
            format!("st 已过期（age_ms={}）。", state.age_ms),
        ),
        None => SelfTestCheck {
            id: "state_line",
            status: CheckStatus::Unsupported,
            detail: "尚无 st 行：无法判断 applied。".to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;

    use crate::service_run::{ServiceRunKind, ServiceStatusDto};
    use crate::wire_ops::{DissectOutcome, InjectOutcome, ReplayOutcome};

    #[test]
    fn a_whole_duty_is_required_and_the_switch_byte_cannot_borrow_stop_or_bit3() {
        assert_eq!(parse_bench(None, 1), Err(REASON_BENCH_DUTY));
        assert_eq!(
            parse_bench(Some(BenchDuty::default()), 1),
            Err(REASON_BENCH_DUTY)
        );
        for sw in [0x00u8, 0x08, 0x0F] {
            let duty = BenchDuty {
                pa: Some(40),
                sw: Some(sw),
                ..BenchDuty::default()
            };
            assert_eq!(parse_bench(Some(duty), 1), Err(REASON_BENCH_DUTY));
        }
        let duty = BenchDuty {
            pa: Some(101),
            ..BenchDuty::default()
        };
        assert_eq!(parse_bench(Some(duty), 1), Err(REASON_BENCH_DUTY));
        let legal = BenchDuty {
            pa: Some(40),
            ..BenchDuty::default()
        };
        assert_eq!(parse_bench(Some(legal), 0), Err(REASON_BENCH_DURATION));
        assert_eq!(
            parse_bench(Some(legal), BENCH_MAX_DURATION_S + 1),
            Err(REASON_BENCH_DURATION)
        );
    }

    #[test]
    fn missing_channels_default_and_the_frame_count_is_one_thousand_per_second() {
        let duty = BenchDuty {
            pa: Some(80),
            ..BenchDuty::default()
        };
        let (request, duration) = parse_bench(Some(duty), 2).expect("a legal request");
        assert_eq!(request.pump_a, 80);
        assert_eq!(request.pump_b, BENCH_DEFAULT_DUTY);
        assert_eq!(request.fan, BENCH_DEFAULT_DUTY);
        let plan = BenchPlan::new(request, duration, (20, 20, 10), 7, None, 0);
        assert_eq!(plan.frames, 2_000);
        assert_eq!(plan.ramp_frames, 500);
    }

    #[test]
    fn the_script_ramps_holds_and_returns_to_the_applied_baseline() {
        let request = BenchRequest {
            pump_a: 70,
            pump_b: 60,
            fan: 40,
        };
        let plan = BenchPlan::new(request, 2, (20, 20, 10), 1, None, 0);
        assert_eq!(plan.frame_at(0), (20, 20, 10), "the first step must not jump");
        assert_eq!(plan.frame_at(plan.ramp_frames - 1), (70, 60, 40));
        assert_eq!(plan.frame_at(plan.ramp_frames), (70, 60, 40));
        assert_eq!(plan.frame_at(plan.frames - 1), (20, 20, 10));
        assert_eq!(plan.phase_at(0), "ramp_up");
        assert_eq!(plan.phase_at(plan.ramp_frames), "soak");
        assert_eq!(plan.phase_at(plan.frames - 1), "ramp_down");
        for index in 0..plan.frames {
            let (a, b, f) = plan.frame_at(index);
            assert!(a <= 100 && b <= 100 && f <= 100);
            assert!(a >= plan.baseline.0.min(plan.request.pump_a));
        }
        assert_eq!(plan.progress_at(0), 0);
        assert_eq!(plan.progress_at(plan.frames), 100);
    }

    #[test]
    fn a_stale_all_stop_from_before_the_run_is_not_a_stop_during_it() {
        let mut tick = TickDto::idle(crate::dto::Engine::Serial);
        tick.link.open = true;
        tick.authority.armed = true;
        tick.authority.released = false;
        tick.command = Some(CommandDto {
            pump_a: 0,
            pump_b: 0,
            fan: 0,
            switches: 0,
            seq: 9,
            self_test: false,
        });
        // The start gate does not judge the command; the step gate ignores the
        // same seq it started with and aborts only on a different all-stop.
        assert_eq!(step_refusal(Some(&tick), Some(false), 0, Some(9)), Some(REASON_TELEMETRY_MISSING));
        let mut fresh = tick.clone();
        fresh.telemetry = Some(sample());
        assert_eq!(step_refusal(Some(&fresh), Some(false), 0, Some(9)), None);
        let mut foreign = fresh.clone();
        foreign.command.as_mut().unwrap().seq = 10;
        assert_eq!(
            step_refusal(Some(&foreign), Some(false), 0, Some(9)),
            Some(REASON_ALL_STOP)
        );
    }

    fn sample() -> crate::dto::TelemetryDto {
        crate::dto::TelemetryDto {
            frame_index: 1,
            age_ms: 10,
            t_water_in_c: 25.0,
            t_water_out_c: 30.0,
            t_ambient_c: 23.0,
            delta_t_c: 5.0,
            rpm_pump_a: 1000,
            rpm_pump_b: 1000,
            rpm_fan: 500,
            flow_lpm: 1.0,
            current_ma: 100,
            adc_ok: true,
            aht_ok: true,
            ina_ok: true,
            oc_latched: false,
            sw_pump_a: true,
            sw_pump_b: true,
            sw_fan: true,
            status_flags: 0,
            owner: 1,
            owner_name: "host",
            applied_pump_a_duty: 20,
            applied_pump_b_duty: 20,
            applied_fan_duty: 10,
        }
    }

    /// A snapshot the run gate accepts and that is deliberately **blind to the stop**: its
    /// `command` stays `None`, so nothing but the engine's stop epoch can end the run below.
    fn fresh_tick() -> Arc<TickDto> {
        let mut tick = TickDto::idle(crate::dto::Engine::Serial);
        tick.link.open = true;
        tick.authority.armed = true;
        tick.authority.released = false;
        tick.telemetry = Some(sample());
        tick.command = None;
        Arc::new(tick)
    }

    /// A stand-in engine that models only what R-A1 is about: the monotonic stop epoch and the
    /// one write site. `stop_after` advances the epoch as an operator all-stop (or `stop_run`)
    /// would after that many accepted frames; `refuse_from` makes the next scripted write answer
    /// the shipping engine's in-lock refusal instead of writing (the interleaved case). The
    /// stand-in deliberately does **not** re-check the presented epoch: the worker's own loop
    /// check is what arm 1 has to prove.
    struct StopIo {
        epoch: AtomicU64,
        log: Mutex<(Vec<CommandDto>, Vec<u64>)>,
        stop_after: u64,
        refuse_from: Option<u64>,
    }

    impl StopIo {
        fn new(stop_after: u64, refuse_from: Option<u64>) -> Self {
            Self {
                epoch: AtomicU64::new(0),
                log: Mutex::new((Vec::new(), Vec::new())),
                stop_after,
                refuse_from,
            }
        }

        fn writes(&self) -> Vec<CommandDto> {
            self.log.lock().expect("the fake write log is fresh").0.clone()
        }

        /// Every epoch the worker presented with a scripted frame, in write-attempt order.
        fn presented(&self) -> Vec<u64> {
            self.log.lock().expect("the fake write log is fresh").1.clone()
        }
    }

    impl ControlIo for StopIo {
        fn connect(&self, _port: &str, _baud: u32) -> Result<(), String> {
            Ok(())
        }

        fn disconnect(&self) {}

        fn apply(&self, cmd: &CommandDto) -> Result<(), String> {
            let epoch = self.epoch.load(Ordering::SeqCst);
            self.apply_scripted(cmd, epoch)
        }

        fn apply_scripted(&self, cmd: &CommandDto, stop_epoch: u64) -> Result<(), String> {
            let mut log = self.log.lock().expect("the fake write log is fresh");
            log.1.push(stop_epoch);
            if self.refuse_from.is_some_and(|from| log.0.len() as u64 >= from) {
                self.epoch.fetch_add(1, Ordering::SeqCst);
                return Err(SCRIPTED_STOP_REFUSAL.to_string());
            }
            log.0.push(*cmd);
            if self.stop_after != 0 && log.0.len() as u64 == self.stop_after {
                // The operator's all-stop lands between two scripted frames.
                self.epoch.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        }

        fn stop_epoch(&self) -> u64 {
            self.epoch.load(Ordering::SeqCst)
        }

        fn set_authority(&self, _armed: bool, _released: bool) -> Result<(), String> {
            Ok(())
        }

        fn set_feedforward(&self, _active: bool, _max_power_w: Option<f32>) -> Result<(), String> {
            Ok(())
        }

        fn latch_observed(&self) -> Option<bool> {
            Some(false)
        }

        fn dissect(&self, index: u64) -> DissectOutcome {
            DissectOutcome::Unsupported(format!("stop-epoch stand-in has no ring (index={index})"))
        }

        fn replay(&self, index: u64) -> ReplayOutcome {
            ReplayOutcome::Unsupported(format!("stop-epoch stand-in has no ring (index={index})"))
        }

        fn inject_bad_ctrl(&self) -> InjectOutcome {
            InjectOutcome::Unsupported("stop-epoch stand-in has no port".to_string())
        }
    }

    fn bench_plan(io: &StopIo) -> BenchPlan {
        BenchPlan::new(
            BenchRequest {
                pump_a: 70,
                pump_b: 60,
                fan: 40,
            },
            1,
            (20, 20, 10),
            0,
            None,
            io.stop_epoch(),
        )
    }

    fn drive(io: &StopIo) -> (BenchOutcome, ServiceStatusDto, ServiceRuns) {
        let runs = ServiceRuns::new();
        let run = runs.try_start(ServiceRunKind::Bench).expect("a free slot");
        let plan = bench_plan(io);
        let tick = fresh_tick();
        let latest = move || Some(Arc::clone(&tick));
        let outcome = run_bench_worker(
            &run,
            &runs,
            &plan,
            io,
            &latest,
            &|| Some(false),
            Duration::ZERO,
        );
        let status = runs.status();
        (outcome, status, runs)
    }

    /// R-A1: a stop is a **direct epoch check before the next scripted write**, not a sample of
    /// the 20 Hz projection. The operator's all-stop arrives between two 1 ms frames while the
    /// snapshot this worker reads never mentions it; only the epoch moved. Deterministic: no
    /// thread, no sleep, no wall clock, so the abort point is exact.
    ///
    /// Mutation: remove the epoch comparison in the worker loop (or revert the writer's in-lock
    /// check) and the script writes the rest of its 1000 frames over the operator's all-stop.
    #[test]
    fn a_stop_epoch_aborts_the_bench_worker_before_its_next_scripted_write() {
        // 1) The all-stop lands after three accepted frames; the loop check catches it.
        let io = StopIo::new(3, None);
        let (outcome, status, _runs) = drive(&io);
        assert_eq!(outcome.state, "aborted");
        assert_eq!(outcome.ok, None, "an aborted run does not claim a verdict");
        assert_eq!(outcome.writes, 3, "the stop was not seen before the next frame");
        assert!(
            outcome.detail.contains(REASON_ALL_STOP),
            "the run must name the stop, got: {}",
            outcome.detail
        );
        assert_eq!(io.writes().len(), 3, "a frame landed after the stop");
        assert_eq!(
            io.presented(),
            vec![0, 0, 0],
            "every scripted frame must present the epoch the run captured"
        );
        assert!(status.running.is_empty(), "the run is still registered as running");
        let finished = status.recent.first().expect("the run is in the recent list");
        assert_eq!(finished.state, "aborted");
        assert_eq!(finished.writes_emitted, 3);

        // 2) The stop lands while a frame is in flight: the engine refuses it under the session
        //    lock and the worker aborts with that frame unwritten.
        let io = StopIo::new(0, Some(1));
        let (outcome, _status, _runs) = drive(&io);
        assert_eq!(outcome.state, "aborted");
        assert_eq!(outcome.writes, 1, "the refused frame must not be counted");
        assert_eq!(io.writes().len(), 1, "the refused frame was written anyway");
        assert!(
            outcome.detail.contains("引擎在会话锁内拒绝了写入"),
            "the in-lock refusal must be reported as the stop, got: {}",
            outcome.detail
        );
    }
}
