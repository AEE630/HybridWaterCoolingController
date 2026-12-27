//! Real serial engine on top of `bypass_core`'s `BypassClient`.
//!
//! Ported from the debug station's `bypass-gui/src/serial_link.rs` in M2-1b. The framing,
//! checksumming, debug-frame demux and `st`-line parsing all stay in `bypass-core`; this
//! module projects what the library reports and owns only the host-side policy the old
//! engine owned: the heartbeat plan, the two heartbeat clocks, the outbound seq tally and
//! the readback watermark.
//!
//! ## What M2-1b builds, and what M2-3 adds
//!
//! * `connect` / `disconnect` / `apply` / `set_authority` / `set_feedforward` are **engine
//!   methods** reached by the command gate (`control.rs`), never by a second switch.
//! * M2-3 adds the three service-mode byte ops here, on the same I/O handle: [`SerialIo::dissect`]
//!   (read-only, one recorded unit), [`SerialIo::replay`] (one TX unit, through the shared gate
//!   list) and [`SerialIo::inject_bad_ctrl`] (the library's rejection probe). Their policy — the
//!   field table, the six gates, the reason strings — lives in `wire_ops.rs`, so this file only
//!   feeds them data and owns the two write call sites.
//! * There is no auto-connect and no persisted port (D5): [`SerialLink::new`] is closed,
//!   and only [`SerialIo::connect`] opens a port. Nothing in this file reads a config
//!   file, an environment variable or the registry for a port name.
//! * `self_test` and the settings acknowledgements are not here; `self_test` is M4's read-only
//!   service diagnostic and writes no frame. The feedforward ladder lives in `feed.rs` and M3-S2
//!   steps it from [`SerialLink::tick`]
//!   under its own feed mutex — one bounded arithmetic pass, never a driver call and never the
//!   session lock.
//!
//! ## Lock boundary (67 §4.1, tightened by the M2-1b brief)
//!
//! Serial I/O runs on [`SerialIo::service`] / the command methods, never inside
//! `AppState::engine`. `AppState::service_io` is called by the tick task *before*
//! `sample`, so the engine lock only ever covers [`SerialLink::tick`]: a bounded
//! `try_lock` of [`SerialIo::feed`] for one ladder step (its own mutex — the session
//! lock is never taken on this path), a `try_lock` of [`SerialIo::projection`], a clone,
//! and no byte, no driver call and no JSON. A command thread that is mid-write cannot
//! delay the tick's ladder step, and a wedged driver cannot stretch the engine lock.
//!
//! The heartbeat is emitted from that same service step, not from a private thread. That
//! preserves the old HB-6 property: if the tick loop stops (a wedged host, a blocked
//! emit), no heartbeat is sent and the board's 2 s lease expires, so the board takes the
//! outputs to idle circulation. A dedicated keep-alive thread would have kept renewing
//! through exactly the wedge the fallback exists for.
//!
//! ## Heartbeat / lease / DTR / readback facts (measured against the old source)
//!
//! * [`HEARTBEAT_MS`] and [`HOST_CTRL_TIMEOUT_MS`] are the debug station's numbers, tied
//!   by a compile-time 4:1 gate exactly as `quality.rs::HOST_CTRL_TIMEOUT_MS` did.
//! * [`heartbeat_plan`] is HB-1/2/3/7: the last legal command verbatim with only the seq
//!   advanced, no heartbeat before the first legal write, no bit3 re-send (and never a
//!   strip), and the all-stop shape withheld while the latch is reported. An **unreadable**
//!   latch renews the stop as a non-clearing stop-hold (`0/0/0 + 0x07`) instead of going
//!   silent (R-A5). The candidate itself carries provenance ([`CommandOrigin`]): an auto
//!   frame is never renewed, a scripted frame only inside its stop epoch, and a mixed frame
//!   only while its live component exists (R-A2/R-A3/R-A9).
//! * [`heartbeat_stamp`] splits the lease clock (success only) from the cadence clock
//!   (every attempt), the #113① rule.
//! * DTR/RTS are asserted by `bypass_core::SerialTransceiver::open`, which this engine
//!   does not duplicate: `src/serial.rs` writes the Windows DCB's `fDtrControl` (DTR) and
//!   raises RTS through the portable API, the one place that notifies the RP2040 TinyUSB CDC
//!   that a host is present.
//! * The readback watermark is `TelemetrySnapshot::frame_index` read before the command write
//!   and kept on success. A sequence-only heartbeat keeps that command's existing watermark.

// The engine-side trait bindings (`LinkSource::set_authority` / `set_feedforward`) are the
// contract default's overrides; the command gate reaches the same fields through `SerialIo`, so
// nothing on the shipping path calls these two through the trait.
#![allow(dead_code)]

#[cfg(test)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bypass_auto::{AutoSettings, Duties};
use bypass_core::{
    BypassClient, ControlPacket, SentFrame, TelemetrySnapshot, TransceiverStats,
    WIRE_RING_CAPACITY, WireEntry, WireTail,
};

use crate::authority::{AuthorityDto, projected_authority};
use crate::command;
use crate::dto::{
    CommandDto, CountersDto, Engine, FeedforwardDto, HeartbeatDto, HostAutoDto, LinkDto, NoteDto,
    StateDto, TelemetryDto, TickDto, WireDto, WireEntryDto,
};
use crate::engine::LinkSource;
use crate::feed::{FeedClock, FeedLadder, FeedStorage, PersistedFeed};
use crate::host_auto::{
    AUTO_SWITCHES, AutoObservation, AutoVerdict, FallbackDuties, HostAuto, abort_sentence,
    fallback_sentence, wire_percent,
};
use crate::snapshot::{WIRE_ENTRIES_PER_TICK, lock_now, wire_tag};
use crate::source_state::SourceState;
use crate::state::{DEBUG_DRAIN_PER_TICK, STALE_MS, StateTracker, build_note};
use crate::wire_ops::{
    DissectOutcome, InjectOutcome, ReplayGateOutcome, ReplayOutcome, ReplayUnit, SERIAL_TRANSPORT,
    dissect_fields, dissect_link_closed_reason, hex_bytes, inject_detail,
    inject_link_closed_reason, probe_checksum_report, probe_premise_false_reason, replay_detail,
    replay_gates, replay_link_closed_reason, seq_spent_reason, wire_index_unavailable,
};
use bypass_core::client::UsbIdentity;

/// The host's control-frame resend period, ms — the host half of the firmware's control
/// lease pair.
///
/// Four times this value is the firmware's `BYPASS_CTRL_TIMEOUT_MS`; the 4:1 product is a
/// host-side choice and is pinned by [`HOST_CTRL_TIMEOUT_MS`]'s compile-time gate, the
/// same way `quality.rs::HOST_CTRL_TIMEOUT_MS` pinned it in the debug station.
pub const HEARTBEAT_MS: u64 = 500;

/// The board's control lease, ms. Kept here with the compile-time 4:1 gate so a change to
/// one number cannot ship without the other: the old `quality.rs` stated the same relation
/// as `assert!(HOST_CTRL_TIMEOUT_MS == 4 * crate::serial_link::HEARTBEAT_MS)`.
pub const HOST_CTRL_TIMEOUT_MS: u64 = 2000;
const _: () = assert!(HOST_CTRL_TIMEOUT_MS == 4 * HEARTBEAT_MS);

/// The `heartbeat.reason` values, spelled once. The set is closed: `running=false` always
/// carries exactly one of these, `running=true` always carries `null`.
///
/// Ladder order: `link_closed` > `no_command_yet` > `handed_over` > `not_armed` >
/// `latched` > `auto_aborted` > `suspended_selftest`.
pub(crate) const HB_REASON_NO_COMMAND: &str = "no_command_yet";
pub(crate) const HB_REASON_SUSPENDED: &str = "suspended_selftest";
pub(crate) const HB_REASON_LINK_CLOSED: &str = "link_closed";
pub(crate) const HB_REASON_LATCHED: &str = "latched";
pub(crate) const HB_REASON_HANDED_OVER: &str = "handed_over";
pub(crate) const HB_REASON_NOT_ARMED: &str = "not_armed";
/// M4-S4: auto stopped and the 500 ms re-send must stay silent, so the board's own lease /
/// fallback takes over. This is a new **value** of the existing `heartbeat.reason` key, not
/// a new tick key. The UI can render it as an unknown reason until S5 adds the i18n string.
pub(crate) const HB_REASON_AUTO_ABORTED: &str = "auto_aborted";

/// The switch byte of a **stop-hold** renewal. Duties stay exactly zero (the frame is built from
/// the operator's all-stop), but `switches=0x07` makes the frame not the whole-byte-zero all-stop
/// shape, so the firmware's `frame_is_all_stop()` can never read it as a latch clearance. It is the
/// lease-renewal substitute used when the latch is unreadable (HB-7 amendment, R-A5): withholding
/// every frame lets the 2 s lease re-apply `20/20/10 + 0x07` and reverse a successful stop.
pub(crate) const STOP_HOLD_SWITCHES: u8 = 0x07;

/// The exact refusal `apply_scripted` answers when an operator all-stop (or `stop_run`) landed
/// after the run captured its epoch. `quality_run` compares this sentence verbatim, so the run
/// reports `all-stop-observed` instead of a generic write failure.
pub(crate) const SCRIPTED_STOP_REFUSAL: &str = "脚本帧被拒绝（all-stop-observed）：操作员的全停/清锁存或 stop_run 已在本轮开始后发生；\
     本帧没有写出，service run 必须在下一帧之前停手。";

/// Where a heartbeat candidate came from. The 500 ms pump may only re-send the frame while its
/// originating mode/input still exists; a stale auto or scripted duty must never be renewed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommandOrigin {
    /// An operator write with no live feed component (apply, clear_latch, replay, all-stop).
    /// Renewable verbatim.
    Operator,
    /// An operator apply that was synthesized with a live feed component. Renewable only while
    /// the ladder still offers a non-zero component (R-A9): if the source dies or the mix falls
    /// to zero, the old post-mix duty stops being renewed and the board's lease takes over.
    Composed,
    /// A `run_bench` scripted frame, stamped with the stop epoch it was written in. `stop_run`
    /// (and any operator all-stop) advances the epoch, so the cancelled frame is never renewed
    /// (R-A1/R-A2).
    Scripted(u64),
    /// A host-auto frame. Never renewable: auto renews its own lease at 20 Hz while it runs, and
    /// a halted/disarmed auto must fall back to the board's lease instead of a stale duty
    /// (R-A3). An explicit operator write is required to restore a renewable candidate.
    Auto,
}

/// `armed` and `released` both true is a self-contradictory registration. Ported verbatim
/// from the debug station's `link::ARMED_AND_RELEASED_REFUSAL`; this is its one home here, and
/// the command gate forwards it to the page unchanged.
pub(crate) const ARMED_AND_RELEASED_REFUSAL: &str = "armed 与 released 同时为真是一个自相矛盾的登记：既声明\"本机直控已武装\"（armed=true），\
     又声明\"本机已交还控制权\"（released=true）。没有任何一对值能同时为真，所以这一对没有被存储；\
     要交还，请先把 armed 置为 false，再置 released=true。";

/// Refusal for a `connect` while a handle is already installed. One function for the pre-open
/// check, the post-open race check and the command gate's own pre-check, so the three answers
/// cannot drift. `pub(crate)` because `control.rs` asks the same question before it opens
/// anything (and must word the "already connected" refusal identically).
pub(crate) fn already_connected_refusal(port: &str) -> String {
    format!(
        "已连接（port={port}）：再次 connect 被拒绝，本机不会为同一个会话开第二个句柄。\
         要换口，请先 disconnect；一次失败的换口不会清掉现有句柄，心跳也不会因此停。"
    )
}

/// What a control handle can say about the session it holds. Three-valued on purpose: an
/// implementation that cannot answer (the debug fixture has a simulated session, not a port) must
/// not be read as "closed", because the command gate uses this answer to decide whether a finished
/// open is still the connection the handle holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SessionProbe {
    /// The handle holds an open session on this port.
    Open(String),
    /// The handle holds no session at all.
    Closed,
    /// This implementation cannot answer.
    Unknown,
}

/// The liveness rule [`SerialIo::service`] applies, pure so it can be pinned without a port:
/// a handle whose reader thread has stopped is not a link, so the heartbeat must stop and the
/// handle must be dropped.
fn link_should_close(alive: bool) -> bool {
    !alive
}

/// The stale-alive rule, pure: how long the newest frame has been silent, when that is longer than
/// the board's control lease ([`HOST_CTRL_TIMEOUT_MS`]).
///
/// A reader thread that is still running says the *port* exists, not that the board is talking.
/// Past the lease window the board is either wedged or the Rx path is gone, and a heartbeat sent
/// into that link renews a lease this host can no longer observe — the exact failure the lease
/// exists to prevent. `None` (no frame has ever arrived) is **not** judged here: a freshly opened
/// link has to be given its window, and a board that never answers at all is a separate residual
/// (`service` only closes a link whose newest frame it can date).
fn silent_for(age_ms: Option<u64>) -> Option<u64> {
    age_ms.filter(|age| *age > HOST_CTRL_TIMEOUT_MS)
}

/// `link.error` when `service` closes a handle whose reader thread is alive but whose telemetry has
/// not advanced within the board's own lease window.
const STALE_LINK_REFUSAL: &str = "链路已关闭：串口读线程仍活着，但 telemetry 已超过板侧 2 s 租约窗口没有更新——本机无法再确认板子在收，\
     继续按 500 ms 重发只是对一条读不回来的链路续租。本机已释放句柄并停发心跳；要恢复，请重新 connect。";

/// `link.error` when `service` closes a handle whose reader thread has stopped.
const DEAD_LINK_REFUSAL: &str = "链路已关闭：串口读线程停止（link.alive=false），本机已释放句柄并停发心跳；\
     板侧租约 2 s 内自行回退到安全档。要恢复，请重新 connect。";

/// The closed set of reasons this engine's belief can hold a write. The wire-visible words stay
/// [`HB_REASON_HANDED_OVER`] / [`HB_REASON_NOT_ARMED`]; this enum exists so the write paths match
/// on a type the compiler can check, and a third hold reason cannot fall through a `_` arm and be
/// reported as "not armed".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AuthorityHold {
    HandedOver,
    NotArmed,
}

impl AuthorityHold {
    /// The `heartbeat.reason` word for this hold — the same string the payload carries.
    pub(crate) fn word(self) -> &'static str {
        match self {
            AuthorityHold::HandedOver => HB_REASON_HANDED_OVER,
            AuthorityHold::NotArmed => HB_REASON_NOT_ARMED,
        }
    }
}

/// Whether this engine's control-authority belief holds back a write, as the one word that
/// says why. `Some(word)` means "write nothing"; `None` means the belief permits writing.
///
/// The engine's own write paths use [`heartbeat_hold`] and [`held_reason_for`] (the enum form);
/// this string form remains the shared projection contract the debug fixture consumes.
pub(crate) fn heartbeat_authority_reason(armed: bool, released: bool) -> Option<&'static str> {
    heartbeat_hold(armed, released).map(AuthorityHold::word)
}

/// The same verdict as a closed enum. `released` outranks `armed == false`, exactly as the word
/// ladder does.
pub(crate) fn heartbeat_hold(armed: bool, released: bool) -> Option<AuthorityHold> {
    if released {
        Some(AuthorityHold::HandedOver)
    } else if !armed {
        Some(AuthorityHold::NotArmed)
    } else {
        None
    }
}

/// Whether a frame carries the bit3 self-test request, in either spelling. `pub(crate)` because the
/// debug fixture runs the same predicate; the spelling must not fork between the two engines.
pub(crate) fn carries_selftest_bit(cmd: &CommandDto) -> bool {
    cmd.self_test || (cmd.switches & command::SWITCH_SELFTEST) != 0
}

/// HB-7's latch verdict: does the frame this heartbeat is about to re-send put the board's
/// latch at risk?
///
/// `latch` is what this engine can actually know — `Some(true)` latched, `Some(false)`
/// positively clear, `None` never answered (no telemetry snapshot yet, which is not a
/// clean bill of health). The hazard is frame-shape specific: only the whole-byte-zero
/// all-stop shape is the board's latch clearance, so only that shape is withheld.
///
/// HB-7 amendment (R-A5): only a **reported** latch (`Some(true)`) suspends. An unreadable
/// latch keeps the all-stop shape withheld, but the pump renews the stop with
/// [`stop_hold_frame`] (`0/0/0 + 0x07`) instead of going silent — silence lets the 2 s lease
/// re-apply `20/20/10 + 0x07` and reverse a stop the operator successfully sent.
pub(crate) fn heartbeat_latch_suspends(latch: Option<bool>, pending: Option<&CommandDto>) -> bool {
    latch == Some(true) && matches!(pending, Some(frame) if command::is_all_stop(frame))
}

/// The non-clearing lease-renewal frame for an all-stop whose latch is unreadable: the operator's
/// three zero duties verbatim, only the seq advanced, and the switch byte closed to `0x07` so the
/// firmware cannot mistake it for the all-stop clearance gesture.
pub(crate) fn stop_hold_frame(stop: &CommandDto, next_seq: u8) -> CommandDto {
    CommandDto {
        seq: next_seq,
        switches: STOP_HOLD_SWITCHES,
        ..*stop
    }
}

/// Verdict of [`heartbeat_plan`]: what the next heartbeat frame is, or why there is none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HeartbeatPlan {
    /// Nothing legal has been written out this session — there is no frame to re-send.
    NotCommanded,
    /// The owed frame is the all-stop shape while the latch is reported or unreadable.
    Latched,
    /// The last legal frame carries bit3, so the heartbeat is suspended.
    Suspended,
    /// A re-send was due, but the downlink gate refused the candidate frame.
    Refused(String),
    /// The frame to write: the last legal command with only the seq advanced.
    Send(CommandDto),
}

/// The heartbeat frame decision, pure. Both the pump and its tests call this one function.
pub(crate) fn heartbeat_plan(
    last_command: Option<CommandDto>,
    latched: bool,
    next_seq: u8,
) -> HeartbeatPlan {
    let Some(last) = last_command else {
        return HeartbeatPlan::NotCommanded;
    };
    if latched {
        return HeartbeatPlan::Latched;
    }
    if carries_selftest_bit(&last) {
        return HeartbeatPlan::Suspended;
    }
    let candidate = CommandDto {
        seq: next_seq,
        ..last
    };
    if let Err(reason) = command::validate(&candidate) {
        HeartbeatPlan::Refused(reason)
    } else {
        HeartbeatPlan::Send(candidate)
    }
}

/// The `heartbeat` object's projection of the session facts, called by the one pump so the
/// payload and the actual write cannot disagree.
pub(crate) fn build_heartbeat_dto_with_authority(
    link_open: bool,
    last_command: Option<CommandDto>,
    latched: bool,
    sent: u64,
    age_ms: Option<u64>,
    armed: bool,
    released: bool,
) -> HeartbeatDto {
    build_heartbeat_dto_with_authority_and_auto(
        link_open,
        last_command,
        latched,
        sent,
        age_ms,
        armed,
        released,
        false,
    )
}

/// The same ladder plus M4-S4's auto hold. A stopped auto run deliberately stops renewing
/// the lease, so the projection must say `auto_aborted` instead of `running=true`; the
/// structural and belief reasons still outrank it, and a latched board keeps the more
/// specific `latched` word.
pub(crate) fn build_heartbeat_dto_with_authority_and_auto(
    link_open: bool,
    last_command: Option<CommandDto>,
    latched: bool,
    sent: u64,
    age_ms: Option<u64>,
    armed: bool,
    released: bool,
    auto_aborted: bool,
) -> HeartbeatDto {
    let held = heartbeat_authority_reason(armed, released);
    let (running, reason): (bool, Option<&'static str>) = if !link_open {
        (false, Some(HB_REASON_LINK_CLOSED))
    } else {
        match last_command {
            None => (false, Some(HB_REASON_NO_COMMAND)),
            Some(cmd) => match (held, latched, carries_selftest_bit(&cmd), auto_aborted) {
                (Some(word), _, _, _) => (false, Some(word)),
                (None, true, _, _) => (false, Some(HB_REASON_LATCHED)),
                (None, false, true, _) => (false, Some(HB_REASON_SUSPENDED)),
                (None, false, false, true) => (false, Some(HB_REASON_AUTO_ABORTED)),
                (None, false, false, false) => (true, None),
            },
        }
    };
    HeartbeatDto {
        expected_ms: HEARTBEAT_MS,
        sent,
        age_ms,
        running,
        reason: reason.map(str::to_string),
    }
}

/// The same ladder with the belief arm silent — test-only, exactly as the debug station
/// gated it once both production engines passed a belief. The delegation has one
/// implementation; `the_heartbeat_ladder_names_the_belief_…` pins that it cannot move a
/// verdict on inputs where the belief permits writing.
#[cfg(test)]
fn build_heartbeat_dto(
    link_open: bool,
    last_command: Option<CommandDto>,
    latched: bool,
    sent: u64,
    age_ms: Option<u64>,
) -> HeartbeatDto {
    build_heartbeat_dto_with_authority(link_open, last_command, latched, sent, age_ms, true, false)
}

/// The LEASE clock after one heartbeat write, pure: it renews on a write that put bytes on
/// the wire and on nothing else. A failed write keeps the previous stamp, so `age_ms`
/// keeps ageing instead of resetting to 0 (#113①).
fn heartbeat_stamp(write_ok: bool, previous: Option<Instant>) -> Option<Instant> {
    if write_ok {
        Some(Instant::now())
    } else {
        previous
    }
}

/// The subset of `BypassClient` this engine uses, as one object-safe surface.
///
/// Production is `BypassClient` itself (the `impl` below is one delegation per method and no
/// policy at all), so this is not a second engine: it has no plan, no store, no default and no
/// veto. It exists so a test can stand in for an open port — a reader thread that has stopped, a
/// frame that has aged, a write that fails, a ring with two units — none of which `cargo test`
/// could otherwise reach, because opening a real port is not a test-time capability. Without it
/// the projection's `alive` wiring, the closed-handle body and the apply echo would only be
/// pinned by scanning source text, which a mutation can satisfy.
pub(crate) trait SessionClient: Send + Sync {
    fn link_alive(&self) -> bool;
    fn get_telemetry(&self) -> Option<TelemetrySnapshot>;
    fn device(&self) -> Option<bypass_core::device::Device> {
        None
    }
    fn confirm_legacy(&self) -> bool {
        false
    }
    fn set_legacy_manual_override(&self, active: bool) -> bool {
        !active
    }
    fn legacy_manual_override(&self) -> bool {
        false
    }
    fn drain_board_frames(&self) -> Vec<bypass_core::device::BoardRx> {
        Vec::new()
    }
    fn send_board_request(
        &self,
        _request: &bypass_core::protocol::v2::message::HostRequest,
        _nonce: u64,
        _session: u64,
        _seq: u32,
    ) -> Result<(), String> {
        Err("USB CDC v2.0 transport not available".into())
    }
    /// The library's error text, unchanged (`BypassError`'s own `Display`), so a test that fails a
    /// write produces the same sentence a real driver failure does.
    fn send_control_flushed(&self, packet: &ControlPacket) -> Result<(), String>;
    fn send_rejected_all_stop_frame(&self, seq: u8) -> Result<SentFrame, String>;
    fn wire_entry_at(&self, index: u64) -> Option<WireEntry>;
    /// The tap's total **and** its newest `limit` units from one lock acquisition.
    fn wire_tail(&self, limit: usize) -> WireTail;
    fn stats(&self) -> TransceiverStats;
    fn drain_debug(&self, max: usize) -> Vec<String>;
    fn debug_lines_evicted(&self) -> u64;
}

impl SessionClient for BypassClient {
    fn link_alive(&self) -> bool {
        BypassClient::link_alive(self)
    }

    fn get_telemetry(&self) -> Option<TelemetrySnapshot> {
        BypassClient::get_telemetry(self)
    }

    fn device(&self) -> Option<bypass_core::device::Device> {
        Some(BypassClient::device(self))
    }

    fn confirm_legacy(&self) -> bool {
        BypassClient::confirm_legacy(self)
    }

    fn set_legacy_manual_override(&self, active: bool) -> bool {
        BypassClient::set_legacy_manual_override(self, active)
    }

    fn legacy_manual_override(&self) -> bool {
        BypassClient::legacy_manual_override(self)
    }

    fn drain_board_frames(&self) -> Vec<bypass_core::device::BoardRx> {
        self.drain_v2_frames()
    }

    fn send_board_request(
        &self,
        request: &bypass_core::protocol::v2::message::HostRequest,
        nonce: u64,
        session: u64,
        seq: u32,
    ) -> Result<(), String> {
        self.send_v2(request, nonce, session, seq)
            .map_err(|err| err.to_string())
    }

    fn send_control_flushed(&self, packet: &ControlPacket) -> Result<(), String> {
        BypassClient::send_control_flushed(self, packet).map_err(|err| err.to_string())
    }

    fn send_rejected_all_stop_frame(&self, seq: u8) -> Result<SentFrame, String> {
        BypassClient::send_rejected_all_stop_frame(self, seq).map_err(|err| err.to_string())
    }

    fn wire_entry_at(&self, index: u64) -> Option<WireEntry> {
        BypassClient::wire_entry_at(self, index)
    }

    fn wire_tail(&self, limit: usize) -> WireTail {
        BypassClient::wire_tail(self, limit)
    }

    fn stats(&self) -> TransceiverStats {
        BypassClient::stats(self)
    }

    fn drain_debug(&self, max: usize) -> Vec<String> {
        BypassClient::drain_debug(self, max)
    }

    fn debug_lines_evicted(&self) -> u64 {
        BypassClient::debug_lines_evicted(self)
    }
}

/// The one door from this engine to a real driver. `BypassClient::open` is called here and
/// nowhere else, so the type-erasing wrap a test needs is the same statement production runs, and
/// the open still happens outside every lock (`SerialIo::connect` calls this before it re-takes
/// the session mutex).
fn open_session(port: &str, baud: u32) -> Result<Arc<dyn SessionClient>, String> {
    BypassClient::open(port, baud)
        .map(|client| {
            client.require_device_detection();
            Arc::new(client) as Arc<dyn SessionClient>
        })
        .map_err(|err| err.to_string())
}

/// The serial engine as `AppState` sees it: a handle to the I/O side plus the shared source
/// snapshot holder. `tick` is a projection and nothing else.
pub struct SerialLink {
    io: Arc<SerialIo>,
}

impl SerialLink {
    pub fn new() -> Self {
        Self::with_source_state(SourceState::new())
    }

    /// Point this engine at a snapshot holder somebody else is writing. The engine holds the
    /// same handle the fixture holds, so the object is decided by its publisher and not by
    /// which engine happens to be running. Memory-only feed state: a direct constructor never
    /// touches the operator's D5 file.
    pub fn with_source_state(source_state: Arc<SourceState>) -> Self {
        Self::with_source_state_and_feed(source_state, PersistedFeed::default())
    }

    /// The shell's constructor (D5): seed the feed run from the denominator a previous run
    /// stored. `active` stays `false` because the switch is never persisted.
    pub(crate) fn with_source_state_and_feed(
        source_state: Arc<SourceState>,
        persisted: PersistedFeed,
    ) -> Self {
        Self {
            io: SerialIo::with_persisted_feed(source_state, persisted),
        }
    }

    /// The handle the command gate uses, so `connect` / `apply` / `set_authority` and the three
    /// byte ops do their I/O outside `AppState::engine`. `AppState` caches it at construction.
    pub fn io(&self) -> Arc<SerialIo> {
        Arc::clone(&self.io)
    }

    /// Test-only convenience: `disconnect` through the I/O handle.
    #[cfg(test)]
    pub(crate) fn disconnect(&self) {
        self.io.disconnect()
    }
}

impl Default for SerialLink {
    fn default() -> Self {
        Self::new()
    }
}

impl LinkSource for SerialLink {
    fn engine(&self) -> Engine {
        Engine::Serial
    }

    fn tick(&mut self) -> TickDto {
        // The source plane's answer, already gated on `live` and on its own age. `None` here
        // means "no measurement this tick", never 0 W.
        let live_power_w = self.io.source_state.feed_input_w();
        // One bounded ladder step under the feed mutex only — the session lock is deliberately
        // not taken on this path, so a parked driver cannot stretch the engine lock.
        let feedforward = lock_now(&self.io.feed).advance(live_power_w);
        let projection = lock_now(&self.io.projection).clone();
        TickDto {
            engine: Engine::Serial,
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
        lock_now(&self.io.projection)
            .telemetry
            .as_ref()
            .map(|telemetry| telemetry.oc_latched)
    }

    /// The two settings have a second entry here so an engine object and the port handle
    /// (`SerialIo`, the one the command gate uses) cannot hold two different beliefs: this
    /// delegates to the same session fields. An engine that binds neither answers with the
    /// trait's refusal, never with a nod.
    fn set_authority(&mut self, armed: bool, released: bool) -> Result<(), String> {
        self.io.set_authority(armed, released)
    }

    fn set_feedforward(&mut self, active: bool, max_power_w: Option<f32>) -> Result<(), String> {
        self.io.set_feedforward(active, max_power_w)
    }

    /// The component this tick's ladder offers, read from the same feed state the command gate
    /// writes. `None` covers all three refusals: the operator's switch is off, the tick produced
    /// no measurement, or one branch is missing — never a partial application.
    fn feed_mix(&self) -> Option<command::FeedMix> {
        self.io.feed_mix()
    }

    fn serial_io(&self) -> Option<Arc<SerialIo>> {
        Some(Arc::clone(&self.io))
    }
}

/// The feed-forward run state both engines step: the operator's two slots plus the ladder and
/// the clock it is stepped on.
///
/// It lives behind its own mutex on the I/O handle, **not** on [`Session`], so `tick` can step it
/// without touching the session lock (the M2 lock-boundary case pins that). One writer —
/// [`SerialIo::set_feedforward`] / the fixture's setter — publishes the pair; `tick` is the only
/// stepper, and the two boundary helpers forget the clock stamp without clearing the filter.
pub(crate) struct FeedRun {
    /// The operator's switch. Off keeps computing and projecting, and refuses the byte.
    ff_active: bool,
    /// The operator's denominator; `None` is a stated absence, never 700.
    ff_max_power_w: Option<f32>,
    feed: FeedLadder,
    feed_clock: FeedClock,
    /// D5: whether an accepted setting is written to disk. Tests and direct constructors are
    /// memory-only; the shell's engine is seeded by [`PersistedFeed::load`].
    persistence: Option<FeedStorage>,
}

impl FeedRun {
    /// The shipping shape: a measured clock with no observed step yet, memory-only until the
    /// shell seeds it (D5).
    pub(crate) const fn measured() -> Self {
        Self {
            ff_active: false,
            ff_max_power_w: None,
            feed: FeedLadder::fresh(),
            feed_clock: FeedClock::measured(),
            persistence: None,
        }
    }

    /// The shell's shape: the measured clock plus the denominator (and persistence ownership)
    /// a previous run left behind. The switch starts off because `active` is never persisted.
    pub(crate) fn persisted(persisted: PersistedFeed) -> Self {
        Self {
            ff_active: false,
            ff_max_power_w: persisted.denominator,
            feed: FeedLadder::fresh(),
            feed_clock: FeedClock::measured(),
            persistence: persisted.storage,
        }
    }

    /// The fixture shell's shape: a stated beat plus the stored denominator and D5 ownership.
    pub(crate) fn stated_with(dt_s: f64, persisted: PersistedFeed) -> Self {
        Self {
            ff_active: false,
            ff_max_power_w: persisted.denominator,
            feed: FeedLadder::fresh(),
            feed_clock: FeedClock::fixed(dt_s),
            persistence: persisted.storage,
        }
    }

    /// Where an accepted setting must be persisted, or `None` when this run is memory-only.
    /// Cloned out under the feed lock and used **after** it is released: the save is disk I/O and
    /// must never sit between the tick's ladder step and the feed mutex.
    pub(crate) fn persistence(&self) -> Option<FeedStorage> {
        self.persistence.clone()
    }

    /// Store the operator's pair verbatim. No byte, no computed slot: the next step projects.
    /// The caller has already persisted the denominator (see [`FeedRun::persistence`]).
    pub(crate) fn store(&mut self, active: bool, max_power_w: Option<f32>) {
        if self.ff_max_power_w != max_power_w {
            // A setting may change between the ladder tick and the next control write.
            // Recalculate the branches without advancing the power filter.
            if let Some(input) = self.feed.slots().0 {
                self.feed.step(Some(input), max_power_w, 0.0);
            }
        }
        self.ff_active = active;
        self.ff_max_power_w = max_power_w;
    }

    /// The pair as stored, for the command gate's tests and the fixture's existing seam.
    #[cfg(test)]
    pub(crate) fn parameters(&self) -> (bool, Option<f32>) {
        (self.ff_active, self.ff_max_power_w)
    }

    /// One tick of the ladder: measure this step's elapsed time, step the filter, project the
    /// seven-key object. `live_power_w` is `SourceState::feed_input_w()` — already gated on
    /// `live` and on the 2500 ms age bound — so this can report an absence but never invent a
    /// number. P0-A: an absence is projected as the inert object (`active=false`, six `null`s)
    /// and decays the filter toward 0 W inside `FeedLadder::step`; the operator's stored pair is
    /// untouched and reappears on the next tick that carries a fresh input.
    pub(crate) fn advance(&mut self, live_power_w: Option<f32>) -> FeedforwardDto {
        let dt_s = self.feed_clock.dt_at(Instant::now());
        self.feed.step(live_power_w, self.ff_max_power_w, dt_s);
        self.feed.dto(self.ff_active, self.ff_max_power_w)
    }

    /// The component this tick's outputs offer, if the switch is on and both branches exist.
    pub(crate) fn mix(&self) -> Option<command::FeedMix> {
        self.feed.mix(self.ff_active)
    }

    /// A session boundary forgets the observed interval; the ladder and both operator slots
    /// deliberately survive it.
    pub(crate) fn invalidate_clock(&mut self) {
        self.feed_clock.invalidate();
    }
}

/// The I/O side. The session mutex belongs to `service` and the command methods; `tick` touches
/// only [`SerialIo::feed`] and [`SerialIo::projection`].
pub struct SerialIo {
    source_state: Arc<SourceState>,
    session: Mutex<Session>,
    feed: Mutex<FeedRun>,
    projection: Mutex<SerialProjection>,
    /// Monotonic stop epoch. Advanced by `stop_run` and by every operator all-stop/clear_latch
    /// request (and readable lock-free), so a scripted frame can prove under the session lock
    /// that no stop happened since its run began (R-A1/R-A2), and the heartbeat can refuse to
    /// renew a scripted candidate written in an older epoch.
    stop_epoch: AtomicU64,
}

/// Which write path raised the session's [`SessionError`].
///
/// One text field with no provenance was the review's finding: a successful heartbeat erased a
/// `replay`/`inject_bad_ctrl` refusal nobody had answered, and the operator's only record of "this
/// frame was refused" disappeared with the next 500 ms re-send. A successful write may only clear
/// the driver errors it proves passed ([`ErrorClass::Io`]) and its own path's previous failure.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ErrorClass {
    /// A driver/link failure (a failed `open`, a failed write). The next successful write is proof
    /// it passed, so any write path may clear it.
    Io,
    /// `apply`'s own refusal or failure.
    Apply,
    /// `replay`'s own refusal (one of the six gates) or failure.
    Replay,
    /// `inject_bad_ctrl`'s own refusal or failure.
    Inject,
    /// Host auto's abort reason. A manual `apply` success is the operator taking over, so it
    /// settles this class; a heartbeat success never does (auto's heartbeat is suspended).
    Auto,
}

