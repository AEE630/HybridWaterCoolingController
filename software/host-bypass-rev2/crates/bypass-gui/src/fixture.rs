#![cfg(debug_assertions)]
//! M1 debug-only synthetic engine; since M2-1d a **control fixture**.
//!
//! The fixture is a **labelled** mock: `Engine::Mock`, a `FIXTURE-M1` port name, and values that
//! match `design/ui-drafts` (24.8 / 31.2 / 23.1 °C, 1.42 L/min, 820 mA, applied 30/30/20). It
//! emits one real 24-byte uplink frame per service step and decodes it with `bypass_core`, so the
//! DTO cannot drift away from the wire layout without a test failing.
//!
//! In a release build this module is not declared (`main.rs`) and this file's own
//! `#![cfg(debug_assertions)]` makes it inert even if it were. D3: release builds compile no mock.
//!
//! # What M2-1d adds: a control-plane model, not a second command gate
//!
//! Until M2-1d the fixture answered every control command with `NO_SERIAL_IO_REFUSAL`, so the
//! frontend's control view could not be exercised end to end. This module now exposes a
//! [`FixtureIo`] handle on the same [`ControlIo`] surface `SerialIo` implements, and the command
//! gate routes the six control commands here when the debug build selected the fixture. The
//! semantics the gate owns are **not** re-implemented:
//!
//! * [`command::to_packet`] / [`crate::command::validate`] judge every frame (reserved bits, the
//!   bit3 rule, the firmware clamp), exactly as `SerialIo::apply` runs them;
//! * [`heartbeat_authority_reason`] + [`held_reason`] are the belief gate;
//! * [`heartbeat_latch_suspends`] + [`heartbeat_plan`] are the 500 ms re-send policy;
//! * [`projected_authority`] / `authority_effect_verdict` are the verdict ladder;
//! * [`StateTracker`] + `build_note` parse the simulated `st` line through the library;
//! * [`crate::command::is_all_stop`] is the one whole-byte clearance predicate.
//!
//! What is a **model**, and is labelled as one in the payload and in `docs/M2-CONTRACT.md`:
//! the simulated board's applied duties, the switch echo, the overcurrent latch, the 1 Hz `st`
//! line, the owner byte / 2 s lease / failsafe level 20/20/10, and the heartbeat frames that the
//! board-side model records as `tx` units. No byte leaves the process — the fixture has no port,
//! no DTR and no driver. A `connect` here is a simulated board boot (legacy mock semantics): it
//! resets the simulated latch and outputs, because the fixture is for wiring and state-transition
//! tests, not for board evidence.
//!
//! The three service-mode byte ops (`dissect` / `replay` / `inject_bad_ctrl`) keep answering the
//! gate's `NO_SERIAL_IO_REFUSAL`: the fixture has no addressable byte ring, and the gate routes
//! those ops through `Control::io` (serial only).
//!
//! # The marker
//!
//! [`FIXTURE_CTRL_MARKER`] is the one string this step adds to the debug executable. It occurs
//! exactly once in a debug build and zero times in a release build; the boot debug line carries
//! it into the payload so an operator can see which engine produced the numbers.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bypass_core::{
    ControlPacket, TelemetryPacket, CTRL_FRAME_LEN, OWNER_FAILSAFE, OWNER_HOST, STATUS_ADC_OK,
    STATUS_AHT_OK, STATUS_INA_OK, STATUS_OC_LATCHED, STATUS_SW_FAN, STATUS_SW_PUMP_A,
    STATUS_SW_PUMP_B, SWITCH_FAN, SWITCH_HOST_MASK, SWITCH_PUMP_A, SWITCH_PUMP_B, TELEM_FRAME_LEN,
    WIRE_RING_CAPACITY,
};

use bypass_auto::AutoSettings;
use bypass_pipe::codec::{self, Decoded};
use bypass_pipe::frames::{Frame, Hello, Sample};
use bypass_pipe::pipe::Message;

use crate::authority::{projected_authority, AuthorityDto, FAILSAFE_APPLIED_DUTIES};
use crate::command;
use crate::control::ControlIo;
use crate::dto::{
    CommandDto, CountersDto, Engine, HostAutoDto, LinkDto, NoteDto, StateDto, TelemetryDto,
    TickDto, WireDto, WireEntryDto,
};
use crate::engine::LinkSource;
use crate::feed::PersistedFeed;
use crate::host_auto::{
    abort_sentence, fallback_sentence, wire_percent, AutoObservation, AutoVerdict, FallbackDuties, HostAuto,
    AUTO_SWITCHES,
};
use crate::serial_link::{
    build_heartbeat_dto_with_authority_and_auto, carries_selftest_bit, feed_max_power_refusal,
    heartbeat_authority_reason, heartbeat_latch_suspends, heartbeat_plan, held_reason, FeedRun,
    HeartbeatPlan, ARMED_AND_RELEASED_REFUSAL, HEARTBEAT_MS, HOST_CTRL_TIMEOUT_MS,
};
use crate::snapshot::{lock_now, wire_tag, WIRE_ENTRIES_PER_TICK};
use crate::source_state::{FetchOutcome, SourceClaim, SourceProbe, SourceState};
use crate::state::{build_note, StateTracker, DEBUG_DRAIN_PER_TICK};
use crate::wire_ops::{hex_bytes, DissectOutcome, InjectOutcome, ReplayOutcome};

/// A name no OS port enumerates, so a screenshot cannot be mistaken for a board.
pub const FIXTURE_PORT: &str = "FIXTURE-M1";

/// The one marker the control fixture adds to the debug binary (M2-1d). It must occur exactly
/// once in a debug executable and zero times in a release one; see `docs/M2-CONTRACT.md`.
pub const FIXTURE_CTRL_MARKER: &str = "FIXTURE-CTRL";

/// The marker for the synthetic **sidecar** readings the fixture projects (M2-2). Like the control
/// marker it must occur once in a debug executable and zero times in a release one. The values it
/// labels are synthetic; the engine is still `mock`, so no window can mistake them for a pipe read.
pub const FIXTURE_SOURCE_MARKER: &str = "FIXTURE-SOURCE";

// One fixed frame's worth of values. The water/air temperatures, flow, current and applied
// duties match the selected UI draft's demo fixture while the simulated board is at its boot
// state (host owned, switches 0x07, applied 30/30/20).
const T_WATER_IN: i16 = 248; // 24.8 °C
const T_WATER_OUT: i16 = 312; // 31.2 °C
const T_AMBIENT: i16 = 231; // 23.1 °C
const RPM_PUMP_A: u16 = 1800;
const RPM_PUMP_B: u16 = 1800;
const RPM_FAN: u16 = 780;
const FLOW_LPM: u16 = 142; // 1.42 L/min
const CURRENT_MA: i16 = 820;
const DEMO_PUMP_A: u8 = 30;
const DEMO_PUMP_B: u8 = 30;
const DEMO_FAN: u8 = 20;
const DEMO_SWITCHES: u8 = 0x07;
const FAILSAFE_SWITCHES: u8 = 0x07;
const STATE_LINE_PERIOD_MS: u64 = 1000;

/// The state line the firmware prints at 1 Hz, rebuilt here from the model's own numbers and
/// then fed through the library's parser by [`StateTracker`] — the fixture never parses its own
/// line and never formats a second grammar.
fn state_line(board: &Board) -> String {
    let owner = match board.owner {
        OWNER_HOST => "host",
        OWNER_FAILSAFE => "fs",
        _ => "idle",
    };
    format!(
        "st own={owner} ocp={} arm=1 pa={} pb={} fn={} sw={} cur={}",
        u8::from(board.latched),
        board.applied.0,
        board.applied.1,
        board.applied.2,
        board.switches,
        board.current_ma()
    )
}

/// The one boot/debug line that carries [`FIXTURE_CTRL_MARKER`]. It says, in the payload, that
/// every number below it comes from a model rather than a port.
fn boot_line() -> String {
    format!(
        "{FIXTURE_CTRL_MARKER} debug control fixture: synthetic board, no serial port; \
         readback/heartbeat/lease are models"
    )
}

/// The debug line that labels the synthetic sidecar reading. It sits beside the control marker so the
/// payload itself says, in words, that `source: live` on this engine came from a fixture and not
/// from `\\.\pipe\hwcc-bypass-src-1`.
fn source_boot_line() -> String {
    format!(
        "{FIXTURE_SOURCE_MARKER} debug sidecar fixture: source.status=live, power_w=42 W and the \
         handshake triple are synthetic; no pipe, no sidecar process, no exit code"
    )
}

/// The simulated board's executor state. These are the values the model *claims*; none of them is
/// a measurement. `applied` is what uplink bytes 20/21/22 carry, `switches` is the masked echo
/// that lights status bits 3..5, and `owner` is byte 19.
#[derive(Debug, Clone, Copy)]
struct Board {
    applied: (u8, u8, u8),
    switches: u8,
    latched: bool,
    /// `OWNER_HOST` or `OWNER_FAILSAFE`. The model never emits `OWNER_IDLE` on a delivered frame:
    /// that byte is a phantom on this firmware (the boot alias writes host before the first frame).
    owner: u8,
    /// The board's control-lease stamp (`s_last_ctrl_ms`): renewed by every legal frame, including
    /// one the latch refuses. `None` = no legal frame has arrived since this simulated boot.
    last_ctrl_at: Option<Instant>,
}

impl Board {
    fn boot() -> Self {
        Self {
            applied: (DEMO_PUMP_A, DEMO_PUMP_B, DEMO_FAN),
            switches: DEMO_SWITCHES,
            latched: false,
            owner: OWNER_HOST,
            last_ctrl_at: None,
        }
    }

    fn any_output(&self) -> bool {
        !self.latched && (self.switches & SWITCH_HOST_MASK) != 0
    }

    fn current_ma(&self) -> i16 {
        if self.any_output() {
            CURRENT_MA
        } else {
            0
        }
    }

    /// Build this model's uplink frame. The applied duties, switch echo, latch bit and owner are
    /// the model's own state; the temperatures and flow constants are the demo reading. The frame
    /// is encoded by the library and decoded again by the engine, so the DTO cannot drift.
    fn packet(&self) -> TelemetryPacket {
        let sw = self.switches;
        let lit = !self.latched;
        let mut status = STATUS_AHT_OK | STATUS_INA_OK | STATUS_ADC_OK;
        if sw & SWITCH_PUMP_A != 0 {
            status |= STATUS_SW_PUMP_A;
        }
        if sw & SWITCH_PUMP_B != 0 {
            status |= STATUS_SW_PUMP_B;
        }
        if sw & SWITCH_FAN != 0 {
            status |= STATUS_SW_FAN;
        }
        if self.latched {
            status |= STATUS_OC_LATCHED;
        }
        TelemetryPacket {
            t_water_in: T_WATER_IN,
            t_water_out: T_WATER_OUT,
            t_ambient: T_AMBIENT,
            rpm_pump_a: if lit && sw & SWITCH_PUMP_A != 0 { RPM_PUMP_A } else { 0 },
            rpm_pump_b: if lit && sw & SWITCH_PUMP_B != 0 { RPM_PUMP_B } else { 0 },
            rpm_fan: if lit && sw & SWITCH_FAN != 0 { RPM_FAN } else { 0 },
            flow_lpm: if self.any_output() { FLOW_LPM } else { 0 },
            current_ma: self.current_ma(),
            status_flags: status,
            owner: self.owner,
            applied_pump_a_duty: self.applied.0,
            applied_pump_b_duty: self.applied.1,
            applied_fan_duty: self.applied.2,
        }
    }
}

