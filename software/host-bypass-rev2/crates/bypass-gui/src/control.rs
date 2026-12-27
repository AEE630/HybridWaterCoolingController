//! The command gate: the one path from a Tauri command to the wire.
//!
//! Ported from the debug station's `bypass-gui/src/app.rs` (there called `handle` /
//! `handle_setting`). M2-1c1 registered four of the thirteen action commands — `connect`,
//! `disconnect`, `apply`, `set_authority`; M2-1c2 adds `clear_latch` and `set_feedforward`;
//! M2-3 adds the three service-mode byte ops (`dissect`, `replay`, `inject_bad_ctrl`).
//! Every one of them enters here.
//!
//! ## One command at a time
//!
//! Each arm takes the same `turn` mutex first, and holds it for its whole command **except**
//! `connect`'s driver call. That is the serialization the control plane needs: an `apply` cannot
//! interleave with another `apply`, and a second command waits rather than racing the first one's
//! port work. `connect` is the one exception, and it is deliberate: opening a port can take as
//! long as the driver likes (enumeration, a USB re-enumeration), and every later command would
//! queue behind it — including the all-stop, which must never wait on anything. It therefore runs
//! in three phases around the open: the turn is held to judge and to claim the in-flight open,
//! then released for the driver call, then taken again to install the session. The claim is what
//! refuses a second `connect`, so no second handle can be opened. The serial session keeps its own
//! mutex below this one, so the gate orders commands; it does not replace the session lock.
//!
//! ## Preconditions
//!
//! The gate answers the questions a command can settle **before** touching a driver:
//!
//! * is there an I/O handle at all — a serial port, or (debug builds only) the control
//!   fixture's simulated session; an engine that binds neither is refused with
//!   [`NO_SERIAL_IO_REFUSAL`];
//! * was `connect` given a port that is not empty after trimming (`connect 需要非空 port`,
//!   the debug station's own refusal);
//! * did `apply` arrive carrying the self-test flag ([`APPLY_SELFTEST_REFUSAL`]) — bit3 has no
//!   producer in this build (M4-S6's `self_test` is read-only), and `apply` is not it either;
//! * did `clear_latch` arrive with no `cmd` at all ([`CLEAR_LATCH_MISSING_REFUSAL`]) or with a
//!   shape that is not the whole-byte all-stop frame ([`crate::command::latch_clear`]'s own
//!   sentence)? The clearance is the one gesture that may dismiss a real fault, so its shape
//!   rule is judged before anything is opened or written.
//!
//! Everything else is judged by the engine, once, where the heartbeat also reads it: is there
//! an open handle (`link is not open`), does the authority belief permit a write
//! ([`crate::serial_link`]'s held reasons), and does the frame survive
//! [`crate::command::validate`]. Duplicating those here would be a second judge that could
//! drift from the one the 500 ms re-send obeys, so the gate deliberately has no copy of them.
//! The debug control fixture runs the same shared functions (M2-1d); it does not add a second
//! command gate or a second verdict ladder.
//!
//! ## No I/O inside the engine lock
//!
//! The gate never touches `AppState::engine`. It goes through the `Arc<SerialIo>` handle
//! `AppState` cached at construction — the same handle the tick task's service step uses — so a
//! slow port delays this command and nothing else. The engine lock belongs to the 50 ms tick,
//! and the 500 ms heartbeat goes out with it; holding that lock across a driver call would cost
//! the board's 2 s lease. `no_command_waits_for_the_engine_lock` pins it.
//!
//! ## What this step does not build
//!
//! M4-S6 adds two read-only service commands: `self_test` (a structured diagnostic
//! over the published snapshot, with no write path) and `stop_run` (the service-run
//! cancellation switch). Neither takes the command turn or reaches the I/O handle:
//! `stop_run` must observe a cancellation promptly even while another command owns
//! the gate, and `self_test` only reads `AppState::store`. The two run controls
//! `run_bench` / `run_verify` stay unregistered for M4-S7, as does any writer they
//! will need; S7 must go through the same arm/lease/validate gates.
//!
//! The feedforward ladder's five computed slots are projected by both engines; this
//! gate folds the ladder's current component into `apply` (synthesis runs before every gate, so the
//! all-stop shape and the latch notice judge the frame that goes out) and persists the operator's
//! denominator per D5.
//!
//! ## The byte ops are subject to the gate, not beside it
//!
//! `dissect`'s read path and the two outbound ops take the same `turn` mutex as every control
//! command, and they reach the port through the same `AppState::serial_io` handle, so a replay can
//! never interleave with an `apply`'s port work. Their own policy — field table, six ordered gates,
//! prose — is `wire_ops.rs`; this file adds no second copy of any of it. A refusal is an answer
//! (`{"error": …}` inside `Ok`), which is how the debug station distinguished it from an IPC
//! rejection; only the gate's own precondition (no serial handle at all) is an `Err`.

use std::sync::{Arc, Mutex};

use bypass_auto::{AutoParams, AutoSettings, SensorCalibration};
use serde_json::{json, Value};

use crate::calibration::{CalibrationSnapshot, CalibrationStore};
use crate::command::{self, FeedMix};
use crate::dto::{CommandDto, HostAutoDto, SetHostAutoDto};
use crate::engine::AppState;
use crate::host_auto::FallbackDuties;
use crate::log::{bounded, LogEvent, LogLevel, Logger, LogStatusDto};
use crate::quality_run::{
    self, BenchDuty, BenchPlan, RunAccepted, VerifyTimings,
};
use crate::serial_link::{
    already_connected_refusal, feed_max_power_refusal, heartbeat_authority_reason, SessionProbe,
    SerialIo,
};
use crate::service_run::{
    self_test_report, ServiceRunKind, ServiceRuns, ServiceStatusDto,
};
use crate::snapshot::lock_now;
use crate::wire_ops::{
    dissect_reply, inject_reply, replay_reply, DissectOutcome, InjectOutcome, ReplayOutcome,
};

/// The baud a `connect` without one gets. The debug station's own default
/// (`app::handle`'s `args.baud.unwrap_or(115200)`).
pub const DEFAULT_BAUD: u32 = 115200;

/// Refusal for an engine with no control handle at all — and for the three service-mode byte
/// operations, which stay serial-only even on the debug fixture (it has no byte ring to address).
/// The sentence names the switch to the real engine; it never pretends a write happened.
pub const NO_SERIAL_IO_REFUSAL: &str =
    "本机引擎是 fixture（合成数据），没有串口句柄：这条命令既不会打开端口，也不会写出任何字节。\
     要看板子，请用环境变量 BYPASS_GUI_ENGINE=serial 重新启动（release 构建恒为串口引擎）。";

/// Refusal for a blank port, verbatim from the debug station's `app::handle`.
pub const EMPTY_PORT_REFUSAL: &str = "connect 需要非空 port";

/// Refusal for a `connect` that arrives while another one is still opening a port. The open runs
/// without the turn (see the module header), so this claim — not the turn — is what keeps a second
/// handle from being opened; `SerialIo::connect`'s own `client.is_some()` check is the second line
/// of defence.
fn connecting_refusal(port: &str) -> String {
    format!(
        "正在连接（port={port}）：另一次 connect 仍在打开端口，本机不会为同一个会话开第二个句柄。\
         等它返回再看上方 link 字段；要换口，请先 disconnect。"
    )
}

/// The ack for a `connect` whose port was closed underneath it by a `disconnect` that ran while
/// the driver call was in flight. The open itself may have succeeded, but the operator's later
/// command owns the link: no session is stamped and no handle is left installed.
fn disconnected_during_open_ack(port: &str, baud: u32) -> String {
    format!(
        "connect 已打开 port={port}（baud={baud}），但在它返回之前收到了 disconnect：\
         句柄已释放，本次没有把新会话盖到那次关闭上。链路状态只看上方 link 字段。"
    )
}

/// The in-flight claim of one `connect`, held from the moment the gate decides to open until the
/// session is installed. Dropping it releases the claim — including when the driver call unwinds —
/// and it only ever clears its OWN claim, so a guard dropping late can never erase the next
/// connect's claim.
struct ConnectClaim<'a> {
    connecting: &'a Mutex<Option<String>>,
    port: String,
}

impl Drop for ConnectClaim<'_> {
    fn drop(&mut self) {
        let mut claim = lock_now(self.connecting);
        if claim.as_deref() == Some(self.port.as_str()) {
            *claim = None;
        }
    }
}

/// Refusal for `apply` carrying the self-test flag. The debug station's `apply` built every frame
/// with `self_test: false`, so bit3 had exactly one producer (`op=selftest`) there. In this build
/// M4-S6's `self_test` command is **read-only** and sends no frame, so bit3 has no producer; the
/// frozen `CommandDto` still has the flag, so a page could hand it to `apply`, and that would make
/// `apply` a producer of the OCP self-test shape. Refused in words instead of silently cleared,
/// because a caller that set it believes it is sending a self-test.
pub const APPLY_SELFTEST_REFUSAL: &str =
    "apply 不接受 self_test=true：bit3（0x08）是一次性过流自检注入，本构建没有发送它的生产者\
     （M4-S6 的 self_test 只做只读诊断，不写任何帧）；普通 apply 只写泵/风扇帧，\
     自检帧的形状 0/0/0 + 0x08 也不能从这里出去。";

/// Refusal for `clear_latch` with no `cmd`. The frozen signature is `cmd?: CommandDto`, but an
/// absent payload is not "the sliders are all at zero": guessing would make the one gesture that
/// dismisses a real overcurrent fault reachable without the operator stating the frame. The
/// sentence is the debug station's first missing-parameter refusal.
pub const CLEAR_LATCH_MISSING_REFUSAL: &str =
    "缺少参数 pump_a：不接受把缺失当成 0；clear_latch 需要当前命令帧（cmd），三路占空比与整个 \
     switches 字节都必须是 0。";

/// The tag the latch-rejection sentence is put behind, so a rejection reads the same in an ack
/// and in a saved transcript. Ported verbatim from the debug station's `link.rs`.
pub const LATCH_REJECT_TAG: &str = "[LATCH REJECT]";

/// The port-facing surface the gate needs, implemented by [`SerialIo`] on the shipping path.
///
/// It exists so the gate's own contract — the latch being read before the write, the notice being
/// appended to the existing ack, the two settings reaching the engine verbatim — can be tested
/// without a driver. A unit-test stub is not a second engine and is not compiled into the
/// product. The shipping implementors are [`SerialIo`] and, in debug builds only, the control
/// fixture's [`crate::fixture::FixtureIo`]; the latter still refuses the three byte ops because
/// it has no byte ring (the gate never routes them there anyway).
pub(crate) trait ControlIo: Send + Sync {
    fn connect(&self, port: &str, baud: u32) -> Result<(), String>;
    fn disconnect(&self);
    fn apply(&self, cmd: &CommandDto) -> Result<(), String>;
    /// The operator `apply` with the provenance the command surface already knows: `composed`
    /// is whether [`ControlIo::feed_mix`] offered the component that was synthesized into
    /// `cmd`. The engine records it for the heartbeat (R-A9) instead of re-reading the ladder,
    /// so the frame and its provenance come from the same `feed_mix()` call.
    fn apply_composed(&self, cmd: &CommandDto, composed: bool) -> Result<(), String> {
        let _ = composed;
        self.apply(cmd)
    }
    /// M4-S7's scripted writer. The shipping engine runs the same validate /
    /// authority / lease / write path as [`ControlIo::apply`] but refuses instead
    /// of taking the board away from a running host auto, and never performs the
    /// manual-apply `halt`. `stop_epoch` is the run's captured
    /// [`ControlIo::stop_epoch`]; the engine re-checks it under the session lock, so
    /// an operator all-stop or `stop_run` is seen before the next scripted byte even
    /// when the 20 Hz snapshot missed it (R-A1). The default delegates to `apply`, so
    /// a stand-in that never bound a session cannot invent different semantics.
    fn apply_scripted(&self, cmd: &CommandDto, stop_epoch: u64) -> Result<(), String> {
        let _ = stop_epoch;
        self.apply(cmd)
    }
    fn set_manual_override(&self, active: bool) -> Result<(), String> {
        if active { Err("legacy_device_not_confirmed".into()) } else { Ok(()) }
    }
    fn manual_override_active(&self) -> bool {
        false
    }
    fn set_host_fallback(&self, _duties: FallbackDuties) {}
    fn host_fallback(&self) -> FallbackDuties {
        FallbackDuties::default()
    }
    /// Whether the engine's host-auto loop is running. `None` means the engine
    /// cannot answer; S7's run gate treats that as a refusal, never as "off".
    fn host_auto_active(&self) -> Option<bool> {
        None
    }
    /// The engine's monotonic stop epoch. `run_bench` captures it at start and every
    /// scripted write presents it again. The default `0` is a stand-in that never
    /// advances; the shipping engine and the fixture both override it.
    fn stop_epoch(&self) -> u64 {
        0
    }
    fn set_authority(&self, armed: bool, released: bool) -> Result<(), String>;
    fn set_feedforward(&self, active: bool, max_power_w: Option<f32>) -> Result<(), String>;

    /// M4-S4's host auto switch. The engine owns every gate (belief, handle, telemetry,
    /// latch, switches, owner) and returns the state it left behind; the gate adds only the
    /// command-order turn. The default refuses, so a stand-in that never bound the auto host
    /// cannot pretend the mode changed.
    fn set_host_auto(&self, _active: Option<bool>, _settings: Option<AutoSettings>) -> Result<HostAutoDto, String> {
        Err("当前引擎没有绑定上位机自动控制宿主：这个开关没有被任何引擎字段接收，\
             因此本机拒绝登记它，而不是收下确认后丢掉。"
            .to_string())
    }

    /// The component the session's ladder offered on its newest tick, or `None`.
    ///
    /// `apply` reads this **before** it synthesizes, so the frame the safety gates and the latch
    /// notice judge is the frame that will actually go out. The default is `None`: an I/O handle
    /// that binds no feed host cannot invent a component. A live component never changes the
    /// switch byte, the all-stop shape, the lease/authority gate or the heartbeat re-send.
    fn feed_mix(&self) -> Option<FeedMix> {
        None
    }
    fn latch_observed(&self) -> Option<bool>;
    fn dissect(&self, index: u64) -> DissectOutcome;
    fn replay(&self, index: u64) -> ReplayOutcome;
    fn inject_bad_ctrl(&self) -> InjectOutcome;

    /// The session this handle currently holds. The gate asks it twice: before an open (so an
    /// already-open session is refused without touching the driver at all) and after one (so a
    /// `disconnect` that arrived while the port was opening is not overwritten by a stale
    /// install).
    ///
    /// The default is [`SessionProbe::Unknown`], not `Closed`: the debug control fixture has a
    /// simulated session with no port name to report, and reading that as "closed" would deny it
    /// the session boundary its `connect` earns. An implementation that cannot answer is not
    /// asked again — the gate falls back to the engine's own `client.is_some()` refusal.
    fn connected_port(&self) -> SessionProbe {
        SessionProbe::Unknown
    }
}

impl ControlIo for SerialIo {
    fn connect(&self, port: &str, baud: u32) -> Result<(), String> {
        SerialIo::connect(self, port, baud)
    }

    fn disconnect(&self) {
        SerialIo::disconnect(self)
    }

    fn apply(&self, cmd: &CommandDto) -> Result<(), String> {
        SerialIo::apply(self, cmd)
    }

    fn apply_composed(&self, cmd: &CommandDto, composed: bool) -> Result<(), String> {
        SerialIo::apply_composed(self, cmd, composed)
    }

    fn apply_scripted(&self, cmd: &CommandDto, stop_epoch: u64) -> Result<(), String> {
        SerialIo::apply_scripted(self, cmd, stop_epoch)
    }
    fn set_manual_override(&self, active: bool) -> Result<(), String> {
        SerialIo::set_manual_override(self, active)
    }
    fn manual_override_active(&self) -> bool {
        SerialIo::manual_override_active(self)
    }
    fn set_host_fallback(&self, duties: FallbackDuties) {
        SerialIo::set_host_fallback(self, duties);
    }
    fn host_fallback(&self) -> FallbackDuties {
        SerialIo::host_fallback(self)
    }

    fn host_auto_active(&self) -> Option<bool> {
        SerialIo::host_auto_active(self)
    }

    fn stop_epoch(&self) -> u64 {
        SerialIo::stop_epoch(self)
    }

    fn set_authority(&self, armed: bool, released: bool) -> Result<(), String> {
        SerialIo::set_authority(self, armed, released)
    }

    fn set_feedforward(&self, active: bool, max_power_w: Option<f32>) -> Result<(), String> {
        SerialIo::set_feedforward(self, active, max_power_w)
    }

    fn set_host_auto(&self, active: Option<bool>, settings: Option<AutoSettings>) -> Result<HostAutoDto, String> {
        SerialIo::set_host_auto_with_settings(self, active, settings)
    }

    /// The shipping engine's ladder, read from the same `FeedRun` `tick` steps — never from the
    /// session lock, so a parked driver cannot delay an all-stop's synthesis.
    fn feed_mix(&self) -> Option<FeedMix> {
        SerialIo::feed_mix(self)
    }

    fn latch_observed(&self) -> Option<bool> {
        SerialIo::latch_observed(self)
    }

    fn dissect(&self, index: u64) -> DissectOutcome {
        SerialIo::dissect(self, index)
    }

    fn replay(&self, index: u64) -> ReplayOutcome {
        SerialIo::replay(self, index)
    }

    fn inject_bad_ctrl(&self) -> InjectOutcome {
        SerialIo::inject_bad_ctrl(self)
    }

    fn connected_port(&self) -> SessionProbe {
        SerialIo::connected_port(self)
    }
}

/// The command gate. Managed by Tauri next to [`AppState`]; every action command is one method.
pub struct Control {
    app: Arc<AppState>,
    /// The operator's parameter and sensor calibration (M4-S3). The process-wide store owns
    /// `auto-params.json`; test-built gates get [`CalibrationStore::memory`] so no unit test can
    /// read or write the operator's file.
    calibration: CalibrationStore,
    /// The command-order lock: one command at a time, for the whole command — except the driver
    /// call inside `connect`, which is bracketed by two short turns instead.
    turn: Mutex<()>,
    /// The port an in-flight `connect` is opening. `Some` is what refuses a second connect while
    /// the first one's driver call is outside the turn; it is set and cleared under the turn, so
    /// the gate's two phases cannot disagree about who is opening.
    connecting: Mutex<Option<String>>,
    /// M4-S6's service jobs. Bookkeeping only: the manager holds no I/O handle, and
    /// `stop_run` only flips cancellation flags. See `service_run.rs`.
    runs: ServiceRuns,
    /// M4-S8's JSONL event log. Enqueue-only on every command path; the writer thread owns
    /// all disk I/O and never takes the command turn or the engine lock.
    logger: Arc<Logger>,
    /// Test-only stand-in for the port handle. `None` in every shipped build: production goes
    /// through `AppState::serial_io`, or the debug fixture's `AppState::fixture_io`.
    #[cfg(test)]
    test_io: Option<Arc<dyn ControlIo>>,
}

impl Control {
    /// Test-only gate over a memory store: no test may read or write the operator's file.
    #[cfg(test)]
    pub fn new(app: Arc<AppState>) -> Arc<Self> {
        Self::with_calibration(app, CalibrationStore::memory())
    }

    /// The test gate: a memory store and a disabled logger, so no unit test touches the
    /// operator's `auto-params.json` or log. The shell uses
    /// [`Control::with_calibration_and_logger`].
    #[cfg(test)]
    pub fn with_calibration(app: Arc<AppState>, calibration: CalibrationStore) -> Arc<Self> {
        Self::with_calibration_and_logger(app, calibration, Logger::disabled())
    }

    /// The shell's constructor: the process-wide log under the production app-data directory.
    pub fn with_calibration_and_logger(
        app: Arc<AppState>,
        calibration: CalibrationStore,
        logger: Arc<Logger>,
    ) -> Arc<Self> {
        let control = Arc::new(Self {
            app,
            calibration,
            turn: Mutex::new(()),
            connecting: Mutex::new(None),
            runs: ServiceRuns::with_logger(Arc::clone(&logger)),
            logger,
            #[cfg(test)]
            test_io: None,
        });
        if let (Some(dir), Ok(io)) = (control.calibration.directory(), control.control_io()) {
            let loaded = crate::program_files::read_section(Some(dir), "host_auto_fallback")
                .and_then(|value| {
                    value
                        .map(serde_json::from_value::<FallbackDuties>)
                        .transpose()
                        .map_err(|error| error.to_string())
                });
            match loaded {
                Ok(Some(duties)) if duties.valid() => io.set_host_fallback(duties),
                Ok(None) => {}
                outcome => control.log_command(
                    LogLevel::Warn,
                    "command",
                    "host_fallback_invalid",
                    json!({ "error": outcome.err().as_deref().unwrap_or("duty-out-of-range") }),
                ),
            }
        }
        control
    }

    /// Test-only: a gate over a recording stub instead of a serial handle.
    #[cfg(test)]
    fn with_io(app: Arc<AppState>, io: Arc<dyn ControlIo>) -> Arc<Self> {
        Self::with_io_and_calibration(app, io, CalibrationStore::memory())
    }

