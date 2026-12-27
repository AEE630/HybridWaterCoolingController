//! Decoded frame types, and the plane that keeps "what the peer says about itself" separate from
//! "what this process observed".
//!
//! The rule this file exists to enforce is ruling 12 of
//! `scratch/plan/impl-split-bypass-gui-auto-ff-2026-10-17.md` §8: `not_permitted` and
//! `driver_missing` may only ever be **self-reported** by the peer, and the "the other end said so,
//! with this basis, reported by that member" layer must survive decoding instead of collapsing into a
//! host-side fact. So a word of that kind is not reachable here except through
//! [`AvailabilityEvidence::PeerSelfReport`] or [`AvailabilityEvidence::PeerSaidSo`], both of which
//! carry a [`Provenance`], and `src/winerror.rs` cannot name them at all.

use std::fmt;

/// `source.status`, transcribed word-for-word from `bypass-gui/src/dto.rs::SourceStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceStatus {
    Live,
    Transport,
    HardwareAbsent,
    Ring0ChannelMissing,
    DriverMissing,
    NotPermitted,
    NeverTried,
}

impl SourceStatus {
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

    /// The only way into this enum from a wire word: a word outside the closed set yields `None`, so
    /// an unknown spelling is a refusal the caller must handle, never a default.
    pub fn from_word(word: &str) -> Option<Self> {
        Some(match word {
            "live" => SourceStatus::Live,
            "transport" => SourceStatus::Transport,
            "hardware_absent" => SourceStatus::HardwareAbsent,
            "ring0_channel_missing" => SourceStatus::Ring0ChannelMissing,
            "driver_missing" => SourceStatus::DriverMissing,
            "not_permitted" => SourceStatus::NotPermitted,
            "never_tried" => SourceStatus::NeverTried,
            _ => return None,
        })
    }
}

/// `source.detail`, transcribed word-for-word from `bypass-gui/src/dto.rs::SourceDetail`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceDetail {
    PeerAbsent,
    PeerBusy,
    PeerDied,
    OpenRefused,
    ElevationRefused,
    PromptDismissed,
    Ring0OpenFailed,
    /// Transcribed addition (main-session ruling 2026-10-18, for measured win32 code 121).
    ConnectTimedOut,
    /// Transcription of the same ruling's second word, for measured win32 code 740.
    ElevationRequired,
}

impl SourceDetail {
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

    pub fn from_word(word: &str) -> Option<Self> {
        Some(match word {
            "peer_absent" => SourceDetail::PeerAbsent,
            "peer_busy" => SourceDetail::PeerBusy,
            "peer_died" => SourceDetail::PeerDied,
            "open_refused" => SourceDetail::OpenRefused,
            "elevation_refused" => SourceDetail::ElevationRefused,
            "prompt_dismissed" => SourceDetail::PromptDismissed,
            "ring0_open_failed" => SourceDetail::Ring0OpenFailed,
            "connect_timed_out" => SourceDetail::ConnectTimedOut,
            "elevation_required" => SourceDetail::ElevationRequired,
            _ => return None,
        })
    }
}

/// `code_space`: the two integer spaces never overlap, so a code must always travel with its space
/// (`win32` 2/5/109/121/231/232/233/740/1223 versus `protocol` 1001..1006).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeSpace {
    Win32,
    Protocol,
}

impl CodeSpace {
    pub const fn as_str(self) -> &'static str {
        match self {
            CodeSpace::Win32 => "win32",
            CodeSpace::Protocol => "protocol",
        }
    }

    pub fn from_word(word: &str) -> Option<Self> {
        match word {
            "win32" => Some(CodeSpace::Win32),
            "protocol" => Some(CodeSpace::Protocol),
            _ => None,
        }
    }
}

/// The identity claim. **One case**, because `Vocabulary.cs::IdentityWords` has one word and this
/// tree has no producer for a confirmed identity: a `hello` proves only that something on the other
/// end writes this protocol (§8.1 item 1). `GetNamedPipeServerProcessId` is the only real identity
/// check and it is not available through `std` (seat document §3.1 item 7), so nothing here may
/// pretend to have done it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityClaim {
    Unverified,
}

impl IdentityClaim {
    pub const fn as_str(self) -> &'static str {
        match self {
            IdentityClaim::Unverified => "unverified",
        }
    }
}