/// Which path wrote [`FixtureSession::error`] (FF-01). The serial engine keeps the same
/// distinction in `SessionError::class`: a successful write settles the driver/apply failure it
/// proves passed, but never an abort sentence another path earned.
#[derive(Debug, Clone, Copy, PartialEq)]
enum FixtureErrorClass {
    Apply,
    Auto,
}

/// One fixture session. The session fields mirror `SerialIo`'s `Session` where the command gate
/// and the verdict consume them; the board fields are the model described in the module header.
struct FixtureSession {
    open: bool,
    port: String,
    baud: u32,
    error: Option<String>,
    /// The path that wrote `error`; `None` exactly when `error` is `None`.
    error_class: Option<FixtureErrorClass>,
    started_at: Instant,
    /// Frames this simulated host has received; also the readback watermark's domain.
    frame_index: u64,
    last_command: Option<CommandDto>,
    /// The stop epoch a scripted frame was written in; `None` for an operator/auto frame. A
    /// heartbeat may only renew the frame while the epoch still matches (R-A2).
    scripted_epoch: Option<u64>,
    manual_override: bool,
    /// The engine stop epoch the last service step observed, so the projection and the pump
    /// agree about a cancelled scripted candidate.
    stop_epoch_seen: u64,
    /// The readback watermark for the command under evaluation, preserved across heartbeats.
    command_frame_index: Option<u64>,
    state: StateTracker,
    last_seq: Option<u8>,
    hb_sent: u64,
    hb_last_valid_tx: Option<Instant>,
    hb_last_tx_attempt: Option<Instant>,
    authority_armed: bool,
    authority_released: bool,
    authority_change_at: Option<Instant>,
    /// M4-S4: the same host auto state machine the serial session runs. The fixture's board
    /// model supplies the observation and applies the frames; no byte leaves the process.
    auto: HostAuto,
    board: Board,
    wire_n: u64,
    wire_total: u64,
    wire_missed: u64,
    wire_units_none: u64,
    pending_wire: Vec<WireEntryDto>,
    pending_debug: VecDeque<String>,
    tx_frames: u64,
    tx_bytes: u64,
    rx_bytes: u64,
    last_st_at: Option<Instant>,
}

/// The snapshot the tick projects. Mirrors `SerialProjection` field for field so the payload
/// shape is decided by `TickDto`, not by which engine is running.
#[derive(Clone)]
struct FixtureProjection {
    link: LinkDto,
    telemetry: Option<TelemetryDto>,
    state: Option<StateDto>,
    counters: CountersDto,
    debug: Vec<String>,
    command: Option<CommandDto>,
    wire: WireDto,
    note: NoteDto,
    authority: AuthorityDto,
}

impl FixtureSession {
    fn booted(now: Instant) -> Self {
        Self {
            open: true,
            port: FIXTURE_PORT.to_string(),
            baud: 115_200,
            error: None,
            error_class: None,
            started_at: now,
            frame_index: 0,
            last_command: None,
            scripted_epoch: None,
            manual_override: false,
            stop_epoch_seen: 0,
            command_frame_index: None,
            state: StateTracker::new(),
            last_seq: None,
            hb_sent: 0,
            hb_last_valid_tx: None,
            hb_last_tx_attempt: None,
            authority_armed: false,
            authority_released: false,
            authority_change_at: None,
            auto: HostAuto::new(),
            board: Board::boot(),
            wire_n: 0,
            wire_total: 0,
            wire_missed: 0,
            wire_units_none: 0,
            pending_wire: Vec::new(),
            pending_debug: VecDeque::new(),
            tx_frames: 0,
            tx_bytes: 0,
            rx_bytes: 0,
            last_st_at: None,
        }
    }

    /// A `connect` is a simulated board boot: the session counters and the latch restart, the wire
    /// ring is re-opened, and the demo outputs come back. The operator's belief and feed
    /// parameters survive — a boot is not a re-authorisation (same rule as `SerialIo::connect`).
    fn boot(&mut self, baud: u32, now: Instant) {
        self.open = true;
        self.port = FIXTURE_PORT.to_string();
        self.baud = baud;
        self.clear_error();
        self.started_at = now;
        self.frame_index = 0;
        self.last_command = None;
        self.scripted_epoch = None;
        self.manual_override = false;
        self.stop_epoch_seen = 0;
        self.command_frame_index = None;
        self.state.reset();
        self.board = Board::boot();
        self.reset_session_wire();
        self.auto.halt("session_boundary");
        self.pending_debug.clear();
        self.queue_debug(boot_line());
        self.queue_debug(source_boot_line());
    }

    /// Per-session wire/seq/clock state, exactly the set `SerialIo`'s `reset_wire` clears.
    /// Beliefs and feed parameters are deliberately absent.
    fn reset_session_wire(&mut self) {
        self.last_seq = None;
        self.hb_sent = 0;
        self.hb_last_valid_tx = None;
        self.hb_last_tx_attempt = None;
        self.wire_n = 0;
        self.wire_total = 0;
        self.wire_missed = 0;
        self.wire_units_none = 0;
        self.pending_wire.clear();
        self.tx_frames = 0;
        self.tx_bytes = 0;
        self.rx_bytes = 0;
        self.last_st_at = None;
    }

    fn take_next_seq(&mut self) -> u8 {
        let next = self.last_seq.map_or(0, |seq| seq.wrapping_add(1));
        self.last_seq = Some(next);
        next
    }