/// The session's one operator-facing error, with the path that raised it.
#[derive(Clone, Debug)]
struct SessionError {
    text: String,
    class: ErrorClass,
}

impl SessionError {
    fn new(class: ErrorClass, text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            class,
        }
    }

    fn io(text: impl Into<String>) -> Self {
        Self::new(ErrorClass::Io, text)
    }
}

#[derive(Clone)]
struct Reconnect {
    identity: UsbIdentity,
    baud: u32,
    started: Instant,
    due: Instant,
    remaining: u8,
}

struct Session {
    /// `None` while closed. Dropping it closes the port (the library's reader thread stops
    /// in `SerialTransceiver::Drop`).
    client: Option<Arc<dyn SessionClient>>,
    usb_identity: Option<UsbIdentity>,
    reconnect: Option<Reconnect>,
    board: crate::board::BoardSession,
    port: String,
    baud: u32,
    error: Option<SessionError>,
    last_command: Option<CommandDto>,
    /// Where `last_command` came from. The heartbeat candidate may only be renewed while this
    /// origin's mode/input still exists (see [`CommandOrigin`]).
    last_origin: CommandOrigin,
    /// The operator's all-stop frame whose write failed and which has therefore NOT reached the
    /// board yet. `pump_heartbeat` sends it ahead of the ordinary re-send and exempts exactly
    /// this frame from HB-7, because a stop the operator pressed must not be withheld by the
    /// latch rule. Cleared by the next successful write or by any session boundary.
    pending_stop: Option<CommandDto>,
    /// The readback watermark: `frame_index` just before the command under evaluation was
    /// written. A heartbeat that only advances `seq` keeps the command's existing watermark.
    command_frame_index: Option<u64>,
    readback: crate::readback::LegacyReadback,
    state: StateTracker,
    last_wire_index: Option<u64>,
    wire_total_seen: u64,
    wire_missed: u64,
    wire_units_none: u64,
    /// One outbound seq tally per session (`apply` adopts the operator's seq; the heartbeat
    /// allocates a continuation).
    last_seq: Option<u8>,
    hb_sent: u64,
    /// Lease clock: last XOR-legal write whose bytes actually left.
    hb_last_valid_tx: Option<Instant>,
    /// Cadence clock: last heartbeat ATTEMPT, successful or not.
    hb_last_tx_attempt: Option<Instant>,
    /// Belief, not a board fact; deliberately NOT cleared by connect/disconnect.
    authority_armed: bool,
    authority_released: bool,
    authority_change_at: Option<Instant>,
    /// M4-S4: the host auto run, its controller and the heartbeat hold. Session-scoped: a new
    /// port handle starts off, and no field here is persisted.
    auto: HostAuto,
}

#[derive(Clone)]
struct SerialProjection {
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

/// Project the belief exactly as the session holds it against the evidence this tick can see.
///
/// `change_at` is the host's own [`Instant`] and `last_change_age_ms` is `None` until a belief was
/// ever changed (rendered `null`), never `0`. The ownership channels and the readback leg come from
/// the same frame the payload shows, so the panel and the verdict cannot read different numbers.
fn authority_projection(
    session: &Session,
    telemetry: Option<&TelemetryDto>,
    state: Option<&StateDto>,
) -> AuthorityDto {
    projected_authority(
        session.authority_armed,
        session.authority_released,
        session.authority_change_at,
        telemetry,
        state,
        session.last_command,
        session.command_frame_index,
    )
}

impl SerialProjection {
    /// A closed link still projects the session facts the old engine projected: no
    /// telemetry, no wire, the last `command` (cleared by `disconnect`), the heartbeat's
    /// lease age, and the session counters. Building it from the empty default instead
    /// would advertise a lease nothing renewed and hide the age of the last real write.
    fn closed_for(session: &Session) -> Self {
        let (state, rx_state_lines, state_line_fragments) = session.state.snapshot();
        let authority = authority_projection(session, None, state.as_ref());
        Self {
            link: LinkDto {
                open: false,
                port: session.port.clone(),
                baud: session.baud,
                alive: false,
                stale: false,
                error: session.error_text(),
                heartbeat: build_heartbeat_dto_with_authority(
                    false,
                    session.last_command,
                    false,
                    session.hb_sent,
                    session
                        .hb_last_valid_tx
                        .map(|at| at.elapsed().as_millis() as u64),
                    session.authority_armed,
                    session.authority_released,
                ),
            },
            telemetry: None,
            state,
            counters: CountersDto {
                rx_state_lines,
                state_line_fragments,
                wire_units_none: session.wire_units_none,
                ..CountersDto::default()
            },
            debug: Vec::new(),
            command: session.last_command,
            wire: WireDto {
                capacity: WIRE_RING_CAPACITY,
                total: 0,
                missed: 0,
                entries: Vec::new(),
            },
            note: NoteDto::default(),
            authority,
        }
    }

    /// The first projection after a successful `connect`, before the first service read:
    /// the link is open, but no frame has arrived and no command has been written.
    fn open_empty(session: &Session) -> Self {
        Self {
            link: LinkDto {
                open: true,
                port: session.port.clone(),
                baud: session.baud,
                alive: session
                    .client
                    .as_ref()
                    .map_or(false, |client| client.link_alive()),
                stale: false,
                error: None,
                heartbeat: build_heartbeat_dto_with_authority(
                    true,
                    None,
                    false,
                    0,
                    None,
                    session.authority_armed,
                    session.authority_released,
                ),
            },
            telemetry: None,
            state: None,
            counters: CountersDto::default(),
            debug: Vec::new(),
            command: None,
            wire: WireDto {
                capacity: WIRE_RING_CAPACITY,
                total: 0,
                missed: 0,
                entries: Vec::new(),
            },
            note: NoteDto::default(),
            authority: authority_projection(session, None, None),
        }
    }
}

/// Refuse a present `max_power_w` that the M3 normalization could not divide by. `None` is a
/// stated absence and stays legal; a present value must be finite and strictly positive. One
/// sentence for the command gate and the engine, so the two cannot word the refusal differently.
pub(crate) fn feed_max_power_refusal(max_power_w: Option<f32>) -> Option<String> {
    let value = max_power_w?;
    if value.is_finite() && value > 0.0 {
        return None;
    }
    Some(format!(
        "max_power_w={value} 被拒绝：归一化会以它为分母，只接受有限且 > 0 的瓦数。\
         要表示\"未设定\"请传 null（None），不要传 0、负数、inf 或 NaN。"
    ))
}

/// What one `apply` call settled on. Kept apart from the message so only a real send failure can
/// arm the pending-stop retry: a closed link or a held belief is not a stop that failed to leave.
enum ApplyOutcome {
    Sent {
        echo: CommandDto,
        watermark: Option<u64>,
    },
    Refused(String),
    WriteFailed(String),
}

/// The error a failed write answers with. An all-stop gets its own sentence: it must say out loud
/// that the stop was NOT sent, what was kept for retry, and which states must hold for the retry
/// to go out. Everything else keeps the library's own text.
fn send_failure_message(cmd: &CommandDto, err: &str) -> String {
    if command::is_all_stop(cmd) {
        format!(
            "全停未发送：{err}。这条 0/0/0 + switches=0x00 帧已记为待发，心跳会在下一个周期优先重发它\
             （该帧豁免锁存闸门：锁存未知或已锁存也照发）。要让它真正出去，需要 link.open=true、\
             link.alive=true，且心跳未被信念停发（authority.armed=true 且 released=false）；\
             在这条帧写出之前，执行器没有收到这次停止请求。"
        )
    } else {
        err.to_string()
    }
}

#[cfg(windows)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FirmwareTarget {
    pub port: String,
    pub hello: bypass_core::protocol::v2::message::Hello,
    pub info: bypass_core::protocol::v2::message::FirmwareInfo,
}

impl SerialIo {
    #[cfg(windows)]
    pub fn firmware_target(&self) -> Result<Option<FirmwareTarget>, String> {
        use bypass_core::device::Device;
        let mut session = lock_now(&self.session);
        let client = session.client.as_ref().ok_or("firmware_connect_v2")?;
        let Some(Device::V2(hello)) = client.device() else {
            return Err("firmware_connect_v2".into());
        };
        if !client.link_alive() || !session.board.matches_hello(hello) {
            return Ok(None);
        }
        Ok(session.board.probe_firmware()?.map(|info| FirmwareTarget {
            port: session.port.clone(),
            hello,
            info,
        }))
    }

    #[cfg(windows)]
    pub fn check_firmware_stop(&self, target: &FirmwareTarget) -> Result<(), String> {
        self.with_firmware_target(target, |board| {
            board
                .can_update_firmware(Instant::now())
                .then_some(())
                .ok_or_else(|| "firmware_stop_required".into())
        })
    }

    #[cfg(windows)]
    pub fn check_firmware_intent(
        &self,
        target: &FirmwareTarget,
        context: &crate::board::BoardRequestContext,
    ) -> Result<(), String> {
        self.with_firmware_target(target, |board| {
            board.check_request_context(context, &crate::board::BoardAction::GetConfig)
        })
    }

    #[cfg(windows)]
    pub fn enter_firmware_bootsel(
        &self,
        target: &FirmwareTarget,
        context: &crate::board::BoardRequestContext,
    ) -> Result<(), String> {
        self.with_firmware_target(target, |board| {
            board.check_request_context(context, &crate::board::BoardAction::GetConfig)?;
            board.enter_bootsel(Instant::now())
        })
    }

    #[cfg(windows)]
    fn with_firmware_target(
        &self,
        target: &FirmwareTarget,
        action: impl FnOnce(&mut crate::board::BoardSession) -> Result<(), String>,
    ) -> Result<(), String> {
        use bypass_core::device::Device;
        let mut session = lock_now(&self.session);
        let client = session.client.as_ref().ok_or("firmware_device_changed")?;
        if !client.link_alive()
            || client.device() != Some(Device::V2(target.hello))
            || session.port != target.port
            || session.board.firmware(target.hello) != Some(target.info)
        {
            return Err("firmware_device_changed".into());
        }
        action(&mut session.board)
    }

    pub fn v2_telemetry_present(&self) -> bool {
        let session = lock_now(&self.session);
        let device = session.client.as_ref().and_then(|client| client.device());
        session.board.has_telemetry(device)
    }

    pub(crate) fn power_binding(&self) -> Option<crate::startup::Binding> {
        let session = lock_now(&self.session);
        let (device, profile) = session.board.power_binding(Instant::now())?;
        Some(crate::startup::Binding {
            usb: session.usb_identity.clone()?,
            baud: session.baud,
            device,
            profile,
        })
    }

    pub(crate) fn prepare_shutdown(
        &self,
        binding: &crate::startup::Binding,
    ) -> Option<crate::board::BootTicket> {
        let mut session = lock_now(&self.session);
        let now = Instant::now();
        let client = session.client.as_ref()?;
        if !client.link_alive()
            || session.usb_identity.as_ref() != Some(&binding.usb)
            || session.board.power_binding(now) != Some((binding.device, binding.profile))
        {
            return None;
        }
        session.reconnect = None;
        session.board.prepare_shutdown(now)
    }

    pub(crate) fn cancel_boot(&self) {
        lock_now(&self.session).board.stop_boot_restore("cancelled");
    }

    pub(crate) fn shutdown_confirmed(&self) -> bool {
        lock_now(&self.session).board.shutdown_confirmed()
    }

    pub(crate) fn startup_notice(&self, reason: &'static str) {
        lock_now(&self.session).board.startup_notice(reason);
    }

    pub(crate) fn restore_boot(
        &self,
        binding: &crate::startup::Binding,
        ticket: Option<&crate::board::BootTicket>,
        read_only_reason: &'static str,
    ) -> bool {
        let mut session = lock_now(&self.session);
        if session.usb_identity.as_ref() != Some(&binding.usb) {
            session.board.startup_notice("mismatch");
            return true;
        }
        if !session.board.opened() {
            return false;
        }
        if !session.board.matches_binding(binding.device, binding.profile) {
            session.board.startup_notice("mismatch");
        } else if let Some(ticket) = ticket {
            session.board.restore_on_open(ticket.clone(), Instant::now());
        } else {
            session.board.startup_notice(read_only_reason);
        }
        true
    }

    pub fn board_status(&self) -> serde_json::Value {
        let session = lock_now(&self.session);
        let device = session.client.as_ref().and_then(|client| client.device());
        session.board.status(device, Instant::now())
    }

    pub fn board_log_projection(&self) -> serde_json::Value {
        let session = lock_now(&self.session);
        let device = session.client.as_ref().and_then(|client| client.device());
        session.board.log_projection(device, Instant::now())
    }

    #[cfg(windows)]
    pub(crate) fn calibration_snapshot(&self) -> Result<serde_json::Value, String> {
        use bypass_core::device::Device;
        let mut session = lock_now(&self.session);
        let client = session.client.as_ref().ok_or("link_not_open")?;
        if !client.link_alive() {
            return Err("link_not_open".into());
        }
        let Some(Device::V2(hello)) = client.device() else {
            return Err("v2_device_required".into());
        };
        let device = Some(Device::V2(hello));
        let firmware = session.board.probe_firmware()?;
        let mut snapshot = session.board.calibration_projection(device, Instant::now(), self.stop_epoch());
        snapshot["firmware"] = firmware
            .map(|info| {
                serde_json::json!({
                    "version": info.version, "variant": info.variant.map(|variant| variant as u8),
                    "outputs_confirmed": info.outputs_confirmed,
                })
            })
            .unwrap_or(serde_json::Value::Null);
        Ok(snapshot)
    }

    #[cfg(windows)]
    pub(crate) fn calibration_confirmed_snapshot(
        &self,
        context: &crate::board::BoardRequestContext,
    ) -> Result<serde_json::Value, String> {
        use bypass_core::device::Device;
        let mut session = lock_now(&self.session);
        session
            .board
            .check_request_context(context, &crate::board::BoardAction::GetTuning)?;
        let client = session.client.as_ref().ok_or("link_not_open")?;
        if !client.link_alive() {
            return Err("link_not_open".into());
        }
        let Some(Device::V2(hello)) = client.device() else {
            return Err("v2_device_required".into());
        };
        let device = Some(Device::V2(hello));
        let firmware = session.board.probe_firmware()?;
        let mut snapshot = session.board.calibration_projection(device, Instant::now(), self.stop_epoch());
        snapshot["firmware"] = firmware
            .map(|info| {
                serde_json::json!({
                    "version": info.version, "variant": info.variant.map(|variant| variant as u8),
                    "outputs_confirmed": info.outputs_confirmed,
                })
            })
            .unwrap_or(serde_json::Value::Null);
        Ok(snapshot)
    }

    #[cfg(windows)]
    pub(crate) fn begin_calibration(
        &self,
        context: &crate::board::BoardRequestContext,
        expected: &crate::auto_calibration::Identity,
    ) -> Result<serde_json::Value, String> {
        use bypass_core::device::Device;
        let mut session = lock_now(&self.session);
        session
            .board
            .check_request_context(context, &crate::board::BoardAction::GetTuning)?;
        let client = session.client.as_ref().ok_or("link_not_open")?;
        if !client.link_alive() {
            return Err("link_not_open".into());
        }
        let Some(Device::V2(hello)) = client.device() else {
            return Err("v2_device_required".into());
        };
        let device = Some(Device::V2(hello));
        let mut snapshot = session.board.log_projection(device, Instant::now());
        let status = session.board.status(device, Instant::now());
        snapshot["intent_epoch"] = status["intent_epoch"].clone();
        snapshot["stop_epoch"] = serde_json::json!(self.stop_epoch());
        expected.check_running(&snapshot)?;
        if snapshot["intent_epoch"] != context.intent_epoch {
            return Err("stale_intent".into());
        }
        let token = session.board.begin_experiment()?;
        snapshot["experiment_token"] = serde_json::json!(token);
        snapshot["intent_epoch"] =
            session.board.status(device, Instant::now())["intent_epoch"].clone();
        Ok(snapshot)
    }

    #[cfg(windows)]
    fn check_calibration_action(
        expected: &crate::auto_calibration::Identity,
        snapshot: &serde_json::Value,
        action: &crate::board::BoardAction,
    ) -> Result<(), String> {
        use crate::board::BoardAction;
        use bypass_core::protocol::v2::message::TuneAction;

        // A failed measurement can trigger rollback. Only cleanup may proceed in that state.
        match action {
            BoardAction::SetTuning {
                operation: TuneAction::Cancel,
                ..
            }
            | BoardAction::ReleaseControl => expected.check_cleanup(snapshot),
            _ => expected.check_running(snapshot),
        }
    }

    /// Identity and request submission share the session lock. A stale experiment cannot target
    /// a replacement session even when the device serial number happens to be the same.
    #[cfg(windows)]
    pub(crate) fn calibration_request(
        &self,
        expected: &crate::auto_calibration::Identity,
        action: crate::board::BoardAction,
    ) -> Result<Option<crate::board::BoardRequestReceipt>, String> {
        use bypass_core::device::Device;
        let mut session = lock_now(&self.session);
        let client = session.client.as_ref().ok_or("link_not_open")?;
        if !client.link_alive() {
            return Err("link_not_open".into());
        }
        let Some(Device::V2(hello)) = client.device() else {
            return Err("v2_device_required".into());
        };
        let snapshot = session.board.calibration_projection(Some(Device::V2(hello)), Instant::now(), self.stop_epoch());
        expected.check_identity(&snapshot)?;
        if !session.board.experiment_active(expected.experiment_token) {
            return Err("calibration_experiment_stale".into());
        }
        Self::check_calibration_action(expected, &snapshot, &action)?;
        if matches!(action, crate::board::BoardAction::AcquireControl { .. }) {
            if expected.mode != 0
                || expected.grant_id != 0
                || snapshot["telemetry"]["mode"] != 0
                || snapshot["telemetry"]["grant_id"] != 0
                || snapshot["intent_epoch"].as_u64() != Some(expected.intent_epoch)
            {
                return Err("calibration_authority_changed".into());
            }
        }
        if matches!(
            action,
            crate::board::BoardAction::SetTuning {
                operation: bypass_core::protocol::v2::message::TuneAction::Save,
                ..
            }
        ) {
            crate::auto_calibration::check_save_state(&snapshot)?;
        }
        let token = expected.experiment_token;
        match session
            .board
            .submit_experiment(action, Instant::now(), token)
        {
            Ok(receipt) => Ok(Some(receipt)),
            Err(error) => Err(error),
        }
    }

    #[cfg(windows)]
    pub(crate) fn calibration_heat(
        &self,
        expected: &crate::auto_calibration::Identity,
        expected_current: &Option<crate::board::HeatConfig>,
        config: Option<crate::board::HeatConfig>,
        expected_epoch: u64,
    ) -> Result<(serde_json::Value, u64), String> {
        use bypass_core::device::Device;
        let mut session = lock_now(&self.session);
        let client = session.client.as_ref().ok_or("link_not_open")?;
        if !client.link_alive() {
            return Err("link_not_open".into());
        }
        let Some(Device::V2(hello)) = client.device() else {
            return Err("v2_device_required".into());
        };
        let device = Some(Device::V2(hello));
        let mut snapshot = session.board.log_projection(device, Instant::now());
        snapshot["intent_epoch"] =
            session.board.status(device, Instant::now())["intent_epoch"].clone();
        snapshot["stop_epoch"] = serde_json::json!(self.stop_epoch());
        expected.check_running(&snapshot)?;
        if !session.board.experiment_active(expected.experiment_token) {
            return Err("calibration_experiment_stale".into());
        }
        let epoch = session.board.configure_calibration_heat(
            config.clone(),
            expected_current,
            expected_epoch,
            false,
            expected.experiment_token,
        )?;
        let mut updated = session.board.log_projection(device, Instant::now());
        updated["intent_epoch"] = serde_json::json!(epoch);
        Ok((updated, epoch))
    }

    #[cfg(windows)]
    pub(crate) fn restore_calibration_heat(
        &self,
        expected: &crate::auto_calibration::Identity,
        expected_current: &Option<crate::board::HeatConfig>,
        original: Option<crate::board::HeatConfig>,
    ) -> Result<u64, String> {
        use bypass_core::device::Device;
        let mut session = lock_now(&self.session);
        let client = session.client.as_ref().ok_or("link_not_open")?;
        if !client.link_alive() {
            return Err("link_not_open".into());
        }
        let Some(Device::V2(hello)) = client.device() else {
            return Err("v2_device_required".into());
        };
        let device = Some(Device::V2(hello));
        let snapshot = session.board.calibration_projection(device, Instant::now(), self.stop_epoch());
        if !session.board.experiment_active(expected.experiment_token) {
            return Err("calibration_experiment_stale".into());
        }
        expected.check_cleanup(&snapshot)?;
        session.board.configure_calibration_heat(
            original,
            expected_current,
            snapshot["intent_epoch"].as_u64().ok_or("intent_epoch_required")?,
            true,
            expected.experiment_token,
        )
    }

    #[cfg(windows)]
    pub(crate) fn abort_calibration(
        &self,
        expected: &crate::auto_calibration::Identity,
    ) -> Result<crate::auto_calibration::Identity, String> {
        use bypass_core::device::Device;
        let mut session = lock_now(&self.session);
        let client = session.client.as_ref().ok_or("link_not_open")?;
        if !client.link_alive() {
            return Err("link_not_open".into());
        }
        let Some(Device::V2(hello)) = client.device() else {
            return Err("v2_device_required".into());
        };
        let device = Some(Device::V2(hello));
        let before = session.board.calibration_projection(device, Instant::now(), self.stop_epoch());
        if !session.board.experiment_active(expected.experiment_token) {
            return Err("calibration_experiment_stale".into());
        }
        expected.check_cleanup(&before)?;
        if expected.mode == 3 {
            session
                .board
                .abort_calibration_outputs(expected.experiment_token)?;
        } else {
            session.board.abort_experiment();
        }
        let after = session.board.calibration_projection(device, Instant::now(), self.stop_epoch());
        if after["telemetry"]["mode"] != serde_json::json!(expected.mode)
            || after["telemetry"]["grant_id"] != serde_json::json!(expected.grant_id)
        {
            return Err("calibration_authority_changed".into());
        }
        let refreshed = crate::auto_calibration::refreshed_cleanup_identity(expected, &after)
            .ok_or("calibration_device_session_changed")?;
        refreshed.check_cleanup(&after)?;
        Ok(refreshed)
    }