/// The "this is what the other end said about itself" layer. Constructible **only** through
/// [`Provenance::from_wire`], which refuses a claim that did not mark itself `self_report: true`; the
/// codec is the sole caller in production paths. `basis` and `reported_by` travel with it because a
/// self-report without its source member is not checkable by an operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    pub basis: String,
    pub reported_by: String,
    /// Always `true` in a value of this type. Kept as a field, not erased, so the payload the panel
    /// renders can show it instead of asserting it.
    pub self_report: bool,
}

impl Provenance {
    /// `None` when the peer's object did not carry `self_report: true`. That is a refusal at the codec
    /// level (`bad_value`), not a silent default: an unmarked assertion must never become an
    /// [`AvailabilityEvidence::PeerSelfReport`].
    pub fn from_wire(basis: String, reported_by: String, self_report: bool) -> Option<Self> {
        if !self_report {
            return None;
        }
        Some(Provenance { basis, reported_by, self_report })
    }
}

/// One driver value as the peer self-reports it (`Frames.cs::SelfReport`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfReport {
    /// `self_reported` or `no_producer`. `no_producer` means the library build in play does not export
    /// the fact at all — it is **not** `false` (`p3-s1` §1.6: 0.9.4 has no `PawnIo` namespace).
    pub state: String,
    /// Present exactly when `state == "self_reported"`, absent exactly when it is `no_producer`.
    /// No default: a `false` manufactured from an absent value is the collapse ruling 5 forbids.
    pub value: Option<bool>,
    pub provenance: Provenance,
}

impl SelfReport {
    pub fn is_no_producer(&self) -> bool {
        self.state == "no_producer"
    }

    pub fn asserted(&self) -> Option<bool> {
        self.value
    }
}

/// The peer's own driver-image version, as the library reports it (`Frames.cs::DriverVersionReport`).
///
/// It is the third cell on the library plane and the first one whose value is **text**: the two
/// booleans above answer "is it installed / is it loaded", this one answers "which version is there",
/// so it is its own type rather than a `SelfReport` with a different meaning bolted on. Same
/// provenance discipline and the same two states — `self_reported` carries the text it read,
/// `no_producer` means the build in play exports no such member and **carries no text at all**
/// (`p3-s4b` §3.2: this machine reads `self_reported:"2.1.0.0"`, `basis=installed_driver_image`,
/// `reported_by=PawnIo.Version`).
///
/// The `self_report: true` layer is not decorative and is not dropped here: [`Provenance::from_wire`] is
/// the only way into it, which is what keeps "the peer read this off its own installed driver image"
/// separable from "this host knows a driver version" all the way to the payload edge (ruling 12). This
/// type is constructible only by the codec for exactly that reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverVersionReport {
    /// `self_reported` or `no_producer`. `no_producer` is not `""` and not `0.0.0.0`.
    pub state: String,
    /// Present exactly when `state == "self_reported"`, absent exactly when it is `no_producer`. The
    /// codec refuses both cross-combinations, as the peer's own writer does.
    pub value: Option<String>,
    pub provenance: Provenance,
}

impl DriverVersionReport {
    pub fn is_no_producer(&self) -> bool {
        self.state == "no_producer"
    }

    /// The announced text, or `None`. An absent cell and an empty text are answered the same way here
    /// as [`Reading::value`] answers them: there is no number, so there is nothing to print.
    pub fn asserted(&self) -> Option<&str> {
        self.value.as_deref()
    }
}

/// The peer's own ring0 device-open fact (`Frames.cs::Ring0Probe`), including the code it measured.
/// `code` is absent only for `ring0_probe_not_run`; the codec refuses the other three combinations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ring0Probe {
    pub outcome: String,
    pub code: Option<u32>,
    pub code_space: Option<CodeSpace>,
    pub provenance: Provenance,
}

/// The peer's two independent existence reads (`Frames.cs::DriverPresence`). Two words stay two words:
/// "the service key is not there" and "this process could not read the registry" are different
/// sentences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverPresence {
    pub service: String,
    pub store: String,
    pub provenance: Provenance,
}