    /// Test-only: the stub gate over an explicit calibration store, so a failing save can be
    /// driven without touching the operator's file (R-A8).
    #[cfg(test)]
    fn with_io_and_calibration(
        app: Arc<AppState>,
        io: Arc<dyn ControlIo>,
        calibration: CalibrationStore,
    ) -> Arc<Self> {
        Arc::new(Self {
            app,
            calibration,
            turn: Mutex::new(()),
            connecting: Mutex::new(None),
            runs: ServiceRuns::new(),
            logger: Logger::disabled(),
            test_io: Some(io),
        })
    }

    /// The port-facing handle. The three service-mode byte ops use this one only: a fixture has
    /// no byte ring, so those ops keep answering [`NO_SERIAL_IO_REFUSAL`] even in debug builds.
    /// Never takes `AppState::engine`.
    fn io(&self) -> Result<Arc<dyn ControlIo>, String> {
        #[cfg(test)]
        if let Some(io) = self.test_io.as_ref() {
            return Ok(Arc::clone(io));
        }
        match self.app.serial_io.as_ref() {
            Some(io) => {
                let io: Arc<dyn ControlIo> = io.clone();
                Ok(io)
            }
            None => Err(NO_SERIAL_IO_REFUSAL.to_string()),
        }
    }

    /// The handle the six control commands use: the real port when one exists, otherwise (debug
    /// builds only) the control fixture's simulated session. A release build has no second arm,
    /// so the variable cannot select a mock (D3). The byte ops deliberately keep using [`Self::io`].
    fn control_io(&self) -> Result<Arc<dyn ControlIo>, String> {
        #[cfg(test)]
        if let Some(io) = self.test_io.as_ref() {
            return Ok(Arc::clone(io));
        }
        if let Some(io) = self.app.serial_io.as_ref() {
            let io: Arc<dyn ControlIo> = io.clone();
            return Ok(io);
        }
        #[cfg(debug_assertions)]
        if let Some(io) = self.app.fixture_io.as_ref() {
            let io: Arc<dyn ControlIo> = io.clone();
            return Ok(io);
        }
        Err(NO_SERIAL_IO_REFUSAL.to_string())
    }

    #[cfg(windows)]
    pub fn flush_update_log(&self) {
        self.logger.flush(std::time::Duration::from_millis(1_500));
    }

    #[cfg(windows)]
    pub fn install_with_link_closed<T>(&self, install: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let _turn = lock_now(&self.turn);
        if lock_now(&self.connecting).is_some()
            || self.control_io().is_ok_and(|io| io.connected_port() != SessionProbe::Closed)
            || !self.runs.status().running.is_empty()
        {
            return Err("software_disconnect_required".into());
        }
        install()
    }

    /// Test-only: run one body under the very lock every action command takes, so a slow
    /// command body can be stood in for without a port.
    #[cfg(test)]
    fn hold_turn<R>(&self, body: impl FnOnce() -> R) -> R {
        let _turn = lock_now(&self.turn);
        body()
    }

    /// Open the operator's port using the same command gate as a bound startup connection.
    ///
    /// Three phases, and the middle one holds no lock at all:
    ///
    /// 1. **under the turn** — judge and claim. A blank port, a handle that already holds a
    ///    session, and a connect already in flight are all refused here, before the driver is
    ///    touched; then the in-flight claim is recorded.
    /// 2. **no lock** — the driver call. A slow `open` must not queue a later `apply`/`disconnect`
    ///    behind it (Tier 4 moved the session lock out of the open; this moves the command-order
    ///    lock too), and the serial session mutex is not held either, so the heartbeat of an
    ///    already-serviced link keeps running.
    /// 3. **under the turn again** — release the claim, then return the open's result. The session
    ///    boundary is stamped only while the handle still holds THIS connection and no
    ///    `disconnect` has run since phase 1: one that arrived after the install already dropped
    ///    the handle, and one that arrived before it is followed by a late install that phase 3
    ///    drops here. A second stamp would claim a session that no longer exists. The ack says
    ///    which of the two happened, so the operator is never told "connected" by a click whose
    ///    port was closed underneath it.
    pub fn connect(&self, port: &str, baud: Option<u32>) -> Result<String, String> {
        self.connect_if(port, baud, || true).map(|(message, _)| message)
    }

    pub(crate) fn connect_if(
        &self,
        port: &str,
        baud: Option<u32>,
        current: impl Fn() -> bool,
    ) -> Result<(String, Option<u64>), String> {
        let mut installed = None;
        let result = (|| -> Result<String, String> {
            // Phase 1 — judge and claim, under the turn.
            let (io, port, baud, boundary) = {
                let _turn = lock_now(&self.turn);
                let io = self.control_io()?;
                let port = port.trim();
                if port.is_empty() {
                    return Err(EMPTY_PORT_REFUSAL.to_string());
                }
                if let Some(in_flight) = lock_now(&self.connecting).clone() {
                    return Err(connecting_refusal(&in_flight));
                }
                if let SessionProbe::Open(held) = io.connected_port() {
                    return Err(already_connected_refusal(&held));
                }
                if !current() {
                    return Err("startup_cancelled".into());
                }
                *lock_now(&self.connecting) = Some(port.to_string());
                (
                    io,
                    port.to_string(),
                    baud.unwrap_or(DEFAULT_BAUD),
                    self.app.session_id(),
                )
            };

            // Phase 2 — the driver call, outside every lock this file owns.
            let claim = ConnectClaim {
                connecting: &self.connecting,
                port: port.clone(),
            };
            let opened = io.connect(&port, baud);

            // Phase 3 — release the claim and finish, under the turn.
            let _turn = lock_now(&self.turn);
            drop(claim);
            opened?;
            let still_current = match io.connected_port() {
                SessionProbe::Open(current) => current == port,
                SessionProbe::Closed => false,
                // Cannot say (the debug fixture's simulated session): the `Ok` above is the whole of
                // the evidence there is, so it is read as the current connection.
                SessionProbe::Unknown => true,
            };
            if !still_current {
                return Ok(disconnected_during_open_ack(&port, baud));
            }
            // The handle may have been installed *after* the disconnect that ran while the driver call
            // was still in flight. `connected_port` cannot see that ordering — it only sees the handle
            // the install left behind — so the session boundary is the evidence: any boundary since
            // phase 1 is a `disconnect` (another connect cannot pass the claim), and it owns the link.
            // Drop the late handle instead of reporting a connection the operator already closed.
            if self.app.session_id() != boundary {
                io.disconnect();
                return Ok(disconnected_during_open_ack(&port, baud));
            }
            // A connection is a session boundary (M1-CONTRACT §2): the shell re-stamps `session_id`.
            installed = Some(self.app.begin_session());
            Ok(format!(
                "connect 已返回成功（port={port} baud={baud}）。链路是否真的在收，只看上方 link 字段。"
            ))
        })();
        let ok = result.is_ok();
        self.log_command(
            if ok { LogLevel::Info } else { LogLevel::Warn },
            "connection",
            if ok { "connect_ok" } else { "connect_refused" },
            json!({
                "port": port.trim(),
                "baud": baud.unwrap_or(DEFAULT_BAUD),
                "ok": ok,
                "error": result.as_ref().err().map(|error| bounded(error)),
            }),
        );
        result.map(|message| (message, installed))
    }

    // A manual disconnect/reconnect (even on the same COM number) owns the
    // new session. Never register a boot ticket or clean it up on that session.
    pub(crate) fn poll_startup(
        &self,
        installed: u64,
        register: impl FnOnce() -> Option<bool>,
    ) -> bool {
        let _turn = lock_now(&self.turn);
        if self.app.session_id() != installed {
            return true;
        }
        match register() {
            Some(finished) => finished,
            None => {
                if let Ok(io) = self.control_io() {
                    io.disconnect();
                    self.app.begin_session();
                }
                true
            }
        }
    }

    /// Drop the handle. Unconditional by design: the operator asked for the port to be let go,
    /// and a closed link has nothing left to refuse. The confirmation dialog that must precede
    /// this (D4: "兜底不是停止") is the frontend's, not the backend's.
    pub fn disconnect(&self) -> Result<String, String> {
        let mut v2_telemetry_present = false;
        let result = (|| -> Result<String, String> {
            let _turn = lock_now(&self.turn);
            let io = self.control_io()?;
            v2_telemetry_present = self
                .app
                .serial_io
                .as_ref()
                .is_some_and(|serial| serial.v2_telemetry_present());
            io.disconnect();
            self.app.begin_session();
            Ok("disconnect 完成：串口句柄已释放。".to_string())
        })();
        let ok = result.is_ok();
        self.log_command(
            if ok { LogLevel::Info } else { LogLevel::Warn },
            "connection",
            if ok { "disconnect_ok" } else { "disconnect_refused" },
            json!({
                "ok": ok,
                "error": result.as_ref().err().map(|error| bounded(error)),
            }),
        );
        if ok {
            // The bundle is written on a short-lived thread after the ack path is done; no
            // IPC command was added for export (D6, S8 scope).
            self.export_diagnostics("disconnect", v2_telemetry_present);
        }
        result
    }

    /// Write one operator-shaped control frame. This is also the all-stop path (D4): the
    /// frontend's 800 ms hold sends the same `apply` with `0/0/0 + switches=0x00`, because no
    /// emergency stop may depend on a command name of its own.
    pub fn apply(&self, cmd: &CommandDto) -> Result<String, String> {
        let result = (|| -> Result<String, String> {
            let _turn = lock_now(&self.turn);
            if cmd.self_test {
                return Err(APPLY_SELFTEST_REFUSAL.to_string());
            }
            let io = self.control_io()?;
            // One of the surface's TWO synthesis call sites (the other is `clear_latch`, whose
            // whole-byte-zero frame must never be fed). The component is read from the same ladder
            // `tick` stepped, and synthesis runs **before** every gate below: the all-stop rule, the
            // latch notice and the engine's own `validate`/lease checks all judge the frame that will
            // actually go out. `synthesize` returns an all-stop or bit3 frame untouched, so the stop
            // and clearance shapes cannot gain a byte here.
            let mix = io.feed_mix();
            let mix = if io.manual_override_active() { None } else { mix };
            let sent = command::synthesize(cmd, mix);
            // The latch is read BEFORE the write, and that ordering is the difference between a fact
            // and a lie: a frame's rejection is decided by the state the board was in when the frame
            // landed. Reading it afterwards would let a write that creates a latch announce itself as
            // something the board threw away. `the_notice_reflects_the_latch_before_the_write...`
            // pins the order. The notice judges `sent`, the post-mix frame.
            let latched = io.latch_observed();
            // `composed` is whether that component actually moved a duty byte: a live ladder at
            // 0 W yields `Some(0, 0)`, and the frame it synthesizes is the operator's request
            // verbatim, so the heartbeat may renew it (R-A9).
            io.apply_composed(&sent, mix.is_some_and(command::FeedMix::contributes))?;
            // The receipt restates the frame the wire carried (post-mix), never a copy of the request.
            Ok(with_latch_notice(latched, &sent, applied_detail(cmd, &sent, mix)))
        })();
        let ok = result.is_ok();
        self.log_command(
            if ok { LogLevel::Info } else { LogLevel::Warn },
            "command",
            if ok { "apply_ok" } else { "apply_refused" },
            json!({
                "command": "apply",
                "pump_a": cmd.pump_a,
                "pump_b": cmd.pump_b,
                "fan": cmd.fan,
                "switches": cmd.switches,
                "seq": cmd.seq,
                "self_test": cmd.self_test,
                "ok": ok,
                "error": result.as_ref().err().map(|error| bounded(error)),
            }),
        );
        result
    }

    /// Write the latch-clearance frame: `0/0/0` duties with the **whole** `switches` byte `0x00`.
    ///
    /// `cmd` is the panel's current commanded state and is only a *request*: the whole-byte rule
    /// lives in [`command::latch_clear`], which refuses anything else before a byte is written.
    /// Synthesis is applied to the built frame exactly as on the `apply` path, and the all-stop
    /// shape is the one synthesis returns untouched, so a feed switch can never move the frame
    /// that dismisses a real fault.
    pub fn clear_latch(&self, cmd: Option<&CommandDto>) -> Result<String, String> {
        let result = (|| -> Result<String, String> {
            let _turn = lock_now(&self.turn);
            let requested = cmd.ok_or_else(|| CLEAR_LATCH_MISSING_REFUSAL.to_string())?;
            // The shape is judged before any driver is touched: a dirty clearance is refused even on
            // an engine with no handle, and the refusal costs no session.
            let frame = command::latch_clear(requested.seq, requested)?;
            let io = self.control_io()?;
            let sent = command::synthesize(&frame, None);
            io.apply(&sent)?;
            Ok(cleared_detail(&sent))
        })();
        let ok = result.is_ok();
        self.log_command(
            if ok { LogLevel::Info } else { LogLevel::Warn },
            "command",
            if ok { "clear_latch_ok" } else { "clear_latch_refused" },
            json!({
                "command": "clear_latch",
                "pump_a": cmd.map(|cmd| cmd.pump_a),
                "pump_b": cmd.map(|cmd| cmd.pump_b),
                "fan": cmd.map(|cmd| cmd.fan),
                "switches": cmd.map(|cmd| cmd.switches),
                "seq": cmd.map(|cmd| cmd.seq),
                "ok": ok,
                "error": result.as_ref().err().map(|error| bounded(error)),
            }),
        );
        result
    }

    /// Store the operator's control-authority belief. No byte reaches the board: the belief's
    /// only physical effect is that the engine stops writing, and the board's own 2 s lease then
    /// expires.
    pub fn set_authority(&self, armed: bool, released: bool) -> Result<String, String> {
        let result = (|| -> Result<String, String> {
            let _turn = lock_now(&self.turn);
            let io = self.control_io()?;
            io.set_authority(armed, released)?;
            Ok(belief_detail(armed, released))
        })();
        let ok = result.is_ok();
        self.log_command(
            if ok { LogLevel::Info } else { LogLevel::Warn },
            "command",
            if ok { "set_authority_ok" } else { "set_authority_refused" },
            json!({
                "command": "set_authority",
                "armed": armed,
                "released": released,
                "ok": ok,
                "error": result.as_ref().err().map(|error| bounded(error)),
            }),
        );
        result
    }

    /// Store the operator's feed parameters. No byte reaches the board and no component is
    /// computed here: the two values are host-side calibration, never [`CommandDto`] fields, so
    /// the 500 ms re-send cannot replay a component after its input went stale. The five computed
    /// slots are projected by the engines' ladders; this arm only registers the pair (and the
    /// engine persists the denominator per D5, returning a save failure verbatim).
    pub fn set_feedforward(&self, active: bool, max_power_w: Option<f32>) -> Result<String, String> {
        let result = (|| -> Result<String, String> {
            let _turn = lock_now(&self.turn);
            // The denominator is judged before any handle question: M3's normalization divides by it,
            // so 0, a negative number, inf or NaN is refused here even on an engine with no port.
            // `None` is a stated absence and stays legal.
            if let Some(refusal) = feed_max_power_refusal(max_power_w) {
                return Err(refusal);
            }
            let io = self.control_io()?;
            io.set_feedforward(active, max_power_w)?;
            // TODO(D5): the denominator is persisted by the engine's feed host (`feed.rs`), and this
            // gate forwards the library's save error verbatim; the remaining open question is what an
            // operator **clearing** it should leave on disk (the implemented shape removes the file —
            // see `feed.rs`'s module TODO(D5)). `active` is never persisted.
            Ok(feed_detail(active, max_power_w))
        })();
        let ok = result.is_ok();
        self.log_command(
            if ok { LogLevel::Info } else { LogLevel::Warn },
            "command",
            if ok { "set_feedforward_ok" } else { "set_feedforward_refused" },
            json!({
                "command": "set_feedforward",
                "active": active,
                "max_power_w": max_power_w,
                "ok": ok,
                "error": result.as_ref().err().map(|error| bounded(error)),
            }),
        );
        result
    }

    /// M4-S4: enable/disable the host auto loop, optionally saving the operator's calibration
    /// in the same call (the owner-approved 17th command, widened in the rescue).
    ///
    /// **Enable** validates and persists the calibration **before** the engine sees the
    /// request: a bad or unsavable calibration refuses the whole call, changes neither the file
    /// nor the store, and never starts a loop — there is no half-enabled state.
    ///
    /// **Disable must always succeed** (R-A8 / FC2-01). The engine is stopped first, before any
    /// disk work; a calibration sent with the stop is persisted afterwards, best-effort. A
    /// failed save therefore leaves auto stopped and the reply carries the store's error in
    /// `persist_error` — it never turns a stop into a refusal that lets the 20 Hz loop keep
    /// writing. Each half may be sent alone; the omitted half keeps the store's current value.
    /// Without a switch the engine applies settings under its session lock and preserves its phase.
    ///
    /// The engine holds the belief, telemetry, latch, switch and owner rules and returns the
    /// state it left behind; a running loop reconfigures its live controller with the new
    /// settings (integrators kept, clamped into the new band). The reply flattens the auto
    /// state and the calibration snapshot — still no tick key. Taking the turn here is what
    /// orders an enable/disable against a manual `apply`; the 50 ms writer itself stays in
    /// [`SerialIo::service`].
    pub fn set_host_auto(
        &self,
        active: Option<bool>,
        params: Option<AutoParams>,
        sensors: Option<SensorCalibration>,
    ) -> Result<SetHostAutoDto, String> {
        let result = (|| -> Result<SetHostAutoDto, String> {
            let _turn = lock_now(&self.turn);
            let io = self.control_io()?;
            if active.is_none() && params.is_none() && sensors.is_none() {
                return Err("请指定自动控制开关或要保存的标定。".into());
            }
            if active == Some(false) {
                // Stop first: this is the one half that may never be blocked by a disk.
                let auto = io.set_host_auto(Some(false), None)?;
                let persist_error = if params.is_some() || sensors.is_some() {
                    let current = self.calibration.host_auto();
                    match self.calibration.update(
                        params.unwrap_or(current.params),
                        sensors.unwrap_or(current.sensors),
                    ) {
                        Ok(_) => None,
                        Err(error) => Some(error),
                    }
                } else {
                    None
                };
                return Ok(SetHostAutoDto {
                    auto,
                    calibration: self.calibration.host_auto().snapshot(),
                    persist_error,
                });
            }
            // Persist before applying settings or explicitly starting the loop.
            let settings = if params.is_some() || sensors.is_some() {
                let current = self.calibration.host_auto();
                let applied = self.calibration.update(
                    params.unwrap_or(current.params),
                    sensors.unwrap_or(current.sensors),
                )?;
                applied.auto_settings()
            } else {
                // The store is authoritative even for a plain switch: a process that loaded
                // `auto-params.json` must start its loop with that calibration, not the factory one.
                self.calibration.host_auto().auto_settings()
            };
            let auto = io.set_host_auto(active, Some(settings))?;
            Ok(SetHostAutoDto {
                auto,
                calibration: self.calibration.host_auto().snapshot(),
                persist_error: None,
            })
        })();
        let mut data = json!({
            "command": "set_host_auto",
            "active": active,
            "params_supplied": params.is_some(),
            "calibration_supplied": sensors.is_some(),
            "ok": result.is_ok(),
            "error": result.as_ref().err().map(|error| bounded(error)),
        });
        if let Ok(dto) = &result {
            data["phase"] = json!(dto.auto.phase);
            data["reason"] = json!(dto.auto.reason);
            data["heartbeat_suspended"] = json!(dto.auto.heartbeat_suspended);
            data["revision"] = json!(dto.calibration.revision);
            data["persist_error"] = json!(dto.persist_error.as_deref().map(bounded));
        }
        self.log_command(
            if result.is_ok() { LogLevel::Info } else { LogLevel::Warn },
            "command",
            if result.is_ok() { "set_host_auto_ok" } else { "set_host_auto_refused" },
            data,
        );
        result
    }

    /// The calibration snapshot `engine_mode` appends and the settings page adopts at boot.
    /// Read-only; no wire path and no tick key.
    pub fn calibration_snapshot(&self) -> CalibrationSnapshot {
        self.calibration.host_auto().snapshot()
    }

    /// M4-S8: the read-only `engine_mode.logging` object. Append-only, not a tick key, and no
    /// new command: the settings page shows size/rotation/export status from this existing read.
    pub fn logging_status(&self) -> LogStatusDto {
        self.logger.status()
    }

    fn log_command(&self, level: LogLevel, event: &'static str, code: &'static str, data: Value) {
        self.logger
            .record(LogEvent::new(level, event, code, data).with_session(self.app.session_id()));
    }

    /// Start one diagnostics bundle on a short-lived thread. Called after the ack path has left
    /// the command turn, so disk work cannot delay a disconnect. The bundle is written under the
    /// fixed app-data `diagnostics/` directory only (D6).
    fn export_diagnostics(&self, reason: &'static str, v2_telemetry_present: bool) {
        let snapshot = self.app.store.latest();
        let wire = self
            .app
            .store
            .wire_page(Some(crate::export::MAX_EXPORT_FRAMES))
            .entries;
        self.logger.export_async(snapshot, wire, reason, v2_telemetry_present);
    }