    #[cfg(windows)]
    pub(crate) fn validate_calibration_context(
        &self,
        expected: &crate::auto_calibration::Identity,
        context: &crate::board::BoardRequestContext,
    ) -> Result<(), String> {
        use bypass_core::device::Device;
        let session = lock_now(&self.session);
        session
            .board
            .check_request_context(context, &crate::board::BoardAction::GetTuning)?;
        let client = session.client.as_ref().ok_or("link_not_open")?;
        if !client.link_alive() {
            return Err("link_not_open".into());
        }
        let Some(Device::V2(hello)) = client.device() else {
            return Err("v2_device_required".into());
        };
        let mut snapshot = session
            .board
            .log_projection(Some(Device::V2(hello)), Instant::now());
        snapshot["intent_epoch"] = session
            .board
            .status(Some(Device::V2(hello)), Instant::now())["intent_epoch"]
            .clone();
        snapshot["stop_epoch"] = serde_json::json!(self.stop_epoch());
        expected.check_identity(&snapshot)?;
        if snapshot["stop_epoch"].as_u64() != Some(expected.stop_epoch) {
            return Err("calibration_stopped".into());
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn end_calibration(&self, token: u64) -> Result<(), String> {
        let mut session = lock_now(&self.session);
        session.board.end_experiment(token)
    }

    #[cfg(windows)]
    pub(crate) fn submit_calibration_save(
        &self,
        context: &crate::board::BoardRequestContext,
        expected: &crate::auto_calibration::Identity,
        settings: bypass_core::protocol::v2::message::Tuning,
    ) -> Result<crate::board::BoardRequestReceipt, String> {
        use bypass_core::device::Device;
        let mut session = lock_now(&self.session);
        let action = crate::board::BoardAction::SetTuning {
            operation: bypass_core::protocol::v2::message::TuneAction::Save,
            revision: expected.revision,
            settings: Some(settings),
        };
        session.board.check_request_context(context, &action)?;
        let client = session.client.as_ref().ok_or("link_not_open")?;
        if !client.link_alive() {
            return Err("link_not_open".into());
        }
        let Some(Device::V2(hello)) = client.device() else {
            return Err("v2_device_required".into());
        };
        let mut snapshot = session
            .board
            .log_projection(Some(Device::V2(hello)), Instant::now());
        snapshot["intent_epoch"] = session
            .board
            .status(Some(Device::V2(hello)), Instant::now())["intent_epoch"]
            .clone();
        snapshot["stop_epoch"] = serde_json::json!(self.stop_epoch());
        expected.check_identity(&snapshot)?;
        crate::auto_calibration::check_save_state(&snapshot)?;
        session.board.submit(action, Instant::now())
    }

    #[cfg(windows)]
    pub(crate) fn save_calibration_heat_preset(
        &self,
        context: &crate::board::BoardRequestContext,
        expected: &crate::auto_calibration::Identity,
        config: crate::board::HeatConfig,
    ) -> Result<(), String> {
        use bypass_core::device::Device;
        let session = lock_now(&self.session);
        session
            .board
            .check_request_context(context, &crate::board::BoardAction::GetTuning)?;
        let client = session.client.as_ref().ok_or("link_not_open")?;
        if !client.link_alive() {
            return Err("link_not_open".into());
        }
        let Some(Device::V2(hello)) = client.device() else {
            return Err("v2_device_required".into());
        };
        let mut snapshot = session
            .board
            .log_projection(Some(Device::V2(hello)), Instant::now());
        snapshot["intent_epoch"] = session
            .board
            .status(Some(Device::V2(hello)), Instant::now())["intent_epoch"]
            .clone();
        snapshot["stop_epoch"] = serde_json::json!(self.stop_epoch());
        expected.check_identity(&snapshot)?;
        crate::auto_calibration::check_save_state(&snapshot)?;
        crate::program_files::write_heat_preset(
            &expected.device_id,
            serde_json::to_value(config).map_err(|e| e.to_string())?,
        )
    }

    pub fn board_request(
        &self,
        action: crate::board::BoardAction,
    ) -> Result<Option<crate::board::BoardRequestReceipt>, String> {
        self.board_request_in_context(action, None)
    }

    pub fn board_request_in_context(
        &self,
        action: crate::board::BoardAction,
        context: Option<crate::board::BoardRequestContext>,
    ) -> Result<Option<crate::board::BoardRequestReceipt>, String> {
        use bypass_core::device::Device;
        let mut session = lock_now(&self.session);
        if let Some(context) = context.as_ref() {
            session.board.check_request_context(context, &action)?;
        }
        if action.cancels_resume() {
            session.board.cancel_resume();
        }
        let client = session.client.as_ref().cloned().ok_or("link_not_open")?;
        if !client.link_alive() {
            return Err("link_not_open".into());
        }
        if matches!(action, crate::board::BoardAction::ConfirmLegacy) {
            if client.confirm_legacy() {
                session.clear_legacy_outputs();
                return Ok(None);
            }
            return Err("legacy_device_not_ready".into());
        }
        let Some(Device::V2(hello)) = client.device() else {
            return Err("v2_device_required".into());
        };
        if !session.board.matches_hello(hello) {
            return Err("no_read_only_session".into());
        }
        if let crate::board::BoardAction::ConfigureHeat { config } = action {
            session.board.configure_heat(config)?;
            return Ok(None);
        }
        session.board.submit(action, Instant::now()).map(Some)
    }

    /// The shell's handle: the feed run starts from the stored denominator and owns (or not) the
    /// D5 file. A memory-only shape is `PersistedFeed::default()`; direct engine constructors use
    /// that so no unit test can write the operator's config.
    pub(crate) fn with_persisted_feed(
        source_state: Arc<SourceState>,
        persisted: PersistedFeed,
    ) -> Arc<Self> {
        let session = Session::closed();
        // The initial projection is the closed one, built from the session it describes, so a
        // belief or a feed parameter stored before the first tick is not lost on construction.
        let projection = SerialProjection::closed_for(&session);
        Arc::new(Self {
            session: Mutex::new(session),
            source_state,
            feed: Mutex::new(FeedRun::persisted(persisted)),
            projection: Mutex::new(projection),
            stop_epoch: AtomicU64::new(0),
        })
    }

    /// One service step, called by the tick task **outside** `AppState::engine` and before
    /// the snapshot is sampled. It is the only place a heartbeat can leave this process.
    ///
    /// Liveness first, telemetry freshness second: the library's reader thread is the only thing
    /// that can say this link still exists, and the newest frame's host-side age is the only thing
    /// that can say the *board* is still talking through it. When `link_alive()` is false
    /// (unplugged port, read error, the reader's own zero-read stop) the handle is dropped here, so
    /// no heartbeat can keep renewing a lease through a dead reader. When the reader is alive but
    /// no frame has arrived within the board's own lease window ([`HOST_CTRL_TIMEOUT_MS`]) the
    /// handle is dropped by the same rule — a live thread over a silent board is the easier-to-reach
    /// form of the same hazard, and re-sending into it renews a lease this host can no longer
    /// observe. Both arms publish a closed projection with the sentence that says why.
    pub fn service(&self) {
        self.poll_reconnect(Instant::now());
        // Read the ladder's current component BEFORE the session lock: `apply` also takes the
        // feed mutex before the session mutex, so this keeps one lock order (feed -> session).
        let live_mix = self.feed_mix();
        let stop_epoch = self.stop_epoch.load(Ordering::SeqCst);
        let mut session = lock_now(&self.session);
        let now = Instant::now();
        let device = session.client.as_ref().and_then(|client| client.device());
        let v2_device = matches!(
            device,
            Some(
                bypass_core::device::Device::V2(_)
                    | bypass_core::device::Device::Unsupported { .. }
            )
        );
        // ONE telemetry read per step: the same snapshot decides liveness freshness here and
        // becomes the projected frame below, so the two cannot be a frame apart.
        let snapshot = if v2_device {
            None
        } else {
            session
                .client
                .as_ref()
                .and_then(|client| client.get_telemetry())
        };
        let alive = session
            .client
            .as_ref()
            .map_or(true, |client| client.link_alive());
        let snapshot_age = snapshot.as_ref().map(TelemetrySnapshot::age_ms);
        if session.client.is_some() {
            if link_should_close(alive) {
                session.schedule_reconnect(device, now);
                session.close_dead_link();
            } else if v2_device {
                session.clear_legacy_outputs();
                if let (Some(client), Some(device)) = (session.client.clone(), device) {
                    session
                        .board
                        .observe_heat(self.source_state.heat_snapshot(now));
                    session.board.service(client.as_ref(), device, now);
                    session.board.poll_power(now);
                }
            } else if let Some(age_ms) =
                silent_for(snapshot_age).filter(|_| !session.manual_override_active())
            {
                session.schedule_reconnect(device, now);
                session.close_silent_link(age_ms);
            } else if device
                .is_some_and(|d| d != (bypass_core::device::Device::Legacy { confirmed: true }))
            {
                if matches!(device, Some(bypass_core::device::Device::Legacy { .. })) {
                    session.board.cancel_resume();
                }
                session.clear_legacy_outputs();
            } else {
                // M4-S4: the auto step lives in this same service step as the heartbeat, under
                // the session lock. It runs first so a stop sets the heartbeat hold before the
                // 500 ms pump below can re-send the last auto frame.
                let auto_mix = live_mix.filter(|_| self.source_state.feed_input_w().is_some());
                session.pump_auto(now, snapshot.as_ref(), auto_mix);
                session.pump_heartbeat(live_mix, stop_epoch);
            }
        }
        let projection = if let Some(client) = session.client.as_ref() {
            let telemetry = snapshot.map(telemetry_from);
            let alive = client.link_alive();
            let age_ms = telemetry.as_ref().map_or(0, |telemetry| telemetry.age_ms);
            let stale = if v2_device {
                session.board.telemetry_stale(now)
            } else {
                telemetry.is_some() && age_ms > STALE_MS
            };
            let debug_lines = client.drain_debug(DEBUG_DRAIN_PER_TICK);
            // Total and window from ONE lock acquisition: the loss arithmetic below (`total` minus
            // what was handed) is only true when both numbers describe the same moment.
            let tail = client.wire_tail(WIRE_ENTRIES_PER_TICK);
            let stats = client.stats();
            let debug_evicted = client.debug_lines_evicted();

            // The client borrow ends here; everything below touches only `session`.
            let mut debug = Vec::new();
            for line in debug_lines {
                session.state.ingest(&line);
                debug.push(line);
            }
            let (state, rx_state_lines, state_line_fragments) = session.state.snapshot();
            let wire = wire_projection(&mut session, tail.total, tail.entries);
            let counters = counters_of(
                &session,
                &stats,
                debug_evicted,
                rx_state_lines,
                state_line_fragments,
            );
            let mut note = build_note(
                snapshot.as_ref().map(|snapshot| &snapshot.packet),
                &session.state,
            );
            note.legacy_readback =
                session
                    .readback
                    .observe(snapshot.as_ref(), alive && !stale, now);
            // The projection and the pump must agree about what may be renewed. A candidate whose
            // origin is gone (scripted run cancelled, mixed component dead) projects as
            // `no_command_yet` instead of claiming a running re-send that will never happen.
            let renewable = session.renewable(live_mix, stop_epoch);
            let heartbeat_command = session.heartbeat_display(renewable);
            // An owed operator stop is exempt from both the latch rule and the auto hold, so the
            // projection must not name a suspension the pump is not applying.
            let owed_stop = session.pending_stop.is_some();
            let latch_suspends = if owed_stop {
                false
            } else {
                heartbeat_latch_suspends(
                    session.heartbeat_latch(snapshot.as_ref()),
                    heartbeat_command.as_ref(),
                )
            };
            let heartbeat = build_heartbeat_dto_with_authority_and_auto(
                true,
                heartbeat_command,
                latch_suspends,
                session.hb_sent,
                session
                    .hb_last_valid_tx
                    .map(|at| at.elapsed().as_millis() as u64),
                session.authority_armed,
                session.authority_released,
                session.auto.hb_suspended() && !owed_stop,
            );
            let authority = authority_projection(&session, telemetry.as_ref(), state.as_ref());
            SerialProjection {
                link: LinkDto {
                    open: true,
                    port: session.port.clone(),
                    baud: session.baud,
                    alive,
                    stale,
                    error: session.error_text(),
                    heartbeat,
                },
                telemetry,
                state,
                counters,
                debug,
                command: session.last_command,
                wire,
                note,
                authority,
            }
        } else {
            SerialProjection::closed_for(&session)
        };
        // Publish BEFORE the session lock is released: a command thread that changed the session
        // between `drop(session)` and the projection store would have its newer belief/echo
        // overwritten by this step's older snapshot. Lock order is session -> projection, the
        // same order `connect` / `disconnect` / `set_authority` use; `tick` takes the projection
        // alone, so it never participates in the cycle.
        *lock_now(&self.projection) = projection;
        drop(session);
    }

    fn poll_reconnect(&self, now: Instant) {
        let attempt = {
            let mut session = lock_now(&self.session);
            if session.client.is_some() {
                return;
            }
            let Some(reconnect) = session.reconnect.as_mut().filter(|r| now >= r.due) else {
                return;
            };
            if reconnect.remaining == 0 {
                session.error = Some(SessionError::io("USB 设备已失联，自动重连次数已用完"));
                session.reconnect = None;
                session.board.cancel_resume();
                return;
            }
            reconnect.remaining -= 1;
            reconnect.due = now + Duration::from_secs(2);
            reconnect.clone()
        };
        let Some(port) = attempt.identity.current_port() else {
            return;
        };
        let Ok(client) = open_session(&port, attempt.baud) else {
            return;
        };
        let mut session = lock_now(&self.session);
        if session.client.is_none()
            && session
                .reconnect
                .as_ref()
                .is_some_and(|r| r.started == attempt.started)
        {
            session.install_connection(client, port, attempt.baud, Some(attempt.identity));
            lock_now(&self.feed).invalidate_clock();
            *lock_now(&self.projection) = SerialProjection::open_empty(&session);
        }
    }

    /// Open the operator's chosen port. The port is chosen at run time and never read from disk.
    ///
    /// A second connect while a handle is installed is refused — the frontend's double click
    /// must not queue a second port handle. The check runs twice: once before the driver call
    /// (the common case, nothing is opened) and once after it, under the lock (`client.is_some()`
    /// again), so two threads that both passed the first check cannot both install. The loser's
    /// freshly opened handle is dropped, which closes its reader thread.
    ///
    /// The driver call itself runs **outside** the session lock (Tier 4): a slow `open` must not
    /// stop `service` from pumping the heartbeat of a link that is already being serviced, and a
    /// failed open must not hold the lock at all. Only the install and the session reset are
    /// inside the short locked section. A failure never clears an installed handle: turning a
    /// failed port change into a real disconnect would stop the heartbeat and let the board fall
    /// back 2 s later — worse than the error it reports.
    pub fn connect(&self, port: &str, baud: u32) -> Result<(), String> {
        {
            let session = lock_now(&self.session);
            if session.client.is_some() {
                return Err(already_connected_refusal(&session.port));
            }
        }
        lock_now(&self.session).reconnect = None;
        let opened = open_session(port, baud);
        let identity = opened
            .as_ref()
            .ok()
            .and_then(|_| UsbIdentity::for_port(port));
        let mut session = lock_now(&self.session);
        match opened {
            Ok(client) => {
                if session.client.is_some() {
                    // Lost the double-connect race. Returning here drops `client`, closing the
                    // second handle's reader thread; the installed one is never replaced.
                    return Err(already_connected_refusal(&session.port));
                }
                session.install_connection(client, port.to_string(), baud, identity);
                // A new session has no observed feed interval: the next tick is credited 0.0 s
                // and the ladder holds. The ladder itself and both operator slots survive.
                lock_now(&self.feed).invalidate_clock();
                // A successful connect makes the next tick show an open, empty link even
                // before the first service step; no heartbeat can go out (no command yet).
                *lock_now(&self.projection) = SerialProjection::open_empty(&session);
                Ok(())
            }
            Err(message) => {
                // Never `session.client = None` here: a failed change of port is not a
                // disconnect, and the handle (if one raced in) keeps its heartbeat. The error is
                // a driver failure, so the next successful write may clear it.
                session.error = Some(SessionError::io(message.clone()));
                Err(message)
            }
        }
    }

    /// Drop the handle. The library's `Drop` stops the reader thread, so the port is closed
    /// and the next tick cannot show a live link.
    pub fn disconnect(&self) {
        let mut session = lock_now(&self.session);
        session.client = None;
        session.usb_identity = None;
        session.reconnect = None;
        session.board = crate::board::BoardSession::default();
        session.error = None;
        session.last_command = None;
        session.last_origin = CommandOrigin::Operator;
        session.command_frame_index = None;
        session.readback = Default::default();
        session.state.reset();
        session.reset_wire();
        // Auto stops before the handle goes: no byte can be written after this point, and the
        // controller must not carry an integral across the session boundary.
        session.auto.halt("disconnect");
        // Same boundary rule as `connect`: forget the stamp, keep the ladder and the two slots.
        lock_now(&self.feed).invalidate_clock();
        *lock_now(&self.projection) = SerialProjection::closed_for(&session);
    }

    /// Write one validated control frame. The heartbeat is the only other write path.
    ///
    /// The echo stored for the panel is the frame the wire actually carried
    /// ([`command::from_decoded`] of the encoded packet, i.e. duties after the library's
    /// 0..=100 clamp), never the request as typed. The readback watermark is read **before**
    /// the write, so the frame that was already the newest when the bytes left cannot be
    /// mistaken for the board's answer.
    pub fn apply(&self, cmd: &CommandDto) -> Result<(), String> {
        // Whether the ladder offered a component that actually moved a duty byte decides this
        // frame's heartbeat provenance. Read before the session lock, matching `Control::apply`'s
        // order. A live ladder at 0 W contributes nothing, so that frame is the operator's own.
        let composed = self.feed_mix().is_some_and(command::FeedMix::contributes);
        self.apply_with(cmd, true, composed, None)
    }

    /// The command surface already read the ladder once to synthesize this frame; this form
    /// records that same answer as the frame's provenance instead of reading the ladder a second
    /// time (R-A9). A direct `apply` keeps the snapshot read above.
    pub(crate) fn apply_composed(&self, cmd: &CommandDto, composed: bool) -> Result<(), String> {
        self.apply_with(cmd, true, composed, None)
    }

    /// M4-S7's scripted writer: the same encoding, authority, lease and send path,
    /// but **no** manual-apply auto takeover. A running host auto refuses the frame
    /// (`run_bench` must abort, not halt auto), and a failed scripted write never
    /// touches the auto state. No caller outside the service run reaches this.
    ///
    /// `stop_epoch` is the run's captured [`SerialIo::stop_epoch`]. An operator all-stop or a
    /// `stop_run` advances the epoch; the check below happens under the same session lock as the
    /// write, so a scripted duty frame can never land after a stop even if the 20 Hz snapshot
    /// the worker samples missed it (R-A1).
    pub(crate) fn apply_scripted(&self, cmd: &CommandDto, stop_epoch: u64) -> Result<(), String> {
        self.apply_with(cmd, false, false, Some(stop_epoch))
    }

    fn apply_with(
        &self,
        cmd: &CommandDto,
        operator: bool,
        composed: bool,
        scripted_epoch: Option<u64>,
    ) -> Result<(), String> {
        let packet: ControlPacket = match command::to_packet(cmd) {
            Ok(packet) => packet,
            Err(reason) => {
                lock_now(&self.session).error =
                    Some(SessionError::new(ErrorClass::Apply, reason.clone()));
                return Err(reason);
            }
        };
        let mut session = lock_now(&self.session);
        if session
            .client
            .as_ref()
            .and_then(|client| client.device())
            .is_some_and(|device| {
                device != (bypass_core::device::Device::Legacy { confirmed: true })
            })
        {
            return Err("legacy_device_not_confirmed".to_string());
        }
        // M4-S4: a manual apply is an operator takeover. Auto stops under the same session lock
        // before this write is judged, so the two writers are totally ordered and the manual
        // frame (feed synthesis included) is the one that goes out. An all-stop arrives here
        // too and therefore always outranks auto. `was_auto` is kept so a failed non-stop take-
        // over cannot let the heartbeat revive the previous auto frame.
        let was_auto = session.auto.is_running();
        if operator {
            // Only a real takeover needs the halt. A plain operator write while auto is already
            // off must not set the auto hold: that would silence the heartbeat after a transient
            // write failure for no auto frame's sake.
            if was_auto {
                session.auto.halt("manual_apply");
            }
        } else if was_auto {
            let reason = crate::quality_run::REASON_AUTO_ACTIVE.to_string();
            session.error = Some(SessionError::new(ErrorClass::Apply, reason.clone()));
            return Err(reason);
        }
        // R-A1/R-A5: every operator all-stop (including `clear_latch`, which is the same shape)
        // advances the stop epoch. The run's scripted writer compares this number under the same
        // lock as its write, so "abort before the next duty frame" no longer depends on sampling
        // the 20 Hz projection.
        if operator && command::is_all_stop(cmd) {
            self.stop_epoch.fetch_add(1, Ordering::SeqCst);
        }
        if let Some(epoch) = scripted_epoch {
            if session.manual_override_active() {
                return Err("manual-override-active".into());
            }
            if self.stop_epoch.load(Ordering::SeqCst) != epoch {
                session.error = Some(SessionError::new(ErrorClass::Apply, SCRIPTED_STOP_REFUSAL));
                return Err(SCRIPTED_STOP_REFUSAL.to_string());
            }
        }
        let outcome = match session.client.as_ref() {
            None => ApplyOutcome::Refused("link is not open".to_string()),
            Some(client) => match session.authority_hold() {
                Some(hold) => ApplyOutcome::Refused(held_reason_for(hold)),
                None => {
                    // Watermark BEFORE the write: the uplink has no seq, so only a frame
                    // strictly newer than this number can be this command's answer.
                    let watermark = session.telemetry_frame_index();
                    match client.send_control_flushed(&packet) {
                        Ok(()) => ApplyOutcome::Sent {
                            echo: command::from_decoded(&packet),
                            watermark,
                        },
                        Err(err) => ApplyOutcome::WriteFailed(send_failure_message(cmd, &err)),
                    }
                }
            },
        };
        match outcome {
            ApplyOutcome::Sent { echo, watermark } => {
                session.last_command = Some(echo);
                // Provenance: a scripted frame is renewable only inside its stop epoch, an auto
                // frame never (see `send_auto_frame`), an operator all-stop is always renewable,
                // and a synthesized operator frame only while its component is still live.
                session.last_origin = if let Some(epoch) = scripted_epoch {
                    CommandOrigin::Scripted(epoch)
                } else if command::is_all_stop(&echo) || !composed {
                    CommandOrigin::Operator
                } else {
                    CommandOrigin::Composed
                };
                session.pending_stop = None;
                session.command_frame_index = watermark;
                session.adopt_seq(echo.seq);
                let now = Instant::now();
                session.readback.written(echo, now);
                session.hb_last_valid_tx = Some(now);
                session.hb_last_tx_attempt = Some(now);
                // An explicit operator/scripted write is the "new command" R-A3 requires after a
                // disarm/re-arm: it settles the auto hold so THIS frame (not the stale auto one)
                // is the one the heartbeat may renew.
                session.auto.release_hold();
                // A successful write is the proof the transient failure passed: the driver error
                // it may have inherited must not stay pinned for the rest of the session. A
                // refusal another op earned is NOT cleared here — see `ErrorClass`.
                session.clear_error_after_success(ErrorClass::Apply);
                Ok(())
            }
            ApplyOutcome::Refused(message) => {
                session.error = Some(SessionError::new(ErrorClass::Apply, message.clone()));
                Err(message)
            }
            ApplyOutcome::WriteFailed(message) => {
                // The operator's all-stop did not reach the board. Keep it as pending so the
                // heartbeat retries THIS frame (and only this key press is exempt from HB-7).
                if command::is_all_stop(cmd) {
                    session.pending_stop = Some(*cmd);
                } else if was_auto {
                    // The takeover frame failed. The previous command was an auto frame;
                    // letting the 500 ms pump re-send it would keep auto's stale duty alive
                    // after the operator had already stopped auto. Go silent instead.
                    session.auto.stop_and_hold("write_failed");
                }
                session.error = Some(SessionError::io(message.clone()));
                Err(message)
            }
        }
    }

    /// M4-S7's read: is the host auto loop running right now? Read under the
    /// session lock, so a `set_host_auto` and a run gate cannot disagree about
    /// who owns the writer. No byte, no seq, no clock.
    pub(crate) fn host_auto_active(&self) -> Option<bool> {
        Some(lock_now(&self.session).auto.is_running())
    }

    pub(crate) fn manual_override_active(&self) -> bool {
        lock_now(&self.session).manual_override_active()
    }

    pub(crate) fn set_manual_override(&self, active: bool) -> Result<(), String> {
        let session = lock_now(&self.session);
        let Some(client) = session.client.as_ref() else {
            return if active {
                Err("link-not-open".into())
            } else {
                Ok(())
            };
        };
        if active {
            if !client.link_alive() {
                return Err("link-not-open".into());
            }
            if session.authority_hold().is_some() {
                return Err("not-armed".into());
            }
        }
        if !client.set_legacy_manual_override(active) {
            return Err("legacy_device_not_confirmed".into());
        }
        Ok(())
    }

    /// The engine's monotonic stop epoch, as a plain atomic read. `run_bench` captures it when a
    /// run starts; every scripted write presents it again under the session lock (R-A1).
    pub(crate) fn stop_epoch(&self) -> u64 {
        self.stop_epoch.load(Ordering::SeqCst)
    }

    /// Advance the stop epoch without taking the session lock or writing a byte. Called by
    /// `stop_run`: a cancelled bench/verify must stop renewing its last scripted duty even if the
    /// worker has not observed the cancellation flag yet, and the stop itself must answer
    /// promptly while another command owns the turn (R-A2).
    pub(crate) fn cancel_service_renewal(&self) {
        self.stop_epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// Store the operator's belief. No byte goes to the board: the belief's whole effect is
    /// that the write paths then refuse, which is the only physical "hand back" this link
    /// has (the board's own lease expires).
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
        // M4-S4: a disarm or hand-back stops auto without writing a byte. The belief ladder
        // already stops the heartbeat, and the board's lease does the rest.
        if heartbeat_hold(armed, released).is_some() {
            if let Some(client) = &session.client {
                client.set_legacy_manual_override(false);
            }
            session.auto.halt("disarm");
            // R-A3: the auto-origin candidate is dead from here on (origin `Auto` is never
            // renewable). It is kept as the panel echo so the projection can still name
            // `auto_aborted`; a re-arm does not revive it, and only an explicit
            // operator/scripted write installs a new renewable candidate.
        }
        // Publish the belief's projection now rather than waiting for the next service step.
        // A belief is an operator state change, not a board fact; a tick that still showed the
        // pair the operator just replaced would be a lie for up to one 50 ms period. The values
        // used are the same session fields and the same evidence the next service step reads.
        let mut projection = lock_now(&self.projection);
        projection.authority = authority_projection(
            &session,
            projection.telemetry.as_ref(),
            projection.state.as_ref(),
        );
        Ok(())
    }

    /// M4-S4: the 17th IPC command's engine entry. Takes the session lock, judges the same
    /// belief/telemetry gates the auto step uses, and returns the state it left behind. No
    /// driver work happens before the gate; an accepted enable writes its first frame on the
    /// next 50 ms service step, never from this command thread.
    pub fn set_host_auto(&self, active: bool) -> Result<HostAutoDto, String> {
        self.set_host_auto_with_settings(Some(active), None)
    }

    /// The command gate's form: the same switch plus the calibration it just persisted, so a
    /// running controller is reconfigured live. `None` keeps the controller's current settings.
    pub(crate) fn set_host_auto_with_settings(
        &self,
        active: Option<bool>,
        settings: Option<AutoSettings>,
    ) -> Result<HostAutoDto, String> {
        let mut session = lock_now(&self.session);
        session.set_host_auto(active, settings, Instant::now())
    }

    pub(crate) fn set_host_fallback(&self, duties: FallbackDuties) {
        lock_now(&self.session).auto.fallback = duties;
    }

    pub(crate) fn host_fallback(&self) -> FallbackDuties {
        lock_now(&self.session).auto.fallback
    }

    /// Store the operator's feed parameters verbatim. `None` is a stated absence, never a zero;
    /// no default denominator is invented (rulings ⑤/⑥). A present denominator must be finite
    /// and positive: M3's normalization divides by it, so storing `0`, a negative number, `inf`
    /// or `NaN` would hand the ladder an uncomputable denominator. No byte reaches the wire; the
    /// next tick projects the pair into `feedforward` and offers a component only when the
    /// switch is on and both ladder branches exist.
    ///
    /// D5's save runs **before** the in-memory pair moves (a failed save is not an accepted
    /// setting) and **outside** the feed mutex (the tick's one ladder step must never wait on a
    /// disk).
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

    /// The component this tick's ladder offers a duty byte, read from the feed run `tick` steps.
    /// `None` is the switch off, no measurement, or one branch missing — never a partial
    /// application. This is the one answer both the `LinkSource` trait and the command gate's
    /// `ControlIo` read, so an engine object and the apply path cannot disagree.
    pub(crate) fn feed_mix(&self) -> Option<command::FeedMix> {
        lock_now(&self.feed).mix()
    }

    /// Test-only: the operator's pair as the one feed run holds it, so the gate's storage path
    /// and the trait override can be pinned against the same host state `tick` steps.
    #[cfg(test)]
    pub(crate) fn feed_parameters(&self) -> (bool, Option<f32>) {
        lock_now(&self.feed).parameters()
    }

    /// Read-only dissection of one recorded unit, addressed by its ring ordinal. This pulls the
    /// bytes back out of the tap (`wire_entry_at`) and classifies them through the shared
    /// [`dissect_fields`]; it never sends, never actuates, and cannot reach the `apply` /
    /// `self_test` / `clear_latch` path — there is no send call anywhere on **this** path.
    ///
    /// A closed link has no ring to address, so it answers the shared "no session" sentence rather
    /// than an empty field list; an index outside the retained window answers the same
    /// [`wire_index_unavailable`] text `replay` gives, because both ops address one ring.
    pub fn dissect(&self, index: u64) -> DissectOutcome {
        let session = lock_now(&self.session);
        let Some(client) = session.client.as_ref() else {
            return DissectOutcome::Unknown(dissect_link_closed_reason(SERIAL_TRANSPORT, index));
        };
        let Some(entry) = client.wire_entry_at(index) else {
            return DissectOutcome::Unknown(wire_index_unavailable("解剖", index));
        };
        let (fields, why) = dissect_fields(&entry.bytes);
        DissectOutcome::Known {
            index: entry.index,
            ms: entry.ms,
            dir: if entry.tx { "tx" } else { "rx" },
            tag: wire_tag(&entry.bytes),
            len: entry.bytes.len(),
            hex: hex_bytes(&entry.bytes),
            fields,
            why,
        }
    }

    /// Re-send one TX unit this host already recorded, gated exactly like the apply path.
    ///
    /// Every refusal — the operator's belief that this host may not write, link closed, index
    /// outside the ring, unit not `tx`, unit not a decodable control frame, the `command::validate`
    /// gate (reserved switch bits and the bit3 self-test rule included), and the overcurrent-latch
    /// rule — is produced by the SHARED [`replay_gates`], fed plain data by this engine, and
    /// returned **before** any write, so a refused replay leaves the port untouched. Only after
    /// every gate does the engine allocate a fresh seq and hand the frame to
    /// `send_control_flushed` — the same call `apply` makes, which is also where the library's own
    /// reserved-switch-bits chokepoint runs. It is not a second send path: it is `apply`'s, fed a
    /// frame the operator selected from the recording instead of from a slider.
    pub fn replay(&self, index: u64) -> ReplayOutcome {
        let mut session = lock_now(&self.session);
        // The belief gate, deliberately sequenced BEHIND the handle question and in front of
        // everything else: a closed link still answers with gate 1's shared sentence, while an open
        // one stops here for as long as the operator's belief says this host does not own the
        // outputs. Nothing is read out of the ring and no seq is allocated on this arm, so a held
        // replay leaves the session exactly as it found it.
        if session.client.is_some() {
            if let Some(hold) = session.authority_hold() {
                let reason = held_reason_for(hold);
                session.error = Some(SessionError::new(ErrorClass::Replay, reason.clone()));
                return ReplayOutcome::Refused(reason);
            }
        }
        // The two reads that feed the gate list, both of them non-destructive and neither able to
        // move the port: `wire_entry_at` copies a unit out of the transceiver's ring,
        // `get_telemetry` copies the latest complete snapshot. On a closed link there is no client to ask,
        // so both come out empty and gate 1 is what answers — the list itself never sees a handle.
        let unit = session
            .client
            .as_ref()
            .and_then(|client| client.wire_entry_at(index));
        let latched = session
            .client
            .as_ref()
            .and_then(|client| client.get_telemetry())
            .map_or(false, |snapshot| snapshot.packet.is_oc_latched());
        let recorded = match replay_gates(
            index,
            session.client.is_some(),
            SERIAL_TRANSPORT,
            unit.as_ref().map(|entry| ReplayUnit {
                tx: entry.tx,
                bytes: &entry.bytes,
            }),
            latched,
        ) {
            ReplayGateOutcome::Passed { recorded } => recorded,
            ReplayGateOutcome::Refused { gate, reason } => {
                // Only the two gates that name a frame reach `link.error`; "there was nothing to
                // replay" stays in the reply.
                if gate.reports_link_error() {
                    session.error = Some(SessionError::new(ErrorClass::Replay, reason.clone()));
                }
                return ReplayOutcome::Refused(reason);
            }
        };

        // `from_hex` is the recorded unit's own bytes; the DTO above is what the library decoder
        // read out of them. They must stay distinct from the outbound pair below, because a
        // recorded duty above 100 is clamped on re-encode and the seq is deliberately replaced.
        let Some(entry) = unit.as_ref() else {
            // Gate 2 refused every missing unit, so this arm is unreachable. Answered with that
            // gate's own shared reason rather than unwrapped, because a send must never be
            // attempted on the strength of an `expect`.
            return ReplayOutcome::Refused(wire_index_unavailable("重放", index));
        };
        let from_hex = hex_bytes(&entry.bytes);
        let seq_then = recorded.seq;

        // A FRESH seq, allocated by this session's one tally — never the recorded one, because
        // re-emitting a frame with its original seq would make the outbound stream
        // indistinguishable from a duplicate of a delivery the board already saw.
        let mut seq_now = session.take_next_seq();
        if seq_now == seq_then {
            // The tally wrapped onto the recorded value; allocate again rather than mirror it.
            seq_now = session.take_next_seq();
        }
        let outbound = CommandDto {
            seq: seq_now,
            ..recorded
        };

        // Encode through the shared gate a second time — the *same* `command::validate`, this time
        // guarding the encode boundary itself, so no future edit can reach `to_packet` without it.
        // It cannot fire after gate 5 (only the seq changed, and `validate` does not read it), so
        // the allocated number is reported as spent rather than quietly recycled.
        let packet = match command::to_packet(&outbound) {
            Ok(packet) => packet,
            Err(reason) => {
                let reason = seq_spent_reason(&reason, seq_now);
                session.error = Some(SessionError::new(ErrorClass::Replay, reason.clone()));
                return ReplayOutcome::Refused(reason);
            }
        };
        // The library's own encoder, the one `send_control_flushed` uses internally, so these are
        // the bytes the wire tap is about to record — shown, not re-derived.
        let sent_hex = hex_bytes(&packet.encode());
        // Watermark BEFORE the write, on the same rule `apply` follows: only a frame strictly
        // newer than the moment the bytes left can be this replay's answer.
        let watermark = session.telemetry_frame_index();

        let write = match session.client.as_ref() {
            Some(client) => client.send_control_flushed(&packet),
            // Checked above; unreachable, and answered rather than panicked because a send must
            // never be attempted on the strength of an `expect`.
            None => {
                return ReplayOutcome::Refused(replay_link_closed_reason(SERIAL_TRANSPORT, index));
            }
        };
        match write {
            Ok(()) => {
                // The echo records what this host wrote — the replayed frame as the wire carried
                // it (duties clamped to 0..=100 by the packet), with the seq that actually went
                // out; the recorded seq survives in the reply as `seq_then`.
                let echo = command::from_decoded(&packet);
                session.last_command = Some(echo);
                session.last_origin = CommandOrigin::Operator;
                session.pending_stop = None;
                // A replay is an explicit operator write; it restores a renewable candidate after
                // an auto stop/disarm just like `apply` does.
                session.auto.release_hold();
                // Its OWN previous refusal is answered by this success; a refusal another path
                // earned (and the driver errors this write proves passed) follow `ErrorClass`.
                session.clear_error_after_success(ErrorClass::Replay);
                // A replay is a legal control write like any other, so it is the write the readback
                // leg has to align against, and it renews the lease clock — with the cadence clock
                // moved at the same instant, exactly as `apply` does, so a replaying bench does not
                // pay for an extra heartbeat on top of its traffic.
                session.command_frame_index = watermark;
                let now = Instant::now();
                session.readback.written(echo, now);
                session.hb_last_valid_tx = Some(now);
                session.hb_last_tx_attempt = Some(now);
                ReplayOutcome::Sent {
                    index,
                    from_hex,
                    sent_hex,
                    seq_then,
                    seq_now,
                    detail: replay_detail(index, &recorded, seq_then, seq_now),
                }
            }
            Err(err) => {
                let msg = format!(
                    "重放写出失败（seq {seq_now} 已被消耗，不回收）：{err}。 \
                     字节是否到了线上不可从这条错误断定，看 wire 面板新增的 tx 单元与 counters.tx_frames \
                     是否各 +1，不要相信这条确认。"
                );
                session.error = Some(SessionError::io(msg.clone()));
                ReplayOutcome::Failed(msg)
            }
        }
    }

    /// Emit the library's rejection probe: one all-stop frame whose checksum is deliberately
    /// broken, so the board's XOR check must refuse it.
    ///
    /// The only input this engine gives the primitive is a seq from [`Session::take_next_seq`],
    /// consumed like any other send so the wire history stays one running sequence. Frame content,
    /// duties, the switches byte and the corruption itself are all built inside the library
    /// primitive, which accepts no such argument — so there is no path from a caller to a byte of
    /// this frame (the Tauri command's arity is `State` only).
    ///
    /// It is still a byte on the link, so the belief gate covers it too: a console that has handed
    /// the outputs back does not get to probe the board's checksum either, and this arm consumes no
    /// seq because it is checked before [`Session::take_next_seq`]. The probe does **not** become
    /// the heartbeat's echo: it is not a legal control frame, so `last_command` is untouched.
    pub fn inject_bad_ctrl(&self) -> InjectOutcome {
        let mut session = lock_now(&self.session);
        if session.client.is_none() {
            return InjectOutcome::Refused(inject_link_closed_reason(SERIAL_TRANSPORT));
        }
        if let Some(hold) = session.authority_hold() {
            let reason = held_reason_for(hold);
            session.error = Some(SessionError::new(ErrorClass::Inject, reason.clone()));
            return InjectOutcome::Refused(reason);
        }
        // Allocate before borrowing the client: the seq is spent whether or not the write
        // succeeds, so a retry cannot re-emit the same (seq, content) pair as if nothing happened.
        let seq = session.take_next_seq();
        let written = match session.client.as_ref() {
            Some(client) => client.send_rejected_all_stop_frame(seq),
            // Checked above; unreachable, and answered rather than panicked.
            None => return InjectOutcome::Refused(inject_link_closed_reason(SERIAL_TRANSPORT)),
        };
        let sent = match written {
            Ok(sent) => sent,
            Err(err) => {
                let msg = format!(
                    "注入写出失败（seq {seq} 已被消耗，不回收）：{err}。 \
                     字节是否到了线上不可从这条错误断定，看 wire 面板与 counters.tx_frames。"
                );
                session.error = Some(SessionError::io(msg.clone()));
                return InjectOutcome::Failed(msg);
            }
        };

        // Derive "what byte 7 should have been" from the LIBRARY's decoder on the bytes that
        // actually went out (no second XOR routine, no re-encode): a checksum mismatch means bytes
        // 0..6 hash to `expected`, i.e. byte 7 is the only corrupted byte. Anything else means the
        // premise of the probe is false and the board may have accepted a real all-stop frame —
        // said out loud.
        let (expected, actual) = match probe_checksum_report(&sent.bytes) {
            Some(pair) => pair,
            None => {
                let msg = probe_premise_false_reason(&hex_bytes(&sent.bytes));
                session.error = Some(SessionError::new(ErrorClass::Inject, msg.clone()));
                return InjectOutcome::Failed(msg);
            }
        };
        if expected != sent.xor_correct || actual != sent.bytes[7] {
            // Two library numbers that disagree are a contract drift in the primitive, not a bench
            // condition; refuse to present it as a clean injection.
            let msg = format!(
                "异常：库回报的正确校验和 0x{:02X} 与解码器按字节 0..6 推出的 0x{expected:02X} 不一致，\
                 本机无法确认被破坏的是哪一个字节，本次注入不作拒绝证明使用。",
                sent.xor_correct
            );
            session.error = Some(SessionError::new(ErrorClass::Inject, msg.clone()));
            return InjectOutcome::Failed(msg);
        }

        // The probe put bytes on the wire, so its own previous error and any transient driver
        // error it proves passed are over — unless an operator all-stop is still owed, whose
        // "全停未发送" sentence must keep standing until that frame actually leaves. A refusal
        // another op earned is not touched (`ErrorClass`).
        if session.pending_stop.is_none() {
            session.clear_error_after_success(ErrorClass::Inject);
        }

        InjectOutcome::Sent {
            sent_hex: hex_bytes(&sent.bytes),
            seq,
            xor_correct: sent.xor_correct,
            xor_sent: actual,
            detail: inject_detail(seq, expected, actual),
        }
    }

    /// The board's latch as the newest projection reports it: `Some(true)` latched,
    /// `Some(false)` positively clear, `None` no frame decoded yet. A pure snapshot read on the
    /// same axis the heartbeat ladder and [`SerialLink::latch_observed`] consume.
    pub fn latch_observed(&self) -> Option<bool> {
        lock_now(&self.projection)
            .telemetry
            .as_ref()
            .map(|telemetry| telemetry.oc_latched)
    }

    /// The port the installed handle holds, as the command gate's pre-open check and its
    /// post-open install decision read it. One lock acquisition, no driver call: this is a
    /// question about the session, never about the port's health.
    pub(crate) fn connected_port(&self) -> SessionProbe {
        let session = lock_now(&self.session);
        match session.client.as_ref() {
            Some(_) => SessionProbe::Open(session.port.clone()),
            None => SessionProbe::Closed,
        }
    }

    /// Test-only read of the session facts the source-scan and clock tests inspect without
    /// a port. Production code reads the projected snapshot, never this.
    #[cfg(test)]
    fn with_session<R>(&self, f: impl FnOnce(&Session) -> R) -> R {
        let session = lock_now(&self.session);
        f(&session)
    }

    #[cfg(test)]
    fn with_session_mut<R>(&self, f: impl FnOnce(&mut Session) -> R) -> R {
        let mut session = lock_now(&self.session);
        f(&mut session)
    }

    /// Test-only access to the one feed run — the same mutex `tick` steps — so a case can pin a
    /// stated beat or inspect the measured clock without a port.
    #[cfg(test)]
    fn with_feed_mut<R>(&self, f: impl FnOnce(&mut FeedRun) -> R) -> R {
        let mut feed = lock_now(&self.feed);
        f(&mut feed)
    }
}

impl Session {
    fn schedule_reconnect(&mut self, device: Option<bypass_core::device::Device>, now: Instant) {
        use bypass_core::device::Device;
        if !matches!(device, Some(Device::Legacy { .. } | Device::V2(_))) {
            return;
        }
        let Some(identity) = self.usb_identity.clone() else {
            return;
        };
        self.reconnect = Some(Reconnect {
            identity,
            baud: self.baud,
            started: now,
            due: now + Duration::from_secs(2),
            remaining: 5,
        });
    }

    fn install_connection(
        &mut self,
        client: Arc<dyn SessionClient>,
        port: String,
        baud: u32,
        usb_identity: Option<UsbIdentity>,
    ) {
        self.client = Some(client);
        self.usb_identity = usb_identity;
        if self.reconnect.take().is_none() {
            self.board = crate::board::BoardSession::default();
        }
        self.port = port;
        self.baud = baud;
        self.error = None;
        self.last_command = None;
        self.last_origin = CommandOrigin::Operator;
        self.command_frame_index = None;
        self.readback = Default::default();
        self.state.reset();
        self.reset_wire();
        self.auto.halt("session_boundary");
    }

    fn clear_legacy_outputs(&mut self) {
        if let Some(client) = &self.client {
            client.set_legacy_manual_override(false);
        }
        self.last_command = None;
        self.pending_stop = None;
        self.command_frame_index = None;
        self.readback = Default::default();
        self.last_seq = None;
        self.hb_last_valid_tx = None;
        self.hb_last_tx_attempt = None;
        if self.auto.is_running() {
            self.auto.halt("protocol_or_confirmation_boundary");
        }
    }

    /// A session with no handle: every field at its session-start value. Beliefs start unset —
    /// they are host state, not a property of one port; the feed run lives beside the session on
    /// the same handle for the same reason.
    fn closed() -> Self {
        Self {
            client: None,
            usb_identity: None,
            reconnect: None,
            board: crate::board::BoardSession::default(),
            port: String::new(),
            baud: 0,
            error: None,
            last_command: None,
            last_origin: CommandOrigin::Operator,
            pending_stop: None,
            command_frame_index: None,
            readback: Default::default(),
            state: StateTracker::new(),
            last_wire_index: None,
            wire_total_seen: 0,
            wire_missed: 0,
            wire_units_none: 0,
            last_seq: None,
            hb_sent: 0,
            hb_last_valid_tx: None,
            hb_last_tx_attempt: None,
            authority_armed: false,
            authority_released: false,
            authority_change_at: None,
            auto: HostAuto::new(),
        }
    }

    /// The error the projection hands out, without its provenance.
    fn error_text(&self) -> Option<String> {
        self.error.as_ref().map(|error| error.text.clone())
    }

    /// What a successful write on `class`'s path settles: the driver error it proves passed, and
    /// that path's own previous failure. A refusal another op earned — a `replay` gate sentence, an
    /// `inject_bad_ctrl` hold — is left standing, because a heartbeat success says nothing about it.
    fn clear_error_after_success(&mut self, class: ErrorClass) {
        let settled = self
            .error
            .as_ref()
            .is_some_and(|error| error.class == ErrorClass::Io || error.class == class);
        if settled {
            self.error = None;
        }
    }

    fn set_error(&mut self, class: ErrorClass, text: impl Into<String>) {
        self.error = Some(SessionError::new(class, text));
    }

    /// The write gate itself, as the word that says why this engine writes nothing (see
    /// [`heartbeat_authority_reason`]). Every path in this file that can put a byte on the wire
    /// reads it AFTER the question "is there a handle to write through" — that order is not
    /// stylistic: a closed link has nothing to hold the belief against, and its own refusal is the
    /// sentence the operator has always gotten and the tests still pin.
    fn authority_hold(&self) -> Option<AuthorityHold> {
        heartbeat_hold(self.authority_armed, self.authority_released)
    }

    fn manual_override_active(&self) -> bool {
        self.client
            .as_ref()
            .is_some_and(|client| client.link_alive() && client.legacy_manual_override())
    }

    fn heartbeat_latch(&self, snapshot: Option<&TelemetrySnapshot>) -> Option<bool> {
        snapshot
            .filter(|snapshot| !self.manual_override_active() || snapshot.age_ms() <= STALE_MS)
            .map(|snapshot| snapshot.packet.is_oc_latched())
    }

    /// May the 500 ms pump renew `last_command` right now? The candidate's provenance decides:
    /// an operator frame always, a mixed frame only while the ladder still offers a non-zero
    /// component, a scripted frame only inside the stop epoch it was written in, and an auto
    /// frame never. This is the single verdict both the pump and the projection read, so the
    /// wire and `heartbeat.running` cannot disagree (R-A2/R-A3/R-A9).
    fn renewable(&self, live_mix: Option<command::FeedMix>, stop_epoch: u64) -> bool {
        // An owed operator stop outranks every provenance rule: the one frame the operator
        // pressed must keep being retried (it is exempt from HB-7 and from the auto hold).
        if self.pending_stop.is_some() {
            return true;
        }
        if self.last_command.is_none() {
            return false;
        }
        match self.last_origin {
            CommandOrigin::Operator => true,
            CommandOrigin::Composed => live_mix.is_some_and(command::FeedMix::contributes),
            CommandOrigin::Scripted(epoch) => epoch == stop_epoch,
            CommandOrigin::Auto => false,
        }
    }

    /// The command the heartbeat projection may name. An auto-origin echo stays visible so the
    /// `auto_aborted` word can explain the hold; every other non-renewable candidate projects as
    /// "no command to renew" (`no_command_yet`, HB-2's structural word) instead of claiming a
    /// running re-send that will not happen.
    fn heartbeat_display(&self, renewable: bool) -> Option<CommandDto> {
        if let Some(stop) = self.pending_stop {
            return Some(stop);
        }
        if renewable || self.last_origin == CommandOrigin::Auto {
            self.last_command
        } else {
            None
        }
    }

    /// Allocate this session's next outbound seq and consume it, in one step, so a host-initiated
    /// raw send can neither skip a number nor reuse one that already went out. The first frame of a
    /// session takes 0, matching `apply`'s `seq` default; the tally wraps with the protocol byte.
    fn take_next_seq(&mut self) -> u8 {
        let next = self.last_seq.map_or(0, |seq| seq.wrapping_add(1));
        self.last_seq = Some(next);
        next
    }

    /// Wire bookkeeping is per-session; a reopen must not inherit a previous port's
    /// `total`/`missed`, seq tally, heartbeat clocks or tally.
    fn reset_wire(&mut self) {
        self.last_wire_index = None;
        self.wire_total_seen = 0;
        self.wire_missed = 0;
        self.wire_units_none = 0;
        self.last_seq = None;
        self.hb_sent = 0;
        self.hb_last_valid_tx = None;
        self.hb_last_tx_attempt = None;
        // A pending stop belongs to the handle that failed to send it; a new session starts with
        // no owed frame (the heartbeat also has no `last_command` to re-send).
        self.pending_stop = None;
        // What is deliberately NOT here: authority_armed, authority_released,
        // authority_change_at. A belief a person stated is not a property of one serial
        // session, so neither connect nor disconnect may quietly re-arm the console. The feed
        // run (ladder + both operator slots) is not session state either; its clock stamp is
        // forgotten by the two boundary methods through `FeedRun::invalidate_clock`.
    }

    /// Drop a handle whose reader thread has stopped, under the session lock. There is no link
    /// left to write through, so the heartbeat must not run and a pending stop cannot be retried
    /// here; the error says why the link disappeared. A later reconnect starts a new session
    /// with no owed frame.
    fn close_dead_link(&mut self) {
        if self.reconnect.is_some() {
            self.board.link_lost();
        } else {
            self.board = crate::board::BoardSession::default();
        }
        self.client = None;
        self.pending_stop = None;
        self.auto.halt("link_closed");
        self.error = Some(SessionError::io(DEAD_LINK_REFUSAL.to_string()));
    }

    /// Drop a handle whose reader thread is still running but whose telemetry has been silent past
    /// the board's lease window. Same three fields as [`Session::close_dead_link`], because the
    /// consequence is the same: no handle, no owed stop, and a sentence naming the reason for the
    /// next reader of `link.error`.
    fn close_silent_link(&mut self, age_ms: u64) {
        self.board = crate::board::BoardSession::default();
        self.client = None;
        self.pending_stop = None;
        self.auto.halt("link_closed");
        self.error = Some(SessionError::io(format!(
            "{STALE_LINK_REFUSAL}（最近一帧在 {age_ms} ms 前）"
        )));
    }

    fn adopt_seq(&mut self, seq: u8) {
        self.last_seq = Some(seq);
    }

    fn telemetry_frame_index(&self) -> Option<u64> {
        self.client
            .as_ref()
            .and_then(|client| client.get_telemetry())
            .map(|snapshot| snapshot.frame_index)
    }

    fn heartbeat_cadence_due(&self) -> bool {
        self.hb_last_tx_attempt.map_or(true, |at| {
            at.elapsed() >= Duration::from_millis(HEARTBEAT_MS)
        })
    }

    /// M4-S4: one auto step, in the same service pass as the heartbeat and under the same
    /// session lock. Nothing here runs outside this function while auto is active, so a
    /// manual command and an auto frame can never interleave.
    ///
    /// A guarded run holds on a latch or lost board owner. Unusable inputs send one host
    /// fallback frame and then stop renewal.
    /// Every stop resets the controller, so the S2 dynamic-clamp windup cannot survive it.
    fn pump_auto(
        &mut self,
        now: Instant,
        snapshot: Option<&TelemetrySnapshot>,
        feed: Option<command::FeedMix>,
    ) {
        if !self.auto.is_running() {
            return;
        }
        if self.authority_hold().is_some() {
            self.auto.halt("authority_lost");
            self.set_error(ErrorClass::Auto, abort_sentence("authority_lost"));
            return;
        }
        let Some(client) = self.client.as_ref().map(Arc::clone) else {
            self.auto.halt("link_closed");
            return;
        };
        let observation = snapshot.map(AutoObservation::from_snapshot);
        self.auto.set_override(self.manual_override_active());
        match self.auto.step(now, observation.as_ref(), feed) {
            AutoVerdict::Idle => {}
            AutoVerdict::Write(duties) => {
                let cmd = self.auto_command(duties);
                match self.send_auto_frame(&client, &cmd, now) {
                    Ok(watermark) => self.auto.note_write(watermark),
                    Err(err) => {
                        self.auto.abort("write_failed");
                        self.set_error(
                            ErrorClass::Auto,
                            format!(
                                "host auto 写出失败（seq {} 已被消耗，不回收）：{err}。\
                                 本机已停止自动控制且不再续租；板侧 2 s 租约自行进入 20/20/10 + 0x07 兜底。",
                                cmd.seq
                            ),
                        );
                    }
                }
            }
            AutoVerdict::Safe(reason) => {
                let text = self.send_auto_fallback(&client, now, reason);
                self.auto.abort(reason);
                self.set_error(ErrorClass::Auto, text);
            }
            AutoVerdict::Hold(reason) => {
                self.auto.abort(reason);
                self.set_error(ErrorClass::Auto, abort_sentence(reason));
            }
        }
    }

    /// The 17th IPC command's engine half. Enable is gated by the session's own belief and
    /// telemetry; disable always succeeds (stopping needs no arm) and writes one host
    /// fallback frame when the loop was actually running, then suspends the heartbeat.
    fn set_host_auto(
        &mut self,
        active: Option<bool>,
        settings: Option<AutoSettings>,
        now: Instant,
    ) -> Result<HostAutoDto, String> {
        if let Some(settings) = settings {
            // Persisted calibration is applied even while stopped: the next start preloads from
            // it, and a running controller keeps its integrators (clamped into the new band).
            self.auto.set_settings(&settings);
        }
        let Some(active) = active else {
            return Ok(self.auto.state());
        };
        if active {
            if self.auto.is_running() {
                return Ok(self.auto.state());
            }
            if self.pending_stop.is_some() {
                return Err("全停指令仍在等待写出，请先完成全停。".into());
            }
            let link_open = self
                .client
                .as_ref()
                .is_some_and(|client| client.link_alive());
            let snapshot = self
                .client
                .as_ref()
                .and_then(|client| client.get_telemetry());
            let observation = snapshot.as_ref().map(AutoObservation::from_snapshot);
            self.auto.set_override(self.manual_override_active());
            self.auto.start(
                now,
                link_open,
                self.authority_armed,
                self.authority_released,
                observation.as_ref(),
            )?;
            // The operator explicitly restarted; a previous abort sentence is no longer the
            // current state. Only the Auto class is settled — no byte was written here.
            if self
                .error
                .as_ref()
                .is_some_and(|error| error.class == ErrorClass::Auto)
            {
                self.error = None;
            }
            return Ok(self.auto.state());
        }

        if self.auto.is_running() {
            let client = self
                .client
                .as_ref()
                .filter(|_| self.authority_hold().is_none())
                .cloned();
            let text = match client {
                Some(client) => self.send_auto_fallback(&client, now, "operator_stop"),
                None => abort_sentence("operator_stop"),
            };
            self.auto.stop_and_hold("operator_stop");
            self.set_error(ErrorClass::Auto, text);
        }
        Ok(self.auto.state())
    }

    fn send_auto_fallback(
        &mut self,
        client: &Arc<dyn SessionClient>,
        now: Instant,
        reason: &str,
    ) -> String {
        let fallback = self.auto.fallback;
        let cmd = self.auto_command(fallback.duties());
        let result = self.send_auto_frame(client, &cmd, now);
        fallback_sentence(reason, fallback, result.err().as_deref())
    }

    /// Build one auto frame from a post-slew triple. The seq comes from the session's one
    /// tally; the switch byte is fixed `0x07` and `self_test` is never set.
    fn auto_command(&mut self, duties: Duties) -> CommandDto {
        CommandDto {
            pump_a: wire_percent(duties.pump_a_x100),
            pump_b: wire_percent(duties.pump_b_x100),
            fan: wire_percent(duties.fan_x100),
            switches: AUTO_SWITCHES,
            seq: self.take_next_seq(),
            self_test: false,
        }
    }

    /// The one send path for auto. It is `apply`'s write mechanics without feed synthesis and
    /// without the all-stop retry: `command::to_packet` (the shared validate/encode gate),
    /// one `send_control_flushed`, the same echo/watermark/lease bookkeeping.
    fn send_auto_frame(
        &mut self,
        client: &Arc<dyn SessionClient>,
        cmd: &CommandDto,
        now: Instant,
    ) -> Result<Option<u64>, String> {
        let packet = command::to_packet(cmd)?;
        let watermark = self.telemetry_frame_index();
        client.send_control_flushed(&packet)?;
        let echo = command::from_decoded(&packet);
        self.last_command = Some(echo);
        self.readback.written(echo, Instant::now());
        // R-A3: an auto frame is echo-only. It never becomes a renewable heartbeat candidate;
        // auto renews its own lease at 20 Hz while it runs, and its own hold covers the stop.
        self.last_origin = CommandOrigin::Auto;
        self.pending_stop = None;
        self.command_frame_index = watermark;
        self.adopt_seq(echo.seq);
        self.hb_last_valid_tx = Some(now);
        self.hb_last_tx_attempt = Some(now);
        self.clear_error_after_success(ErrorClass::Auto);
        Ok(watermark)
    }

    /// The heartbeat emission site. Every rule is the debug station's; see the module
    /// header for the file/construct names the numbers came from. A stop the operator pressed
    /// and that failed to leave is re-sent ahead of everything else (see [`heartbeat_frame`]).
    ///
    /// `live_mix` and `stop_epoch` are this service step's inputs to [`Session::renewable`]:
    /// they are read before the session lock, so a mixed candidate whose source died, a
    /// cancelled scripted run, and a disarmed auto all go silent here instead of renewing a
    /// stale duty.
    fn pump_heartbeat(&mut self, live_mix: Option<command::FeedMix>, stop_epoch: u64) {
        let Some(client) = self.client.as_ref() else {
            return;
        };
        // M4-S4: an auto stop must not be followed by a 500 ms re-send of the last auto frame.
        // The hold is cleared only by an explicit manual write or a new auto start. An owed
        // operator stop is exempt: it is the one frame a failed key press still has to deliver.
        if self.auto.hb_suspended() && self.pending_stop.is_none() {
            return;
        }
        if self.authority_hold().is_some() {
            return;
        }
        if !self.renewable(live_mix, stop_epoch) {
            return;
        }
        if !self.heartbeat_cadence_due() {
            return;
        }
        let latch = self.heartbeat_latch(client.get_telemetry().as_ref());
        let next_seq = self.last_seq.map_or(0, |seq| seq.wrapping_add(1));
        let Some(frame) = heartbeat_frame(self.pending_stop, self.last_command, latch, next_seq)
        else {
            return;
        };
        let retrying_stop = self.pending_stop.is_some();
        let packet = match command::to_packet(&frame) {
            Ok(packet) => packet,
            Err(_) => return,
        };
        // Watermark BEFORE the write, exactly as `apply` and `replay` do.
        let watermark = self.telemetry_frame_index();
        let write = client.send_control_flushed(&packet);
        self.last_seq = Some(frame.seq);
        self.hb_last_tx_attempt = Some(Instant::now());
        self.hb_last_valid_tx = heartbeat_stamp(write.is_ok(), self.hb_last_valid_tx);
        match write {
            Ok(()) => {
                let same_request = self.last_command.is_some_and(|last| {
                    CommandDto {
                        seq: frame.seq,
                        ..last
                    } == frame
                });
                // A sequence-only lease renewal preserves the readback for the same request.
                // A retried operator stop or a changed frame still needs its own later telemetry.
                if retrying_stop || !same_request {
                    self.command_frame_index = watermark;
                }
                self.last_command = Some(frame);
                self.readback.written(frame, Instant::now());
                // A retried pending stop is the operator's own gesture; every other re-send
                // keeps the candidate's existing provenance (operator/mixed/scripted).
                if retrying_stop {
                    self.last_origin = CommandOrigin::Operator;
                }
                self.pending_stop = None;
                self.hb_sent += 1;
                // The pump only clears the driver errors it proves passed; a refusal an operator
                // op earned is not a transient link failure and stays on `link.error`.
                self.clear_error_after_success(ErrorClass::Io);
            }
            Err(err) => {
                let text = if retrying_stop {
                    // The stop is still owed; keep the sentence that says so and what it needs.
                    send_failure_message(&frame, &err)
                } else {
                    format!(
                        "心跳写出失败（seq {} 已被消耗，不回收）：{err}。 \
                         字节是否到了线上不可从这条错误断定，看 wire 面板新增的 tx 单元与 counters.tx_frames \
                         是否各 +1，以及 link.heartbeat.sent 是否 +1，不要相信这条确认。",
                        frame.seq
                    )
                };
                self.error = Some(SessionError::io(text));
            }
        }
    }
}

/// The frame the next heartbeat would write, or `None` when the plan says nothing may go out.
///
/// A pending stop outranks the ordinary re-send and is **exempt from HB-7**: the operator pressed
/// stop and that write failed, so the latch rule — which withholds the all-stop *shape* while the
/// latch is reported — must not withhold the retry as well. Only that one key press is exempt.
///
/// HB-7 amendment (R-A5): an all-stop whose latch is **unreadable** (`None`) is not withheld —
/// that silence would let the 2 s lease re-apply `20/20/10 + 0x07` and reverse the stop. It is
/// renewed as a [`stop_hold_frame`] (`0/0/0 + 0x07`), which cannot clear a latch. A **reported**
/// latch (`Some(true)`) still withholds every frame, and a positively clear latch (`Some(false)`)
/// renews the all-stop verbatim.
fn heartbeat_frame(
    pending_stop: Option<CommandDto>,
    last_command: Option<CommandDto>,
    latch: Option<bool>,
    next_seq: u8,
) -> Option<CommandDto> {
    if let Some(stop) = pending_stop {
        return Some(CommandDto {
            seq: next_seq,
            ..stop
        });
    }
    if let Some(last) = last_command {
        if command::is_all_stop(&last) && latch.is_none() {
            return Some(stop_hold_frame(&last, next_seq));
        }
    }
    // The ordinary plan still judges HB-7 on the SHAPE of the frame it is about to re-send.
    let suspends = heartbeat_latch_suspends(latch, last_command.as_ref());
    match heartbeat_plan(last_command, suspends, next_seq) {
        HeartbeatPlan::Send(frame) => Some(frame),
        HeartbeatPlan::NotCommanded
        | HeartbeatPlan::Latched
        | HeartbeatPlan::Suspended
        | HeartbeatPlan::Refused(_) => None,
    }
}

/// The sentence a held write answers with, matched on the closed [`AuthorityHold`] set so the
/// compiler refuses to let a third hold reason reuse another reason's text. Every write path in
/// this engine reaches this function with the enum; the words themselves live in one place.
pub(crate) fn held_reason_for(hold: AuthorityHold) -> String {
    match hold {
        AuthorityHold::HandedOver => HANDED_OVER_REFUSAL.to_string(),
        AuthorityHold::NotArmed => NOT_ARMED_REFUSAL.to_string(),
    }
}

/// The sentence a held write answers with, in the string form the debug control fixture consumes
/// (its `authority_hold` returns the projected word). The fixture only ever produces the two
/// words [`heartbeat_authority_reason`] can return; an unknown word is answered truthfully with
/// its own reason instead of being misreported as "not armed".
pub(crate) fn held_reason(hold: &'static str) -> String {
    match hold {
        HB_REASON_HANDED_OVER => HANDED_OVER_REFUSAL.to_string(),
        HB_REASON_NOT_ARMED => NOT_ARMED_REFUSAL.to_string(),
        other => format!(
            "本机信念拦住了这次写入（reason={other}）：这个引擎不往链路上写任何字节；\
             先解除这条持有再下发。"
        ),
    }
}

const HANDED_OVER_REFUSAL: &str = "本机已把控制权交还（authority.released）：在重新授权之前，\
     这个引擎不往链路上写任何字节——租约就此到期，owner 由板侧既有判据自己写到 2。\
     要重新接手，请先置 armed、清 released。";

const NOT_ARMED_REFUSAL: &str = "本机尚未授权（authority.armed=false）：这个引擎不往链路上写任何字节——\
      一条没人按下的开关不是许可。先 set_authority&armed=true 再下发。";

fn telemetry_from(snapshot: TelemetrySnapshot) -> TelemetryDto {
    let (applied_pump_a_duty, applied_pump_b_duty, applied_fan_duty) =
        crate::authority::applied_duties_of(&snapshot.packet);
    let packet = snapshot.packet;
    TelemetryDto {
        frame_index: snapshot.frame_index,
        age_ms: snapshot.age_ms(),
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
        applied_pump_a_duty,
        applied_pump_b_duty,
        applied_fan_duty,
    }
}

fn wire_projection(
    session: &mut Session,
    total: u64,
    units: Vec<bypass_core::WireEntry>,
) -> WireDto {
    let last_wire_index = session.last_wire_index;
    let entries: Vec<WireEntryDto> = units
        .into_iter()
        .filter(|entry| last_wire_index.map_or(true, |last| entry.index > last))
        .map(|entry| {
            let len = entry.bytes.len();
            WireEntryDto {
                n: entry.index,
                t: entry.ms,
                dir: if entry.tx { "tx" } else { "rx" },
                tag: wire_tag(&entry.bytes),
                len,
                hex: hex_bytes(&entry.bytes),
            }
        })
        .collect();
    let delivered = entries.len() as u64;
    let recorded_since_last_service = total.saturating_sub(session.wire_total_seen);
    session.wire_missed += recorded_since_last_service.saturating_sub(delivered);
    session.wire_total_seen = total;
    if let Some(newest) = entries.last() {
        session.last_wire_index = Some(newest.n);
    }
    session.wire_units_none += entries.iter().filter(|entry| entry.tag == "none").count() as u64;
    WireDto {
        capacity: WIRE_RING_CAPACITY,
        total,
        missed: session.wire_missed,
        entries,
    }
}

fn counters_of(
    session: &Session,
    stats: &bypass_core::TransceiverStats,
    debug_evicted: u64,
    rx_state_lines: u64,
    state_line_fragments: u64,
) -> CountersDto {
    CountersDto {
        tx_frames: stats.tx_frames,
        rx_frames: stats.rx_frames,
        rx_checksum_errors: stats.rx_checksum_errors,
        rx_debug_frames: stats.rx_debug_frames,
        rx_debug_dropped: stats.rx_debug_dropped,
        rx_state_lines,
        state_line_fragments,
        tx_bytes: stats.tx_bytes,
        rx_bytes: stats.rx_bytes,
        rx_debug_line_violations: stats.rx_debug_line_violations,
        debug_lines_evicted: debug_evicted,
        wire_units_none: session.wire_units_none,
    }
}

// `hex_bytes` is imported from `wire_ops`: one implementation spells the wire projection, the
// dissect reply and the two raw ops' hexes, so the same bytes cannot be written two ways.

#[cfg(test)]
mod shipping_path_tests {
    use super::*;
    use crate::authority::{ControlIntent, EffectVerdict};
    use crate::source_state::SourceDto;

    fn cmd(pump_a: u8, pump_b: u8, fan: u8, switches: u8, seq: u8) -> CommandDto {
        CommandDto {
            pump_a,
            pump_b,
            fan,
            switches,
            seq,
            self_test: false,
        }
    }

    fn all_stop_echo(seq: u8) -> CommandDto {
        cmd(0, 0, 0, 0x00, seq)
    }

    #[cfg(windows)]
    #[test]
    fn zero_flow_only_allows_calibration_cleanup_until_stop() {
        use crate::auto_calibration::Identity;
        use crate::board::BoardAction;
        use bypass_core::protocol::v2::message::TuneAction;
        use serde_json::json;

        let mut expected = Identity {
            device_id: "ABCDEF0123456789".into(),
            session: "1234567890ABCDEF".into(),
            revision: 4,
            stop_epoch: 2,
            intent_epoch: 10,
            mode: 0,
            grant_id: 0,
            experiment_token: 99,
        };
        let mut snapshot = json!({
            "device_id": expected.device_id, "protocol_session": expected.session,
            "generation": "v2", "session_open": true, "write_enabled": true,
            "stop_epoch": 2, "intent_epoch": 10, "telemetry_age_ms": 20,
            "telemetry": {
                "config_revision": 4, "mode": 0, "grant_id": 0, "output_state": 1,
                "flags": 1, "current_quality": 1, "current_age_ms": 10,
                "flow": {"quality": 1, "age_ms": 10, "seq": 1, "value": 0}
            }
        });
        let tuning = |operation| BoardAction::SetTuning {
            operation,
            revision: 4,
            settings: None,
        };
        for action in [
            tuning(TuneAction::Try),
            tuning(TuneAction::Save),
            BoardAction::AcquireControl { mode: 3 },
        ] {
            assert_eq!(
                SerialIo::check_calibration_action(&expected, &snapshot, &action),
                Err("calibration_flow_not_circulating".into())
            );
        }
        let cancel = tuning(TuneAction::Cancel);
        SerialIo::check_calibration_action(&expected, &snapshot, &cancel).unwrap();
        snapshot["cleanup_from_epoch"] = snapshot["intent_epoch"].clone();
        snapshot["intent_epoch"] = json!(11);
        SerialIo::check_calibration_action(&expected, &snapshot, &cancel).unwrap();
        assert_eq!(
            SerialIo::check_calibration_action(&expected, &snapshot, &tuning(TuneAction::Try)),
            Err("calibration_authority_changed".into())
        );

        expected.mode = 3;
        expected.grant_id = 7;
        snapshot["telemetry"]["mode"] = json!(3);
        snapshot["telemetry"]["grant_id"] = json!(7);
        let release = BoardAction::ReleaseControl;
        SerialIo::check_calibration_action(&expected, &snapshot, &release).unwrap();
        snapshot["stop_epoch"] = json!(3);
        assert_eq!(
            SerialIo::check_calibration_action(&expected, &snapshot, &release),
            Err("calibration_stopped".into())
        );
    }

    #[test]
    fn heartbeat_frame_is_the_last_legal_command_verbatim_with_one_advanced_seq() {
        let last = cmd(60, 30, 10, 0b101, 7);
        let frame = match heartbeat_plan(Some(last), false, 8) {
            HeartbeatPlan::Send(frame) => frame,
            other => panic!("a plain commanded frame must produce a heartbeat, got {other:?}"),
        };
        assert_eq!(frame.seq, 8, "only the seq moves");
        assert_eq!(
            (
                frame.pump_a,
                frame.pump_b,
                frame.fan,
                frame.switches,
                frame.self_test
            ),
            (60, 30, 10, 0b101, false),
            "the heartbeat content is the last command verbatim"
        );
        let before = command::to_packet(&last).unwrap().encode();
        let after = command::to_packet(&frame).unwrap().encode();
        assert_eq!(
            &before[..6],
            &after[..6],
            "sync, duty and switch bytes identical"
        );
        assert_eq!(before[6], 7);
        assert_eq!(after[6], 8, "the seq byte must advance");
        let decoded = ControlPacket::decode(&after)
            .expect("a heartbeat frame must be XOR-legal, or it renews nothing");
        assert_eq!(
            decoded,
            ControlPacket::new(60, 30, 10, 0b101, 8),
            "what the board's checksum sees is the last command with one advanced seq"
        );
    }

    #[test]
    fn a_bit3_last_command_suspends_the_heartbeat_instead_of_resending_or_stripping_it() {
        let self_test = CommandDto {
            pump_a: 0,
            pump_b: 0,
            fan: 0,
            switches: 0x08,
            seq: 3,
            self_test: true,
        };
        assert!(
            command::validate(&self_test).is_ok(),
            "the self-test frame is legal once"
        );
        assert_eq!(
            heartbeat_plan(Some(self_test), false, 4),
            HeartbeatPlan::Suspended,
            "suspended: nothing is sent, nothing is stripped, no seq is spent"
        );
        let smuggled = cmd(0, 0, 0, 0x08, 3);
        assert_eq!(
            heartbeat_plan(Some(smuggled), false, 4),
            HeartbeatPlan::Suspended
        );
        let dto = build_heartbeat_dto(true, Some(self_test), false, 0, None);
        assert!(!dto.running);
        assert_eq!(dto.reason.as_deref(), Some("suspended_selftest"));
        let latched_dto = build_heartbeat_dto(true, Some(self_test), true, 0, None);
        assert!(!latched_dto.running);
        assert_eq!(latched_dto.reason.as_deref(), Some("latched"));
        assert_eq!(
            heartbeat_plan(Some(self_test), true, 4),
            HeartbeatPlan::Latched,
            "the bit3 frame cannot clear a latch either way round: the latch gate answers first"
        );
        let replaced = cmd(40, 0, 0, 0b001, 4);
        assert!(matches!(
            heartbeat_plan(Some(replaced), false, 5),
            HeartbeatPlan::Send(_)
        ));
    }

    #[test]
    fn a_session_that_never_commanded_a_frame_never_heartbeats() {
        assert_eq!(heartbeat_plan(None, false, 0), HeartbeatPlan::NotCommanded);
        assert_eq!(heartbeat_plan(None, true, 0), HeartbeatPlan::NotCommanded);
        let dto = build_heartbeat_dto(true, None, false, 0, None);
        assert!(!dto.running);
        assert_eq!(dto.reason.as_deref(), Some("no_command_yet"));
        assert_eq!(dto.age_ms, None, "no legal write has ever renewed a lease");
        assert_eq!(dto.expected_ms, HEARTBEAT_MS);
        assert_eq!(
            build_heartbeat_dto(true, None, true, 0, None)
                .reason
                .as_deref(),
            Some("no_command_yet")
        );
    }

    #[test]
    fn disconnect_leaves_the_heartbeat_not_running() {
        let mut link = SerialLink::new();
        link.disconnect();
        let tick = link.tick();
        assert!(!tick.link.heartbeat.running);
        assert_eq!(tick.link.heartbeat.reason.as_deref(), Some("link_closed"));
        assert_eq!(tick.link.heartbeat.sent, 0);
        assert!(tick.command.is_none());
        let again = link.tick();
        assert_eq!(again.link.heartbeat, tick.link.heartbeat);
        assert!(!tick.link.open);
    }

    #[test]
    fn heartbeat_refuses_a_frame_carrying_an_undefined_switch_bit_through_the_validate_gate() {
        let bad = cmd(50, 50, 50, 0x10, 9);
        let reason = match heartbeat_plan(Some(bad), false, 10) {
            HeartbeatPlan::Refused(reason) => reason,
            other => panic!("bit4 must be refused by the heartbeat gate, got {other:?}"),
        };
        let candidate = cmd(50, 50, 50, 0x10, 10);
        assert_eq!(
            Some(reason.as_str()),
            command::validate(&candidate).err().as_deref(),
            "the heartbeat refusal is `command::validate`'s own sentence, not a paraphrase"
        );
        for switches in [0xF0u8, 0x11, 0x80] {
            assert!(matches!(
                heartbeat_plan(Some(cmd(0, 0, 0, switches, 1)), false, 2),
                HeartbeatPlan::Refused(_)
            ));
        }
    }

    #[test]
    fn a_latched_board_suspends_the_heartbeat_entirely_including_the_all_stop_frame() {
        for last in [
            all_stop_echo(11),
            cmd(70, 0, 50, 0b011, 11),
            cmd(0, 0, 0, 0x08, 11),
            CommandDto {
                self_test: true,
                ..cmd(0, 0, 0, 0x08, 11)
            },
        ] {
            assert_eq!(
                heartbeat_plan(Some(last), true, 12),
                HeartbeatPlan::Latched,
                "a latched board owes the heartbeat no frame at all, whatever the echo is: {last:?}"
            );
        }
        let dto = build_heartbeat_dto(true, Some(all_stop_echo(11)), true, 0, Some(900));
        assert!(
            !dto.running,
            "a suspended heartbeat must never report itself running"
        );
        assert_eq!(dto.reason.as_deref(), Some("latched"));
        assert_eq!(dto.sent, 0);
        assert!(command::is_all_stop(&all_stop_echo(12)));
        assert!(!command::is_all_stop(&cmd(0, 0, 0, 0x08, 1)));
    }

    #[test]
    fn the_heartbeat_resumes_the_moment_the_latch_stops_being_reported() {
        let last = all_stop_echo(11);
        assert_eq!(heartbeat_plan(Some(last), true, 12), HeartbeatPlan::Latched);
        let frame = match heartbeat_plan(Some(last), false, 12) {
            HeartbeatPlan::Send(frame) => frame,
            other => panic!("an unlatched board must get the heartbeat back, got {other:?}"),
        };
        assert_eq!(
            (
                frame.pump_a,
                frame.pump_b,
                frame.fan,
                frame.switches,
                frame.seq
            ),
            (0, 0, 0, 0x00, 12),
            "resumed, and resumed with the same content-only-the-seq rule"
        );
        let dto = build_heartbeat_dto(true, Some(frame), false, 3, Some(17));
        assert!(
            dto.running,
            "the resumed heartbeat reports itself running again"
        );
        assert_eq!(dto.reason, None);
        assert_eq!(
            dto.sent, 3,
            "the tally is untouched by the suspension window"
        );
    }

    /// HB-7 amendment (R-A5): a reported latch still withholds every frame, a positively clear
    /// latch re-sends the all-stop verbatim, and an **unreadable** latch renews the stop with the
    /// non-clearing stop-hold (`0/0/0 + 0x07`) instead of going silent and letting the 2 s lease
    /// re-apply `20/20/10 + 0x07`.
    #[test]
    fn an_unreadable_latch_renews_a_stop_hold_instead_of_withholding_the_stop() {
        let echo = all_stop_echo(12);

        // Reported latch: no frame at all, the lease ages.
        assert!(heartbeat_latch_suspends(Some(true), Some(&echo)));
        assert_eq!(
            heartbeat_plan(
                Some(echo),
                heartbeat_latch_suspends(Some(true), Some(&echo)),
                13
            ),
            HeartbeatPlan::Latched
        );
        assert_eq!(heartbeat_frame(None, Some(echo), Some(true), 13), None);
        let dto = build_heartbeat_dto(true, Some(echo), true, 0, Some(900));
        assert!(!dto.running);
        assert_eq!(dto.reason.as_deref(), Some("latched"));
        assert_eq!(
            dto.age_ms,
            Some(900),
            "suspension ages the lease, it does not reset it"
        );

        // Unreadable latch: the all-stop shape is still withheld from `heartbeat_plan`, but the
        // frame that actually goes out is the stop-hold — zero duties, switches closed.
        assert!(!heartbeat_latch_suspends(None, Some(&echo)));
        let hold = heartbeat_frame(None, Some(echo), None, 13)
            .expect("an unreadable latch must renew the stop, not go silent");
        assert_eq!(
            (hold.pump_a, hold.pump_b, hold.fan, hold.switches, hold.seq),
            (0, 0, 0, STOP_HOLD_SWITCHES, 13)
        );
        assert!(
            !command::is_all_stop(&hold),
            "the renewal must not be the latch-clearance shape"
        );
        assert!(
            command::validate(&hold).is_ok(),
            "the wire gate must accept the stop-hold"
        );
        // And it did not resurrect the clearance shape through bit3.
        assert_eq!(hold.self_test, false);
        assert_eq!(hold.switches & 0x08, 0);
        let dto = build_heartbeat_dto(
            true,
            Some(hold),
            heartbeat_latch_suspends(None, Some(&hold)),
            4,
            Some(17),
        );
        assert!(dto.running, "a stop-hold renewal is a running heartbeat");
        assert_eq!(dto.reason, None);

        // Positively clear: the all-stop is renewed verbatim (the operator's stop shape).
        let frame = match heartbeat_frame(None, Some(echo), Some(false), 13) {
            Some(frame) => frame,
            None => panic!("an unlatched board must get the all-stop heartbeat back"),
        };
        assert_eq!(frame, all_stop_echo(13));
        assert!(command::is_all_stop(&frame));
        let dto = build_heartbeat_dto(
            true,
            Some(frame),
            heartbeat_latch_suspends(Some(false), Some(&frame)),
            4,
            Some(17),
        );
        assert!(dto.running);
        assert_eq!(dto.reason, None);
        assert_eq!(dto.age_ms, Some(17));
    }

    #[test]
    fn the_latch_suspension_is_judged_on_the_shape_of_the_frame_owed() {
        let all_stop = all_stop_echo(12);
        let loaded = cmd(70, 0, 50, 0b011, 12);
        let self_test = cmd(0, 0, 0, 0x08, 12);
        assert!(command::is_all_stop(&all_stop));
        assert!(!command::is_all_stop(&loaded));
        assert!(
            !command::is_all_stop(&self_test),
            "bit3 is not the clearance shape"
        );

        assert!(heartbeat_latch_suspends(Some(true), Some(&all_stop)));
        assert!(!heartbeat_latch_suspends(None, Some(&all_stop)));
        assert!(!heartbeat_latch_suspends(Some(false), Some(&all_stop)));
        for latch in [Some(true), None, Some(false)] {
            assert!(!heartbeat_latch_suspends(latch, Some(&loaded)));
            assert!(!heartbeat_latch_suspends(latch, Some(&self_test)));
        }
        assert!(
            !heartbeat_latch_suspends(Some(true), None),
            "no frame owed, no shape to fear"
        );

        assert_eq!(
            heartbeat_plan(
                Some(loaded),
                heartbeat_latch_suspends(Some(true), Some(&loaded)),
                13
            ),
            HeartbeatPlan::Send(cmd(70, 0, 50, 0b011, 13)),
            "a rejected-but-harmless re-send still renews the lease"
        );
        assert_eq!(
            heartbeat_plan(
                Some(all_stop),
                heartbeat_latch_suspends(Some(true), Some(&all_stop)),
                13
            ),
            HeartbeatPlan::Latched
        );
        let suspends = heartbeat_latch_suspends(Some(true), Some(&self_test));
        assert!(!suspends);
        assert_eq!(
            heartbeat_plan(Some(self_test), suspends, 13),
            HeartbeatPlan::Suspended,
            "bit3 is never re-sent and never masked down into the clearance shape"
        );
        let dto = build_heartbeat_dto(true, Some(self_test), suspends, 0, Some(900));
        assert_eq!(dto.reason.as_deref(), Some("suspended_selftest"));
    }

    pub(super) fn production_source() -> String {
        let all = include_str!("serial_link.rs");
        let at = all
            .find("mod shipping_path_tests")
            .expect("the test module is mounted in this file");
        let cut = all[..at].rfind("#[cfg(test)]").unwrap_or(at);
        all[..cut].to_string()
    }
    /// One function body out of the production source, cut at the next method so a marker from a
    /// neighbouring path can never satisfy this path's window.
    pub(super) fn body_of<'a>(src: &'a str, head: &str) -> &'a str {
        let from = src
            .find(head)
            .unwrap_or_else(|| panic!("write path {head} disappeared from the shipping source"));
        let rest = &src[from + head.len()..];
        let end = [rest.find("\n    pub fn "), rest.find("\n    fn ")]
            .into_iter()
            .flatten()
            .min();
        match end {
            Some(at) => &rest[..at],
            None => rest,
        }
    }