/// `hello` — first frame of a connection, and the only place the triple exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub proto_gen: i64,
    pub lib_version: String,
    pub lib_version_basis: String,
    pub driver_installed: SelfReport,
    pub driver_loaded: SelfReport,
    pub identity: IdentityClaim,
    pub transport_connected: bool,
    /// Optional keys: an absent object means "this process has no probe fact", which is a different
    /// sentence from a probe that ran and failed, and a third sentence from `false`.
    pub probe: Option<Ring0Probe>,
    pub presence: Option<DriverPresence>,
    /// The third library-plane cell, **appended last** because that is where the peer writes it
    /// (`FrameCodec.cs::WriteHello`): an absent key means the peer's build never spoke this cell, which
    /// is a different sentence from a present `no_producer`, which is a third sentence from
    /// `self_reported:"2.1.0.0"`. P3-S-4b measured the third one on this machine.
    pub driver_version: Option<DriverVersionReport>,
}

impl Hello {
    /// Whether the announced generation is the one this client can read. Anything else is
    /// "对端代际不认识" and the caller must stop parsing that peer's lines (§8.1 item 1); the triple is
    /// still carried out verbatim so an operator can see what answered.
    pub fn generation_is_known(&self) -> bool {
        self.proto_gen == crate::words::EXPECTED_PROTO_GEN
    }
}

/// One channel reading, in the peer's four-state shape.
#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    /// A value that came out of a successful update: the number **and** the update sequence it came
    /// from. `value` may legitimately be `0.0` — that is a measurement, not an absence.
    Measured { value: f64, unit: String, from_update_seq: i64 },
    /// The node exists and the library gave nothing. No value slot exists in this case at all, so a
    /// reader cannot reach a number and therefore cannot read an absence as a zero.
    NodeNoValue,
    /// The node exists and this side cannot classify it. Not merged with `NodeNoValue`: the peer's
    /// `unknown_state` says "unclassifiable", its `node_no_value` says "silent node".
    UnknownState,
}

impl Reading {
    /// The only accessor. Returns `None` for every non-`measured` state — never `Some(0.0)`, never a
    /// `NaN` (the peer's own `TryGetValue` hands back `NaN`, which is still a number a panel can
    /// print; an `Option` is the shape that makes "no number" unprintable as a number).
    pub fn value(&self) -> Option<f64> {
        match self {
            Reading::Measured { value, .. } => Some(*value),
            Reading::NodeNoValue | Reading::UnknownState => None,
        }
    }

    pub const fn validity_word(&self) -> &'static str {
        match self {
            Reading::Measured { .. } => "measured",
            Reading::NodeNoValue => "node_no_value",
            Reading::UnknownState => "unknown_state",
        }
    }

    pub fn unit(&self) -> Option<&str> {
        match self {
            Reading::Measured { unit, .. } => Some(unit.as_str()),
            _ => None,
        }
    }

    pub fn from_update_seq(&self) -> Option<i64> {
        match self {
            Reading::Measured { from_update_seq, .. } => Some(*from_update_seq),
            _ => None,
        }
    }
}

/// A channel node: its id plus one of the three reading states. A node the enumeration never yielded
/// is **not** here — it is in [`Sample::absent`], which is the fourth缺席 shape (whole node missing).
#[derive(Debug, Clone, PartialEq)]
pub struct Channel {
    pub id: String,
    pub reading: Reading,
}

/// `sample` — one reply per `Update()`.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub seq: i64,
    pub update_seq: i64,
    /// `None` is the first reply of a session; a `0` there would be a measured interval of zero, and
    /// those two are not the same sentence.
    pub tick_ms: Option<i64>,
    pub planned_tick_ms: i64,
    pub status: SourceStatus,
    pub detail: Option<SourceDetail>,
    pub channels: Vec<Channel>,
    pub absent: Vec<String>,
}

impl Sample {
    /// The whole-node-absent answer. Stands apart from `node_no_value`, which is a node that exists
    /// and gave nothing.
    pub fn is_node_absent(&self, id: &str) -> bool {
        self.absent.iter().any(|candidate| candidate == id)
    }

    /// The first channel id that appears on more than one row, if any.
    ///
    /// The peer's writer emits each channel once; a repeated id means the frame does not say
    /// which row is the channel's, so no reader may pick one. [`Sample::reading`] alone cannot
    /// express that refusal (it is a first-match lookup, kept for the tests and for callers that
    /// have already established uniqueness), which is why the codec and the framing boundary
    /// (`pipe::Message::of` and the GUI's line framer) refuse such a sample with `duplicate_key`
    /// before it becomes a `Frame`.
    pub fn duplicate_channel_id(&self) -> Option<&str> {
        first_duplicate_channel_id(&self.channels)
    }