    fn authority_hold(&self) -> Option<&'static str> {
        heartbeat_authority_reason(self.authority_armed, self.authority_released)
    }

    /// Store the session error together with the path that earned it, so the two can never
    /// disagree (`error_class` is `Some` exactly when `error` is).
    fn set_error(&mut self, class: FixtureErrorClass, text: impl Into<String>) {
        self.error = Some(text.into());
        self.error_class = Some(class);
    }

    fn clear_error(&mut self) {
        self.error = None;
        self.error_class = None;
    }

    /// A write that reached the model settles the apply rejection it replaced — and only that
    /// class. This mirrors `SerialIo`'s `clear_error_after_success`: an abort sentence another
    /// path earned stays visible, while a stale "link is not open"/authority refusal does not.
    fn settle_error_after_write(&mut self) {
        if self.error_class == Some(FixtureErrorClass::Apply) {
            self.clear_error();
        }
    }

    fn queue_debug(&mut self, line: impl Into<String>) {
        if self.pending_debug.len() < DEBUG_DRAIN_PER_TICK {
            self.pending_debug.push_back(line.into());
        }
    }

    fn push_wire(&mut self, now: Instant, dir: &'static str, bytes: &[u8]) {
        self.wire_n += 1;
        self.wire_total += 1;
        let tag = wire_tag(bytes);
        if tag == "none" {
            self.wire_units_none += 1;
        }
        self.pending_wire.push(WireEntryDto {
            n: self.wire_n,
            t: now.saturating_duration_since(self.started_at).as_millis() as u64,
            dir,
            tag,
            len: bytes.len(),
            hex: hex_bytes(bytes),
        });
    }

    /// Record one received uplink frame and return the packet **decoded back out of its bytes**.
    /// The round trip is the same property the M1 fixture had: the model can only publish what
    /// the library's decoder reads, so a wire-layout change fails a test instead of drifting the
    /// DTO silently.
    fn next_rx(&mut self, now: Instant) -> TelemetryPacket {
        self.frame_index += 1;
        let frame = self.board.packet().encode();
        self.rx_bytes += TELEM_FRAME_LEN as u64;
        self.push_wire(now, "rx", &frame);
        TelemetryPacket::decode(&frame).expect("the fixture frame must decode")
    }

    /// The board's half of the lease: a legal frame renews it even while the latch refuses to
    /// drive; a latched board freezes the owner, and an expired lease with a live port puts the
    /// model on its own failsafe level (20/20/10 + switches 0x07), the firmware's shared fallback.
    fn board_update(&mut self, now: Instant) {
        if !self.open || self.board.latched {
            return;
        }
        let Some(stamp) = self.board.last_ctrl_at else {
            // No legal frame since this simulated boot. The model keeps host ownership rather than
            // fabricating an `idle` byte the firmware never delivers; the demo frame stays visible.
            return;
        };
        let age = now.saturating_duration_since(stamp).as_millis() as u64;
        if age > HOST_CTRL_TIMEOUT_MS && self.board.owner != OWNER_FAILSAFE {
            self.board.owner = OWNER_FAILSAFE;
            self.board.applied = FAILSAFE_APPLIED_DUTIES;
            self.board.switches = FAILSAFE_SWITCHES;
            self.queue_debug("FAILSAFE (model): control lease expired");
        }
    }

    fn emit_state_line(&mut self, now: Instant) {
        if self
            .last_st_at
            .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(STATE_LINE_PERIOD_MS))
        {
            return;
        }
        let line = state_line(&self.board);
        self.state.ingest_at(&line, now);
        self.last_st_at = Some(now);
    }

    fn heartbeat_cadence_due(&self, now: Instant) -> bool {
        self.hb_last_tx_attempt
            .map_or(true, |at| now.saturating_duration_since(at) >= Duration::from_millis(HEARTBEAT_MS))
    }

    /// The fixture's auto observation: the model is always "fresh" (age 0) and its board
    /// packet carries the same validity/latch/owner/applied facts a real 24 B frame does.
    fn auto_observation(&self) -> AutoObservation {
        AutoObservation::from_packet(&self.board.packet(), self.frame_index, 0)
    }

    fn auto_command(&mut self, duties: bypass_auto::Duties) -> CommandDto {
        CommandDto {
            pump_a: wire_percent(duties.pump_a_x100),
            pump_b: wire_percent(duties.pump_b_x100),
            fan: wire_percent(duties.fan_x100),
            switches: AUTO_SWITCHES,
            seq: self.take_next_seq(),
            self_test: false,
        }
    }

    /// M4-S4 on the model: one auto step before the heartbeat, so a stop sets the hold before
    /// the 500 ms pump can re-send the last auto frame. The model's write always succeeds;
    /// the same shared state machine and the same verdicts decide the frames.
    fn pump_auto(&mut self, now: Instant, feed: Option<command::FeedMix>) {
        if !self.auto.is_running() {
            return;
        }
        if self.authority_hold().is_some() {
            self.auto.halt("authority_lost");
            self.set_error(FixtureErrorClass::Auto, abort_sentence("authority_lost"));
            return;
        }
        let observation = self.auto_observation();
        self.auto.set_override(self.manual_override);
        match self.auto.step(now, Some(&observation), feed) {
            AutoVerdict::Idle => {}
            AutoVerdict::Write(duties) => {
                let cmd = self.auto_command(duties);
                if let Ok(packet) = command::to_packet(&cmd) {
                    self.write_control_frame(&cmd, &packet, now, None, Some(self.frame_index));
                    // Auto is the lease renewer while it runs; the 500 ms pump must not also
                    // fire on top of the 50 ms auto traffic.
                    self.hb_last_valid_tx = Some(now);
                    self.hb_last_tx_attempt = Some(now);
                    self.auto.note_write(Some(self.frame_index));
                } else {
                    self.auto.abort("write_failed");
                    self.set_error(FixtureErrorClass::Auto, abort_sentence("write_failed"));
                }
            }
            AutoVerdict::Safe(reason) => {
                let text = self.write_auto_fallback(now, reason);
                self.auto.abort(reason);
                self.set_error(FixtureErrorClass::Auto, text);
            }
            AutoVerdict::Hold(reason) => {
                self.auto.abort(reason);
                self.set_error(FixtureErrorClass::Auto, abort_sentence(reason));
            }
        }
    }

    /// The fixture's `set_host_auto`. Same gates and reply shape as the serial engine; the
    /// model's readback is the board packet it just produced.
    fn set_host_auto(
        &mut self,
        active: Option<bool>,
        settings: Option<AutoSettings>,
        now: Instant,
    ) -> Result<HostAutoDto, String> {
        if let Some(settings) = settings {
            self.auto.set_settings(&settings);
        }
        let Some(active) = active else {
            return Ok(self.auto.state());
        };
        if active {
            if self.auto.is_running() {
                return Ok(self.auto.state());
            }
            let observation = self.auto_observation();
            self.auto.set_override(self.manual_override);
            self.auto.start(
                now,
                self.open,
                self.authority_armed,
                self.authority_released,
                Some(&observation),
            )?;
            // The operator explicitly restarted; a previous abort sentence is no longer the
            // current state. Only the Auto class is settled — no byte was written here.
            if self.error_class == Some(FixtureErrorClass::Auto) {
                self.clear_error();
            }
            return Ok(self.auto.state());
        }

        if self.auto.is_running() {
            let text = if self.authority_hold().is_none() {
                self.write_auto_fallback(now, "operator_stop")
            } else {
                abort_sentence("operator_stop")
            };
            self.auto.stop_and_hold("operator_stop");
            self.set_error(FixtureErrorClass::Auto, text);
        }
        Ok(self.auto.state())
    }

    fn write_auto_fallback(&mut self, now: Instant, reason: &str) -> String {
        let fallback = self.auto.fallback;
        let cmd = self.auto_command(fallback.duties());
        match command::to_packet(&cmd) {
            Ok(packet) => {
                self.write_control_frame(&cmd, &packet, now, None, Some(self.frame_index));
                self.hb_last_valid_tx = Some(now);
                self.hb_last_tx_attempt = Some(now);
                fallback_sentence(reason, fallback, None)
            }
            Err(error) => fallback_sentence(reason, fallback, Some(&error)),
        }
    }

    /// The model's heartbeat pump: the same [`heartbeat_plan`] the serial engine runs, fed this
    /// session's last command, the shape-scoped latch suspension and the seq tally. A frame the
    /// plan sends goes through the model's one write site (so the board reaction is the same one
    /// an `apply` causes) and renews the simulated lease. No byte leaves the process.
    fn pump_heartbeat(&mut self, now: Instant, stop_epoch: u64) {
        let Some(last) = self.last_command else {
            return;
        };
        // M4-S4: a stopped auto run must not be re-sent by the 500 ms pump.
        if self.auto.hb_suspended() {
            return;
        }
        if self.authority_hold().is_some() {
            return;
        }
        // R-A2: a scripted frame is renewable only inside the stop epoch it was written in.
        if self.scripted_epoch.is_some_and(|epoch| epoch != stop_epoch) {
            return;
        }
        if self.hb_last_valid_tx.is_none() {
            // Mirrors the serial pump's defensive re-arm: a command with no lease stamp cannot make
            // every service step a retry.
            self.hb_last_valid_tx = Some(now);
            self.hb_last_tx_attempt = Some(now);
            return;
        }
        if !self.heartbeat_cadence_due(now) {
            return;
        }
        let suspends = heartbeat_latch_suspends(Some(self.board.latched), Some(&last));
        let next_seq = self.last_seq.map_or(0, |seq| seq.wrapping_add(1));
        let frame = match heartbeat_plan(Some(last), suspends, next_seq) {
            HeartbeatPlan::Send(frame) => frame,
            HeartbeatPlan::NotCommanded
            | HeartbeatPlan::Latched
            | HeartbeatPlan::Suspended
            | HeartbeatPlan::Refused(_) => return,
        };
        let packet = match command::to_packet(&frame) {
            Ok(packet) => packet,
            Err(_) => return,
        };
        // The model write always succeeds (there is no driver to fail); it still runs the shared
        // encode gate a second time, exactly like `SerialIo::pump_heartbeat`.
        self.write_control_frame(
            &frame,
            &packet,
            now,
            self.scripted_epoch,
            self.command_frame_index,
        );
        self.hb_last_tx_attempt = Some(now);
        self.hb_last_valid_tx = Some(now);
        self.hb_sent += 1;
    }

    /// The model's **one** write site. It records the tx unit and lets the simulated board react:
    /// bit3 trips, the whole-byte all-stop clears, a non-all-stop frame under the latch is refused
    /// without moving the outputs, everything else lands. The lease stamp is above the latch test,
    /// because firmware stamps it there: a refused frame still proves a live host.
    ///
    /// Every *gate* lives in the callers — [`FixtureIo::apply`] and [`FixtureSession::pump_heartbeat`]
    /// — and both have already run [`command::to_packet`]; this function cannot refuse. Callers
    /// pass the new command's watermark or the watermark kept by a sequence-only renewal.
    fn write_control_frame(
        &mut self,
        cmd: &CommandDto,
        packet: &ControlPacket,
        now: Instant,
        scripted_epoch: Option<u64>,
        readback_watermark: Option<u64>,
    ) {
        let frame = packet.encode();
        self.push_wire(now, "tx", &frame);
        self.tx_frames += 1;
        self.tx_bytes += CTRL_FRAME_LEN as u64;

        if carries_selftest_bit(cmd) {
            if !self.board.latched {
                self.board.latched = true;
                self.board.applied = (0, 0, 0);
                self.board.switches = 0;
                self.queue_debug("OC latch set by the model's self-test injection");
            }
        } else if command::is_all_stop(cmd) {
            if self.board.latched {
                self.queue_debug("OC latch cleared by all-stop (model)");
            }
            self.board.latched = false;
            self.board.applied = (0, 0, 0);
            self.board.switches = 0;
            self.board.owner = OWNER_HOST;
        } else if self.board.latched {
            // The frame left this host; the board's latch refuses to drive it. Applied duties and
            // the switch echo stay at the trip's 0/0/0 and the owner stays frozen.
            self.queue_debug(format!(
                "OC latch ACTIVE: frame rejected sw=0x{:02X} (model)",
                cmd.switches
            ));
        } else {
            // `ControlPacket::new` already clamped the duties to 0..=100, so the model applies the
            // same bytes the wire carries.
            self.board.applied = (packet.pump_a_duty, packet.pump_b_duty, packet.fan_duty);
            self.board.switches = cmd.switches & SWITCH_HOST_MASK;
            self.board.owner = OWNER_HOST;
        }

        // Firmware's `s_last_ctrl_ms = now` sits above the latch refusal, so even a frame the guard
        // throws away renews the lease. It is the board's clock, not the host's 500 ms cadence.
        self.board.last_ctrl_at = Some(now);
        // The echo is the frame the wire carried, not the request as typed: `ControlPacket::new`
        // clamps duties to 0..=100, so a request for 150 left this host as 100. Storing `*cmd`
        // would make the panel's readback baseline the unclamped request while the tx unit beside
        // it shows 100. Deriving the echo from the encoded packet is the same bridge the recording
        // path uses, so the two engines answer this question the same way.
        self.last_command = Some(command::from_decoded(packet));
        self.scripted_epoch = scripted_epoch;
        self.command_frame_index = readback_watermark;
        self.last_seq = Some(cmd.seq);
    }

    fn project(&mut self, now: Instant, packet: Option<TelemetryPacket>) -> FixtureProjection {
        let telemetry = packet.map(|packet| telemetry_from(&packet, self.frame_index));
        let link_open = self.open;
        let latched = telemetry.as_ref().map(|frame| frame.oc_latched);
        let (state, rx_state_lines, state_line_fragments) = self.state.snapshot_at(now);
        // The projection and the pump agree: a scripted candidate whose epoch was cancelled is
        // not named as a running heartbeat. An auto-suspended echo stays visible so the
        // `auto_aborted` word can explain the hold.
        let scripted_ok = self
            .scripted_epoch
            .map_or(true, |epoch| epoch == self.stop_epoch_seen);
        let heartbeat_command = if self.auto.hb_suspended() || scripted_ok {
            self.last_command
        } else {
            None
        };
        let heartbeat = build_heartbeat_dto_with_authority_and_auto(
            link_open,
            heartbeat_command,
            heartbeat_latch_suspends(latched, heartbeat_command.as_ref()),
            self.hb_sent,
            self.hb_last_valid_tx
                .map(|at| now.saturating_duration_since(at).as_millis() as u64),
            self.authority_armed,
            self.authority_released,
            self.auto.hb_suspended(),
        );
        let authority = projected_authority(
            self.authority_armed,
            self.authority_released,
            self.authority_change_at,
            telemetry.as_ref(),
            state.as_ref(),
            self.last_command,
            self.command_frame_index,
        );

        let mut debug = Vec::new();
        if link_open {
            while debug.len() < DEBUG_DRAIN_PER_TICK {
                match self.pending_debug.pop_front() {
                    Some(line) => debug.push(line),
                    None => break,
                }
            }
        }
        let mut entries = Vec::new();
        if link_open {
            while entries.len() < WIRE_ENTRIES_PER_TICK {
                match self.pending_wire.first() {
                    Some(_) => {
                        entries.push(self.pending_wire.remove(0));
                    }
                    None => break,
                }
            }
            self.wire_missed += self.pending_wire.len() as u64;
            self.pending_wire.clear();
        }

        let counters = CountersDto {
            tx_frames: if link_open { self.tx_frames } else { 0 },
            rx_frames: if link_open { self.frame_index } else { 0 },
            rx_bytes: if link_open { self.rx_bytes } else { 0 },
            tx_bytes: if link_open { self.tx_bytes } else { 0 },
            rx_state_lines,
            state_line_fragments,
            wire_units_none: self.wire_units_none,
            ..CountersDto::default()
        };
        let wire = WireDto {
            capacity: WIRE_RING_CAPACITY,
            total: if link_open { self.wire_total } else { 0 },
            missed: self.wire_missed,
            entries,
        };
        let note = build_note(packet.as_ref(), &self.state);
        FixtureProjection {
            link: LinkDto {
                open: link_open,
                port: self.port.clone(),
                baud: self.baud,
                alive: link_open,
                stale: false,
                error: self.error.clone(),
                heartbeat,
            },
            telemetry,
            state,
            counters,
            debug,
            command: if link_open { self.last_command } else { None },
            wire,
            note,
            authority,
        }
    }
}