    pub(super) fn count_line(src: &str, statement: &str) -> usize {
        src.lines()
            .map(str::trim)
            .filter(|line| !line.starts_with("//"))
            .filter(|line| *line == statement)
            .count()
    }

    /// Same scan, but matched by the statement's tail so `self.`/`session.` receivers are
    /// both counted. The invariant is the statement, not the receiver's name.
    fn count_suffix(src: &str, suffix: &str) -> usize {
        src.lines()
            .map(str::trim)
            .filter(|line| !line.starts_with("//"))
            .filter(|line| line.ends_with(suffix))
            .count()
    }

    #[test]
    fn the_pump_holds_the_two_heartbeat_clocks_apart_at_their_assignment_sites() {
        let src = production_source();
        assert_eq!(
            count_line(
                &src,
                "self.hb_last_valid_tx = heartbeat_stamp(write.is_ok(), self.hb_last_valid_tx);"
            ),
            1,
            "the pump must renew the lease clock through `heartbeat_stamp`, exactly once"
        );
        assert_eq!(
            count_line(&src, "self.hb_last_tx_attempt = Some(Instant::now());"),
            1,
            "the pump must stamp the attempt unconditionally, exactly once"
        );
        // M2-3 made it two paired sites (`apply`, `replay`); M4-S4's `send_auto_frame` is the
        // third. The pump renews the lease through `heartbeat_stamp` (success-only) and stamps
        // its cadence separately, which is why the unreachable "defensive re-arm" branch is
        // gone: after the first successful write both clocks exist, and a failed write must
        // keep the lease ageing rather than re-arm it. The invariant that matters — no site
        // moves only one clock — is the equality below, plus the count so a further site
        // cannot appear unannounced.
        let lease = count_suffix(&src, "hb_last_valid_tx = Some(now);");
        let cadence = count_suffix(&src, "hb_last_tx_attempt = Some(now);");
        assert_eq!(
            lease, cadence,
            "the two clocks must move together at every paired site"
        );
        assert_eq!(lease, 3, "apply, replay and the auto send path");
        assert_eq!(count_line(&src, "if !self.heartbeat_cadence_due() {"), 1);
        assert_eq!(
            count_line(&src, "let Some(since) = self.hb_last_valid_tx else {"),
            0,
            "the gate must not read the lease stamp — that read is what made every tick a retry"
        );
        assert_eq!(
            count_line(&src, "self.hb_last_valid_tx = Some(Instant::now());"),
            0,
            "no production site re-stamps the lease clock with a bare `now`"
        );
        const REVERTED_FORMS: &str = concat!(
            "        let Some(since) = self.hb_last_valid_tx else {\n",
            "        self.hb_last_valid_tx = Some(Instant::now());\n",
        );
        assert_eq!(
            count_line(
                REVERTED_FORMS,
                "let Some(since) = self.hb_last_valid_tx else {"
            ),
            1
        );
        assert_eq!(
            count_line(
                REVERTED_FORMS,
                "self.hb_last_valid_tx = Some(Instant::now());"
            ),
            1
        );
    }