    /// Whether **this** id appears on more than one row.
    ///
    /// [`Sample::duplicate_channel_id`] names the first repeated id anywhere in the frame, so a
    /// consumer that asks about one id must not compare against it: `[x, x, power, power]` would
    /// answer `x` and let the second `power` row win through [`Sample::reading`]'s first match.
    /// This method scans the whole list for the id it was asked about.
    pub fn has_duplicate_channel_id(&self, id: &str) -> bool {
        self.channels.iter().filter(|channel| channel.id == id).count() > 1
    }

    pub fn reading(&self, id: &str) -> Option<&Reading> {
        self.channels.iter().find(|channel| channel.id == id).map(|channel| &channel.reading)
    }
}

/// The first id repeated anywhere in a channel list, scanning left to right.
///
/// Kept as a free function so the codec can refuse a repeated id **while parsing** (before a
/// `Sample` exists) with exactly the same rule the framing boundary and [`Sample`] use.
pub(crate) fn first_duplicate_channel_id(channels: &[Channel]) -> Option<&str> {
    for (index, channel) in channels.iter().enumerate() {
        if channels[index + 1..].iter().any(|other| other.id == channel.id) {
            return Some(channel.id.as_str());
        }
    }
    None
}

/// `bye` — a polite close. Not an error, so it borrows no word from the detail table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bye {
    pub seq: i64,
    pub reason: String,
}

/// `error` — the peer's own failure statement: code plus pinned words, never prose. Its
/// `status`/`detail` pair is **the peer's judgement**, so it is carried as [`PeerSaidSo`] rather than
/// merged into what this process measured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerError {
    pub seq: i64,
    pub status: SourceStatus,
    pub detail: SourceDetail,
    pub code: u32,
    pub code_space: CodeSpace,
    pub diag_id: Option<String>,
}

/// `diag` — the one-shot slot that ruling 2 left standing for verbatim text. It is **not** a periodic
/// frame, so its `text` never enters the periodic payload; a consumer must route it to a one-shot
/// event, not into a tick (seat document §9 constraint).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diag {
    pub diag_id: String,
    pub code: u32,
    pub code_space: CodeSpace,
    pub text: String,
}

/// One decoded line.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Hello(Hello),
    Sample(Sample),
    Bye(Bye),
    Error(PeerError),
    Diag(Diag),
}

impl Frame {
    pub const fn tag(&self) -> &'static str {
        match self {
            Frame::Hello(_) => "hello",
            Frame::Sample(_) => "sample",
            Frame::Bye(_) => "bye",
            Frame::Error(_) => "error",
            Frame::Diag(_) => "diag",
        }
    }

    /// The frames that recur on a cadence. Ruling 2's ban on prose in the periodic payload is
    /// enforced against exactly this set, which is why `diag` is excluded from the inbound scan.
    pub fn is_periodic(&self) -> bool {
        matches!(self, Frame::Hello(_) | Frame::Sample(_) | Frame::Bye(_) | Frame::Error(_))
    }
}

/// Which plane an availability word belongs to, and who judged it. Three planes, never collapsed:
/// this process's own win32 observation, the peer's marked self-report, and the peer's unmarked
/// statement inside an `error`/`sample` frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AvailabilityEvidence {
    /// Nothing has been attempted this session. The only word with a producer before this crate is
    /// wired to anything.
    NeverTried,
    /// This process opened (or failed to open) the pipe itself. Structurally limited to
    /// `source.status == "transport"` by `src/winerror.rs`, so it can never say `not_permitted`.
    LocallyObserved(crate::winerror::PipeFault),
    /// The peer's `hello` self-report objects, with their `self_report: true`, `basis` and
    /// `reported_by` intact. This is the plane ruling 12 allows `driver_missing` /
    /// `not_permitted` / `ring0_channel_missing` to come from.
    PeerSelfReport { status: SourceStatus, provenance: Provenance, reported_by_member: String },
    /// The peer wrote a status word directly into a `sample`/`error` frame. Carried, not adopted:
    /// `is_local_verdict()` is false for this arm, and the frame's code travels with it.
    PeerSaidSo { status: SourceStatus, detail: Option<SourceDetail>, code: Option<u32>, code_space: Option<CodeSpace> },
    /// The handshake decoded but announced a generation this client does not know. No availability
    /// word is claimed at all, and the triple is handed back untouched.
    UnknownGeneration { proto_gen: i64, lib_version: String, lib_version_basis: String },
}