/// The fixture's control and I/O handle. `Control` caches it from the engine on debug builds and
/// routes the six control commands here; `AppState::service_io` advances the model once per tick.
pub struct FixtureIo {
    source_state: Arc<SourceState>,
    session: Mutex<FixtureSession>,
    /// The same feed run the serial engine holds, on the fixture's stated beat. Its own mutex
    /// keeps `tick` off the session lock, exactly like the shipping engine.
    feed: Mutex<FeedRun>,
    projection: Mutex<FixtureProjection>,
    /// The shipping engine's stop epoch, modelled: `stop_run`/operator all-stop advance it and a
    /// scripted frame written in an older epoch is neither written nor renewed (R-A1/R-A2).
    stop_epoch: AtomicU64,
}

impl FixtureIo {
    #[cfg(test)]
    fn new() -> Arc<Self> {
        Self::with_persisted_feed(SourceState::new(), PersistedFeed::default())
    }

    /// The debug shell's handle: same D5 seed and persistence ownership as the serial engine,
    /// still on the fixture's stated beat. A direct `new` stays memory-only.
    fn with_persisted_feed(source_state: Arc<SourceState>, persisted: PersistedFeed) -> Arc<Self> {
        let now = Instant::now();
        let mut session = FixtureSession::booted(now);
        session.queue_debug(boot_line());
        session.queue_debug(source_boot_line());
        let packet = session.next_rx(now);
        let projection = session.project(now, Some(packet));
        Arc::new(Self {
            source_state,
            session: Mutex::new(session),
            // A simulator states its host tick the way it states its board clock; this is the
            // only place in the crate that states a dt instead of measuring one.
            feed: Mutex::new(FeedRun::stated_with(
                bypass_feed::constants::NOMINAL_DT_S,
                persisted,
            )),
            projection: Mutex::new(projection),
            stop_epoch: AtomicU64::new(0),
        })
    }

    /// One tick's model step, called by `AppState::service_io` before `sample` and therefore
    /// outside the engine lock. It emits a heartbeat when due, updates the simulated lease, prints
    /// the 1 Hz state line, records one received frame and publishes the projection. Nothing here
    /// touches a driver; the whole function is the model.
    pub fn service(&self) {
        let live_mix = self.feed_mix();
        let now = Instant::now();
        let stop_epoch = self.stop_epoch.load(Ordering::SeqCst);
        let mut session = lock_now(&self.session);
        session.stop_epoch_seen = stop_epoch;
        if session.open {
            let auto_mix = live_mix.filter(|_| self.source_state.feed_input_w().is_some());
            session.pump_auto(now, auto_mix);
            session.pump_heartbeat(now, stop_epoch);
            session.board_update(now);
            session.emit_state_line(now);
            let packet = session.next_rx(now);
            let projection = session.project(now, Some(packet));
            drop(session);
            *lock_now(&self.projection) = projection;
        } else {
            let projection = session.project(now, None);
            drop(session);
            *lock_now(&self.projection) = projection;
        }
    }

    /// Simulate opening the board. No port is opened and the requested name is not echoed as a
    /// port (the link stays labelled `FIXTURE-M1`); the control gate has already refused a blank
    /// name. A connect is a simulated boot, so the latch and outputs restart.
    pub fn connect(&self, _port: &str, baud: u32) -> Result<(), String> {
        let now = Instant::now();
        let mut session = lock_now(&self.session);
        session.boot(baud, now);
        let projection = session.project(now, None);
        drop(session);
        *lock_now(&self.projection) = projection;
        Ok(())
    }

    /// Close the simulated link. Session counters, the ring and both heartbeat clocks go; the
    /// operator's belief and feed parameters stay (same rule as `SerialIo::disconnect`).
    pub fn disconnect(&self) {
        let now = Instant::now();
        let mut session = lock_now(&self.session);
        session.open = false;
        session.manual_override = false;
        session.clear_error();
        session.last_command = None;
        session.scripted_epoch = None;
        session.command_frame_index = None;
        session.state.reset();
        session.reset_session_wire();
        session.auto.halt("disconnect");
        session.pending_debug.clear();
        let projection = session.project(now, None);
        drop(session);
        *lock_now(&self.projection) = projection;
    }

    /// Write one frame into the model, through the same gate order `SerialIo::apply` uses:
    /// encode/validate, handle, belief, then the one write site.
    pub fn apply(&self, cmd: &CommandDto) -> Result<(), String> {
        self.apply_with(cmd, true, None)
    }

    /// M4-S7's scripted writer: same model write, but a running host auto makes
    /// the frame a refusal instead of a silent takeover. The epoch is checked under the session
    /// lock, exactly like the shipping engine (R-A1), and ties the model's heartbeat to the run.
    pub(crate) fn apply_scripted(&self, cmd: &CommandDto, stop_epoch: u64) -> Result<(), String> {
        self.apply_with(cmd, false, Some(stop_epoch))
    }

    fn apply_with(
        &self,
        cmd: &CommandDto,
        operator: bool,
        scripted_epoch: Option<u64>,
    ) -> Result<(), String> {
        let packet: ControlPacket = match command::to_packet(cmd) {
            Ok(packet) => packet,
            Err(reason) => {
                lock_now(&self.session).set_error(FixtureErrorClass::Apply, reason.clone());
                return Err(reason);
            }
        };
        let now = Instant::now();
        let mut session = lock_now(&self.session);
        // M4-S4: a manual apply is an operator takeover and stops auto before the frame is
        // judged; an all-stop arrives here too and therefore always outranks auto. A scripted
        // run must abort instead of halting auto, so it refuses while auto is running.
        if operator {
            if session.auto.is_running() {
                session.auto.halt("manual_apply");
            }
        } else if session.auto.is_running() {
            let reason = crate::quality_run::REASON_AUTO_ACTIVE.to_string();
            session.set_error(FixtureErrorClass::Apply, reason.clone());
            return Err(reason);
        }
        if operator && command::is_all_stop(cmd) {
            self.stop_epoch.fetch_add(1, Ordering::SeqCst);
        }
        if let Some(epoch) = scripted_epoch {
            if session.manual_override {
                return Err("manual-override-active".into());
            }
            if self.stop_epoch.load(Ordering::SeqCst) != epoch {
                let reason = crate::serial_link::SCRIPTED_STOP_REFUSAL.to_string();
                session.set_error(FixtureErrorClass::Apply, reason.clone());
                return Err(reason);
            }
        }
        if !session.open {
            let message = "link is not open".to_string();
            session.set_error(FixtureErrorClass::Apply, message.clone());
            return Err(message);
        }
        if let Some(hold) = session.authority_hold() {
            let reason = held_reason(hold);
            session.set_error(FixtureErrorClass::Apply, reason.clone());
            return Err(reason);
        }
        let watermark = Some(session.frame_index);
        session.write_control_frame(cmd, &packet, now, scripted_epoch, watermark);
        session.hb_last_valid_tx = Some(now);
        session.hb_last_tx_attempt = Some(now);
        session.auto.release_hold();
        // FF-01: the frame landed, so the apply refusal it replaced is no longer the session's
        // state. Same rule as `SerialIo::apply`'s success arm — and only the Apply class.
        session.settle_error_after_write();
        Ok(())
    }

    /// M4-S7's read of the simulated auto loop, under the same session lock the
    /// writer uses.
    pub(crate) fn host_auto_active(&self) -> Option<bool> {
        Some(lock_now(&self.session).auto.is_running())
    }

    pub(crate) fn stop_epoch(&self) -> u64 {
        self.stop_epoch.load(Ordering::SeqCst)
    }

    /// `stop_run`'s lock-free cancellation of scripted renewal (R-A2), modelled on the fixture.
    pub(crate) fn cancel_service_renewal(&self) {
        self.stop_epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// Store the belief and refresh the projection immediately, exactly like `SerialIo`'s setter.
    pub fn set_authority(&self, armed: bool, released: bool) -> Result<(), String> {
        if armed && released {
            return Err(ARMED_AND_RELEASED_REFUSAL.to_string());
        }
        let mut session = lock_now(&self.session);
        if armed != session.authority_armed || released != session.authority_released {
            session.authority_change_at = Some(Instant::now());
        }
        session.authority_armed = armed;
        session.authority_released = released;
        if heartbeat_authority_reason(armed, released).is_some() {
            session.manual_override = false;
            session.auto.halt("disarm");
        }
        let mut projection = lock_now(&self.projection);
        projection.authority = projected_authority(
            armed,
            released,
            session.authority_change_at,
            projection.telemetry.as_ref(),
            projection.state.as_ref(),
            session.last_command,
            session.command_frame_index,
        );
        Ok(())
    }

    /// Store the two feed parameters verbatim. No byte is written; the next tick steps the same
    /// ladder the serial engine uses and projects `feedforward` from it. The denominator rule is
    /// the shipping one (finite and > 0; `None` is a stated absence), so the two engines cannot
    /// disagree about a value the normalization would have to divide by. D5's save runs before the
    /// in-memory pair moves and outside the feed mutex, exactly like the serial engine's.
    pub fn set_feedforward(&self, active: bool, max_power_w: Option<f32>) -> Result<(), String> {
        if let Some(refusal) = feed_max_power_refusal(max_power_w) {
            return Err(refusal);
        }
        let persistence = lock_now(&self.feed).persistence();
        if let Some(storage) = persistence {
            storage.save(max_power_w)?;
        }
        lock_now(&self.feed).store(active, max_power_w);
        Ok(())
    }

    /// M4-S4: the fixture's host-auto switch. Same gates and reply as the serial session;
    /// the model's board packet is the observation and `write_control_frame` is the write.
    #[cfg(test)]
    pub fn set_host_auto(&self, active: bool) -> Result<HostAutoDto, String> {
        self.set_host_auto_with_settings(Some(active), None)
    }

    /// The gate's form, with the calibration it persisted; the model reconfigures the same
    /// controller a real session holds.
    pub(crate) fn set_host_auto_with_settings(
        &self,
        active: Option<bool>,
        settings: Option<AutoSettings>,
    ) -> Result<HostAutoDto, String> {
        let now = Instant::now();
        let mut session = lock_now(&self.session);
        let state = session.set_host_auto(active, settings, now)?;
        let packet = session.board.packet();
        let projection = session.project(now, Some(packet));
        drop(session);
        *lock_now(&self.projection) = projection;
        Ok(state)
    }

    /// The model's latch as the newest projection reports it. Same three-valued answer as the
    /// serial engine's: `None` before the first frame, then the model's own `Some(bool)`.
    pub fn latch_observed(&self) -> Option<bool> {
        lock_now(&self.projection)
            .telemetry
            .as_ref()
            .map(|telemetry| telemetry.oc_latched)
    }

    /// Test-only: the two feed parameters as the one feed run holds them, so the gate's storage
    /// path can be pinned against the same host state `tick` steps.
    #[cfg(test)]
    pub(crate) fn feed_parameters(&self) -> (bool, Option<f32>) {
        lock_now(&self.feed).parameters()
    }
}

/// The gate reaches the fixture through this trait. The three byte ops are present only because
/// the trait is shared with `SerialIo`; the gate never routes them here (no byte ring exists), so
/// their `Unsupported` answers are unreachable on the command path.
impl ControlIo for FixtureIo {
    fn connect(&self, port: &str, baud: u32) -> Result<(), String> {
        FixtureIo::connect(self, port, baud)
    }