    /// Legacy: `serial_link.rs::replay_on_a_closed_serial_link_uses_the_shared_gate_list_and_writes_nothing`.
    ///
    /// `new()` is a link that was never opened: `client` is `None`, so gate 1 answers and the
    /// single `send_control_flushed` below it has nothing to write to.
    #[test]
    fn replay_on_a_closed_serial_link_uses_the_shared_gate_list_and_writes_nothing() {
        let mut link = SerialLink::new();
        let reason = match link.io.replay(7) {
            ReplayOutcome::Refused(reason) => reason,
            other => panic!("a closed serial link has no handle to write through, got {other:?}"),
        };
        // The sentence this engine has always answered with, pinned as a literal: an edit to the
        // shared template that changed the shipping path's text could not pass unnoticed here.
        assert_eq!(
            reason,
            "无法重放字节单元 #7：串口未连接，本机没有可写出的句柄"
        );
        // ...and it comes out of the shared function fed this engine's transport noun, i.e. the
        // engine runs the one list rather than a copy of it.
        assert_eq!(reason, replay_link_closed_reason(SERIAL_TRANSPORT, 7));
        // Gate 1 precedes gate 2, so a closed link never answers with the ring's message.
        assert!(!reason.contains("保留窗口"), "{reason}");
        // The four "there was nothing to replay" gates do not raise a link error, and no seq is
        // spent. Read from the session itself, not from a projection a later service step would
        // have to refresh.
        link.io.with_session(|session| {
            assert!(
                session.error.is_none(),
                "gate 1 must not raise link.error: {:?}",
                session.error
            );
            assert_eq!(session.last_seq, None, "a refused replay spent no seq");
        });
        let tick = link.tick();
        assert!(!tick.link.open);
        assert_eq!(tick.link.error, None);
        assert_eq!(
            tick.wire.total, 0,
            "no transceiver, so no ring and no units"
        );
        assert!(
            tick.command.is_none(),
            "a refusal echoes no command: {:?}",
            tick.command
        );
    }

    /// Legacy: `serial_link.rs::both_raw_ops_refuse_a_closed_link_through_the_shared_prose_and_reach_no_write`.
    ///
    /// Both outbound ops answer with the shared sentence for this engine's transport noun, spend no
    /// seq, raise no link error, and render as the error object the page distinguishes from an IPC
    /// rejection — never as a success.
    #[test]
    fn both_raw_ops_refuse_a_closed_link_through_the_shared_prose_and_reach_no_write() {
        let link = SerialLink::new();
        let replay = link.io.replay(1);
        let inject = link.io.inject_bad_ctrl();
        let (replay_reason, inject_reason) = match (&replay, &inject) {
            (ReplayOutcome::Refused(r), InjectOutcome::Refused(i)) => (r.clone(), i.clone()),
            other => panic!("both raw ops must refuse a closed link, got {other:?}"),
        };
        assert_eq!(
            replay_reason,
            replay_link_closed_reason(SERIAL_TRANSPORT, 1)
        );
        assert_eq!(inject_reason, inject_link_closed_reason(SERIAL_TRANSPORT));
        // The two texts this engine has always produced, verbatim.
        assert_eq!(
            replay_reason,
            "无法重放字节单元 #1：串口未连接，本机没有可写出的句柄"
        );
        assert_eq!(
            inject_reason,
            "注入未执行：串口未连接，本机没有可写出的句柄。先 connect。"
        );
        link.io.with_session(|session| {
            assert_eq!(
                session.last_seq, None,
                "no seq spent on a link with no port"
            );
            assert!(
                session.error.is_none(),
                "a refusal is an answer, not a link error"
            );
        });
        // Both refusals render as the error object the frontend reads, never as a success.
        assert!(
            crate::wire_ops::replay_reply(&replay)
                .get("error")
                .is_some(),
            "a replay refusal must render as an error object"
        );
        assert!(
            crate::wire_ops::inject_reply(&inject)
                .get("error")
                .is_some(),
            "an inject refusal must render as an error object"
        );
        assert!(crate::wire_ops::replay_reply(&replay).get("ok").is_none());
        assert!(crate::wire_ops::inject_reply(&inject).get("ok").is_none());
        // The read half refuses the closed session on the same ring question, with its own verb.
        match link.io.dissect(0) {
            crate::wire_ops::DissectOutcome::Unknown(reason) => {
                assert_eq!(
                    reason,
                    "无法解剖字节单元 #0：串口未连接，本次会话没有任何可查的字节单元"
                );
            }
            other => panic!("a closed link has no unit to dissect: {other:?}"),
        }
    }

    /// Where the gate stands on each of the four write paths, read off the production source: every
    /// path asks "is there a handle" before it asks "may this host write", and asks "may this host
    /// write" before any byte, seq or stamp moves. That order is not style — a closed link has its
    /// own sentence and its own tests, and a belief refusal must not spend a seq it never used.
    ///
    /// The runtime half of this needs a real port (`session.client` is `None` in every test this
    /// file can run), so the shape is pinned the way #113① pinned the two heartbeat clocks: by
    /// counting and ordering the statements themselves.
    #[test]
    fn the_write_paths_all_read_the_belief_before_they_read_the_port_or_the_seq() {
        let src = production_source();
        // One gate function, one place the word is chosen.
        assert_eq!(
            count_line(&src, "fn authority_hold(&self) -> Option<AuthorityHold> {"),
            1,
            "the belief must be read through one accessor, not re-derived per path"
        );
        // The pump's arm and M4-S4's auto step both consult the same accessor before any write.
        assert_eq!(
            count_line(&src, "if self.authority_hold().is_some() {"),
            2,
            "the heartbeat and the auto step must consult the same accessor"
        );
        // `apply` gates between the handle question and the write.
        assert_eq!(
            count_line(&src, "Some(client) => match session.authority_hold() {"),
            1,
            "`apply` gates between the handle question and the write"
        );
        // `replay` and `inject_bad_ctrl` each carry the arm.
        assert_eq!(
            count_line(&src, "if let Some(hold) = session.authority_hold() {"),
            2,
            "`replay` and `inject_bad_ctrl` each carry the arm"
        );

        // Ordering, per path: the handle question, then the belief read, then the send.
        let ordered = [
            (
                "fn pump_heartbeat(&mut self, live_mix: Option<command::FeedMix>, stop_epoch: u64) {",
                "let Some(client) = self.client.as_ref() else {",
                "self.authority_hold()",
                "client.send_control_flushed(&packet)",
            ),
            (
                "fn apply_with(",
                "match session.client.as_ref() {",
                "session.authority_hold()",
                ".send_control_flushed(&packet)",
            ),
            (
                "pub fn replay(&self, index: u64)",
                "session.client.is_some()",
                "session.authority_hold()",
                ".send_control_flushed(&packet)",
            ),
            (
                "pub fn inject_bad_ctrl(&self)",
                "session.client.is_none()",
                "session.authority_hold()",
                "send_rejected_all_stop_frame(seq)",
            ),
        ];
        for (head, handle, hold, send) in ordered {
            let body = body_of(&src, head);
            let handle_at = body
                .find(handle)
                .unwrap_or_else(|| panic!("{head} does not ask for a handle with `{handle}`"));
            let hold_at = body
                .find(hold)
                .unwrap_or_else(|| panic!("{head} does not read the belief through `{hold}`"));
            let send_at = body
                .find(send)
                .unwrap_or_else(|| panic!("{head} has no send call `{send}`"));
            assert!(
                handle_at < hold_at,
                "{head} asks whether it may write before it asks whether there is a handle"
            );
            assert!(
                hold_at < send_at,
                "{head} reaches its send call before the belief gate"
            );
        }

        // No write path stamps the lease clock on a held arm: the paired sites are `apply`,
        // `replay` and M4-S4's `send_auto_frame`, and none is reachable from a refusal. The
        // pump renews the lease through `heartbeat_stamp` (success-only) and carries no bare
        // re-arm.
        assert_eq!(count_line(&src, "session.hb_last_valid_tx = Some(now);"), 2);
        assert_eq!(
            count_line(&src, "session.hb_last_tx_attempt = Some(now);"),
            2
        );
        assert_eq!(count_line(&src, "self.hb_last_valid_tx = Some(now);"), 1);
        assert_eq!(count_line(&src, "self.hb_last_tx_attempt = Some(now);"), 1);
    }

    #[test]
    fn a_failed_heartbeat_write_leaves_the_lease_clock_ageing_from_the_last_successful_write() {
        let previous = Instant::now();
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(
            heartbeat_stamp(false, Some(previous)),
            Some(previous),
            "a failed attempt must keep the clock where the last real write left it"
        );
        assert!(
            heartbeat_stamp(false, Some(previous))
                .expect("a stamp exists")
                .elapsed()
                >= Duration::from_millis(2)
        );
        assert_eq!(heartbeat_stamp(false, None), None);
        let after = heartbeat_stamp(true, Some(previous)).expect("a real write stamps the clock");
        assert!(after >= previous, "the stamp never runs backwards");
        assert!(heartbeat_stamp(true, None).is_some());
    }

    #[test]
    fn a_failed_heartbeat_attempt_defers_the_retry_by_a_full_period_while_the_lease_ages() {
        let lease = Instant::now();
        std::thread::sleep(Duration::from_millis(HEARTBEAT_MS + 30));
        let mut link = SerialLink::new();
        link.io.with_session_mut(|session| {
            session.last_command = Some(all_stop_echo(3));
            session.hb_last_valid_tx = Some(lease);
            session.hb_last_tx_attempt = Some(Instant::now());
        });
        link.io.with_session(|session| {
            assert!(
                !session.heartbeat_cadence_due(),
                "a write attempted one tick ago must not be attempted again on this one"
            )
        });
        // The projection path is a read: service on a closed link sends nothing, and the
        // lease stamp is exactly the one the old session held.
        link.io.service();
        let tick = link.tick();
        let age = tick
            .link
            .heartbeat
            .age_ms
            .expect("a session with a lease stamp must report an age");
        assert!(
            age >= HEARTBEAT_MS,
            "the age is the age of the last write that sent bytes: {age} ms"
        );
        link.io.with_session(|session| {
            assert_eq!(session.hb_sent, 0, "no write, so no heartbeat tally");
            assert_eq!(session.hb_last_valid_tx, Some(lease));
        });
    }

    /// The engine half of the debug station's
    /// `an_engine_that_has_never_decoded_a_frame_answers_the_latch_with_none`, plus its notice
    /// half: an unread latch must not be asserted in an ack either.
    #[test]
    fn a_serial_engine_with_no_frame_answers_the_latch_with_none_and_refuses_a_closed_apply() {
        let engine = SerialLink::new();
        assert_eq!(
            engine.latch_observed(),
            None,
            "a serial engine with no telemetry snapshot must not claim a clear latch"
        );
        assert_eq!(
            engine.io.apply(&cmd(20, 20, 25, 0x05, 1)).unwrap_err(),
            "link is not open"
        );
        assert_eq!(engine.latch_observed(), None);
        assert_eq!(
            crate::control::latch_rejection_notice(
                engine.latch_observed(),
                &cmd(20, 20, 25, 0x05, 1)
            ),
            None,
            "an unread latch is not a fact about this board and must stay out of an ack"
        );
    }

    /// The belief the operator stated is what the next tick projects, and neither a repeated
    /// statement nor a session boundary rewrites it. No frame exists here, so the verdict rests
    /// on ownership evidence alone and stays `unknown` — silence is never consent.
    #[test]
    fn the_engine_projects_the_belief_it_was_given_and_keeps_it_across_a_session() {
        let mut engine = SerialLink::new();
        let untouched = engine.tick().authority;
        assert_eq!((untouched.armed, untouched.released), (false, false));
        assert_eq!(untouched.intent, ControlIntent::HostDirect);
        assert_eq!(
            untouched.last_change_age_ms, None,
            "never changed must render null, not 0"
        );
        assert_eq!(untouched.effect_verdict, EffectVerdict::Unknown);

        engine
            .io
            .set_authority(true, false)
            .expect("a belief is storable");
        let armed = engine.tick().authority;
        assert!(armed.armed);
        assert!(!armed.released);
        assert_eq!(armed.intent, ControlIntent::HostDirect);
        let age = armed
            .last_change_age_ms
            .expect("a belief that was changed reports an age");
        assert!(
            age < 5_000,
            "the age is host milliseconds, not a board timestamp: {age}"
        );
        assert_eq!(
            armed.effect_verdict,
            EffectVerdict::Unknown,
            "no frame has arrived to agree or disagree"
        );
        // And it reaches the snapshot in the frozen key shape, not just in the Rust struct.
        let payload = serde_json::to_string(&engine.tick()).expect("a tick serializes");
        assert!(
            payload.contains(
                "\"authority\":{\"armed\":true,\"released\":false,\"intent\":\"host_direct\",\
                 \"last_change_age_ms\":"
            ),
            "the belief did not reach the payload in the five-key shape: {payload}"
        );
        assert!(
            payload.contains("\"effect_verdict\":\"unknown\""),
            "an evidence-free verdict must render the unknown word: {payload}"
        );

        engine
            .io
            .set_authority(false, true)
            .expect("a hand-back is storable");
        let handed = engine.tick().authority;
        assert!(handed.released);
        assert_eq!(handed.intent, ControlIntent::HandedOver);

        engine.io.disconnect();
        let closed = engine.tick().authority;
        assert!(
            closed.released,
            "disconnect must not quietly re-arm the console"
        );
        assert!(!closed.armed);
        assert_eq!(closed.intent, ControlIntent::HandedOver);
        assert!(
            closed.last_change_age_ms.is_some(),
            "the age of the last change survives a session boundary"
        );

        engine
            .io
            .set_authority(false, false)
            .expect("a dis-arm is storable");
        let back = engine.tick().authority;
        assert_eq!(back.intent, ControlIntent::HostDirect);
        assert!(!back.armed && !back.released);
    }

    /// Restating the same pair is not a change: the age keeps standing. A real change resets it,
    /// and the comparison is against the repeated reading, not against zero.
    #[test]
    fn a_repeated_belief_leaves_the_age_standing_and_a_changed_one_resets_it() {
        let mut engine = SerialLink::new();
        engine
            .io
            .set_authority(true, false)
            .expect("a belief is storable");
        std::thread::sleep(Duration::from_millis(40));
        engine
            .io
            .set_authority(true, false)
            .expect("the same belief is storable");
        let repeated = engine
            .tick()
            .authority
            .last_change_age_ms
            .expect("a changed belief reports an age");
        assert!(
            repeated >= 40,
            "re-sending the same pair reset the age instead of leaving it standing: {repeated} ms"
        );

        engine
            .io
            .set_authority(false, true)
            .expect("a hand-back is storable");
        let changed = engine
            .tick()
            .authority
            .last_change_age_ms
            .expect("a changed belief reports an age");
        assert!(
            changed < repeated,
            "a real change must reset the age ({changed} ms vs {repeated} ms)"
        );
    }

    #[test]
    fn the_belief_names_the_hold_or_stays_silent_for_one_state_only() {
        assert_eq!(heartbeat_authority_reason(true, false), None);
        assert_eq!(
            heartbeat_authority_reason(false, false),
            Some(HB_REASON_NOT_ARMED)
        );
        assert_eq!(
            heartbeat_authority_reason(true, true),
            Some(HB_REASON_HANDED_OVER)
        );
        assert_eq!(
            heartbeat_authority_reason(false, true),
            Some(HB_REASON_HANDED_OVER),
            "a hand-back outranks an un-armed desk"
        );
    }

    #[test]
    fn the_heartbeat_ladder_names_the_belief_between_the_structural_rules_and_the_board_rules() {
        let loaded = cmd(60, 0, 40, 0b011, 4);
        let all_stop = cmd(0, 0, 0, 0x00, 4);

        for latched in [false, true] {
            let gated =
                build_heartbeat_dto_with_authority(true, None, latched, 0, Some(900), true, false);
            assert_eq!(
                gated.reason.as_deref(),
                Some("no_command_yet"),
                "a belief must not dress up \"nothing was ever commanded\" as a suspension: {latched}"
            );
        }
        let armed =
            build_heartbeat_dto_with_authority(true, Some(loaded), false, 3, Some(17), true, false);
        assert!(armed.running, "an armed engine with a plain echo runs");
        assert_eq!(armed.reason, None);

        for (armed, released) in [(false, false), (true, true), (false, true)] {
            let dto =
                build_heartbeat_dto_with_authority(true, None, false, 0, None, armed, released);
            assert_eq!(
                dto.reason.as_deref(),
                Some("no_command_yet"),
                "armed={armed} released={released} with no echo"
            );
        }
        let closed =
            build_heartbeat_dto_with_authority(false, Some(loaded), false, 0, None, false, true);
        assert_eq!(closed.reason.as_deref(), Some("link_closed"));

        let unarmed = build_heartbeat_dto_with_authority(
            true,
            Some(loaded),
            false,
            7,
            Some(2500),
            false,
            false,
        );
        assert!(!unarmed.running);
        assert_eq!(unarmed.reason.as_deref(), Some(HB_REASON_NOT_ARMED));
        let back = build_heartbeat_dto_with_authority(
            true,
            Some(loaded),
            false,
            7,
            Some(2500),
            true,
            true,
        );
        assert_eq!(back.reason.as_deref(), Some(HB_REASON_HANDED_OVER));
        let both = build_heartbeat_dto_with_authority(
            true,
            Some(all_stop),
            true,
            7,
            Some(2500),
            false,
            true,
        );
        assert_eq!(both.reason.as_deref(), Some(HB_REASON_HANDED_OVER));
        let latched_only = build_heartbeat_dto_with_authority(
            true,
            Some(all_stop),
            true,
            7,
            Some(2500),
            true,
            false,
        );
        assert_eq!(latched_only.reason.as_deref(), Some("latched"));
        let bit3 = build_heartbeat_dto_with_authority(
            true,
            Some(cmd(0, 0, 0, 0x08, 4)),
            false,
            0,
            Some(900),
            true,
            false,
        );
        assert_eq!(bit3.reason.as_deref(), Some("suspended_selftest"));
        let bit3_held = build_heartbeat_dto_with_authority(
            true,
            Some(cmd(0, 0, 0, 0x08, 4)),
            false,
            0,
            Some(900),
            false,
            false,
        );
        assert_eq!(bit3_held.reason.as_deref(), Some(HB_REASON_NOT_ARMED));
        assert_eq!(unarmed.sent, 7);
        assert_eq!(unarmed.age_ms, Some(2500));

        // The belief-silent delegation is the identical ladder: the five arguments it takes
        // produce what the seven produce when the belief permits writing, for every shape.
        for last in [None, Some(loaded), Some(all_stop)] {
            for latched in [false, true] {
                let five = build_heartbeat_dto(true, last, latched, 2, Some(500));
                let seven = build_heartbeat_dto_with_authority(
                    true,
                    last,
                    latched,
                    2,
                    Some(500),
                    true,
                    false,
                );
                assert_eq!(
                    five, seven,
                    "the delegating form moved a verdict: {last:?} {latched}"
                );
            }
        }
    }

    #[test]
    fn a_held_write_answers_with_the_rule_that_holds_it_not_with_a_silent_no_op() {
        let engine = SerialLink::new();
        let refusal = engine.io.apply(&cmd(40, 40, 40, 0x07, 1)).unwrap_err();
        assert!(refusal.contains("link is not open"), "{refusal}");
        assert!(
            !refusal.contains("authority.armed"),
            "a closed link was described by its belief instead of its handle: {refusal}"
        );

        let not_armed = held_reason(HB_REASON_NOT_ARMED);
        assert!(not_armed.contains("authority.armed=false"), "{not_armed}");
        assert!(not_armed.contains("不往链路上写任何字节"), "{not_armed}");
        assert!(not_armed.contains("set_authority"), "{not_armed}");
        let handed = held_reason(HB_REASON_HANDED_OVER);
        assert!(handed.contains("authority.released"), "{handed}");
        assert!(handed.contains("不往链路上写任何字节"), "{handed}");
        assert!(handed.contains("板侧既有判据"), "{handed}");
        assert!(
            !not_armed.contains("authority.released"),
            "an un-armed desk was described as a handed-back one: {not_armed}"
        );

        for text in [not_armed, handed] {
            let lower = text.to_lowercase();
            for banned in [
                "param",
                "calib",
                "mode",
                "pid",
                "kp",
                "ki",
                "can",
                "ble",
                "s1",
                "s2",
                "lhm",
                "slip",
                "esp32",
                "tauri",
                "webview",
                "ack",
                "rtt",
                "timestamp",
                "rssi",
            ] {
                assert!(
                    !lower.contains(banned),
                    "the word {banned} reached a refusal: {text}"
                );
            }
        }
    }

    #[test]
    fn the_serial_engine_mode_is_selected_by_the_engine_builder_not_by_a_second_switch() {
        // The mode itself is pinned in `engine.rs`; this case exists so the serial file owns
        // one assertion about its own identity and the source slot it appends.
        let mut engine = SerialLink::new();
        let tick = engine.tick();
        assert_eq!(tick.engine, Engine::Serial);
        assert_eq!(tick.source, SourceDto::default());
        assert!(tick.telemetry.is_none());
        assert!(!tick.link.open);
    }

    // ---------------------------------------------------------------------------------------
    // M2 cross-audit fixes (F1): pending stop, liveness, feed denominator, connect race,
    // watermark ordering and the echo the wire actually carried.
    // ---------------------------------------------------------------------------------------

    /// The failed-stop retry outranks the ordinary re-send and is the one all-stop frame HB-7
    /// may not withhold. The ordinary plan (no pending stop) keeps the latch rule untouched.
    #[test]
    fn a_pending_stop_is_sent_ahead_of_the_last_command_and_is_exempt_from_hb7() {
        let stop = all_stop_echo(40);
        // No pending stop: the all-stop re-send is withheld while the latch is REPORTED (HB-7),
        // renewed as a non-clearing stop-hold while the latch is unreadable (R-A5), and goes out
        // verbatim once the board says it is clear.
        assert_eq!(heartbeat_frame(None, Some(stop), Some(true), 41), None);
        assert_eq!(
            heartbeat_frame(None, Some(stop), None, 41),
            Some(stop_hold_frame(&stop, 41)),
            "an unreadable latch must renew the stop without re-latching"
        );
        assert_eq!(
            heartbeat_frame(None, Some(stop), Some(false), 41),
            Some(all_stop_echo(41)),
            "a positively clear latch releases the ordinary all-stop re-send"
        );
        assert_eq!(
            heartbeat_frame(None, None, Some(true), 0),
            None,
            "nothing was ever commanded"
        );

        // The operator's stop that failed to leave is re-sent with only the seq advanced ...
        assert_eq!(
            heartbeat_frame(Some(stop), Some(stop), Some(true), 41),
            Some(all_stop_echo(41))
        );
        // ... even while the board reports a latch or has never answered, and even if no command
        // ever succeeded (last_command is None but the key press is still owed).
        for latch in [Some(true), None] {
            assert_eq!(
                heartbeat_frame(Some(stop), None, latch, 0),
                Some(all_stop_echo(0)),
                "a pending stop must not need a previous command or a clear latch ({latch:?})"
            );
        }
        // ... and it replaces a different last command rather than re-sending that one.
        assert_eq!(
            heartbeat_frame(Some(stop), Some(cmd(70, 0, 50, 0b011, 9)), Some(true), 10),
            Some(all_stop_echo(10))
        );
        // The exemption is narrow: an ordinary loaded re-send still obeys the plan.
        assert_eq!(
            heartbeat_frame(None, Some(cmd(70, 0, 50, 0b011, 11)), Some(true), 12),
            Some(cmd(70, 0, 50, 0b011, 12))
        );
    }

    /// Only a REAL write failure arms the retry. A closed link or a held belief is a refusal,
    /// not a stop that failed to leave — arming it there would send a stale stop after a later
    /// reconnect. The stop sentence names every state the retry needs.
    #[test]
    fn a_failed_all_stop_is_kept_pending_only_after_a_real_write_failure() {
        let link = SerialLink::new();
        assert_eq!(
            link.io.apply(&all_stop_echo(1)).unwrap_err(),
            "link is not open"
        );
        link.io.with_session(|session| {
            assert!(
                session.pending_stop.is_none(),
                "a closed-link refusal armed a retry"
            )
        });

        // The belief refusal is a refusal too; its sentence names the hold (the handle question
        // is asked first, so this arm is only reachable on an open link).
        assert!(held_reason_for(AuthorityHold::NotArmed).contains("authority.armed=false"));
        assert!(held_reason_for(AuthorityHold::HandedOver).contains("authority.released"));

        let err = "driver gone";
        let text = send_failure_message(&all_stop_echo(9), &err);
        assert!(text.contains("全停未发送"), "{text}");
        for needed in [
            "link.open=true",
            "link.alive=true",
            "authority.armed=true",
            "released=false",
            "待发",
        ] {
            assert!(
                text.contains(needed),
                "the stop sentence misses {needed}: {text}"
            );
        }
        assert_eq!(
            send_failure_message(&cmd(10, 0, 0, 0x01, 9), &err),
            err,
            "a non-stop failure keeps the library's own text"
        );
    }

    /// A present denominator must be finite and > 0; `None` is a stated absence and stays legal.
    #[test]
    fn a_non_positive_or_non_finite_denominator_is_refused_and_none_is_not() {
        let link = SerialLink::new();
        link.io
            .set_feedforward(true, None)
            .expect("an absence is legal");
        for bad in [0.0f32, -1.0, f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            let refusal = link.io.set_feedforward(true, Some(bad)).unwrap_err();
            assert!(refusal.contains("max_power_w"), "{refusal}");
            assert!(refusal.contains("有限且 > 0"), "{refusal}");
        }
        link.io.with_feed_mut(|feed| {
            assert_eq!(
                feed.ff_max_power_w, None,
                "a refused denominator was stored"
            );
            assert!(feed.ff_active, "a refused pair disturbed the accepted one");
        });
        link.io
            .set_feedforward(false, Some(640.0))
            .expect("a finite positive denominator is legal");
        assert_eq!(feed_max_power_refusal(None), None);
        assert_eq!(feed_max_power_refusal(Some(1.0)), None);
        assert!(feed_max_power_refusal(Some(0.0)).is_some());
    }

    /// The echo stored for the panel is the encoded frame (duties clamped by the library), not
    /// the request as typed: a request for 150 must read back 100, matching the tx unit.
    #[test]
    fn the_apply_echo_is_the_encoded_frame_not_the_unclamped_request() {
        let request = cmd(150, 250, 0, 0x00, 7);
        let packet = command::to_packet(&request).expect("the encoder clamps");
        let echo = command::from_decoded(&packet);
        assert_eq!((echo.pump_a, echo.pump_b, echo.fan), (100, 100, 0));
        assert_eq!(echo.seq, 7);
        assert_eq!(echo.switches, 0x00);
        let src = production_source();
        let body = body_of(&src, "fn apply_with(");
        assert!(
            body.contains("echo: command::from_decoded(&packet)"),
            "apply stores a request-shaped echo instead of the encoded frame"
        );
        assert!(
            !body.contains("echo: *cmd"),
            "the unclamped request reached the echo"
        );
        assert!(
            body.contains("session.clear_error_after_success(ErrorClass::Apply);"),
            "a successful write no longer settles even its own path's error"
        );
        assert!(
            !body.contains("session.error = None;"),
            "a successful apply must not blanket-clear an error another op earned"
        );
    }

    /// The watermark is read before the write at each write site: a frame that was already
    /// the newest when the bytes left is not the board's answer.
    #[test]
    fn every_write_site_reads_the_readback_watermark_before_it_writes() {
        let src = production_source();
        for (head, send) in [
            ("fn apply_with(", "client.send_control_flushed(&packet)"),
            (
                "pub fn replay(&self, index: u64)",
                "client.send_control_flushed(&packet)",
            ),
            ("fn pump_heartbeat(", "client.send_control_flushed(&packet)"),
            (
                "fn send_auto_frame(",
                "client.send_control_flushed(&packet)",
            ),
        ] {
            let body = body_of(&src, head);
            let watermark = body
                .find("let watermark = session.telemetry_frame_index();")
                .or_else(|| body.find("let watermark = self.telemetry_frame_index();"))
                .unwrap_or_else(|| panic!("{head} does not take a pre-write watermark"));
            let write = body
                .find(send)
                .unwrap_or_else(|| panic!("{head} has no send call"));
            assert!(
                watermark < write,
                "{head} reads the watermark after the write"
            );
        }
    }

    /// `service` asks whether the reader thread is alive before it pumps, closes a dead handle,
    /// and publishes the projection before releasing the session lock (so a command thread cannot
    /// slip a newer belief under a stale snapshot).
    #[test]
    fn service_closes_a_dead_link_and_publishes_before_it_releases_the_session() {
        assert!(link_should_close(false));
        assert!(!link_should_close(true));
        let src = production_source();
        let body = body_of(&src, "pub fn service(&self)");
        let liveness = body
            .find("link_should_close(alive)")
            .or_else(|| body.find("link_should_close(client.link_alive())"))
            .expect("service does not ask whether the reader thread is alive");
        let close = body
            .find("session.close_dead_link();")
            .expect("service never closes a dead handle");
        let pump = body
            .find("session.pump_heartbeat(live_mix, stop_epoch);")
            .expect("service never pumps");
        assert!(liveness < close && liveness < pump);
        let publish = body
            .find("*lock_now(&self.projection) = projection;")
            .expect("service never publishes");
        let drop_at = body
            .find("drop(session);")
            .expect("service never drops the session");
        assert!(
            publish < drop_at,
            "service releases the session lock before publishing the projection it built"
        );
        // The dead-link state itself: a closed session with a retained error and no heartbeat.
        let mut link = SerialLink::new();
        link.io.with_session_mut(|session| {
            session.last_command = Some(all_stop_echo(3));
            session.error = Some(SessionError::io(DEAD_LINK_REFUSAL.to_string()));
        });
        // A closed session is republished by the service step, exactly as a dead handle would be.
        link.io.service();
        let tick = link.tick();
        assert!(!tick.link.open);
        assert_eq!(tick.link.heartbeat.reason.as_deref(), Some("link_closed"));
        assert_eq!(tick.link.error.as_deref(), Some(DEAD_LINK_REFUSAL));
    }