    /// M4-S6's read-only self-test. It registers a short-lived service run, reads the
    /// newest published tick and returns the structured report from
    /// [`crate::service_run::self_test_report`].
    ///
    /// **Deliberately outside the command turn and the I/O handle.** The report is a
    /// diagnostic over an already-published snapshot: it cannot arm, apply, clear a
    /// latch or write a duty frame, and taking the turn would let a long command delay
    /// the answer for no safety benefit. `writes_emitted` is therefore a fact (0), not
    /// a promise.
    pub fn self_test(&self) -> Result<Value, String> {
        let run = self.runs.start(ServiceRunKind::SelfTest);
        let snapshot = self.app.store.latest();
        let report = self_test_report(&run, snapshot.as_deref());
        let state = report.state;
        self.runs.finish(run.id, state);
        serde_json::to_value(report).map_err(|err| format!("self_test 结果序列化失败：{err}"))
    }

    /// M4-S6's `stop_run`: cancel every running service job and advance the engine's stop epoch,
    /// then return at once.
    ///
    /// Idempotent and safe with nothing running (`reason=nothing_running`). Cancelling is not
    /// only the worker flag: the epoch makes the 500 ms pump refuse to renew the last scripted
    /// duty and makes the next scripted write refuse under the session lock, so a cancelled bench
    /// cannot leave pumps/fan at a scripted duty (R-A2/R-A1). It still sends **no** all-stop or
    /// duty frame: all-stop is `apply`'s `0/0/0 + switches=0x00` gesture with its own semantics,
    /// and the board's 1 s link / 2 s lease fallback remains the authority after a service run
    /// stops. The epoch bump is a lock-free atomic store, so this command never takes the turn
    /// and never waits on a driver write.
    pub fn stop_run(&self) -> Result<Value, String> {
        let outcome = self.runs.cancel_all();
        if let Some(io) = self.app.serial_io.as_ref() {
            io.cancel_service_renewal();
        }
        #[cfg(debug_assertions)]
        if let Some(io) = self.app.fixture_io.as_ref() {
            io.cancel_service_renewal();
        }
        Ok(json!({
            "accepted": true,
            "reason": outcome.reason(),
        }))
    }

    /// M4-S7's `run_bench`: validate, gate and register the scripted soak, then
    /// return the run id. The worker owns the write loop; this method holds no
    /// command turn and no I/O lock while the run is alive.
    ///
    /// `confirm` is the service panel's explicit two-step confirmation. The
    /// backend has no separate mode switch (M2-CONTRACT §7.7), so `false` is
    /// refused as `service-mode-required`; the UI cannot reach this name from the
    /// first-level navigation (D12).
    pub fn run_bench(
        self: &Arc<Self>,
        duty: Option<BenchDuty>,
        duration_s: u64,
        confirm: bool,
    ) -> Result<RunAccepted, String> {
        if !confirm {
            return Ok(RunAccepted::refused(quality_run::REASON_SERVICE_MODE));
        }
        let (request, duration) = match quality_run::parse_bench(duty, duration_s) {
            Ok(parsed) => parsed,
            Err(reason) => return Ok(RunAccepted::refused(reason)),
        };
        let io = match self.control_io() {
            Ok(io) => io,
            Err(_) => return Ok(RunAccepted::refused(quality_run::REASON_NO_CHANNEL)),
        };
        if io.manual_override_active() {
            return Ok(RunAccepted::refused("manual-override-active"));
        }
        let latest = self.app.store.latest();
        let auto = io.host_auto_active();
        if let Some(reason) = quality_run::start_refusal(latest.as_deref(), auto, true) {
            return Ok(RunAccepted::refused(reason));
        }
        let Some(tick) = latest else {
            return Ok(RunAccepted::refused(quality_run::REASON_TELEMETRY_MISSING));
        };
        let baseline = tick.telemetry.as_ref().map_or((0, 0, 0), |telemetry| {
            (
                telemetry.applied_pump_a_duty.min(100),
                telemetry.applied_pump_b_duty.min(100),
                telemetry.applied_fan_duty.min(100),
            )
        });
        let plan = BenchPlan::new(
            request,
            duration,
            baseline,
            tick.session_id,
            tick.command.map(|cmd| cmd.seq),
            io.stop_epoch(),
        );
        let Some(run) = self.runs.try_start(ServiceRunKind::Bench) else {
            return Ok(RunAccepted::refused(quality_run::REASON_RUN_IN_PROGRESS));
        };
        let run_id = run.id;
        let control = Arc::clone(self);
        let worker_io = Arc::clone(&io);
        let worker_run = run.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("service-bench-{run_id}"))
            .spawn(move || {
                let snapshot_control = Arc::clone(&control);
                let latest = move || snapshot_control.app.store.latest();
                let auto_io = Arc::clone(&worker_io);
                let auto = move || auto_io.host_auto_active();
                quality_run::run_bench_worker(
                    &worker_run,
                    &control.runs,
                    &plan,
                    worker_io.as_ref(),
                    &latest,
                    &auto,
                    quality_run::BENCH_INTERVAL,
                );
            });
        if let Err(error) = spawned {
            self.runs.finish(run_id, "failed");
            return Err(format!("run_bench 工作线程启动失败：{error}"));
        }
        Ok(RunAccepted::accepted(run_id))
    }

    pub fn set_manual_override(&self, active: bool, confirm: bool) -> Result<bool, String> {
        let _turn = lock_now(&self.turn);
        if active && !confirm {
            return Err("service-mode-required".into());
        }
        if active && !self.runs.status().running.is_empty() {
            return Err("run-in-progress".into());
        }
        let io = self.control_io()?;
        io.set_manual_override(active)?;
        self.log_command(LogLevel::Warn, "command", "manual_override", json!({"active": active}));
        Ok(io.manual_override_active())
    }

    pub fn manual_override_active(&self) -> bool {
        self.control_io().is_ok_and(|io| io.manual_override_active())
    }

    pub fn host_fallback(&self) -> FallbackDuties {
        self.control_io().map(|io| io.host_fallback()).unwrap_or_default()
    }

    pub fn set_host_fallback(
        &self,
        duties: FallbackDuties,
        confirm: bool,
    ) -> Result<FallbackDuties, String> {
        if !confirm {
            return Err("service-mode-required".into());
        }
        if !duties.valid() {
            return Err("duty-out-of-range".into());
        }
        let _turn = lock_now(&self.turn);
        let io = self.control_io()?;
        if self.calibration.is_persistent() {
            crate::program_files::write_section(
                self.calibration.directory(),
                "host_auto_fallback",
                json!(duties),
            )?;
        }
        io.set_host_fallback(duties);
        self.log_command(LogLevel::Info, "command", "host_fallback_saved", json!(duties));
        Ok(duties)
    }

    /// M4-S7's `run_verify`: the same start gate and registration, then a
    /// read-only walk. No `ControlIo` is handed to the worker, so it has no write
    /// path at all; `writes_emitted: 0` is the only value it can report.
    pub fn run_verify(self: &Arc<Self>, confirm: bool) -> Result<RunAccepted, String> {
        self.run_verify_with(confirm, VerifyTimings::production())
    }

    fn run_verify_with(
        self: &Arc<Self>,
        confirm: bool,
        timings: VerifyTimings,
    ) -> Result<RunAccepted, String> {
        if !confirm {
            return Ok(RunAccepted::refused(quality_run::REASON_SERVICE_MODE));
        }
        let io = match self.control_io() {
            Ok(io) => io,
            Err(_) => return Ok(RunAccepted::refused(quality_run::REASON_NO_CHANNEL)),
        };
        let latest = self.app.store.latest();
        let auto = io.host_auto_active();
        if let Some(reason) = quality_run::start_refusal(latest.as_deref(), auto, true) {
            return Ok(RunAccepted::refused(reason));
        }
        let Some(run) = self.runs.try_start(ServiceRunKind::Verify) else {
            return Ok(RunAccepted::refused(quality_run::REASON_RUN_IN_PROGRESS));
        };
        let run_id = run.id;
        let control = Arc::clone(self);
        let worker_run = run.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("service-verify-{run_id}"))
            .spawn(move || {
                let snapshot_control = Arc::clone(&control);
                let latest = move || snapshot_control.app.store.latest();
                let auto_io = Arc::clone(&io);
                let auto = move || auto_io.host_auto_active();
                quality_run::run_verify_worker(&worker_run, &control.runs, &latest, &auto, timings);
            });
        if let Err(error) = spawned {
            self.runs.finish(run_id, "failed");
            return Err(format!("run_verify 工作线程启动失败：{error}"));
        }
        Ok(RunAccepted::accepted(run_id))
    }

    /// The run-manager status `engine_mode` appends (an existing read-only command, not
    /// a tick key). A running job shows `cancel_requested`; the recent list is the
    /// result list the service panel renders.
    pub fn service_status(&self) -> ServiceStatusDto {
        self.runs.status()
    }

    /// Test-only: register a service job so the stop path can be driven without waiting
    /// for S7's workers.
    #[cfg(test)]
    fn start_service_run_for_test(&self, kind: ServiceRunKind) -> crate::service_run::ServiceRun {
        self.runs.start(kind)
    }

    /// Test-only: finish a job registered by [`Self::start_service_run_for_test`].
    #[cfg(test)]
    fn finish_service_run_for_test(&self, id: u64, state: &'static str) {
        self.runs.finish(id, state);
    }

    /// Read-only dissection of ONE recorded byte unit. The op cannot actuate (`SerialIo::dissect`
    /// has no send call on its path), so the only thing this arm adds is the turn and the handle
    /// question. A missing/unknown index is answered by the engine's own `wire_index_unavailable`
    /// text **inside** the returned object — a refusal is an answer here, not an `Err`.
    pub fn dissect(&self, index: u64) -> Result<Value, String> {
        let _turn = lock_now(&self.turn);
        let io = self.io()?;
        Ok(dissect_reply(&io.dissect(index)))
    }

    /// Re-send ONE unit this host already recorded as `tx`. One input only — the ordinal — and the
    /// six ordered gates are [`crate::wire_ops::replay_gates`], run by the engine before it writes
    /// with a fresh seq. This command cannot say *what* to send, so it cannot be a raw-send path.
    pub fn replay(&self, index: u64) -> Result<Value, String> {
        let result = (|| -> Result<Value, String> {
            let _turn = lock_now(&self.turn);
            let io = self.io()?;
            Ok(replay_reply(&io.replay(index)))
        })();
        let refused = result.is_err()
            || result
                .as_ref()
                .ok()
                .and_then(|value| value.get("error"))
                .is_some();
        self.log_command(
            if refused { LogLevel::Warn } else { LogLevel::Info },
            "command",
            if refused { "replay_refused" } else { "replay_ok" },
            json!({
                "command": "replay",
                "index": index,
                "ok": !refused,
                "error": result.as_ref().err().map(|error| bounded(error)),
            }),
        );
        result
    }

    /// The library's one rejection probe. **Takes no caller input at all**: the arity of this method
    /// is `&self`, and the Tauri command's is `State` only, so there is no parameter to smuggle
    /// bytes, duties, a switch byte or a seq through. Read-only in effect but it does write one
    /// frame the board must reject — hence it is not grouped with `dissect`/`get_wire`.
    pub fn inject_bad_ctrl(&self) -> Result<Value, String> {
        let result = (|| -> Result<Value, String> {
            let _turn = lock_now(&self.turn);
            let io = self.io()?;
            Ok(inject_reply(&io.inject_bad_ctrl()))
        })();
        let refused = result.is_err()
            || result
                .as_ref()
                .ok()
                .and_then(|value| value.get("error"))
                .is_some();
        self.log_command(
            if refused { LogLevel::Warn } else { LogLevel::Info },
            "command",
            if refused { "inject_bad_ctrl_refused" } else { "inject_bad_ctrl_ok" },
            json!({
                "command": "inject_bad_ctrl",
                "ok": !refused,
                "error": result.as_ref().err().map(|error| bounded(error)),
            }),
        );
        result
    }
}

/// The ack for a written frame. Ported from the debug station's `applied_detail`; since M3-S3 it
/// restates the frame that **actually went out** (post-mix) and explains what the component did.
///
/// Four wordings, and only four, so an operator can tell them apart:
///
/// * no component at all (`feed == None`): the M2 sentence, byte for byte — no `前馈` word, because
///   nothing feed-related happened;
/// * all-stop (`0/0/0 + switches=0x00`): `前馈分量本帧未叠加` + `全停形状` — the stop is defined by
///   whole-byte zero and synthesis never touches it;
/// * a component that moved a byte: `前馈已叠加` with each duty's `before→after`;
/// * a component that was merged but changed nothing (zero share, or the bytes already sat at 0/100):
///   `前馈分量本帧未叠加` + `分量照样叠了进去`, so a same-byte round is never dressed up as either a
///   merge or a self-test.
fn applied_detail(cmd: &CommandDto, sent: &CommandDto, feed: Option<FeedMix>) -> String {
    let mut note = format!(
        "已下发（本机已把该帧写出串口，不代表板子已生效）：pump_a={} pump_b={} fan={} switches=0x{:02X} ({}) seq={}",
        sent.pump_a,
        sent.pump_b,
        sent.fan,
        sent.switches,
        command::describe(sent.switches),
        sent.seq
    );
    if feed.is_some() {
        if command::is_all_stop(sent) {
            note.push_str(
                " · 前馈分量本帧未叠加：这是操作员的全停形状（0/0/0 + switches=0x00），\
                 全停形状永不叠加，字节原样写出",
            );
        } else if sent != cmd {
            note.push_str(&format!(
                " · 前馈已叠加：pump_a {}→{} pump_b {}→{} fan {}→{}（分量先乘 100，clamp 0..100 \
                 再 round；A/B 共用同一泵分量，switches 字节不动，写出的就是上面这三个数）",
                cmd.pump_a, sent.pump_a, cmd.pump_b, sent.pump_b, cmd.fan, sent.fan
            ));
        } else {
            note.push_str(
                " · 前馈分量本帧未叠加：分量照样叠了进去，但三个占空比本来就在 0 或 100 的边界，\
                 叠加后与操作员填的字节相同",
            );
        }
    }
    if sent.pump_a > 100 || sent.pump_b > 100 || sent.fan > 100 {
        note.push_str(" · 占空比 >100 已由固件同款钳位压到 100");
    }
    note.push_str(" · 执行器有没有真动，只看 rpm_* 与 current_ma，以及 state 的 pa/pb/fn。");
    note
}

/// The ack for a written clearance. The shape is restated from the frame that actually went out,
/// and the only proof that the latch is gone is the board's own two readings.
fn cleared_detail(cmd: &CommandDto) -> String {
    format!(
        "已写出清锁存帧 {}/{}/{} + switches=0x{:02X}（整字节相等判定）。是否真的清掉，\
         看 oc_latched 与 state.ocp 是否归零，不要相信这条确认。",
        cmd.pump_a, cmd.pump_b, cmd.fan, cmd.switches
    )
}

/// The latch-rejection notice: `Some(..)` when the board has been OBSERVED latched and the frame
/// is not the clearance, `None` otherwise.
///
/// **A notice, not a gate.** The caller appends the sentence to the ack it already earned and
/// does precisely what it always did: nothing here may return, hold, re-order, re-shape or
/// repeat a write. A latched board rejects a non-all-stop frame **and renews the control lease
/// anyway** (the firmware stamps the lease above the latch test), so withholding such a frame
/// would trade the operator's keep-alive for no safety at all.
///
/// The two halves are consumed as already derived: the shape is [`command::is_all_stop`] — three
/// duties `== 0` **and** the whole `switches` byte `== 0x00`, the same predicate
/// [`command::latch_clear`] and HB-7 use, never a `sw & 0x07` mask — and the latch is an
/// engine's own three-valued observation. Only `Some(true)` speaks: `None` (never observed) is
/// not a fact about this board, and `Some(false)` is the board positively reporting it clear. The
/// clearance shape itself is silent: that frame **is** the unlock gesture, and naming it a
/// rejection would teach the wrong shape at the worst moment.
pub fn latch_rejection_notice(latch: Option<bool>, cmd: &CommandDto) -> Option<String> {
    if latch != Some(true) || command::is_all_stop(cmd) {
        return None;
    }
    Some(format!(
        "{LATCH_REJECT_TAG} 过流锁存已被观测（oc_latched=1）：本帧 switches=0x{:02X} 占空比 {}/{}/{} \
         不是全停形状（三路占空比皆 0 且整个 switches 字节 0x00），板子会拒绝它。这一帧仍照写、租约仍续\
         （固件在锁存判定之上打戳），被拒不等于本机没把它写出去；锁存早退压住两个 owner 写入点，所以执行器与 \
         owner 都停在锁存那一刻的状态、既不会被本帧改写，本帧也不会解锁。这条提示不拦停、不缩短、不重排本次下发：\
         唯一清锁存的形状是 0/0/0 + 整个 switches 字节 0x00（clear_latch）。锁存是否仍在，只看 oc_latched 与 \
         state.ocp 会不会变，不要相信这条确认。",
        cmd.switches, cmd.pump_a, cmd.pump_b, cmd.fan
    ))
}

/// Append the notice to a detail string the op has already earned. Cannot refuse: the write has
/// happened by the time this runs, and the all-stop shape returns the ack byte for byte.
fn with_latch_notice(latched: Option<bool>, cmd: &CommandDto, detail: String) -> String {
    match latch_rejection_notice(latched, cmd) {
        Some(notice) => format!("{detail} · {notice}"),
        None => detail,
    }
}

/// The ack for the stored feed parameters.
///
/// Written for the feedforward era (M3-S3): the payload's 16th key exists and both engines project
/// it, so the sentence no longer says the key is missing. The word set is closed to the phrases
/// the data page and the apply receipt use — `来源不是 live`, `龄期越过
/// FEED_INPUT_MAX_AGE_MS`, `渲染 null` — so the ack cannot invent a fifth reason for the ladder
/// refusing a component.
fn feed_detail(active: bool, max_power_w: Option<f32>) -> String {
    let denominator = match max_power_w {
        Some(w) => format!("max_power_w={w} W（已保存最大功率，重启后需重新启用前馈）"),
        None => "max_power_w 未设定（渲染 null，归一化因此不可算，不回退任何缺省分母；\
                 active 永不持久化）"
            .to_string(),
    };
    let part = if active {
        "已开启合成：旧板本机自动每个周期将有效功率分量加到温差目标，再按三路升降速率输出。普通手动 apply 在应用时叠加，手动超控按填写值发送"
    } else {
        "本机关闭合成：五槽照样计算并投影在 payload 第 16 键 feedforward 里，但 apply 写出的就是操作员填的三个数"
    };
    format!(
        "本机前馈参数已登记：active={active}，{denominator}。这两个字段不进 CommandDto，\
         所以 500 ms 心跳重发永远不会带上一条过期分量。五个算出来的量（total_power_w / \
         filtered_power_w / normalized / ff_pump / ff_fan）由 bypass-feed 的梯子每拍计算，\
         投影在 payload 第 16 键 feedforward；来源不是 live、没有通道，或龄期越过 \
         FEED_INPUT_MAX_AGE_MS 时，normalized/ff_pump/ff_fan 一起渲染 null，而 filtered_power_w \
         随无效输入隐藏。功率无效时，手动应用保留填写的占空比，本机自动继续按温差调速。\
         {part}。泵 A 与泵 B 共用同一个泵分量，界面上没有 A/B 两键可填。"
    )
}

