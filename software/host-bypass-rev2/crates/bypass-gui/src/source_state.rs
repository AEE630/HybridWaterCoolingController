//! `source` — the producer behind the payload's `source` object.
//!
//! Ported from the debug station's `bypass-gui/src/source_state.rs` in M1-A2 and wired
//! into the tick in M2-1b: both engines now carry the appended `source` object (the
//! fourteenth key), and `both_engines_project_the_same_words_from_the_same_snapshot`
//! pins that the object is decided by its publisher, not by the engine. M2-2 starts the
//! producer: [`start_pipe_pump`] is the serial engine's caller, the debug fixture starts
//! [`spawn_pump`] on its own synthetic probe, and an untouched holder still renders
//! `never_tried` with six nulls — the honest word for "this session never asked".
//! M2-2b adds the round's own connection ([`PipeSession`]) and the seventh key,
//! [`SourceDto::power_w`].
//!
//! **D1/D10 boundary**: this module opens a named pipe and starts a fetch *thread*. It
//! never starts, supervises or terminates the sidecar process, and it never reads an
//! exit code (there is no child handle to read one from). Nothing here writes a file.
//!
//! What it owns:
//!
//! 1. [`SourceState`] — one small mutex, one already-projected [`SourceDto`], one
//!    wall-clock [`Instant`]. [`SourceState::snapshot_dto`] is the whole in-lock
//!    surface a tick may touch.
//! 2. [`SourceProbe`] + [`PipeSourceProbe`] — the injection seam and the only thing
//!    in this crate that may open a `\\.\pipe\`. Both blocking pipe calls run on the
//!    pump's own thread and never inside the engine lock (`snapshot::lock_now`).
//!    One verified connection carries a hello followed by successive samples. Only
//!    new readings advance their timestamp. The session closes on failure or prolonged silence.
//! 3. [`SourceClaim`] + [`SourceState::publish`] — the only route from a pipe/peer
//!    observation to a payload word, written so the words this seat may not produce
//!    are unreachable from the arms that exist.
//!
//! Which words this seat gives a producer for:
//!
//! | `source.status` | producer here | why |
//! | --- | --- | --- |
//! | `never_tried` | the initial state, [`SourceClaim::Reached`] (`hello` with no sample in the round, or a clean `bye`), and [`SourceClaim::PeerSample`] when the peer's own sample says so | the closed set's one cell for "no reading determined yet": never asked, connected with no first reading, or the peer's own word for a source that has not read yet |
//! | `transport` | [`SourceClaim::Local`] (this process's own [`PipeFault`]), [`SourceClaim::UnknownGeneration`] (a generation this client cannot read), and [`SourceClaim::PeerSample`] carrying the peer's own `transport` word | `PipeFault::status` is a `const fn` answering `transport` and nothing else; a handshake that carried no sample is not a failure word |
//! | `live` | [`SourceClaim::Live`]: a decoded `sample` whose own status word is `live` | the peer's frame, not this host's guess |
//! | `driver_missing` / `not_permitted` | [`SourceClaim::PeerSelfReported`] from `hello`'s two self-report objects, and [`SourceClaim::PeerSample`] when the peer puts either word in its own sample | `hello` is refused at [`driver_word`] unless `self_report == true`; a sample is the peer's own availability verdict |
//! | `hardware_absent` / `ring0_channel_missing` | [`SourceClaim::PeerSample`] | the peer's own sample is the producer; this host still cannot invent either word locally |
//!
//! A decoded sample's `status` and `detail` are both typed closed sets
//! ([`PeerStatus`] / [`PeerDetail`]), and the codec refuses a word outside them before
//! this module sees it. So a non-live sample is adopted **with its own detail** instead
//! of being collapsed into `Reached` → `never_tried`, and there is no out-of-list peer
//! word to fold: an unrecognised spelling is a refused line, which publishes nothing.
//!
//! Absence is never a zero: `age_ms` is `None` until a read happened (rendering
//! `null`, never `0`); a `SelfReport::value` is believed only when it is literally
//! `Some(false)`; and each handshake slot is announced on its own, so a `hello` may
//! announce a generation and a library version while answering `no_producer` for the
//! driver version.
//!
//! ## Why the source object is defined here
//!
//! M2's `dto.rs` carries the appended `source` key; [`SourceDto`], [`SourceStatus`]
//! and [`SourceDetail`] still live beside their producer, so the projection and the
//! words it can emit stay in one file. The seven-key shape (six availability/handshake
//! keys plus the appended raw power reading) and the closed word sets are the debug
//! station's, plus M2-2b's `power_w`.

#![allow(dead_code)] // the projection is wired in M2-2; a few holders are still test-only.

mod peer;
pub(crate) use peer::{local_image_path, sidecar_executable};
use peer::{PeerTrust, ServerProcess};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_READ_ATTRIBUTES, FILE_READ_DATA, SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT, SYNCHRONIZE,
};

use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use bypass_pipe::codec::{self, Decoded};
use bypass_pipe::frames::{
    Frame, Hello, Reading, Sample, SelfReport, SourceDetail as PeerDetail,
    SourceStatus as PeerStatus,
};
use bypass_pipe::pipe::{pipe_path, Message, PROBE_BUDGET, RECV_BUDGET, RETRY_PAUSE};
use bypass_pipe::winerror::{self, CallSite, PipeFault};
use bypass_pipe::words::{CODE_DUPLICATE_KEY, MAX_LINE_BYTES};

/// The payload's `source` object keys, in declaration (= JSON emission) order. Restated
/// here the way the debug station's `mock.rs` restated them, so a case can pin the
/// rendered key sequence against one literal.
///
/// M2-2b appends `power_w` as the seventh key. The six availability/handshake keys keep
/// their names and meanings; the power reading needed its own slot because those six are
/// an availability plane and a handshake, not a reading. `power_w` is the newest `live`
/// sample's `cpu/power/0/0` measurement in watts, `null` when that round carried no
/// usable number (never `0` for an absence).
pub const SOURCE_KEYS: [&str; 7] = [
    "status",
    "age_ms",
    "detail",
    "proto_generation",
    "lib_version",
    "driver_version",
    "power_w",
];

/// The link freshness window the pump's pacing must fit inside. The debug station's
/// `link::STALE_MS` is 1000; M1 has no link producer yet, so the number lives here
/// until M2 moves it beside the link that renders it. Only the pacing case reads it.
pub const LINK_STALE_MS: u64 = 1000;

/// `source` — whether this machine's external data source is reachable, plus the
/// handshake triple that says *which* thing answered.
///
/// Only [`SourceStatus::NeverTried`] and five `null`s are reachable without a
/// producer, and every other value is a claim with a producer behind it. The three
/// handshake slots are each filled only by the peer's own announcement; none is
/// derived from another.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SourceDto {
    pub status: SourceStatus,
    /// ms since the newest stamped read. `null` = never read, never `0`.
    pub age_ms: Option<u64>,
    /// A word from a controlled vocabulary, never verbatim error text.
    pub detail: Option<SourceDetail>,
    /// Protocol generation announced at handshake. `null` until a handshake.
    pub proto_generation: Option<String>,
    /// Version of the library the peer is built against. `null` until handshake.
    pub lib_version: Option<String>,
    /// Version of the ring0 driver **as the peer reports it**. `null` until a handshake
    /// whose `driver_version` cell actually announces a reading.
    ///
    /// Never filled from [`SourceDto::lib_version`]: the two cells answer for different
    /// planes, and the producer's own gate refuses one answering for the other. The
    /// `basis` / `reported_by` / `self_report` layer does not fit in these keys, so it
    /// survives in the pump's one-shot sentence ([`note_for`]).
    pub driver_version: Option<String>,
    /// The newest `live` sample's measured power, in watts, from the one channel this
    /// host asks the peer for (`cpu/power/0/0`, unit `w`). `null` until a live sample
    /// carries a usable number, and `null` again as soon as a round publishes a
    /// non-`live` word — an absence or an unusable channel is never rendered as `0`.
    ///
    /// This is the raw sample value, not a machine total and not the M3 low-pass:
    /// `feedforward.total_power_w` takes this same number as its input when the read is
    /// fresh, and `feedforward.filtered_power_w` is the M3 filter's output, not this slot.
    #[serde(serialize_with = "crate::dto::serialize_optional_f32_like_json_rs")]
    pub power_w: Option<f32>,
}

/// `source.status` — the closed availability word.
///
/// The set is seven words: `hardware_absent` and `ring0_channel_missing` split the
/// old `no_data`, which is gone rather than kept beside its successors.
/// `driver_missing` and `not_permitted` may only ever be self-reported by the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceStatus {
    /// A read succeeded and the value is usable.
    Live,
    /// The peer exists but the transport failed.
    Transport,
    /// This machine has no such hardware.
    HardwareAbsent,
    /// The ring0 channel is missing.
    Ring0ChannelMissing,
    /// The peer says its ring0 driver is absent. Self-reported only.
    DriverMissing,
    /// The peer says it is not permitted. Self-reported only.
    NotPermitted,
    /// Nothing has been attempted this session.
    #[default]
    NeverTried,
}

impl SourceStatus {
    /// The payload spelling. Kept beside the serde attribute so
    /// `words_are_the_same_words_on_both_sides` can compare the two spellings instead
    /// of trusting one of them.
    pub const fn as_str(self) -> &'static str {
        match self {
            SourceStatus::Live => "live",
            SourceStatus::Transport => "transport",
            SourceStatus::HardwareAbsent => "hardware_absent",
            SourceStatus::Ring0ChannelMissing => "ring0_channel_missing",
            SourceStatus::DriverMissing => "driver_missing",
            SourceStatus::NotPermitted => "not_permitted",
            SourceStatus::NeverTried => "never_tried",
        }
    }
}

/// `source.detail` — the controlled vocabulary substituted for verbatim error text.
///
/// Every word states a distinct failure the transport layer or the peer can tell
/// apart. Neither [`bypass_pipe::winerror::classify`] nor
/// `classify_budget_exhausted` can name `elevation_refused`: no local win32 code may
/// state a verdict about a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceDetail {
    /// No peer instance exists to talk to.
    PeerAbsent,
    /// A peer exists but every instance is occupied.
    PeerBusy,
    /// The connection was established and then lost.
    PeerDied,
    /// The pipe could not be opened for permission reasons.
    OpenRefused,
    /// Elevation was refused as a verdict about the caller's token.
    ElevationRefused,
    /// The operator dismissed the elevation prompt.
    PromptDismissed,
    /// The peer is up but its ring0 device could not be opened.
    Ring0OpenFailed,
    /// A connect-side wait ran out of budget (measured win32 121 at a wait, or this
    /// client's own retry budget ending on a transient code).
    ConnectTimedOut,
    /// This machine answered that the operation requires elevation (measured win32 740).
    ElevationRequired,
}

impl SourceDetail {
    /// The payload spelling, pinned against serde's `rename_all` by
    /// `words_are_the_same_words_on_both_sides`.
    pub const fn as_str(self) -> &'static str {
        match self {
            SourceDetail::PeerAbsent => "peer_absent",
            SourceDetail::PeerBusy => "peer_busy",
            SourceDetail::PeerDied => "peer_died",
            SourceDetail::OpenRefused => "open_refused",
            SourceDetail::ElevationRefused => "elevation_refused",
            SourceDetail::PromptDismissed => "prompt_dismissed",
            SourceDetail::Ring0OpenFailed => "ring0_open_failed",
            SourceDetail::ConnectTimedOut => "connect_timed_out",
            SourceDetail::ElevationRequired => "elevation_required",
        }
    }
}

/// The peer's `hello` self-report word, spelled as the two cells the ruling allows and
/// nothing else. A `String`, a [`SourceStatus`] or any of the other five words cannot
/// be reached through this type, which is the structural half of "these two words may
/// only ever be self-reported".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerDriverWord {
    /// `PawnIo.IsInstalled` (registry basis) said `false`.
    DriverMissing,
    /// `PawnIo.IsLoaded` (process-handle basis) said `false`.
    NotPermitted,
}

impl PeerDriverWord {
    const fn status(self) -> SourceStatus {
        match self {
            PeerDriverWord::DriverMissing => SourceStatus::DriverMissing,
            PeerDriverWord::NotPermitted => SourceStatus::NotPermitted,
        }
    }
}

/// What one fetch round is able to state. Seven arms, each with exactly one projection,
/// so "which words can this seat produce" is answerable by reading this list.
#[derive(Debug, Clone)]
pub enum SourceClaim {
    /// Nothing was asked of the kernel at all (no pipe name, or a name that is not a
    /// name). Publishes nothing; the holder stays on `never_tried`.
    NotAttempted,
    /// This process's own transport-plane observation. `transport` by construction.
    Local(PipeFault),
    /// Reached a peer of a generation this client reads and this round carried no
    /// sample (a `hello`, or a clean `bye`, with nothing else). `never_tried` with
    /// `detail` absent: the seven status words have no "connected but unread" cell,
    /// and the one word for "nothing determined yet" is the same word the peer's own
    /// undetermined source answers. A non-null `age_ms` beside it (the handshake
    /// stamped one) is what keeps this apart from a session that never asked, and a
    /// real transport failure still speaks `transport` with its own detail.
    Reached,
    /// A decoded `sample` whose own `status` word is `live`. The only producer of
    /// `live`, the only producer of the payload's `source.power_w`, and the only
    /// producer of the feed path's input: `total_power_w` is what the channels this peer
    /// is asked to publish summed to in that very sample, and `None` says "live and
    /// still no number".
    Live { total_power_w: Option<f32> },
    /// A decoded `sample` whose own status word is **not** `live`: the peer's own
    /// availability verdict, carried with the `detail` word from the same frame.
    ///
    /// Both words are adopted rather than collapsed into [`SourceClaim::Reached`]:
    /// `never_tried` / `ring0_channel_missing` / `hardware_absent` are the peer saying
    /// *why* it has no reading, and rewriting them as `transport` is the lie that hid
    /// the peer's status behind 传输故障. No power is published with a non-`live` word.
    PeerSample {
        status: PeerStatus,
        detail: Option<PeerDetail>,
    },
    /// `hello`'s self-report layer asserted one of the two driver words, with its
    /// `basis` / `reported_by` / `self_report` still attached.
    PeerSelfReported {
        word: PeerDriverWord,
        basis: String,
        reported_by: String,
        self_report: bool,
    },
    /// A `hello` announcing a protocol generation this client does not read.
    /// `transport`, and the unrecognised number still travels into `proto_generation`.
    UnknownGeneration { proto_gen: i64 },
    /// The connection is open and this beat brought no message. Publishes nothing.
    Silent,
    /// Something happened that the closed word sets have no cell for: a framing
    /// violation, a refused line, a peer `error` frame, a win32 code with no row, or
    /// `std` refusing the reader thread. Publishes nothing, and is not merged with
    /// [`SourceClaim::Silent`].
    Unclaimed,
}

/// One round's report: what may be claimed, plus the handshake decoded **in this
/// round** (if any). The `Option<Hello>` is per-round rather than a cache, because it
/// doubles as the statement "a read happened now", which is what `source.age_ms`
/// measures.
#[derive(Debug, Clone)]
pub struct FetchOutcome {
    pub claim: SourceClaim,
    pub hello: Option<Hello>,
    heat_channels: Option<Vec<HeatChannel>>,
}

impl FetchOutcome {
    pub(crate) fn claim(claim: SourceClaim) -> Self {
        FetchOutcome {
            claim,
            hello: None,
            heat_channels: None,
        }
    }

    pub(crate) fn with_hello(claim: SourceClaim, hello: &Hello) -> Self {
        FetchOutcome {
            claim,
            hello: Some(hello.clone()),
            heat_channels: None,
        }
    }
}

/// The seam. One method, no arguments: a test can hand back any arm without a pipe, a
/// thread or a clock, and the production arm is the only implementor in the shipped
/// binary.
pub trait SourceProbe: Send {
    fn fetch(&mut self) -> FetchOutcome;
    fn streaming(&self) -> bool {
        false
    }
}

/// The snapshot holder. `Arc` because the pump thread and both engines address the
/// same one; the mutex is held only for an assignment or a seven-field clone.
pub struct SourceState {
    published: Mutex<Published>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct HeatChannel {
    pub id: String,
    pub physical_device_id: Option<String>,
    // Display-only metadata stays out of periodic telemetry and recording projections.
    #[serde(skip)]
    pub display_name: Option<String>,
    pub value: Option<f32>,
    pub unit: &'static str,
    pub validity: &'static str,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct HeatSnapshot {
    pub seq: u64,
    pub age_ms: Option<u64>,
    pub source_status: &'static str,
    pub channels: Vec<HeatChannel>,
    #[serde(skip)]
    pub at: Option<Instant>,
}

impl HeatSnapshot {
    pub fn reading(&self, id: &str) -> Option<f32> {
        self.channels.iter().find(|channel| channel.id == id)?.value
    }
}

#[derive(Debug, Clone)]
struct Published {
    status: SourceStatus,
    detail: Option<SourceDetail>,
    proto_generation: Option<String>,
    lib_version: Option<String>,
    /// Written only by a `hello` that literally self-reports a version — see
    /// [`driver_version_claim`].
    driver_version: Option<String>,
    last_read_at: Option<Instant>,
    /// The newest `live` sample's power sum over [`POWER_CHANNELS`], written and
    /// cleared **with** `status` (see [`SourceState::publish`]). Read by both the
    /// payload's `source.power_w` and the feed input gate: one number, one producer.
    power_w: Option<f32>,
    heat_channels: Vec<HeatChannel>,
    heat_seq: u64,
    heat_at: Option<Instant>,
    /// **Test-only** pinned age in milliseconds, reported instead of the elapsed one by
    /// [`observed_age_ms`] whenever a read has been stamped. No production path writes
    /// it; it exists because `SourceState` otherwise has no clock seam at all.
    #[cfg(test)]
    reported_age_override_ms: Option<u64>,
}

impl Default for Published {
    fn default() -> Self {
        Published {
            status: SourceStatus::NeverTried,
            detail: None,
            proto_generation: None,
            lib_version: None,
            driver_version: None,
            last_read_at: None,
            power_w: None,
            heat_channels: Vec::new(),
            heat_seq: 0,
            heat_at: None,
            #[cfg(test)]
            reported_age_override_ms: None,
        }
    }
}

/// The owner's freshness bound on the feed input — 2026-10-19 ruling
/// 「加门，阈值 2500，按本帧不叠加裁定」.
///
/// Repeated replies may carry one cached reading. Only a newer update sequence
/// refreshes that reading's age.
pub const FEED_INPUT_MAX_AGE_MS: u64 = 2500;

/// The age at which the sidecar readings strip must stop calling the last published word
/// current. It is **not** a payload key and it never rewrites `source.status`: the
/// publisher's word stays on screen and `source.age_ms` is the only expiry signal. The
/// number is [`FEED_INPUT_MAX_AGE_MS`], the one owner-ruled freshness bound in this crate,
/// reused rather than invented — the strip and the feed gate read the same age.
pub const SOURCE_STALE_MS: u64 = FEED_INPUT_MAX_AGE_MS;

/// Whether an age is inside [`SOURCE_STALE_MS`]. `None` (no read yet) is never current;
/// the bound is inclusive, matching [`feed_carries_component_this_frame`].
#[must_use]
pub const fn source_is_current(age_ms: Option<u64>) -> bool {
    match age_ms {
        Some(age) => age <= SOURCE_STALE_MS,
        None => false,
    }
}

/// The freshness half of [`SourceState::feed_input_w`], with no holder, no lock and no
/// clock inside it: `true` only when the newest stamped read is at most
/// [`FEED_INPUT_MAX_AGE_MS`] old. The bound is inclusive. A `None` age is refused like
/// any other reading nobody can vouch for.
#[must_use]
pub const fn feed_carries_component_this_frame(age_ms: Option<u64>) -> bool {
    source_is_current(age_ms)
}

/// The one age this holder speaks with: milliseconds since the newest stamped read,
/// `None` when no round ever stamped one. Both readers go through here —
/// [`SourceState::snapshot_dto`] renders it and [`SourceState::feed_input_w`] judges the
/// feed gate on it — which makes "the panel showed an age inside the bound while the
/// gate refused" unconstructible.
fn observed_age_ms(published: &Published) -> Option<u64> {
    let stamped = published
        .last_read_at
        .map(|at| at.elapsed().as_millis() as u64);
    #[cfg(test)]
    let stamped = match (stamped, published.reported_age_override_ms) {
        (Some(_), Some(pinned)) => Some(pinned),
        _ => stamped,
    };
    stamped
}

impl SourceState {
    pub(crate) fn heat_snapshot(&self, now: Instant) -> HeatSnapshot {
        let published = self.lock();
        let age_ms = published
            .heat_at
            .map(|at| now.saturating_duration_since(at).as_millis() as u64);
        let mut channels = published.heat_channels.clone();
        if published.status != SourceStatus::Live || !source_is_current(age_ms) {
            for channel in &mut channels {
                channel.value = None;
                channel.validity = if published.status == SourceStatus::Live {
                    "stale"
                } else {
                    "unavailable"
                };
            }
        }
        HeatSnapshot {
            seq: published.heat_seq,
            age_ms,
            source_status: published.status.as_str_display(),
            channels,
            at: published.heat_at,
        }
    }

    /// A holder that has never been published to.
    pub fn new() -> Arc<Self> {
        Arc::new(SourceState {
            published: Mutex::new(Published::default()),
        })
    }