    /// A second connect is refused by `client.is_some()` before the driver is touched, the open
    /// runs outside the session lock, and the install re-checks the same predicate. A failed open
    /// never clears a handle (that would turn a failed port change into a real disconnect).
    #[test]
    fn connect_refuses_a_second_handle_opens_outside_the_lock_and_never_clears_on_error() {
        let src = production_source();
        let body = body_of(&src, "pub fn connect(&self, port: &str, baud: u32)");
        let open_at = body
            .find("let opened = open_session(port, baud);")
            .expect("connect does not open outside the lock");
        // The one door to a real driver is still `BypassClient::open`, called exactly once, inside
        // the wrapper `connect` reaches — so the type-erasing step a test needs cannot become a
        // second open path.
        assert_eq!(
            count_line(&src, "BypassClient::open(port, baud)"),
            1,
            "`BypassClient::open` must stay the one open, reached through `open_session`"
        );
        let opener = body_of(&src, "fn open_session(port: &str, baud: u32)");
        assert!(
            opener.contains("BypassClient::open(port, baud)"),
            "`open_session` is no longer the wrapper around the library's one open"
        );

        let first_lock = body
            .find("let session = lock_now(&self.session);")
            .expect("connect has no pre-open check");
        let install_lock = body[open_at..]
            .find("let mut session = lock_now(&self.session);")
            .map(|at| at + open_at)
            .expect("connect installs without the session lock");
        assert!(
            first_lock < open_at,
            "the pre-open check must precede the driver call"
        );
        assert!(
            open_at < install_lock,
            "the driver call must precede the install"
        );
        assert!(
            body[first_lock..open_at].contains("if session.client.is_some()"),
            "the pre-open check does not read `client.is_some()`"
        );
        assert!(
            body[install_lock..].contains("if session.client.is_some()"),
            "the post-open race check is missing"
        );
        assert_eq!(
            count_line(body, "session.client = None;"),
            0,
            "connect can clear an installed handle on a failed open"
        );
        let refusal = already_connected_refusal("COM9");
        assert!(refusal.contains("已连接"), "{refusal}");
        assert!(refusal.contains("disconnect"), "{refusal}");
        assert!(refusal.contains("心跳也不会因此停"), "{refusal}");
    }

    /// Concurrent connects against an unopenable port: every attempt answers an error, no handle
    /// is ever installed, the session stays usable, and a service step still publishes.
    #[test]
    fn concurrent_connects_never_install_a_handle_and_leave_the_session_reusable() {
        let mut link = SerialLink::new();
        let barrier = Arc::new(std::sync::Barrier::new(6));
        let mut threads = Vec::new();
        for _ in 0..6 {
            let io = link.io();
            let barrier = Arc::clone(&barrier);
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                io.connect("COM_M2_AUDIT_NO_SUCH_PORT", 115200)
            }));
        }
        for thread in threads {
            let result = thread.join().expect("a connect thread must not panic");
            assert!(
                result.is_err(),
                "an unopenable port returned Ok: {result:?}"
            );
        }
        link.io.with_session(|session| {
            assert!(
                session.client.is_none(),
                "a failed concurrent connect installed a handle"
            );
            assert!(
                session.error.is_some(),
                "the failure left no error for the operator"
            );
        });
        link.io.service();
        let tick = link.tick();
        assert!(!tick.link.open, "a failed connect left the link open");
        assert!(tick.link.error.is_some());
        assert_eq!(tick.link.heartbeat.sent, 0);
    }
}

#[cfg(test)]
mod lock_boundary_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// The lock boundary as behaviour: while a service step is parked (the same shape a
    /// wedged driver would show), `tick` still reads the last projection without waiting.
    #[test]
    fn a_tick_never_waits_for_the_serial_session_lock() {
        let link = SerialLink::new();
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let service = {
            let io = link.io();
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            std::thread::spawn(move || {
                let mut session = lock_now(&io.session);
                entered.store(true, Ordering::SeqCst);
                while !release.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                session.error = None;
            })
        };
        let waited = Instant::now();
        while !entered.load(Ordering::SeqCst) && waited.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            entered.load(Ordering::SeqCst),
            "the service thread never entered the session lock"
        );
        let mut engine = link;
        let started = Instant::now();
        let tick = engine.tick();
        let elapsed = started.elapsed();
        release.store(true, Ordering::SeqCst);
        service.join().expect("the service thread must not panic");
        assert!(
            elapsed < Duration::from_millis(150),
            "tick waited {elapsed:?} on the session lock"
        );
        assert!(
            !tick.link.open,
            "the projection is the last published state"
        );
    }
}

/// The open-port behaviours a `cargo test` cannot reach through a driver: a reader thread that
/// stops, a board that has gone silent while the thread still runs, a write that fails, a ring with
/// units in it. [`FakeBoard`] is the stand-in; every assertion below is about the engine's own
/// decision, never about the fake.
///
/// These exist because the review found the corresponding guards green under mutation: `alive`
/// hard-wired, the pump's latch read passed as `None`, the closed-handle body emptied, the apply
/// echo reverted to the request, the replay and inject error classes erased by the next heartbeat,
/// a stale-alive link renewing its lease and the wire total read through a second lock. Each test
/// names the mutation it kills.
#[cfg(test)]
mod open_port_tests {
    use super::*;
    use crate::authority::{ControlIntent, EffectVerdict};
    use bypass_core::device::Device;
    use bypass_core::{
        OWNER_FAILSAFE, OWNER_HOST, STATUS_ADC_OK, STATUS_AHT_OK, STATUS_INA_OK, STATUS_OC_LATCHED,
        STATUS_SW_FAN, STATUS_SW_PUMP_A, STATUS_SW_PUMP_B, TelemetryPacket,
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    fn cmd(pump_a: u8, pump_b: u8, fan: u8, switches: u8, seq: u8) -> CommandDto {
        CommandDto {
            pump_a,
            pump_b,
            fan,
            switches,
            seq,
            self_test: false,
        }
    }

    /// The whole-byte all-stop shape as the fake board recorded it.
    fn packet_is_all_stop(packet: &ControlPacket) -> bool {
        packet.pump_a_duty == 0
            && packet.pump_b_duty == 0
            && packet.fan_duty == 0
            && packet.switches == 0
    }

    /// An open port, as data. Everything the engine asks a `BypassClient` for is answered from a
    /// field here, and every write is recorded instead of reaching a driver.
    #[derive(Default)]
    struct FakeBoard {
        alive: AtomicBool,
        manual_override: AtomicBool,
        device: Mutex<Option<Device>>,
        telemetry: Mutex<Option<TelemetrySnapshot>>,
        writes: Mutex<Vec<ControlPacket>>,
        injects: Mutex<Vec<SentFrame>>,
        write_error: Mutex<Option<String>>,
        /// `(total, ring)` — the same pair the real tap keeps, so `wire_tail` is the same shape.
        ring: Mutex<(u64, Vec<WireEntry>)>,
        debug: Mutex<Vec<String>>,
        stats: Mutex<TransceiverStats>,
    }

    impl FakeBoard {
        fn new() -> Arc<Self> {
            // A board a `connect` just opened: the reader thread is running, no frame yet.
            Arc::new(Self {
                alive: AtomicBool::new(true),
                ..Self::default()
            })
        }

        fn set_alive(&self, alive: bool) {
            self.alive.store(alive, Ordering::SeqCst);
        }

        fn report_device(&self, device: Device) {
            *lock_now(&self.device) = Some(device);
        }

        /// Publish one telemetry snapshot that was received `age_ms` ago — the only way to make a
        /// live reader project a stale frame.
        fn serve_frame(&self, packet: TelemetryPacket, age_ms: u64, frame_index: u64) {
            let received_at = Instant::now()
                .checked_sub(Duration::from_millis(age_ms))
                .expect("this process is older than the age the test asks for");
            *self.telemetry.lock().unwrap_or_else(|e| e.into_inner()) = Some(TelemetrySnapshot {
                packet,
                received_at,
                frame_index,
            });
        }

        fn push_unit(&self, tx: bool, bytes: &[u8]) {
            let mut ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
            ring.0 += 1;
            let index = ring.0;
            ring.1.push(WireEntry {
                index,
                ms: index * 10,
                tx,
                bytes: bytes.to_vec(),
            });
        }

        fn writes(&self) -> Vec<ControlPacket> {
            self.writes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }

        fn fail_writes(&self, on: bool) {
            *self.write_error.lock().unwrap_or_else(|e| e.into_inner()) = if on {
                Some("Serial error: 端口在写出中途消失".to_string())
            } else {
                None
            };
        }
    }

    impl SessionClient for FakeBoard {
        fn link_alive(&self) -> bool {
            self.alive.load(Ordering::SeqCst)
        }

        fn device(&self) -> Option<Device> {
            *lock_now(&self.device)
        }

        fn set_legacy_manual_override(&self, active: bool) -> bool {
            if active && self.device() != Some(Device::Legacy { confirmed: true }) {
                return false;
            }
            self.manual_override.store(active, Ordering::SeqCst);
            true
        }

        fn legacy_manual_override(&self) -> bool {
            self.manual_override.load(Ordering::SeqCst)
        }

        fn get_telemetry(&self) -> Option<TelemetrySnapshot> {
            *self.telemetry.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn send_control_flushed(&self, packet: &ControlPacket) -> Result<(), String> {
            if let Some(err) = self
                .write_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                return Err(err);
            }
            self.writes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(*packet);
            self.push_unit(true, &packet.encode());
            self.stats
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .tx_frames += 1;
            Ok(())
        }

        fn send_rejected_all_stop_frame(&self, seq: u8) -> Result<SentFrame, String> {
            if let Some(err) = self
                .write_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                return Err(err);
            }
            // The library primitive's own construction, byte for byte: a legal all-stop frame with
            // exactly one corrupted byte (the checksum).
            let mut bytes = ControlPacket::new(0, 0, 0, 0x00, seq).encode();
            let xor_correct = bytes[7];
            bytes[7] ^= 0xFF;
            let sent = SentFrame {
                bytes,
                seq,
                xor_correct,
            };
            self.injects
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(sent);
            self.push_unit(true, &sent.bytes);
            Ok(sent)
        }

        fn wire_entry_at(&self, index: u64) -> Option<WireEntry> {
            self.ring
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .1
                .iter()
                .find(|entry| entry.index == index)
                .cloned()
        }

        fn wire_tail(&self, limit: usize) -> WireTail {
            let ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
            let skipped = ring.1.len().saturating_sub(limit);
            WireTail {
                total: ring.0,
                entries: ring.1[skipped..].to_vec(),
            }
        }

        fn stats(&self) -> TransceiverStats {
            *self.stats.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn drain_debug(&self, max: usize) -> Vec<String> {
            let mut lines = self.debug.lock().unwrap_or_else(|e| e.into_inner());
            let n = max.min(lines.len());
            lines.drain(..n).collect()
        }

        fn debug_lines_evicted(&self) -> u64 {
            0
        }
    }

    /// A link whose session holds `board` — the exact state `connect` leaves behind, built without
    /// a driver. The projection is the one `connect` publishes.
    fn fake_link(board: &Arc<FakeBoard>) -> (SerialLink, Arc<SerialIo>) {
        let mut session = Session::closed();
        session.client = Some(Arc::clone(board) as Arc<dyn SessionClient>);
        session.port = "FAKE".to_string();
        session.baud = 115_200;
        let projection = SerialProjection::open_empty(&session);
        let io = Arc::new(SerialIo {
            session: Mutex::new(session),
            source_state: SourceState::new(),
            feed: Mutex::new(FeedRun::measured()),
            projection: Mutex::new(projection),
            stop_epoch: AtomicU64::new(0),
        });
        (
            SerialLink {
                io: Arc::clone(&io),
            },
            io,
        )
    }

    /// `link.alive` is the reader thread's own answer, in both directions, and a stopped thread
    /// closes the handle. Mutation: hard-wire `alive: false` (or drop the `link_alive()` wiring)
    /// and the first assertion fails; delete the close branch and the second half does.
    #[test]
    fn the_projected_link_alive_is_the_reader_threads_own_answer() {
        let board = FakeBoard::new();
        let (mut link, io) = fake_link(&board);

        io.service();
        let open = link.tick();
        assert!(open.link.open);
        assert!(
            open.link.alive,
            "a running reader thread must project alive=true"
        );
        assert_eq!(open.link.error, None);

        board.set_alive(false);
        io.service();
        let closed = link.tick();
        assert!(
            !closed.link.alive,
            "a stopped reader thread must project alive=false"
        );
        assert!(!closed.link.open);
        assert_eq!(closed.link.error.as_deref(), Some(DEAD_LINK_REFUSAL));
    }

    /// The closed-handle body, field by field: the handle is gone (so nothing can write through
    /// it), the owed stop is gone with it, and the error says why. Mutation: empty
    /// `close_dead_link`'s body and the handle stays installed, the link keeps projecting open and
    /// the stale error survives.
    #[test]
    fn a_dead_reader_thread_drops_the_handle_and_the_owed_stop_with_it() {
        let board = FakeBoard::new();
        let (mut link, io) = fake_link(&board);
        io.set_authority(true, false).expect("a belief is storable");
        io.with_session_mut(|session| {
            session.last_command = Some(cmd(40, 40, 40, 0x07, 3));
            session.pending_stop = Some(cmd(0, 0, 0, 0x00, 4));
            session.error = Some(SessionError::io("一条更早的驱动错误"));
        });

        board.set_alive(false);
        io.service();

        io.with_session(|session| {
            assert!(
                session.client.is_none(),
                "a dead reader thread left the handle installed"
            );
            assert!(
                session.pending_stop.is_none(),
                "an owed stop survived the closed handle"
            );
            assert_eq!(
                session
                    .error
                    .as_ref()
                    .map(|error| (error.class, error.text.as_str())),
                Some((ErrorClass::Io, DEAD_LINK_REFUSAL)),
                "the close must replace the earlier error with the reason it closed"
            );
        });
        assert!(
            board.writes().is_empty(),
            "service pumped a heartbeat through a dead reader"
        );
        let tick = link.tick();
        assert!(!tick.link.open);
        assert_eq!(tick.link.heartbeat.reason.as_deref(), Some("link_closed"));
    }

    /// The stale-alive rule: a reader thread that still runs over a board that has been silent past
    /// its own lease window stops the heartbeat and closes the link. Mutation: delete the
    /// `silent_for` arm and the second `service` pumps a heartbeat into the silent link and keeps
    /// projecting it open.
    #[test]
    fn a_live_reader_over_silent_telemetry_stops_renewing_the_lease_and_closes() {
        // The pure rule, including the boundary: the window itself is still inside the lease, and
        // "never answered" is not judged here.
        assert_eq!(
            silent_for(None),
            None,
            "a link that never answered is not a stale one"
        );
        assert_eq!(silent_for(Some(HOST_CTRL_TIMEOUT_MS)), None);
        assert_eq!(
            silent_for(Some(HOST_CTRL_TIMEOUT_MS + 1)),
            Some(HOST_CTRL_TIMEOUT_MS + 1)
        );

        let board = FakeBoard::new();
        let (mut link, io) = fake_link(&board);
        io.set_authority(true, false).expect("a belief is storable");
        io.with_session_mut(|session| session.last_command = Some(cmd(60, 30, 10, 0b101, 7)));

        // Inside the window the pump still runs.
        board.serve_frame(TelemetryPacket::default(), HOST_CTRL_TIMEOUT_MS - 300, 1);
        io.service();
        assert_eq!(
            board.writes().len(),
            1,
            "a fresh-enough link must keep its heartbeat"
        );
        assert!(link.tick().link.open);

        // Past the window: the cadence is made due again, so only the stale rule can withhold it.
        board.serve_frame(TelemetryPacket::default(), HOST_CTRL_TIMEOUT_MS + 600, 1);
        io.with_session_mut(|session| session.hb_last_tx_attempt = None);
        io.service();
        assert_eq!(
            board.writes().len(),
            1,
            "a stale-alive link renewed the lease"
        );
        let tick = link.tick();
        assert!(
            !tick.link.open,
            "a silent link must be closed, not projected as an open one"
        );
        let error = tick.link.error.as_deref().expect("the close must say why");
        assert!(error.contains("telemetry"), "{error}");
        assert!(error.contains("2 s 租约窗口"), "{error}");
        assert_eq!(tick.link.heartbeat.reason.as_deref(), Some("link_closed"));
    }

    #[test]
    fn confirmed_legacy_service_renews_commands_and_retries_the_owed_stop() {
        let board = FakeBoard::new();
        board.report_device(Device::Legacy { confirmed: true });
        let (_, io) = armed_auto(&board);
        let manual = cmd(60, 30, 10, 0x07, 7);
        io.apply(&manual).unwrap();
        io.with_session_mut(|session| session.hb_last_tx_attempt = None);
        io.service();
        let writes = board.writes();
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[1], ControlPacket::new(60, 30, 10, 0x07, 8));

        let stop = cmd(0, 0, 0, 0, 9);
        board.fail_writes(true);
        assert!(io.apply(&stop).is_err());
        io.with_session_mut(|session| {
            assert_eq!(session.pending_stop, Some(stop));
            session.hb_last_tx_attempt = None;
        });
        board.fail_writes(false);
        io.service();
        let writes = board.writes();
        assert_eq!(writes.len(), 3);
        assert!(packet_is_all_stop(&writes[2]));

        board.fail_writes(true);
        assert!(io.apply(&stop).is_err());
        board.fail_writes(false);
        board.report_device(Device::Identifying);
        io.service();
        io.with_session(|session| {
            assert!(session.last_command.is_none());
            assert!(session.pending_stop.is_none());
            assert!(session.last_seq.is_none());
        });
        board.report_device(Device::Legacy { confirmed: false });
        io.service();
        assert_eq!(board.writes(), writes);
    }

    #[test]
    fn manual_override_renews_operator_output_on_silence_until_checks_are_restored() {
        let board = FakeBoard::new();
        board.report_device(Device::Legacy { confirmed: true });
        let (mut link, io) = armed_auto(&board);
        io.set_manual_override(true).unwrap();
        assert!(
            board.writes().is_empty(),
            "toggling the mode must not send a duty frame"
        );
        let target = cmd(45, 35, 25, 0x07, 8);
        io.apply(&target).unwrap();
        board.serve_frame(good_packet(), HOST_CTRL_TIMEOUT_MS + 10, 2);
        io.with_session_mut(|session| session.hb_last_tx_attempt = None);
        io.service();
        assert!(link.tick().link.open);
        assert_eq!(
            board.writes(),
            vec![
                ControlPacket::new(45, 35, 25, 0x07, 8),
                ControlPacket::new(45, 35, 25, 0x07, 9)
            ]
        );
        io.set_manual_override(false).unwrap();
        io.service();
        assert!(!link.tick().link.open);
        assert_eq!(
            board.writes().len(),
            2,
            "restoring the mode does not write a substitute output"
        );
    }

    #[test]
    fn an_unchanged_heartbeat_keeps_the_answered_verdict() {
        let board = FakeBoard::new();
        board.report_device(Device::Legacy { confirmed: true });
        let (mut link, io) = armed_auto(&board);
        io.apply(&cmd(30, 30, 20, 0x07, 7)).unwrap();

        board.serve_frame(good_packet(), 0, 2);
        io.service();
        assert_eq!(
            link.tick().authority.effect_verdict,
            EffectVerdict::Matching
        );

        io.with_session_mut(|session| session.hb_last_tx_attempt = None);
        io.service();
        assert_eq!(board.writes().len(), 2, "the heartbeat must actually leave");
        assert_eq!(board.writes()[1], ControlPacket::new(30, 30, 20, 0x07, 8));
        assert_eq!(
            link.tick().authority.effect_verdict,
            EffectVerdict::Matching
        );

        io.apply(&cmd(45, 30, 20, 0x07, 9)).unwrap();
        io.service();
        assert_eq!(link.tick().authority.effect_verdict, EffectVerdict::Unknown);

        board.serve_frame(good_packet(), 0, 3);
        io.with_session_mut(|session| session.hb_last_tx_attempt = None);
        io.service();
        assert_eq!(
            link.tick().authority.effect_verdict,
            EffectVerdict::Contradicted
        );

        io.disconnect();
        assert_eq!(link.tick().authority.effect_verdict, EffectVerdict::Unknown);
    }

    #[test]
    fn retrying_an_operator_stop_needs_its_own_readback() {
        let board = FakeBoard::new();
        board.report_device(Device::Legacy { confirmed: true });
        let (mut link, io) = armed_auto(&board);
        io.apply(&cmd(0, 0, 0, 0, 7)).unwrap();

        let stopped = auto_packet(OWNER_HOST, (0, 0, 0), 0);
        board.serve_frame(stopped, 0, 2);
        io.service();
        assert_eq!(
            link.tick().authority.effect_verdict,
            EffectVerdict::Matching
        );

        board.fail_writes(true);
        assert!(io.apply(&cmd(0, 0, 0, 0, 8)).is_err());
        board.fail_writes(false);
        io.with_session_mut(|session| session.hb_last_tx_attempt = None);
        io.service();
        let writes = board.writes();
        assert_eq!(writes.len(), 2);
        assert!(packet_is_all_stop(&writes[1]));
        assert_eq!(link.tick().authority.effect_verdict, EffectVerdict::Unknown);

        board.serve_frame(stopped, 0, 3);
        io.service();
        assert_eq!(
            link.tick().authority.effect_verdict,
            EffectVerdict::Matching
        );
    }

    /// The pump's latch gate reads the snapshot it just fetched. A positively clear latch must let
    /// the all-stop re-send out (that frame is the clearance); a latched board must withhold it.
    /// Mutation: pass `None` in place of `latch` into `heartbeat_frame` and the clear-latch half
    /// stops sending; the pure `heartbeat_plan` tests stay green, which is why this drives `service`.
    #[test]
    fn the_pump_reads_the_latch_from_the_snapshot_it_fetched() {
        let board = FakeBoard::new();
        let (_, io) = fake_link(&board);
        io.set_authority(true, false).expect("a belief is storable");
        board.serve_frame(TelemetryPacket::default(), 5, 1); // status_flags = 0: latch clear
        io.with_session_mut(|session| {
            session.last_command = Some(cmd(0, 0, 0, 0x00, 7));
            session.hb_last_tx_attempt = None;
        });
        io.service();
        assert_eq!(
            board.writes().len(),
            1,
            "a clear latch must let the all-stop heartbeat through (passing None withholds it)"
        );

        let board = FakeBoard::new();
        let (mut link, io) = fake_link(&board);
        io.set_authority(true, false).expect("a belief is storable");
        let mut latched = TelemetryPacket::default();
        latched.status_flags |= STATUS_OC_LATCHED;
        board.serve_frame(latched, 5, 1);
        io.with_session_mut(|session| {
            session.last_command = Some(cmd(0, 0, 0, 0x00, 7));
            session.hb_last_tx_attempt = None;
        });

        io.service();
        assert!(
            board.writes().is_empty(),
            "a latched board's all-stop heartbeat was not withheld"
        );
        let tick = link.tick();
        assert!(!tick.link.heartbeat.running);
        assert_eq!(tick.link.heartbeat.reason.as_deref(), Some("latched"));
        assert_eq!(tick.link.heartbeat.sent, 0);
    }

    /// The panel's echo is the encoded frame the wire carried, not the request as typed, and the
    /// readback watermark is the frame index read BEFORE the write. Mutation: delete
    /// `session.last_command = Some(echo)` (nothing to re-send and no echo) or store `*cmd` (the
    /// panel would read 150 where the wire carried 100).
    #[test]
    fn the_apply_echo_the_panel_reads_is_the_frame_the_wire_carried() {
        let board = FakeBoard::new();
        let (mut link, io) = fake_link(&board);
        board.serve_frame(TelemetryPacket::default(), 5, 41);
        io.set_authority(true, false).expect("a belief is storable");

        io.apply(&cmd(150, 250, 0, 0x00, 7))
            .expect("an armed fake writes");
        io.with_session(|session| {
            let echo = session
                .last_command
                .expect("a successful write must leave an echo");
            assert_eq!(
                (echo.pump_a, echo.pump_b, echo.fan, echo.switches, echo.seq),
                (100, 100, 0, 0x00, 7),
                "the echo is the encoded frame, not the request"
            );
            assert_eq!(
                session.command_frame_index,
                Some(41),
                "the watermark is the frame index read before the write"
            );
        });
        io.service();
        let echoed = link
            .tick()
            .command
            .expect("the projection must carry the echo the write stored");
        assert_eq!(
            (echoed.pump_a, echoed.pump_b, echoed.fan, echoed.seq),
            (100, 100, 0, 7)
        );
    }

    /// A `replay` refusal is that path's own judgement, and neither a successful `apply` nor the
    /// heartbeat that follows it answers it. Mutation: restore the blanket `session.error = None`
    /// in the apply/pump success arms and this fails on the first assertion after the apply.
    #[test]
    fn a_replay_refusal_survives_the_next_apply_and_heartbeat() {
        let board = FakeBoard::new();
        let (mut link, io) = fake_link(&board);
        board.serve_frame(TelemetryPacket::default(), 5, 1);
        io.set_authority(true, false).expect("a belief is storable");

        // Gate 5 (`command::validate`): bit3 riding beside a duty is not a legal frame.
        board.push_unit(true, &ControlPacket::new(10, 0, 0, 0x08, 1).encode());
        let reason = match io.replay(1) {
            ReplayOutcome::Refused(reason) => reason,
            other => panic!("a bit3 frame beside a duty must be refused, got {other:?}"),
        };
        assert!(reason.contains("自检帧的占空比"), "{reason}");
        let refusal = io
            .with_session(|session| session.error_text())
            .expect("a named gate refusal reaches link.error");
        assert_eq!(refusal, reason);
        io.with_session(|session| {
            assert_eq!(
                session.error.as_ref().map(|error| error.class),
                Some(ErrorClass::Replay)
            )
        });

        io.apply(&cmd(30, 30, 20, 0x07, 8))
            .expect("an armed fake writes");
        assert_eq!(
            io.with_session(|session| session.error_text()).as_deref(),
            Some(refusal.as_str()),
            "a successful apply erased a replay refusal"
        );

        io.with_session_mut(|session| session.hb_last_tx_attempt = None);
        io.service();
        assert!(
            board.writes().len() >= 2,
            "the heartbeat did not run, so it proves nothing"
        );
        assert_eq!(
            io.with_session(|session| session.error_text()).as_deref(),
            Some(refusal.as_str()),
            "a heartbeat success erased a replay refusal"
        );
        let tick = link.tick();
        assert_eq!(tick.link.error.as_deref(), Some(refusal.as_str()));
    }

    /// The other half of the classification: a driver error IS cleared by the next success, while an
    /// `inject_bad_ctrl` refusal is cleared only by an inject that actually lands. Mutation: clear
    /// everything on success (the driver half passes, the inject half fails) or clear nothing (the
    /// driver half fails).
    #[test]
    fn a_driver_error_is_cleared_by_the_next_success_while_an_inject_refusal_is_not() {
        let board = FakeBoard::new();
        let (mut link, io) = fake_link(&board);
        board.serve_frame(TelemetryPacket::default(), 5, 1);
        io.set_authority(true, false).expect("a belief is storable");

        board.fail_writes(true);
        io.apply(&cmd(30, 30, 20, 0x07, 1))
            .expect_err("a failed write is an error");
        io.with_session(|session| {
            assert_eq!(
                session.error.as_ref().map(|error| error.class),
                Some(ErrorClass::Io)
            )
        });
        board.fail_writes(false);
        io.apply(&cmd(30, 30, 20, 0x07, 2))
            .expect("the write now lands");
        io.with_session(|session| {
            assert!(
                session.error.is_none(),
                "a successful write left a driver error pinned"
            )
        });

        io.set_authority(false, false)
            .expect("a dis-arm is storable");
        assert!(matches!(io.inject_bad_ctrl(), InjectOutcome::Refused(_)));
        io.with_session(|session| {
            assert_eq!(
                session.error.as_ref().map(|error| error.class),
                Some(ErrorClass::Inject)
            )
        });
        io.set_authority(true, false).expect("a re-arm is storable");
        io.apply(&cmd(30, 30, 20, 0x07, 3))
            .expect("the write lands");
        io.with_session(|session| {
            assert_eq!(
                session.error.as_ref().map(|error| error.class),
                Some(ErrorClass::Inject),
                "an apply success erased an inject refusal"
            )
        });

        assert!(matches!(io.inject_bad_ctrl(), InjectOutcome::Sent { .. }));
        io.with_session(|session| {
            assert!(
                session.error.is_none(),
                "a successful inject left its own refusal standing"
            )
        });
        let tick = link.tick();
        assert_eq!(tick.link.error, None);
    }

    /// The `LinkSource` half of the two settings is the same session the command gate reaches.
    /// Mutation: make either trait override a no-op (or write only one field) and the projection or
    /// the session read below changes.
    #[test]
    fn the_trait_half_of_the_belief_and_the_feed_lands_in_the_one_session() {
        let board = FakeBoard::new();
        let (mut link, io) = fake_link(&board);

        LinkSource::set_authority(&mut link, true, false)
            .expect("the engine binds the belief host");
        assert_eq!(
            io.with_session(|session| (session.authority_armed, session.authority_released)),
            (true, false),
            "the trait override wrote a different belief than the handle"
        );
        let tick = link.tick();
        assert!(
            tick.authority.armed,
            "the projection did not see the trait's registration"
        );
        assert!(!tick.authority.released);
        assert_eq!(tick.authority.intent, ControlIntent::HostDirect);

        LinkSource::set_feedforward(&mut link, true, Some(640.0))
            .expect("the engine binds the feed host");
        assert_eq!(
            io.feed_parameters(),
            (true, Some(640.0)),
            "the trait override dropped a feed parameter"
        );

        assert_eq!(
            LinkSource::set_authority(&mut link, true, true).unwrap_err(),
            ARMED_AND_RELEASED_REFUSAL
        );
        assert!(
            io.with_session(|session| session.authority_armed && !session.authority_released),
            "the refused pair was stored"
        );
    }

    /// A steady frame for the auto tests: 33.0 / 32.0 / 24.0 °C (deci-°C on the wire), all
    /// switches closed, all three validity bits set (a valid INA sample is what arms the
    /// firmware's 5 A trip), owner/applied supplied by the case.
    fn auto_packet(owner: u8, applied: (u8, u8, u8), status: u8) -> TelemetryPacket {
        TelemetryPacket {
            t_water_in: 330,
            t_water_out: 320,
            t_ambient: 240,
            status_flags: STATUS_ADC_OK
                | STATUS_AHT_OK
                | STATUS_INA_OK
                | STATUS_SW_PUMP_A
                | STATUS_SW_PUMP_B
                | STATUS_SW_FAN
                | status,
            owner,
            applied_pump_a_duty: applied.0,
            applied_pump_b_duty: applied.1,
            applied_fan_duty: applied.2,
            ..TelemetryPacket::default()
        }
    }

    fn good_packet() -> TelemetryPacket {
        auto_packet(OWNER_HOST, (30, 30, 20), 0)
    }

    fn armed_auto(board: &Arc<FakeBoard>) -> (SerialLink, Arc<SerialIo>) {
        let (link, io) = fake_link(board);
        io.set_authority(true, false).expect("a belief is storable");
        board.serve_frame(good_packet(), 5, 1);
        (link, io)
    }

    #[test]
    fn confirmed_legacy_auto_continues_until_confirmation_is_revoked() {
        let board = FakeBoard::new();
        board.report_device(Device::Legacy { confirmed: true });
        let (_, io) = armed_auto(&board);
        assert!(io.set_host_auto(true).unwrap().active);
        io.service();
        io.service();
        assert_eq!(board.writes().len(), 2);
        assert_eq!(io.host_auto_active(), Some(true));

        board.report_device(Device::Identifying);
        io.service();
        assert_eq!(io.host_auto_active(), Some(false));
        assert_eq!(board.writes().len(), 2);
    }

    #[test]
    fn legacy_override_uses_temperatures_despite_board_warnings_and_restores_the_gate() {
        let board = FakeBoard::new();
        board.report_device(Device::Legacy { confirmed: true });
        let (_, io) = armed_auto(&board);
        let mut warning = auto_packet(OWNER_FAILSAFE, (20, 20, 10), STATUS_OC_LATCHED);
        warning.status_flags &=
            !(STATUS_INA_OK | STATUS_SW_PUMP_A | STATUS_SW_PUMP_B | STATUS_SW_FAN);
        board.serve_frame(warning, 5, 2);
        assert!(io.set_host_auto(true).is_err());

        io.set_manual_override(true).unwrap();
        assert!(io.set_host_auto(true).unwrap().active);
        io.service();
        board.serve_frame(warning, 5, 3);
        io.service();
        let writes = board.writes();
        assert_eq!(writes.len(), 2);
        assert!(writes.iter().all(|frame| frame.switches == 0x07));

        io.set_manual_override(false).unwrap();
        io.service();
        assert_eq!(board.writes().len(), 2);
        let state = io.set_host_auto(false).unwrap();
        assert_eq!(state.reason.as_deref(), Some("latched"));
        assert!(state.heartbeat_suspended);
    }

    #[test]
    fn legacy_override_requires_fresh_temperatures_and_sends_the_calibrated_fallback_once() {
        let fallback = FallbackDuties {
            pump_a: 35,
            pump_b: 42,
            fan: 60,
        };
        for (age_ms, invalid_flag, reason) in [
            (251, 0, "stale"),
            (5, STATUS_ADC_OK, "sensor_invalid"),
            (5, STATUS_AHT_OK, "sensor_invalid"),
        ] {
            let board = FakeBoard::new();
            board.report_device(Device::Legacy { confirmed: true });
            let (_, io) = armed_auto(&board);
            io.set_manual_override(true).unwrap();
            io.set_host_fallback(fallback);
            assert!(board.writes().is_empty());

            let mut invalid = good_packet();
            invalid.status_flags &= !invalid_flag;
            board.serve_frame(invalid, age_ms, 2);
            assert!(io.set_host_auto(true).is_err());
            assert!(board.writes().is_empty());

            board.serve_frame(good_packet(), 5, 3);
            assert!(io.set_host_auto(true).unwrap().active);
            io.service();
            board.serve_frame(invalid, age_ms, 4);
            io.service();
            io.service();
            let writes = board.writes();
            assert_eq!(writes.len(), 2, "{reason}");
            let safe = writes[1];
            assert_eq!(
                (
                    safe.pump_a_duty,
                    safe.pump_b_duty,
                    safe.fan_duty,
                    safe.switches
                ),
                (fallback.pump_a, fallback.pump_b, fallback.fan, 0x07),
            );
            let state = io.set_host_auto(false).unwrap();
            assert_eq!(state.reason.as_deref(), Some(reason));
            assert!(state.heartbeat_suspended);
        }
    }

    /// One frame per service pass, fixed switch byte, and the heartbeat does not also fire:
    /// auto is the lease renewer while it runs.
    #[test]
    fn auto_writes_one_frame_per_service_step_with_the_fixed_switch_byte() {
        let board = FakeBoard::new();
        let (mut link, io) = armed_auto(&board);
        let state = io.set_host_auto(true).expect("armed and fresh");
        assert!(state.active);
        assert_eq!(state.phase, "running");
        assert_eq!(state.reason, None);

        io.service();
        let writes = board.writes();
        assert_eq!(writes.len(), 1, "the first service pass did not write");
        assert_eq!(writes[0].switches, 0x07, "auto changed the switch byte");
        assert!(
            writes[0].pump_a_duty >= 20,
            "pump below the auto floor: {writes:?}"
        );
        assert!(writes[0].fan_duty <= 100);

        io.service();
        assert_eq!(board.writes().len(), 2, "the next 50 ms pass did not write");
        io.with_session(|session| {
            assert_eq!(
                session.hb_sent, 0,
                "auto renewed the lease; the heartbeat also fired"
            )
        });
        assert!(
            link.tick().command.is_some(),
            "the auto frame is the session echo"
        );
    }