    fn disconnect(&self) {
        FixtureIo::disconnect(self)
    }

    fn apply(&self, cmd: &CommandDto) -> Result<(), String> {
        FixtureIo::apply(self, cmd)
    }

    fn apply_scripted(&self, cmd: &CommandDto, stop_epoch: u64) -> Result<(), String> {
        FixtureIo::apply_scripted(self, cmd, stop_epoch)
    }
    fn set_manual_override(&self, active: bool) -> Result<(), String> {
        let mut session = lock_now(&self.session);
        if active {
            if !session.open { return Err("link-not-open".into()); }
            if session.authority_hold().is_some() { return Err("not-armed".into()); }
        }
        session.manual_override = active;
        Ok(())
    }

    fn manual_override_active(&self) -> bool {
        lock_now(&self.session).manual_override
    }

    fn set_host_fallback(&self, duties: FallbackDuties) {
        lock_now(&self.session).auto.fallback = duties;
    }

    fn host_fallback(&self) -> FallbackDuties {
        lock_now(&self.session).auto.fallback
    }

    fn host_auto_active(&self) -> Option<bool> {
        FixtureIo::host_auto_active(self)
    }

    fn stop_epoch(&self) -> u64 {
        FixtureIo::stop_epoch(self)
    }

    fn set_authority(&self, armed: bool, released: bool) -> Result<(), String> {
        FixtureIo::set_authority(self, armed, released)
    }

    fn set_feedforward(&self, active: bool, max_power_w: Option<f32>) -> Result<(), String> {
        FixtureIo::set_feedforward(self, active, max_power_w)
    }

    fn set_host_auto(&self, active: Option<bool>, settings: Option<AutoSettings>) -> Result<HostAutoDto, String> {
        FixtureIo::set_host_auto_with_settings(self, active, settings)
    }

    fn latch_observed(&self) -> Option<bool> {
        FixtureIo::latch_observed(self)
    }

    /// The model's ladder answer, from the same feed run `tick` steps. S3's apply path folds it
    /// into the frame before the engine sees it; `None` is the switch being off, no measurement,
    /// or a missing branch — never a partial component.
    fn feed_mix(&self) -> Option<command::FeedMix> {
        lock_now(&self.feed).mix()
    }

    fn dissect(&self, index: u64) -> DissectOutcome {
        DissectOutcome::Unsupported(format!(
            "fixture 没有字节单元环（index={index}）；解剖请用 BYPASS_GUI_ENGINE=serial"
        ))
    }

    fn replay(&self, index: u64) -> ReplayOutcome {
        ReplayOutcome::Unsupported(format!(
            "fixture 没有字节单元环（index={index}）；重放请用 BYPASS_GUI_ENGINE=serial"
        ))
    }

    fn inject_bad_ctrl(&self) -> InjectOutcome {
        InjectOutcome::Unsupported(
            "fixture 没有端口；拒绝探针请用 BYPASS_GUI_ENGINE=serial".to_string(),
        )
    }
}

/// The synthetic sidecar reading, written in the sidecar's own NDJSON dialect and decoded by the same
/// strict codec the production probe uses. It is deliberately *not* a hand-built `Hello`: a fixture
/// that bypassed the codec could keep looking healthy after the wire vocabulary moved.
const FIXTURE_SOURCE_HELLO_LINE: &str = r#"{"msg":"hello","proto_gen":1,"lib_version":"0.0.0-fixture","lib_version_basis":"no_version_fact","driver_installed":{"state":"no_producer","basis":"fixture","reported_by":"fixture","self_report":true},"driver_loaded":{"state":"no_producer","basis":"fixture","reported_by":"fixture","self_report":true},"identity":"unverified","transport_connected":true,"driver_version":{"state":"self_reported","value":"0.0.0-fixture","basis":"fixture","reported_by":"fixture","self_report":true}}"#;

/// One live `sample` in the peer's NDJSON shape. `cpu/power/0/0` is the one channel the production
/// probe asks for, and `from_update_seq` matches `update_seq` because the decoder refuses a mismatch.
const FIXTURE_SOURCE_SAMPLE_LINE: &str = r#"{"msg":"sample","seq":1,"update_seq":1,"tick_ms":1000,"planned_tick_ms":1000,"status":"live","channels":[{"id":"cpu/power/0/0","validity":"measured","value":42.0,"unit":"w","from_update_seq":1}],"absent_channels":[]}"#;

fn fixture_frame(line: &str) -> Frame {
    match codec::decode_line(line) {
        Decoded::Frame(frame) => frame,
        other => panic!("the fixture's own NDJSON line must decode, got {other:?}"),
    }
}

fn fixture_hello() -> Hello {
    match fixture_frame(FIXTURE_SOURCE_HELLO_LINE) {
        Frame::Hello(hello) => hello,
        other => panic!("the fixture hello line decoded as {other:?}"),
    }
}

fn fixture_sample() -> Sample {
    match fixture_frame(FIXTURE_SOURCE_SAMPLE_LINE) {
        Frame::Sample(sample) => sample,
        other => panic!("the fixture sample line decoded as {other:?}"),
    }
}

/// The fixture's sidecar stand-in: a `SourceProbe` that answers one live sample plus a synthetic
/// handshake every round. It has no pipe and no peer; the claim itself is judged by
/// [`crate::source_state::claim_of`], the production arm, so "live" here means exactly what it means
/// on the real path. The values are labelled synthetic by [`FIXTURE_SOURCE_MARKER`] and by `engine=mock`.
struct FixtureSourceProbe;

impl SourceProbe for FixtureSourceProbe {
    fn fetch(&mut self) -> FetchOutcome {
        let hello = fixture_hello();
        let claim = crate::source_state::claim_of(&Message::Frame(Frame::Sample(fixture_sample())))
            .unwrap_or(SourceClaim::Unclaimed);
        FetchOutcome::with_hello(claim, &hello)
    }
}

/// Start the fixture's synthetic source pump. Debug builds only (this file is not compiled in a
/// release build): no pipe, no sidecar process, no exit code. The pump refreshes the shared holder the
/// same way the production pump does, so the fixture exercises the real projection.
pub fn start_synthetic_source(state: Arc<SourceState>) -> bool {
    eprintln!(
        "{FIXTURE_SOURCE_MARKER} debug sidecar fixture: synthetic live source + handshake triple; \
         no pipe, no sidecar process, no exit code"
    );
    crate::source_state::spawn_pump(state, Box::new(FixtureSourceProbe)).is_some()
}

/// The debug engine. It owns the control handle and projects the shared `SourceState`; `tick`
/// itself only clones the already-published projection, exactly like `SerialLink`.
pub struct FixtureEngine {
    io: Arc<FixtureIo>,
}

impl FixtureEngine {
    /// A fixture with its own untouched holder. Kept for the deterministic engine cases, which must
    /// see `never_tried` unless they publish to it; the shipping debug path uses
    /// [`FixtureEngine::with_source_state`] with the pump's holder.
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self::with_source_state(SourceState::new())
    }

    /// Point the fixture at the same snapshot holder the serial engine uses. The fixture
    /// never writes a word into it: it has no pipe and no pump, so its `source` projection
    /// can only ever repeat what a publisher stated. Memory-only feed state (no D5 file).
    pub fn with_source_state(source_state: Arc<SourceState>) -> Self {
        Self::with_source_state_and_feed(source_state, PersistedFeed::default())
    }

    /// The debug shell's constructor (D5): the same stored denominator the serial engine loads,
    /// on the fixture's stated beat. `active` stays off because it is never persisted.
    pub(crate) fn with_source_state_and_feed(
        source_state: Arc<SourceState>,
        persisted: PersistedFeed,
    ) -> Self {
        Self {
            io: FixtureIo::with_persisted_feed(source_state, persisted),
        }
    }

    /// The control handle `AppState` caches, so the command gate's six control commands can
    /// reach the model outside the engine lock. The gate tests also read it to inspect the
    /// model's session directly (no shipping caller needs the accessor).
    #[allow(dead_code)]
    pub fn io(&self) -> Arc<FixtureIo> {
        Arc::clone(&self.io)
    }
}

impl LinkSource for FixtureEngine {
    fn engine(&self) -> Engine {
        Engine::Mock
    }

    fn tick(&mut self) -> TickDto {
        let live_power_w = self.io.source_state.feed_input_w();
        // The same bounded pattern as `SerialLink::tick`: step the shared feed run (own mutex,
        // never the session lock), then clone the projection.
        let feedforward = lock_now(&self.io.feed).advance(live_power_w);
        let projection = lock_now(&self.io.projection).clone();
        TickDto {
            engine: Engine::Mock,
            link: projection.link,
            telemetry: projection.telemetry,
            state: projection.state,
            counters: projection.counters,
            debug: projection.debug,
            command: projection.command,
            wire: projection.wire,
            note: projection.note,
            schema_version: 0,
            seq: 0,
            produced_at_ms: 0,
            session_id: 0,
            source: self.io.source_state.snapshot_dto(),
            authority: projection.authority,
            feedforward,
        }
    }

    fn latch_observed(&self) -> Option<bool> {
        self.io.latch_observed()
    }

    /// The engine-object form delegates to the same session fields the command gate uses, so the
    /// two entry points cannot hold two beliefs.
    fn set_authority(&mut self, armed: bool, released: bool) -> Result<(), String> {
        self.io.set_authority(armed, released)
    }

    fn set_feedforward(&mut self, active: bool, max_power_w: Option<f32>) -> Result<(), String> {
        self.io.set_feedforward(active, max_power_w)
    }