    /// Bounded, poisoned-tolerant, never a fabricated word. The publisher's critical
    /// section is one assignment, so contending here means a genuinely wedged process —
    /// and answering `never_tried` because a lock was busy is precisely the lie this
    /// module exists to prevent.
    fn lock(&self) -> MutexGuard<'_, Published> {
        match self.published.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                let waited = Instant::now();
                loop {
                    match self.published.try_lock() {
                        Ok(guard) => return guard,
                        Err(TryLockError::Poisoned(poisoned)) => return poisoned.into_inner(),
                        Err(TryLockError::WouldBlock) => {
                            if waited.elapsed() >= crate::snapshot::LOCK_TIMEOUT {
                                return self
                                    .published
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                            }
                            std::thread::sleep(Duration::from_millis(1));
                        }
                    }
                }
            }
        }
    }

    /// The one thing `tick()` may do here: read an already-projected snapshot and
    /// compute an age from this machine's own clock. `age_ms` is `None` until a read
    /// happened, so "never read" renders `null` and never `0`.
    pub fn snapshot_dto(&self) -> SourceDto {
        let published = self.lock();
        SourceDto {
            status: published.status,
            age_ms: observed_age_ms(&published),
            detail: published.detail,
            proto_generation: published.proto_generation.clone(),
            lib_version: published.lib_version.clone(),
            driver_version: published.driver_version.clone(),
            // The same assignment that wrote the `live` word wrote this number; a
            // non-live round clears it. The age beside it is what says whether the pair
            // is still current, so the strip can mark it stale without a second flag.
            power_w: published.power_w,
        }
    }

    /// The pair an operator sees, for the pump's change-only log line.
    pub fn spoken_words(&self) -> (SourceStatus, Option<SourceDetail>) {
        let published = self.lock();
        (published.status, published.detail)
    }

    /// The feed path's input, gated on three things: the newest published word is
    /// `live`, that very round carried a number over [`POWER_CHANNELS`], **and** the
    /// read behind it is inside [`FEED_INPUT_MAX_AGE_MS`].
    ///
    /// This is a refusal rather than a hold: any other word, a `live` round with no
    /// usable channel, and a `live` round nobody has re-read since the bound all answer
    /// `None`, so the ladder sees "no measurement this tick" instead of 0 W.
    ///
    /// It reads the same [`Published::power_w`] the payload's `source.power_w` renders;
    /// the two differ only in this freshness gate, which the strip expresses as a
    /// stale mark beside the same age. One number, one producer, no second opinion.
    ///
    /// **P0-A: this is the feed's only eligibility question.** A caller must never fall back to
    /// `SourceDto::power_w` when this answers `None`: `power_w` stays renderable beside a stale or
    /// non-live word (that is the source card's fact), while this method is what says whether the
    /// number may be *this tick's input*. `None` therefore covers all three failure kinds the
    /// plan names — transport, any other non-`live` word, and an aged read — plus a `live` round
    /// with no usable channel, so the ladder has one absence arm and no retained-value path.
    pub fn feed_input_w(&self) -> Option<f32> {
        let published = self.lock();
        if published.status != SourceStatus::Live {
            return None;
        }
        if !feed_carries_component_this_frame(observed_age_ms(&published)) {
            return None;
        }
        published.power_w
    }

    /// **Test-only clock seam**: make this holder report `age_ms` instead of the
    /// elapsed number, for both [`observed_age_ms`] readers. It moves an age and
    /// nothing else: it fabricates no word, no number and no read.
    #[cfg(test)]
    pub fn pin_reported_age_for_tests(&self, age_ms: u64) {
        self.lock().reported_age_override_ms = Some(age_ms);
    }

    /// Project and publish. Returns `false`, having written nothing, for the three arms
    /// that may not state anything.
    pub fn publish(&self, outcome: &FetchOutcome) -> bool {
        let (status, detail, power_w) = match &outcome.claim {
            SourceClaim::NotAttempted | SourceClaim::Silent | SourceClaim::Unclaimed => {
                return false
            }
            SourceClaim::Local(fault) => (
                peer_status_word(fault.status()),
                Some(peer_detail_word(fault.detail())),
                None,
            ),
            // A handshake with no sample is not a transport failure: the pipe worked and
            // the peer spoke, it just has no reading yet (the measured shape of a peer
            // blocked in `ReadOnce`). The closed seven's one "not determined yet" word is
            // `never_tried` — the same word the peer's own undetermined source answers —
            // and `detail` stays absent because all nine detail words name failures.
            SourceClaim::Reached => (SourceStatus::NeverTried, None, None),
            // A generation this client cannot read is a decode refusal, not an absence.
            SourceClaim::UnknownGeneration { .. } => (SourceStatus::Transport, None, None),
            SourceClaim::Live { total_power_w } => (SourceStatus::Live, None, *total_power_w),
            // The peer's own sample is the producer for its own availability verdict:
            // both the status word and the detail word travel into the payload unchanged.
            // This arm writes `power_w = None` like every other non-`live` arm.
            SourceClaim::PeerSample { status, detail } => (
                peer_status_word(*status),
                detail.map(peer_detail_word),
                None,
            ),
            SourceClaim::PeerSelfReported {
                word, self_report, ..
            } => {
                // A claim that did not mark itself as a self-report is not a self-report.
                if !*self_report {
                    return false;
                }
                (word.status(), None, None)
            }
        };
        // Every arrival that states something is a read in the age's sense: the handshake,
        // a `live` sample, and a non-`live` sample (the peer answering "no usable reading"
        // now). A round that publishes nothing stamps nothing, so the age can only grow.
        let read_happened = outcome.hello.is_some()
            || matches!(
                outcome.claim,
                SourceClaim::Live { .. } | SourceClaim::PeerSample { .. }
            );
        let mut published = self.lock();
        published.status = status;
        published.detail = detail;
        // The feed input is written by the same assignment as the word it belongs to,
        // and every non-`live` arm writes `None` with it: a round that says `transport`
        // cannot leave a number behind for `feed_input_w` to find.
        published.power_w = power_w;
        if let Some(channels) = &outcome.heat_channels {
            published.heat_channels.clone_from(channels);
            published.heat_seq = published.heat_seq.wrapping_add(1);
            published.heat_at = Some(Instant::now());
        }
        // The triple is written by a handshake and not cleared by a later failure:
        // "which peer answered, at which generation" stays on screen while its pipe is
        // being mourned, because the age slot is what says how old the claim is.
        if let Some(hello) = outcome.hello.as_ref() {
            published.proto_generation = Some(hello.proto_gen.to_string());
            published.lib_version = Some(hello.lib_version.clone());
            published.driver_version = driver_version_claim(hello).map(|reported| reported.version);
        } else if let SourceClaim::UnknownGeneration { proto_gen } = outcome.claim {
            published.proto_generation = Some(proto_gen.to_string());
        }
        if read_happened {
            published.last_read_at = Some(Instant::now());
        }
        true
    }
}

/// A `hello`'s two self-report objects → the one word the peer is allowed to assert.
/// Order matters: "not installed" is the earlier cause, so it wins over "not loaded",
/// and `no_producer` — the shipped 0.9.4 answer — yields nothing.
fn peer_driver_claim(hello: &Hello) -> Option<SourceClaim> {
    driver_word(&hello.driver_installed, PeerDriverWord::DriverMissing)
        .or_else(|| driver_word(&hello.driver_loaded, PeerDriverWord::NotPermitted))
}

/// `value` must be *literally* `Some(false)`: an absent value is not `false`, and
/// `Some(true)` is the peer saying the fact is fine, which is not a word this payload
/// carries.
fn driver_word(report: &SelfReport, word: PeerDriverWord) -> Option<SourceClaim> {
    if report.state != "self_reported" || report.value != Some(false) {
        return None;
    }
    Some(SourceClaim::PeerSelfReported {
        word,
        basis: report.provenance.basis.clone(),
        reported_by: report.provenance.reported_by.clone(),
        self_report: report.provenance.self_report,
    })
}

/// One `hello`'s self-reported driver **text**, with `basis` / `reported_by` /
/// `self_report` still attached. Reachable only from a marked self-report, so "the peer
/// read this off its own installed driver image" never becomes "this host knows a
/// driver version".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfReportedVersion {
    pub version: String,
    pub basis: String,
    pub reported_by: String,
    pub self_report: bool,
}

/// The reader of `hello`'s `driver_version` cell. Three shapes answer `None`, and they
/// are three different sentences: the key is absent, the cell says `no_producer`, and
/// the text is empty. A version is never filled in from `lib_version`.
fn driver_version_claim(hello: &Hello) -> Option<SelfReportedVersion> {
    let report = hello.driver_version.as_ref()?;
    if report.state != "self_reported" || !report.provenance.self_report {
        return None;
    }
    let version = report
        .value
        .as_deref()
        .filter(|text| !text.trim().is_empty())?;
    Some(SelfReportedVersion {
        version: version.to_string(),
        basis: report.provenance.basis.clone(),
        reported_by: report.provenance.reported_by.clone(),
        self_report: report.provenance.self_report,
    })
}

/// The power channels this host asks its peer to publish, and therefore the whole of
/// what [`SourceDto::power_w`] and `feedforward.total_power_w` can honestly claim to be.
///
/// One id, and the list is a **fact about the peer**: the sidecar requests exactly
/// `cpu/power/0/0` per `Update()` round (`sidecar-lhm/src/Program.cs`), and that node is
/// LHM's CPU package power, whose unit word is `w` (`LhmTreeWalker`: `SensorType.Power →
/// UnitWords.Watt`). The value is in watts as the library returned it. A second (GPU)
/// term does not exist on this pipe yet, so the panel must not call the number a machine
/// total.
const POWER_CHANNELS: [&str; 1] = ["cpu/power/0/0"];

/// One live sample summed over [`POWER_CHANNELS`], or `None` when the sum is not
/// computable.
///
/// The refusal is per channel and it is whole: a channel that is `node_no_value`,
/// `unknown_state`, listed in the sample's `absent` list, ambiguous (its id appears on
/// more than one row), or missing from the frame entirely makes the **whole** sum
/// absent. A `measured` value is believed as it is, **including `0.0`** (an idle machine
/// is a reading, not an absence), but only when it is a finite number that the payload's
/// `f32` can hold: `NaN`, an infinity, and an `f64` that overflows `f32` are refused
/// rather than published as `inf` — and never folded into `0`. The unit is checked, not
/// assumed: the one accepted spelling is the peer's own `w`, so a reading in `kW` cannot
/// be printed as watts by accident.
fn sample_power_w(sample: &Sample) -> Option<f32> {
    let mut total = 0.0f32;
    for id in POWER_CHANNELS {
        // The absent list is the peer's whole-node statement. A `measured` row for the
        // same id beside it is a contradiction, not a tie the first row may win.
        if sample.is_node_absent(id) {
            return None;
        }
        // Two rows for one id cannot be resolved by `reading`'s first-match; the
        // frame does not say which number is the channel's. Ask about **this** id:
        // `duplicate_channel_id` names the first repeated id anywhere, so an earlier
        // duplicate of another id must not hide this channel's second row.
        if sample.has_duplicate_channel_id(id) {
            return None;
        }
        match sample.reading(id) {
            Some(Reading::Measured { value, unit, .. }) if unit == "w" => {
                match narrow_watts(*value) {
                    NarrowedWatts::Finite(watts) => total += watts,
                    NarrowedWatts::NonFinite | NarrowedWatts::Overflow => return None,
                }
            }
            Some(Reading::Measured { .. })
            | Some(Reading::NodeNoValue)
            | Some(Reading::UnknownState)
            | None => return None,
        }
    }
    // One channel cannot overflow a finite `f32` sum today, but the rule belongs to the
    // sum and not to the current channel count.
    total.is_finite().then_some(total)
}

fn heat_channels(
    sample: &Sample,
    names: &HashMap<String, String>,
    devices: &HashMap<String, String>,
) -> Vec<HeatChannel> {
    sample
        .channels
        .iter()
        .filter_map(|channel| {
            let (role, identity) = channel.id.strip_prefix("heat/")?.split_once('/')?;
            if identity.is_empty() {
                return None;
            }
            let unit = match role {
                "cpu_power" | "gpu_power" => "w",
                "cpu_temperature" | "gpu_temperature" => "c",
                _ => return None,
            };
            let (value, validity) = match &channel.reading {
                Reading::Measured {
                    value,
                    unit: reported,
                    ..
                } if reported == unit
                    && (*value as f32).is_finite()
                    && (unit != "w" || *value >= 0.0) =>
                {
                    (Some(*value as f32), "measured")
                }
                Reading::NodeNoValue => (None, "missing"),
                _ => (None, "invalid"),
            };
            Some(HeatChannel {
                id: channel.id.clone(),
                display_name: names.get(&channel.id).cloned(),
                value,
                unit,
                validity,
                physical_device_id: devices.get(&channel.id).cloned(),
            })
        })
        .collect()
}

/// The three outcomes of narrowing one wire reading to the payload's `f32`.
///
/// The two refusal arms are kept apart because they are different facts about the peer —
/// it sent `NaN`/an infinity, or it sent a finite number the payload type cannot hold —
/// and because the whole-sum `total.is_finite()` guard would otherwise mask both inside
/// [`sample_power_w`]. Keeping them distinct makes each check observable on its own: with
/// the `f64` check deleted, `NaN`/infinity become [`NarrowedWatts::Overflow`]; with the
/// `f32` narrowing check deleted, `f64::MAX` becomes [`NarrowedWatts::Finite(inf)`].
#[derive(Debug, Clone, Copy, PartialEq)]
enum NarrowedWatts {
    Finite(f32),
    NonFinite,
    Overflow,
}

/// One `measured` number as the payload can hold it, or the reason it cannot.
///
/// Neither refusal is ever folded into `0`: `sample_power_w` turns both into an absent sum.
fn narrow_watts(value: f64) -> NarrowedWatts {
    if !value.is_finite() {
        return NarrowedWatts::NonFinite;
    }
    let narrowed = value as f32;
    if !narrowed.is_finite() {
        return NarrowedWatts::Overflow;
    }
    NarrowedWatts::Finite(narrowed)
}

/// What a decoded message means on the availability plane. `None` means "this message
/// states nothing about availability". `pub(crate)` so the debug fixture's synthetic
/// probe runs the **same** arm instead of a second copy of the live/transport decision.
pub(crate) fn claim_of(message: &Message) -> Option<SourceClaim> {
    match message {
        Message::Frame(frame) => match frame {
            Frame::Sample(sample) => Some(if sample.status == PeerStatus::Live {
                SourceClaim::Live {
                    total_power_w: sample_power_w(sample),
                }
            } else {
                // The peer's own non-live sample: both its status word and its detail
                // word are adopted. Collapsing this arm into `Reached` hid
                // `never_tried`, `ring0_channel_missing`, `hardware_absent` and the rest
                // behind a single word (传输故障 then, "no reading yet" now). The word
                // sets are closed and the codec refuses an out-of-list spelling before
                // this boundary, so there is no unrecognised word to fold or to park in
                // a free-text slot.
                SourceClaim::PeerSample {
                    status: sample.status,
                    detail: sample.detail,
                }
            }),
            // A handshake that asserts no driver word is a connection, not a verdict:
            // [`SourceState::publish`] answers `never_tried` for it, with the age it
            // stamps being the witness that this session did ask.
            Frame::Hello(hello) => Some(peer_driver_claim(hello).unwrap_or(SourceClaim::Reached)),
            // A clean close carries no reading either; it borrows neither `peer_died`
            // nor a failure word.
            Frame::Bye(_) => Some(SourceClaim::Reached),
            // A peer `error` frame is the peer's judgement about itself; this seat puts
            // no payload word in on its behalf, and a `diag` frame's text is a one-shot
            // event, not a tick field.
            Frame::Error(_) | Frame::Diag(_) => None,
        },
        Message::UnknownGeneration { hello } => Some(SourceClaim::UnknownGeneration {
            proto_gen: hello.proto_gen,
        }),
        other => other.local_fault().map(SourceClaim::Local),
    }
}

/// One client handle owns the handshake and all samples until EOF, a framing
/// failure, or a stall. Bounded peeks keep a silent writer from blocking the pump.
struct PipeSession {
    file: File,
    heat_names: HashMap<String, String>,
    heat_devices: HashMap<String, String>,
    handshaken: bool,
    last_frame: Instant,
    no_reading_reported: bool,
    /// Bytes of the current line that have arrived but not yet ended in `\n`.
    pending: Vec<u8>,
}

/// The three kernel32 calls this module needs on top of `std`: open with an individual
/// access mask, ask how many bytes are buffered, and read the number the failing call
/// carried. `bypass-pipe` declares the same open/error pair for the same measured reason
/// (std's generic file open asks for rights the sidecar's DACL refuses with win32 5),
/// but it keeps the handle inside its reader thread; this round owns the handle instead.
const INVALID_HANDLE: *mut c_void = -1_isize as *mut c_void;
const OPEN_EXISTING: u32 = 3;
// Read frames and inspect the server of the connected instance. No write or create-instance rights.
const SOURCE_ACCESS: u32 = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;

unsafe extern "system" {
    #[link_name = "CreateFileW"]
    fn create_file_w(
        name: *const u16,
        desired_access: u32,
        share_mode: u32,
        security_attributes: *mut c_void,
        creation_disposition: u32,
        flags_and_attributes: u32,
        template_file: *mut c_void,
    ) -> *mut c_void;
    #[link_name = "GetLastError"]
    fn get_last_error() -> u32;
    #[link_name = "PeekNamedPipe"]
    fn peek_named_pipe(
        handle: *mut c_void,
        buffer: *mut c_void,
        buffer_size: u32,
        bytes_read: *mut u32,
        total_bytes_available: *mut u32,
        bytes_left_this_message: *mut u32,
    ) -> i32;
}

/// What one bounded read can report. `Unclaimed` is the framing-refusal arm: a line that
/// is not UTF-8 has no `Message` spelling this crate can build (`Refusal::new` is
/// crate-private to `bypass-pipe`), and every refusal publishes the same nothing.
#[derive(Debug)]
enum RoundEvent {
    Message(Message),
    Silent,
    Unclaimed,
}

/// How often a bounded read re-asks the kernel while the round still has time left. Two
/// milliseconds: the sidecar writes the sample as soon as `ReadOnce` returns, and a busy
/// poll would only wake the scheduler.
const PEEK_PAUSE: Duration = Duration::from_millis(2);

impl PipeSession {
    fn new(file: File) -> Self {
        PipeSession {
            file,
            heat_names: HashMap::new(),
            heat_devices: HashMap::new(),
            handshaken: false,
            last_frame: Instant::now(),
            no_reading_reported: false,
            pending: Vec::new(),
        }
    }

    /// One message, or `Silent` when the deadline passes with no complete line. EOF and
    /// read errors come back as the `Message` arms that already carry their own words —
    /// `Ended` is `peer_died`, and `IoFault` is classified by `winerror`.
    ///
    /// The clock is consulted only when the kernel has nothing buffered. Checking it
    /// before the peek made a line that was already readable at the deadline (the buffer
    /// is written before this thread gets scheduled) look like silence; a complete line
    /// already in the pipe is read and returned even if the deadline has just passed.
    fn read_event(&mut self, deadline: Instant) -> RoundEvent {
        loop {
            if let Some(event) = self.take_line() {
                return event;
            }
            let now = Instant::now();
            match bytes_available(&self.file) {
                Ok(0) => {
                    if now >= deadline {
                        return RoundEvent::Silent;
                    }
                    std::thread::sleep(PEEK_PAUSE.min(deadline.saturating_duration_since(now)));
                }
                Ok(available) => {
                    let mut buffer = vec![0u8; (available.min(4096)) as usize];
                    match self.file.read(&mut buffer) {
                        Ok(0) => return RoundEvent::Message(Message::Ended),
                        Ok(read) => self.pending.extend_from_slice(&buffer[..read]),
                        Err(error) => {
                            let code = error
                                .raw_os_error()
                                .and_then(|number| u32::try_from(number).ok());
                            return RoundEvent::Message(Message::IoFault { code });
                        }
                    }
                }
                Err(code) => return RoundEvent::Message(Message::IoFault { code: Some(code) }),
            }
        }
    }

    /// The first complete line in the buffer, framed the way the pipe crate frames one:
    /// the LF is stripped, an over-long line is `Overlong`, an embedded CR is
    /// `ControlByteInLine`, and a non-UTF-8 body is the `Unclaimed` arm.
    fn take_line(&mut self) -> Option<RoundEvent> {
        take_line_from(&mut self.pending)
    }
}

/// Frame one buffered line. `None` while no LF has arrived yet (or while the buffer is
/// merely over the cap but the cap byte itself may still turn out to be an LF).
///
/// The limit is on the **body**, the same rule `codec::decode_line` applies: a body of
/// exactly [`MAX_LINE_BYTES`] is legal, and only a longer one is `Overlong`. Comparing the
/// raw read length (body + LF) against the cap refused the one legal boundary case — the
/// M2 cross-audit's LF off-by-one.
fn take_line_from(pending: &mut Vec<u8>) -> Option<RoundEvent> {
    if pending.len() > MAX_LINE_BYTES && !pending.contains(&b'\n') {
        return Some(RoundEvent::Message(Message::Overlong {
            bytes: pending.len(),
        }));
    }
    let end = pending.iter().position(|byte| *byte == b'\n')?;
    let raw: Vec<u8> = pending.drain(..=end).collect();
    let body = &raw[..raw.len() - 1];
    if body.len() > MAX_LINE_BYTES {
        return Some(RoundEvent::Message(Message::Overlong { bytes: raw.len() }));
    }
    if body.iter().any(|byte| *byte == b'\r' || *byte == b'\n') {
        return Some(RoundEvent::Message(Message::ControlByteInLine {
            bytes: raw.len(),
        }));
    }
    let Ok(text) = std::str::from_utf8(body) else {
        return Some(RoundEvent::Unclaimed);
    };
    Some(match codec::decode_line(text) {
        // Two rows for one channel id: the frame does not say which row is the
        // channel's, so it is refused here (the same `duplicate_key` code the codec
        // uses for a repeated object key) and publishes nothing.
        Decoded::Frame(Frame::Sample(sample)) if sample.duplicate_channel_id().is_some() => {
            RoundEvent::Message(Message::Refused(codec::Refusal {
                code: CODE_DUPLICATE_KEY,
                class: "duplicate_key",
                field: format!(
                    "channels.{}",
                    sample
                        .duplicate_channel_id()
                        .expect("the guard above found one"),
                ),
            }))
        }
        Decoded::Frame(frame) => RoundEvent::Message(Message::Frame(frame)),
        Decoded::Refused(refusal) => RoundEvent::Message(Message::Refused(refusal)),
        Decoded::UnknownGeneration { hello } => {
            RoundEvent::Message(Message::UnknownGeneration { hello })
        }
    })
}

/// How many bytes the kernel already has for this handle. `PeekNamedPipe` is the only
/// way to ask; `ReadFile` itself would park until the peer writes.
fn bytes_available(file: &File) -> Result<u32, u32> {
    let mut available = 0u32;
    let asked = unsafe {
        peek_named_pipe(
            file.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut available,
            std::ptr::null_mut(),
        )
    };
    if asked == 0 {
        // A disconnected instance answers 109 or 233 here; `winerror` already has the
        // words for both, so the number travels instead of a local guess.
        return Err(unsafe { get_last_error() });
    }
    Ok(available)
}

/// What one connect attempt ended as. The four arms are `bypass_pipe::pipe::ConnectAttempt`'s,
/// restated because `Pipe::connect` does not hand back the handle this round has to own
/// and close; the words they map to still come from `winerror` (`classify`,
/// `classify_budget_exhausted`), so there is one judge, not two.
#[derive(Debug)]
enum OpenAttempt {
    Connected(File),
    Fault(PipeFault),
    Unclassed { code: u32, attempts: u32 },
    BudgetExhausted { last_code: u32, attempts: u32 },
}

impl OpenAttempt {
    fn fault(&self) -> Option<PipeFault> {
        match self {
            OpenAttempt::Fault(fault) => Some(*fault),
            OpenAttempt::BudgetExhausted { last_code, .. } => {
                winerror::classify(*last_code, CallSite::ClientOpen)
            }
            OpenAttempt::Unclassed { code, .. } if *code != 0 => {
                winerror::classify(*code, CallSite::ClientOpen)
            }
            _ => None,
        }
    }

    fn detail_word(&self) -> Option<&'static str> {
        self.fault().map(|fault| fault.detail_word())
    }
}