    /// The widened command's live half on the shipping engine: calibration handed in with an
    /// enable reconfigures the same controller, and the next 20 Hz frame carries it.
    #[test]
    fn a_calibration_passed_with_the_switch_reconfigures_the_running_loop() {
        let board = FakeBoard::new();
        let (_, io) = armed_auto(&board);
        io.set_host_auto(true).expect("armed and fresh");
        io.service();
        assert_eq!(board.writes().len(), 1);

        // The board now reads back 50/50/20; a factory controller with delta 1 °C would slew
        // the pumps down toward their 30 % floor.
        board.serve_frame(auto_packet(OWNER_HOST, (50, 50, 20), 0), 5, 2);
        let settings = AutoSettings {
            params: bypass_auto::AutoParams {
                pump_min_pct: 50.0,
                ..bypass_auto::AutoParams::factory()
            },
            sensors: bypass_auto::SensorCalibration::identity(),
        };
        let state = io
            .set_host_auto_with_settings(Some(true), Some(settings))
            .expect("a live edit keeps the run");
        assert!(state.active);
        io.service();
        let writes = board.writes();
        assert_eq!(writes.len(), 2, "the calibrated tick did not write");
        assert_eq!(writes[1].pump_a_duty, 50, "the live 50 % floor was ignored");
        assert_eq!(writes[1].pump_b_duty, 50);
        io.with_session(|session| {
            assert!(
                session.auto.is_running(),
                "a calibration edit stopped the run"
            );
            // The firmware's dynamic clamp moves the pump integral to `out_min - Kp*e` = 70
            // on this negative-error tick; that quirk is the S2 behaviour, not a calibration
            // leak. What matters is that the run survived and the floor held.
            assert_eq!(session.auto.integrals().1, 70.0);
        });
    }

    /// The belief gate applies to auto exactly as it does to `apply`, and a disarm stops the
    /// loop without another byte.
    #[test]
    fn auto_start_is_gated_by_the_belief_and_disarm_stops_every_byte() {
        let board = FakeBoard::new();
        let (_, io) = fake_link(&board);
        board.serve_frame(good_packet(), 5, 1);
        let refusal = io.set_host_auto(true).unwrap_err();
        assert!(refusal.contains("armed"), "{refusal}");
        assert!(
            board.writes().is_empty(),
            "an unarmed auto start wrote a byte"
        );

        io.set_authority(true, false).unwrap();
        assert!(io.set_host_auto(true).unwrap().active);
        io.service();
        assert_eq!(board.writes().len(), 1);

        io.set_authority(false, false).unwrap();
        io.service();
        assert_eq!(board.writes().len(), 1, "a byte left after disarm");
        io.with_session(|session| {
            assert_eq!(
                session.auto.integrals(),
                (0.0, 30.0),
                "disarm did not reset the PI"
            );
            assert!(!session.auto.is_running());
        });
        let state = io.set_host_auto(false).unwrap();
        assert!(!state.active);
        assert_eq!(state.reason.as_deref(), Some("disarm"));
    }

    /// Manual `apply` and the all-stop shape both preempt auto; neither can be re-armed by
    /// the loop itself.
    #[test]
    fn manual_apply_and_all_stop_preempt_auto_and_nothing_resumes() {
        let board = FakeBoard::new();
        let (_, io) = armed_auto(&board);
        io.set_host_auto(true).unwrap();
        io.service();
        assert_eq!(board.writes().len(), 1);

        io.apply(&cmd(40, 40, 40, 0x07, 7))
            .expect("a manual frame writes");
        assert_eq!(board.writes().len(), 2);
        assert_eq!(board.writes()[1].pump_a_duty, 40);
        io.service();
        assert_eq!(board.writes().len(), 2, "auto resumed after a manual apply");
        io.with_session(|session| assert!(!session.auto.is_running()));

        board.serve_frame(good_packet(), 5, 2);
        io.set_host_auto(true)
            .expect("an explicit restart is allowed");
        io.service();
        assert_eq!(board.writes().len(), 3);
        io.apply(&cmd(0, 0, 0, 0x00, 8))
            .expect("the all-stop writes");
        assert_eq!(board.writes().len(), 4);
        io.service();
        assert_eq!(board.writes().len(), 4, "auto resurrected the all-stop");
        io.with_session(|session| assert!(!session.auto.is_running()));
    }

    /// Owner 2 is a hold: no byte, no latch clear, heartbeat suspended; the firmware fallback
    /// keeps the outputs.
    #[test]
    fn owner_two_stops_auto_without_a_byte_and_suspends_the_heartbeat() {
        let board = FakeBoard::new();
        let (mut link, io) = armed_auto(&board);
        io.set_host_auto(true).unwrap();
        io.service();
        assert_eq!(board.writes().len(), 1);

        board.serve_frame(auto_packet(OWNER_FAILSAFE, (20, 20, 10), 0), 5, 2);
        io.service();
        assert_eq!(
            board.writes().len(),
            1,
            "auto wrote while the board was in fallback"
        );
        let state = io.set_host_auto(false).unwrap();
        assert!(!state.active);
        assert_eq!(state.phase, "aborted");
        assert_eq!(state.reason.as_deref(), Some("owner_failsafe"));
        assert!(state.heartbeat_suspended);

        io.service();
        assert_eq!(
            board.writes().len(),
            1,
            "the heartbeat re-sent against the fallback"
        );
        assert_eq!(
            link.tick().link.heartbeat.reason.as_deref(),
            Some(HB_REASON_AUTO_ABORTED)
        );
    }

    /// A latch is also a hold: the all-stop frame would clear it, and auto never clears a
    /// real fault.
    #[test]
    fn a_latched_board_stops_auto_without_a_byte() {
        let board = FakeBoard::new();
        let (mut link, io) = armed_auto(&board);
        io.set_host_auto(true).unwrap();
        io.service();
        assert_eq!(board.writes().len(), 1);

        board.serve_frame(
            auto_packet(OWNER_HOST, (30, 30, 20), STATUS_OC_LATCHED),
            5,
            2,
        );
        io.service();
        assert_eq!(board.writes().len(), 1, "auto wrote through a latch");
        let state = io.set_host_auto(false).unwrap();
        assert_eq!(state.reason.as_deref(), Some("latched"));
        assert!(state.heartbeat_suspended);
        io.service();
        assert_eq!(board.writes().len(), 1);
        // The heartbeat's `latched` word is scoped to "the all-stop re-send was withheld";
        // an auto stop always projects the auto hold word. The latch itself is named by the
        // state reply above and by `link.error`.
        assert_eq!(
            link.tick().link.heartbeat.reason.as_deref(),
            Some(HB_REASON_AUTO_ABORTED)
        );
    }

    /// Stale or invalid inputs are the one abort that writes: exactly one fallback frame,
    /// then silence. The default host duties are 20/20/10 with switch mask 0x07.
    #[test]
    fn stale_or_invalid_sensors_write_one_failsafe_frame_then_silence() {
        for (age_ms, invalid_adc, expected_reason) in
            [(300u64, false, "stale"), (5, true, "sensor_invalid")]
        {
            let board = FakeBoard::new();
            let (mut link, io) = armed_auto(&board);
            io.set_host_auto(true).unwrap();
            io.service();
            assert_eq!(board.writes().len(), 1);

            let mut packet = good_packet();
            if invalid_adc {
                packet.status_flags &= !STATUS_ADC_OK;
            }
            board.serve_frame(packet, age_ms, 2);
            io.service();
            let writes = board.writes();
            assert_eq!(writes.len(), 2, "{expected_reason}: no safe frame");
            let safe = writes[1];
            assert_eq!(
                (
                    safe.pump_a_duty,
                    safe.pump_b_duty,
                    safe.fan_duty,
                    safe.switches
                ),
                (20, 20, 10, 0x07),
                "{expected_reason}: the safe frame is not the firmware fallback"
            );
            let state = io.set_host_auto(false).unwrap();
            assert_eq!(state.reason.as_deref(), Some(expected_reason));
            assert!(state.heartbeat_suspended);

            io.service();
            assert_eq!(
                board.writes().len(),
                2,
                "{expected_reason}: a second abort frame left"
            );
            assert_eq!(
                link.tick().link.heartbeat.reason.as_deref(),
                Some(HB_REASON_AUTO_ABORTED)
            );
        }
    }

    /// DA-01 at the engine boundary: the firmware's 5 A trip is armed only by a fresh valid
    /// INA sample, so `ina_ok=false` refuses a start and safe-stops a running loop with the
    /// same one-frame-then-silence shape as any other invalid input. A valid INA run is
    /// untouched.
    ///
    /// Mutation: drop `ina_ok` from `AutoObservation`/the start gate and the first start is
    /// accepted; drop it from `HostAuto::step` and the second service pass keeps writing.
    #[test]
    fn an_invalid_ina_refuses_start_and_safe_stops_a_running_auto() {
        let board = FakeBoard::new();
        let (mut link, io) = fake_link(&board);
        io.set_authority(true, false).expect("a belief is storable");

        let mut blind = good_packet();
        blind.status_flags &= !STATUS_INA_OK;
        board.serve_frame(blind, 5, 1);
        let refusal = io.set_host_auto(true).unwrap_err();
        assert!(refusal.contains("ina_ok"), "{refusal}");
        assert!(
            board.writes().is_empty(),
            "a refused INA-less start wrote a byte"
        );

        // A running loop: the first frame that loses INA validity takes the safe stop.
        board.serve_frame(good_packet(), 5, 2);
        io.set_host_auto(true).expect("a valid INA starts");
        io.service();
        assert_eq!(board.writes().len(), 1);
        board.serve_frame(blind, 5, 3);
        io.service();
        let writes = board.writes();
        assert_eq!(
            writes.len(),
            2,
            "the INA loss did not abort on the next step"
        );
        assert_eq!(
            (
                writes[1].pump_a_duty,
                writes[1].pump_b_duty,
                writes[1].fan_duty,
                writes[1].switches
            ),
            (20, 20, 10, 0x07),
            "the INA abort frame is not the firmware fallback"
        );
        let state = io.set_host_auto(false).unwrap();
        assert!(!state.active);
        assert_eq!(state.reason.as_deref(), Some("sensor_invalid"));
        assert!(state.heartbeat_suspended);
        io.service();
        assert_eq!(board.writes().len(), 2, "the INA abort kept writing");
        assert_eq!(
            link.tick().link.heartbeat.reason.as_deref(),
            Some(HB_REASON_AUTO_ABORTED)
        );

        // Even after recovery makes an explicit start possible, a settings save must
        // preserve the aborted phase, its reason and the heartbeat hold.
        board.serve_frame(good_packet(), 5, 4);
        let saved = io
            .set_host_auto_with_settings(None, Some(AutoSettings::factory()))
            .unwrap();
        assert_eq!(saved.phase, "aborted");
        assert_eq!(saved.reason.as_deref(), Some("sensor_invalid"));
        assert!(saved.heartbeat_suspended);
        io.service();
        assert_eq!(board.writes().len(), 2);
        io.set_host_auto(true)
            .expect("a normal INA run is unchanged");
        io.service();
        io.service();
        assert_eq!(board.writes().len(), 4, "a valid INA run stopped writing");
        io.with_session(|session| assert!(session.auto.is_running()));
    }

    /// A service gap is itself an abort, applied on the next step with the safe frame.
    #[test]
    fn a_service_gap_writes_one_failsafe_frame_and_stops() {
        let board = FakeBoard::new();
        let (_, io) = armed_auto(&board);
        io.set_host_auto(true).unwrap();
        io.service();
        assert_eq!(board.writes().len(), 1);

        io.with_session_mut(|session| {
            session.auto.wind_step_back(Duration::from_millis(200));
        });
        io.service();
        let writes = board.writes();
        assert_eq!(writes.len(), 2, "a service gap did not abort");
        assert_eq!(
            (
                writes[1].pump_a_duty,
                writes[1].pump_b_duty,
                writes[1].fan_duty,
                writes[1].switches
            ),
            (20, 20, 10, 0x07)
        );
        io.service();
        assert_eq!(board.writes().len(), 2, "the gap abort kept writing");
    }

    /// A PI failure writes the same safe frame and resets the controller to cold start; the
    /// S2 dynamic clamp cannot survive into the next run.
    #[test]
    fn a_pi_failure_writes_one_failsafe_frame_and_resets_the_controller() {
        let board = FakeBoard::new();
        let (_, io) = armed_auto(&board);
        io.set_host_auto(true).unwrap();
        io.service();
        io.with_session_mut(|session| session.auto.poison_pi());
        io.service();
        let writes = board.writes();
        assert_eq!(writes.len(), 2);
        assert_eq!(
            (
                writes[1].pump_a_duty,
                writes[1].pump_b_duty,
                writes[1].fan_duty,
                writes[1].switches
            ),
            (20, 20, 10, 0x07)
        );
        io.with_session(|session| {
            assert_eq!(
                session.auto.integrals(),
                (0.0, 30.0),
                "PI failure did not reset"
            );
            assert!(!session.auto.is_running());
        });
    }

    /// An explicit stop writes one fallback frame and holds the heartbeat, so the 500 ms pump
    /// cannot keep the last auto duty alive.
    #[test]
    fn an_explicit_disable_writes_one_failsafe_frame_and_holds_the_heartbeat() {
        let board = FakeBoard::new();
        let (mut link, io) = armed_auto(&board);
        io.set_host_auto(true).unwrap();
        io.service();
        let state = io.set_host_auto(false).unwrap();
        assert!(!state.active);
        assert_eq!(state.phase, "off");
        assert_eq!(state.reason.as_deref(), Some("operator_stop"));
        assert!(state.heartbeat_suspended);
        let writes = board.writes();
        assert_eq!(writes.len(), 2);
        assert_eq!(
            (
                writes[1].pump_a_duty,
                writes[1].pump_b_duty,
                writes[1].fan_duty,
                writes[1].switches
            ),
            (20, 20, 10, 0x07)
        );
        io.set_host_auto(false).unwrap();
        io.service();
        assert_eq!(board.writes().len(), 2, "a disabled auto kept writing");
        assert_eq!(
            link.tick().link.heartbeat.reason.as_deref(),
            Some(HB_REASON_AUTO_ABORTED)
        );
    }

    // ---------------------------------------------------------------------------------------
    // Pre-actuation P0 stop/provenance fixes (R-A1/R-A2/R-A3/R-A5/R-A9).
    // ---------------------------------------------------------------------------------------

    /// Seed the ladder with a converged live component so `feed_mix()` answers `Some(..)`.
    fn seed_live_component(io: &Arc<SerialIo>) {
        io.with_feed_mut(|feed| {
            feed.ff_active = true;
            feed.ff_max_power_w = Some(700.0);
            feed.feed_clock = FeedClock::fixed(0.05);
            for _ in 0..600 {
                feed.advance(Some(700.0));
            }
        });
        assert!(
            io.feed_mix().is_some(),
            "the test seed produced no component"
        );
    }

    /// R-A2: `stop_run` must stop the duty renewal, not only flip the worker flag. A scripted
    /// frame written in the run's epoch is renewable; the same frame after `stop_run` advances
    /// the epoch is not, so the 500 ms pump cannot keep pumps/fan at a scripted duty.
    ///
    /// Mutation: drop the `Scripted(epoch) == stop_epoch` arm of `Session::renewable` and the
    /// second `service` writes a duty frame.
    #[test]
    fn a_cancelled_scripted_run_is_never_renewed_by_the_heartbeat() {
        let board = FakeBoard::new();
        let (mut link, io) = fake_link(&board);
        board.serve_frame(TelemetryPacket::default(), 5, 1);
        io.set_authority(true, false).expect("a belief is storable");

        let epoch = io.stop_epoch();
        io.apply_scripted(&cmd(70, 60, 40, 0x07, 1), epoch)
            .expect("the first scripted frame lands");
        assert_eq!(board.writes().len(), 1);

        // The operator presses stop_run: the epoch moves, the worker flag moves.
        io.cancel_service_renewal();
        io.with_session_mut(|session| session.hb_last_tx_attempt = None);
        io.service();
        assert_eq!(
            board.writes().len(),
            1,
            "the cancelled scripted duty was renewed after stop_run"
        );
        let tick = link.tick();
        assert!(
            !tick.link.heartbeat.running,
            "a cancelled run must not report a running heartbeat"
        );
        assert_eq!(
            tick.link.heartbeat.reason.as_deref(),
            Some("no_command_yet")
        );
        assert_eq!(
            tick.command.expect("the echo survives the cancel").pump_a,
            70,
            "the panel echo is still the last frame, not a rewritten one"
        );

        // A new run captures the new epoch and may install a fresh candidate.
        let epoch = io.stop_epoch();
        io.apply_scripted(&cmd(50, 50, 50, 0x07, 2), epoch)
            .expect("a new run may write in the new epoch");
        assert_eq!(board.writes().len(), 2);
    }

    /// R-A1: the stop priority is a direct epoch check under the session lock, not a sample of
    /// the 20 Hz projection. After the operator's all-stop, the worker's next scripted frame is
    /// refused and the all-stop stays the last frame on the wire.
    ///
    /// Mutation: remove the epoch guard from `apply_scripted` and the scripted frame overwrites
    /// the all-stop 1 ms later — exactly the audited race.
    #[test]
    fn an_operator_all_stop_preempts_a_scripted_write_before_its_next_frame() {
        let board = FakeBoard::new();
        let (_, io) = fake_link(&board);
        board.serve_frame(TelemetryPacket::default(), 5, 1);
        io.set_authority(true, false).expect("a belief is storable");

        let epoch = io.stop_epoch();
        io.apply_scripted(&cmd(70, 60, 40, 0x07, 1), epoch)
            .expect("the bench is writing");
        io.apply(&cmd(0, 0, 0, 0x00, 9))
            .expect("the operator's stop lands");
        assert_eq!(board.writes().len(), 2);
        assert!(packet_is_all_stop(&board.writes()[1]));

        let refusal = io
            .apply_scripted(&cmd(80, 70, 50, 0x07, 2), epoch)
            .expect_err("a scripted frame after the all-stop must be refused");
        assert_eq!(refusal, SCRIPTED_STOP_REFUSAL);
        assert_eq!(
            board.writes().len(),
            2,
            "the scripted frame overwrote the operator's all-stop"
        );
        assert!(
            packet_is_all_stop(board.writes().last().expect("two writes")),
            "the last frame on the wire is no longer the operator's stop"
        );

        // A run started after the stop has its own epoch and is allowed.
        let fresh = io.stop_epoch();
        io.apply_scripted(&cmd(40, 40, 20, 0x07, 3), fresh)
            .expect("a new run after the stop is a new intent");
        assert_eq!(board.writes().len(), 3);
    }

    /// R-A9: a post-mix heartbeat candidate is renewable only while the ladder still offers a
    /// non-zero component. When the source dies and the mix disappears, the old non-zero duty
    /// must stop being renewed instead of surviving until a manual apply.
    ///
    /// Mutation: drop the `Composed` arm (treat it like `Operator`) and the third `service`
    /// re-sends 65/15/90 after the input went away.
    #[test]
    fn a_post_mix_frame_is_not_renewed_once_its_component_is_gone() {
        let board = FakeBoard::new();
        let (mut link, io) = fake_link(&board);
        board.serve_frame(TelemetryPacket::default(), 5, 1);
        io.set_authority(true, false).expect("a belief is storable");
        seed_live_component(&io);

        // The frame Control would synthesize from a 50/0/50 request with this component.
        io.apply(&cmd(65, 15, 90, 0x03, 5))
            .expect("the mixed operator frame lands");
        assert_eq!(board.writes().len(), 1);

        // While the component is live, the heartbeat renews it.
        io.with_session_mut(|session| session.hb_last_tx_attempt = None);
        io.service();
        assert_eq!(
            board.writes().len(),
            2,
            "a live component must keep its heartbeat"
        );

        // The source dies / the mix becomes unavailable: no renewal of the stale duty.
        io.with_feed_mut(|feed| feed.ff_active = false);
        io.with_session_mut(|session| session.hb_last_tx_attempt = None);
        io.service();
        assert_eq!(
            board.writes().len(),
            2,
            "a stale post-mix duty was renewed after its component disappeared"
        );
        let tick = link.tick();
        assert!(!tick.link.heartbeat.running);
        assert_eq!(
            tick.link.heartbeat.reason.as_deref(),
            Some("no_command_yet")
        );
    }

    /// R-A9, the other side of the same rule: a live ladder at 0 W offers `Some(0, 0)`, which
    /// moves no duty byte. The frame is therefore the operator's own request, not a post-mix
    /// frame, and the heartbeat must keep renewing it — treating "mix exists" as "carries a
    /// share" would silence the lease and let the board's 2 s fallback replace a duty the
    /// operator just applied.
    #[test]
    fn a_zero_component_leaves_the_frame_the_operators_own_and_renewable() {
        let board = FakeBoard::new();
        let (mut link, io) = fake_link(&board);
        board.serve_frame(TelemetryPacket::default(), 5, 1);
        io.set_authority(true, false).expect("a belief is storable");
        io.with_feed_mut(|feed| {
            feed.ff_active = true;
            feed.ff_max_power_w = Some(700.0);
            feed.feed_clock = FeedClock::fixed(0.05);
            for _ in 0..600 {
                feed.advance(Some(0.0));
            }
        });
        assert_eq!(
            io.feed_mix().map(|mix| (mix.pump, mix.fan)),
            Some((0.0, 0.0)),
            "the seed must be a live ladder with a zero component"
        );

        io.apply(&cmd(30, 30, 20, 0x07, 4))
            .expect("the operator frame lands");
        assert_eq!(
            io.with_session_mut(|session| session.last_origin),
            CommandOrigin::Operator,
            "a zero component must not mark the frame as post-mix"
        );

        io.with_session_mut(|session| session.hb_last_tx_attempt = None);
        io.service();
        assert_eq!(
            board.writes().len(),
            2,
            "a frame whose feed component was zero was not renewed"
        );
        assert!(link.tick().link.heartbeat.running);
    }

    /// R-A3: a disarm -> re-arm sequence must not revive the last auto frame. The auto frame is
    /// never a renewable candidate, and the halt holds the pump until an explicit new command.
    ///
    /// Mutation: make `CommandOrigin::Auto` renewable (or revert `halt` to clear the hold) and
    /// the `service` after the re-arm writes the stale auto duty.
    #[test]
    fn a_disarm_and_rearm_does_not_revive_the_last_auto_frame() {
        let board = FakeBoard::new();
        let (mut link, io) = armed_auto(&board);
        io.set_host_auto(true).expect("armed and fresh");
        io.service();
        assert_eq!(board.writes().len(), 1, "auto wrote its first frame");

        // Two-step disarm -> re-arm. The authority hold is transient; the auto candidate is not.
        io.set_authority(false, false)
            .expect("a dis-arm is storable");
        io.set_authority(true, false).expect("a re-arm is storable");
        io.with_session_mut(|session| session.hb_last_tx_attempt = None);
        io.service();
        assert_eq!(
            board.writes().len(),
            1,
            "the re-armed heartbeat revived the stale auto frame"
        );
        assert_eq!(
            link.tick().link.heartbeat.reason.as_deref(),
            Some(HB_REASON_AUTO_ABORTED),
            "the held heartbeat must name the auto stop"
        );

        // Only an explicit new command installs a renewable candidate.
        io.apply(&cmd(30, 30, 20, 0x07, 7))
            .expect("an explicit operator frame lands");
        assert_eq!(board.writes().len(), 2);
        io.with_session_mut(|session| session.hb_last_tx_attempt = None);
        io.service();
        assert_eq!(
            board.writes().len(),
            3,
            "the explicit operator frame is the one the heartbeat renews"
        );
        assert_eq!(board.writes()[2].pump_a_duty, 30);
    }

    /// The provenance rule on its own: an auto-origin candidate is never renewable, even with the
    /// auto hold manually cleared. This kills a fix that relies only on `hb_suspended`.
    #[test]
    fn an_auto_origin_candidate_is_never_renewable() {
        let board = FakeBoard::new();
        let (_, io) = fake_link(&board);
        board.serve_frame(TelemetryPacket::default(), 5, 1);
        io.set_authority(true, false).expect("a belief is storable");
        io.with_session_mut(|session| {
            session.last_command = Some(cmd(30, 30, 20, 0x07, 1));
            session.last_origin = CommandOrigin::Auto;
            session.auto.release_hold();
            session.hb_last_tx_attempt = None;
        });
        io.service();
        assert!(
            board.writes().is_empty(),
            "an auto frame became a heartbeat candidate"
        );
    }

    /// R-A5: with no telemetry the latch is unreadable, so the all-stop is renewed as a
    /// non-clearing stop-hold (`0/0/0 + 0x07`) instead of going silent and letting the board's
    /// 2 s lease re-apply `20/20/10 + 0x07`.
    ///
    /// Mutation: restore `latch != Some(false)` in `heartbeat_latch_suspends` and the pump writes
    /// nothing here.
    #[test]
    fn an_unreadable_latch_renews_the_stop_without_re_latching() {
        let board = FakeBoard::new();
        let (_, io) = fake_link(&board);
        io.set_authority(true, false).expect("a belief is storable");
        io.with_session_mut(|session| {
            session.last_command = Some(cmd(0, 0, 0, 0x00, 7));
            session.last_origin = CommandOrigin::Operator;
            session.hb_last_tx_attempt = None;
        });

        io.service();
        let writes = board.writes();
        assert_eq!(writes.len(), 1, "the unreadable-latch stop was withheld");
        assert_eq!(
            (
                writes[0].pump_a_duty,
                writes[0].pump_b_duty,
                writes[0].fan_duty,
                writes[0].switches
            ),
            (0, 0, 0, STOP_HOLD_SWITCHES),
            "the renewal is not the non-clearing stop-hold"
        );
        assert!(
            !packet_is_all_stop(&writes[0]),
            "the renewal re-sent the latch-clearance shape"
        );
    }

    /// A reported latch still withholds the stop entirely: the board holds its own outputs and
    /// must not see a 500 ms stream of clearance-shaped frames.
    #[test]
    fn a_reported_latch_still_withholds_the_stop_renewal() {
        let board = FakeBoard::new();
        let (_, io) = fake_link(&board);
        let mut latched = TelemetryPacket::default();
        latched.status_flags |= STATUS_OC_LATCHED;
        board.serve_frame(latched, 5, 1);
        io.set_authority(true, false).expect("a belief is storable");
        io.with_session_mut(|session| {
            session.last_command = Some(cmd(0, 0, 0, 0x00, 7));
            session.last_origin = CommandOrigin::Operator;
            session.hb_last_tx_attempt = None;
        });
        io.service();
        assert!(
            board.writes().is_empty(),
            "a latched board was sent a stop renewal"
        );
    }

    /// Start-gate matrix at the engine boundary: every unusable frame is refused before a
    /// byte, and owner 2 is an explicit takeover at start (not a refusal).
    #[test]
    fn auto_start_refuses_unusable_frames_and_leaves_the_state_off() {
        let board = FakeBoard::new();
        let (_, io) = fake_link(&board);
        io.set_authority(true, false).unwrap();

        let refusal = io.set_host_auto(true).unwrap_err();
        assert!(refusal.contains("24 B"), "{refusal}");

        let mut invalid = good_packet();
        invalid.status_flags &= !STATUS_ADC_OK;
        let mut open_switch = good_packet();
        open_switch.status_flags &= !STATUS_SW_FAN;
        let cases = [
            (good_packet(), 251u64, 2u64, "帧龄"),
            (invalid, 5, 3, "传感器"),
            (
                auto_packet(OWNER_HOST, (30, 30, 20), STATUS_OC_LATCHED),
                5,
                4,
                "锁存",
            ),
            (open_switch, 5, 5, "0x07"),
            (auto_packet(3, (30, 30, 20), 0), 5, 6, "owner"),
        ];
        for (packet, age, index, want) in cases {
            board.serve_frame(packet, age, index);
            let refusal = io.set_host_auto(true).unwrap_err();
            assert!(refusal.contains(want), "refusal for {want}: {refusal}");
            io.with_session(|session| assert!(!session.auto.is_running()));
        }
        assert!(board.writes().is_empty(), "a refused start wrote a byte");

        // Owner 2 is legal at start: the first frame is the explicit takeover.
        board.serve_frame(auto_packet(OWNER_FAILSAFE, (20, 20, 10), 0), 5, 7);
        assert!(io.set_host_auto(true).unwrap().active);
    }

    /// The new heartbeat value sits after the structural and belief reasons, so a stopped auto
    /// is visible without inventing a tick key.
    #[test]
    fn the_auto_hold_is_projected_as_auto_aborted_after_the_structural_reasons() {
        let frame = cmd(30, 30, 20, 0x07, 1);
        let dto = build_heartbeat_dto_with_authority_and_auto(
            true,
            Some(frame),
            false,
            0,
            Some(5),
            true,
            false,
            true,
        );
        assert!(!dto.running);
        assert_eq!(dto.reason.as_deref(), Some(HB_REASON_AUTO_ABORTED));

        let latched = build_heartbeat_dto_with_authority_and_auto(
            true,
            Some(frame),
            true,
            0,
            Some(5),
            true,
            false,
            true,
        );
        assert_eq!(latched.reason.as_deref(), Some(HB_REASON_LATCHED));
        let handed = build_heartbeat_dto_with_authority_and_auto(
            true,
            Some(frame),
            false,
            0,
            Some(5),
            true,
            true,
            true,
        );
        assert_eq!(handed.reason.as_deref(), Some(HB_REASON_HANDED_OVER));
        let closed = build_heartbeat_dto_with_authority_and_auto(
            false,
            Some(frame),
            false,
            0,
            Some(5),
            true,
            false,
            true,
        );
        assert_eq!(closed.reason.as_deref(), Some(HB_REASON_LINK_CLOSED));
        let none = build_heartbeat_dto_with_authority_and_auto(
            true, None, false, 0, None, true, false, true,
        );
        assert_eq!(none.reason.as_deref(), Some(HB_REASON_NO_COMMAND));
    }

    #[test]
    fn live_power_changes_legacy_auto_writes_and_stale_power_reverts_to_temperature_control() {
        use crate::source_state::{FetchOutcome, SourceClaim};

        for manual_override in [false, true] {
            let board = FakeBoard::new();
            board.report_device(Device::Legacy { confirmed: true });
            let (mut link, io) = armed_auto(&board);
            io.set_manual_override(manual_override).unwrap();
            io.set_feedforward(true, Some(100.0)).unwrap();
            io.with_feed_mut(|feed| feed.feed_clock = FeedClock::fixed(0.05));
            io.source_state
                .publish(&FetchOutcome::claim(SourceClaim::Live {
                    total_power_w: Some(100.0),
                }));
            io.source_state.pin_reported_age_for_tests(0);
            for _ in 0..100 {
                link.tick();
            }

            // At constant temperatures the base duties are 30/30/20. The power
            // contribution reaches the actual wire only through each channel's slew.
            io.set_host_auto(true).unwrap();
            io.service();
            let first = board.writes()[0];
            assert!(first.pump_a_duty > 30 && first.pump_b_duty > 30 && first.fan_duty > 20);
            assert!(first.pump_a_duty < 45 && first.fan_duty < 60);
            assert_eq!(first.switches, AUTO_SWITCHES);

            // Age the source between the last filter tick and the next write.
            io.source_state.pin_reported_age_for_tests(2501);
            board.serve_frame(auto_packet(OWNER_HOST, (32, 31, 25), 0), 5, 2);
            io.with_session_mut(|s| s.auto.wind_step_back(Duration::from_millis(50)));
            io.service();
            let next = board.writes()[1];
            assert_eq!(
                (next.pump_a_duty, next.pump_b_duty, next.fan_duty),
                (30, 30, 20)
            );
            assert_eq!(io.host_auto_active(), Some(true));

            // A temperature fault must still send exactly the configured fallback.
            io.source_state.pin_reported_age_for_tests(0);
            let mut bad = good_packet();
            bad.status_flags &= !STATUS_ADC_OK;
            board.serve_frame(bad, 5, 3);
            io.service();
            io.service();
            let writes = board.writes();
            assert_eq!(writes.len(), 3);
            assert_eq!(
                (
                    writes[2].pump_a_duty,
                    writes[2].pump_b_duty,
                    writes[2].fan_duty
                ),
                (20, 20, 10)
            );
            assert_eq!(io.host_auto_active(), Some(false));
        }
    }

    /// The service step takes the tap once: total and window come from one acquisition, so the
    /// loss arithmetic in `wire_projection` describes one moment. Mutation: go back to
    /// `wire_total()` + `wire_snapshot()` and the source pin fails (the behavioural half stays
    /// green on an idle fake — which is exactly why the pin is here).
    #[test]
    fn the_service_step_reads_the_wire_total_and_the_window_from_one_call() {
        let board = FakeBoard::new();
        let (mut link, io) = fake_link(&board);
        board.push_unit(false, &[0x5A, 0xA5, 0x01]);
        board.push_unit(true, &ControlPacket::new(10, 20, 30, 0x03, 4).encode());
        io.service();
        let first = link.tick();
        assert_eq!(first.wire.total, 2);
        assert_eq!(
            first
                .wire
                .entries
                .iter()
                .map(|entry| entry.n)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(first.wire.missed, 0);

        board.push_unit(false, &[1]);
        board.push_unit(false, &[2]);
        board.push_unit(false, &[3]);
        io.service();
        let second = link.tick();
        assert_eq!(second.wire.total, 5);
        assert_eq!(
            second
                .wire
                .entries
                .iter()
                .map(|entry| entry.n)
                .collect::<Vec<_>>(),
            vec![3, 4, 5]
        );
        assert_eq!(
            second.wire.missed, 0,
            "the window and the total disagree about the ring"
        );

        let src = super::shipping_path_tests::production_source();
        assert_eq!(
            super::shipping_path_tests::count_line(
                &src,
                "let tail = client.wire_tail(WIRE_ENTRIES_PER_TICK);"
            ),
            1,
            "the service step must take the total and the window in one call"
        );
        assert_eq!(
            super::shipping_path_tests::count_line(&src, "let wire_total = client.wire_total();"),
            0,
            "the service step still reads the total on its own"
        );
        assert_eq!(
            super::shipping_path_tests::count_line(
                &src,
                "let wire_entries = client.wire_snapshot(WIRE_ENTRIES_PER_TICK);"
            ),
            0,
            "the service step still reads the window on its own"
        );
        // One call in the whole production source: two `wire_tail` calls can straddle a recording
        // just as easily as the legacy pair did.
        assert_eq!(
            src.matches("client.wire_tail(").count(),
            1,
            "the wire pair must be taken by one call, not two"
        );
    }
}

/// M3-S2: the two engines step one `feed::FeedLadder` from the gated source input, and the
/// clock that gives each step its length is the shipping engine's measured `Instant`, not a
/// baked period. These are the eight `serial_link_pending` cases of `m2_pending.rs`, restored
/// with their assertions.
#[cfg(test)]
mod feed_synthesis_tests {
    use super::shipping_path_tests::{count_line, production_source};
    use super::*;
    use crate::command::FeedMix;
    use crate::dto::FeedforwardDto;
    use crate::source_state::{
        FEED_INPUT_MAX_AGE_MS, FetchOutcome, SourceClaim, SourceState, SourceStatus,
    };

    /// τ = 2 s at 50 ms needs ~300 steps to settle to 1e-4 of a constant input; 600 is what every
    /// convergence case below runs. The beat is handed in as data, so no expectation depends on
    /// how fast the machine ran.
    const SETTLED: usize = 600;
    const BEAT_S: f64 = bypass_feed::constants::NOMINAL_DT_S;

    fn cmd(pump_a: u8, pump_b: u8, fan: u8, switches: u8) -> CommandDto {
        CommandDto {
            pump_a,
            pump_b,
            fan,
            switches,
            seq: 5,
            self_test: false,
        }
    }