impl AvailabilityEvidence {
    pub fn status(&self) -> SourceStatus {
        match self {
            AvailabilityEvidence::NeverTried => SourceStatus::NeverTried,
            AvailabilityEvidence::LocallyObserved(fault) => fault.status(),
            AvailabilityEvidence::PeerSelfReport { status, .. } => *status,
            AvailabilityEvidence::PeerSaidSo { status, .. } => *status,
            // "I do not recognise that protocol generation" is not an availability claim about the
            // peer's driver or token. `transport` is the one word that says "the conversation did not
            // happen" without asserting why.
            AvailabilityEvidence::UnknownGeneration { .. } => SourceStatus::Transport,
        }
    }

    pub fn detail(&self) -> Option<SourceDetail> {
        match self {
            AvailabilityEvidence::LocallyObserved(fault) => Some(fault.detail()),
            AvailabilityEvidence::PeerSaidSo { detail, .. } => *detail,
            _ => None,
        }
    }

    /// True only when a **this-process** observation produced the word. A panel that shows
    /// `driver_missing` or `not_permitted` must be able to ask this question, because the answer is
    /// what tells the operator the word came from the other end and not from a local guess.
    pub fn is_local_verdict(&self) -> bool {
        matches!(self, AvailabilityEvidence::LocallyObserved(_))
    }

    /// The peer's own assertion, if this arm is a peer arm — with its provenance layer.
    pub fn peer_provenance(&self) -> Option<(&str, &str, bool)> {
        match self {
            AvailabilityEvidence::PeerSelfReport { provenance, .. } => Some((
                provenance.basis.as_str(),
                provenance.reported_by.as_str(),
                provenance.self_report,
            )),
            _ => None,
        }
    }
}

impl fmt::Display for SourceStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Display for SourceDetail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_with(ids: &[&str]) -> Sample {
        Sample {
            seq: 1,
            update_seq: 1,
            tick_ms: None,
            planned_tick_ms: 1000,
            status: SourceStatus::Live,
            detail: None,
            channels: ids
                .iter()
                .map(|id| Channel { id: (*id).to_string(), reading: Reading::NodeNoValue })
                .collect(),
            absent: Vec::new(),
        }
    }

    /// A repeated id is reported as such, so a consumer does not have to discover it through
    /// `reading`'s first match. Unique ids (including two different rows) are not a duplicate.
    #[test]
    fn a_sample_reports_repeated_channel_ids_and_not_merely_repeated_readings() {
        assert_eq!(sample_with(&["cpu/power/0/0"]).duplicate_channel_id(), None);
        assert_eq!(sample_with(&["cpu/power/0/0", "cpu/power/0/1"]).duplicate_channel_id(), None);
        assert_eq!(
            sample_with(&["cpu/power/0/0", "cpu/power/0/1", "cpu/power/0/0"]).duplicate_channel_id(),
            Some("cpu/power/0/0"),
            "the second row for one id must be visible to the framing boundary"
        );
        // `reading` remains the first-match accessor; uniqueness is the framer's precondition.
        assert_eq!(
            sample_with(&["cpu/power/0/0"]).reading("cpu/power/0/0"),
            Some(&Reading::NodeNoValue)
        );
    }

    /// Asking about one id must not be answered by "the first repeated id anywhere": a later id
    /// repeated beside an earlier duplicate is still ambiguous, and `reading` would silently pick
    /// the first row.
    #[test]
    fn a_specific_channel_id_reports_its_own_repetition_not_the_first_one_in_the_frame() {
        let sample = sample_with(&["x", "x", "cpu/power/0/0", "cpu/power/0/0"]);
        assert_eq!(sample.duplicate_channel_id(), Some("x"), "the first repeated id names the frame");
        assert!(sample.has_duplicate_channel_id("x"));
        assert!(
            sample.has_duplicate_channel_id("cpu/power/0/0"),
            "the power id's second row was hidden behind the earlier duplicate"
        );
        assert!(!sample.has_duplicate_channel_id("cpu/power/0/1"));
        assert!(!sample_with(&["cpu/power/0/0", "cpu/power/0/1"]).has_duplicate_channel_id("cpu/power/0/0"));
    }
}