/// `CreateFileW` with the individual access mask the peer's DACL grants. std's open is
/// not usable here: its generic read expands into bits the sidecar refuses (measured as
/// win32 5), which is why `bypass-pipe` declares this call too.
fn open_pipe_once(path: &str) -> Result<File, u32> {
    let mut wide: Vec<u16> = path.encode_utf16().collect();
    wide.push(0);
    let handle = unsafe {
        create_file_w(
            wide.as_ptr(),
            SOURCE_ACCESS,
            0,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE {
        return Err(unsafe { get_last_error() });
    }
    // SAFETY: `handle` is a fresh, valid kernel handle (the invalid case returned above),
    // it is not duplicated anywhere else, and so exactly one `File` closes it.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// `Pipe::connect`'s retry shape, over [`open_pipe_once`]: retry only the two transient
/// codes, stop at once on a real refusal, and let the budget (not the last code) decide
/// whether an absent instance is "not there yet" or "did not answer in time".
fn connect_pipe(name: &str, budget: Duration, pause: Duration) -> OpenAttempt {
    let Some(path) = pipe_path(name) else {
        return OpenAttempt::Unclassed {
            code: 0,
            attempts: 0,
        };
    };
    let started = Instant::now();
    let mut attempts = 0u32;
    loop {
        attempts += 1;
        match open_pipe_once(&path) {
            Ok(file) => return OpenAttempt::Connected(file),
            Err(code) => {
                let transient =
                    code == winerror::ERROR_FILE_NOT_FOUND || code == winerror::ERROR_PIPE_BUSY;
                if !transient {
                    return match winerror::classify(code, CallSite::ClientOpen) {
                        Some(fault) => OpenAttempt::Fault(fault),
                        None => OpenAttempt::Unclassed { code, attempts },
                    };
                }
                if started.elapsed() >= budget {
                    return OpenAttempt::BudgetExhausted {
                        last_code: code,
                        attempts,
                    };
                }
                std::thread::sleep(pause);
            }
        }
    }
}

/// The one production probe: a named pipe, this peer's protocol, and the budgets the
/// pipe crate already carries.
pub struct PipeSourceProbe {
    name: String,
    probe_budget: Duration,
    recv_budget: Duration,
    session: Option<PipeSession>,
    trust: PeerTrust,
    server: Option<ServerProcess>,
    last_update_seq: i64,
}

impl PipeSourceProbe {
    /// The sidecar's own default name, so a zero-sidecar machine reaches the *real*
    /// answer of this protocol — win32 code 2 — instead of an untested hypothesis.
    /// `BYPASS_PIPE_NAME` overrides it.
    pub const DEFAULT_PIPE_NAME: &'static str = "hwcc-bypass-src-1";

    pub fn from_environment() -> Self {
        PipeSourceProbe::new(Self::configured_pipe_name())
    }

    pub(crate) fn configured_pipe_name() -> String {
        std::env::var("BYPASS_PIPE_NAME").unwrap_or_else(|_| Self::DEFAULT_PIPE_NAME.to_string())
    }

    pub fn new(name: String) -> Self {
        PipeSourceProbe {
            name,
            probe_budget: PROBE_BUDGET,
            recv_budget: RECV_BUDGET,
            session: None,
            trust: PeerTrust::from_environment(),
            server: None,
            last_update_seq: 0,
        }
    }

    /// The name this probe will ask for, resolved once so the boot log can state what
    /// it is about to go looking for.
    pub fn pipe_name(&self) -> &str {
        &self.name
    }

    /// The same probe with explicit budgets. Test-only: production uses the crate's
    /// constants, and a shorter budget in a test is about runtime, not about a second
    /// opinion on timing.
    #[cfg(test)]
    fn with_budgets(name: &str, probe_budget: Duration, recv_budget: Duration) -> Self {
        PipeSourceProbe {
            name: name.to_string(),
            probe_budget,
            recv_budget,
            trust: PeerTrust::ThisTestProcess,
            session: None,
            server: None,
            last_update_seq: 0,
        }
    }

    /// Open and authenticate a new client connection. `Err(outcome)` when the kernel answered
    /// something other than "connected".
    fn open_session(&mut self) -> Result<(), FetchOutcome> {
        let path_mask = SOURCE_ACCESS;
        match connect_pipe(&self.name, self.probe_budget, RETRY_PAUSE) {
            OpenAttempt::Connected(file) => {
                let server = self.trust.verify(&file).map_err(|_| {
                    let refusal =
                        winerror::classify(winerror::ERROR_ACCESS_DENIED, CallSite::ClientOpen)
                            .expect("access denied has a transport word");
                    FetchOutcome::claim(SourceClaim::Local(refusal))
                })?;
                if self.server.as_ref().map(|previous| previous.id) != Some(server.id) {
                    self.last_update_seq = 0;
                }
                self.server = Some(server);
                self.session = Some(PipeSession::new(file));
                Ok(())
            }
            other => {
                // A budget expiry is judged as a budget, not as its last code: the
                // distinction (whose budget, which last code, how many attempts) is a
                // one-shot diagnostic, not a tick field. The override has to happen
                // where the arm is still named.
                let budget_judgement = match &other {
                    OpenAttempt::BudgetExhausted { last_code, .. } => {
                        winerror::classify_budget_exhausted(*last_code)
                    }
                    _ => None,
                };
                let outcome = match budget_judgement.or_else(|| other.fault()) {
                    Some(fault) => FetchOutcome::claim(SourceClaim::Local(fault)),
                    None => {
                        // A code with no row, or a name that never reached the kernel.
                        // `code == 0` is not a win32 answer: the pipe crate reserves it
                        // for "the kernel was never asked", which is `NotAttempted`.
                        if matches!(other, OpenAttempt::Unclassed { code: 0, .. }) {
                            let _ = writeln!(
                                io::stderr(),
                                "bypass-gui source: {} 不是管道名，内核从未被问过 ⇒ 本会话不记为尝试过",
                                self.name
                            );
                            FetchOutcome::claim(SourceClaim::NotAttempted)
                        } else {
                            let _ = writeln!(
                                io::stderr(),
                                "bypass-gui source: uncoded connect outcome detail={:?} on {} (mask 0x{mask:08X})",
                                other.detail_word(),
                                self.name,
                                mask = path_mask,
                            );
                            FetchOutcome::claim(SourceClaim::Unclaimed)
                        }
                    }
                };
                Err(outcome)
            }
        }
    }
}

impl SourceProbe for PipeSourceProbe {
    fn streaming(&self) -> bool {
        self.session.is_some()
    }

    fn fetch(&mut self) -> FetchOutcome {
        if self.session.is_none() {
            if let Err(outcome) = self.open_session() {
                return outcome;
            }
        }
        let mut session = self
            .session
            .take()
            .expect("open_session installed the verified handle");
        let max_idle = Duration::from_millis(FEED_INPUT_MAX_AGE_MS);
        // After a suspended pump, discard buffered lines whose arrival times are unknown.
        if session.last_frame.elapsed() > max_idle {
            return FetchOutcome::claim(SourceClaim::Silent);
        }
        let mut hello = None;
        let mut heat = None;
        let mut deadline = Instant::now() + self.recv_budget;
        let (claim, keep) = loop {
            let event = session.read_event(deadline);
            if session.last_frame.elapsed() > max_idle {
                break (SourceClaim::Silent, false);
            }
            match event {
                RoundEvent::Message(Message::Frame(Frame::Hello(announced)))
                    if !session.handshaken =>
                {
                    session.handshaken = true;
                    session.last_frame = Instant::now();
                    hello = Some(announced);
                    deadline = Instant::now() + self.recv_budget;
                }
                RoundEvent::Message(Message::Frame(Frame::Sample(sample)))
                    if session.handshaken =>
                {
                    session.last_frame = Instant::now();
                    if sample.update_seq == 0 && sample.status == PeerStatus::NeverTried {
                        if session.no_reading_reported {
                            break (SourceClaim::Silent, true);
                        }
                        session.no_reading_reported = true;
                    } else {
                        if sample.update_seq <= self.last_update_seq {
                            break (SourceClaim::Silent, true);
                        }
                        self.last_update_seq = sample.update_seq;
                        session.no_reading_reported = false;
                    }
                    let message = Message::Frame(Frame::Sample(sample));
                    if let Message::Frame(Frame::Sample(sample)) = &message {
                        if sample.status == PeerStatus::Live {
                            heat = Some(heat_channels(
                                sample,
                                &session.heat_names,
                                &session.heat_devices,
                            ));
                        }
                    }
                    break (
                        claim_of(&message).expect("a decoded sample has a claim"),
                        true,
                    );
                }
                RoundEvent::Message(Message::Frame(Frame::Diag(diag))) if session.handshaken => {
                    if diag.diag_id == "heat_devices"
                        && diag.code == 0
                        && diag.code_space == bypass_pipe::frames::CodeSpace::Protocol
                    {
                        session.heat_devices = serde_json::from_str(&diag.text).unwrap_or_default();
                        continue;
                    }
                    if diag.diag_id == "heat_names"
                        && diag.code == 0
                        && diag.code_space == bypass_pipe::frames::CodeSpace::Protocol
                    {
                        session.heat_names = serde_json::from_str(&diag.text).unwrap_or_default();
                        // The sample immediately follows. A catalogue never refreshes the read deadline.
                        continue;
                    }
                    break (SourceClaim::Silent, true);
                }
                RoundEvent::Message(Message::UnknownGeneration { hello: announced }) => {
                    let proto_gen = announced.proto_gen;
                    hello = Some(announced);
                    break (SourceClaim::UnknownGeneration { proto_gen }, false);
                }
                RoundEvent::Message(
                    message @ (Message::Ended
                    | Message::IoFault { .. }
                    | Message::Frame(Frame::Bye(_))),
                ) => {
                    break (claim_of(&message).unwrap_or(SourceClaim::Unclaimed), false);
                }
                RoundEvent::Silent => {
                    let claim = hello
                        .as_ref()
                        .map(|h| peer_driver_claim(h).unwrap_or(SourceClaim::Reached))
                        .unwrap_or(SourceClaim::Silent);
                    break (
                        claim,
                        session.handshaken && session.last_frame.elapsed() <= max_idle,
                    );
                }
                _ => break (SourceClaim::Unclaimed, false),
            }
        };
        if keep {
            self.session = Some(session);
        }
        FetchOutcome {
            claim,
            hello,
            heat_channels: heat,
        }
    }
}

/// One round, no thread and no wait: fetch, then publish. Returns the outcome **only**
/// when something was written, so a test can assert "this round said nothing" against
/// the same body the pump thread runs.
#[cfg(test)]
pub fn pump_round(probe: &mut dyn SourceProbe, state: &SourceState) -> Option<FetchOutcome> {
    let (outcome, wrote) = run_round(probe, state);
    if wrote {
        Some(outcome)
    } else {
        None
    }
}

/// `fetch` then `publish`, in the one order every caller needs.
fn run_round(probe: &mut dyn SourceProbe, state: &SourceState) -> (FetchOutcome, bool) {
    let outcome = probe.fetch();
    let wrote = state.publish(&outcome);
    (outcome, wrote)
}

/// The pump's idle interval for a round that had nothing to say **and could still have
/// something**: a published word, or a `Silent` beat on a live session. It is
/// `bypass-pipe`'s own `RETRY_PAUSE` (50 ms), which is also the panel's re-read period,
/// so a poll faster than that cannot reach an operator and would only burn the core.
const PUMP_QUIET_WAIT: Duration = RETRY_PAUSE;

/// Polling cadence for disconnected probes and fixtures. A connected stream reads
/// back-to-back so a faster sidecar cannot build a queue of old readings.
pub(crate) const PUMP_QUIET_ROUND_MS: u64 =
    (RECV_BUDGET.as_millis() + PUMP_QUIET_WAIT.as_millis()) as u64;

/// Tripwire for the pair that decides whether the feed can be fed at all:
/// `FEED_INPUT_MAX_AGE_MS >= 4 * PUMP_QUIET_ROUND_MS`, read straight off the two pacing
/// numbers rather than off a literal 450. A freshness bound below four rounds would age
/// the feed out on a link that answered every single round.
const _: () = assert!(
    FEED_INPUT_MAX_AGE_MS >= 4 * PUMP_QUIET_ROUND_MS,
    "the feed freshness bound fell under four healthy pump rounds: an aged-out gate on a link that \
     answers every round is a starved feed, not a safety margin"
);

/// The pump's idle interval for a round that published nothing for a **session-level**
/// reason (`SourceClaim::Unclaimed`): ten times the quiet interval — the host's own
/// heartbeat beat ([`crate::dto::HEARTBEAT_EXPECTED_MS`], 500 ms) rather than a new
/// number — because a peer that comes back is a real transition worth noticing, while
/// retrying at 50 ms is how the round before this fix spun a core at 100 %.
const PUMP_BACKOFF_WAIT: Duration = Duration::from_millis(crate::dto::HEARTBEAT_EXPECTED_MS);

/// What a round tells the pump about its own next wait. A value rather than a `sleep`
/// inside the loop, so the bounded wait is a function a test can call without a clock,
/// a pipe or a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PumpPace {
    /// Fetch again after this much parked time. Never zero.
    Wait(Duration),
    /// Leave the loop: no later round of **this session** can produce a different
    /// outcome.
    Retire,
}

/// The pacing rule. `NotAttempted` is the retire case: that arm is produced only by a
/// connect answering `Unclassed { code: 0 }`, which the pipe crate reserves for "the
/// kernel was never asked", and the probe's name is chosen once and never rewritten.
/// `Unclaimed` is the other nothing-published class and it is *not* merged with it: an
/// arm that stopped because the reader ended may yet see a restarted peer.
pub fn pace_of(outcome: &FetchOutcome) -> PumpPace {
    match outcome.claim {
        SourceClaim::NotAttempted => PumpPace::Retire,
        SourceClaim::Unclaimed => PumpPace::Wait(PUMP_BACKOFF_WAIT),
        _ => PumpPace::Wait(PUMP_QUIET_WAIT),
    }
}

/// One round of the pump plus the wait it earned: fetch, publish, and print the pair
/// **only** when the round wrote a new one.
///
/// Retry attempts and synthetic probes use the fixed cadence; the verified live
/// stream waits for data inside its bounded reader.
fn pump_step(
    state: &SourceState,
    probe: &mut dyn SourceProbe,
    last: &mut (SourceStatus, Option<SourceDetail>),
) -> PumpPace {
    let started = Instant::now();
    let (outcome, wrote) = run_round(probe, state);
    if wrote {
        let spoken = state.spoken_words();
        if spoken != *last {
            *last = spoken;
            let (status, detail) = spoken;
            // One-shot diagnostic: a broken stderr must not take the pump down. The
            // value of this line is the words; the write result is not a fact any
            // caller can act on.
            let _ = writeln!(
                io::stderr(),
                "bypass-gui source: status={} detail={}{}",
                status.as_str_display(),
                detail.map(SourceDetail::as_str_display).unwrap_or("--"),
                note_for(&outcome),
            );
        }
    }
    if probe.streaming() {
        return PumpPace::Wait(Duration::from_millis(1));
    }
    match pace_of(&outcome) {
        PumpPace::Wait(minimum) => {
            let hold = Duration::from_millis(PUMP_QUIET_ROUND_MS).saturating_sub(started.elapsed());
            PumpPace::Wait(minimum.max(hold))
        }
        PumpPace::Retire => PumpPace::Retire,
    }
}

/// The pump's loop, with the parking handed to `park`: `spawn_pump` passes
/// `std::thread::sleep`, a test passes a recorder, and both run the identical round
/// body. It returns **only** on [`PumpPace::Retire`] — every other round parks first,
/// which is what makes an unbounded spin unreachable instead of merely unlikely.
fn run_pump(
    state: &SourceState,
    probe: &mut dyn SourceProbe,
    park: &mut dyn FnMut(Duration),
) -> PumpPace {
    let mut last = state.spoken_words();
    loop {
        match pump_step(state, probe, &mut last) {
            PumpPace::Wait(wait) => park(wait),
            PumpPace::Retire => return PumpPace::Retire,
        }
    }
}

/// The one-shot sentence beside a published word: which peer asserted a driver word, on
/// what basis, and with its `self_report` marker still visible; which peer announced a
/// driver **version**, on what basis; or which generation this client could not read.
///
/// A controlled short word is the payload's rule; verbatim provenance goes to this
/// one-shot diagnostic slot, which is why `basis` / `reported_by` / `self_report` are
/// read by production code at all.
fn note_for(outcome: &FetchOutcome) -> String {
    let word_note = match &outcome.claim {
        SourceClaim::PeerSelfReported { word, basis, reported_by, self_report } => format!(
            " · 对端自报 word={} basis={basis} reported_by={reported_by} self_report={self_report}（本机无法独立验证，裁定 ⑫）",
            word.status().as_str_display(),
        ),
        SourceClaim::UnknownGeneration { proto_gen } => {
            format!(" · 协议代际 {proto_gen} 本客户端读不懂，后续行不再解析")
        }
        SourceClaim::Local(fault) => format!(
            " · 本机观测 code={} site={}（原码只走这一格，不进 tick）",
            fault.code,
            fault.site.as_str()
        ),
        other => format!(" · {other:?}"),
    };
    match outcome.hello.as_ref().and_then(driver_version_claim) {
        Some(reported) => format!(
            "{word_note} · 对端自报 driver_version={} basis={} reported_by={} self_report={}（同样是裁定 ⑫ 的自报面，本机给不出第二个读数来验它）",
            reported.version, reported.basis, reported.reported_by, reported.self_report
        ),
        None => word_note,
    }
}

/// The fetch jump, off the engine lock and on its own thread. Started once by
/// [`start_pipe_pump`] (serial engine) or by the debug fixture's synthetic probe; no test
/// calls this, which is why every deterministic test here drives [`pump_round`] or
/// [`run_pump`] instead — the latter takes the parking as an argument precisely so the
/// loop can be run on a test thread without a clock.
pub fn spawn_pump(
    state: Arc<SourceState>,
    probe: Box<dyn SourceProbe>,
) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("bypass-source-pump".to_string())
        .spawn(move || {
            let mut probe = probe;
            let ended = run_pump(&state, probe.as_mut(), &mut |wait| std::thread::sleep(wait));
            debug_assert_eq!(ended, PumpPace::Retire, "run_pump returns only on the retire pace");
            let _ = writeln!(
                io::stderr(),
                "bypass-gui source: 取数线程退出 — 本会话的管道名不成立（BYPASS_PIPE_NAME 未给出一个名字），status 停在 {}，不再重试",
                state.spoken_words().0.as_str_display(),
            );
        })
        .map_err(|error| {
            // The OS refused the thread. Without a fetch jump the panel keeps saying
            // `never_tried`, which is the honest word for "this session never asked".
            let _ = writeln!(
                io::stderr(),
                "bypass-gui source: pump thread refused by the OS, raw={:?} — the source cell stays never_tried",
                error.raw_os_error()
            );
            error
        })
        .ok()
}

/// The serial engine's one production caller: start the named-pipe client against the
/// sidecar's default name (or `BYPASS_PIPE_NAME`). **D1**: this starts a fetch thread,
/// never the sidecar process — no `Command`, no child handle, no wait, no termination.
/// **D10**: there is no exit code to read or render, now or in this module's future.
/// Returns whether the thread was accepted by the OS; `false` leaves the cell honestly
/// at `never_tried`.
pub fn start_pipe_pump(state: Arc<SourceState>) -> bool {
    let probe = PipeSourceProbe::from_environment();
    // Boot diagnostic, not a tick field: an absent console (or a broken pipe) must not
    // turn the source thread's start-up into a panic, so the Err is deliberately ignored.
    let _ = writeln!(
        io::stderr(),
        "bypass-gui source: 侧车取数客户端 \\\\.\\pipe\\{}，验证服务端后持续读取样本，故障重试周期 {} ms",
        probe.pipe_name(),
        PUMP_QUIET_ROUND_MS,
    );
    spawn_pump(state, Box::new(probe)).is_some()
}

/// The spellings this module's log line needs, transcribed from the closed sets one
/// level up. They are a second table on purpose: `words_are_the_same_words_on_both_sides`
/// compares them against [`SourceStatus::as_str`] / [`SourceDetail::as_str`] and against
/// the peer crate's tables, so a respelling on one side fails a gate.
const fn status_word(status: SourceStatus) -> &'static str {
    match status {
        SourceStatus::Live => "live",
        SourceStatus::Transport => "transport",
        SourceStatus::HardwareAbsent => "hardware_absent",
        SourceStatus::Ring0ChannelMissing => "ring0_channel_missing",
        SourceStatus::DriverMissing => "driver_missing",
        SourceStatus::NotPermitted => "not_permitted",
        SourceStatus::NeverTried => "never_tried",
    }
}

const fn detail_word(detail: SourceDetail) -> &'static str {
    match detail {
        SourceDetail::PeerAbsent => "peer_absent",
        SourceDetail::PeerBusy => "peer_busy",
        SourceDetail::PeerDied => "peer_died",
        SourceDetail::OpenRefused => "open_refused",
        SourceDetail::ElevationRefused => "elevation_refused",
        SourceDetail::PromptDismissed => "prompt_dismissed",
        SourceDetail::Ring0OpenFailed => "ring0_open_failed",
        SourceDetail::ConnectTimedOut => "connect_timed_out",
        SourceDetail::ElevationRequired => "elevation_required",
    }
}

impl SourceStatus {
    pub(crate) const fn as_str_display(self) -> &'static str {
        status_word(self)
    }
}

impl SourceDetail {
    pub(crate) const fn as_str_display(self) -> &'static str {
        detail_word(self)
    }
}

/// Peer-spelled words → payload-spelled words. Total maps over both enums, so a new
/// variant on either side is a compile error here rather than a silent default.
const fn peer_status_word(status: PeerStatus) -> SourceStatus {
    match status {
        PeerStatus::Live => SourceStatus::Live,
        PeerStatus::Transport => SourceStatus::Transport,
        PeerStatus::HardwareAbsent => SourceStatus::HardwareAbsent,
        PeerStatus::Ring0ChannelMissing => SourceStatus::Ring0ChannelMissing,
        PeerStatus::DriverMissing => SourceStatus::DriverMissing,
        PeerStatus::NotPermitted => SourceStatus::NotPermitted,
        PeerStatus::NeverTried => SourceStatus::NeverTried,
    }
}