    /// The model's ladder answer, from the same feed run the command gate writes.
    fn feed_mix(&self) -> Option<command::FeedMix> {
        lock_now(&self.io.feed).mix()
    }

    fn fixture_io(&self) -> Option<Arc<FixtureIo>> {
        Some(Arc::clone(&self.io))
    }
}

fn telemetry_from(packet: &TelemetryPacket, frame_index: u64) -> TelemetryDto {
    TelemetryDto {
        frame_index,
        age_ms: 0,
        t_water_in_c: packet.water_in_c(),
        t_water_out_c: packet.water_out_c(),
        t_ambient_c: packet.ambient_c(),
        delta_t_c: packet.delta_t(),
        rpm_pump_a: packet.rpm_pump_a,
        rpm_pump_b: packet.rpm_pump_b,
        rpm_fan: packet.rpm_fan,
        flow_lpm: packet.flow_rate_lpm(),
        current_ma: packet.current_ma,
        adc_ok: packet.is_adc_ok(),
        aht_ok: packet.is_aht_ok(),
        ina_ok: packet.is_ina_ok(),
        oc_latched: packet.is_oc_latched(),
        sw_pump_a: packet.switch_echo_a(),
        sw_pump_b: packet.switch_echo_b(),
        sw_fan: packet.switch_echo_fan(),
        status_flags: packet.status_flags,
        owner: packet.owner,
        owner_name: packet.owner_name(),
        applied_pump_a_duty: packet.applied_pump_a_duty,
        applied_pump_b_duty: packet.applied_pump_b_duty,
        applied_fan_duty: packet.applied_fan_duty,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authority::EffectVerdict;

    fn frame(pump_a: u8, pump_b: u8, fan: u8, switches: u8) -> CommandDto {
        CommandDto {
            pump_a,
            pump_b,
            fan,
            switches,
            seq: 7,
            self_test: false,
        }
    }

    fn armed_fixture() -> Arc<FixtureIo> {
        let io = FixtureIo::new();
        io.set_authority(true, false).expect("a belief is storable");
        io
    }

    /// Age the simulated 1 Hz state line so the next service prints a fresh one. The model's
    /// period is a wall-clock second; tests move the stamp instead of sleeping.
    fn age_state_line(io: &FixtureIo) {
        lock_now(&io.session).last_st_at =
            Some(Instant::now() - Duration::from_millis(STATE_LINE_PERIOD_MS + 100));
    }

    /// The model's demo frame still decodes against the library: temperatures, flow, current,
    /// status bits and applied 30/30/20 are the M1 fixture's numbers, now produced by `Board`.
    #[test]
    fn the_demo_board_frame_decodes_against_the_library() {
        let board = Board::boot();
        let frame = board.packet().encode();
        let packet = TelemetryPacket::decode(&frame).expect("the demo frame must decode");
        assert_eq!(packet.water_in_c(), 24.8);
        assert_eq!(packet.water_out_c(), 31.2);
        assert_eq!(packet.ambient_c(), 23.1);
        assert!((packet.delta_t() - 6.4).abs() < 0.001);
        assert_eq!(packet.flow_rate_lpm(), 1.42);
        assert_eq!(packet.current_ma, 820);
        assert_eq!(packet.owner_name(), "host");
        assert!(packet.is_adc_ok() && packet.is_aht_ok() && packet.is_ina_ok());
        assert!(!packet.is_oc_latched());
        assert_eq!(packet.applied_pump_a_duty, 30);
        assert_eq!(packet.applied_pump_b_duty, 30);
        assert_eq!(packet.applied_fan_duty, 20);
        assert_eq!(packet.status_flags, 0x3F);
    }

    /// The fixture ticks from a labelled, open synthetic link, and the model numbers are stable
    /// across ticks when nothing commands them.
    #[test]
    fn fixture_tick_is_labelled_and_stable() {
        let mut engine = FixtureEngine::new();
        let first = engine.tick();
        let second = engine.tick();
        assert_eq!(first.engine, Engine::Mock);
        assert!(first.link.open);
        assert_eq!(first.link.port, FIXTURE_PORT);
        let one = first.telemetry.clone().unwrap();
        let two = second.telemetry.clone().unwrap();
        assert_eq!(one.t_water_in_c, two.t_water_in_c);
        assert_eq!(one.applied_fan_duty, two.applied_fan_duty);
        assert_eq!(first.wire.entries.len(), 1);
        assert_eq!(first.wire.entries[0].tag, "telem");
        assert_eq!(first.wire.entries[0].len, TELEM_FRAME_LEN);
        // The marker reaches the payload's debug list, so the model labels itself.
        assert!(
            first.debug.iter().any(|line| line.starts_with(FIXTURE_CTRL_MARKER)),
            "the fixture did not label itself: {:?}",
            first.debug
        );
    }

    /// The marker exists once in the production source (the test's expected literal is test-only)
    /// and names the one control fixture, not a second mock.
    #[test]
    fn the_control_marker_is_named_once_and_labels_the_payload() {
        assert_eq!(FIXTURE_CTRL_MARKER.len(), 12);
        assert_eq!(FIXTURE_CTRL_MARKER.as_bytes()[0], b'F');
        assert!(FIXTURE_CTRL_MARKER.contains("CTRL"));
        let source = include_str!("fixture.rs");
        assert_eq!(
            source.matches(FIXTURE_CTRL_MARKER).count(),
            1,
            "the marker literal must exist exactly once in this file (its definition)"
        );
    }

    /// M4-S4 on the fixture: the same state machine runs on the model, writes through the
    /// model's one write site, and an explicit stop lands the shared 20/20/10 + 0x07 frame.
    #[test]
    fn host_auto_runs_on_the_model_and_stops_with_the_shared_safe_frame() {
        let io = armed_fixture();
        io.service();
        let before = lock_now(&io.session).tx_frames;
        let state = io.set_host_auto(true).expect("the fixture boots host-owned");
        assert!(state.active);
        assert_eq!(state.phase, "running");

        for _ in 0..5 {
            io.service();
        }
        let session = lock_now(&io.session);
        assert!(session.tx_frames > before, "auto wrote no frames on the model");
        assert!(session.auto.is_running());
        drop(session);

        let state = io.set_host_auto(false).expect("stopping needs no arm");
        assert!(!state.active);
        assert_eq!(state.reason.as_deref(), Some("operator_stop"));
        assert!(state.heartbeat_suspended);
        let session = lock_now(&io.session);
        assert_eq!(
            session.board.applied,
            FAILSAFE_APPLIED_DUTIES,
            "the stop frame is not the firmware fallback"
        );
        assert_eq!(session.board.switches, FAILSAFE_SWITCHES);
    }

    /// Owner 2 on the model is a hold: no byte, no fight with the board's own fallback.
    #[test]
    fn host_auto_does_not_fight_the_model_fallback() {
        let io = armed_fixture();
        io.service();
        io.set_host_auto(true).expect("start");
        io.service();
        let before = lock_now(&io.session).tx_frames;

        {
            let mut session = lock_now(&io.session);
            session.board.owner = OWNER_FAILSAFE;
            session.board.applied = FAILSAFE_APPLIED_DUTIES;
        }
        io.service();
        let session = lock_now(&io.session);
        assert_eq!(session.tx_frames, before, "auto wrote against the model fallback");
        assert!(!session.auto.is_running());
        assert_eq!(session.auto.state().reason.as_deref(), Some("owner_failsafe"));
        assert!(session.auto.hb_suspended());
    }

    /// The six control-shaped transitions, driven directly on the handle: apply lands duties and
    /// switches, the readback frame carries them, and the verdict is the shared ladder's.
    #[test]
    fn apply_lands_the_frame_and_the_readback_and_verdict_follow_it() {
        let io = armed_fixture();
        io.service();
        io.apply(&frame(50, 40, 30, 0x05)).expect("an armed fixture writes");
        io.service();
        let projection = lock_now(&io.projection).clone();
        let telemetry = projection.telemetry.expect("a served fixture has a frame");
        assert_eq!(
            (telemetry.applied_pump_a_duty, telemetry.applied_pump_b_duty, telemetry.applied_fan_duty),
            (50, 40, 30)
        );
        assert!(telemetry.sw_pump_a && !telemetry.sw_pump_b && telemetry.sw_fan);
        assert_eq!(projection.command.expect("the echo").pump_a, 50);
        assert_eq!(projection.authority.effect_verdict, EffectVerdict::Matching);
        // The applied triple is the packet's, not the raw slider: the library clamp is the one
        // gate both engines obey.
        io.apply(&frame(255, 0, 0, 0x01)).expect("the encoder clamps");
        io.service();
        let telemetry = lock_now(&io.projection).telemetry.clone().unwrap();
        assert_eq!(telemetry.applied_pump_a_duty, 100);
    }

    /// The echo is the frame the wire carried. `ControlPacket::new` clamps an out-of-range slider
    /// before encoding, so a request for 150/120/80 leaves as 100/100/80; the readback baseline
    /// must be that clamped frame, exactly as on the serial engine, or the panel compares the next
    /// readback against a request no byte ever carried.
    #[test]
    fn the_echo_is_the_clamped_packet_the_wire_carried_not_the_raw_request() {
        let io = armed_fixture();
        io.service();
        io.apply(&frame(150, 120, 80, 0x05)).expect("the encoder clamps, it does not refuse");
        io.service();
        let projection = lock_now(&io.projection).clone();

        let echo = projection.command.expect("every landed frame is echoed");
        assert_eq!(
            (echo.pump_a, echo.pump_b, echo.fan, echo.switches, echo.seq, echo.self_test),
            (100, 100, 80, 0x05, 7, false),
            "the echo kept the raw request instead of the clamped packet"
        );

        // The tx unit beside the echo is the same frame: the two projections of one write agree.
        let tx = projection
            .wire
            .entries
            .iter()
            .find(|entry| entry.dir == "tx")
            .expect("the apply left one tx unit on the model ring");
        let carried = ControlPacket::new(echo.pump_a, echo.pump_b, echo.fan, echo.switches, echo.seq);
        assert_eq!(tx.hex, hex_bytes(&carried.encode()), "the echo describes a frame the wire did not carry");
        assert_eq!(tx.len, CTRL_FRAME_LEN);

        let telemetry = projection.telemetry.expect("the served board reports its applied duties");
        assert_eq!(
            (telemetry.applied_pump_a_duty, telemetry.applied_pump_b_duty, telemetry.applied_fan_duty),
            (100, 100, 80),
            "the model applied the wire bytes, so the echo must agree with the readback"
        );
    }

    /// A closed simulated link answers the shared sentence, and a refused write moves nothing.
    #[test]
    fn a_closed_model_refuses_a_write_with_the_shared_sentence() {
        let io = armed_fixture();
        io.disconnect();
        let before = {
            let session = lock_now(&io.session);
            (session.tx_frames, session.frame_index)
        };
        assert_eq!(io.apply(&frame(30, 30, 20, 0x07)).unwrap_err(), "link is not open");
        let session = lock_now(&io.session);
        assert_eq!((session.tx_frames, session.frame_index), before, "a refused write moved state");
        assert_eq!(
            session.error.as_deref(),
            Some("link is not open"),
            "the refusal is the session's error, like the serial engine"
        );
    }

    /// FF-01: a write that reaches the model settles the apply rejection it replaced. The debug
    /// panel reads `link.error`, so the assertion is on the projection the payload carries.
    #[test]
    fn a_successful_write_clears_the_apply_rejection_it_replaced() {
        let io = FixtureIo::new();
        let refusal = io.apply(&frame(30, 30, 20, 0x07)).unwrap_err();
        assert!(refusal.contains("本机尚未授权"), "{refusal}");
        io.service();
        assert_eq!(
            lock_now(&io.projection).link.error.as_deref(),
            Some(refusal.as_str()),
            "the panel never showed the rejection this test is about to clear"
        );

        io.set_authority(true, false).expect("a belief is storable");
        io.apply(&frame(30, 30, 20, 0x07)).expect("a legal armed write");
        io.service();
        assert_eq!(
            lock_now(&io.projection).link.error,
            None,
            "the fixture kept an Apply rejection after a successful write"
        );
        assert!(lock_now(&io.session).error.is_none());
        assert!(lock_now(&io.session).error_class.is_none());
    }

    /// The same success path must not erase a sentence another path earned: the serial engine
    /// clears only the Io/Apply classes, so the auto stop sentence stays (FF-01's mirror rule).
    #[test]
    fn a_successful_write_keeps_the_auto_stop_sentence() {
        let io = armed_fixture();
        io.service();
        io.set_host_auto(true).expect("start");
        io.set_host_auto(false).expect("stop");
        let sentence = lock_now(&io.session).error.clone().expect("the stop sentence");
        assert_eq!(sentence, fallback_sentence("operator_stop", FallbackDuties::default(), None));

        io.apply(&frame(30, 30, 20, 0x07)).expect("a legal armed write");
        io.service();
        assert_eq!(
            lock_now(&io.projection).link.error.as_deref(),
            Some(sentence.as_str()),
            "a manual write erased the auto stop sentence the serial engine keeps"
        );
    }

    /// The belief gate is the shared one, in the shared slot: handle, then belief, then a byte.
    #[test]
    fn the_belief_gate_refuses_before_any_byte_and_names_the_rule() {
        let io = FixtureIo::new();
        let refusal = io.apply(&frame(30, 30, 20, 0x07)).unwrap_err();
        assert!(refusal.contains("本机尚未授权"), "{refusal}");
        assert_eq!(lock_now(&io.session).tx_frames, 0, "an unarmed write reached the model");

        io.set_authority(false, true).expect("a hand-back is storable");
        let refusal = io.apply(&frame(30, 30, 20, 0x07)).unwrap_err();
        assert!(refusal.contains("本机已把控制权交还"), "{refusal}");
        assert_eq!(lock_now(&io.session).tx_frames, 0);

        let contradiction = io.set_authority(true, true).unwrap_err();
        assert_eq!(contradiction, ARMED_AND_RELEASED_REFUSAL);
        {
            let session = lock_now(&io.session);
            assert_eq!(
                (session.authority_armed, session.authority_released),
                (false, true),
                "a contradictory registration changed the stored belief"
            );
        }
    }

    /// The frame gate is the shared `command::to_packet`: reserved bits, bit3 through apply, and
    /// the self-test shape all die before the model sees a byte.
    #[test]
    fn the_shared_frame_gate_refuses_illegal_shapes_before_the_model_moves() {
        let io = armed_fixture();
        io.service();
        let before = lock_now(&io.session).tx_frames;
        let reserved = io.apply(&frame(30, 30, 20, 0x10)).unwrap_err();
        assert!(reserved.contains("bit4..7 未定义"), "{reserved}");
        let bit3 = io.apply(&frame(0, 0, 0, 0x08)).unwrap_err();
        assert!(bit3.contains("bit3"), "{bit3}");
        let loaded_selftest = io.apply(&CommandDto {
            self_test: true,
            ..frame(0, 0, 0, 0x08)
        });
        // `to_packet` accepts the one legal self-test shape; the *gate* (Control::apply) is what
        // refuses `self_test=true`, and this direct handle mirrors `SerialIo::apply` there.
        assert!(loaded_selftest.is_ok(), "the legal self-test shape is a legal frame");
        let session = lock_now(&io.session);
        assert_eq!(session.tx_frames, before + 1, "only the legal self-test reached the model");
    }

    /// The latch loop: a bit3 trip sets it, a non-all-stop frame is refused without moving the
    /// outputs, and only the whole-byte all-stop clears it. The verdict stays `matching` because
    /// the applied 0/0/0 is the level the observed latch explains — the shared rule 7.
    #[test]
    fn the_latch_refuses_load_and_only_the_whole_byte_all_stop_clears_it() {
        let io = armed_fixture();
        io.service();
        io.apply(&CommandDto {
            self_test: true,
            ..frame(0, 0, 0, 0x08)
        })
        .expect("the model's probe is a legal frame");
        age_state_line(&io);
        io.service();
        let projection = lock_now(&io.projection).clone();
        assert_eq!(
            projection.state.expect("a fresh st line").ocp,
            1,
            "the model's state line must report the latch"
        );
        let latched = projection.telemetry.unwrap();
        assert!(latched.oc_latched);
        assert_eq!(latched.owner, OWNER_HOST, "the latch freezes ownership, it does not decide it");
        assert_eq!((latched.applied_pump_a_duty, latched.applied_pump_b_duty, latched.applied_fan_duty), (0, 0, 0));

        io.apply(&frame(60, 60, 40, 0x07)).expect("the frame is written; the board refuses to drive");
        io.service();
        let rejected = lock_now(&io.projection).clone();
        let telemetry = rejected.telemetry.unwrap();
        assert!(telemetry.oc_latched, "a load frame cleared the latch");
        assert_eq!(
            (telemetry.applied_pump_a_duty, telemetry.applied_pump_b_duty, telemetry.applied_fan_duty),
            (0, 0, 0),
            "a latched board drove a load frame"
        );
        assert_eq!(rejected.authority.effect_verdict, EffectVerdict::Matching);

        io.apply(&frame(0, 0, 0, 0x00)).expect("the whole-byte all-stop clears");
        age_state_line(&io);
        io.service();
        let cleared = lock_now(&io.projection).clone();
        let telemetry = cleared.telemetry.unwrap();
        assert!(!telemetry.oc_latched, "the whole-byte all-stop did not clear the latch");
        assert_eq!(cleared.state.expect("a fresh st line").ocp, 0);
        assert_eq!(telemetry.applied_pump_a_duty, 0);
    }

    /// The simulated 2 s lease: a hand-back stops the model's heartbeats, and once the lease ages
    /// out the owner byte moves to failsafe with the firmware's own 20/20/10 + 0x07 level. This is
    /// a model, but the *decision* it feeds (`handed_over`, then `matching`) is the shared one.
    #[test]
    fn a_hand_back_lets_the_simulated_lease_expire_to_the_failsafe_level() {
        let io = armed_fixture();
        io.service();
        io.apply(&frame(55, 45, 35, 0x07)).expect("a legal armed write");
        io.service();
        assert_eq!(lock_now(&io.projection).telemetry.clone().unwrap().owner, OWNER_HOST);

        io.set_authority(false, true).expect("a hand-back is storable");
        {
            let mut session = lock_now(&io.session);
            session.board.last_ctrl_at = Some(Instant::now() - Duration::from_millis(HOST_CTRL_TIMEOUT_MS + 500));
        }
        age_state_line(&io);
        io.service();
        let projection = lock_now(&io.projection).clone();
        let telemetry = projection.telemetry.expect("the model still delivers while the port is up");
        assert_eq!(telemetry.owner, OWNER_FAILSAFE);
        assert_eq!(telemetry.owner_name, "fs");
        assert_eq!(
            (telemetry.applied_pump_a_duty, telemetry.applied_pump_b_duty, telemetry.applied_fan_duty),
            FAILSAFE_APPLIED_DUTIES
        );
        assert_eq!(projection.state.expect("the model prints st lines").owner, "fs");
        assert_eq!(projection.link.heartbeat.reason.as_deref(), Some("handed_over"));
        assert_eq!(
            projection.authority.effect_verdict,
            EffectVerdict::Matching,
            "the board's own failsafe level explains the difference from the last command"
        );

        // A fresh command after re-arming takes the outputs back to the commanded level. The
        // 1 Hz `st` token refreshes on its own boundary (the belated-token window the authority
        // contract names), so age it before asking for the settled verdict.
        io.set_authority(true, false).expect("re-arming is storable");
        io.apply(&frame(25, 25, 15, 0x07)).expect("a legal armed write");
        age_state_line(&io);
        io.service();
        let projection = lock_now(&io.projection).clone();
        let telemetry = projection.telemetry.unwrap();
        assert_eq!(telemetry.owner, OWNER_HOST);
        assert_eq!((telemetry.applied_pump_a_duty, telemetry.applied_fan_duty), (25, 15));
        assert_eq!(
            projection.state.expect("the refreshed st line").owner,
            "host",
            "the model's state token did not refresh after re-arming"
        );
        assert_eq!(projection.authority.effect_verdict, EffectVerdict::Matching);
    }

    /// The model's heartbeat is the shared plan: last legal frame, one advanced seq, a tx unit on
    /// the synthetic ring and a renewed lease. A `set_authority` hand-back suppresses it.
    #[test]
    fn the_heartbeat_is_the_last_frame_with_one_advanced_seq_and_a_hand_back_stops_it() {
        let io = armed_fixture();
        io.service();
        io.apply(&frame(45, 35, 25, 0x05)).expect("a legal armed write");
        age_state_line(&io);
        io.service();
        let watermark = lock_now(&io.session).command_frame_index;
        {
            let mut session = lock_now(&io.session);
            session.hb_last_tx_attempt = Some(Instant::now() - Duration::from_millis(HEARTBEAT_MS + 20));
        }
        io.service();
        let projection = lock_now(&io.projection).clone();
        assert_eq!(projection.link.heartbeat.sent, 1, "the model heartbeat did not run");
        assert!(projection.link.heartbeat.running);
        let tx = projection
            .wire
            .entries
            .iter()
            .find(|entry| entry.dir == "tx")
            .expect("the heartbeat left a tx unit on the model ring");
        assert_eq!(tx.tag, "ctrl");
        let sent = projection.command.expect("the heartbeat becomes the echo");
        assert_eq!((sent.pump_a, sent.pump_b, sent.fan, sent.switches), (45, 35, 25, 0x05));
        assert_eq!(sent.seq, 8, "only the seq advances");
        assert_eq!(lock_now(&io.session).command_frame_index, watermark);

        io.set_authority(false, true).expect("a hand-back is storable");
        let before = lock_now(&io.session).hb_sent;
        {
            let mut session = lock_now(&io.session);
            session.hb_last_tx_attempt = Some(Instant::now() - Duration::from_millis(HEARTBEAT_MS + 20));
        }
        io.service();
        assert_eq!(lock_now(&io.session).hb_sent, before, "a handed-back model still beat");
    }

    /// The simulated `st` line is built once and then parsed by the shared tracker: the state
    /// object and the telemetry agree, and the strict pass accepts the model's own grammar.
    #[test]
    fn the_simulated_state_line_goes_through_the_shared_tracker() {
        let io = armed_fixture();
        io.service();
        io.apply(&frame(35, 25, 15, 0x03)).expect("a legal armed write");
        age_state_line(&io);
        io.service();
        let projection = lock_now(&io.projection).clone();
        let state = projection.state.expect("a 1 Hz line is emitted on the first service");
        let telemetry = projection.telemetry.unwrap();
        assert_eq!(state.owner, "host");
        assert_eq!((state.pa, state.pb, state.fn_duty), (35, 25, 15));
        assert_eq!(state.sw, 0x03);
        assert_eq!(state.cur, telemetry.current_ma);
        assert_eq!(projection.note.state_strict_ok, Some(true));
        assert!(projection.note.state_domain.is_empty());
    }

    /// A connect is a simulated boot: it clears a model latch and restores the demo outputs, while
    /// the operator's belief survives the session boundary.
    #[test]
    fn a_reconnect_is_a_simulated_board_boot_and_keeps_the_belief() {
        let io = armed_fixture();
        io.service();
        io.apply(&CommandDto {
            self_test: true,
            ..frame(0, 0, 0, 0x08)
        })
        .expect("the probe is legal");
        assert_eq!(
            io.latch_observed(),
            Some(false),
            "the projection is the last published frame until the next service"
        );
        io.service();
        assert_eq!(io.latch_observed(), Some(true));

        io.disconnect();
        io.connect("COM6", 115_200).expect("the fixture accepts any non-empty name");
        io.service();
        assert_eq!(io.latch_observed(), Some(false), "a boot kept the model latch");
        let projection = lock_now(&io.projection).clone();
        assert_eq!(projection.telemetry.unwrap().applied_fan_duty, DEMO_FAN);
        assert!(projection.authority.armed, "a boot dropped the operator's belief");
        assert_eq!(projection.link.port, FIXTURE_PORT);
        assert_eq!(projection.link.baud, 115_200);
    }

    /// The fixture runs the shared gate/ladder functions rather than a second judge. This is a
    /// source-shape pin: every symbol below is the serial engine's own implementation.
    #[test]
    fn the_model_runs_the_shared_gate_ladder_and_verdict_rather_than_a_second_judge() {
        let all = include_str!("fixture.rs").replace("\r\n", "\n");
        let cut = all
            .find("#[cfg(test)]\nmod tests")
            .expect("the test module is mounted in this file");
        let source = &all[..cut];
        for shared in [
            "command::to_packet(",
            "command::is_all_stop(",
            "command::from_decoded(",
            "carries_selftest_bit(",
            "heartbeat_authority_reason(",
            "held_reason(",
            "heartbeat_latch_suspends(",
            "heartbeat_plan(",
            "build_heartbeat_dto_with_authority_and_auto(",
            "projected_authority(",
            "StateTracker",
            "build_note(",
        ] {
            assert!(
                source.contains(shared),
                "the fixture stopped running the shared `{shared}`"
            );
        }
    }

    /// The bit3 self-test request has one spelling in this crate. The fixture's write site ran a
    /// hand-copied `cmd.self_test || (cmd.switches & 0x08) != 0` beside the serial engine's; it now
    /// calls the shared predicate, and both spellings of the request remain the same input.
    #[test]
    fn the_bit3_self_test_predicate_is_the_shared_one_and_not_respelled() {
        let all = include_str!("fixture.rs").replace("\r\n", "\n");
        let cut = all
            .find("#[cfg(test)]\nmod tests")
            .expect("the test module is mounted in this file");
        let source = &all[..cut];
        assert!(
            source.contains("carries_selftest_bit("),
            "the fixture stopped calling the shared bit3 predicate"
        );
        assert!(
            !source.contains("cmd.self_test ||"),
            "the fixture re-spelled the bit3 predicate instead of reusing the shared one"
        );
        assert!(
            !source.contains("SWITCH_OC_SELFTEST"),
            "the fixture still names the bit3 constant directly; the predicate is the one home"
        );

        let via_flag = CommandDto { self_test: true, ..frame(0, 0, 0, 0x08) };
        let via_bit3 = CommandDto { self_test: false, ..frame(0, 0, 0, 0x08) };
        assert!(carries_selftest_bit(&via_flag), "the explicit flag is a self-test request");
        assert!(carries_selftest_bit(&via_bit3), "bit3 alone is the same request");
        assert!(!carries_selftest_bit(&frame(30, 30, 20, 0x07)), "a loaded frame is not a self-test");
    }

    /// The fixture's sidecar stand-in is written in the peer's own NDJSON dialect and decoded by the
    /// strict codec, so the values the frontend sees on `source` are the ones the production claim arm
    /// would produce for the same bytes.
    #[test]
    fn the_fixture_source_probe_speaks_the_sidecars_own_ndjson() {
        let mut probe = FixtureSourceProbe;
        let outcome = probe.fetch();
        let hello = outcome.hello.expect("the fixture announces a handshake");
        assert_eq!(hello.proto_gen, 1);
        assert!(hello.generation_is_known(), "the fixture must announce the generation this client reads");
        assert_eq!(hello.lib_version, "0.0.0-fixture");
        assert!(hello.driver_installed.is_no_producer());
        assert_eq!(
            hello.driver_version.as_ref().and_then(|report| report.value.as_deref()),
            Some("0.0.0-fixture"),
            "the fixture's driver version is synthetic and labelled"
        );
        match outcome.claim {
            SourceClaim::Live { total_power_w } => {
                assert_eq!(total_power_w, Some(42.0), "the fixture sample's one power channel must reach the claim")
            }
            other => panic!("the fixture's live sample projected as {other:?}"),
        }
    }

    /// The synthetic reading reaches the frozen `source` slot and M3's derived `feedforward` view:
    /// the seven source keys, no second sidecar object, no exit code, and every other payload key
    /// byte-for-byte what it was before the source published. The authority verdict in particular
    /// is untouched, and no component exists while the switch is off. Since M3-S2 the reading also
    /// supplies `feedforward.total_power_w`/`filtered_power_w` — that is the data plane's one
    /// producer, not a second path into the board.
    #[test]
    fn the_synthetic_sidecar_reading_lands_only_in_the_source_slot() {
        let state = SourceState::new();
        let mut engine = FixtureEngine::with_source_state(Arc::clone(&state));
        let before = engine.tick();
        assert_eq!(before.source, crate::source_state::SourceDto::default());

        let mut probe = FixtureSourceProbe;
        let outcome = crate::source_state::pump_round(&mut probe, &state).expect("a live round publishes");
        assert!(matches!(outcome.claim, SourceClaim::Live { .. }));
        let after = engine.tick();

        assert_eq!(after.source.status, crate::source_state::SourceStatus::Live);
        assert_eq!(after.source.detail, None);
        assert_eq!(after.source.proto_generation.as_deref(), Some("1"));
        assert_eq!(after.source.lib_version.as_deref(), Some("0.0.0-fixture"));
        assert_eq!(after.source.driver_version.as_deref(), Some("0.0.0-fixture"));
        assert_eq!(
            after.source.power_w,
            Some(42.0),
            "the fixture sample's measured watts must reach the strip's `source.power_w`"
        );
        assert!(
            crate::source_state::source_is_current(after.source.age_ms),
            "the fixture's fresh read must render as current"
        );

        // Every other slot is exactly what it was, except the two objects the reading feeds:
        // `source` (the raw reading) and `feedforward` (M3's derived view of that same number).
        // The source object has no path into the board, the belief, the verdict or the operator's
        // feed parameters, and no component exists while the switch is off and the denominator
        // unset.
        let before_json = serde_json::to_value(&before).expect("the fixture tick serializes");
        let after_json = serde_json::to_value(&after).expect("the fixture tick serializes");
        let mut before_rest = before_json.clone();
        let mut after_rest = after_json.clone();
        for rest in [&mut before_rest, &mut after_rest] {
            let object = rest.as_object_mut().expect("an object");
            object.remove("source");
            object.remove("feedforward");
        }
        assert_eq!(
            after_rest, before_rest,
            "a sidecar reading moved a key other than `source`/`feedforward`"
        );
        assert_eq!(
            (
                after.feedforward.total_power_w,
                after.feedforward.normalized,
                after.feedforward.ff_pump,
                after.feedforward.ff_fan
            ),
            (Some(42.0), None, None, None),
            "the reading did not reach `total_power_w`, or a component appeared with the switch off"
        );
        assert!(
            after.feedforward.filtered_power_w.is_some(),
            "a live reading must create the filter state the panel shows"
        );
        assert!(!after.feedforward.active && after.feedforward.max_power_w.is_none());
        assert_eq!(after.authority, before.authority);
        assert_eq!(after.authority.effect_verdict, EffectVerdict::Unknown);

        let json = serde_json::to_string(&after).expect("the fixture tick serializes");
        let value: serde_json::Value = serde_json::from_str(&json).expect("the fixture tick is JSON");
        assert_eq!(value.as_object().expect("an object").len(), 16, "a sidecar key grew the payload");
        assert_eq!(
            value["source"].as_object().expect("the source object").len(),
            7,
            "the source slot must carry the six availability/handshake keys plus power_w"
        );
        assert!(!json.contains("exit_code"), "an exit code reached the payload: {json}");
    }

    /// The source marker names the one synthetic sidecar and labels the payload; its literal occurs
    /// once in this file, so the release-binary count stays zero with the rest of the fixture.
    #[test]
    fn the_source_marker_is_named_once_and_labels_the_payload() {
        assert_eq!(FIXTURE_SOURCE_MARKER.len(), 14);
        assert!(FIXTURE_SOURCE_MARKER.contains("SOURCE"));
        let source = include_str!("fixture.rs");
        assert_eq!(
            source.matches(FIXTURE_SOURCE_MARKER).count(),
            1,
            "the marker literal must exist exactly once in this file (its definition)"
        );
        let mut engine = FixtureEngine::new();
        let tick = engine.tick();
        let line = tick
            .debug
            .iter()
            .find(|line| line.starts_with(FIXTURE_SOURCE_MARKER))
            .expect("the payload must carry the synthetic-source label");
        assert!(line.contains("no pipe"), "{line}");
        assert!(line.contains("no exit code"), "{line}");
    }
}