/// The ack for a stored belief, verbatim from the debug station's `belief_detail`. Reached only
/// after the engine said `Ok`, so the gate it names is the gate that engine now runs; the
/// self-contradictory `armed && released` never produces this text because both engines refuse
/// it first.
fn belief_detail(armed: bool, released: bool) -> String {
    let gate = match heartbeat_authority_reason(armed, released) {
        Some(reason) => format!("发帧门现在停发（reason={reason}）"),
        None => "发帧门现在放行：本引擎可以写心跳与命令".to_string(),
    };
    format!(
        "本机信念已登记：armed={armed} released={released}（{gate}）。这两个布尔不上帧、不由任何字节携带，\
         也不由板子回答；交还的物理出路就是本机停发，让板侧既有租约判据自己到期把 owner 写到 2，固件一行未改。\
         归属到底换了没有，只看 telemetry.owner 与 state 行的 own，不要相信这条确认。"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::{Engine, TickDto};
    use crate::engine::{AppState, LinkSource};
    use crate::serial_link::{SerialLink, ARMED_AND_RELEASED_REFUSAL};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    fn frame(pump_a: u8, pump_b: u8, fan: u8, switches: u8) -> CommandDto {
        CommandDto {
            pump_a,
            pump_b,
            fan,
            switches,
            seq: 3,
            self_test: false,
        }
    }

    /// A serial engine with no port and nothing opened: the shape every gate case starts from
    /// (D5 — construction never opens a port).
    fn serial_control() -> (Arc<AppState>, Arc<Control>) {
        let state = Arc::new(AppState::new(Box::new(SerialLink::new())));
        let control = Control::new(Arc::clone(&state));
        (state, control)
    }

    /// What the gate asked of the port, recorded instead of written to a driver.
    #[derive(Default)]
    struct Recorded {
        latch: Option<bool>,
        /// What a successful write leaves the latch at. `None` = unchanged; `Some(..)` = the
        /// write moves it, which is how the read-before-write ordering is driven.
        latch_after_write: Option<Option<bool>>,
        writes: Vec<CommandDto>,
        beliefs: Vec<(bool, bool)>,
        feeds: Vec<(bool, Option<f32>)>,
        /// Every `set_host_auto` the gate forwarded: the switch and the store's calibration it
        /// handed the engine (always `Some`; the store is authoritative even for a plain switch).
        host_auto: Vec<(Option<bool>, Option<AutoSettings>)>,
        /// The component [`StubIo::feed_mix`] answers with. A `FeedMix` is copy, so the gate's
        /// synthesis can be driven without a ladder, a source or a port.
        feed_mix: Option<FeedMix>,
        /// The three byte ops' arguments, verbatim: an ordinal each, and nothing at all for the
        /// probe. What arrives here is the whole of what a page can say to them.
        dissects: Vec<u64>,
        replays: Vec<u64>,
        injects: u64,
        /// Every `connect` this handle was asked to open, in order, after the gate's trim.
        connects: Vec<String>,
        disconnects: u64,
        /// When set, `apply` answers this refusal instead of writing — the engine's own link or
        /// lease gate, which the gate must never bypass for a component's sake.
        write_refusal: Option<String>,
        /// The simulated host-auto state S7's run gate reads. `Some(false)` in
        /// every stubbed gate; a test flips it to drive the auto refusal.
        auto_active: Option<bool>,
        manual_override: bool,
    }

    /// A recording stand-in for [`SerialIo`]: the gate's own contract, without a driver. This is
    /// a unit-test stub, **not** an engine and not a fixture (no mock is compiled in release).
    #[derive(Default)]
    struct StubIo {
        recorded: Mutex<Recorded>,
        /// The port this handle reports as its open session (`SessionProbe::Closed` while this is
        /// `None`), so both of the gate's `connected_port` questions can be driven.
        session_port: Mutex<Option<String>>,
        /// When set, `connect` reports that it began and then waits for the release: a driver call
        /// that takes as long as the test needs it to. The session is installed **after** the
        /// block, exactly as a real open installs its handle when it returns.
        connect_gate: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
        /// Runs inside `connect`, after the session is installed and before it returns: the one
        /// way a test can put a `disconnect` between the install and the gate's own re-check.
        install_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl StubIo {
        fn with<R>(&self, body: impl FnOnce(&mut Recorded) -> R) -> R {
            body(&mut self.recorded.lock().expect("the stub lock is fresh"))
        }

        fn set_latch(&self, latch: Option<bool>) {
            self.with(|recorded| recorded.latch = latch);
        }

        fn latch_after_write(&self, after: Option<Option<bool>>) {
            self.with(|recorded| recorded.latch_after_write = after);
        }

        fn writes(&self) -> Vec<CommandDto> {
            self.with(|recorded| recorded.writes.clone())
        }

        fn beliefs(&self) -> Vec<(bool, bool)> {
            self.with(|recorded| recorded.beliefs.clone())
        }

        fn feeds(&self) -> Vec<(bool, Option<f32>)> {
            self.with(|recorded| recorded.feeds.clone())
        }

        fn set_feed_mix(&self, mix: Option<FeedMix>) {
            self.with(|recorded| recorded.feed_mix = mix);
        }

        fn set_write_refusal(&self, refusal: Option<&str>) {
            self.with(|recorded| recorded.write_refusal = refusal.map(str::to_string));
        }

        fn dissects(&self) -> Vec<u64> {
            self.with(|recorded| recorded.dissects.clone())
        }

        fn replays(&self) -> Vec<u64> {
            self.with(|recorded| recorded.replays.clone())
        }

        fn injects(&self) -> u64 {
            self.with(|recorded| recorded.injects)
        }

        fn connects(&self) -> Vec<String> {
            self.with(|recorded| recorded.connects.clone())
        }

        fn disconnects(&self) -> u64 {
            self.with(|recorded| recorded.disconnects)
        }

        /// Make the next `connect` block until the returned sender fires, after announcing itself
        /// through `entered`.
        fn block_connect(
            &self,
            entered: std::sync::mpsc::Sender<()>,
            release: std::sync::mpsc::Receiver<()>,
        ) {
            *self
                .connect_gate
                .lock()
                .expect("the stub gate is fresh") = Some((entered, release));
        }

        /// Run `hook` inside the next `connect`, after its install and before it returns.
        fn after_install(&self, hook: impl FnOnce() + Send + 'static) {
            *self
                .install_hook
                .lock()
                .expect("the stub hook is fresh") = Some(Box::new(hook));
        }
    }

    impl ControlIo for StubIo {
        fn connect(&self, port: &str, _baud: u32) -> Result<(), String> {
            self.with(|recorded| recorded.connects.push(port.to_string()));
            let gate = self
                .connect_gate
                .lock()
                .expect("the stub gate is fresh")
                .take();
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                let _ = release.recv();
            }
            // Installed only when the open returns, like a real handle: nothing claims the port
            // while the driver call is still in flight, so only the gate's own claim can refuse a
            // second connect in that window.
            *self.session_port.lock().expect("the stub lock is fresh") = Some(port.to_string());
            let hook = self
                .install_hook
                .lock()
                .expect("the stub hook is fresh")
                .take();
            if let Some(hook) = hook {
                hook();
            }
            Ok(())
        }

        fn disconnect(&self) {
            self.with(|recorded| recorded.disconnects += 1);
            *self.session_port.lock().expect("the stub lock is fresh") = None;
        }

        fn connected_port(&self) -> SessionProbe {
            match self
                .session_port
                .lock()
                .expect("the stub lock is fresh")
                .as_ref()
            {
                Some(port) => SessionProbe::Open(port.clone()),
                None => SessionProbe::Closed,
            }
        }

        fn apply(&self, cmd: &CommandDto) -> Result<(), String> {
            let refusal = self.with(|recorded| recorded.write_refusal.clone());
            if let Some(refusal) = refusal {
                return Err(refusal);
            }
            self.with(|recorded| {
                recorded.writes.push(*cmd);
                if let Some(after) = recorded.latch_after_write {
                    recorded.latch = after;
                }
            });
            Ok(())
        }

        /// The stub has no auto loop, but it must answer the same three-valued
        /// question the shipping engines do: `Some(false)`, never "cannot say".
        fn host_auto_active(&self) -> Option<bool> {
            self.with(|recorded| recorded.auto_active)
        }

        fn set_manual_override(&self, active: bool) -> Result<(), String> {
            self.with(|recorded| recorded.manual_override = active);
            Ok(())
        }

        fn manual_override_active(&self) -> bool {
            self.with(|recorded| recorded.manual_override)
        }

        fn set_authority(&self, armed: bool, released: bool) -> Result<(), String> {
            self.with(|recorded| recorded.beliefs.push((armed, released)));
            Ok(())
        }

        fn set_feedforward(&self, active: bool, max_power_w: Option<f32>) -> Result<(), String> {
            self.with(|recorded| recorded.feeds.push((active, max_power_w)));
            Ok(())
        }

        fn set_host_auto(
            &self,
            active: Option<bool>,
            settings: Option<AutoSettings>,
        ) -> Result<HostAutoDto, String> {
            self.with(|recorded| recorded.host_auto.push((active, settings)));
            Ok(host_auto_dto(active.unwrap_or_else(|| self.host_auto_active() == Some(true))))
        }

        fn feed_mix(&self) -> Option<FeedMix> {
            self.with(|recorded| recorded.feed_mix)
        }

        fn latch_observed(&self) -> Option<bool> {
            self.with(|recorded| recorded.latch)
        }

        fn dissect(&self, index: u64) -> DissectOutcome {
            self.with(|recorded| recorded.dissects.push(index));
            // A stub has no ring, and says so instead of inventing a unit. The sentence is the
            // stub's, never the shipping engine's: no test may read it as an engine refusal.
            DissectOutcome::Unsupported(format!("记录桩没有字节单元环（index={index}）"))
        }

        fn replay(&self, index: u64) -> ReplayOutcome {
            self.with(|recorded| recorded.replays.push(index));
            ReplayOutcome::Unsupported(format!("记录桩没有字节单元环（index={index}）"))
        }

        fn inject_bad_ctrl(&self) -> InjectOutcome {
            self.with(|recorded| recorded.injects += 1);
            InjectOutcome::Unsupported("记录桩没有端口".to_string())
        }
    }

    /// A gate over the recording stub. The `AppState` is a bare serial engine: nothing in these
    /// tests may reach it, and the stub proves it did not by recording every call it got.
    fn stubbed() -> (Arc<AppState>, Arc<Control>, Arc<StubIo>) {
        let state = Arc::new(AppState::new(Box::new(SerialLink::new())));
        let stub = Arc::new(StubIo::default());
        stub.with(|recorded| recorded.auto_active = Some(false));
        let as_trait: Arc<dyn ControlIo> = stub.clone();
        let control = Control::with_io(Arc::clone(&state), as_trait);
        (state, control, stub)
    }

    #[test]
    fn host_fallback_saves_all_three_duties_and_loads_them_on_next_launch() {
        let directory = tempfile::tempdir().unwrap();
        let open = || {
            let app = Arc::new(AppState::new(Box::new(SerialLink::new())));
            Control::with_calibration(app, CalibrationStore::in_dir(directory.path().to_path_buf()))
        };
        let control = open();
        assert_eq!(control.host_fallback(), FallbackDuties::default());
        let duties = FallbackDuties {
            pump_a: 0,
            pump_b: 100,
            fan: 57,
        };
        assert_eq!(control.set_host_fallback(duties, false).unwrap_err(), "service-mode-required");
        assert_eq!(control.set_host_fallback(duties, true).unwrap(), duties);
        assert_eq!(control.host_fallback(), duties);

        let invalid = FallbackDuties { pump_a: 101, ..duties };
        assert_eq!(control.set_host_fallback(invalid, true).unwrap_err(), "duty-out-of-range");
        assert_eq!(open().host_fallback(), duties);
    }

    /// The auto-state half of a stub reply; the calibration half is filled by the gate.
    fn host_auto_dto(active: bool) -> HostAutoDto {
        HostAutoDto {
            active,
            phase: if active { "running" } else { "off" }.to_string(),
            reason: None,
            pump_pct: 30,
            fan_pct: 20,
            applied_pump_a: 30,
            applied_pump_b: 30,
            applied_fan: 20,
            fan_integral: 20.0,
            pump_integral: 30.0,
            frame_index: Some(1),
            heartbeat_suspended: false,
        }
    }

    fn tuned_calibration() -> (AutoParams, SensorCalibration) {
        (
            AutoParams {
                fan_kp: 7.5,
                pump_min_pct: 35.0,
                ..AutoParams::factory()
            },
            SensorCalibration {
                t_in_offset_c: 0.5,
                flow_k_ppl: 460,
                ..SensorCalibration::identity()
            },
        )
    }

    /// The widened 17th command: the calibration is persisted through the store and the same
    /// settings object reaches the engine, so a live loop reconfigures with it. The reply is the
    /// flattened auto state + snapshot, which is what the settings page adopts.
    ///
    /// R-A8 orders the two halves differently on purpose: a **disable** stops the engine first
    /// and only then saves, so a stop can never be refused by a disk. The settings handed to the
    /// engine on that stop are `None` (the controller is reset anyway and the next start gets the
    /// store's values).
    #[test]
    fn set_host_auto_persists_the_calibration_and_forwards_it_to_the_engine() {
        let (_, control, io) = stubbed();
        let (params, sensors) = tuned_calibration();
        let reply = control
            .set_host_auto(Some(false), Some(params), Some(sensors))
            .expect("a valid save is accepted");
        assert!(!reply.auto.active);
        assert_eq!(reply.persist_error, None);
        assert_eq!(reply.calibration.revision, 1);
        assert_eq!(reply.calibration.params.fan_kp, 7.5);
        assert_eq!(reply.calibration.sensors.flow_k_ppl, 460);
        assert!(reply.calibration.valid);
        assert_eq!(reply.calibration.notice, None);
        let calls = io.with(|recorded| recorded.host_auto.clone());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, Some(false), "the stop did not reach the engine");
        assert!(
            calls[0].1.is_none(),
            "a disable must not hand un-persisted settings to the engine"
        );

        // A plain switch moves no calibration, no revision and no file, but still hands the
        // engine the store's current settings.
        control.set_host_auto(Some(true), None, None).expect("plain enable");
        let snapshot = control.calibration_snapshot();
        assert_eq!(snapshot.revision, 1, "a plain switch wrote the calibration");
        let calls = io.with(|recorded| recorded.host_auto.clone());
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].0, Some(true));
        assert_eq!(
            calls[1].1.map(|settings| settings.params.fan_kp),
            Some(7.5),
            "the stored calibration did not reach the engine on a plain switch"
        );

        // A bad half refuses the whole **enable** before the store or the engine moves.
        let bad = AutoParams {
            fan_kp: 99.0,
            ..params
        };
        assert!(control.set_host_auto(Some(true), Some(bad), None).is_err());
        assert_eq!(control.calibration_snapshot().revision, 1);
        assert_eq!(io.with(|recorded| recorded.host_auto.len()), 2);

        // The same bad half during a **disable** still stops the engine; the save is the only
        // thing that fails, and the reply says so instead of pretending.
        let refused = control
            .set_host_auto(Some(false), Some(bad), None)
            .expect("a disable is never refused by the calibration store");
        assert!(!refused.auto.active);
        let error = refused.persist_error.expect("the failed save was not reported");
        assert!(error.contains("fan_kp"), "the refusal did not name the field: {error}");
        assert_eq!(control.calibration_snapshot().revision, 1);
        let calls = io.with(|recorded| recorded.host_auto.clone());
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2].0, Some(false));
    }

    #[test]
    fn a_partial_calibration_keeps_the_other_half_and_an_invalid_one_is_never_half_applied() {
        let (_, control, io) = stubbed();
        let (params, sensors) = tuned_calibration();
        control
            .set_host_auto(None, Some(params), Some(sensors))
            .expect("full save");
        let only_sensors = SensorCalibration {
            t_out_offset_c: -0.5,
            ..sensors
        };
        let reply = control
            .set_host_auto(None, None, Some(only_sensors))
            .expect("sensor-only save");
        let calls = io.with(|recorded| recorded.host_auto.clone());
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1], (None, Some(AutoSettings { params, sensors: only_sensors })));
        assert_eq!(reply.calibration.params.fan_kp, 7.5, "the parameter half was reset");
        assert_eq!(reply.calibration.sensors.t_out_offset_c, -0.5);
        assert_eq!(reply.calibration.revision, 2);
    }

    /// A scratch directory under `target/`, never `/tmp` and never the operator's app-data.
    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/bypass-gui-tests")
            .join("p0-ra8")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// A store whose directory cannot be created (a regular file sits where the directory
    /// should be), so every save fails deterministically without a driver or a real disk error.
    fn failing_store(name: &str) -> (CalibrationStore, std::path::PathBuf) {
        let root = scratch_dir(name);
        std::fs::create_dir_all(&root).expect("scratch dir");
        let blocker = root.join("not-a-directory");
        std::fs::write(&blocker, "plain file").expect("blocker");
        (CalibrationStore::in_dir(blocker.join("nested")), root)
    }

    /// R-A8 / FC2-01: a failing calibration save must never keep the 20 Hz auto loop writing.
    /// The stop reaches the engine **before** the store is touched, and the reply reports the
    /// failed save while `active=false`.
    ///
    /// Mutation: persist first (the pre-fix order) and this call returns `Err` with zero engine
    /// calls — the loop would keep running behind a "disable failed" message.
    #[test]
    fn a_failing_calibration_store_never_blocks_a_disable() {
        let state = Arc::new(AppState::new(Box::new(SerialLink::new())));
        let stub = Arc::new(StubIo::default());
        stub.with(|recorded| recorded.auto_active = Some(false));
        let (store, root) = failing_store("disable");
        let as_trait: Arc<dyn ControlIo> = stub.clone();
        let control = Control::with_io_and_calibration(Arc::clone(&state), as_trait, store);
        let (params, sensors) = tuned_calibration();

        let reply = control
            .set_host_auto(Some(false), Some(params), Some(sensors))
            .expect("a disable must succeed even when the save cannot");
        assert!(!reply.auto.active, "the disable reply claims a running auto");
        assert_eq!(reply.calibration.revision, 0, "a failed save moved the store");
        assert_eq!(reply.calibration.params.fan_kp, 5.0, "factory values must stay in force");
        let error = reply.persist_error.expect("the failed save was not reported");
        assert!(!error.is_empty());
        let calls = stub.with(|recorded| recorded.host_auto.clone());
        assert_eq!(calls.len(), 1, "the engine was not told to stop");
        assert_eq!(calls[0].0, Some(false));

        // A plain disable (no calibration) never becomes a save at all.
        let plain = control
            .set_host_auto(Some(false), None, None)
            .expect("a plain disable");
        assert_eq!(plain.persist_error, None);
        assert_eq!(stub.with(|recorded| recorded.host_auto.len()), 2);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The other half of R-A8: an **enable** still validates and persists first, so a failing
    /// store refuses the call without starting anything — no half-enabled loop.
    ///
    /// Mutation: start first and persist afterwards and the stub records an enable.
    #[test]
    fn an_enable_with_a_failing_calibration_store_never_starts() {
        let state = Arc::new(AppState::new(Box::new(SerialLink::new())));
        let stub = Arc::new(StubIo::default());
        stub.with(|recorded| recorded.auto_active = Some(false));
        let (store, root) = failing_store("enable");
        let as_trait: Arc<dyn ControlIo> = stub.clone();
        let control = Control::with_io_and_calibration(Arc::clone(&state), as_trait, store);
        let (params, sensors) = tuned_calibration();

        let refusal = control
            .set_host_auto(Some(true), Some(params), Some(sensors))
            .expect_err("an unsavable calibration must refuse the enable");
        assert!(!refusal.is_empty());
        assert!(
            stub.with(|recorded| recorded.host_auto.is_empty()),
            "an enable reached the engine although the calibration was not persisted"
        );
        assert_eq!(control.calibration_snapshot().revision, 0);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// One command at a time: a second command waits for the one in flight instead of racing its
    /// port work. Pinned on the very lock the four action commands take.
    #[test]
    fn a_second_command_waits_for_the_one_in_flight() {
        let (_, control) = serial_control();
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let (e, r) = (Arc::clone(&entered), Arc::clone(&release));
        let first = {
            let control = Arc::clone(&control);
            std::thread::spawn(move || {
                control.hold_turn(|| {
                    e.store(true, Ordering::SeqCst);
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while !r.load(Ordering::SeqCst) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                })
            })
        };
        let waited = Instant::now();
        while !entered.load(Ordering::SeqCst) && waited.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(entered.load(Ordering::SeqCst), "the first command never began");

        // The second command is a real one (storage only, no byte), and it may not finish before
        // the first releases the turn.
        let second = {
            let control = Arc::clone(&control);
            std::thread::spawn(move || {
                let began = Instant::now();
                let ack = control.set_authority(true, false).expect("a belief is storable");
                (ack, began.elapsed())
            })
        };
        std::thread::sleep(Duration::from_millis(40));
        assert!(
            !second.is_finished(),
            "a second command ran while the first still held the turn"
        );
        release.store(true, Ordering::SeqCst);
        first.join().expect("the first command must not panic");
        let (ack, took) = second.join().expect("the second command must not panic");
        assert!(ack.contains("armed=true released=false"), "{ack}");
        assert!(
            took >= Duration::from_millis(30),
            "the second command did not wait for the turn ({took:?})"
        );
    }

    /// Every action command delegates through this gate, and the turn is taken **before** any
    /// port work. A future arm that skips the lock trips here.
    #[test]
    fn every_action_command_takes_the_turn_before_it_reaches_the_io_handle() {
        let source = include_str!("control.rs");
        for head in [
            "pub fn connect(",
            "pub fn disconnect(",
            "pub fn apply(",
            "pub fn clear_latch(",
            "pub fn set_authority(",
            "pub fn set_feedforward(",
            "pub fn set_host_auto(",
            "pub fn dissect(",
            "pub fn replay(",
            "pub fn inject_bad_ctrl(",
        ] {
            let from = source
                .find(head)
                .unwrap_or_else(|| panic!("{head} disappeared from the command gate"));
            let body = &source[from..];
            let body = body.split("\n    pub fn ").next().unwrap_or(body);
            let gate = body
                .find("lock_now(&self.turn)")
                .unwrap_or_else(|| panic!("{head} does not take the command-order lock"));
            // Six control commands reach `control_io` (serial or debug fixture); the three byte
            // ops reach `io` (serial only). Either way the handle is asked for after the turn.
            let io = ["self.control_io()", "self.io()"]
                .iter()
                .filter_map(|call| body.find(call))
                .min()
                .unwrap_or_else(|| panic!("{head} does not reach the I/O handle"));
            assert!(gate < io, "{head} touches the port before it takes the turn");
        }
    }

    /// The byte ops reach the engine with exactly what a page can say: one ordinal, or nothing.
    /// The gate adds no argument of its own — what it records here is the whole of what crossed it.
    #[test]
    fn the_byte_ops_forward_only_the_ordinal_or_nothing_at_all() {
        let (_, control, io) = stubbed();
        let dissect = control.dissect(7).expect("a stub answers the read half");
        assert_eq!(
            dissect,
            serde_json::json!({ "error": "记录桩没有字节单元环（index=7）" }),
            "a refusal is the one-key error object, never a success"
        );
        let replay = control.replay(9).expect("a stub answers the write half");
        assert_eq!(replay, serde_json::json!({ "error": "记录桩没有字节单元环（index=9）" }));
        let inject = control.inject_bad_ctrl().expect("a stub answers the probe");
        assert_eq!(inject, serde_json::json!({ "error": "记录桩没有端口" }));
        assert_eq!(io.dissects(), vec![7], "the gate changed the ordinal it was given");
        assert_eq!(io.replays(), vec![9]);
        assert_eq!(io.injects(), 1);
    }

    /// The three byte ops stay serial-only on the fixture: it has no port and no addressable byte
    /// ring, so they keep answering `NO_SERIAL_IO_REFUSAL`. The six control commands are accepted
    /// since M2-1d — this case is specifically about the ops the fixture does **not** model.
    #[test]
    fn the_fixture_refuses_the_byte_ops_because_it_has_no_ring() {
        #[cfg(debug_assertions)]
        {
            let control = Control::new(Arc::new(AppState::new(Box::new(
                crate::fixture::FixtureEngine::new(),
            ))));
            for refusal in [
                control.dissect(1).unwrap_err(),
                control.replay(1).unwrap_err(),
                control.inject_bad_ctrl().unwrap_err(),
            ] {
                assert_eq!(refusal, NO_SERIAL_IO_REFUSAL);
                assert!(refusal.contains("BYPASS_GUI_ENGINE=serial"), "{refusal}");
            }
        }
    }

    /// The gate never takes `AppState::engine`: with that lock held, a belief, a disconnect and a
    /// closed-link apply all still answer. Serial I/O inside the engine lock would turn this into
    /// a timeout — and delay the heartbeat with it.
    #[test]
    fn no_command_waits_for_the_engine_lock() {
        let (state, control) = serial_control();
        let engine = state.engine.lock().expect("the engine lock is fresh");
        let began = Instant::now();
        assert!(control.set_authority(true, false).is_ok());
        assert_eq!(
            control.apply(&frame(30, 30, 20, 0x07)).unwrap_err(),
            "link is not open",
            "the closed-link refusal is the engine's own sentence, not a rewrite"
        );
        assert!(control.disconnect().is_ok());
        assert!(
            began.elapsed() < Duration::from_millis(150),
            "a command waited {:?} on the engine lock",
            began.elapsed()
        );
        drop(engine);
    }

    /// D4's all-stop is the `apply` shape, not a sixteenth-and-a-half command name: the frame
    /// passes the gate and reaches the engine (which answers the closed link), while the two shapes
    /// the gate refuses keep their refusals — so the emergency stop has no private door.
    #[test]
    fn the_all_stop_is_an_apply_and_the_frame_gate_still_judges_it() {
        let (state, control) = serial_control();
        let session = state.session_id();
        let err = control.apply(&frame(0, 0, 0, 0x00)).unwrap_err();
        assert_eq!(
            err, "link is not open",
            "the all-stop frame must be refused only for the closed link, never for its shape"
        );
        assert_eq!(state.session_id(), session, "a refused frame does not begin a session");

        // bit3 through `apply` is refused by `command::validate`, verbatim.
        let err = control.apply(&frame(0, 0, 0, 0x08)).unwrap_err();
        assert!(err.contains("bit3"), "{err}");
        // A reserved switch bit is refused by the same gate.
        let err = control.apply(&frame(50, 50, 50, 0x10)).unwrap_err();
        assert!(err.contains("bit4..7 未定义"), "{err}");
    }

    /// The open runs outside the turn: while a fake `open` is blocked, the all-stop `apply` must
    /// complete, and a second connect is refused by name without opening anything.
    ///
    /// Mutation: put the `turn` back around `io.connect` and the `apply` below queues behind the
    /// fake open — the watchdog releases it after 1.5 s, so the elapsed assertion fails instead of
    /// hanging. Drop the in-flight claim and the second connect opens a second handle.
    #[test]
    fn a_slow_open_does_not_hold_the_turn_and_a_second_connect_is_refused() {
        let (state, control, io) = stubbed();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        io.block_connect(entered_tx, release_rx);
        // A hung mutation must produce a failing assertion, not a hung suite.
        let watchdog = release_tx.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            let _ = watchdog.send(());
        });

        let opener = {
            let control = Arc::clone(&control);
            std::thread::spawn(move || control.connect("COM7", None))
        };
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the fake open never began");

        // The emergency stop is an `apply`, and it may not wait for another command's port work.
        let began = Instant::now();
        let stop = control
            .apply(&frame(0, 0, 0, 0x00))
            .expect("the gate must not queue the all-stop behind an open");
        assert!(stop.contains("已下发"), "{stop}");
        assert!(
            began.elapsed() < Duration::from_millis(250),
            "the all-stop waited {:?} on another command's open",
            began.elapsed()
        );

        // A second connect while the first is still opening: refused, and it opens nothing. The
        // stub has not installed its session yet, so only the gate's claim can answer here.
        let refusal = control.connect("COM8", None).unwrap_err();
        assert!(refusal.contains("正在连接"), "{refusal}");
        assert!(
            refusal.contains("COM7"),
            "the refusal must name the port already being opened: {refusal}"
        );

        let before = state.session_id();
        release_tx.send(()).expect("the fake open must be released");
        let ack = opener
            .join()
            .expect("the connect thread must not panic")
            .expect("the open itself succeeds");
        assert_eq!(
            ack, "connect 已返回成功（port=COM7 baud=115200）。链路是否真的在收，只看上方 link 字段。",
            "the open that is still current stamps its session and says so"
        );
        assert_eq!(
            io.connects(),
            vec!["COM7".to_string()],
            "a refused connect opened a second handle"
        );
        assert!(state.session_id() > before, "the successful connect began no session");
    }

    /// The gate's third phase: an install that is no longer the current connection must not stamp
    /// a new session over the `disconnect` that just closed it. The hook puts that disconnect in
    /// the exact window (installed, open not yet returned), which is what the re-check is for.
    ///
    /// Mutation: stamp unconditionally and this reports a session for a link the operator closed,
    /// and the ack claims a connection that is gone.
    #[test]
    fn a_disconnect_during_the_open_is_not_overwritten_by_the_late_install() {
        let (state, control, io) = stubbed();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        io.block_connect(entered_tx, release_rx);
        let hook_control = Arc::clone(&control);
        io.after_install(move || {
            hook_control
                .disconnect()
                .expect("a disconnect during another command's open must be delivered");
        });

        let before = state.session_id();
        let boundaries_before = state.session_boundaries();
        let opener = {
            let control = Arc::clone(&control);
            std::thread::spawn(move || control.connect("COM7", None))
        };
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the fake open never began");
        release_tx.send(()).expect("the fake open must be released");

        let ack = opener
            .join()
            .expect("the connect thread must not panic")
            .expect("the open itself succeeds");
        assert!(
            ack.contains("收到了 disconnect") && ack.contains("没有把新会话盖到那次关闭上"),
            "a connect whose session was closed during its open must say so: {ack}"
        );
        assert_eq!(io.disconnects(), 1, "the disconnect during the open was dropped");
        // Exactly ONE boundary: the disconnect's. The late install must not add a second. The
        // boundary counter is exact; the id is wall-clock based and may legitimately jump by
        // more than one millisecond under a loaded scheduler.
        let stamped = state.session_id();
        assert!(
            stamped > before,
            "the disconnect inside the open did not advance the session id"
        );
        assert_eq!(
            state.session_boundaries(),
            boundaries_before + 1,
            "the disconnect inside the open must be the only session boundary"
        );
        assert!(
            control.connect("COM7", None).expect("the gate is usable again").contains("已返回成功"),
            "a refused install must leave the gate able to open the port again"
        );
        assert!(state.session_id() > stamped, "the successful reconnect must advance the session id");
        assert_eq!(
            state.session_boundaries(),
            boundaries_before + 2,
            "exactly one boundary per successful connect, none for the closed one"
        );
    }

    /// A `disconnect` that lands while the driver call still has the port in flight — before the
    /// handle is installed — must cancel the install too. `connected_port` cannot see that order
    /// (the install leaves a current-looking handle), so the session boundary is what says the
    /// operator's later command owns the link.
    ///
    /// Mutation: judge only `connected_port` (drop the boundary comparison) and this connect
    /// reports success and leaves an open handle after the operator already closed the port.
    #[test]
    fn a_disconnect_while_the_open_is_in_flight_cancels_the_late_install() {
        let (state, control, io) = stubbed();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        io.block_connect(entered_tx, release_rx);

        let opener = {
            let control = Arc::clone(&control);
            std::thread::spawn(move || control.connect("COM7", None))
        };
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the fake open never began");

        // The operator's disconnect runs to completion while the open is still in the driver.
        control
            .disconnect()
            .expect("a disconnect during another command's open must be delivered");
        let after_disconnect = state.session_id();
        assert_eq!(io.disconnects(), 1, "the operator's disconnect was not delivered");

        release_tx.send(()).expect("the fake open must be released");
        let ack = opener
            .join()
            .expect("the connect thread must not panic")
            .expect("the open itself succeeds");
        assert!(
            ack.contains("收到了 disconnect") && ack.contains("句柄已释放"),
            "the cancelled connect must say the disconnect got there first: {ack}"
        );
        assert_eq!(io.connects(), vec!["COM7".to_string()], "the open itself still ran");
        assert_eq!(
            io.disconnects(),
            2,
            "the connect left its late handle installed after the operator's disconnect"
        );
        assert_eq!(io.connected_port(), SessionProbe::Closed);
        assert_eq!(
            state.session_id(),
            after_disconnect,
            "the cancelled connect stamped a second session boundary"
        );
    }

    #[test]
    fn startup_cancelled_during_lookup_never_opens_the_port() {
        let (state, control, io) = stubbed();
        let before = state.session_id();
        assert!(control.connect_if("COM7", None, || false).is_err());
        assert!(io.connects().is_empty());
        assert_eq!(state.session_id(), before);
    }

    #[test]
    fn startup_cleanup_only_releases_its_own_installation() {
        let (state, control, io) = stubbed();
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancelled);
        io.after_install(move || flag.store(true, Ordering::Release));
        let (_, installed) = control.connect_if("COM7", None, || !cancelled.load(Ordering::Acquire)).unwrap();
        let installed = installed.unwrap();
        assert!(control.poll_startup(installed, || (!cancelled.load(Ordering::Acquire)).then_some(false)));
        assert_eq!(io.disconnects(), 1);
        assert_ne!(state.session_id(), installed);

        let (_, next) = control.connect_if("COM7", None, || true).unwrap();
        let next = next.unwrap();
        assert!(!control.poll_startup(next, || Some(false)));
        control.disconnect().unwrap();
        control.connect("COM7", None).unwrap();
        let manual = state.session_id();
        assert!(control.poll_startup(next, || panic!("must not attach to the replacement")));
        assert_eq!(state.session_id(), manual);
        assert_eq!(io.disconnects(), 2);
        assert_eq!(io.connected_port(), SessionProbe::Open("COM7".into()));
    }

    /// The other side of the same rule: an open that is still current when it returns stamps
    /// exactly one boundary, the port reaches the handle trimmed, and a second connect against the
    /// installed session is refused by name without a second open.
    #[test]
    fn a_connect_whose_session_is_still_current_stamps_exactly_one_boundary() {
        let (state, control, io) = stubbed();
        let before = state.session_id();
        let ack = control.connect("  COM6  ", None).expect("the stub opens");
        assert_eq!(
            ack, "connect 已返回成功（port=COM6 baud=115200）。链路是否真的在收，只看上方 link 字段。",
            "the trimmed port and the default baud are what the ack states"
        );
        assert_eq!(
            io.connects(),
            vec!["COM6".to_string()],
            "the gate must hand the trimmed name to the driver, once"
        );
        let after = state.session_id();
        assert!(after > before, "a successful connect did not begin a session");

        let refusal = control.connect("COM9", None).unwrap_err();
        assert!(refusal.contains("已连接"), "{refusal}");
        assert!(refusal.contains("COM6"), "{refusal}");
        assert_eq!(io.connects(), vec!["COM6".to_string()], "a refused connect opened a handle");
        assert_eq!(state.session_id(), after, "a refused connect began a session");
    }

    /// The gate's precondition lines are judged **before** the handle question, so a rule the
    /// operator violated is named as such even on an engine that has no port at all. Mutation:
    /// move any of these three checks below `self.control_io()?` and that case answers
    /// `NO_SERIAL_IO_REFUSAL` instead — a true sentence about the wrong thing.
    #[test]
    fn the_precondition_lines_are_judged_before_the_handle_question() {
        let control = Control::new(Arc::new(AppState::new(Box::new(NoIoEngine))));

        // bit3 has one producer: `apply` refuses the flag before it asks for a port.
        let mut flagged = frame(0, 0, 0, 0x08);
        flagged.self_test = true;
        assert_eq!(control.apply(&flagged).unwrap_err(), APPLY_SELFTEST_REFUSAL);
        // ... and a legal frame on the same engine still answers the no-handle refusal, so the
        // assertion above is about the order and not about the engine's shape.
        assert_eq!(
            control.apply(&frame(0, 0, 0, 0x00)).unwrap_err(),
            NO_SERIAL_IO_REFUSAL
        );

        // A dirty clearance is refused by the whole-byte rule even with no handle to write through.
        let dirty = control.clear_latch(Some(&frame(0, 0, 5, 0x00))).unwrap_err();
        assert!(dirty.contains("清除过流锁存"), "{dirty}");
        assert_eq!(control.clear_latch(None).unwrap_err(), CLEAR_LATCH_MISSING_REFUSAL);

        // The feed denominator is a parameter rule, not a port rule.
        let bad = control.set_feedforward(true, Some(0.0)).unwrap_err();
        assert!(bad.contains("max_power_w"), "{bad}");
    }

    /// The apply path synthesizes with the session ladder's component, and with nothing else.
    ///
    /// Mutation: pass `None` (the M2 shape) and the written frame stays 50/0/50; pass any
    /// hand-built mix instead of the io's own answer and the source pin below changes. The
    /// clearance keeps its `None` forever — a feed switch must never move the frame that dismisses
    /// a real fault.
    #[test]
    fn the_apply_path_synthesizes_with_the_ladder_component() {
        let (_, control, io) = stubbed();
        io.set_feed_mix(Some(FeedMix { pump: 0.15, fan: 0.40 }));
        control.apply(&frame(50, 0, 50, 0x03)).expect("the stub accepts a legal frame");
        assert_eq!(
            io.writes(),
            vec![frame(65, 15, 90, 0x03)],
            "the ladder's component did not reach the frame the engine saw"
        );

        let all = include_str!("control.rs");
        let cut = all.find("mod tests {").expect("the test module is mounted in this file");
        let source = &all[..cut];
        assert_eq!(
            source.matches("command::synthesize(cmd, mix)").count(),
            1,
            "`apply` must synthesize with exactly the component `io.feed_mix()` answered"
        );
        assert_eq!(
            source.matches("let mix = io.feed_mix();").count(),
            1,
            "`apply` must read the component from the I/O handle (never the engine lock)"
        );
        assert_eq!(
            source.matches("command::synthesize(&frame, None)").count(),
            1,
            "`clear_latch` must keep synthesizing its whole-byte-zero frame with no component"
        );
    }

    #[test]
    fn manual_override_only_changes_the_settings_used_by_later_operator_actions() {
        let (_, control, io) = stubbed();
        let target = frame(50, 0, 50, 0x03);
        io.set_feed_mix(Some(FeedMix { pump: 0.15, fan: 0.40 }));
        assert_eq!(control.set_manual_override(true, false), Err("service-mode-required".into()));
        assert_eq!(control.set_manual_override(true, true), Ok(true));
        assert!(io.writes().is_empty());
        control.apply(&target).unwrap();
        assert_eq!(io.writes(), [target]);
        assert_eq!(control.set_manual_override(false, false), Ok(false));
        assert_eq!(io.writes(), [target]);
        control.apply(&target).unwrap();
        assert_eq!(io.writes(), [target, frame(65, 15, 90, 0x03)]);
    }

    // ---------------------------------------------------------------------------------------
    // M3-S3: the apply/feed surface. The seven cases the M2 ledger held for this step are
    // restored here (the setting channel, the live fold, the all-stop refusal, the same-byte
    // round, the no-component arm and the feed ack), and the new cases pin the clamp boundary,
    // the receipt-equals-applied rule and the precedence of the latch/link gates over a mix.
    // ---------------------------------------------------------------------------------------

    /// Legacy `app.rs::the_setting_channel_writes_the_belief_into_the_serial_engine_and_the_payload_shows_it`
    /// — restored. The authority half was already live; the feedforward half is the 16th key S2
    /// projects, so a stored pair must be visible in the payload once a fresh input exists — and
    /// P0-A's inert shape is what a tick without one projects, even with the pair stored.
    #[test]
    fn the_setting_channel_writes_the_belief_into_the_serial_engine_and_the_payload_shows_it() {
        use crate::dto::FeedforwardDto;
        use crate::source_state::{FetchOutcome, SourceClaim, SourceState};

        let source = SourceState::new();
        let state = Arc::new(AppState::new(Box::new(SerialLink::with_source_state(Arc::clone(
            &source,
        )))));
        let control = Control::new(Arc::clone(&state));
        control.set_authority(true, false).expect("the serial engine binds the belief host");
        let armed = state.sample();
        assert!(armed.authority.armed);
        assert!(!armed.authority.released);
        assert_eq!(armed.authority.intent, crate::authority::ControlIntent::HostDirect);
        assert!(
            armed.authority.last_change_age_ms.is_some(),
            "a belief change must be dated, not rendered as zero"
        );
        assert_eq!(armed.source, crate::source_state::SourceDto::default());

        control
            .set_feedforward(true, Some(640.0))
            .expect("the serial engine binds the feed host");
        // No source yet: the stored pair is not projected as an input (P0-A inert shape).
        assert_eq!(
            state.sample().feedforward,
            FeedforwardDto::default(),
            "a dead source projected the stored pair as a live feedforward"
        );

        // A fresh source reading makes the stored pair visible, and only then.
        assert!(source.publish(&FetchOutcome::claim(SourceClaim::Live { total_power_w: Some(42.0) })));
        source.pin_reported_age_for_tests(0);
        let fed = state.sample();
        assert!(fed.feedforward.active);
        assert_eq!(fed.feedforward.max_power_w, Some(640.0));
        assert_eq!(
            fed.feedforward.total_power_w,
            Some(42.0),
            "the fresh reading did not reach this tick's input"
        );
        assert!(
            fed.feedforward.filtered_power_w.is_some(),
            "a fresh reading creates a filter state"
        );
        assert_eq!(fed.source.status, crate::source_state::SourceStatus::Live);
    }

    /// Legacy `app.rs::a_live_component_is_folded_into_the_duties_before_the_engine_sees_them` —
    /// restored. `50/0/50 + 0.15/0.40` becomes `65/15/90` on the wire, and the ack states both
    /// the movement and the final bytes.
    #[test]
    fn a_live_component_is_folded_into_the_duties_before_the_engine_sees_them() {
        let (_, control, io) = stubbed();
        io.set_feed_mix(Some(FeedMix { pump: 0.15, fan: 0.40 }));
        let ack = control
            .apply(&frame(50, 0, 50, 0x03))
            .expect("the stub accepts a legal frame");
        assert_eq!(
            io.writes(),
            vec![frame(65, 15, 90, 0x03)],
            "the engine saw something other than the merged frame"
        );
        for phrase in [
            "pump_a 50→65",
            "pump_b 0→15",
            "fan 50→90",
            "前馈已叠加",
            "pump_a=65 pump_b=15 fan=90",
        ] {
            assert!(ack.contains(phrase), "`{phrase}` missing from the ack: {ack}");
        }
        assert!(!ack.contains("前馈分量本帧未叠加"), "{ack}");
    }

    /// Legacy `app.rs::an_all_stop_request_is_never_fed_at_the_command_surface` — restored. The
    /// component is present, the request is the whole-byte-zero shape, and the bytes do not move.
    #[test]
    fn an_all_stop_request_is_never_fed_at_the_command_surface() {
        for mix in [FeedMix { pump: 0.5, fan: 0.5 }, FeedMix { pump: 0.15, fan: 0.4 }] {
            let (_, control, io) = stubbed();
            io.set_feed_mix(Some(mix));
            let stop = frame(0, 0, 0, 0x00);
            let ack = control.apply(&stop).expect("the all-stop frame must reach the engine");
            assert_eq!(io.writes(), vec![stop], "an all-stop request was fed at {mix:?}");
            assert!(command::is_all_stop(&io.writes()[0]));
            assert!(ack.contains("前馈分量本帧未叠加"), "{ack}");
            assert!(ack.contains("全停形状"), "{ack}");
            assert!(!ack.contains("前馈已叠加"), "{ack}");
        }
    }

    /// Legacy `app.rs::a_round_that_changed_no_byte_says_so_instead_of_claiming_a_self_test` —
    /// restored. A zero share and bytes already at 100 both leave the frame equal to the request;
    /// the ack must say the component was merged and still changed nothing, and must not dress the
    /// round up as a merge, a self-test or the all-stop shape.
    #[test]
    fn a_round_that_changed_no_byte_says_so_instead_of_claiming_a_self_test() {
        let (_, control, io) = stubbed();
        io.set_feed_mix(Some(FeedMix { pump: 0.0, fan: 0.0 }));
        let plain = frame(30, 20, 10, 0x07);
        let ack = control.apply(&plain).expect("the stub accepts a legal frame");
        assert_eq!(io.writes(), vec![plain], "a zero component moved a byte");
        assert!(ack.contains("前馈分量本帧未叠加"), "{ack}");
        assert!(ack.contains("分量照样叠了进去"), "{ack}");
        for banned in ["自检帧", "操作员的全停形状", "都不参与", "前馈已叠加"] {
            assert!(!ack.contains(banned), "`{banned}` appeared in the ack: {ack}");
        }

        // Bytes already at the clamp: the same-byte answer, not a claim of movement.
        io.set_feed_mix(Some(FeedMix { pump: 0.5, fan: 0.5 }));
        let saturated = frame(100, 100, 100, 0x00);
        let ack = control.apply(&saturated).expect("the stub accepts a legal frame");
        assert_eq!(
            io.writes(),
            vec![plain, saturated],
            "a saturated frame was rewritten by the component"
        );
        assert!(ack.contains("前馈分量本帧未叠加"), "{ack}");
        assert!(ack.contains("分量照样叠了进去"), "{ack}");
        assert!(!ack.contains("前馈已叠加"), "{ack}");
    }

    /// Legacy `app.rs::without_a_component_the_frame_and_the_ack_are_unchanged` — restored. The
    /// `None` arm must not contain the word `前馈` at all: nothing feed-related happened.
    #[test]
    fn without_a_component_the_frame_and_the_ack_are_unchanged() {
        let (_, control, io) = stubbed();
        let cmd = frame(30, 20, 10, 0x07);
        let ack = control.apply(&cmd).expect("the stub accepts a legal frame");
        assert_eq!(io.writes(), vec![cmd], "a component arrived from nowhere");
        assert!(!ack.contains("前馈"), "the no-component ack talks about feed: {ack}");

        // A merge that changes nothing is not the same answer: the frame is untouched but the
        // ack must say why (the zero-share wording).
        io.set_feed_mix(Some(FeedMix { pump: 0.0, fan: 0.0 }));
        let ack = control.apply(&cmd).expect("the stub accepts a legal frame");
        assert_eq!(io.writes(), vec![cmd, cmd]);
        assert!(ack.contains("前馈分量本帧未叠加"), "{ack}");
    }

    /// Legacy `app.rs::the_feed_ack_describes_the_ladder_instead_of_denying_it` — restored. The
    /// settings ack is written for the feedforward era: it names the ladder, the 16th payload key
    /// and the refusal reasons, and never the M2 "the key does not exist" sentence.
    #[test]
    fn the_feed_ack_describes_the_ladder_instead_of_denying_it() {
        let (_, control, _io) = stubbed();
        let on = control.set_feedforward(true, Some(700.0)).expect("a stated pair");
        let off = control.set_feedforward(false, None).expect("a stated absence");
        for text in [&on, &off] {
            for phrase in [
                "不进 CommandDto",
                "bypass-feed",
                "渲染 null",
                "来源不是 live",
                "龄期越过 FEED_INPUT_MAX_AGE_MS",
                "手动应用保留填写的占空比，本机自动继续按温差调速",
            ] {
                assert!(text.contains(phrase), "`{phrase}` missing: {text}");
            }
            assert!(!text.contains("本席不产数"), "{text}");
            assert!(!text.contains("还没有 feedforward 键"), "{text}");
        }
        assert!(on.contains("已开启合成"), "{on}");
        assert!(on.contains("max_power_w=700"), "{on}");
        assert!(off.contains("本机关闭合成"), "{off}");
        assert!(off.contains("max_power_w 未设定"), "{off}");
    }

    /// D5 through the real command gate: the engine's save failure is the operator-facing error,
    /// and neither the accepted switch nor the denominator moves. A setting that did not reach the
    /// disk is not reported as accepted.
    #[test]
    fn a_d5_save_failure_reaches_the_setting_channel_verbatim_and_is_not_stored() {
        use crate::feed::{FeedStorage, PersistedFeed};
        use std::fs;
        use std::path::Path;

        struct PersistingEngine(Arc<SerialIo>);
        impl LinkSource for PersistingEngine {
            fn engine(&self) -> Engine {
                Engine::Serial
            }
            fn tick(&mut self) -> TickDto {
                TickDto::idle(Engine::Serial)
            }
            fn serial_io(&self) -> Option<Arc<SerialIo>> {
                Some(Arc::clone(&self.0))
            }
        }

        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/bypass-gui-tests/m3s3/control-blocked");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch dir");
        let blocker = dir.join("blocked-parent");
        fs::write(&blocker, "a plain file where a directory must be").expect("blocker");

        let io = SerialIo::with_persisted_feed(crate::source_state::SourceState::new(), PersistedFeed {
            storage: Some(FeedStorage::Legacy(blocker.join("nested"))),
            denominator: None,
        });
        let state = Arc::new(AppState::new(Box::new(PersistingEngine(Arc::clone(&io)))));
        let control = Control::new(state);
        let error = control
            .set_feedforward(true, Some(640.0))
            .expect_err("an unwritable D5 location must not be reported as accepted");
        assert!(!error.is_empty(), "the save failure reached the page without its reason");
        assert_eq!(
            io.feed_parameters(),
            (false, None),
            "a failed D5 save still moved the in-memory pair"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// The clamp boundary at the apply surface: `90/100/95 + 0.15/0.40` is `100/100/100`, and
    /// the receipt states the clamped bytes — never a 105 the firmware would have to fix.
    #[test]
    fn a_component_that_crosses_the_wire_bound_is_clamped_before_the_receipt() {
        let (_, control, io) = stubbed();
        io.set_feed_mix(Some(FeedMix { pump: 0.15, fan: 0.40 }));
        let cmd = frame(90, 100, 95, 0x00);
        let ack = control.apply(&cmd).expect("the stub accepts a legal frame");
        let written = frame(100, 100, 100, 0x00);
        assert_eq!(io.writes(), vec![written], "the wire domain was left to the firmware");
        assert!(ack.contains("pump_a=100 pump_b=100 fan=100"), "{ack}");
        assert!(ack.contains("pump_a 90→100"), "{ack}");
        assert!(ack.contains("fan 95→100"), "{ack}");
        assert!(!ack.contains("105"), "a duty above the wire domain leaked into the ack: {ack}");
    }

    /// The receipt is the **applied** frame, not a copy of the command: every byte it restates is
    /// the byte the engine was handed.
    #[test]
    fn the_receipt_restates_the_post_mix_frame_and_never_the_command() {
        let (_, control, io) = stubbed();
        io.set_feed_mix(Some(FeedMix { pump: 0.2, fan: 0.1 }));
        let cmd = frame(50, 0, 50, 0x03);
        let ack = control.apply(&cmd).expect("the stub accepts a legal frame");
        let written = io.writes()[0];
        assert_eq!(written, command::synthesize(&cmd, io.feed_mix()));
        assert_eq!((written.pump_a, written.pump_b, written.fan), (70, 20, 60));
        assert!(
            ack.contains(&format!(
                "pump_a={} pump_b={} fan={}",
                written.pump_a, written.pump_b, written.fan
            )),
            "the receipt does not restate the written bytes: {ack}"
        );
        assert!(
            !ack.contains("pump_a=50 pump_b=0 fan=50"),
            "the receipt copied the command instead of the applied frame: {ack}"
        );
        assert!(ack.contains("已下发"), "{ack}");
    }

    /// A component never weakens a gate: the observed latch still speaks (about the post-mix
    /// frame), a refused write stays refused, and the all-stop keeps its shape.
    #[test]
    fn a_component_never_weakens_the_latch_or_the_link_gate() {
        // Latch: the notice is appended and it names the frame that goes out, not the request.
        let (_, control, io) = stubbed();
        io.set_feed_mix(Some(FeedMix { pump: 0.15, fan: 0.40 }));
        io.set_latch(Some(true));
        let ack = control
            .apply(&frame(20, 20, 25, 0x05))
            .expect("an observed latch decorates the ack, it does not block the write");
        assert!(ack.contains(LATCH_REJECT_TAG), "{ack}");
        assert!(
            ack.contains("0x05 占空比 35/35/65"),
            "the notice judged the request instead of the written frame: {ack}"
        );
        assert_eq!(io.writes(), vec![frame(35, 35, 65, 0x05)]);

        // The engine's own link/lease refusal is not bypassed by having a component.
        let (_, refused_control, refused_io) = stubbed();
        refused_io.set_feed_mix(Some(FeedMix { pump: 0.15, fan: 0.40 }));
        refused_io.set_write_refusal(Some("link is not open"));
        assert_eq!(
            refused_control
                .apply(&frame(30, 30, 20, 0x07))
                .unwrap_err(),
            "link is not open",
            "a component turned a refused write into a success"
        );
        assert!(refused_io.writes().is_empty(), "a refused write reached the engine");
    }

    /// A blank port is refused before anything is opened, and a failed open is not a session
    /// boundary: the shell's `session_id` still belongs to the previous span.
    #[test]
    fn connect_refuses_a_blank_port_and_a_failed_open_begins_no_session() {
        let (state, control) = serial_control();
        let session = state.session_id();
        assert_eq!(control.connect("   ", None).unwrap_err(), EMPTY_PORT_REFUSAL);
        assert_eq!(control.connect("", Some(9600)).unwrap_err(), EMPTY_PORT_REFUSAL);
        assert!(!state.sample().link.open, "a blank port opened something");

        // A name the OS cannot open: the library's error text is forwarded, no retry, no session.
        let err = control
            .connect("COM_NOT_A_PORT_M2_1C1", Some(DEFAULT_BAUD))
            .unwrap_err();
        assert!(!err.is_empty(), "a failed open must carry the library's reason");
        assert_eq!(state.session_id(), session, "a failed connect began a new session");
        assert!(!state.sample().link.open, "a failed open left the link open");
    }

    /// A disconnect is a session boundary even when the link is already closed, and the ack is the
    /// debug station's sentence.
    #[test]
    fn a_disconnect_begins_a_new_session_and_says_what_it_did() {
        let (state, control) = serial_control();
        let before = state.session_id();
        let ack = control.disconnect().expect("a closed link has nothing left to refuse");
        assert_eq!(ack, "disconnect 完成：串口句柄已释放。");
        let after = state.session_id();
        assert!(after > before, "disconnect did not begin a new session ({before} -> {after})");
        let next = state.sample();
        assert_eq!(next.session_id, after, "the tick must carry the re-stamped session id");
    }

    /// bit3 has exactly one producer. `apply` refuses the `self_test` flag even when the frame is
    /// the legal self-test shape `command::validate` would accept, so M4's `self_test` command
    /// cannot be pre-empted through the apply door; the same shape with the flag cleared is refused
    /// by the frame gate, which is where bit3 through `apply` has always died.
    #[test]
    fn apply_refuses_the_self_test_flag_that_command_validate_would_accept() {
        let (_, control) = serial_control();
        let mut flagged = frame(0, 0, 0, 0x08);
        flagged.self_test = true;
        assert!(
            crate::command::validate(&flagged).is_ok(),
            "0/0/0 + 0x08 with the flag set is the legal self-test frame"
        );
        assert_eq!(control.apply(&flagged).unwrap_err(), APPLY_SELFTEST_REFUSAL);

        let smuggled = frame(0, 0, 0, 0x08);
        let refusal = control.apply(&smuggled).unwrap_err();
        assert!(refusal.contains("bit3"), "{refusal}");
        assert_ne!(refusal, APPLY_SELFTEST_REFUSAL, "the two refusals are not one branch");
    }

    /// The bridge's default baud is the debug station's, and the debug control fixture (M2-1d)
    /// accepts the six control commands through the shared gate instead of refusing them by name.
    #[test]
    fn the_default_baud_is_the_debug_stations_and_the_fixture_accepts_control_commands() {
        assert_eq!(DEFAULT_BAUD, 115200);
        #[cfg(debug_assertions)]
        {
            let state = Arc::new(AppState::new(Box::new(crate::fixture::FixtureEngine::new())));
            let control = Control::new(state);
            assert_eq!(
                control.connect("COM6", None).expect("the fixture accepts a non-empty name"),
                "connect 已返回成功（port=COM6 baud=115200）。链路是否真的在收，只看上方 link 字段。"
            );
            control
                .set_authority(true, false)
                .expect("the fixture binds a belief host now");
            assert!(control
                .apply(&frame(30, 30, 20, 0x07))
                .expect("an armed fixture writes")
                .contains("已下发"));
            assert!(control
                .clear_latch(Some(&frame(0, 0, 0, 0x00)))
                .expect("the whole-byte clearance writes")
                .contains("已写出清锁存帧"));
            assert!(control
                .set_feedforward(false, None)
                .expect("the fixture stores the feed parameters")
                .contains("本机前馈参数已登记"));
            assert_eq!(
                control.disconnect().expect("the fixture closes"),
                "disconnect 完成：串口句柄已释放。"
            );
            // The clearance's shape and the missing payload are still judged before the handle
            // question, so a dirty request is refused by the rule that owns it even here.
            assert_eq!(
                control.clear_latch(None).unwrap_err(),
                CLEAR_LATCH_MISSING_REFUSAL
            );
            let dirty = control.clear_latch(Some(&frame(0, 0, 5, 0x00))).unwrap_err();
            assert!(dirty.contains("清除过流锁存"), "{dirty}");
        }
    }

    /// An engine that binds neither a serial handle nor a fixture handle keeps the gate's
    /// no-handle refusal. This is the arm the old fixture-refusal case used to cover; it stays
    /// live so an engine without a control host can never be silently nodded at.
    struct NoIoEngine;

    impl LinkSource for NoIoEngine {
        fn engine(&self) -> Engine {
            Engine::Serial
        }

        fn tick(&mut self) -> TickDto {
            TickDto::idle(Engine::Serial)
        }
    }

    /// A command on an engine with no handle is refused in words that name the fix — never
    /// accepted in silence.
    #[test]
    fn an_engine_with_no_control_host_is_refused_by_name() {
        let state = Arc::new(AppState::new(Box::new(NoIoEngine)));
        let control = Control::new(state);
        for refusal in [
            control.connect("COM6", None).unwrap_err(),
            control.disconnect().unwrap_err(),
            control.apply(&frame(0, 0, 0, 0x00)).unwrap_err(),
            control.clear_latch(Some(&frame(0, 0, 0, 0x00))).unwrap_err(),
            control.set_authority(true, false).unwrap_err(),
            control.set_feedforward(false, None).unwrap_err(),
        ] {
            assert_eq!(refusal, NO_SERIAL_IO_REFUSAL);
            assert!(refusal.contains("BYPASS_GUI_ENGINE=serial"), "{refusal}");
        }
    }

    // ---------------------------------------------------------------------------------------
    // The latch-rejection notice on the command surface (ported from the debug station's
    // `app.rs` ack cases and `link.rs` notice cases). The engine is the recording stub above, so
    // these are behaviour tests of the gate: no assertion here can be satisfied by a write.
    // ---------------------------------------------------------------------------------------

    /// ① OBSERVED latch + a non-all-stop `apply` => the ack carries the sentence, the write still
    /// happened, and the ack it decorates is still the old one with the sentence appended.
    #[test]
    fn an_observed_latch_adds_the_rejection_notice_to_the_existing_ack() {
        let (_, control, io) = stubbed();
        io.set_latch(Some(true));
        let cmd = frame(20, 20, 25, 0x05);
        let text = control.apply(&cmd).expect("the notice must not block or refuse the write");
        assert!(
            text.contains("已下发（本机已把该帧写出串口，不代表板子已生效）"),
            "{text}"
        );
        assert!(text.contains("执行器有没有真动，只看 rpm_* 与 current_ma"), "{text}");
        assert!(
            text.contains(LATCH_REJECT_TAG),
            "the observed-latch rejection was not made visible: {text}"
        );
        assert!(text.contains("clear_latch"), "{text}");
        assert_eq!(
            text.matches(LATCH_REJECT_TAG).count(),
            1,
            "the notice was duplicated into the ack: {text}"
        );
        assert_eq!(io.writes(), vec![cmd], "the frame the ack describes is the one written");
    }

    /// ② OBSERVED latch + the whole-byte all-stop shape => the ack is EXACTLY what it was before
    /// the notice existed. That frame is the clearance; naming it a rejection would teach the
    /// wrong gesture at the worst moment.
    #[test]
    fn the_all_stop_ack_is_untouched_byte_for_byte() {
        let (_, control, io) = stubbed();
        io.set_latch(Some(true));
        let cmd = frame(0, 0, 0, 0x00);
        let text = control
            .apply(&cmd)
            .expect("the all-stop frame must reach the engine");
        assert_eq!(
            text,
            applied_detail(&cmd, &cmd, None),
            "the clearance frame got a notice: {text}"
        );
        assert_eq!(io.writes(), vec![cmd]);
    }

    /// ③ NEVER OBSERVED and positively clear both leave the ack alone: a latch nobody observed is
    /// not a fact about this board, and `Some(false)` is not a rejection.
    #[test]
    fn an_unread_or_clear_latch_leaves_the_ack_alone() {
        let (_, control, io) = stubbed();
        let cmd = frame(20, 20, 25, 0x05);
        for latch in [None, Some(false)] {
            io.set_latch(latch);
            let text = control.apply(&cmd).expect("a plain frame is a legal write");
            assert_eq!(
                text,
                applied_detail(&cmd, &cmd, None),
                "latch {latch:?} decorated the ack: {text}"
            );
            assert!(!text.contains(LATCH_REJECT_TAG), "{text}");
        }
    }

    /// The ordering nail: the notice reflects the latch **before** the write, never after.
    ///
    /// (a) latched before, cleared by the write ⇒ the ack still names the rejection;
    /// (b) clear before, latched by the write ⇒ no notice;
    /// (c) a latch that holds across the write ⇒ notice;
    /// (d) a non-all-stop `clear_latch` is refused and writes nothing, and an absent `cmd` is a
    /// refusal rather than a guess.
    ///
    /// Moving the `latch_observed()` read after `io.apply` fails (a) and (b) in opposite
    /// directions. The stub is the board here: rev2's only latching write is the M4 `self_test`
    /// command, so which write moves the latch is the stub's business; the order of the two calls
    /// is the gate's and is what this pins.
    #[test]
    fn the_notice_reflects_the_latch_before_the_write_never_the_one_after() {
        let (_, control, io) = stubbed();
        let cmd = frame(20, 20, 25, 0x05);

        io.set_latch(Some(true));
        io.latch_after_write(Some(None));
        let text = control.apply(&cmd).expect("the write must happen");
        assert!(
            text.contains(LATCH_REJECT_TAG),
            "the latch cleared BY the write was read after it: {text}"
        );
        assert_eq!(io.latch_observed(), None, "the stub did clear the latch during the write");

        io.set_latch(Some(false));
        io.latch_after_write(Some(Some(true)));
        let text = control.apply(&cmd).expect("the write must happen");
        assert!(
            !text.contains(LATCH_REJECT_TAG),
            "the latch created BY the write was read after it: {text}"
        );
        assert_eq!(io.latch_observed(), Some(true));

        io.set_latch(Some(true));
        io.latch_after_write(None);
        let text = control.apply(&cmd).expect("the write must happen");
        assert!(text.contains(LATCH_REJECT_TAG), "a latch that held across the write is a rejection: {text}");

        let writes_before = io.writes().len();
        let refusal = control.clear_latch(Some(&frame(0, 0, 5, 0x00))).unwrap_err();
        assert!(refusal.contains("清除过流锁存"), "{refusal}");
        assert_eq!(io.writes().len(), writes_before, "a dirty clearance reached the wire");
        assert!(control.clear_latch(None).unwrap_err().contains("缺少参数"));
        assert_eq!(io.writes().len(), writes_before);
    }

    // ---------------------------------------------------------------------------------------
    // The notice as a pure sentence (ported from the debug station's `link.rs` cases).
    // ---------------------------------------------------------------------------------------

    /// ① OBSERVED latch + a frame that is not the all-stop shape => the sentence is there, names
    /// the shape it judged, and points at the one gesture that actually clears a latch.
    #[test]
    fn an_observed_latch_and_a_non_all_stop_frame_are_said_out_loud() {
        let notice = latch_rejection_notice(Some(true), &frame(20, 20, 25, 0x05))
            .expect("an observed latch with a rejected shape must be made visible");
        assert!(notice.contains(LATCH_REJECT_TAG), "{notice}");
        assert!(notice.contains("拒绝"), "{notice}");
        assert!(notice.contains("0x05 占空比 20/20/25"), "{notice}");
        assert!(notice.contains("clear_latch"), "{notice}");
        // The two facts the operator would otherwise have to derive from the firmware: this host
        // does not refuse the write, and a rejection still renews the lease.
        assert!(notice.contains("仍照写"), "{notice}");
        assert!(notice.contains("租约仍续"), "{notice}");
    }

    /// ② OBSERVED latch + the whole-byte all-stop shape => SILENT, under any seq, because that
    /// frame IS the clearance. The judgement goes through `command::is_all_stop`, never through a
    /// duty triple written out here.
    #[test]
    fn the_latch_clearing_shape_is_never_named_a_rejection() {
        let all_stop = frame(0, 0, 0, 0x00);
        assert!(command::is_all_stop(&all_stop));
        assert_eq!(latch_rejection_notice(Some(true), &all_stop), None);
        assert_eq!(
            latch_rejection_notice(
                Some(true),
                &CommandDto {
                    seq: 0xFF,
                    ..all_stop
                }
            ),
            None,
            "the seq is not a duty: the whole-byte predicate must not read one as a rejection"
        );
    }

    /// ③ NEVER OBSERVED => SILENT, and so is a latch the board positively reports clear. `None`
    /// is not `Some(false)`, but neither one may speak: a latch nobody observed is not a fact
    /// about this board.
    #[test]
    fn an_unread_or_reported_clear_latch_stays_silent() {
        let loaded = frame(20, 20, 25, 0x05);
        assert_eq!(latch_rejection_notice(None, &loaded), None);
        assert_eq!(
            latch_rejection_notice(Some(false), &loaded),
            None,
            "a board reporting no latch must not be described as rejecting anything"
        );
    }

    /// The self-test frame is the exact case a `sw & 0x07` mask gets wrong: duties 0/0/0 with
    /// bit3 set is NOT all-stop, so under an observed latch it is rejected and must be said to
    /// be. Its producer (`self_test`) is M4's; the policy builder and the notice exist now.
    #[test]
    fn a_bit3_selftest_frame_is_rejected_like_any_other_non_all_stop_shape() {
        let self_test = command::self_test(3);
        assert!(
            !command::is_all_stop(&self_test),
            "the whole-byte predicate must not read the self-test frame as all-stop"
        );
        let notice = latch_rejection_notice(Some(true), &self_test)
            .expect("a rejected self-test frame is the case a mask would hide");
        assert!(notice.contains("0x08 占空比 0/0/0"), "{notice}");
        assert_eq!(latch_rejection_notice(None, &self_test), None);
    }

    /// The clearance itself: exactly the whole-byte-zero frame is written, and every dirty shape
    /// is refused before the write. The ack restates the frame that actually went out and points
    /// at the board's own two readings for proof.
    #[test]
    fn clear_latch_writes_only_the_whole_byte_zero_shape_and_says_so() {
        let (_, control, io) = stubbed();
        let cmd = frame(0, 0, 0, 0x00);
        let text = control.clear_latch(Some(&cmd)).expect("the whole-byte all-stop clears");
        assert_eq!(io.writes(), vec![cmd], "the clearance frame is 0/0/0 + switches=0x00");
        assert!(text.contains("清锁存帧 0/0/0"), "{text}");
        assert!(text.contains("switches=0x00"), "{text}");
        assert!(text.contains("不要相信这条确认"), "{text}");

        for dirty in [frame(0, 0, 5, 0x00), frame(0, 0, 0, 0x01), frame(0, 0, 0, 0x08)] {
            let writes_before = io.writes().len();
            let refusal = control.clear_latch(Some(&dirty)).unwrap_err();
            assert!(refusal.contains("清除过流锁存"), "{dirty:?} was not refused: {refusal}");
            assert_eq!(io.writes().len(), writes_before, "{dirty:?} reached the wire");
        }
    }

    /// A bound engine receives the belief verbatim, and the ack names the gate that belief
    /// produces. `(true, true)` never reaches a bound engine: both the serial engine and the
    /// debug control fixture refuse it with the shared sentence, forwarded unchanged.
    #[test]
    fn a_bound_engine_receives_the_belief_and_the_ack_names_the_gate_it_produces() {
        let (_, control, io) = stubbed();
        let ack = control.set_authority(true, false).expect("a belief is storable");
        assert_eq!(io.beliefs(), vec![(true, false)], "the pair was not forwarded verbatim");
        assert!(ack.contains("armed=true released=false"), "{ack}");
        assert!(ack.contains("放行"), "a permitted belief must name the open gate: {ack}");
        assert!(ack.contains("不要相信这条确认"), "{ack}");

        let ack = control.set_authority(false, false).expect("a belief is storable");
        assert!(ack.contains("reason=not_armed"), "{ack}");
        assert_eq!(io.beliefs().last(), Some(&(false, false)));

        let ack = control.set_authority(false, true).expect("a belief is storable");
        assert!(ack.contains("reason=handed_over"), "{ack}");
        assert_eq!(io.beliefs().last(), Some(&(false, true)));

        let (_, serial) = serial_control();
        assert_eq!(
            serial.set_authority(true, true).unwrap_err(),
            ARMED_AND_RELEASED_REFUSAL,
            "the self-contradictory pair must be refused, not stored"
        );
        #[cfg(debug_assertions)]
        {
            let fixture = Control::new(Arc::new(AppState::new(Box::new(
                crate::fixture::FixtureEngine::new(),
            ))));
            assert_eq!(
                fixture.set_authority(true, true).unwrap_err(),
                ARMED_AND_RELEASED_REFUSAL,
                "the fixture binds the same belief host and must refuse the contradiction, never nod"
            );
        }
    }

    /// An absent denominator is a stated absence, never a zero and never a default. The value
    /// reaches the engine as `Some((.., None))`, the ack says so, and both acks name the five
    /// computed slots — which have no producer until M3, so this ack promises none of them.
    #[test]
    fn an_absent_denominator_stays_absent_and_is_never_a_number() {
        let (_, control, io) = stubbed();
        let absent = control
            .set_feedforward(true, None)
            .expect("a stated absence is a legal parameter");
        assert_eq!(io.feeds(), vec![(true, None)], "None was folded into a number");
        assert!(absent.contains("max_power_w 未设定"), "{absent}");
        assert!(absent.contains("渲染 null"), "{absent}");

        let stated = control
            .set_feedforward(false, Some(640.0))
            .expect("a stated denominator is a legal parameter");
        assert_eq!(io.feeds(), vec![(true, None), (false, Some(640.0))]);
        assert!(stated.contains("max_power_w=640"), "{stated}");

        for text in [absent, stated] {
            assert!(text.contains("五个算出来的量"), "{text}");
            assert!(!text.contains("六个"), "the count of computed slots moved: {text}");
            assert!(text.contains("不进 CommandDto"), "{text}");
        }
    }

    /// A present denominator must be finite and > 0; the refusal happens at the gate, before any
    /// engine is reached, and `None` keeps its "not stated" meaning. A refused value must not be
    /// stored or forwarded.
    #[test]
    fn a_non_positive_or_non_finite_denominator_is_refused_before_the_engine() {
        let (_, control, io) = stubbed();
        for bad in [0.0f32, -1.0, f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            let refusal = control
                .set_feedforward(true, Some(bad))
                .expect_err("a denominator the normalization cannot divide by must be refused");
            assert!(refusal.contains("max_power_w"), "{refusal}");
            assert!(refusal.contains("有限且 > 0"), "{refusal}");
        }
        assert!(io.feeds().is_empty(), "a refused denominator reached the engine: {:?}", io.feeds());

        // The same refusal on an engine with no handle: this is a parameter rule, not a port rule.
        let (_, serial) = serial_control();
        assert!(serial.set_feedforward(true, Some(0.0)).unwrap_err().contains("max_power_w"));

        // The legal shapes still pass and are forwarded verbatim.
        assert!(control.set_feedforward(true, None).is_ok());
        assert!(control.set_feedforward(false, Some(640.0)).is_ok());
        assert_eq!(io.feeds(), vec![(true, None), (false, Some(640.0))]);
    }

    /// `clear_latch` is not a second producer of the bit3 self-test: a request carrying the flag
    /// is refused with the apply gate's own sentence before any frame is built, and nothing is
    /// written. The `0/0/0 + 0x08` self-test shape alone is already refused by the whole-byte rule.
    #[test]
    fn clear_latch_refuses_a_self_test_flag_before_it_builds_a_frame() {
        let (_, control, io) = stubbed();
        let mut flagged = frame(0, 0, 0, 0x00);
        flagged.self_test = true;
        assert_eq!(control.clear_latch(Some(&flagged)).unwrap_err(), APPLY_SELFTEST_REFUSAL);
        let mut self_test_shape = frame(0, 0, 0, 0x08);
        self_test_shape.self_test = true;
        assert_eq!(
            control.clear_latch(Some(&self_test_shape)).unwrap_err(),
            APPLY_SELFTEST_REFUSAL
        );
        assert!(io.writes().is_empty(), "a flagged clearance reached the wire");
    }

    /// An engine that binds no belief host refuses both settings in words, never `Ok`. This is
    /// the M2 shape of an unbound engine — the trait defaults are pinned separately in
    /// `engine.rs::an_engine_that_never_bound_the_belief_surface_refuses_instead_of_nodding`.
    /// The debug control fixture is no longer an instance of this shape: it binds a host, and
    /// the acceptance path is covered above.
    #[test]
    fn an_unbound_engine_answers_a_setting_with_a_refusal_not_an_ok() {
        let control = Control::new(Arc::new(AppState::new(Box::new(NoIoEngine))));
        for refusal in [
            control.set_authority(true, false).unwrap_err(),
            control.set_feedforward(true, Some(700.0)).unwrap_err(),
            control.set_feedforward(false, None).unwrap_err(),
        ] {
            assert_eq!(refusal, NO_SERIAL_IO_REFUSAL);
            assert!(!refusal.is_empty(), "an unbound setting was refused without a reason");
        }
    }

    // ---------------------------------------------------------------------------------------
    // The debug control fixture through the real command gate (M2-1d). `states`/`verdicts` are
    // the same ones the serial engine runs; the tests below only prove the gate reaches the
    // model and that the projection consumes what the model wrote.
    // ---------------------------------------------------------------------------------------

    #[cfg(debug_assertions)]
    fn fixture_control() -> (Arc<AppState>, Arc<Control>, Arc<crate::fixture::FixtureIo>) {
        let engine = crate::fixture::FixtureEngine::new();
        let io = engine.io();
        let state = Arc::new(AppState::new(Box::new(engine)));
        let control = Control::new(Arc::clone(&state));
        (state, control, io)
    }

    #[cfg(debug_assertions)]
    #[test]
    fn a_fixture_apply_through_the_gate_lands_the_readback_and_the_shared_verdict() {
        let (state, control, _io) = fixture_control();
        control.set_authority(true, false).expect("the fixture binds the belief");
        control.connect("FIXTURE", None).expect("the fixture opens");
        let ack = control.apply(&frame(50, 40, 30, 0x05)).expect("an armed fixture writes");
        assert!(ack.contains("已下发"), "{ack}");

        state.service_io();
        let snapshot = state.sample();
        let telemetry = snapshot.telemetry.clone().expect("the model served a frame");
        assert_eq!(
            (telemetry.applied_pump_a_duty, telemetry.applied_pump_b_duty, telemetry.applied_fan_duty),
            (50, 40, 30)
        );
        assert_eq!(snapshot.command.expect("the echo").switches, 0x05);
        assert_eq!(
            snapshot.authority.effect_verdict,
            crate::authority::EffectVerdict::Matching,
            "the shared verdict must read the model's own readback"
        );
        assert_eq!(snapshot.link.heartbeat.reason, None, "an armed heartbeat is running");
    }

    /// The latch notice is the gate's, not the fixture's: it is read before the write and
    /// appended to the ack the write already earned, while the verdict stays `matching` because
    /// the model's 0/0/0 is the level its observed latch explains.
    #[cfg(debug_assertions)]
    #[test]
    fn a_latched_fixture_apply_carries_the_shared_latch_notice() {
        let (state, control, io) = fixture_control();
        control.set_authority(true, false).expect("the fixture binds the belief");
        control.connect("FIXTURE", None).expect("the fixture opens");
        io.apply(&command::self_test(1)).expect("the model's probe is a legal frame");
        state.service_io();
        assert_eq!(io.latch_observed(), Some(true));

        let ack = control.apply(&frame(20, 20, 25, 0x05)).expect("the frame is still written");
        assert_eq!(ack.matches(LATCH_REJECT_TAG).count(), 1, "{ack}");
        assert!(ack.contains("clear_latch"), "{ack}");

        state.service_io();
        let snapshot = state.sample();
        let telemetry = snapshot.telemetry.clone().expect("a latched model still delivers");
        assert!(telemetry.oc_latched);
        assert_eq!(
            (telemetry.applied_pump_a_duty, telemetry.applied_pump_b_duty, telemetry.applied_fan_duty),
            (0, 0, 0),
            "the model drove a frame its latch refused"
        );
        assert_eq!(
            snapshot.authority.effect_verdict,
            crate::authority::EffectVerdict::Matching,
            "the observed latch explains the 0/0/0 readback (the shared rule 7)"
        );
    }

    /// A fixture session boundary is the shell's, not the engine's: connect and every disconnect
    /// re-stamp `session_id`; a refused command does not.
    #[cfg(debug_assertions)]
    #[test]
    fn a_fixture_session_boundary_is_re_stamped_and_a_refusal_is_not() {
        let (state, control, _io) = fixture_control();
        let before = state.session_id();
        control.connect("FIXTURE", None).expect("the fixture opens");
        let connected = state.session_id();
        assert!(connected > before, "connect did not begin a session");
        let refusal = control.apply(&frame(30, 30, 20, 0x07)).unwrap_err();
        assert!(refusal.contains("本机尚未授权"), "{refusal}");
        assert_eq!(state.session_id(), connected, "a refused command began a session");
        control.disconnect().expect("the fixture closes");
        assert!(state.session_id() > connected, "disconnect did not begin a session");
    }

    /// The same illegal shapes the serial gate refuses are refused before the fixture's model
    /// sees a byte: the frame gate, the self-test door, the clearance shape and the blank port.
    #[cfg(debug_assertions)]
    #[test]
    fn the_fixture_gate_refuses_the_same_illegal_shapes_before_the_model_moves() {
        let (state, control, _io) = fixture_control();
        control.set_authority(true, false).expect("the fixture binds the belief");
        control.connect("FIXTURE", None).expect("the fixture opens");
        state.service_io();
        let before = state.sample().counters.tx_frames;

        let mut flagged = frame(0, 0, 0, 0x08);
        flagged.self_test = true;
        assert_eq!(control.apply(&flagged).unwrap_err(), APPLY_SELFTEST_REFUSAL);
        let reserved = control.apply(&frame(30, 30, 20, 0x10)).unwrap_err();
        assert!(reserved.contains("bit4..7 未定义"), "{reserved}");
        assert_eq!(control.connect("   ", None).unwrap_err(), EMPTY_PORT_REFUSAL);
        assert_eq!(control.clear_latch(None).unwrap_err(), CLEAR_LATCH_MISSING_REFUSAL);
        let dirty = control.clear_latch(Some(&frame(0, 0, 5, 0x00))).unwrap_err();
        assert!(dirty.contains("清除过流锁存"), "{dirty}");
        assert_eq!(
            control.set_authority(true, true).unwrap_err(),
            ARMED_AND_RELEASED_REFUSAL
        );

        state.service_io();
        assert_eq!(
            state.sample().counters.tx_frames,
            before,
            "an illegal command reached the model"
        );
    }

    /// `set_feedforward` stores both parameters and writes no byte. M3-S1 appends the
    /// `feedforward` key, but the engine projection is S2's: until then the key is the inert
    /// shape (`active=false`, six nulls) and the stored pair does not reach it.
    #[cfg(debug_assertions)]
    #[test]
    fn the_fixture_stores_feed_parameters_without_a_byte_and_the_key_stays_inert() {
        let (state, control, io) = fixture_control();
        state.service_io();
        let before = state.sample().counters.tx_frames;

        let stated = control
            .set_feedforward(true, Some(700.0))
            .expect("a stated denominator is a legal parameter");
        assert!(stated.contains("max_power_w=700"), "{stated}");
        assert_eq!(io.feed_parameters(), (true, Some(700.0)));

        let absent = control
            .set_feedforward(false, None)
            .expect("an absent denominator is a stated absence");
        assert!(absent.contains("max_power_w 未设定"), "{absent}");
        assert_eq!(io.feed_parameters(), (false, None));

        state.service_io();
        let snapshot = state.sample();
        assert_eq!(snapshot.counters.tx_frames, before, "a setting wrote a byte");
        let json = serde_json::to_string(snapshot.as_ref()).expect("the payload serializes");
        let value: serde_json::Value = serde_json::from_str(&json).expect("the payload is JSON");
        assert_eq!(
            value["feedforward"],
            serde_json::json!({
                "active": false,
                "total_power_w": null,
                "filtered_power_w": null,
                "normalized": null,
                "ff_pump": null,
                "ff_fan": null,
                "max_power_w": null,
            }),
            "S1's key must stay inert until the S2 projection lands: {json}"
        );
    }

    // ---------------------------------------------------------------------------------------
    // M4-S6: read-only self-test and the service run manager.
    // ---------------------------------------------------------------------------------------

    fn healthy_tick() -> TickDto {
        use crate::dto::{CountersDto, LinkDto, StateDto, TelemetryDto};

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

    /// `(writes, beliefs, feeds, host_auto)` — every mutation the stub could have recorded.
    fn stub_mutations(io: &StubIo) -> (usize, usize, usize, usize) {
        io.with(|recorded| {
            (
                recorded.writes.len(),
                recorded.beliefs.len(),
                recorded.feeds.len(),
                recorded.host_auto.len(),
            )
        })
    }

    /// The simulated engine: a published healthy snapshot makes the self-test return
    /// structured checks, every one passing, and the stub records **zero** writes. The
    /// command also registers and finishes its run, so the status is observable.
    #[test]
    fn self_test_reports_structured_checks_and_emits_zero_writes() {
        let (state, control, io) = stubbed();
        state.store.publish(Arc::new(healthy_tick()));

        let report = control.self_test().expect("the self-test has no refusal path");
        assert_eq!(report["kind"], "self_test");
        assert_eq!(report["state"], "completed");
        assert_eq!(report["ok"], true);
        assert_eq!(report["complete"], true);
        assert_eq!(report["passes"], 8);
        assert_eq!(report["failures"], 0);
        assert_eq!(report["unsupported"], 0);
        assert_eq!(report["writes_emitted"], 0, "self_test claims a write");
        let checks = report["checks"].as_array().expect("checks is an array");
        assert_eq!(checks.len(), 8);
        assert!(
            checks.iter().all(|check| check["status"] == "pass"),
            "{checks:?}"
        );
        assert_eq!(
            stub_mutations(&io),
            (0, 0, 0, 0),
            "self_test reached a mutation path"
        );
        assert_eq!(io.dissects().len(), 0);
        assert_eq!(io.replays().len(), 0);
        assert_eq!(io.injects(), 0);

        let status = control.service_status();
        assert!(status.running.is_empty(), "the self-test run was not finished");
        assert_eq!(status.recent.len(), 1);
        assert_eq!(status.recent[0].kind, "self_test");
        assert_eq!(status.recent[0].state, "completed");
    }

    /// Without a snapshot the report is honest: `unsupported`, not a borrowed pass, and
    /// still zero writes. The local downlink-policy check remains judgeable.
    #[test]
    fn self_test_without_a_snapshot_reports_unsupported_and_still_writes_nothing() {
        let (_, control, io) = stubbed();
        let report = control.self_test().expect("the self-test has no refusal path");
        assert_eq!(report["state"], "completed");
        assert_eq!(report["ok"], false);
        assert_eq!(report["complete"], false);
        assert_eq!(report["failures"], 0);
        assert!(report["unsupported"].as_u64().unwrap_or(0) > 0);
        assert_eq!(report["writes_emitted"], 0);
        assert_eq!(
            report["checks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|check| check["id"] == "downlink_policy")
                .map(|check| check["status"].clone()),
            Some(serde_json::json!("pass"))
        );
        assert_eq!(
            stub_mutations(&io),
            (0, 0, 0, 0),
            "a snapshot-less self_test reached a mutation path"
        );
    }

    /// A stale, invalid and latched snapshot is reported as failures, and the command still
    /// writes nothing: a diagnostic never fixes the condition it reports.
    #[test]
    fn self_test_reports_failures_without_writing_a_byte() {
        let (state, control, io) = stubbed();
        let mut tick = healthy_tick();
        let telemetry = tick.telemetry.as_mut().expect("sample telemetry");
        telemetry.age_ms = 400;
        telemetry.aht_ok = false;
        telemetry.oc_latched = true;
        state.store.publish(Arc::new(tick));

        let report = control.self_test().expect("the self-test has no refusal path");
        assert_eq!(report["ok"], false);
        assert!(report["failures"].as_u64().unwrap_or(0) >= 3);
        assert_eq!(report["writes_emitted"], 0);
        assert_eq!(
            stub_mutations(&io),
            (0, 0, 0, 0),
            "a failing self_test reached a mutation path"
        );
    }

    /// `stop_run` flips every tracked job, is idempotent, and answers `nothing_running`
    /// once the jobs have finished. No stub mutation is recorded at any point.
    #[test]
    fn stop_run_cancels_every_tracked_run_and_is_idempotent() {
        let (_, control, io) = stubbed();
        let bench = control.start_service_run_for_test(ServiceRunKind::Bench);
        let verify = control.start_service_run_for_test(ServiceRunKind::Verify);

        let first = control.stop_run().expect("stop_run has no refusal path");
        assert_eq!(first["accepted"], true);
        assert_eq!(first["reason"], "cancelled");
        let status = control.service_status();
        assert_eq!(status.running.len(), 2);
        assert!(status.running.iter().all(|run| run.cancel_requested));
        assert_eq!(status.running[0].kind, "run_bench");
        assert_eq!(status.running[1].kind, "run_verify");

        let second = control.stop_run().expect("stop_run has no refusal path");
        assert_eq!(second["accepted"], true);
        assert_eq!(second["reason"], "already_stopping");

        control.finish_service_run_for_test(bench.id, "cancelled");
        control.finish_service_run_for_test(verify.id, "cancelled");
        let third = control.stop_run().expect("stop_run has no refusal path");
        assert_eq!(third["accepted"], true);
        assert_eq!(third["reason"], "nothing_running");
        assert_eq!(control.service_status().recent.len(), 2);
        assert_eq!(
            stub_mutations(&io),
            (0, 0, 0, 0),
            "stop_run reached a mutation path"
        );
    }

    /// The first stop with nothing registered is accepted, says so, and writes nothing.
    #[test]
    fn stop_run_with_nothing_running_is_accepted_and_safe() {
        let (_, control, io) = stubbed();
        let serial = control
            .app
            .serial_io
            .as_ref()
            .expect("the stubbed shell still holds its serial handle");
        let before = serial.stop_epoch();
        let reply = control.stop_run().expect("stop_run has no refusal path");
        assert_eq!(reply["accepted"], true);
        assert_eq!(reply["reason"], "nothing_running");
        assert_eq!(
            serial.stop_epoch(),
            before + 1,
            "stop_run must advance the lock-free stop epoch (R-A2), even with no service job"
        );
        assert_eq!(
            stub_mutations(&io),
            (0, 0, 0, 0),
            "stop_run reached a mutation path"
        );
    }

    /// Promptness: `stop_run` answers while another command owns the command turn. If it
    /// took the turn, a long `apply`/`connect` would delay the cancellation — the one thing
    /// the stop control exists to avoid. The holder releases before the assertion so a
    /// regression fails the test instead of hanging it.
    #[test]
    fn stop_run_answers_while_another_command_holds_the_turn() {
        let (_, control, io) = stubbed();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder = {
            let control = Arc::clone(&control);
            std::thread::spawn(move || {
                control.hold_turn(|| {
                    held_tx.send(()).expect("announce the held turn");
                    release_rx
                        .recv_timeout(Duration::from_secs(5))
                        .expect("the test must release the turn");
                });
            })
        };
        held_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the turn was never held");

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let stopper = {
            let control = Arc::clone(&control);
            std::thread::spawn(move || {
                done_tx
                    .send(control.stop_run())
                    .expect("send the stop reply");
            })
        };
        let observed = done_rx.recv_timeout(Duration::from_millis(500));
        release_tx.send(()).expect("release the held turn");
        holder.join().expect("the holder must not panic");
        stopper.join().expect("the stopper must not panic");

        let reply = observed
            .expect("stop_run waited for the command turn")
            .expect("stop_run returns a reply");
        assert_eq!(reply["accepted"], true);
        assert_eq!(reply["reason"], "nothing_running");
        assert_eq!(
            stub_mutations(&io),
            (0, 0, 0, 0),
            "stop_run reached a mutation path"
        );
    }

        // ---------------------------------------------------------------------------------------
    // M4-S7: run_bench / run_verify gates, script, cancellation and terminal states.
    // ---------------------------------------------------------------------------------------

    fn armed_tick() -> TickDto {
        let mut tick = healthy_tick();
        tick.authority.armed = true;
        tick.authority.released = false;
        tick
    }

    fn benched_duty() -> BenchDuty {
        BenchDuty {
            pa: Some(60),
            pb: Some(50),
            fn_duty: Some(40),
            sw: Some(quality_run::BENCH_SWITCHES),
        }
    }

    fn wait_for_idle(control: &Arc<Control>, timeout_ms: u64) -> crate::service_run::ServiceStatusDto {
        let started = Instant::now();
        loop {
            let status = control.service_status();
            if status.running.is_empty() {
                return status;
            }
            assert!(
                started.elapsed().as_millis() < u128::from(timeout_ms),
                "service run did not finish within {timeout_ms} ms: {:?}",
                status.running
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_for_progress(control: &Arc<Control>, timeout_ms: u64) {
        let started = Instant::now();
        loop {
            let status = control.service_status();
            if status
                .running
                .iter()
                .any(|run| run.writes_emitted > 0 || run.progress > 0)
            {
                return;
            }
            assert!(
                started.elapsed().as_millis() < u128::from(timeout_ms),
                "the worker never published progress: {:?}",
                status.running
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Every start refusal, one scenario per gate. Both run names share the gate;
    /// neither may register a job on a refusal. `confirm=false` is the service-mode
    /// attestation the backend has (M2-CONTRACT §7.7).
    #[test]
    fn both_run_commands_refuse_every_missing_precondition() {
        let (state, control, io) = stubbed();
        // No published snapshot at all.
        assert_eq!(
            control.run_bench(Some(benched_duty()), 1, true).unwrap().reason,
            "telemetry-missing"
        );
        assert_eq!(control.run_verify(true).unwrap().reason, "telemetry-missing");
        // Attestation absent (not in the service panel / not confirmed).
        state.store.publish(Arc::new(armed_tick()));
        assert_eq!(
            control.run_bench(Some(benched_duty()), 1, false).unwrap().reason,
            "service-mode-required"
        );
        assert_eq!(control.run_verify(false).unwrap().reason, "service-mode-required");
        assert!(control.service_status().running.is_empty());

        let cases: Vec<(&str, Box<dyn Fn(&mut TickDto)>)> = vec![
            ("link-not-open", Box::new(|tick: &mut TickDto| tick.link.open = false)),
            ("not-armed", Box::new(|tick: &mut TickDto| tick.authority.armed = false)),
            ("released", Box::new(|tick: &mut TickDto| tick.authority.released = true)),
            ("telemetry-stale", Box::new(|tick: &mut TickDto| {
                tick.telemetry.as_mut().unwrap().age_ms = 300;
            })),
            ("sensors-invalid", Box::new(|tick: &mut TickDto| {
                tick.telemetry.as_mut().unwrap().aht_ok = false;
            })),
            ("latch-set", Box::new(|tick: &mut TickDto| {
                tick.telemetry.as_mut().unwrap().oc_latched = true;
            })),
            ("switches-open", Box::new(|tick: &mut TickDto| {
                tick.telemetry.as_mut().unwrap().sw_fan = false;
            })),
            ("owner-fallback", Box::new(|tick: &mut TickDto| {
                tick.telemetry.as_mut().unwrap().owner = 2;
            })),
        ];
        for (reason, mutate) in cases {
            let mut tick = armed_tick();
            mutate(&mut tick);
            state.store.publish(Arc::new(tick));
            assert_eq!(
                control.run_bench(Some(benched_duty()), 1, true).unwrap().reason,
                reason,
                "run_bench missed the {reason} gate"
            );
            assert_eq!(
                control.run_verify(true).unwrap().reason,
                reason,
                "run_verify missed the {reason} gate"
            );
        }

        // Host auto running: both names refuse, and the gate says which word.
        io.with(|recorded| recorded.auto_active = Some(true));
        state.store.publish(Arc::new(armed_tick()));
        assert_eq!(
            control.run_bench(Some(benched_duty()), 1, true).unwrap().reason,
            "auto-active"
        );
        assert_eq!(control.run_verify(true).unwrap().reason, "auto-active");
        io.with(|recorded| recorded.auto_active = None);
        assert_eq!(
            control.run_bench(Some(benched_duty()), 1, true).unwrap().reason,
            "auto-unknown"
        );
        io.with(|recorded| recorded.auto_active = Some(false));

        // Duty/duration shapes are judged before any job is registered.
        assert_eq!(
            control.run_bench(None, 1, true).unwrap().reason,
            "bench-duty-invalid"
        );
        assert_eq!(
            control.run_bench(Some(benched_duty()), 0, true).unwrap().reason,
            "bench-duration-invalid"
        );
        assert!(control.service_status().running.is_empty());
    }

    /// A real bench worker on the fixture: exactly 1000 scripted frames, all with
    /// switches 0x07, ending back at the applied baseline; no other command ran.
    #[cfg(debug_assertions)]
    #[test]
    fn the_fixture_bench_writes_only_the_scripted_frames_and_returns_to_baseline() {
        let (state, control, _io) = fixture_control();
        control.connect("FIXTURE", None).expect("the fixture opens");
        control.set_authority(true, false).expect("the fixture binds the belief");
        state.service_io();
        let before = state.sample();
        state.publish(Arc::clone(&before));
        let tx_before = before.counters.tx_frames;

        let reply = control
            .run_bench(Some(benched_duty()), 1, true)
            .expect("the run command has no Err path here");
        assert_eq!(reply.accepted, true);
        assert_eq!(reply.reason, "accepted");
        let run_id = reply.run_id.expect("an accepted run has an id");

        let status = wait_for_idle(&control, 10_000);
        assert_eq!(status.recent[0].id, run_id);
        assert_eq!(status.recent[0].kind, "run_bench");
        assert_eq!(status.recent[0].state, "completed");
        assert_eq!(status.recent[0].ok, Some(true));
        assert_eq!(status.recent[0].writes_emitted, 1_000);
        assert_eq!(status.recent[0].progress, 100);
        assert_eq!(status.recent[0].phase, "done");

        state.service_io();
        let after = state.sample();
        assert_eq!(
            after.counters.tx_frames - tx_before,
            1_000,
            "the fixture recorded a write that was not one scripted frame"
        );
        let telemetry = after.telemetry.clone().expect("the model still serves");
        assert_eq!(
            (
                telemetry.applied_pump_a_duty,
                telemetry.applied_pump_b_duty,
                telemetry.applied_fan_duty
            ),
            (30, 30, 20),
            "the final frame did not return to the applied baseline"
        );
    }

    /// `run_verify` has no I/O handle at all: a full walk on the fixture leaves
    /// `tx_frames` unchanged and reports `writes_emitted: 0`.
    #[cfg(debug_assertions)]
    #[test]
    fn the_fixture_verify_walks_read_only_phases_and_emits_zero_writes() {
        let (state, control, _io) = fixture_control();
        control.connect("FIXTURE", None).expect("the fixture opens");
        control.set_authority(true, false).expect("the fixture binds the belief");
        state.service_io();
        let before = state.sample();
        state.publish(Arc::clone(&before));
        let tx_before = before.counters.tx_frames;

        let publisher = {
            let state = Arc::clone(&state);
            std::thread::spawn(move || {
                for _ in 0..40 {
                    state.service_io();
                    let tick = state.sample();
                    state.publish(tick);
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
        };
        let reply = control
            .run_verify_with(true, VerifyTimings::fast())
            .expect("the verify command has no Err path here");
        assert_eq!(reply.accepted, true);
        let status = wait_for_idle(&control, 5_000);
        publisher.join().expect("the publisher must not panic");
        assert_eq!(status.recent[0].kind, "run_verify");
        assert_eq!(status.recent[0].state, "completed");
        assert_eq!(status.recent[0].writes_emitted, 0);
        // The fixture models a loaded 820 mA rail, which is a real standby-check
        // failure; the run still completes honestly instead of borrowing a pass.
        assert_eq!(status.recent[0].ok, Some(false));
        assert!(
            status.recent[0].detail.contains("失败 1"),
            "{}",
            status.recent[0].detail
        );
        assert!(status.recent[0].detail.contains("写出 0 帧"));

        state.service_io();
        let after = state.sample();
        assert_eq!(
            after.counters.tx_frames, tx_before,
            "run_verify wrote a frame"
        );
    }

    /// `stop_run` cancels a live bench promptly, and the worker writes nothing
    /// after observing the flag. Every frame it did write is a legal scripted one.
    #[test]
    fn stop_run_cancels_a_live_bench_and_no_later_frame_is_written() {
        let (state, control, io) = stubbed();
        state.store.publish(Arc::new(armed_tick()));
        let reply = control
            .run_bench(Some(benched_duty()), 30, true)
            .expect("the run command has no Err path here");
        assert_eq!(reply.accepted, true);
        wait_for_progress(&control, 2_000);

        let stop = control.stop_run().expect("stop_run has no refusal path");
        assert_eq!(stop["reason"], "cancelled");
        let status = wait_for_idle(&control, 2_000);
        assert_eq!(status.recent[0].state, "cancelled");
        assert_eq!(status.recent[0].ok, None, "a cancelled run must not claim a verdict");
        assert!(status.recent[0].writes_emitted > 0);

        let writes_at_cancel = io.writes().len();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(
            io.writes().len(),
            writes_at_cancel,
            "a duty frame was written after the run ended"
        );
        for cmd in io.writes() {
            assert_eq!(cmd.switches, 0x07, "a scripted frame borrowed another switch byte");
            assert!(!command::is_all_stop(&cmd), "a scripted frame became an all-stop");
            assert!(cmd.pump_a <= 100 && cmd.pump_b <= 100 && cmd.fan <= 100);
        }
        // `stop_run` itself never wrote: the count above is the worker's.
        assert!(!io.writes().iter().any(|cmd| command::is_all_stop(cmd)));
    }

    /// `stop_run` also cancels a live verify, which has no write path to begin with.
    #[test]
    fn stop_run_cancels_a_live_verify() {
        let (state, control, io) = stubbed();
        state.store.publish(Arc::new(armed_tick()));
        let slow = VerifyTimings {
            settle_ms: 200,
            arrival_ms: 200,
            poll_ms: 5,
        };
        let reply = control
            .run_verify_with(true, slow)
            .expect("the verify command has no Err path here");
        assert_eq!(reply.accepted, true);
        wait_for_progress(&control, 2_000);
        let stop = control.stop_run().expect("stop_run has no refusal path");
        assert_eq!(stop["reason"], "cancelled");
        let status = wait_for_idle(&control, 2_000);
        assert_eq!(status.recent[0].kind, "run_verify");
        assert_eq!(status.recent[0].state, "cancelled");
        assert_eq!(status.recent[0].writes_emitted, 0);
        assert!(
            io.writes().is_empty(),
            "a read-only verify reached the write stub"
        );
    }

    /// Gate loss mid-run: a disarm, an all-stop from another seq, a stale
    /// snapshot and a failsafe owner each stop the worker before its next frame;
    /// no frame follows.
    #[test]
    fn gate_loss_aborts_a_live_bench_and_no_further_frame_is_written() {
        let (state, control, io) = stubbed();
        state.store.publish(Arc::new(armed_tick()));
        assert_eq!(
            control.run_bench(Some(benched_duty()), 30, true).unwrap().accepted,
            true
        );
        wait_for_progress(&control, 2_000);
        let mut disarmed = armed_tick();
        disarmed.authority.armed = false;
        state.store.publish(Arc::new(disarmed));
        let status = wait_for_idle(&control, 2_000);
        assert_eq!(status.recent[0].state, "aborted");
        assert!(status.recent[0].detail.contains("not-armed"), "{}", status.recent[0].detail);
        let writes_at_abort = io.writes().len();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(io.writes().len(), writes_at_abort);

        // All-stop from a different seq: the operator's gesture wins immediately.
        state.store.publish(Arc::new(armed_tick()));
        assert_eq!(
            control.run_bench(Some(benched_duty()), 30, true).unwrap().accepted,
            true
        );
        wait_for_progress(&control, 2_000);
        let mut stopped = armed_tick();
        stopped.command = Some(CommandDto {
            pump_a: 0,
            pump_b: 0,
            fan: 0,
            switches: 0,
            seq: 77,
            self_test: false,
        });
        state.store.publish(Arc::new(stopped));
        let status = wait_for_idle(&control, 2_000);
        assert_eq!(status.recent[0].state, "aborted");
        assert!(
            status.recent[0].detail.contains("all-stop-observed"),
            "{}",
            status.recent[0].detail
        );
        let writes_at_stop = io.writes().len();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(io.writes().len(), writes_at_stop);

        // Lease expiry: a stale age is a lost lease, not a slower run.
        state.store.publish(Arc::new(armed_tick()));
        assert_eq!(
            control.run_bench(Some(benched_duty()), 30, true).unwrap().accepted,
            true
        );
        wait_for_progress(&control, 2_000);
        let mut stale = armed_tick();
        stale.telemetry.as_mut().unwrap().age_ms = 300;
        state.store.publish(Arc::new(stale));
        let status = wait_for_idle(&control, 2_000);
        assert_eq!(status.recent[0].state, "aborted");
        assert!(status.recent[0].detail.contains("telemetry-stale"));

        // The board falls to its own failsafe level: `owner <= 1` is a step gate
        // too, not only a start gate, so a script cannot keep driving it.
        state.store.publish(Arc::new(armed_tick()));
        assert_eq!(
            control.run_bench(Some(benched_duty()), 30, true).unwrap().accepted,
            true
        );
        wait_for_progress(&control, 2_000);
        let mut failsafe = armed_tick();
        failsafe.telemetry.as_mut().unwrap().owner = 2;
        state.store.publish(Arc::new(failsafe));
        let status = wait_for_idle(&control, 2_000);
        assert_eq!(status.recent[0].state, "aborted");
        assert!(
            status.recent[0].detail.contains("owner-fallback"),
            "{}",
            status.recent[0].detail
        );
        let writes_at_failsafe = io.writes().len();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(io.writes().len(), writes_at_failsafe);
    }

    /// A write failure after some frames is `failed`, not `completed`: the run
    /// reports how many frames it managed and stops writing.
    #[test]
    fn a_partial_write_failure_yields_an_honest_failed_terminal_state() {
        let (state, control, io) = stubbed();
        state.store.publish(Arc::new(armed_tick()));
        assert_eq!(
            control.run_bench(Some(benched_duty()), 1, true).unwrap().accepted,
            true
        );
        wait_for_progress(&control, 2_000);
        io.set_write_refusal(Some("driver gone"));
        let status = wait_for_idle(&control, 3_000);
        assert_eq!(status.recent[0].state, "failed");
        assert_eq!(status.recent[0].ok, Some(false));
        assert!(status.recent[0].writes_emitted > 0);
        assert!(status.recent[0].writes_emitted < 1_000);
        assert!(status.recent[0].progress < 100);
        assert!(status.recent[0].detail.contains("write-failed"), "{}", status.recent[0].detail);
        let writes_at_failure = io.writes().len();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(io.writes().len(), writes_at_failure);
    }

    /// A second run cannot start while one is registered; `stop_run` is the only
    /// way to free the slot early.
    #[test]
    fn a_second_run_is_refused_while_one_is_registered() {
        let (state, control, _io) = stubbed();
        state.store.publish(Arc::new(armed_tick()));
        assert_eq!(
            control.run_bench(Some(benched_duty()), 30, true).unwrap().accepted,
            true
        );
        assert_eq!(
            control.run_verify(true).unwrap().reason,
            "run-in-progress"
        );
        assert_eq!(
            control.run_bench(Some(benched_duty()), 1, true).unwrap().reason,
            "run-in-progress"
        );
        control.stop_run().expect("stop_run has no refusal path");
        wait_for_idle(&control, 2_000);
    }

    /// Source-order pin: the two service commands must not take the command turn or reach a
    /// write path. `stop_run` in particular has to answer while another command owns the gate;
    /// its only I/O touch is the lock-free stop-epoch bump (`cancel_service_renewal`), which
    /// stops heartbeat renewal of a cancelled scripted frame without writing a byte. `self_test`
    /// is a snapshot read. A future refactor that routes either through
    /// `control_io`/`apply`/`clear_latch` trips here.
    #[test]
    fn the_service_commands_stay_off_the_turn_and_the_io_handle() {
        fn body_of(name: &str) -> String {
            let source = include_str!("control.rs");
            let head = format!("pub fn {name}(");
            let start = source
                .find(&head)
                .unwrap_or_else(|| panic!("{name} disappeared from the gate"));
            let open = source[start..].find('{').expect("a body must open") + start;
            let mut depth = 0usize;
            for (offset, ch) in source[open..].char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            return source[open..open + offset + 1].to_string();
                        }
                    }
                    _ => {}
                }
            }
            panic!("{name}'s body never closed")
        }

        for name in ["self_test", "stop_run"] {
            let body = body_of(name);
            for forbidden in [
                "self.turn",
                "control_io",
                "self.io",
                ".apply(",
                "send_control",
                "all_stop",
                "clear_latch",
                "set_authority",
                "set_host_auto",
                "feed_mix",
            ] {
                assert!(
                    !body.contains(forbidden),
                    "{name} reached `{forbidden}`: {body}"
                );
            }
        }
    }
}