const fn peer_detail_word(detail: PeerDetail) -> SourceDetail {
    match detail {
        PeerDetail::PeerAbsent => SourceDetail::PeerAbsent,
        PeerDetail::PeerBusy => SourceDetail::PeerBusy,
        PeerDetail::PeerDied => SourceDetail::PeerDied,
        PeerDetail::OpenRefused => SourceDetail::OpenRefused,
        PeerDetail::ElevationRefused => SourceDetail::ElevationRefused,
        PeerDetail::PromptDismissed => SourceDetail::PromptDismissed,
        PeerDetail::Ring0OpenFailed => SourceDetail::Ring0OpenFailed,
        PeerDetail::ConnectTimedOut => SourceDetail::ConnectTimedOut,
        PeerDetail::ElevationRequired => SourceDetail::ElevationRequired,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use bypass_pipe::codec::{self, Decoded};
    use bypass_pipe::frames::{Channel, Frame, PeerError, Reading, Sample};
    use bypass_pipe::pipe::{ConnectAttempt, Message, Pipe};
    use bypass_pipe::winerror::{CallSite, ERROR_FILE_NOT_FOUND};

    use crate::dto::{Engine, TickDto};
    use crate::engine::LinkSource;
    use crate::serial_link::SerialLink;
    use crate::snapshot::lock_now;

    /// The `hello` line P3-S-4b measured on this machine once the sidecar was built
    /// against 0.9.6 (quoted byte for byte). `driver_installed` is a self-report that
    /// answers `true`, `driver_loaded` is still `no_producer`, and the line carries the
    /// third library-plane cell — `driver_version`.
    const MEASURED_096_HELLO: &str = r#"{"msg":"hello","proto_gen":1,"lib_version":"0.9.6.0","lib_version_basis":"loaded_assembly_file_version","driver_installed":{"state":"self_reported","value":true,"basis":"registry","reported_by":"PawnIo.IsInstalled","self_report":true},"driver_loaded":{"state":"no_producer","basis":"process_handle","reported_by":"PawnIo.IsLoaded","self_report":true},"identity":"unverified","transport_connected":true,"driver_version":{"state":"self_reported","value":"2.1.0.0","basis":"installed_driver_image","reported_by":"PawnIo.Version","self_report":true}}"#;

    /// The same measured line with only the `driver_version` cell put back to
    /// `no_producer`: the shape a build that does not export the member writes.
    const NO_PRODUCER_DRIVER_VERSION_HELLO: &str = r#"{"msg":"hello","proto_gen":1,"lib_version":"0.9.6.0","lib_version_basis":"loaded_assembly_file_version","driver_installed":{"state":"self_reported","value":true,"basis":"registry","reported_by":"PawnIo.IsInstalled","self_report":true},"driver_loaded":{"state":"no_producer","basis":"process_handle","reported_by":"PawnIo.IsLoaded","self_report":true},"identity":"unverified","transport_connected":true,"driver_version":{"state":"no_producer","basis":"installed_driver_image","reported_by":"PawnIo.Version","self_report":true}}"#;

    /// The `hello` line P3-S-1 measured on this machine: the 0.9.4-era peer, both
    /// driver cells `no_producer`, no `driver_version` key at all.
    const MEASURED_HELLO: &str = r#"{"msg":"hello","proto_gen":1,"lib_version":"0.9.4.0","lib_version_basis":"loaded_assembly_file_version","driver_installed":{"state":"no_producer","basis":"registry","reported_by":"PawnIo.IsInstalled","self_report":true},"driver_loaded":{"state":"no_producer","basis":"process_handle","reported_by":"PawnIo.IsLoaded","self_report":true},"identity":"unverified","transport_connected":true}"#;

    /// The same peer, two rounds further along, when the library does export the two
    /// facts and both answer `false`.
    const SELF_REPORTED_MISSING_HELLO: &str = r#"{"msg":"hello","proto_gen":1,"lib_version":"0.9.6.0","lib_version_basis":"loaded_assembly_file_version","driver_installed":{"state":"self_reported","value":false,"basis":"registry","reported_by":"PawnIo.IsInstalled","self_report":true},"driver_loaded":{"state":"self_reported","value":false,"basis":"process_handle","reported_by":"PawnIo.IsLoaded","self_report":true},"identity":"unverified","transport_connected":true}"#;

    fn hello_of(line: &str) -> Hello {
        match codec::decode_line(line) {
            Decoded::Frame(Frame::Hello(hello)) => hello,
            other => panic!("fixture line refused: {other:?}"),
        }
    }

    fn sample(status: PeerStatus, channels: Vec<Channel>, absent: Vec<&str>) -> Message {
        sample_with_detail(status, None, channels, absent)
    }

    fn sample_with_detail(
        status: PeerStatus,
        detail: Option<PeerDetail>,
        channels: Vec<Channel>,
        absent: Vec<&str>,
    ) -> Message {
        Message::Frame(Frame::Sample(Sample {
            seq: 1,
            update_seq: 1,
            tick_ms: None,
            planned_tick_ms: 1000,
            status,
            detail,
            channels,
            absent: absent.into_iter().map(String::from).collect(),
        }))
    }

    fn measured(id: &str, value: f64) -> Channel {
        Channel {
            id: id.to_string(),
            reading: Reading::Measured {
                value,
                unit: "W".to_string(),
                from_update_seq: 1,
            },
        }
    }

    /// 0 as a true value, and the two silent shapes beside it, in one frame.
    fn live_sample_with_zero_and_silence() -> Message {
        sample(
            PeerStatus::Live,
            vec![
                measured("/intelcpu/0/power/2", 0.0),
                Channel {
                    id: "silent".into(),
                    reading: Reading::NodeNoValue,
                },
            ],
            vec!["/gpu-nvidia/0/temperature/1"],
        )
    }

    /// A struct wrapper, not `serde_json::json!`: the macro routes the DTO through
    /// `to_value`, whose map sorts keys, and these cases pin declaration order.
    #[derive(serde::Serialize)]
    struct SourcePayload<'a> {
        source: &'a SourceDto,
    }

    /// The payload's `source` object as serde renders it, wrapped in the object name the
    /// append-only tick gives it in M2. M1's `TickDto` has no `source` key, so this is
    /// the exact projection surface the debug station's `tick_json` produced for these
    /// assertions: every `contains` check and the object/key parser below see the same
    /// bytes the tick will carry once M2 appends the slot.
    fn source_payload_json(dto: &SourceDto) -> String {
        serde_json::to_string(&SourcePayload { source: dto })
            .expect("the source object always renders")
    }

    /// The key names of the payload's `source` object, read off real serde output.
    fn source_keys_of(json: &str) -> Vec<&str> {
        let object = source_object_of(json);
        let body = &object["\"source\":{".len()..object.len() - 1];
        let bytes = body.as_bytes();
        let mut keys = Vec::new();
        let mut depth = 0usize;
        let mut index = 0usize;
        while index < bytes.len() {
            match bytes[index] {
                b'{' => depth += 1,
                b'}' => depth = depth.saturating_sub(1),
                b'"' => {
                    let close =
                        index + 1 + body[index + 1..].find('"').expect("a terminated string");
                    if depth == 0 && body.as_bytes().get(close + 1) == Some(&b':') {
                        keys.push(&body[index + 1..close]);
                    }
                    index = close + 1;
                }
                _ => {}
            }
            index += 1;
        }
        keys
    }

    /// The `source` object exactly as serde wrote it, braces included.
    fn source_object_of(json: &str) -> &str {
        let start = json
            .find("\"source\":{")
            .expect("the source object always renders");
        let rest = &json[start..];
        let end = rest.find('}').expect("the source object is a flat object");
        &rest[..end + 1]
    }

    #[test]
    fn a_never_attempted_holder_projects_the_one_honest_word_and_six_nulls() {
        let state = SourceState::new();
        let dto = state.snapshot_dto();
        assert_eq!(
            dto.status,
            SourceStatus::NeverTried,
            "no round has run, so nothing else may be said"
        );
        assert_eq!(
            dto.age_ms, None,
            "never read has no age, which is not the same as age zero"
        );
        assert_eq!(dto.detail, None);
        assert_eq!(dto.proto_generation, None);
        assert_eq!(dto.lib_version, None);
        assert_eq!(dto.driver_version, None);
        assert_eq!(
            dto.power_w, None,
            "a source nobody asked has no watts, which is not zero"
        );
        assert_eq!(
            dto,
            SourceDto::default(),
            "the holder's empty shape is the round-2 shape, byte for byte"
        );
    }

    #[test]
    fn zero_sidecar_a_real_connect_attempt_projects_transport_and_connect_timed_out() {
        // The most important case in this file, and it needs no sidecar: a name nobody
        // created makes the kernel answer 2, so the *production* probe path —
        // `Pipe::connect`, `ConnectAttempt::BudgetExhausted`,
        // `PipeSourceProbe::open_session`, `SourceState::publish` — is exercised against
        // the real OS, not against a fixture.
        let mut probe = PipeSourceProbe::with_budgets(
            "qoder-p3r2b-never-created-zz",
            Duration::from_millis(60),
            Duration::from_millis(20),
        );
        let state = SourceState::new();
        assert!(
            pump_round(&mut probe, &state).is_some(),
            "a real refusal is a publishable claim"
        );
        let dto = state.snapshot_dto();
        assert_eq!(
            dto.status,
            SourceStatus::Transport,
            "对端未起 must not read as never_tried"
        );
        assert_eq!(
            dto.detail,
            Some(SourceDetail::ConnectTimedOut),
            "the budget ran out; that is the ruled word"
        );
        assert_eq!(
            dto.age_ms, None,
            "nothing was ever read, so there is no age to fold a zero into"
        );
        assert_eq!(dto.proto_generation, None, "no handshake, so no triple");
        assert_eq!(dto.lib_version, None);
        // And it must survive the projection into the payload edge (M2 appends the
        // `source` object after `note`; the value is the same one the tick will carry).
        let json = source_payload_json(&dto);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            parsed["source"],
            serde_json::to_value(&dto).unwrap(),
            "the projection and the payload edge must be one value"
        );
        assert!(json.contains("\"status\":\"transport\""), "{json}");
        assert!(json.contains("\"detail\":\"connect_timed_out\""), "{json}");
        assert!(
            !json.contains("\"detail\":\"peer_absent\""),
            "the last code no longer speaks for the budget: {json}"
        );
        assert!(
            !json.contains("\"status\":\"never_tried\""),
            "an attempt happened, so the honest word is gone: {json}"
        );
    }

    #[test]
    fn our_own_retry_budget_running_out_projects_connect_timed_out_and_adds_no_payload_key() {
        // A budget expiry and kernel code 121 at a wait are the same operator-facing
        // sentence, so both project `connect_timed_out`. What separates them belongs to
        // the one-shot diagnostic slot, never to a payload key.
        let mut probe = PipeSourceProbe::with_budgets(
            "qoder-p3r2c-never-created-zz",
            Duration::from_millis(60),
            Duration::from_millis(20),
        );
        let state = SourceState::new();
        let outcome =
            pump_round(&mut probe, &state).expect("an expired budget is a publishable claim");
        assert!(
            matches!(outcome.claim, SourceClaim::Local(_)),
            "the budget arm must reach the local plane, got {:?}",
            outcome.claim
        );
        let dto = state.snapshot_dto();
        assert_eq!(
            dto.status,
            SourceStatus::Transport,
            "an expired budget is a transport fact"
        );
        assert_eq!(
            dto.detail,
            Some(SourceDetail::ConnectTimedOut),
            "the ruled word"
        );
        assert_eq!(
            dto.age_ms, None,
            "no read ever happened, so the age stays an absence"
        );
        let json = source_payload_json(&dto);
        assert!(json.contains("\"status\":\"transport\""), "{json}");
        assert!(json.contains("\"detail\":\"connect_timed_out\""), "{json}");
        // The key set, read off the real renderer rather than assumed: seven keys, in
        // declaration order, and no `basis` / `last_code` / `attempts` smuggled in. An
        // unread source has no power, and that is a `null`, never a `0`.
        assert_eq!(
            source_keys_of(&json),
            SOURCE_KEYS.to_vec(),
            "a budget-exhausted tick grew the keys"
        );
        assert_eq!(
            source_object_of(&json),
            r#""source":{"status":"transport","age_ms":null,"detail":"connect_timed_out","proto_generation":null,"lib_version":null,"driver_version":null,"power_w":null}"#,
            "the whole rendered object is the seven slots and nothing else"
        );
        for smuggled in ["basis", "last_code", "attempts", "budget"] {
            assert!(
                !json.contains(smuggled),
                "{smuggled} reached the periodic payload: {json}"
            );
        }
    }

    #[test]
    fn the_bare_code_pairs_keep_the_kernel_sentences_and_121_keeps_its_own_cell() {
        // Four facts the 2026-10-18 ruling left exactly where they were: a *bare*
        // `(code, create_file_client)` pair says "no instance exists" (2) or "instances
        // exist, none listening" (231); `121` still has a row at exactly one site and
        // none at the open; and the wait-site row reaches the payload.
        let state = SourceState::new();
        assert!(state.publish(&FetchOutcome::claim(SourceClaim::Local(
            winerror_class(2, CallSite::ClientOpen).expect("code 2 has a cell"),
        ))));
        assert_eq!(state.snapshot_dto().detail, Some(SourceDetail::PeerAbsent));
        assert!(state.publish(&FetchOutcome::claim(SourceClaim::Local(
            winerror_class(231, CallSite::ClientOpen).expect("code 231 has a cell"),
        ))));
        assert_eq!(state.snapshot_dto().detail, Some(SourceDetail::PeerBusy));
        // 121 at the open site has no row at all, and must not steal the word from the
        // wait site.
        assert!(winerror_class(121, CallSite::ClientOpen).is_none());
        // 121 at the site that measured it does have its own cell, and it reaches the
        // payload.
        let fault = winerror_class(121, CallSite::WaitNamedPipe).expect("121 at a wait has a cell");
        assert!(state.publish(&FetchOutcome::claim(SourceClaim::Local(fault))));
        assert_eq!(
            state.snapshot_dto().detail,
            Some(SourceDetail::ConnectTimedOut)
        );
        assert_eq!(state.snapshot_dto().status, SourceStatus::Transport);
    }

    #[test]
    fn a_run_out_budget_never_projects_absent_busy_permission_or_never_tried() {
        // The reverse enumeration the ruling asked for, run through the production
        // projection rather than only through the classifier: for each of the two
        // transient codes the retry loop can be waiting on when the budget ends,
        // `PipeSourceProbe::open_session` must publish the timeout word and none of the
        // four foldings a reader could reach for.
        for last_code in bypass_pipe::winerror::TRANSIENT_CONNECT_CODES {
            let budget =
                bypass_pipe::winerror::classify_budget_exhausted(last_code).expect("judged");
            let state = SourceState::new();
            assert!(state.publish(&FetchOutcome::claim(SourceClaim::Local(budget))));
            let dto = state.snapshot_dto();
            assert_eq!(
                dto.status,
                SourceStatus::Transport,
                "budget ending on code {last_code}"
            );
            assert_eq!(
                dto.detail,
                Some(SourceDetail::ConnectTimedOut),
                "budget ending on code {last_code}"
            );
            assert_ne!(
                dto.detail,
                Some(SourceDetail::PeerAbsent),
                "code {last_code}: 没起 is not what a budget says"
            );
            assert_ne!(dto.detail, Some(SourceDetail::PeerBusy), "code {last_code}");
            assert_ne!(
                dto.status,
                SourceStatus::NotPermitted,
                "code {last_code}: no token was judged"
            );
            assert_ne!(
                dto.status,
                SourceStatus::NeverTried,
                "code {last_code}: the kernel was asked, repeatedly"
            );
        }
        // A code the retry loop never waits on cannot end a budget, so it cannot be
        // dressed as one either: the door stays shut for the other seven codes this
        // module knows.
        for not_transient in [5u32, 109, 121, 232, 233, 740, 1223] {
            assert!(
                bypass_pipe::winerror::classify_budget_exhausted(not_transient).is_none(),
                "{not_transient}"
            );
        }
        // The same judgement through the real OS path, once: a zero budget over a name
        // nobody created reaches `ConnectAttempt::BudgetExhausted { last_code: 2,
        // attempts: 1 }` and comes out as the timeout word, not as the last code's.
        let mut probe = PipeSourceProbe::with_budgets(
            "qoder-p3r2c-reverse-zz",
            Duration::ZERO,
            Duration::from_millis(5),
        );
        let live_state = SourceState::new();
        let outcome = pump_round(&mut probe, &live_state).expect("a real budget expiry publishes");
        assert!(
            matches!(outcome.claim, SourceClaim::Local(_)),
            "{:?}",
            outcome.claim
        );
        let live = live_state.snapshot_dto();
        assert_eq!(
            live.detail,
            Some(SourceDetail::ConnectTimedOut),
            "the zero-budget arm, end to end"
        );
        assert_eq!(live.status, SourceStatus::Transport);
        assert_ne!(
            live.detail,
            Some(SourceDetail::PeerAbsent),
            "the last code no longer speaks for the arm"
        );
    }

    fn winerror_class(code: u32, site: CallSite) -> Option<PipeFault> {
        bypass_pipe::winerror::classify(code, site)
    }

    #[test]
    fn code_5_at_every_construction_point_never_projects_not_permitted() {
        // The reverse enumeration this seat must not relax: ten codes × all eleven call
        // sites, each projected through the production `publish`, not merely classified.
        const CODES: [u32; 10] = [2, 5, 109, 121, 231, 232, 233, 740, 1223, 4242];
        let mut published = 0usize;
        let mut fives = 0usize;
        for code in CODES {
            for site in CallSite::ALL {
                let Some(fault) = winerror_class(code, site) else {
                    continue;
                };
                let state = SourceState::new();
                assert!(state.publish(&FetchOutcome::claim(SourceClaim::Local(fault))));
                published += 1;
                let dto = state.snapshot_dto();
                assert_eq!(
                    dto.status,
                    SourceStatus::Transport,
                    "{code} at {site:?} projected {:?}",
                    dto.status
                );
                assert_ne!(
                    dto.status,
                    SourceStatus::NotPermitted,
                    "{code} at {site:?} became a permission claim"
                );
                assert_ne!(
                    dto.status,
                    SourceStatus::DriverMissing,
                    "{code} at {site:?} became a driver claim"
                );
                let detail = dto.detail.expect("a local fault always carries its word");
                assert_ne!(
                    detail,
                    SourceDetail::ElevationRefused,
                    "{code} at {site:?} became a token verdict"
                );
                if code == 5 {
                    fives += 1;
                    assert!(
                        matches!(
                            detail,
                            SourceDetail::OpenRefused | SourceDetail::Ring0OpenFailed
                        ),
                        "code 5 at {site:?} produced {detail:?}"
                    );
                }
            }
        }
        assert!(
            published > 20,
            "the enumeration must actually have found cells, saw {published}"
        );
        assert_eq!(
            fives, 5,
            "code 5 is classed at exactly five sites — four opens and their handles, plus \
            the peer's device open"
        );
        // The sixth site this enumeration used to find was `shell_execute`, and the
        // 2026-10-18 site ruling removed it: `open_refused` names an open or a first use
        // of an object, and an elevation request is neither. `elevation_refused` is not
        // in `winerror::LocallyDerivableDetail` at all — no local code states a verdict
        // about a token — and this seat has **zero** routes to the word.
        assert_eq!(
            winerror_class(5, CallSite::ShellExecuteCall),
            None,
            "the elevation request's 5 is not this plane's to word, so it cannot project any detail at all"
        );
    }

    #[test]
    fn state_one_a_live_sample_projects_live_with_the_age_of_a_real_read() {
        let state = SourceState::new();
        state.publish(&FetchOutcome::with_hello(
            SourceClaim::Reached,
            &hello_of(MEASURED_HELLO),
        ));
        // A handshake alone is connected-with-no-reading, not a transport failure: the
        // closed set's word for "not determined yet" is `never_tried`.
        assert_eq!(
            state.snapshot_dto().status,
            SourceStatus::NeverTried,
            "a handshake alone is not a reading"
        );
        assert_eq!(
            state.snapshot_dto().detail,
            None,
            "no failure happened, so no detail word"
        );
        assert!(
            state.snapshot_dto().age_ms.is_some(),
            "the handshake still stamped the arrival"
        );
        assert!(state.publish(&FetchOutcome::claim(SourceClaim::Live {
            total_power_w: None
        })));
        let dto = state.snapshot_dto();
        assert_eq!(dto.status, SourceStatus::Live);
        assert_eq!(
            dto.detail, None,
            "nothing failed, so the detail slot stays absent"
        );
        assert!(dto.age_ms.is_some(), "a live read has an age");
        assert_eq!(
            dto.proto_generation.as_deref(),
            Some("1"),
            "the triple survives into the live round"
        );
        assert_eq!(dto.lib_version.as_deref(), Some("0.9.4.0"));
    }

    #[test]
    fn state_two_a_measured_zero_changes_nothing_about_the_availability_word() {
        // The peer's `0.0 W` is a measurement, and a silent node plus a wholly missing
        // node are two other things again. None of the three may move `source.status`,
        // and none may be read back as a zero.
        let message = live_sample_with_zero_and_silence();
        let state = SourceState::new();
        assert!(state.publish(&FetchOutcome::claim(
            claim_of(&message).expect("a sample states something")
        )));
        let dto = state.snapshot_dto();
        assert_eq!(
            dto.status,
            SourceStatus::Live,
            "a zero reading is not an availability problem"
        );
        assert_eq!(dto.detail, None);
        // The sample's zero is on `/intelcpu/0/power/2`, which is not the channel this
        // host asks for; `source.power_w` stays absent rather than borrowing a number
        // from a node the peer was never asked to publish.
        assert_eq!(
            dto.power_w, None,
            "an unrequested channel became the strip's watt reading"
        );
        match &message {
            Message::Frame(Frame::Sample(sample)) => {
                assert_eq!(
                    sample
                        .reading("/intelcpu/0/power/2")
                        .and_then(Reading::value),
                    Some(0.0)
                );
                assert_eq!(
                    sample.reading("silent").and_then(Reading::value),
                    None,
                    "a silent node has no number"
                );
                assert_eq!(
                    sample
                        .reading("/gpu-nvidia/0/temperature/1")
                        .and_then(Reading::value),
                    None
                );
                assert!(
                    sample.is_node_absent("/gpu-nvidia/0/temperature/1"),
                    "whole-node absence is its own slot"
                );
            }
            other => panic!("fixture stopped being a sample: {other:?}"),
        }
    }

    #[test]
    fn a_clean_bye_does_not_borrow_the_death_word_and_a_framing_fault_borrows_nothing() {
        // `bye` is an event that has no word of its own, and taking `peer_died` for it
        // would say the peer crashed when it closed politely.
        let bye = message_of(r#"{"msg":"bye","seq":9,"reason":"session_end"}"#);
        assert!(matches!(bye, Message::Frame(Frame::Bye(_))), "{bye:?}");
        assert!(matches!(
            claim_of(&bye).expect("a bye is not silent"),
            SourceClaim::Reached
        ));
        assert_eq!(bye.local_fault(), None, "a clean bye is not a death");
        // Refused lines, over-long lines and a raw CR in a line are framing violations:
        // `bypass-pipe` already proves `local_fault() == None` for them.
        assert!(
            claim_of(&Message::Overlong { bytes: 1 }).is_none(),
            "a framing violation has no status word"
        );
        assert!(claim_of(&Message::ControlByteInLine { bytes: 12 }).is_none());
        assert!(
            claim_of(&Message::IoFault { code: None }).is_none(),
            "no code is not code zero"
        );
        assert!(
            claim_of(&Message::IoFault { code: Some(4242) }).is_none(),
            "an uncoded number names nothing"
        );
        // A peer `error` frame and a `diag` frame are the peer's own statements; this
        // seat puts no payload word in on their behalf.
        let peer_error = Message::Frame(Frame::Error(PeerError {
            seq: 2,
            status: PeerStatus::NotPermitted,
            detail: PeerDetail::OpenRefused,
            code: 5,
            code_space: bypass_pipe::frames::CodeSpace::Win32,
            diag_id: None,
        }));
        assert!(
            claim_of(&peer_error).is_none(),
            "the peer's own permission word is not this host's to publish"
        );
        let diag = Message::Frame(Frame::Diag(bypass_pipe::frames::Diag {
            diag_id: "d1".into(),
            code: 5,
            code_space: bypass_pipe::frames::CodeSpace::Win32,
            text: "verbatim text that must never reach a tick".into(),
        }));
        assert!(claim_of(&diag).is_none());
        let state = SourceState::new();
        for message in [peer_error, diag] {
            if let Some(claim) = claim_of(&message) {
                state.publish(&FetchOutcome::claim(claim));
            }
        }
        assert_eq!(
            state.snapshot_dto().status,
            SourceStatus::NeverTried,
            "none of the above may publish"
        );
    }

    fn message_of(line: &str) -> Message {
        match codec::decode_line(line) {
            Decoded::Frame(frame) => Message::Frame(frame),
            Decoded::UnknownGeneration { hello } => Message::UnknownGeneration { hello },
            Decoded::Refused(refusal) => panic!("fixture line refused: {refusal:?}"),
        }
    }

    #[test]
    fn every_non_live_peer_sample_word_survives_to_the_published_source_with_its_detail() {
        // The peer's own `sample` is the producer for its own availability verdict.
        // Each non-live word and its detail must reach the published object unchanged;
        // collapsing any of them into `Reached` is what used to hide the real status
        // behind `transport`.
        let cases = [
            (PeerStatus::NeverTried, None, SourceStatus::NeverTried, None),
            (
                PeerStatus::HardwareAbsent,
                Some(PeerDetail::Ring0OpenFailed),
                SourceStatus::HardwareAbsent,
                Some(SourceDetail::Ring0OpenFailed),
            ),
            (
                PeerStatus::Ring0ChannelMissing,
                Some(PeerDetail::Ring0OpenFailed),
                SourceStatus::Ring0ChannelMissing,
                Some(SourceDetail::Ring0OpenFailed),
            ),
            (
                PeerStatus::DriverMissing,
                None,
                SourceStatus::DriverMissing,
                None,
            ),
            (
                PeerStatus::NotPermitted,
                Some(PeerDetail::OpenRefused),
                SourceStatus::NotPermitted,
                Some(SourceDetail::OpenRefused),
            ),
            (
                PeerStatus::Transport,
                Some(PeerDetail::PeerAbsent),
                SourceStatus::Transport,
                Some(SourceDetail::PeerAbsent),
            ),
        ];
        for (peer_status, peer_detail, expected_status, expected_detail) in cases {
            let state = SourceState::new();
            // A previous live round leaves watts behind; this round must clear them.
            assert!(state.publish(&FetchOutcome::claim(SourceClaim::Live {
                total_power_w: Some(420.0),
            })));
            let message = sample_with_detail(peer_status, peer_detail, vec![], vec![]);
            let claim = claim_of(&message).expect("a sample states availability");
            match &claim {
                SourceClaim::PeerSample { status, detail } => {
                    assert_eq!(
                        *status, peer_status,
                        "{peer_status}: the claim lost the peer's word"
                    );
                    assert_eq!(
                        *detail, peer_detail,
                        "{peer_status}: the claim lost the peer's detail"
                    );
                }
                other => panic!("{peer_status} was not carried as its own word: {other:?}"),
            }
            assert!(state.publish(&FetchOutcome::with_hello(claim, &hello_of(MEASURED_HELLO))));
            let dto = state.snapshot_dto();
            assert_eq!(
                dto.status, expected_status,
                "{peer_status} was rewritten on the way out"
            );
            assert_eq!(
                dto.detail, expected_detail,
                "{peer_status}: the peer's detail was dropped or replaced"
            );
            assert_eq!(
                dto.power_w, None,
                "{peer_status}: a non-live round kept a watt number"
            );
            assert_eq!(
                state.feed_input_w(),
                None,
                "{peer_status} reached the feed path"
            );
            assert!(
                dto.age_ms.is_some(),
                "{peer_status}: the handshake is still a read"
            );
            let json = source_payload_json(&dto);
            assert!(
                json.contains(&format!("\"status\":\"{}\"", expected_status.as_str())),
                "{peer_status} did not reach the payload edge: {json}"
            );
            match expected_detail {
                Some(detail) => assert!(
                    json.contains(&format!("\"detail\":\"{}\"", detail.as_str())),
                    "{peer_status}: detail missing from the payload edge: {json}"
                ),
                None => assert!(json.contains("\"detail\":null"), "{json}"),
            }
            assert_eq!(
                source_keys_of(&json),
                SOURCE_KEYS.to_vec(),
                "a peer word grew the frozen keys"
            );
        }
    }

    #[test]
    fn the_shipped_undetermined_read_is_never_tried_and_an_out_of_list_word_publishes_nothing() {
        // C# `ReadOutcome.Undetermined` carries no status word and therefore sends no
        // sample at all; the shipped `NeverTriedSource` answers `never_tried`. That is
        // the word the peer's undetermined read really publishes, and it survives here.
        let state = SourceState::new();
        let message = sample(PeerStatus::NeverTried, vec![], vec![]);
        let claim = claim_of(&message).expect("a never_tried sample states availability");
        assert!(state.publish(&FetchOutcome::claim(claim)));
        assert_eq!(state.snapshot_dto().status, SourceStatus::NeverTried);

        // The literal spelling `undetermined` is outside the pinned seven. The codec
        // refuses the line, so there is no claim to publish and no path that turns an
        // unrecognised peer word into `transport`.
        let line = r#"{"msg":"sample","seq":1,"update_seq":1,"planned_tick_ms":1000,"status":"undetermined","channels":[],"absent_channels":[]}"#;
        let refused = match codec::decode_line(line) {
            Decoded::Refused(refusal) => refusal,
            other => panic!("an out-of-list status word decoded as {other:?}"),
        };
        assert_eq!(
            refused.field, "status",
            "the refusal must name the word it could not read"
        );
        let message = Message::Refused(refused);
        assert!(
            claim_of(&message).is_none(),
            "an out-of-list word became an availability claim"
        );
        let state = SourceState::new();
        if let Some(claim) = claim_of(&message) {
            state.publish(&FetchOutcome::claim(claim));
        }
        assert_eq!(state.snapshot_dto().status, SourceStatus::NeverTried);
        assert!(
            !source_payload_json(&state.snapshot_dto()).contains("\"status\":\"transport\""),
            "an unreadable peer word was dressed as a transport failure"
        );
    }

    #[test]
    fn state_four_a_dead_peer_is_peer_died_and_not_peer_absent() {
        let state = SourceState::new();
        state.publish(&FetchOutcome::with_hello(
            SourceClaim::Reached,
            &hello_of(MEASURED_HELLO),
        ));
        let message = Message::Ended;
        let claim = claim_of(&message).expect("an EOF is a local fact");
        assert!(state.publish(&FetchOutcome::claim(claim)));
        let dto = state.snapshot_dto();
        assert_eq!(dto.status, SourceStatus::Transport);
        assert_eq!(
            dto.detail,
            Some(SourceDetail::PeerDied),
            "the four disconnect routes must stay four"
        );
        assert_eq!(
            dto.lib_version.as_deref(),
            Some("0.9.4.0"),
            "who answered is still worth seeing"
        );
        assert!(
            dto.age_ms.is_some(),
            "the age of the last real read keeps counting"
        );

        // The other three of the four routes, projected through the same production
        // `publish`. M1-C moved them here from the debug station's two-engine case:
        // that case is `#[ignore]`d until M2 appends a `source` slot, but a route's
        // word is a fact about `publish`, not about which engine carries it, and M1
        // must not drop the check with the engine comparison.
        let routes = [
            (2, CallSite::ClientOpen, SourceDetail::PeerAbsent),
            (
                1223,
                CallSite::ShellExecuteCall,
                SourceDetail::PromptDismissed,
            ),
            (5, CallSite::DeviceOpen, SourceDetail::Ring0OpenFailed),
            (109, CallSite::ReadSide, SourceDetail::PeerDied),
        ];
        for (code, site, expected) in routes {
            let fresh = SourceState::new();
            assert!(fresh.publish(&FetchOutcome::claim(SourceClaim::Local(
                winerror_class(code, site).expect("every route has a cell"),
            ))));
            assert_eq!(
                fresh.snapshot_dto().detail,
                Some(expected),
                "route {code}@{site:?}"
            );
            assert_eq!(fresh.snapshot_dto().status, SourceStatus::Transport);
        }
    }

    #[test]
    fn the_three_silent_arms_publish_nothing_at_all() {
        let state = SourceState::new();
        for arm in [
            SourceClaim::NotAttempted,
            SourceClaim::Silent,
            SourceClaim::Unclaimed,
        ] {
            assert!(
                !state.publish(&FetchOutcome::claim(arm.clone())),
                "{arm:?} must not write"
            );
        }
        assert_eq!(state.snapshot_dto(), SourceDto::default());
        // And after a real claim, a silent round keeps the earlier word rather than
        // inventing one.
        state.publish(&FetchOutcome::claim(SourceClaim::Local(
            winerror_class(ERROR_FILE_NOT_FOUND, CallSite::ClientOpen).expect("has a cell"),
        )));
        for arm in [SourceClaim::Silent, SourceClaim::Unclaimed] {
            assert!(!state.publish(&FetchOutcome::claim(arm)));
        }
        assert_eq!(state.snapshot_dto().detail, Some(SourceDetail::PeerAbsent));
    }

    #[test]
    fn the_triple_appears_only_with_a_handshake_and_no_slot_is_filled_from_another() {
        // No triple before `hello`. The three slots are three separate announcements,
        // so a `hello` that carries two of them produces two, not three, and nothing may
        // be *derived* to fill the gap.
        let state = SourceState::new();
        assert!(state.publish(&FetchOutcome::claim(SourceClaim::Live {
            total_power_w: None
        })));
        let dto = state.snapshot_dto();
        assert_eq!(
            dto.status,
            SourceStatus::Live,
            "a live claim is still honest without a handshake"
        );
        assert_eq!(
            (
                dto.proto_generation,
                dto.lib_version,
                dto.driver_version.clone()
            ),
            (None, None, None),
            "no hello, so no triple"
        );
        state.publish(&FetchOutcome::with_hello(
            SourceClaim::Reached,
            &hello_of(SELF_REPORTED_MISSING_HELLO),
        ));
        let with_hello = state.snapshot_dto();
        assert_eq!(with_hello.proto_generation.as_deref(), Some("1"));
        assert_eq!(with_hello.lib_version.as_deref(), Some("0.9.6.0"));
        assert_eq!(
            with_hello.driver_version, None,
            "this hello announces no driver version, and the library version beside it is not one"
        );
    }

    #[test]
    fn an_unknown_generation_still_carries_the_number_this_client_cannot_read() {
        let line = MEASURED_HELLO.replace("\"proto_gen\":1", "\"proto_gen\":7");
        let hello = match codec::decode_line(&line) {
            Decoded::UnknownGeneration { hello } => hello,
            other => panic!("expected the unknown-generation arm, got {other:?}"),
        };
        assert!(!hello.generation_is_known());
        let state = SourceState::new();
        assert!(state.publish(&FetchOutcome::with_hello(
            SourceClaim::UnknownGeneration {
                proto_gen: hello.proto_gen
            },
            &hello,
        )));
        let dto = state.snapshot_dto();
        assert_eq!(
            dto.proto_generation.as_deref(),
            Some("7"),
            "the unrecognised number travels"
        );
        assert_eq!(dto.lib_version.as_deref(), Some("0.9.4.0"));
        assert_eq!(dto.status, SourceStatus::Transport);
        assert_eq!(
            dto.detail, None,
            "not knowing a generation is not one of the nine words"
        );
    }

    #[test]
    fn a_self_report_keeps_its_basis_and_its_marker_to_the_payload_edge() {
        // The two words are the peer's assertion, so the layer that says so must still be
        // readable where the word is chosen. It is not a payload key, so the projection
        // is the last place it can be seen, and this is that place.
        let hello = hello_of(SELF_REPORTED_MISSING_HELLO);
        let Some(SourceClaim::PeerSelfReported {
            word,
            basis,
            reported_by,
            self_report,
        }) = peer_driver_claim(&hello)
        else {
            panic!("the two false self-reports must produce a claim");
        };
        assert_eq!(
            word,
            PeerDriverWord::DriverMissing,
            "not installed is the earlier cause"
        );
        assert_eq!(basis, "registry");
        assert_eq!(reported_by, "PawnIo.IsInstalled");
        assert!(self_report);
        let state = SourceState::new();
        assert!(state.publish(&FetchOutcome::with_hello(
            SourceClaim::PeerSelfReported {
                word,
                basis,
                reported_by,
                self_report
            },
            &hello
        )));
        let dto = state.snapshot_dto();
        assert_eq!(dto.status, SourceStatus::DriverMissing);
        assert_eq!(
            dto.detail, None,
            "a peer's driver statement is not a transport failure"
        );
        assert_eq!(dto.lib_version.as_deref(), Some("0.9.6.0"));
    }

    #[test]
    fn a_self_reported_driver_version_in_hello_reaches_the_payload_with_its_provenance_layer_intact(
    ) {
        // The peer's `hello` now carries a `driver_version` cell. The receiving end owes
        // two separate things: the announced text reaches `source.driver_version`, and
        // the layer that says "对端自报 / 从哪一面读的 / 哪个成员报的" is still readable
        // where the judgement is written. It cannot become a payload key, so `note_for`
        // is the place it survives.
        let hello = hello_of(MEASURED_096_HELLO);
        let state = SourceState::new();
        let outcome = FetchOutcome::with_hello(SourceClaim::Reached, &hello);
        assert!(state.publish(&outcome), "a handshake publishes");
        let dto = state.snapshot_dto();
        assert_eq!(
            dto.driver_version.as_deref(),
            Some("2.1.0.0"),
            "the version the peer announced must reach the payload"
        );
        assert_eq!(
            dto.lib_version.as_deref(),
            Some("0.9.6.0"),
            "the library plane keeps its own number"
        );
        assert_ne!(
            dto.driver_version, dto.lib_version,
            "the driver version is never a copy of the library version"
        );
        assert_eq!(
            dto.status,
            SourceStatus::NeverTried,
            "a version announcement is not an availability claim"
        );
        assert_eq!(
            dto.detail, None,
            "an announcement that carried no sample is not a failure"
        );
        let json = source_payload_json(&dto);
        assert!(json.contains("\"driver_version\":\"2.1.0.0\""), "{json}");
        assert_eq!(
            source_keys_of(&json),
            SOURCE_KEYS.to_vec(),
            "receiving this cell must not grow the payload keys"
        );
        let note = note_for(&outcome);
        for layer in [
            "自报",
            "basis=installed_driver_image",
            "reported_by=PawnIo.Version",
            "self_report=true",
        ] {
            assert!(
                note.contains(layer),
                "the self-report layer was swallowed on the way in: {note}"
            );
        }
    }

    #[test]
    fn a_driver_version_with_no_producer_stays_an_absence_and_borrows_no_number_from_elsewhere() {
        // The other two shapes of the same cell, both measured: a `no_producer` arm, and
        // the key simply absent on the 0.9.4-era line. An absence renders `null`; it is
        // never a zero-length version, never the library's own version, never a guess.
        for (line, why) in [
            (
                NO_PRODUCER_DRIVER_VERSION_HELLO,
                "the peer said this build exports no such member",
            ),
            (MEASURED_HELLO, "the peer's line has no such key at all"),
        ] {
            let hello = hello_of(line);
            let state = SourceState::new();
            let outcome = FetchOutcome::with_hello(SourceClaim::Reached, &hello);
            assert!(
                state.publish(&outcome),
                "the handshake still publishes ({why})"
            );
            let dto = state.snapshot_dto();
            assert_eq!(
                dto.driver_version, None,
                "{why}: an absence must not be dressed as a version"
            );
            assert_eq!(
                dto.lib_version.as_deref(),
                Some(if line == MEASURED_HELLO {
                    "0.9.4.0"
                } else {
                    "0.9.6.0"
                }),
                "{why}"
            );
            assert!(
                !note_for(&outcome).contains("2.1.0.0"),
                "{why}: a version the peer never announced appeared in the diagnostic"
            );
            let json = source_payload_json(&dto);
            assert!(json.contains("\"driver_version\":null"), "{why}: {json}");
        }
    }

    #[test]
    fn a_claim_that_did_not_mark_itself_as_self_reported_is_refused_not_admitted() {
        let hello = hello_of(SELF_REPORTED_MISSING_HELLO);
        let Some(SourceClaim::PeerSelfReported { word, .. }) = peer_driver_claim(&hello) else {
            panic!("fixture");
        };
        // The one shape `Provenance::from_wire` refuses, rebuilt by hand because the
        // field is public.
        let unmarked = SourceClaim::PeerSelfReported {
            word,
            basis: "registry".into(),
            reported_by: "PawnIo.IsInstalled".into(),
            self_report: false,
        };
        let state = SourceState::new();
        assert!(
            !state.publish(&FetchOutcome::claim(unmarked)),
            "an unmarked self-report may not become a payload word"
        );
        assert_eq!(state.snapshot_dto().status, SourceStatus::NeverTried);
        // And an absent value is not `false`: a `self_reported` arm with no value never
        // decodes, and a `no_producer` arm with one is refused, so nothing here can fold
        // absence into a boolean.
        let shipped = hello_of(MEASURED_HELLO);
        assert!(
            peer_driver_claim(&shipped).is_none(),
            "no_producer is not false"
        );
        assert_eq!(shipped.driver_installed.value, None);
        assert!(shipped.driver_installed.is_no_producer());
    }

    #[test]
    fn the_094_era_hello_line_produces_no_driver_word_on_this_machine() {
        // What a desk still running the 0.9.4-era sidecar shows: handshake words, no
        // availability claim beyond "connected, no reading yet", because both of its
        // driver cells answer `no_producer`.
        let hello = hello_of(MEASURED_HELLO);
        let claim = peer_driver_claim(&hello).unwrap_or(SourceClaim::Reached);
        assert!(
            matches!(claim, SourceClaim::Reached),
            "the shipped peer invented a word: {claim:?}"
        );
        let state = SourceState::new();
        assert!(state.publish(&FetchOutcome::with_hello(claim, &hello)));
        let json = source_payload_json(&state.snapshot_dto());
        assert!(
            json.contains("\"status\":\"never_tried\""),
            "a handshake is not a transport failure: {json}"
        );
        for absent in ["driver_missing", "not_permitted", "live"] {
            assert!(
                !json.contains(&format!("\"status\":\"{absent}\"")),
                "{absent} with no producer: {json}"
            );
        }
    }

    #[test]
    fn the_measured_096_hello_line_reports_a_version_and_still_no_driver_word() {
        // The three driver cells, one arm each, against the line P3-S-4b actually
        // measured. `true` and `no_producer` are two different absences and both answer
        // **no word**, while the text cell answers its value: one route in, one fact per
        // cell, and no cell answering for another.
        let hello = hello_of(MEASURED_096_HELLO);
        assert_eq!(
            hello.driver_installed.state, "self_reported",
            "0.9.6 exports the installed read"
        );
        assert_eq!(
            hello.driver_installed.value,
            Some(true),
            "and on this machine it says installed"
        );
        assert!(
            hello.driver_loaded.is_no_producer(),
            "IsLoaded is an instance member; nothing here can read it"
        );
        let claim = peer_driver_claim(&hello);
        assert!(
            claim.is_none(),
            "a peer that says its driver is fine asserts no word: {claim:?}"
        );
        let state = SourceState::new();
        let outcome = FetchOutcome::with_hello(claim.unwrap_or(SourceClaim::Reached), &hello);
        assert!(state.publish(&outcome), "the handshake still publishes");
        let json = source_payload_json(&state.snapshot_dto());
        for word in [
            "driver_missing",
            "not_permitted",
            "live",
            "hardware_absent",
            "ring0_channel_missing",
        ] {
            assert!(
                !json.contains(&format!("\"status\":\"{word}\"")),
                "{word} with no local producer: {json}"
            );
        }
        assert!(
            json.contains("\"status\":\"never_tried\""),
            "a handshake is not a transport failure: {json}"
        );
        assert!(
            json.contains("\"driver_version\":\"2.1.0.0\""),
            "the text cell is not a word cell: {json}"
        );
        assert!(
            state.snapshot_dto().age_ms.is_some(),
            "a handshake is a read, so the age is real"
        );
    }

    #[test]
    fn a_connection_that_worked_is_still_not_an_identity() {
        // The triple is a version statement; `hello.identity` has one spelling in this
        // protocol and the payload has no slot that could claim more than it.
        let hello = hello_of(MEASURED_HELLO);
        assert_eq!(
            hello.identity,
            bypass_pipe::frames::IdentityClaim::Unverified
        );
        assert_eq!(
            bypass_pipe::words::IDENTITY_WORDS,
            ["unverified"].as_slice()
        );
        let state = SourceState::new();
        state.publish(&FetchOutcome::with_hello(SourceClaim::Reached, &hello));
        let json = source_payload_json(&state.snapshot_dto());
        assert!(
            !json.contains("verif"),
            "the payload asserted an identity it cannot prove: {json}"
        );
    }

    /// A tick-capable engine whose `tick()` reads the ported projection, standing in for
    /// M2's engines until the frozen `TickDto` grows a `source` slot. The lock shape is
    /// the real one (`Mutex<Box<dyn LinkSource>>` + `snapshot::lock_now`).
    struct SnapshotEngine {
        state: Arc<SourceState>,
    }

    impl LinkSource for SnapshotEngine {
        fn engine(&self) -> Engine {
            Engine::Mock
        }

        fn tick(&mut self) -> TickDto {
            let _ = self.state.snapshot_dto();
            TickDto::idle(Engine::Mock)
        }
    }

    #[test]
    fn a_blocking_fetch_cannot_delay_a_tick_that_holds_the_engine_lock() {
        // The proof the task asks for, run against the real lock shape. The probe below
        // deliberately blocks for 600 ms; if the fetch jump were inside the critical
        // section, this tick would take at least that long.
        let flags = Arc::new(Flags::default());
        let state = SourceState::new();
        let engine: Mutex<Box<dyn LinkSource>> = Mutex::new(Box::new(SnapshotEngine {
            state: Arc::clone(&state),
        }));
        let mut blocker = BlockingProbe {
            flags: Arc::clone(&flags),
        };
        let pumping_state = Arc::clone(&state);
        let handle = std::thread::spawn(move || pump_round(&mut blocker, &pumping_state));
        let entered = Instant::now();
        while !flags.entered.load(Ordering::SeqCst) && entered.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            flags.entered.load(Ordering::SeqCst),
            "the fake probe never got as far as blocking"
        );
        let started = Instant::now();
        let produced = {
            let mut engine = lock_now(&engine);
            engine.tick()
        };
        let waited = started.elapsed();
        flags.release.store(true, Ordering::SeqCst);
        let _ = handle.join();
        assert!(
            waited < Duration::from_millis(150),
            "a tick took {waited:?} while a fetch was blocked for 600 ms: the fetch jumped into the lock"
        );
        assert_eq!(
            produced.engine,
            Engine::Mock,
            "the tick still produced its shell snapshot"
        );
        assert_eq!(
            state.snapshot_dto().status,
            SourceStatus::NeverTried,
            "the blocked round published nothing yet"
        );
        assert_eq!(state.spoken_words(), (SourceStatus::NeverTried, None));
    }

    #[derive(Default)]
    struct Flags {
        entered: AtomicBool,
        release: AtomicBool,
    }

    struct BlockingProbe {
        flags: Arc<Flags>,
    }

    impl SourceProbe for BlockingProbe {
        fn fetch(&mut self) -> FetchOutcome {
            self.flags.entered.store(true, Ordering::SeqCst);
            while !self.flags.release.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            FetchOutcome::claim(SourceClaim::Silent)
        }
    }

    #[test]
    fn a_mock_window_with_no_fetch_jump_never_projects_a_live_that_looks_like_a_real_read() {
        // M2-1b re-enables the case now that both engines carry the appended `source` slot.
        // `connect` is command-plane (M2-1c) and cannot be driven here; the engine methods that
        // need no port are driven below, and the property the original was really asserting is
        // stronger because BOTH engines are driven 400 ticks and neither can fabricate a word
        // its publisher did not state.
        let mut fixture = crate::fixture::FixtureEngine::new();
        for _ in 0..400 {
            let json = serde_json::to_string(&fixture.tick()).unwrap();
            assert!(
                !json.contains("\"status\":\"live\""),
                "a mock tick fabricated a live read: {json}"
            );
            assert!(
                !json.contains("proto_generation\":1"),
                "a mock tick fabricated a handshake: {json}"
            );
        }
        assert_eq!(fixture.tick().source, SourceDto::default());
        let mut serial = SerialLink::new();
        // Drive the real write paths that need no port: the belief is stored and `apply`
        // refuses on the closed handle. Neither may publish a source word.
        serial
            .io()
            .set_authority(true, false)
            .expect("the serial engine binds the belief");
        assert!(
            serial
                .io()
                .apply(&crate::dto::CommandDto {
                    pump_a: 10,
                    pump_b: 10,
                    fan: 10,
                    switches: 7,
                    seq: 1,
                    self_test: false,
                })
                .is_err(),
            "a closed serial link cannot write"
        );
        for _ in 0..400 {
            let json = serde_json::to_string(&serial.tick()).unwrap();
            assert!(
                !json.contains("\"status\":\"live\""),
                "a closed serial tick fabricated a live read: {json}"
            );
            assert!(
                !json.contains("proto_generation\":1"),
                "a closed serial tick fabricated a handshake: {json}"
            );
        }
        assert_eq!(serial.tick().source, SourceDto::default());
        assert_eq!(SourceDto::default().status, SourceStatus::NeverTried);
    }

    #[test]
    fn both_engines_project_the_same_words_from_the_same_snapshot() {
        // The round-2 lesson: the fixture is not allowed to be the only one that can speak,
        // and neither is it allowed a private opinion about what the snapshot says.
        let state = SourceState::new();
        let mut fixture = crate::fixture::FixtureEngine::with_source_state(Arc::clone(&state));
        let mut serial = SerialLink::with_source_state(Arc::clone(&state));
        for arm in [
            SourceClaim::Live {
                total_power_w: None,
            },
            SourceClaim::Reached,
            SourceClaim::Local(
                bypass_pipe::winerror::classify(232, CallSite::ReadSide).expect("has a cell"),
            ),
            SourceClaim::Local(
                bypass_pipe::winerror::classify(1223, CallSite::ShellExecuteCall)
                    .expect("has a cell"),
            ),
        ] {
            state.publish(&FetchOutcome::claim(arm.clone()));
            assert_eq!(
                fixture.tick().source,
                serial.tick().source,
                "{arm:?} projected differently"
            );
        }
        // The four (code, site) disconnect routes: one is reachable in production and three are
        // test-only, but "both engines say the same thing" is a claim about `publish`, not about
        // which arm of `Pipe::connect` got a seat to that call.
        let routes = [
            (2, CallSite::ClientOpen, SourceDetail::PeerAbsent),
            (
                1223,
                CallSite::ShellExecuteCall,
                SourceDetail::PromptDismissed,
            ),
            (5, CallSite::DeviceOpen, SourceDetail::Ring0OpenFailed),
            (109, CallSite::ReadSide, SourceDetail::PeerDied),
        ];
        for (code, site, expected) in routes {
            let fresh = SourceState::new();
            assert!(fresh.publish(&FetchOutcome::claim(SourceClaim::Local(
                bypass_pipe::winerror::classify(code, site).expect("every route has a cell"),
            ))));
            assert_eq!(
                fresh.snapshot_dto().detail,
                Some(expected),
                "route {code}@{site:?}"
            );
            assert_eq!(fresh.snapshot_dto().status, SourceStatus::Transport);
        }
    }

    #[test]
    fn words_are_the_same_words_on_both_sides() {
        // The transcribed tables in `bypass-pipe` are checked against the real DTO enums
        // here, so a respelling on one side fails a gate instead of splitting the
        // vocabulary in two.
        let status_all = [
            SourceStatus::Live,
            SourceStatus::Transport,
            SourceStatus::HardwareAbsent,
            SourceStatus::Ring0ChannelMissing,
            SourceStatus::DriverMissing,
            SourceStatus::NotPermitted,
            SourceStatus::NeverTried,
        ];
        assert_eq!(status_all.len(), bypass_pipe::words::STATUS_WORDS.len());
        for (index, status) in status_all.iter().enumerate() {
            assert_eq!(
                status.as_str(),
                bypass_pipe::words::STATUS_WORDS[index],
                "dto order ≠ pipe order"
            );
            assert_eq!(status.as_str(), status.as_str_display());
            let back = bypass_pipe::frames::SourceStatus::from_word(status.as_str())
                .expect("peer knows the word");
            assert_eq!(
                peer_status_word(back),
                *status,
                "{back} came back as a different variant"
            );
            assert_eq!(back.as_str(), status.as_str());
        }
        let detail_all = [
            SourceDetail::PeerAbsent,
            SourceDetail::PeerBusy,
            SourceDetail::PeerDied,
            SourceDetail::OpenRefused,
            SourceDetail::ElevationRefused,
            SourceDetail::PromptDismissed,
            SourceDetail::Ring0OpenFailed,
            SourceDetail::ConnectTimedOut,
            SourceDetail::ElevationRequired,
        ];
        assert_eq!(detail_all.len(), bypass_pipe::words::DETAIL_WORDS.len());
        for (index, detail) in detail_all.iter().enumerate() {
            assert_eq!(detail.as_str(), bypass_pipe::words::DETAIL_WORDS[index]);
            assert_eq!(detail.as_str(), detail.as_str_display());
            let back = bypass_pipe::frames::SourceDetail::from_word(detail.as_str())
                .expect("peer knows the word");
            assert_eq!(peer_detail_word(back), *detail);
            assert_eq!(back.as_str(), detail.as_str());
        }
    }

    #[test]
    fn the_payload_still_carries_no_word_that_has_no_producer_here() {
        // Every arm this seat can publish, rendered through the projection, scanned
        // against the two words that must stay word-less and the free-text ban.
        let state = SourceState::new();
        let hello = hello_of(SELF_REPORTED_MISSING_HELLO);
        let arms: Vec<SourceClaim> = vec![
            SourceClaim::Reached,
            SourceClaim::Live {
                total_power_w: None,
            },
            SourceClaim::PeerSelfReported {
                word: PeerDriverWord::NotPermitted,
                basis: "process_handle".into(),
                reported_by: "PawnIo.IsLoaded".into(),
                self_report: true,
            },
            SourceClaim::UnknownGeneration { proto_gen: 9 },
            SourceClaim::Local(winerror_class(5, CallSite::ClientOpen).expect("has a cell")),
        ];
        for arm in arms {
            state.publish(&FetchOutcome::with_hello(arm.clone(), &hello));
            let json = source_payload_json(&state.snapshot_dto());
            for absent in [
                "hardware_absent",
                "ring0_channel_missing",
                "no_data",
                "verbatim",
            ] {
                assert!(
                    !json.contains(absent),
                    "{absent} reached the payload: {json}"
                );
            }
        }
    }

    #[test]
    fn an_absence_is_never_published_as_zero_or_false() {
        // Pinned at the projection rather than only in the renderer.
        let state = SourceState::new();
        state.publish(&FetchOutcome::claim(SourceClaim::Local(
            winerror_class(2, CallSite::ClientOpen).expect("has a cell"),
        )));
        let dto = state.snapshot_dto();
        assert_eq!(
            dto.age_ms, None,
            "a peer that never answered has no age, which is not age zero"
        );
        assert_eq!(dto.proto_generation, None);
        assert_eq!(dto.driver_version, None);
        let json = source_payload_json(&dto);
        let at = json
            .find("\"source\":{")
            .expect("the source object always renders");
        let window = &json[at..json.len().min(at + 260)];
        assert!(window.contains("\"age_ms\":null"), "{window}");
        assert!(window.contains("\"driver_version\":null"), "{window}");
        assert!(
            !window.contains("age_ms\":0"),
            "an absence folded into a zero: {window}"
        );
    }

    #[test]
    fn the_probe_names_the_sidecars_own_default_pipe_name() {
        // The name is a fact about the peer, so it is pinned here: a GUI that asks for
        // the wrong pipe keeps retrying a name that will never exist.
        assert_eq!(PipeSourceProbe::DEFAULT_PIPE_NAME, "hwcc-bypass-src-1");
        let probe = PipeSourceProbe::new("hwcc-bypass-src-1".to_string());
        assert_eq!(
            bypass_pipe::pipe::pipe_path(probe.pipe_name()),
            Some("\\\\.\\pipe\\hwcc-bypass-src-1".to_string())
        );
        // A name that is not a name is not an availability claim: this is "we never
        // asked", not "it was not there".
        let mut bad = PipeSourceProbe::with_budgets(
            "not\\a\\name",
            Duration::from_millis(1),
            Duration::from_millis(1),
        );
        let state = SourceState::new();
        assert!(
            pump_round(&mut bad, &state).is_none(),
            "a name the kernel was never told about publishes nothing"
        );
        assert_eq!(state.snapshot_dto().status, SourceStatus::NeverTried);
    }

    // ---------------------------------------------------------------------------
    // Round 4: the same holder as the feed path's ONE input producer. These cases are
    // the producer-side half of ruling ⑭ — `live` plus a number is the only pair that
    // reaches a ladder, and every other combination refuses rather than holding or
    // folding into 0 W.
    // ---------------------------------------------------------------------------

    /// A `measured` channel in the unit word the peer really writes for a power sensor
    /// (lowercase `w`). Deliberately not the older `measured(...)` helper: that one
    /// spells the unit `W`, and `sample_power_w` reads `w` — a fixture that flatters
    /// the code is not a test.
    fn watts(id: &str, value: f64) -> Channel {
        Channel {
            id: id.to_string(),
            reading: Reading::Measured {
                value,
                unit: "w".to_string(),
                from_update_seq: 1,
            },
        }
    }

    fn unit_word(id: &str, value: f64, unit: &str) -> Channel {
        Channel {
            id: id.to_string(),
            reading: Reading::Measured {
                value,
                unit: unit.to_string(),
                from_update_seq: 1,
            },
        }
    }

    fn silent_channel(id: &str) -> Channel {
        Channel {
            id: id.to_string(),
            reading: Reading::NodeNoValue,
        }
    }

    fn unclassifiable(id: &str) -> Channel {
        Channel {
            id: id.to_string(),
            reading: Reading::UnknownState,
        }
    }

    /// The claim a `live` sample of exactly this shape produces, through the production
    /// `claim_of`.
    fn live_claim(channels: Vec<Channel>, absent: Vec<&str>) -> SourceClaim {
        claim_of(&sample(PeerStatus::Live, channels, absent)).expect("a sample states availability")
    }

    #[test]
    fn a_live_sample_with_a_measured_power_channel_publishes_the_number() {
        let claim = live_claim(vec![watts(POWER_CHANNELS[0], 350.0)], vec![]);
        let total = match claim {
            SourceClaim::Live { total_power_w } => total_power_w,
            other => panic!("a live sample with a reading must claim Live, got {other:?}"),
        };
        assert_eq!(
            total,
            Some(350.0),
            "the number did not travel with the word"
        );
        let state = SourceState::new();
        assert!(state.publish(&FetchOutcome::claim(claim)));
        let dto = state.snapshot_dto();
        assert_eq!(dto.status, SourceStatus::Live);
        assert_eq!(
            dto.power_w,
            Some(350.0),
            "the strip's power slot did not receive the sample's watts"
        );
        assert_eq!(state.feed_input_w(), Some(350.0));
        // The payload edge spells an integral watt reading without a fraction, and the
        // value lives in `power_w` — the six availability/handshake keys are untouched.
        let json = source_payload_json(&dto);
        assert!(
            json.contains("\"power_w\":350}"),
            "the power value did not reach the payload edge: {json}"
        );
        assert!(
            !json.contains("\"power_w\":350.0"),
            "an integral reading grew a fractional part: {json}"
        );
        assert_eq!(source_keys_of(&json), SOURCE_KEYS.to_vec());
        // 0.0 is a reading, not an absence.
        let state = SourceState::new();
        assert!(state.publish(&FetchOutcome::claim(live_claim(
            vec![watts(POWER_CHANNELS[0], 0.0)],
            vec![]
        ))));
        assert_eq!(
            state.feed_input_w(),
            Some(0.0),
            "an idle machine is a measurement"
        );
        assert_eq!(
            state.snapshot_dto().power_w,
            Some(0.0),
            "a measured zero must render as 0, not null"
        );
        assert!(source_payload_json(&state.snapshot_dto()).contains("\"power_w\":0}"));
    }

    /// The ways a `live` round can carry no number — a silent node, an unclassifiable
    /// node, a whole-node absence, a channel answering in another unit, and a frame that
    /// never mentions the requested id — all refuse the sum, and none may become `0.0`.
    #[test]
    fn a_live_sample_that_gives_no_number_publishes_live_without_a_number() {
        let id = POWER_CHANNELS[0];
        let cases = [
            (
                "node_no_value",
                live_claim(vec![silent_channel(id)], vec![]),
            ),
            (
                "unknown_state",
                live_claim(vec![unclassifiable(id)], vec![]),
            ),
            ("whole node absent", live_claim(vec![], vec![id])),
            (
                "another unit",
                live_claim(vec![unit_word(id, 350.0, "kW")], vec![]),
            ),
            (
                "no such channel at all",
                live_claim(vec![watts("cpu/voltage/0/1", 1.2)], vec![]),
            ),
        ];
        for (what, claim) in cases {
            let SourceClaim::Live { total_power_w } = claim else {
                panic!("{what}: a live sample must still claim Live, got {claim:?}");
            };
            assert_eq!(
                total_power_w, None,
                "{what}: an absent channel became a number"
            );
            let state = SourceState::new();
            assert!(state.publish(&FetchOutcome::claim(claim)), "{what}");
            let dto = state.snapshot_dto();
            assert_eq!(dto.status, SourceStatus::Live, "{what}");
            assert_eq!(
                dto.power_w, None,
                "{what}: an absent channel reached the strip as a number"
            );
            assert!(
                source_payload_json(&dto).contains("\"power_w\":null"),
                "{what}: an absent power value must render as null, not disappear or become 0"
            );
            assert_eq!(state.feed_input_w(), None, "{what} reached a ladder");
        }
    }

    /// The absent list wins over a `measured` row beside it. The peer's whole-node
    /// statement and a number for the same id are two different sentences; the sum
    /// refuses rather than picking the number the panel would like.
    #[test]
    fn a_power_channel_the_sample_lists_as_absent_is_refused_even_with_a_measured_row_beside_it() {
        let id = POWER_CHANNELS[0];
        let claim = live_claim(vec![watts(id, 350.0)], vec![id]);
        let SourceClaim::Live { total_power_w } = claim else {
            panic!("a live sample still claims Live, got {claim:?}");
        };
        assert_eq!(
            total_power_w, None,
            "the absent list was ignored in favour of a measured row"
        );
        let state = SourceState::new();
        assert!(state.publish(&FetchOutcome::claim(claim)));
        let dto = state.snapshot_dto();
        assert_eq!(
            dto.status,
            SourceStatus::Live,
            "the sample's own word is still live"
        );
        assert_eq!(
            dto.power_w, None,
            "an absent channel reached the strip as a number"
        );
        assert!(source_payload_json(&dto).contains("\"power_w\":null"));
        assert_eq!(
            state.feed_input_w(),
            None,
            "an absent channel reached a ladder"
        );
    }

    /// A `measured` row is believed only when the payload's `f32` can hold it. `NaN`,
    /// both infinities and an `f64` that narrows to `inf` answer `None` (the whole sum
    /// is absent), never `inf` in the payload and never a fabricated `0`.
    #[test]
    fn a_non_finite_or_f32_overflowing_reading_publishes_live_without_watts() {
        let id = POWER_CHANNELS[0];
        for (what, value) in [
            ("NaN", f64::NAN),
            ("+inf", f64::INFINITY),
            ("-inf", f64::NEG_INFINITY),
            ("f64::MAX", f64::MAX),
            ("1e300", 1.0e300),
        ] {
            let claim = live_claim(vec![watts(id, value)], vec![]);
            let SourceClaim::Live { total_power_w } = claim else {
                panic!("{what}: a live sample must still claim Live, got {claim:?}");
            };
            assert_eq!(
                total_power_w, None,
                "{what}: a non-finite reading became a number"
            );
            let state = SourceState::new();
            assert!(state.publish(&FetchOutcome::claim(claim)));
            let dto = state.snapshot_dto();
            assert_eq!(dto.status, SourceStatus::Live, "{what}");
            assert_eq!(
                dto.power_w, None,
                "{what}: a non-finite number reached the strip"
            );
            assert!(
                !source_payload_json(&dto).contains("power_w\":inf"),
                "{what}"
            );
            assert_eq!(state.feed_input_w(), None, "{what} reached a ladder");
        }
        // The nearby finite value is still a measurement, so the refusal is about
        // representability and not about "large numbers are suspicious".
        let claim = live_claim(vec![watts(id, 1.0e30)], vec![]);
        let SourceClaim::Live { total_power_w } = claim else {
            unreachable!()
        };
        assert_eq!(
            total_power_w,
            Some(1.0e30),
            "a finite value inside f32's range was refused"
        );
    }

    /// The per-channel finiteness/narrowing guard is observable **without** the sum: the
    /// end-to-end case above eventually refuses the same values through `total.is_finite()`,
    /// so deleting either inner check would stay green there. This case calls the branch
    /// itself and keeps the two refusals apart: deleting the `f64` finiteness check turns
    /// `NaN`/infinity into `Overflow`, and deleting the `f32` narrowing check turns
    /// `f64::MAX` into `Finite(inf)` — both red.
    #[test]
    fn a_measured_number_is_narrowed_to_finite_watts_per_channel_never_published_raw() {
        for (what, value) in [
            ("NaN", f64::NAN),
            ("+inf", f64::INFINITY),
            ("-inf", f64::NEG_INFINITY),
        ] {
            assert_eq!(
                narrow_watts(value),
                NarrowedWatts::NonFinite,
                "{what} reached the payload type instead of being refused as non-finite"
            );
        }
        for (what, value) in [("f64::MAX", f64::MAX), ("1e300", 1.0e300)] {
            assert_eq!(
                narrow_watts(value),
                NarrowedWatts::Overflow,
                "{what} survived the f32 narrowing check"
            );
        }
        // The nearby finite values, including a measured zero, are still readings.
        assert_eq!(
            narrow_watts(0.0),
            NarrowedWatts::Finite(0.0),
            "an idle machine is a measurement"
        );
        assert_eq!(narrow_watts(-12.5), NarrowedWatts::Finite(-12.5));
        assert_eq!(narrow_watts(1.0e30), NarrowedWatts::Finite(1.0e30));
        assert_eq!(
            narrow_watts(f32::MAX as f64),
            NarrowedWatts::Finite(f32::MAX)
        );
    }

    /// Two rows for the one requested id cannot be arbitrated by first-match. The claim
    /// carries no number, and the same frame is refused at the line boundary with the
    /// codec's own `duplicate_key` code.
    #[test]
    fn a_sample_with_two_rows_for_the_power_channel_yields_no_watts_and_is_refused_on_the_wire() {
        let id = POWER_CHANNELS[0];
        let claim = live_claim(vec![watts(id, 100.0), watts(id, 900.0)], vec![]);
        let SourceClaim::Live { total_power_w } = claim else {
            panic!("a live sample still claims Live, got {claim:?}");
        };
        assert_eq!(
            total_power_w, None,
            "the first of two rows was published as the channel's number"
        );
        let state = SourceState::new();
        assert!(state.publish(&FetchOutcome::claim(claim)));
        assert_eq!(state.snapshot_dto().power_w, None);
        assert_eq!(state.feed_input_w(), None);

        // The same duplication, as a wire line through the production framer.
        let line = format!(
            "{{\"msg\":\"sample\",\"seq\":1,\"update_seq\":1,\"planned_tick_ms\":1000,\"status\":\"live\",\"channels\":[\
             {{\"id\":\"{id}\",\"validity\":\"node_no_value\"}},\
             {{\"id\":\"{id}\",\"validity\":\"node_no_value\"}}],\"absent_channels\":[]}}\n"
        );
        let mut pending = line.into_bytes();
        match take_line_from(&mut pending) {
            Some(RoundEvent::Message(Message::Refused(refusal))) => {
                assert_eq!(refusal.code, CODE_DUPLICATE_KEY);
                assert_eq!(refusal.class, "duplicate_key");
                assert_eq!(refusal.field, format!("channels.{id}"));
            }
            other => panic!("a duplicate channel id was not refused: {other:?}"),
        }
    }

    /// An earlier duplicate of a *different* id must not hide the power channel's second row.
    /// `duplicate_channel_id` answers "the first repeated id anywhere", which is the wrong
    /// question for a consumer asking about one id; `has_duplicate_channel_id` scans the whole
    /// list for the id named.
    #[test]
    fn a_repeated_id_elsewhere_in_the_frame_does_not_hide_a_repeated_power_channel() {
        let id = POWER_CHANNELS[0];
        let claim = live_claim(
            vec![
                silent_channel("cpu/other/0/0"),
                silent_channel("cpu/other/0/0"),
                watts(id, 350.0),
                watts(id, 900.0),
            ],
            vec![],
        );
        let SourceClaim::Live { total_power_w } = claim else {
            panic!("a live sample still claims Live, got {claim:?}");
        };
        assert_eq!(
            total_power_w, None,
            "the second power row was hidden behind another id's earlier duplicate"
        );

        let state = SourceState::new();
        assert!(state.publish(&FetchOutcome::claim(SourceClaim::Live { total_power_w })));
        assert_eq!(
            state.snapshot_dto().power_w,
            None,
            "an ambiguous power row reached the strip"
        );
        assert_eq!(
            state.feed_input_w(),
            None,
            "an ambiguous power row reached a ladder"
        );
    }

    /// The line limit is on the body, not on body + LF. `codec::decode_line` accepts a
    /// body of exactly `MAX_LINE_BYTES`; refusing it here was the LF off-by-one.
    #[test]
    fn a_body_of_exactly_the_line_limit_is_framed_and_one_byte_more_is_overlong() {
        let mut at_limit = vec![b'a'; MAX_LINE_BYTES];
        at_limit.push(b'\n');
        match take_line_from(&mut at_limit) {
            Some(RoundEvent::Message(Message::Overlong { .. })) => {
                panic!("a body of exactly MAX_LINE_BYTES was refused as overlong")
            }
            Some(_) => {}
            None => panic!("a terminated line was not framed"),
        }

        let mut over = vec![b'a'; MAX_LINE_BYTES + 1];
        over.push(b'\n');
        assert!(matches!(
            take_line_from(&mut over),
            Some(RoundEvent::Message(Message::Overlong { bytes })) if bytes == MAX_LINE_BYTES + 2
        ));

        // A full-sized buffer with no LF yet is not overlong: the next byte may be the
        // terminator that makes it the legal boundary case.
        let mut pending = vec![b'a'; MAX_LINE_BYTES];
        assert!(
            take_line_from(&mut pending).is_none(),
            "the framer refused a legal body before its LF"
        );
        pending.push(b'\n');
        assert!(!matches!(
            take_line_from(&mut pending),
            Some(RoundEvent::Message(Message::Overlong { .. }))
        ));
    }

    /// The clock is checked only when the pipe has nothing to read. A complete line
    /// already sitting in the kernel buffer at the deadline is not silence.
    #[test]
    fn a_line_already_buffered_at_the_deadline_is_read_instead_of_reported_silent() {
        let server = synthetic_pipe::start(vec![vec![synthetic_pipe::hello(1)]]);
        server.created();
        let file = match connect_pipe(&server.name, Duration::from_millis(800), RETRY_PAUSE) {
            OpenAttempt::Connected(file) => file,
            other => panic!("the synthetic pipe did not accept a client: {other:?}"),
        };
        let mut session = PipeSession::new(file);
        let waited = Instant::now();
        while bytes_available(&session.file).unwrap_or(0) == 0
            && waited.elapsed() < Duration::from_secs(2)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            bytes_available(&session.file).unwrap_or(0) > 0,
            "the server never wrote its hello"
        );
        // A deadline that is already in the past. The old order answered Silent before
        // ever peeking; the buffered hello must win.
        match session.read_event(Instant::now() - Duration::from_millis(1)) {
            RoundEvent::Message(Message::Frame(Frame::Hello(hello))) => {
                assert_eq!(hello.proto_gen, 1, "a different line was buffered");
            }
            other => panic!("a buffered line at the deadline was reported as {other:?}"),
        }
        drop(session);
        assert_eq!(server.connections(), 1, "the session was not closed");
    }

    /// A slow handshake gets its own receive budget; the sample deadline is restarted
    /// after `hello`, so a peer whose `Update()` answers inside one budget is not
    /// starved by the time the handshake took.
    #[test]
    fn a_slow_handshake_does_not_spend_the_samples_receive_budget() {
        let server = synthetic_pipe::start_scripted(vec![vec![
            (Duration::from_millis(200), synthetic_pipe::hello(1)),
            (Duration::from_millis(150), synthetic_pipe::sample(1, 88.0)),
        ]]);
        server.created();
        let mut probe = PipeSourceProbe::with_budgets(
            &server.name,
            Duration::from_millis(800),
            Duration::from_millis(300),
        );
        let state = SourceState::new();
        let outcome = pump_round(&mut probe, &state).expect("the round publishes");
        assert_eq!(
            live_watts(&outcome),
            Some(88.0),
            "the sample arrived inside its own budget after a slow hello"
        );
        assert_eq!(state.snapshot_dto().power_w, Some(88.0));
        drop(probe);
        assert_eq!(server.connections(), 1);
    }

    /// `feed_input_w` answers `None` for every word but `live`, including the words that
    /// arrive with a handshake beside them. An unusable input refuses its component; it
    /// does not drive an actuator on last round's number.
    #[test]
    fn feed_input_refuses_every_word_but_live_and_the_untried_holder_is_silent() {
        let fresh = SourceState::new();
        assert_eq!(
            fresh.feed_input_w(),
            None,
            "never tried is not a zero watt reading"
        );
        assert_eq!(fresh.snapshot_dto().status, SourceStatus::NeverTried);

        let hello = hello_of(MEASURED_HELLO);
        let arms = [
            SourceClaim::Reached,
            SourceClaim::Local(winerror_class(2, CallSite::ClientOpen).expect("has a cell")),
            SourceClaim::UnknownGeneration { proto_gen: 9 },
            SourceClaim::PeerSelfReported {
                word: PeerDriverWord::DriverMissing,
                basis: "registry_key".into(),
                reported_by: "PawnIo.IsInstalled".into(),
                self_report: true,
            },
            // Live, and still no number: the pair is refused as a pair.
            SourceClaim::Live {
                total_power_w: None,
            },
        ];
        for (index, arm) in arms.iter().enumerate() {
            let state = SourceState::new();
            assert!(state.publish(&FetchOutcome::with_hello(arm.clone(), &hello)));
            if matches!(arm, SourceClaim::Live { .. }) {
                assert_eq!(state.snapshot_dto().status, SourceStatus::Live);
            } else {
                assert_ne!(state.snapshot_dto().status, SourceStatus::Live);
            }
            assert_eq!(
                state.feed_input_w(),
                None,
                "arm {index} ({arm:?}) opened the gate"
            );
        }
    }

    /// The number and the word are written by the same assignment, so a round that says
    /// `transport` cannot leave a `live` round's watts behind for a ladder to read. The
    /// reverse order (live again with no channel) unsets it too.
    #[test]
    fn a_non_live_round_unsets_the_number_a_previous_live_round_left() {
        let state = SourceState::new();
        state.publish(&FetchOutcome::claim(live_claim(
            vec![watts(POWER_CHANNELS[0], 420.0)],
            vec![],
        )));
        assert_eq!(state.feed_input_w(), Some(420.0));
        assert_eq!(state.snapshot_dto().power_w, Some(420.0));

        state.publish(&FetchOutcome::claim(SourceClaim::Local(
            winerror_class(109, CallSite::ReadSide).expect("peer_died has a cell"),
        )));
        assert_eq!(state.snapshot_dto().status, SourceStatus::Transport);
        assert_eq!(
            state.feed_input_w(),
            None,
            "a dead peer's last watts kept driving the feed"
        );
        assert_eq!(
            state.snapshot_dto().power_w,
            None,
            "a transport round must not leave a watt reading on the strip"
        );

        state.publish(&FetchOutcome::claim(live_claim(
            vec![],
            vec![POWER_CHANNELS[0]],
        )));
        assert_eq!(state.snapshot_dto().status, SourceStatus::Live);
        assert_eq!(
            state.feed_input_w(),
            None,
            "the live word came back without its number"
        );
        assert_eq!(
            state.snapshot_dto().power_w,
            None,
            "the live word came back without its number"
        );
    }

    /// The freshness gate at the holder, on both sides of the owner's 2500 ms: a `live`
    /// read still inside the bound feeds the ladder, one past it carries no component
    /// this frame — and the age `source.age_ms` shows is the very number the gate
    /// judged, so an operator reading "2 501 ms" beside a refused feed is looking at one
    /// fact, not two coincidences.
    #[test]
    fn a_live_read_past_the_bound_carries_no_component_and_the_panel_says_the_same_age() {
        let aged = SourceState::new();
        assert!(aged.publish(&FetchOutcome::claim(live_claim(
            vec![watts(POWER_CHANNELS[0], 350.0)],
            vec![],
        ))));
        assert_eq!(
            aged.feed_input_w(),
            Some(350.0),
            "a freshly read live pair feeds the ladder"
        );

        // Just under, and exactly on the bound: the bound is inclusive.
        for age in [FEED_INPUT_MAX_AGE_MS - 1, FEED_INPUT_MAX_AGE_MS] {
            aged.pin_reported_age_for_tests(age);
            assert_eq!(
                aged.feed_input_w(),
                Some(350.0),
                "a {age} ms old read, inside the bound, was refused"
            );
        }

        // One millisecond over: this frame carries no feed-forward component at all.
        aged.pin_reported_age_for_tests(FEED_INPUT_MAX_AGE_MS + 1);
        assert_eq!(
            aged.feed_input_w(),
            None,
            "a live read one millisecond past the bound still opened the gate"
        );
        let shown = aged.snapshot_dto();
        assert_eq!(
            shown.status,
            SourceStatus::Live,
            "the word is the peer's, not this host's guess"
        );
        assert_eq!(
            shown.age_ms,
            Some(FEED_INPUT_MAX_AGE_MS + 1),
            "the gate refused an age the panel does not render: {shown:?}"
        );
        assert_eq!(
            shown.power_w,
            Some(350.0),
            "the strip still shows the last measured watts beside the age; it is the age that marks them stale"
        );

        // And the seam cannot be used to fake a read: a holder nobody published to has
        // no age to judge, pinned or not.
        let never_read = SourceState::new();
        never_read.pin_reported_age_for_tests(0);
        assert_eq!(
            never_read.snapshot_dto().age_ms,
            None,
            "a pin invented a read"
        );
        assert_eq!(never_read.feed_input_w(), None);
    }

    /// The predicate on its own, including the two shapes a clock can hand it that are
    /// not ages: a never-stamped holder (`None`) and the two ends of the bound. `None`
    /// is refused — absence is never a freshness claim.
    #[test]
    fn the_freshness_predicate_judges_the_bound_and_not_a_number_of_its_own() {
        assert_eq!(
            FEED_INPUT_MAX_AGE_MS, 2500,
            "the owner's ruling was 阈值 2500"
        );
        assert_eq!(
            SOURCE_STALE_MS, FEED_INPUT_MAX_AGE_MS,
            "the strip's bound is the feed's, not a second number"
        );
        assert!(
            !feed_carries_component_this_frame(None),
            "an unstamped read vouches for nothing"
        );
        assert!(feed_carries_component_this_frame(Some(0)));
        assert!(feed_carries_component_this_frame(Some(
            FEED_INPUT_MAX_AGE_MS - 1
        )));
        assert!(feed_carries_component_this_frame(Some(
            FEED_INPUT_MAX_AGE_MS
        )));
        assert!(!feed_carries_component_this_frame(Some(
            FEED_INPUT_MAX_AGE_MS + 1
        )));
        assert!(!feed_carries_component_this_frame(Some(u64::MAX)));
        // The strip's predicate is the same rule under its display name; a `None` age is
        // never "current", and the bound is inclusive exactly like the feed gate.
        assert!(!source_is_current(None));
        assert!(source_is_current(Some(0)));
        assert!(source_is_current(Some(SOURCE_STALE_MS)));
        assert!(!source_is_current(Some(SOURCE_STALE_MS + 1)));
        assert!(!source_is_current(Some(u64::MAX)));
    }

    /// One live `sample` in the peer's NDJSON dialect, decoded by the same strict codec the
    /// production probe uses. This is the end-to-end parse the pipeline depends on: a line that
    /// the codec refuses would leave the source cell on its previous word, so the assertion is
    /// about the decoder and the claim arm together, not about a hand-built struct.
    const LIVE_SAMPLE_LINE: &str = r#"{"msg":"sample","seq":1,"update_seq":1,"tick_ms":1000,"planned_tick_ms":1000,"status":"live","channels":[{"id":"cpu/power/0/0","validity":"measured","value":42.0,"unit":"w","from_update_seq":1}],"absent_channels":[]}"#;

    #[test]
    fn a_live_sample_line_decodes_to_the_live_claim_with_its_power() {
        let frame = match codec::decode_line(LIVE_SAMPLE_LINE) {
            Decoded::Frame(frame) => frame,
            other => panic!("the live sample line did not decode: {other:?}"),
        };
        assert!(
            matches!(frame, Frame::Sample(_)),
            "the line decoded as {frame:?}"
        );
        // The channel's own semantics, read off the decoded frame rather than assumed:
        // the id is the one the sidecar requests (`Program.cs::ReadOnce`), the unit word
        // is the peer's lowercase watt (`LhmTreeWalker`: SensorType.Power), and the value
        // is believed as measured, with the update sequence it came from.
        let Frame::Sample(ref decoded) = frame else {
            unreachable!()
        };
        match decoded.reading(POWER_CHANNELS[0]) {
            Some(Reading::Measured {
                value,
                unit,
                from_update_seq,
            }) => {
                assert_eq!(*value, 42.0, "the one power channel's value did not decode");
                assert_eq!(unit, "w", "the peer's watt spelling moved");
                assert_eq!(
                    *from_update_seq, decoded.update_seq,
                    "the reading and its update round drifted apart"
                );
            }
            other => panic!("the live sample's power channel decoded as {other:?}"),
        }
        let claim = claim_of(&Message::Frame(frame)).expect("a live sample states availability");
        match claim {
            SourceClaim::Live { total_power_w } => {
                assert_eq!(
                    total_power_w,
                    Some(42.0),
                    "the one power channel must reach the live claim"
                );
            }
            other => panic!("a live sample projected as {other:?}"),
        }
    }

    /// Silence ages the last received value until the feed gate excludes it.
    #[test]
    fn a_silent_round_keeps_the_word_and_only_the_age_says_it_is_expired() {
        let state = SourceState::new();
        assert!(state.publish(&FetchOutcome::claim(SourceClaim::Live {
            total_power_w: Some(300.0),
        })));
        let fresh = state.snapshot_dto();
        assert_eq!(fresh.status, SourceStatus::Live);
        assert_eq!(fresh.detail, None);
        assert_eq!(fresh.power_w, Some(300.0));
        assert!(
            source_is_current(fresh.age_ms),
            "a just-read sample must be current"
        );
        assert_eq!(state.feed_input_w(), Some(300.0));

        // A round that says nothing (the old kept-session shape) publishes nothing, so neither
        // the word nor the number moves; only the age does.
        assert!(
            !state.publish(&FetchOutcome::claim(SourceClaim::Silent)),
            "silence publishes nothing"
        );
        let after_silence = state.snapshot_dto();
        assert_eq!(
            after_silence.status,
            SourceStatus::Live,
            "silence rewrote the peer's word"
        );
        assert_eq!(after_silence.detail, None);
        assert_eq!(
            after_silence.power_w,
            Some(300.0),
            "silence erased a number it did not measure"
        );

        state.pin_reported_age_for_tests(SOURCE_STALE_MS + 1);
        let expired = state.snapshot_dto();
        assert_eq!(
            expired.status,
            SourceStatus::Live,
            "expiry is not a new status word"
        );
        assert_eq!(
            expired.age_ms,
            Some(SOURCE_STALE_MS + 1),
            "the age is the only expiry signal the payload carries"
        );
        assert_eq!(
            expired.power_w,
            Some(300.0),
            "the strip decides staleness from the age, not by deleting the value"
        );
        assert!(!source_is_current(expired.age_ms));
        assert_eq!(
            state.feed_input_w(),
            None,
            "an aged live read must not feed a component"
        );
        let json = source_payload_json(&expired);
        assert_eq!(
            source_keys_of(&json),
            SOURCE_KEYS.to_vec(),
            "expiry grew the keys"
        );
        assert!(
            !json.contains("stale"),
            "a stale flag is not part of the source shape: {json}"
        );
    }

    /// The retry cadence stays within the fixed freshness bound.
    #[test]
    fn the_bound_is_priced_against_the_pumps_own_round_period() {
        assert_eq!(
            PUMP_QUIET_ROUND_MS,
            RECV_BUDGET.as_millis() as u64 + PUMP_QUIET_WAIT.as_millis() as u64,
            "the round period must be the sum of the two budgets, not a literal"
        );
        assert_eq!(
            PUMP_QUIET_ROUND_MS, 450,
            "the healthy round this bound was priced against moved"
        );
        assert!(
            FEED_INPUT_MAX_AGE_MS >= 4 * PUMP_QUIET_ROUND_MS,
            "the bound fell under four healthy rounds: {} vs {} × 4",
            FEED_INPUT_MAX_AGE_MS,
            PUMP_QUIET_ROUND_MS
        );
        assert!(
            FEED_INPUT_MAX_AGE_MS < 6 * PUMP_QUIET_ROUND_MS,
            "the bound drifted past ≈5.5 rounds and is now a staleness window nobody re-fetches in: \
             {} vs {} × 6",
            FEED_INPUT_MAX_AGE_MS,
            PUMP_QUIET_ROUND_MS
        );
    }

    /// A round that publishes nothing (`Silent`, `Unclaimed`, `NotAttempted`) publishes
    /// nothing at all — it neither rewrites the word nor clears a number, because
    /// "publishes nothing" has to mean both halves or the feed would inherit a value from
    /// a round that denied saying anything.
    #[test]
    fn a_round_that_publishes_nothing_moves_neither_the_word_nor_the_number() {
        let state = SourceState::new();
        state.publish(&FetchOutcome::claim(live_claim(
            vec![watts(POWER_CHANNELS[0], 300.0)],
            vec![],
        )));
        for arm in [
            SourceClaim::Silent,
            SourceClaim::Unclaimed,
            SourceClaim::NotAttempted,
        ] {
            assert!(
                !state.publish(&FetchOutcome::claim(arm.clone())),
                "{arm:?} must publish nothing"
            );
            assert_eq!(
                state.snapshot_dto().status,
                SourceStatus::Live,
                "{arm:?} rewrote the word"
            );
            assert_eq!(
                state.feed_input_w(),
                Some(300.0),
                "{arm:?} moved the number"
            );
        }
    }

    // ---------------------------------------------------------------------------
    // A-1: the fetch thread must not busy-spin. A round that publishes nothing used to
    // `continue` straight back into `fetch`, so a session whose pipe never opened — or a
    // probe that kept claiming `Unclaimed` — burned a whole core with zero output. These
    // two cases pin the replacement: every round parks, the two nothing-published classes
    // park at two different rates, and the one class that can never differ again ends the
    // loop. Both are clock-free because `run_pump` takes the parking as an argument.
    // ---------------------------------------------------------------------------

    /// A probe with no pipe, no thread and no clock: it answers a scripted list of arms
    /// in order, counts being asked, and answers `NotAttempted` once the script runs out.
    /// That tail is deliberate — it is the one arm [`pace_of`] retires on, so a loop
    /// driven by this probe terminates instead of hanging the harness.
    struct ScriptedProbe {
        script: Vec<SourceClaim>,
        asked: usize,
        calls: Arc<AtomicUsize>,
    }

    impl ScriptedProbe {
        fn new(script: Vec<SourceClaim>) -> (Self, Arc<AtomicUsize>) {
            let calls = Arc::new(AtomicUsize::new(0));
            (
                ScriptedProbe {
                    script,
                    asked: 0,
                    calls: Arc::clone(&calls),
                },
                calls,
            )
        }
    }

    impl SourceProbe for ScriptedProbe {
        fn fetch(&mut self) -> FetchOutcome {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let arm = self
                .script
                .get(self.asked)
                .cloned()
                .unwrap_or(SourceClaim::NotAttempted);
            self.asked += 1;
            FetchOutcome::claim(arm)
        }
    }

    #[test]
    fn a_round_that_publishes_nothing_earns_a_bounded_wait_never_a_spin() {
        // The three classes, read off the claim alone.
        assert_eq!(
            pace_of(&FetchOutcome::claim(SourceClaim::Silent)),
            PumpPace::Wait(PUMP_QUIET_WAIT),
            "a live session with nothing new this beat is the quiet-but-healthy class"
        );
        assert_eq!(
            pace_of(&FetchOutcome::claim(SourceClaim::Reached)),
            PumpPace::Wait(PUMP_QUIET_WAIT),
            "a round that published also parks at the panel rate"
        );
        assert_eq!(
            pace_of(&FetchOutcome::claim(SourceClaim::Local(
                winerror_class(2, CallSite::ClientOpen).expect("has a cell"),
            ))),
            PumpPace::Wait(PUMP_QUIET_WAIT),
            "a transport word is a live answer, not a dead session"
        );
        assert_eq!(
            pace_of(&FetchOutcome::claim(SourceClaim::Unclaimed)),
            PumpPace::Wait(PUMP_BACKOFF_WAIT),
            "the reader stopped / the OS refused the reader / a framing violation: retry, but not at the healthy rate"
        );
        assert_eq!(
            pace_of(&FetchOutcome::claim(SourceClaim::NotAttempted)),
            PumpPace::Retire,
            "a name the kernel was never told about cannot become one inside this session"
        );

        // Both intervals are borrowed, not invented: 50 ms is `bypass-pipe`'s own retry
        // pause (and the panel's re-read period), 500 ms is the frozen heartbeat period
        // (`dto::HEARTBEAT_EXPECTED_MS`, the ported `serial_link::HEARTBEAT_MS`).
        assert_eq!(
            PUMP_QUIET_WAIT, RETRY_PAUSE,
            "quiet 档 = pipe 自己的重试间隔"
        );
        assert_eq!(
            PUMP_BACKOFF_WAIT,
            Duration::from_millis(crate::dto::HEARTBEAT_EXPECTED_MS)
        );
        assert!(
            PUMP_QUIET_WAIT > Duration::ZERO && PUMP_BACKOFF_WAIT > Duration::ZERO,
            "a zero wait is the spin"
        );
        assert!(
            PUMP_BACKOFF_WAIT > PUMP_QUIET_WAIT,
            "the dead-session class must not retry at the healthy rate"
        );
        // And neither can push a state change past the freshness window this host
        // already renders: the quiet case is `recv`'s own budget plus the pause, the
        // backed-off case is the pause alone.
        assert!(
            RECV_BUDGET + PUMP_QUIET_WAIT <= Duration::from_millis(LINK_STALE_MS / 2),
            "the quiet loop can delay a word past half of the link staleness window"
        );
        assert!(
            PUMP_BACKOFF_WAIT < Duration::from_millis(LINK_STALE_MS),
            "the backed-off loop can delay a word past the link staleness window"
        );
    }

    #[test]
    fn the_pump_loop_parks_every_round_and_stops_on_a_session_that_cannot_change() {
        // The A-1 shape itself: twenty rounds that publish nothing at all. Before the fix
        // this loop re-fetched with no wait between rounds; here every round hands back a
        // wait and `run_pump` takes it.
        let state = SourceState::new();
        let (mut probe, calls) = ScriptedProbe::new(vec![SourceClaim::Unclaimed; 20]);
        let mut parked: Vec<Duration> = Vec::new();
        let ended = run_pump(&state, &mut probe, &mut |wait| {
            assert!(
                parked.len() < 64,
                "the pump would not stop; it parked {:?} times",
                parked.len()
            );
            parked.push(wait);
        });
        assert_eq!(
            ended,
            PumpPace::Retire,
            "the loop ends only on the retire pace"
        );
        assert_eq!(
            parked.len(),
            20,
            "one park per nothing-published round, none skipped"
        );
        assert!(
            parked.iter().all(|wait| *wait == PUMP_BACKOFF_WAIT),
            "the dead-session class parked at the wrong rate: {parked:?}"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            21,
            "twenty scripted rounds plus the retiring one"
        );
        assert_eq!(
            state.snapshot_dto(),
            SourceDto::default(),
            "parking is not publishing: the publish rule is untouched"
        );
        let total = parked
            .iter()
            .copied()
            .fold(Duration::ZERO, |sum, wait| sum + wait);
        assert!(
            total >= Duration::from_millis(500),
            "the unbounded `continue` version of this body parked nothing: {total:?}"
        );

        // The mixed session through the same body: two silent beats, a `live` round
        // carrying a number, one refused claim, then the script's retiring tail. Each
        // round parks its own class, and the `live` word still reaches the feed gate.
        let mixed = SourceState::new();
        let (mut probe, mixed_calls) = ScriptedProbe::new(vec![
            SourceClaim::Silent,
            SourceClaim::Silent,
            SourceClaim::Live {
                total_power_w: Some(120.0),
            },
            SourceClaim::Unclaimed,
        ]);
        let mut waits: Vec<Duration> = Vec::new();
        assert_eq!(
            run_pump(&mixed, &mut probe, &mut |wait| {
                assert!(waits.len() < 64, "the mixed loop would not stop");
                waits.push(wait);
            }),
            PumpPace::Retire
        );
        assert_eq!(
            mixed_calls.load(Ordering::SeqCst),
            5,
            "four scripted rounds plus the retiring one"
        );
        assert_eq!(waits.len(), 4, "one park per round");
        // The three healthy classes hold the full cadence even though the scripted probe
        // answers instantly. The
        // dead-session class keeps its longer 500 ms backoff.
        for wait in &waits[..3] {
            assert!(
                *wait > PUMP_QUIET_WAIT,
                "a rapid round did not hold the 450 ms cadence: {wait:?}"
            );
            assert!(
                *wait <= Duration::from_millis(PUMP_QUIET_ROUND_MS),
                "a rapid round held past the round period: {wait:?}"
            );
            assert!(
                *wait >= Duration::from_millis(PUMP_QUIET_ROUND_MS - 50),
                "a rapid round lost its cadence hold (slow test host?): {wait:?}"
            );
        }
        assert_eq!(
            waits[3], PUMP_BACKOFF_WAIT,
            "the dead-session class must keep its own wait"
        );
        assert_eq!(mixed.snapshot_dto().status, SourceStatus::Live);
        assert_eq!(
            mixed.feed_input_w(),
            Some(120.0),
            "the paced loop still published the live round"
        );
    }

    // ---------------------------------------------------------------------------
    // One Windows pipe instance, with a script of NDJSON lines per connection.
    mod synthetic_pipe {
        use std::ffi::c_void;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::mpsc::{self, Receiver, Sender};
        use std::time::Duration;

        const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
        const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
        const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
        const PIPE_WAIT: u32 = 0x0000_0000;
        const ERROR_PIPE_CONNECTED: u32 = 535;
        const INVALID_HANDLE: *mut c_void = -1_isize as *mut c_void;
        const ROUND_DEADLINE: Duration = Duration::from_secs(2);

        static NEXT: AtomicU64 = AtomicU64::new(0);

        unsafe extern "system" {
            #[link_name = "CreateNamedPipeW"]
            fn create_named_pipe_w(
                name: *const u16,
                open_mode: u32,
                pipe_mode: u32,
                max_instances: u32,
                out_buffer_size: u32,
                in_buffer_size: u32,
                default_timeout: u32,
                security_attributes: *mut c_void,
            ) -> *mut c_void;
            #[link_name = "ConnectNamedPipe"]
            fn connect_named_pipe(pipe: *mut c_void, overlapped: *mut c_void) -> i32;
            #[link_name = "WriteFile"]
            fn write_file(
                pipe: *mut c_void,
                buffer: *const u8,
                bytes_to_write: u32,
                bytes_written: *mut u32,
                overlapped: *mut c_void,
            ) -> i32;
            #[link_name = "FlushFileBuffers"]
            fn flush_file_buffers(pipe: *mut c_void) -> i32;
            #[link_name = "ReadFile"]
            fn read_file(
                pipe: *mut c_void,
                buffer: *mut u8,
                bytes_to_read: u32,
                bytes_read: *mut u32,
                overlapped: *mut c_void,
            ) -> i32;
            #[link_name = "DisconnectNamedPipe"]
            fn disconnect_named_pipe(pipe: *mut c_void) -> i32;
            #[link_name = "CloseHandle"]
            fn close_handle(handle: *mut c_void) -> i32;
            #[link_name = "GetLastError"]
            fn get_last_error() -> u32;
        }

        /// One scripted connection: the lines are written verbatim, each already ending in
        /// `\n`, and then the server blocks until the client closes, as `ServeLoop` does.
        pub(super) struct Server {
            pub name: String,
            pub ready: Receiver<Result<(), u32>>,
            pub served: Receiver<usize>,
        }

        /// A handshake in the peer's own NDJSON dialect. The version names the connection
        /// number so a test can tell which round's handshake it received.
        pub(super) fn hello(index: i64) -> String {
            format!(
                "{{\"msg\":\"hello\",\"proto_gen\":1,\"lib_version\":\"0.0.0-synth-{index}\",\"lib_version_basis\":\"no_version_fact\",\"driver_installed\":{{\"state\":\"no_producer\",\"basis\":\"synthetic\",\"reported_by\":\"synthetic\",\"self_report\":true}},\"driver_loaded\":{{\"state\":\"no_producer\",\"basis\":\"synthetic\",\"reported_by\":\"synthetic\",\"self_report\":true}},\"identity\":\"unverified\",\"transport_connected\":true}}\n"
            )
        }

        /// A live sample carrying one measured `cpu/power/0/0` in the peer's unit word.
        pub(super) fn sample(index: i64, watts: f64) -> String {
            format!(
                "{{\"msg\":\"sample\",\"seq\":{index},\"update_seq\":{index},\"tick_ms\":1000,\"planned_tick_ms\":1000,\"status\":\"live\",\"channels\":[{{\"id\":\"cpu/power/0/0\",\"validity\":\"measured\",\"value\":{watts},\"unit\":\"w\",\"from_update_seq\":{index}}}],\"absent_channels\":[]}}\n"
            )
        }

        /// A non-live sample: no channels, the peer's own status word, and its detail
        /// word when the frame carries one (`None` omits the key entirely).
        pub(super) fn sample_with_status(index: i64, status: &str, detail: Option<&str>) -> String {
            let detail = detail
                .map(|word| format!(",\"detail\":\"{word}\""))
                .unwrap_or_default();
            format!(
                "{{\"msg\":\"sample\",\"seq\":{index},\"update_seq\":{index},\"tick_ms\":1000,\"planned_tick_ms\":1000,\"status\":\"{status}\"{detail},\"channels\":[],\"absent_channels\":[]}}\n"
            )
        }

        pub(super) fn live_round(index: i64, watts: f64) -> Vec<String> {
            vec![hello(index), sample(index, watts)]
        }

        pub(super) fn start(rounds: Vec<Vec<String>>) -> Server {
            let scripted = rounds
                .into_iter()
                .map(|lines| {
                    lines
                        .into_iter()
                        .map(|line| (Duration::ZERO, line))
                        .collect()
                })
                .collect();
            start_scripted(scripted)
        }

        /// The same server with a pause before each line, so a test can make the
        /// handshake and the sample arrive in two different receive budgets.
        pub(super) fn start_scripted(rounds: Vec<Vec<(Duration, String)>>) -> Server {
            start_with_disconnect(rounds, false)
        }

        pub(super) fn start_with_disconnect(
            rounds: Vec<Vec<(Duration, String)>>,
            close_after_write: bool,
        ) -> Server {
            let name = format!(
                "hwcc-rev2-synth-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let (ready_sender, ready) = mpsc::channel::<Result<(), u32>>();
            let (served_sender, served) = mpsc::channel::<usize>();
            let server_name = name.clone();
            std::thread::Builder::new()
                .name(format!("synth-pipe-{name}"))
                .spawn(move || {
                    serve(
                        &server_name,
                        &rounds,
                        close_after_write,
                        ready_sender,
                        served_sender,
                    )
                })
                .expect("the synthetic pipe server thread must start");
            Server {
                name,
                ready,
                served,
            }
        }

        fn serve(
            name: &str,
            rounds: &[Vec<(Duration, String)>],
            close_after_write: bool,
            ready: Sender<Result<(), u32>>,
            served: Sender<usize>,
        ) {
            let path: Vec<u16> = format!("\\\\.\\pipe\\{name}")
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let handle = unsafe {
                create_named_pipe_w(
                    path.as_ptr(),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    1,
                    4096,
                    4096,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE || handle.is_null() {
                let _ = ready.send(Err(unsafe { get_last_error() }));
                return;
            }
            let _ = ready.send(Ok(()));

            let mut accepted = 0usize;
            'connections: for lines in rounds {
                let connected = unsafe { connect_named_pipe(handle, std::ptr::null_mut()) };
                if connected == 0 {
                    let code = unsafe { get_last_error() };
                    // 535 is "a client was already attached when ConnectNamedPipe ran".
                    if code != ERROR_PIPE_CONNECTED {
                        break;
                    }
                }
                for (delay, line) in lines {
                    if !delay.is_zero() {
                        std::thread::sleep(*delay);
                    }
                    let mut written = 0u32;
                    let ok = unsafe {
                        write_file(
                            handle,
                            line.as_ptr(),
                            line.len() as u32,
                            &mut written,
                            std::ptr::null_mut(),
                        )
                    };
                    if ok == 0 || written as usize != line.len() {
                        break 'connections;
                    }
                }
                unsafe {
                    flush_file_buffers(handle);
                }
                if !close_after_write {
                    let mut byte = 0u8;
                    let mut read = 0u32;
                    unsafe {
                        read_file(handle, &mut byte, 1, &mut read, std::ptr::null_mut());
                    }
                }
                unsafe {
                    disconnect_named_pipe(handle);
                }
                accepted += 1;
            }
            unsafe {
                close_handle(handle);
            }
            let _ = served.send(accepted);
        }

        impl Server {
            pub(super) fn created(&self) -> &Self {
                match self.ready.recv_timeout(ROUND_DEADLINE) {
                    Ok(Ok(())) => self,
                    Ok(Err(code)) => {
                        panic!("the synthetic pipe could not be created: win32 {code}")
                    }
                    Err(error) => panic!("the synthetic pipe never announced itself: {error}"),
                }
            }

            pub(super) fn connections(&self) -> usize {
                self.served
                    .recv_timeout(ROUND_DEADLINE)
                    .unwrap_or_else(|error| panic!("the synthetic server never finished: {error}"))
            }
        }
    }

    fn live_watts(outcome: &FetchOutcome) -> Option<f32> {
        match &outcome.claim {
            SourceClaim::Live { total_power_w } => *total_power_w,
            other => panic!("expected a live claim, got {other:?}"),
        }
    }

    /// This round owns its handle, so it restates `Pipe::connect`'s four outcome arms. The
    /// restatement is not a second judge: both clients answer the same arm, with the same
    /// attempt count, for the two shapes that need no server — an absent instance whose
    /// budget ran out, and a string that is not a pipe name at all.
    #[test]
    fn the_round_clients_connect_arms_are_the_pipe_crates_arms() {
        let absent = "qoder-m2-2b-never-created-zz";
        match (
            connect_pipe(absent, Duration::ZERO, RETRY_PAUSE),
            Pipe::connect(absent, Duration::ZERO, RETRY_PAUSE),
        ) {
            (
                OpenAttempt::BudgetExhausted {
                    last_code: ours,
                    attempts: our_attempts,
                },
                ConnectAttempt::BudgetExhausted {
                    last_code: theirs,
                    attempts: their_attempts,
                },
            ) => {
                assert_eq!(
                    (ours, our_attempts),
                    (theirs, their_attempts),
                    "the two budget arms drifted"
                );
                assert_eq!(
                    ours, ERROR_FILE_NOT_FOUND,
                    "a zero budget must surface the kernel's own code"
                );
            }
            (ours, theirs) => panic!("the two connect clients disagree: {ours:?} vs {theirs:?}"),
        }
        assert!(
            matches!(
                connect_pipe("not\\a\\name", Duration::ZERO, RETRY_PAUSE),
                OpenAttempt::Unclassed {
                    code: 0,
                    attempts: 0
                }
            ),
            "a name the kernel was never told about must not look like a win32 code"
        );
    }

    #[test]
    fn a_connected_but_silent_peer_ends_the_round_at_the_budget_and_is_closed() {
        let server = synthetic_pipe::start(vec![Vec::new(), synthetic_pipe::live_round(2, 55.0)]);
        server.created();
        let mut probe = PipeSourceProbe::with_budgets(
            &server.name,
            Duration::from_millis(800),
            Duration::from_millis(120),
        );
        let state = SourceState::new();

        let began = Instant::now();
        assert!(
            pump_round(&mut probe, &state).is_none(),
            "a connection that says nothing has nothing to publish"
        );
        assert!(
            began.elapsed() < Duration::from_secs(1),
            "a silent peer held the round past its receive budget: {:?}",
            began.elapsed()
        );
        assert_eq!(
            state.snapshot_dto().status,
            SourceStatus::NeverTried,
            "silence is not a word; the holder stays on the only word that claims nothing"
        );
        assert_eq!(state.snapshot_dto().power_w, None);

        // The silent connection was closed too, so the next round can ask again.
        let second = pump_round(&mut probe, &state).expect("the second round publishes");
        assert_eq!(
            live_watts(&second),
            Some(55.0),
            "the silent round left the handle open"
        );
        drop(probe);
        assert_eq!(server.connections(), 2);
    }

    #[test]
    fn a_disconnected_peer_reauthenticates_and_a_cached_sample_cannot_restore_feed() {
        let server = synthetic_pipe::start_with_disconnect(
            vec![
                vec![
                    (Duration::ZERO, synthetic_pipe::hello(1)),
                    (Duration::ZERO, synthetic_pipe::sample(10, 73.0)),
                ],
                vec![
                    (Duration::ZERO, synthetic_pipe::hello(2)),
                    (Duration::ZERO, synthetic_pipe::sample(10, 73.0)),
                    (Duration::ZERO, synthetic_pipe::sample(11, 75.0)),
                ],
            ],
            true,
        );
        server.created();
        let mut probe = PipeSourceProbe::with_budgets(
            &server.name,
            Duration::from_millis(800),
            Duration::from_millis(300),
        );
        let state = SourceState::new();
        pump_round(&mut probe, &state);
        assert_eq!(state.feed_input_w(), Some(73.0));
        pump_round(&mut probe, &state);
        assert_eq!(state.snapshot_dto().detail, Some(SourceDetail::PeerDied));
        assert_eq!(state.feed_input_w(), None);
        assert!(pump_round(&mut probe, &state).is_none());
        assert_eq!(state.feed_input_w(), None);
        pump_round(&mut probe, &state);
        assert_eq!(state.feed_input_w(), Some(75.0));
        drop(probe);
        assert_eq!(server.connections(), 2);
    }

    #[test]
    fn untrusted_server_cannot_publish_a_handshake_or_drive_feed() {
        let server = synthetic_pipe::start(vec![synthetic_pipe::live_round(1, 95.0)]);
        server.created();
        let expected_dir = tempfile::tempdir().unwrap();
        let expected = expected_dir.path().join("sidecar-lhm.exe");
        std::fs::write(&expected, []).unwrap();
        let mut probe = PipeSourceProbe::new(server.name.clone());
        probe.trust = PeerTrust::Sidecar(Some(expected));
        let state = SourceState::new();
        state.publish(&FetchOutcome::claim(SourceClaim::Live {
            total_power_w: Some(80.0),
        }));
        pump_round(&mut probe, &state);
        let dto = state.snapshot_dto();
        assert_eq!(
            (dto.status, dto.detail),
            (SourceStatus::Transport, Some(SourceDetail::OpenRefused))
        );
        assert_eq!(dto.proto_generation, None);
        assert_eq!(state.feed_input_w(), None);
    }

    #[test]
    fn heat_catalog_retains_ids_and_distinguishes_transport_from_empty_live() {
        let state = SourceState::new();
        assert_eq!(
            state.heat_snapshot(Instant::now()).source_status,
            "never_tried"
        );
        let id = "heat/gpu_temperature/gpu-nvidia/0/0";
        let now = Instant::now();
        state.publish(&FetchOutcome {
            claim: SourceClaim::Live {
                total_power_w: None,
            },
            hello: None,
            heat_channels: Some(vec![HeatChannel {
                id: id.into(),
                display_name: Some("GPU · Core".into()),
                physical_device_id: None,
                value: Some(54.0),
                unit: "c",
                validity: "measured",
            }]),
        });
        let live = state.heat_snapshot(now + Duration::from_millis(10));
        assert_eq!(live.source_status, "live");
        assert_eq!(live.reading(id), Some(54.0));
        let stale = state.heat_snapshot(now + Duration::from_millis(2600));
        assert_eq!(stale.channels[0].validity, "stale");
        assert_eq!(stale.reading(id), None);
        state.publish(&FetchOutcome::claim(SourceClaim::PeerSample {
            status: PeerStatus::Transport,
            detail: Some(PeerDetail::PeerAbsent),
        }));
        let disconnected = state.heat_snapshot(now + Duration::from_millis(2700));
        assert_eq!(disconnected.source_status, "transport");
        assert_eq!(disconnected.channels[0].id, id);
        assert_eq!(
            disconnected.channels[0].display_name.as_deref(),
            Some("GPU · Core")
        );
        assert_eq!(disconnected.reading(id), None);
    }

    #[test]
    fn heat_names_follow_the_pipe_connection_and_stay_out_of_recordings() {
        let id = "heat/cpu_power/intelcpu/0/0";
        let name = "水冷 CPU · CPU Package";
        let diag = serde_json::json!({
            "msg": "diag", "diag_id": "heat_names", "code_space": "protocol", "code": 0,
            "text": serde_json::json!({ (id): name }).to_string(), "emitted_once": true,
        });
        let sample = |index| synthetic_pipe::sample(index, 92.0).replace("cpu/power/0/0", id);
        let server = synthetic_pipe::start_with_disconnect(
            vec![
                vec![
                    (Duration::ZERO, synthetic_pipe::hello(1)),
                    (Duration::ZERO, format!("{diag}\n")),
                    (Duration::ZERO, sample(1)),
                    (Duration::ZERO, sample(2)),
                ],
                vec![
                    (Duration::ZERO, synthetic_pipe::hello(2)),
                    (Duration::ZERO, sample(3)),
                ],
            ],
            true,
        );
        server.created();
        let mut probe = PipeSourceProbe::with_budgets(
            &server.name,
            Duration::from_millis(800),
            Duration::from_millis(300),
        );
        let state = SourceState::new();
        for _ in 0..2 {
            pump_round(&mut probe, &state);
            let snapshot = state.heat_snapshot(Instant::now());
            assert_eq!(snapshot.reading(id), Some(92.0));
            assert_eq!(snapshot.channels[0].display_name.as_deref(), Some(name));
            assert!(!serde_json::to_string(&snapshot).unwrap().contains(name));
        }
        pump_round(&mut probe, &state);
        pump_round(&mut probe, &state);
        let snapshot = state.heat_snapshot(Instant::now());
        assert_eq!(snapshot.reading(id), Some(92.0));
        assert!(snapshot.channels[0].display_name.is_none());
    }

    #[test]
    fn successive_samples_use_one_connection_and_repeated_updates_do_not_refresh_age() {
        let server = synthetic_pipe::start(vec![vec![
            synthetic_pipe::hello(1),
            synthetic_pipe::sample(1, 101.0),
            synthetic_pipe::sample(1, 101.0),
            synthetic_pipe::sample(2, 102.0),
        ]]);
        server.created();
        let mut probe = PipeSourceProbe::with_budgets(
            &server.name,
            Duration::from_millis(100),
            Duration::from_millis(100),
        );
        let state = SourceState::new();
        assert_eq!(
            live_watts(&pump_round(&mut probe, &state).unwrap()),
            Some(101.0)
        );
        let stamped = Instant::now() - Duration::from_millis(FEED_INPUT_MAX_AGE_MS + 1);
        state.lock().last_read_at = Some(stamped);
        assert!(pump_round(&mut probe, &state).is_none());
        assert_eq!(state.lock().last_read_at, Some(stamped));
        assert_eq!(state.feed_input_w(), None);
        assert_eq!(
            live_watts(&pump_round(&mut probe, &state).unwrap()),
            Some(102.0)
        );
        assert_eq!(state.feed_input_w(), Some(102.0));
        drop(probe);
        assert_eq!(server.connections(), 1);
    }

    #[test]
    fn a_handshake_without_an_immediate_sample_keeps_its_connection() {
        let server = synthetic_pipe::start_scripted(vec![vec![
            (Duration::ZERO, synthetic_pipe::hello(1)),
            (Duration::from_millis(350), synthetic_pipe::sample(1, 77.0)),
        ]]);
        server.created();
        let mut probe = PipeSourceProbe::with_budgets(
            &server.name,
            Duration::from_millis(800),
            Duration::from_millis(250),
        );
        let state = SourceState::new();

        let first = pump_round(&mut probe, &state).expect("a handshake is a publishable claim");
        assert!(
            matches!(first.claim, SourceClaim::Reached),
            "a connection with no sample must stay on the handshake word, got {:?}",
            first.claim
        );
        // The measured shape of the bug: the peer answered `hello` (transport_connected,
        // ring0 open) and then blocked in `ReadOnce` past the round's 400 ms budget. A
        // live pipe that has produced no reading is not a transport failure.
        let hello_only = state.snapshot_dto();
        assert_eq!(
            hello_only.status,
            SourceStatus::NeverTried,
            "a handshake alone is not a reading"
        );
        assert_ne!(
            hello_only.status,
            SourceStatus::Transport,
            "a connected peer with no sample yet was reported as a transport failure"
        );
        assert_eq!(hello_only.detail, None, "nothing failed, so no detail word");
        assert_eq!(hello_only.power_w, None, "no sample, no watt number");
        assert!(
            hello_only.proto_generation.is_some(),
            "the handshake still landed"
        );
        assert!(
            hello_only.age_ms.is_some(),
            "the handshake stamped the newest arrival"
        );

        let second = pump_round(&mut probe, &state).expect("the second round publishes");
        assert_eq!(
            live_watts(&second),
            Some(77.0),
            "the delayed sample must arrive on the same connection"
        );
        assert_eq!(
            state.snapshot_dto().status,
            SourceStatus::Live,
            "the sample's word did not win"
        );
        assert_eq!(state.snapshot_dto().power_w, Some(77.0));
        drop(probe);
        assert_eq!(server.connections(), 1);
    }

    #[test]
    fn a_hello_only_state_yields_to_the_first_sample_and_its_word_not_to_transport() {
        // Round 1 is the measured deadlock shape: a `hello`, then no sample inside the
        // receive budget. Rounds 2 and 3 are the peer's own non-live word and then the
        // first live sample. The published word follows the newest arrival every time,
        // and the age restarts on the arrival that replaced the handshake.
        let server = synthetic_pipe::start_scripted(vec![vec![
            (Duration::ZERO, synthetic_pipe::hello(1)),
            (
                Duration::from_millis(350),
                synthetic_pipe::sample_with_status(2, "ring0_channel_missing", Some("peer_absent")),
            ),
            (Duration::ZERO, synthetic_pipe::sample(3, 64.0)),
        ]]);
        server.created();
        let mut probe = PipeSourceProbe::with_budgets(
            &server.name,
            Duration::from_millis(800),
            Duration::from_millis(250),
        );
        let state = SourceState::new();

        let first = pump_round(&mut probe, &state).expect("the handshake publishes");
        assert!(
            matches!(first.claim, SourceClaim::Reached),
            "{:?}",
            first.claim
        );
        let hello_only = state.snapshot_dto();
        assert_eq!(
            hello_only.status,
            SourceStatus::NeverTried,
            "connected-with-no-reading is not transport"
        );
        assert_ne!(
            hello_only.status,
            SourceStatus::Transport,
            "a live pipe was reported as a transport failure"
        );
        assert_eq!(
            hello_only.detail, None,
            "the handshake is not a failure, so no detail word"
        );
        assert_eq!(hello_only.power_w, None, "no sample, no watt number");
        assert!(
            hello_only.proto_generation.is_some(),
            "the handshake triple is the connection witness"
        );
        assert!(
            hello_only.age_ms.is_some(),
            "a hello-only state is distinguishable from never-asked by its age"
        );

        // The handshake is older than this sleep, so a restarted age must be younger.
        std::thread::sleep(Duration::from_millis(20));
        let stale_handshake_age = state
            .snapshot_dto()
            .age_ms
            .expect("the handshake stamped an age");
        let second = pump_round(&mut probe, &state).expect("the non-live sample publishes");
        assert!(
            matches!(second.claim, SourceClaim::PeerSample { .. }),
            "{:?}",
            second.claim
        );
        let peer_word = state.snapshot_dto();
        assert_eq!(
            peer_word.status,
            SourceStatus::Ring0ChannelMissing,
            "the sample's own word did not win"
        );
        assert_eq!(
            peer_word.detail,
            Some(SourceDetail::PeerAbsent),
            "the sample's detail did not travel"
        );
        assert_eq!(
            peer_word.power_w, None,
            "a non-live sample published a number"
        );
        let sample_age = peer_word.age_ms.expect("the sample round stamped an age");
        assert!(
            sample_age < stale_handshake_age,
            "the age still described the handshake, not the newest arrival: {sample_age} vs {stale_handshake_age}"
        );

        let third = pump_round(&mut probe, &state).expect("the live sample publishes");
        assert_eq!(
            live_watts(&third),
            Some(64.0),
            "the first live sample did not arrive"
        );
        let live = state.snapshot_dto();
        assert_eq!(
            live.status,
            SourceStatus::Live,
            "the live sample's word did not win"
        );
        assert_eq!(live.detail, None, "a live round has no failure word");
        assert_eq!(
            live.power_w,
            Some(64.0),
            "the live sample's number did not reach the strip"
        );
        drop(probe);
        assert_eq!(server.connections(), 1);
    }

    #[test]
    fn a_non_live_sample_through_the_real_pipe_keeps_its_status_and_detail() {
        // End-to-end through the production framer and round: the peer's non-live word
        // and detail must land on the source object instead of `transport`. Round 1
        // carries a detail, round 2 has none; both must survive as written.
        let server = synthetic_pipe::start(vec![vec![
            synthetic_pipe::hello(1),
            synthetic_pipe::sample_with_status(1, "ring0_channel_missing", Some("peer_absent")),
            synthetic_pipe::sample_with_status(2, "never_tried", None),
        ]]);
        server.created();
        let mut probe = PipeSourceProbe::with_budgets(
            &server.name,
            Duration::from_millis(800),
            Duration::from_millis(600),
        );
        let state = SourceState::new();

        let first = pump_round(&mut probe, &state).expect("a non-live sample publishes");
        assert!(
            matches!(first.claim, SourceClaim::PeerSample { .. }),
            "the pipe round did not carry the peer's own word: {:?}",
            first.claim
        );
        let dto = state.snapshot_dto();
        assert_eq!(
            dto.status,
            SourceStatus::Ring0ChannelMissing,
            "the peer's status was overwritten"
        );
        assert_eq!(
            dto.detail,
            Some(SourceDetail::PeerAbsent),
            "the peer's detail was dropped"
        );
        assert_eq!(
            dto.power_w, None,
            "a non-live sample published a watt number"
        );
        assert_eq!(dto.lib_version.as_deref(), Some("0.0.0-synth-1"));
        assert!(dto.age_ms.is_some(), "the handshake still stamped a read");
        assert_eq!(state.feed_input_w(), None);

        let second = pump_round(&mut probe, &state).expect("the second non-live sample publishes");
        assert!(matches!(
            second.claim,
            SourceClaim::PeerSample { detail: None, .. }
        ));
        let dto = state.snapshot_dto();
        assert_eq!(
            dto.status,
            SourceStatus::NeverTried,
            "the peer's newer word did not replace the older one"
        );
        assert_eq!(dto.detail, None, "an absent detail key was invented");
        drop(probe);
        assert_eq!(server.connections(), 1);
    }

    #[test]
    fn an_out_of_set_peer_word_through_the_real_pipe_is_unclaimed_and_impersonates_nothing() {
        // Both closed-set refusals in the codec's `read_sample` (`status` at the status
        // table, `detail` at the detail table) seen through the production framer and
        // round. A refused line is `Unclaimed`, and `publish` writes nothing: no valid
        // status, no detail, no `transport`, and the bogus spelling never travels
        // inside another field.
        let bad_status = synthetic_pipe::sample_with_status(1, "undetermined", None);
        let bad_detail = synthetic_pipe::sample_with_status(2, "transport", Some("not_a_detail"));
        for (line, field) in [(&bad_status, "status"), (&bad_detail, "detail")] {
            match codec::decode_line(line.trim_end()) {
                Decoded::Refused(refusal) => {
                    assert_eq!(
                        refusal.field, field,
                        "the line was not refused at `{field}`: {refusal:?}"
                    )
                }
                other => panic!("an out-of-set {field} word decoded as {other:?}"),
            }
        }
        let server = synthetic_pipe::start(vec![
            vec![synthetic_pipe::hello(1), bad_status],
            vec![synthetic_pipe::hello(2), bad_detail],
        ]);
        server.created();
        let mut probe = PipeSourceProbe::with_budgets(
            &server.name,
            Duration::from_millis(800),
            Duration::from_millis(600),
        );
        let state = SourceState::new();

        for round in 1..=2 {
            let (outcome, wrote) = run_round(&mut probe, &state);
            assert!(
                matches!(outcome.claim, SourceClaim::Unclaimed),
                "round {round}: an out-of-set word must not become a claim: {:?}",
                outcome.claim
            );
            assert!(
                outcome.hello.is_some(),
                "round {round}: the refused sample was never read"
            );
            assert!(!wrote, "round {round}: a refused line published something");
            let dto = state.snapshot_dto();
            assert_eq!(
                dto.status,
                SourceStatus::NeverTried,
                "round {round}: a refused line impersonated a status"
            );
            assert_eq!(
                dto.detail, None,
                "round {round}: a refused line impersonated a detail"
            );
            assert_eq!(dto.power_w, None);
            let json = source_payload_json(&dto);
            assert!(
                json.contains("\"status\":\"never_tried\""),
                "round {round}: {json}"
            );
            assert!(
                !json.contains("\"status\":\"transport\""),
                "round {round}: a refusal was dressed as transport: {json}"
            );
            assert!(
                !json.contains("undetermined"),
                "round {round}: the bogus status word leaked: {json}"
            );
            assert!(
                !json.contains("not_a_detail"),
                "round {round}: the bogus detail word leaked: {json}"
            );
            assert_eq!(
                source_keys_of(&json),
                SOURCE_KEYS.to_vec(),
                "round {round}: the frozen keys moved"
            );
        }
        assert_eq!(
            server.connections(),
            2,
            "refused rounds must still close their connections"
        );
    }
}