    /// A holder a round has already written: `live`, with this round's measured power. Published
    /// through the production `SourceState::publish`, not by reaching into a private field. Its
    /// reported age is pinned at "just read" because the settling loops run 600 ticks and a bound
    /// measured in seconds must not turn convergence into a race; the aged arm re-pins it.
    fn published(power_w: Option<f32>) -> Arc<SourceState> {
        let state = SourceState::new();
        let outcome = FetchOutcome::claim(SourceClaim::Live {
            total_power_w: power_w,
        });
        assert!(state.publish(&outcome));
        state.pin_reported_age_for_tests(0);
        state
    }

    /// Pin the shipping engine's measured clock onto a stated beat — the test's own seam, the
    /// same shape the fixture states by construction.
    fn state_the_beat(link: &SerialLink, dt_s: f64) {
        link.io.with_feed_mut(|feed| {
            feed.feed_clock = FeedClock::fixed(dt_s);
        });
    }

    /// The two feed parameters, projected as stored **while a fresh input exists**, and never
    /// invented when it does not: an inert tick is the documented seven-key object
    /// (`active=false`, six `null`s) even with the switch on and a denominator stated. Clearing
    /// the denominator leaves it `null`, never `0` — an absence is not a number.
    #[test]
    fn the_feed_parameters_are_projected_as_said_and_never_invented() {
        let state = published(Some(42.0));
        let mut engine = SerialLink::with_source_state(state);
        engine.set_feedforward(true, Some(640.0)).expect("bound");
        let tick = engine.tick();
        assert!(tick.feedforward.active);
        assert_eq!(tick.feedforward.max_power_w, Some(640.0));
        assert_eq!(tick.feedforward.total_power_w, Some(42.0));
        assert!(tick.feedforward.filtered_power_w.is_some());
        assert!(tick.feedforward.normalized.is_some());

        engine.set_feedforward(false, None).expect("bound");
        let cleared = engine.tick();
        assert!(!cleared.feedforward.active);
        assert_eq!(
            cleared.feedforward.max_power_w, None,
            "an absent denominator stays absent; a 0 here would be an invented number"
        );
        assert_eq!(
            cleared.feedforward.total_power_w,
            Some(42.0),
            "a live input is still this tick's input; only the denominator was cleared"
        );
        assert!(cleared.feedforward.filtered_power_w.is_some());

        // A source that never answered: the stored pair is not projected as a computed input.
        let mut cold = SerialLink::new();
        cold.set_feedforward(true, Some(640.0)).expect("bound");
        assert_eq!(
            cold.tick().feedforward,
            FeedforwardDto::default(),
            "an inert tick must not show the operator's pair beside six nulls"
        );
    }

    /// The shipping engine's feed clock, pinned at the three statements it is made of: `tick`'s
    /// ladder step reads this process's monotonic clock at exactly one site and hands the result
    /// to the ladder, and `reset_wire` — the one boundary helper both `connect` and `disconnect`
    /// run — forgets the stamp. No nominal period may survive in this production half, comment
    /// included. What each statement *does* is pinned by
    /// [`the_serial_engine_advances_the_ladder_by_its_clock_not_by_a_baked_period`] and by
    /// `feed.rs::feed_clock_tests`.
    #[test]
    fn the_shipping_engine_hands_the_ladder_a_measured_dt_and_clears_the_stamp_at_a_boundary() {
        let src = production_source();
        assert_eq!(
            count_line(&src, "let dt_s = self.feed_clock.dt_at(Instant::now());"),
            1,
            "the ladder's dt must come from one clock read on the tick path"
        );
        assert_eq!(
            count_line(
                &src,
                "self.feed.step(live_power_w, self.ff_max_power_w, dt_s);"
            ),
            1,
            "the measured dt must be the argument the ladder is stepped with"
        );
        assert_eq!(
            count_line(&src, "self.feed_clock.invalidate();"),
            1,
            "one boundary site, run by both `connect` and `disconnect`"
        );
        assert_eq!(
            src.matches("NOMINAL_DT_S").count(),
            0,
            "a nominal period came back into the shipping engine's production half"
        );
    }

    /// An engine that can speak while the other can only echo is an operator illusion. Both
    /// engines are handed the SAME holder, the same operator parameters and the same number of
    /// ticks, and the payload objects and the wire components come out identical — because both
    /// step `feed::FeedLadder`, not because two hand-written projections were compared until
    /// they agreed.
    #[cfg(debug_assertions)]
    #[test]
    fn both_engines_project_the_same_feed_slots_and_offer_the_same_component() {
        let state = published(Some(700.0));
        let mut fixture = crate::fixture::FixtureEngine::with_source_state(Arc::clone(&state));
        let mut serial = SerialLink::with_source_state(Arc::clone(&state));
        state_the_beat(&serial, BEAT_S);
        for engine in [
            &mut fixture as &mut dyn LinkSource,
            &mut serial as &mut dyn LinkSource,
        ] {
            engine
                .set_feedforward(true, Some(700.0))
                .expect("both engines bind the feed parameters");
        }
        let mut fixture_payload = fixture.tick();
        let mut serial_payload = serial.tick();
        for _ in 1..SETTLED {
            fixture_payload = fixture.tick();
            serial_payload = serial.tick();
        }
        assert_eq!(
            fixture_payload.feedforward, serial_payload.feedforward,
            "the two engines projected different `feedforward` objects from one ladder and one holder"
        );
        // The literal half, so the equality above cannot be an equality of two identical mistakes.
        let feed = &serial_payload.feedforward;
        assert!(feed.active, "the operator's switch is projected as stated");
        assert_eq!(feed.max_power_w, Some(700.0));
        assert_eq!(feed.total_power_w, Some(700.0));
        let filtered = feed
            .filtered_power_w
            .expect("a converged live input has a filter state");
        assert!(
            (filtered - 700.0).abs() < 1e-2,
            "the low-pass did not settle at the input: {filtered}"
        );
        assert!((feed.normalized.unwrap() - 1.0).abs() < 1e-3, "{feed:?}");
        assert!((feed.ff_pump.unwrap() - 0.15).abs() < 1e-3, "{feed:?}");
        assert!((feed.ff_fan.unwrap() - 0.40).abs() < 1e-3, "{feed:?}");
        assert_eq!(
            fixture_payload.source, serial_payload.source,
            "one holder, two words"
        );

        let mix = fixture
            .feed_mix()
            .expect("a live 700 W over a 700 W denominator offers a component");
        assert_eq!(
            fixture.feed_mix(),
            serial.feed_mix(),
            "two ladders, two answers"
        );
        assert!(
            (mix.pump - 0.15).abs() < 1e-3 && (mix.fan - 0.40).abs() < 1e-3,
            "{mix:?}"
        );
        // The frame the wire would carry, from either engine, on the same request.
        for engine in [&fixture as &dyn LinkSource, &serial as &dyn LinkSource] {
            assert_eq!(
                command::synthesize(&cmd(50, 0, 50, 0x03), engine.feed_mix()),
                cmd(65, 15, 90, 0x03),
                "the same ladder produced a different frame on the two engines"
            );
        }
    }

    /// `source` is not `live` ⇒ the seven-key object is the inert shape (P0-A: `active=false`,
    /// six `null`s), never `0` and never a retained value, and the operator's readings go out
    /// untouched. Both engines read the same holder, so neither can invent a measurement the
    /// other refuses.
    #[cfg(debug_assertions)]
    #[test]
    fn a_source_that_is_not_live_leaves_the_slots_null_and_the_readings_verbatim() {
        // The initial word: nothing was ever asked.
        let state = SourceState::new();
        let mut fixture = crate::fixture::FixtureEngine::with_source_state(Arc::clone(&state));
        let mut serial = SerialLink::with_source_state(Arc::clone(&state));
        for engine in [
            &mut fixture as &mut dyn LinkSource,
            &mut serial as &mut dyn LinkSource,
        ] {
            engine.set_feedforward(true, Some(700.0)).expect("bound");
        }
        let mut payloads = [fixture.tick(), serial.tick()];
        for payload in &payloads {
            assert_eq!(payload.source.status, SourceStatus::NeverTried);
            assert_eq!(
                payload.feedforward,
                FeedforwardDto::default(),
                "an untried source produced a number or claimed the switch was active"
            );
        }
        assert_eq!(fixture.feed_mix(), None);
        assert_eq!(serial.feed_mix(), None);

        // The transport word the real pipe produces when the peer is absent.
        let gone = SourceState::new();
        assert!(
            gone.publish(&FetchOutcome::claim(SourceClaim::UnknownGeneration {
                proto_gen: 9
            }))
        );
        let mut fixture = crate::fixture::FixtureEngine::with_source_state(Arc::clone(&gone));
        let mut serial = SerialLink::with_source_state(Arc::clone(&gone));
        for engine in [
            &mut fixture as &mut dyn LinkSource,
            &mut serial as &mut dyn LinkSource,
        ] {
            engine.set_feedforward(true, Some(700.0)).expect("bound");
        }
        payloads = [fixture.tick(), serial.tick()];
        for payload in &payloads {
            assert_eq!(payload.source.status, SourceStatus::Transport);
            assert_eq!(
                payload.feedforward,
                FeedforwardDto::default(),
                "a transport word still produced a number or projected the stored switch"
            );
        }
        for engine in [&fixture as &dyn LinkSource, &serial as &dyn LinkSource] {
            assert_eq!(engine.feed_mix(), None);
            assert_eq!(
                command::synthesize(&cmd(50, 50, 50, 0x00), engine.feed_mix()),
                cmd(50, 50, 50, 0x00)
            );
        }

        // And a live word whose round carried no number is the same refusal, with the word kept.
        let blind = published(None);
        let mut serial = SerialLink::with_source_state(blind);
        serial.set_feedforward(true, Some(700.0)).expect("bound");
        let payload = serial.tick();
        assert_eq!(payload.source.status, SourceStatus::Live);
        assert_eq!(
            payload.feedforward,
            FeedforwardDto::default(),
            "live without a reading became a 0 or reused the previous wattage"
        );
        assert_eq!(serial.feed_mix(), None);
    }

    /// **P0-A: the three death kinds are one inert answer.** A converged engine that merged a
    /// component must refuse it on the very next tick after (a) a transport publish, (b) a
    /// non-`live` peer sample, and (c) the same `live` holder going stale past
    /// [`FEED_INPUT_MAX_AGE_MS`] — while the operator-visible source word stays exactly what was
    /// published. The payload is the documented inert object, the retained 700 W never reappears
    /// as `total_power_w`, and the wire component is gone. On the old behaviour every arm also
    /// carried `active=true`, `max_power_w=Some(700)` and the held `filtered_power_w=700`.
    #[test]
    fn transport_non_live_and_stale_each_go_inert_on_the_next_tick_and_reuse_no_power() {
        use bypass_pipe::frames::SourceStatus as PeerStatus;

        enum Death {
            Transport,
            NonLive,
            Stale,
        }
        for (label, death) in [
            ("transport", Death::Transport),
            ("non-live", Death::NonLive),
            ("stale", Death::Stale),
        ] {
            let state = published(Some(700.0));
            let mut serial = SerialLink::with_source_state(Arc::clone(&state));
            serial.set_feedforward(true, Some(700.0)).expect("bound");
            state_the_beat(&serial, BEAT_S);
            for _ in 0..SETTLED {
                serial.tick();
            }
            assert!(
                serial.feed_mix().is_some(),
                "{label}: the live half never merged"
            );

            let expected_status =
                match death {
                    Death::Transport => {
                        assert!(state.publish(&FetchOutcome::claim(
                            SourceClaim::UnknownGeneration { proto_gen: 9 }
                        )));
                        SourceStatus::Transport
                    }
                    Death::NonLive => {
                        assert!(state.publish(&FetchOutcome::claim(SourceClaim::PeerSample {
                            status: PeerStatus::HardwareAbsent,
                            detail: None,
                        })));
                        SourceStatus::HardwareAbsent
                    }
                    Death::Stale => {
                        state.pin_reported_age_for_tests(FEED_INPUT_MAX_AGE_MS + 1);
                        SourceStatus::Live
                    }
                };

            let payload = serial.tick();
            assert_eq!(
                payload.source.status, expected_status,
                "{label}: the host rewrote the operator-visible source word"
            );
            assert_eq!(
                payload.feedforward,
                FeedforwardDto::default(),
                "{label}: the first tick after death was not inert"
            );
            assert_eq!(
                payload.feedforward.total_power_w, None,
                "{label}: the retained 700 W was published as this tick's input"
            );
            assert_eq!(
                serial.feed_mix(),
                None,
                "{label}: a dead input still offered the previous component"
            );

            // A long dead run stays inert on every tick — no recovery of the retained value and
            // no held output that could grow the trend's tail.
            for tick in 0..600 {
                let payload = serial.tick();
                assert_eq!(
                    payload.feedforward,
                    FeedforwardDto::default(),
                    "{label}: dead tick {tick} left the inert shape"
                );
                assert_eq!(
                    serial.feed_mix(),
                    None,
                    "{label}: dead tick {tick} offered a component"
                );
            }
        }
    }

    /// Ruling ⑭'s **never hold last round's number** half, driven through BOTH shipping engines
    /// and through both ways an input dies: a source that was `live`, converged and merging goes
    /// unusable on the same holder — first by crossing [`FEED_INPUT_MAX_AGE_MS`] while its `live`
    /// word and watts stay put, then by losing the word outright — and the next tick's
    /// `feed_mix()` must be `None` on both engines, so the operator's own bytes go out untouched.
    #[cfg(debug_assertions)]
    #[test]
    fn an_input_that_dies_after_a_merged_round_refuses_the_next_one_on_both_engines() {
        let state = published(Some(700.0));
        let mut fixture = crate::fixture::FixtureEngine::with_source_state(Arc::clone(&state));
        let mut serial = SerialLink::with_source_state(Arc::clone(&state));
        state_the_beat(&serial, BEAT_S);
        for engine in [
            &mut fixture as &mut dyn LinkSource,
            &mut serial as &mut dyn LinkSource,
        ] {
            engine
                .set_feedforward(true, Some(700.0))
                .expect("both engines bind the parameters");
            for _ in 0..SETTLED {
                engine.tick();
            }
            let live = engine
                .feed_mix()
                .expect("a converged live input offers a component on this engine");
            let request = cmd(50, 50, 50, 0x00);
            assert_ne!(
                command::synthesize(&request, Some(live)),
                request,
                "the live half of this case never reached a byte"
            );
        }

        // The AGED half: the word stays the peer's `live`, the watts stay in the holder, and only
        // the age crosses the bound. Nothing sleeps — the pin is a value.
        state.pin_reported_age_for_tests(FEED_INPUT_MAX_AGE_MS + 1);
        let fixture_aged = fixture.tick();
        let serial_aged = serial.tick();
        assert_eq!(
            fixture_aged.feedforward, serial_aged.feedforward,
            "the freshness gate was one engine's opinion, not the shared ladder's"
        );
        assert_eq!(fixture_aged.source, serial_aged.source);
        for engine in [&fixture as &dyn LinkSource, &serial as &dyn LinkSource] {
            assert_eq!(
                engine.feed_mix(),
                None,
                "an aged `live` read still offered its component"
            );
            let request = cmd(50, 50, 50, 0x00);
            let sent = command::synthesize(&request, engine.feed_mix());
            assert_eq!(sent, request, "an aged `live` read moved a duty byte");
            let bytes = command::to_packet(&sent)
                .expect("the operator's frame is legal")
                .encode();
            assert_eq!(
                bytes[2..5],
                [50, 50, 50],
                "bytes 2/3/4 of the outgoing frame moved: {bytes:02X?}"
            );
            assert_eq!(
                bytes,
                command::to_packet(&request).expect("same frame").encode()
            );
        }
        let feed = &serial_aged.feedforward;
        assert_eq!(
            *feed,
            FeedforwardDto::default(),
            "an aged read must project the inert object, not the stored pair and a held filter: {feed:?}"
        );
        assert_eq!(
            serial_aged.source.status,
            SourceStatus::Live,
            "this host's gate rewrote the peer's word"
        );
        assert!(
            serial_aged
                .source
                .age_ms
                .expect("a stamped read has an age")
                > FEED_INPUT_MAX_AGE_MS,
            "the panel rendered an age inside the bound beside a feed that refused"
        );

        // The same holder fresh again: the component is back after the ladder re-converges, so
        // the refusal above was the age and not a ladder that had already lost the reading. The
        // dead tick decayed the state by one τ step, hence the short re-settle.
        state.pin_reported_age_for_tests(0);
        for engine in [
            &mut fixture as &mut dyn LinkSource,
            &mut serial as &mut dyn LinkSource,
        ] {
            for _ in 0..SETTLED {
                engine.tick();
            }
            engine.tick();
            assert_eq!(
                command::synthesize(&cmd(50, 50, 50, 0x00), engine.feed_mix()),
                cmd(65, 65, 90, 0x00),
                "re-freshening the same holder did not bring the component back"
            );
        }

        // One holder, the word the zero-sidecar machine answers with: a transport word and
        // nothing measured.
        assert!(
            state.publish(&FetchOutcome::claim(SourceClaim::UnknownGeneration {
                proto_gen: 9
            }))
        );
        for engine in [
            &mut fixture as &mut dyn LinkSource,
            &mut serial as &mut dyn LinkSource,
        ] {
            let payload = engine.tick();
            assert_eq!(
                engine.feed_mix(),
                None,
                "a dead input still offered the previous component"
            );
            assert_eq!(payload.source.status, SourceStatus::Transport);
            let feed = &payload.feedforward;
            assert_eq!(
                *feed,
                FeedforwardDto::default(),
                "a transport word must project the inert object, not a held output: {feed:?}"
            );
            assert_eq!(
                command::synthesize(&cmd(50, 50, 50, 0x00), engine.feed_mix()),
                cmd(50, 50, 50, 0x00),
                "a refused component still moved a byte"
            );
            assert!(
                command::is_all_stop(&command::synthesize(&cmd(0, 0, 0, 0x00), engine.feed_mix())),
                "the dead input's refusal changed the emergency stop's shape"
            );
        }
    }

    /// The three host-side criteria and the heartbeat ladder are asked about the frame that goes
    /// out, and the all-stop rule inside `command::synthesize` keeps their answers the same ones
    /// they gave before the ladder existed — including an operator who pulls all three boxes to
    /// zero while a live component exists.
    #[test]
    fn the_latch_criteria_judge_the_frame_that_goes_out_and_all_stop_keeps_its_shape() {
        let mix = Some(FeedMix {
            pump: 0.5,
            fan: 0.5,
        });
        let stop = command::synthesize(&cmd(0, 0, 0, 0x00), mix);
        assert!(command::is_all_stop(&stop));
        assert!(
            !heartbeat_latch_suspends(None, Some(&stop)),
            "an unreadable latch renews a stop-hold instead of suspending (R-A5)"
        );
        assert!(heartbeat_latch_suspends(Some(true), Some(&stop)));
        assert_eq!(
            heartbeat_plan(
                Some(stop),
                heartbeat_latch_suspends(Some(true), Some(&stop)),
                6
            ),
            HeartbeatPlan::Latched
        );
        let loaded = command::synthesize(&cmd(10, 10, 10, 0x00), mix);
        assert_eq!(
            (loaded.pump_a, loaded.pump_b, loaded.fan, loaded.switches),
            (60, 60, 60, 0x00),
            "the merged frame is not the arithmetic this case is about"
        );
        assert!(!command::is_all_stop(&loaded));
        for latch in [Some(true), None, Some(false)] {
            assert!(
                !heartbeat_latch_suspends(latch, Some(&loaded)),
                "latch {latch:?} must not make a {loaded:?} echo the clearance shape"
            );
        }
        let verdict = heartbeat_latch_suspends(Some(true), Some(&loaded));
        let frame = match heartbeat_plan(Some(loaded), verdict, 7) {
            HeartbeatPlan::Send(frame) => frame,
            other => panic!("a merged non-all-stop echo is not the clearance shape: {other:?}"),
        };
        assert_eq!(
            (
                frame.pump_a,
                frame.pump_b,
                frame.fan,
                frame.switches,
                frame.seq
            ),
            (60, 60, 60, 0x00, 7),
            "the re-send re-mixed, rewrote or re-shaped the frame that went out"
        );
        assert_eq!(
            heartbeat_plan(Some(loaded), true, 7),
            HeartbeatPlan::Latched
        );
        for frame in [
            cmd(0, 0, 1, 0x00),
            cmd(0, 0, 0, 0x01),
            cmd(100, 100, 100, 0x07),
        ] {
            assert!(
                !command::is_all_stop(&command::synthesize(&frame, mix)),
                "{frame:?}"
            );
        }
    }

    /// The two feed slots and the ladder are **not** session state: `connect`/`disconnect` clear
    /// the ring, the seq tally and the two heartbeat clocks, and they must not quietly drop a
    /// denominator or a filter a person set. Only the clock stamp is forgotten.
    #[test]
    fn the_feed_parameters_and_the_ladder_are_not_cleared_by_a_session_boundary() {
        let state = published(Some(700.0));
        let mut serial = SerialLink::with_source_state(state);
        serial.set_feedforward(true, Some(700.0)).expect("bound");
        state_the_beat(&serial, BEAT_S);
        for _ in 0..SETTLED {
            serial.tick();
        }
        let before = serial.tick().feedforward;
        assert!(before.ff_pump.is_some(), "the ladder never computed");
        serial.disconnect();
        let after = serial.tick().feedforward;
        assert_eq!(
            before, after,
            "a session boundary moved the feed parameters or the filter"
        );
        assert_eq!(
            serial.feed_mix(),
            Some(FeedMix {
                pump: before.ff_pump.unwrap(),
                fan: before.ff_fan.unwrap()
            })
        );
        // The belief half of the same rule: a person's conviction is not a property of a serial
        // session either.
        serial.set_authority(true, false).expect("armed");
        serial.disconnect();
        let payload = serial.tick();
        assert!(payload.authority.armed && !payload.authority.released);
    }

    /// The dt is the engine's **clock**, not a period baked into the ladder: on a stated 100 ms
    /// beat, 20 ticks credit 20 × 0.1 s = 2.0 s of elapsed time, so under a constant live 700 W
    /// the filter sits at the τ=2.0 s step response 700·(1−e⁻¹) ≈ 442.48 W. A 50 ms baked period
    /// would report 700·(1−e^(−0.5)) ≈ 275.03 W; the gap between those numbers is the error this
    /// case exists to forbid.
    #[test]
    fn the_serial_engine_advances_the_ladder_by_its_clock_not_by_a_baked_period() {
        let state = published(Some(700.0));
        let mut serial = SerialLink::with_source_state(state);
        serial.set_feedforward(true, Some(700.0)).expect("bound");
        state_the_beat(&serial, 0.1);
        let mut payload = serial.tick();
        for _ in 1..20 {
            payload = serial.tick();
        }
        let filtered = payload
            .feedforward
            .filtered_power_w
            .expect("20 live beats of a live input have a filter state")
            as f64;
        let two_seconds = 700.0 * (1.0 - (-1.0f64).exp());
        let one_second = 700.0 * (1.0 - (-0.5f64).exp());
        assert!(
            (filtered - two_seconds).abs() < 0.5,
            "20 beats × 0.1 s stated is 2.0 s, so the filter owes 442.48 W ({filtered})"
        );
        assert!(
            (filtered - one_second).abs() > 50.0,
            "the ladder is back to crediting a nominal 50 ms per step: {filtered}"
        );
        // The production shape beside it: a fresh shipping engine is born measuring.
        let shipping = SerialLink::new();
        assert!(
            shipping
                .io
                .with_feed_mut(|feed| feed.feed_clock.is_measured()),
            "the shipping engine must measure its elapsed time, not state a beat"
        );
    }

    /// One live reading lands in the ladder exactly as `feed.rs` defines it: `total_power_w` is
    /// this tick's gated input, `filtered_power_w` one α-sized step from the cold state, and the
    /// two branches are the normalized ratio times the frozen gains.
    #[test]
    fn a_live_reading_lands_in_the_ladder_and_offers_the_component_the_gains_compute() {
        let state = published(Some(42.0));
        let mut serial = SerialLink::with_source_state(state);
        serial.set_feedforward(true, Some(700.0)).expect("bound");
        state_the_beat(&serial, BEAT_S);
        let feed = serial.tick().feedforward;
        assert_eq!(feed.total_power_w, Some(42.0));
        let expected = 42.0 * (1.0 - (-BEAT_S / 2.0).exp());
        let filtered = f64::from(
            feed.filtered_power_w
                .expect("a live reading creates a filter state"),
        );
        assert!(
            (filtered - expected).abs() < 1e-4,
            "{filtered} != one α step {expected}"
        );
        let normalized = f64::from(feed.normalized.expect("a finite denominator normalizes"));
        assert!((normalized - expected / 700.0).abs() < 1e-5, "{normalized}");
        assert!(
            (f64::from(feed.ff_pump.unwrap()) - normalized * 0.15).abs() < 1e-5,
            "{feed:?}"
        );
        assert!(
            (f64::from(feed.ff_fan.unwrap()) - normalized * 0.40).abs() < 1e-5,
            "{feed:?}"
        );
        let mix = serial.feed_mix().expect("both branches exist");
        assert!(
            (f64::from(mix.pump) - normalized * 0.15).abs() < 1e-5,
            "{mix:?}"
        );

        // A second tick moves the same way from the value the first one reported.
        let second = serial.tick().feedforward;
        let moved = f64::from(second.filtered_power_w.unwrap());
        let step = expected + (42.0 - expected) * (1.0 - (-BEAT_S / 2.0).exp());
        assert!(
            (moved - step).abs() < 1e-4,
            "the second step is not one more α: {moved} != {step}"
        );
    }

    /// **Inert is a shape, not an absence of keys.** A cold engine with the switch on and a
    /// denominator stated projects exactly six `null`s with `active=false` — the documented inert
    /// object — and a holder that later dies returns to that same object on the very next tick:
    /// no retained wattage, no held filter value, no component.
    #[test]
    fn an_absent_source_projects_the_exact_inert_object_and_never_a_stale_component() {
        let state = SourceState::new();
        let mut serial = SerialLink::with_source_state(Arc::clone(&state));
        serial.set_feedforward(true, Some(700.0)).expect("bound");
        assert_eq!(
            serial.tick().feedforward,
            FeedforwardDto::default(),
            "the cold object is not the contract's inert shape"
        );
        assert_eq!(serial.feed_mix(), None);

        // Converge on a live 700 W, then let the input die in place.
        assert!(state.publish(&FetchOutcome::claim(SourceClaim::Live {
            total_power_w: Some(700.0)
        })));
        state.pin_reported_age_for_tests(0);
        state_the_beat(&serial, BEAT_S);
        for _ in 0..SETTLED {
            serial.tick();
        }
        assert!(serial.feed_mix().is_some());
        assert!(
            state.publish(&FetchOutcome::claim(SourceClaim::UnknownGeneration {
                proto_gen: 9
            }))
        );
        assert_eq!(
            serial.tick().feedforward,
            FeedforwardDto::default(),
            "an absent source retained an active value, a held output or the stored pair"
        );
        assert_eq!(serial.feed_mix(), None);
    }

    /// **Measured dt, end to end.** Irregular gaps seeded on the shipping engine's own clock are
    /// credited as their real lengths (not the nominal 50 ms), a 120 s stall is credited the
    /// 0.25 s bound instead of swallowing the gap, and a session boundary costs exactly one held
    /// step before measuring resumes.
    #[test]
    fn the_serial_engine_credits_irregular_measured_gaps_and_clamps_a_long_one() {
        let state = published(Some(700.0));
        let mut serial = SerialLink::with_source_state(state);
        serial.set_feedforward(true, Some(700.0)).expect("bound");
        assert!(
            serial
                .io
                .with_feed_mut(|feed| feed.feed_clock.is_measured())
        );

        // First step of a session: credited 0.0 s, so the filter stays at its initial condition.
        let first = serial.tick().feedforward;
        assert_eq!(
            first.total_power_w,
            Some(700.0),
            "the reading is this tick's reading"
        );
        assert_eq!(
            first.filtered_power_w,
            Some(0.0),
            "the first step invented movement"
        );

        // 40 ms — deliberately not the nominal beat.
        serial.io.with_feed_mut(|feed| {
            feed.feed_clock = FeedClock::Measured {
                last: Some(Instant::now() - Duration::from_millis(40)),
            };
        });
        let f1 = f64::from(serial.tick().feedforward.filtered_power_w.unwrap());
        let e40 = 700.0 * (1.0 - (-0.04f64 / 2.0).exp());
        assert!(
            (f1 - e40).abs() < 0.5,
            "a 40 ms gap was credited {f1}, want one α(0.04) step {e40}"
        );
        let e50 = 700.0 * (1.0 - (-0.05f64 / 2.0).exp());
        assert!(
            (f1 - e50).abs() > 1.0,
            "the ladder credited the nominal 50 ms beat instead of the measured 40 ms: {f1}"
        );

        // 100 ms, from the value the last tick reported.
        serial.io.with_feed_mut(|feed| {
            feed.feed_clock = FeedClock::Measured {
                last: Some(Instant::now() - Duration::from_millis(100)),
            };
        });
        let f2 = f64::from(serial.tick().feedforward.filtered_power_w.unwrap());
        let e100 = f1 + (700.0 - f1) * (1.0 - (-0.1f64 / 2.0).exp());
        assert!(
            (f2 - e100).abs() < 0.5,
            "the 100 ms step is not its own α: {f2} vs {e100}"
        );

        // A 120 s stall: the bound credits 0.25 s, not the whole gap (which would teleport).
        serial.io.with_feed_mut(|feed| {
            feed.feed_clock = FeedClock::Measured {
                last: Some(Instant::now() - Duration::from_secs(120)),
            };
        });
        let f3 = f64::from(serial.tick().feedforward.filtered_power_w.unwrap());
        let e_clamped = f2 + (700.0 - f2) * (1.0 - (-crate::feed::FEED_DT_MAX_S / 2.0).exp());
        assert!(
            (f3 - e_clamped).abs() < 0.5,
            "a 120 s gap was not credited the 0.25 s bound: {f3} vs {e_clamped}"
        );
        assert!(
            f3 < 200.0,
            "the filter jumped toward the sample instead of walking: {f3}"
        );

        // A session boundary forgets the stamp: one held step, then measuring resumes.
        serial.disconnect();
        let held = serial.tick().feedforward;
        assert_eq!(
            held.filtered_power_w,
            Some(f3 as f32),
            "the boundary step moved the filter"
        );
        assert_eq!(
            held.total_power_w,
            Some(700.0),
            "the live reading vanished with the session"
        );
        assert!(
            serial.feed_mix().is_some(),
            "the ladder answer vanished with the session"
        );
        serial.io.with_feed_mut(|feed| {
            feed.feed_clock = FeedClock::Measured {
                last: Some(Instant::now() - Duration::from_millis(60)),
            };
        });
        let f4 = f64::from(serial.tick().feedforward.filtered_power_w.unwrap());
        let e60 = f3 + (700.0 - f3) * (1.0 - (-0.06f64 / 2.0).exp());
        assert!(
            (f4 - e60).abs() < 0.5,
            "measuring did not resume after the boundary: {f4} vs {e60}"
        );
        assert!(
            f4 > f3 + 1.0,
            "the resumed step was credited no time: {f4} vs {f3}"
        );
    }
}

/// D5 round-trip at the shipping feed host: the operator's denominator survives a restart, the
/// switch never does, a failed save is reported instead of accepted, and a cleared denominator
/// leaves nothing for the next boot to resurrect.
#[cfg(test)]
mod feed_persistence_tests {
    use super::*;
    use crate::feed::{PersistedFeed, load_denominator_at};
    use crate::source_state::{FetchOutcome, SourceClaim};
    use std::fs;
    use std::path::Path;

    /// Scratch lives under the workspace `target/` (git-ignored, away from every banned temp
    /// location), one subdirectory per test so parallel runs cannot collide.
    fn scratch_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/bypass-gui-tests")
            .join("m3s3")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn seeded(dir: &std::path::Path) -> PersistedFeed {
        let file = dir.join(bypass_feed::persist::CONFIG_FILE);
        PersistedFeed {
            storage: Some(FeedStorage::Legacy(dir.to_path_buf())),
            denominator: load_denominator_at(&file),
        }
    }

    #[test]
    fn a_stated_denominator_survives_a_restart_and_the_switch_does_not() {
        let dir = scratch_dir("roundtrip");
        let io = SerialIo::with_persisted_feed(
            SourceState::new(),
            PersistedFeed {
                storage: Some(FeedStorage::Legacy(dir.clone())),
                denominator: None,
            },
        );
        assert_eq!(
            io.feed_parameters(),
            (false, None),
            "a fresh engine invented a pair"
        );
        io.set_feedforward(true, Some(640.0))
            .expect("a sane denominator saves");
        assert_eq!(io.feed_parameters(), (true, Some(640.0)));
        let file = dir.join(bypass_feed::persist::CONFIG_FILE);
        assert_eq!(
            load_denominator_at(&file),
            Some(640.0),
            "the save did not reach the file"
        );

        // The next boot: the denominator returns, the switch does not (D5).
        let source = SourceState::new();
        let restarted_io = SerialIo::with_persisted_feed(Arc::clone(&source), seeded(&dir));
        assert_eq!(
            restarted_io.feed_parameters(),
            (false, Some(640.0)),
            "`active` was persisted or the denominator was lost"
        );
        let mut link = SerialLink {
            io: Arc::clone(&restarted_io),
        };
        let payload = link.tick();
        assert_eq!(
            payload.feedforward,
            FeedforwardDto::default(),
            "with no source the persisted denominator must not be projected as an input"
        );
        // The stored denominator is still there: one live reading projects it, with the switch
        // still off (it is never persisted) and no computed slot from the seed alone.
        assert!(source.publish(&FetchOutcome::claim(SourceClaim::Live {
            total_power_w: Some(42.0)
        })));
        source.pin_reported_age_for_tests(0);
        let live = link.tick().feedforward;
        assert!(!live.active, "the persisted payload turned the switch on");
        assert_eq!(live.max_power_w, Some(640.0));
        assert_eq!(
            live.total_power_w,
            Some(42.0),
            "a denominator is not a measurement"
        );
        assert_eq!(
            restarted_io.feed_mix(),
            None,
            "the switch is off, so no component"
        );

        // Clearing removes the stored denominator; the next boot shows null, never 700.
        restarted_io
            .set_feedforward(false, None)
            .expect("a clear is a legal setting");
        assert!(!file.exists(), "the cleared denominator left a file behind");
        assert_eq!(seeded(&dir).denominator, None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_save_is_reported_and_the_pair_does_not_move() {
        let dir = scratch_dir("blocked");
        fs::create_dir_all(&dir).expect("scratch dir");
        let blocker = dir.join("blocked-parent");
        fs::write(&blocker, "a plain file where a directory must be").expect("blocker");
        let io = SerialIo::with_persisted_feed(
            SourceState::new(),
            PersistedFeed {
                storage: Some(FeedStorage::Legacy(blocker.join("nested"))),
                denominator: None,
            },
        );
        let error = io
            .set_feedforward(true, Some(640.0))
            .expect_err("an unwritable location must not be reported as accepted");
        assert!(
            !error.is_empty(),
            "the save failure came back without its reason"
        );
        assert_eq!(
            io.feed_parameters(),
            (false, None),
            "a failed save still moved the in-memory pair"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
