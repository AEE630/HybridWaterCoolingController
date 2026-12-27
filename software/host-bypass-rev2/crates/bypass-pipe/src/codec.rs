//! NDJSON line decoding: one line in, either a frame, a refusal named by `(code, class, field)`, or
//! "the peer announced a protocol generation I do not know".
//!
//! The strictness mirrors the peer's own reader (`sidecar-lhm/src/Protocol/FrameCodec.cs` and its
//! `LineReader`) so an inbound line cannot assert more than the peer's writer is allowed to emit: a
//! missing required key is a refusal and **never** a default, an unpinned word is a refusal, a JSON
//! `null` in a reading slot is its own refusal code, and a periodic line is re-scanned against the
//! banned-substring table after it decoded.
//!
//! What this crate adds on top of that mirror is the generation gate ([`Decoded::UnknownGeneration`]):
//! a `hello` from a peer speaking an unknown generation has its triple handed back and parsing stops
//! there, because silently parsing bytes under a guessed generation is how a wrong number reaches the
//! panel (§8.1 item 1 of the ruling document).

use crate::frames::{
    first_duplicate_channel_id, Bye, Channel, CodeSpace, Diag, DriverPresence, DriverVersionReport,
    Hello, IdentityClaim, PeerError, Provenance, Reading, Ring0Probe, Sample, SelfReport,
    SourceDetail, SourceStatus,
};
use crate::json::{self, Json};
use crate::words;
use crate::frames::Frame;

/// A rejected line, named by code and word only. The offending bytes never become prose here: `field`
/// is a key name from the protocol, and free text belongs to the one-shot `diag` channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: i64,
    pub class: &'static str,
    pub field: String,
}

impl Refusal {
    pub(crate) fn new(code: i64, class: &'static str, field: impl Into<String>) -> Self {
        Refusal { code, class, field: field.into() }
    }

    /// The class word for a code, looked up in the index-aligned table rather than trusted from the
    /// field that produced it. `None` for a code outside 1001..1006: defaulting an unknown code to
    /// `bad_value` would be the same fold this seat refuses everywhere else.
    pub fn class_for_code(code: i64) -> Option<&'static str> {
        words::PROTOCOL_CODES
            .iter()
            .position(|known| *known == code)
            .map(|index| words::PROTOCOL_ERROR_CLASS_WORDS[index])
    }
}

/// One decoded line.
#[derive(Debug, Clone, PartialEq)]
pub enum Decoded {
    Frame(Frame),
    Refused(Refusal),
    /// Structurally a valid `hello`, from a protocol generation this client does not know. The triple
    /// comes back verbatim so an operator can see what answered; no later line from that peer is
    /// parsed as a frame.
    UnknownGeneration { hello: Hello },
}

/// Decodes one line. A line over the peer's own `MaxLineBytes`, or blank, is refused here rather than
/// at the framing layer, so both entry points give the same triple.
pub fn decode_line(line: &str) -> Decoded {
    if line.len() > words::MAX_LINE_BYTES {
        return Decoded::Refused(Refusal::new(words::CODE_BAD_VALUE, "bad_value", "line_over_max_bytes"));
    }
    if line.trim().is_empty() {
        return Decoded::Refused(Refusal::new(words::CODE_MISSING_FIELD, "missing_field", "msg"));
    }
    let root = match json::parse_one(line) {
        Ok(value) => value,
        Err(_) => {
            // The peer's own answer for a `JsonException`: `bad_value` against a field named `line`.
            // The byte offset stays out of the triple, because the peer codec does not emit it either
            // and a free-text parse message would be exactly the periodic-payload hazard ruling 2 names.
            return Decoded::Refused(Refusal::new(words::CODE_BAD_VALUE, "bad_value", "line"));
        }
    };
    let mut reader = Reader { root, refusal: None };
    let frame = reader.read_envelope();
    if let Some(refusal) = reader.refusal {
        return Decoded::Refused(refusal);
    }
    let Some(frame) = frame else {
        return Decoded::Refused(Refusal::new(words::CODE_MISSING_FIELD, "missing_field", "msg"));
    };
    // A line that decoded is still checked: an inbound periodic line must pass the same gate.
    if frame.is_periodic() {
        if let Some(hit) = words::banned_scan(line).first() {
            return Decoded::Refused(Refusal::new(words::CODE_BAD_WORD, "bad_word", *hit));
        }
    }
    match frame {
        Frame::Hello(hello) if !hello.generation_is_known() => Decoded::UnknownGeneration { hello },
        frame => Decoded::Frame(frame),
    }
}

struct Reader {
    root: Json,
    refusal: Option<Refusal>,
}

impl Reader {
    fn fail(&mut self, code: i64, class: &'static str, field: impl Into<String>) {
        if self.refusal.is_none() {
            self.refusal = Some(Refusal::new(code, class, field));
        }
    }

    fn bad_word(&mut self, field: impl Into<String>) {
        self.fail(words::CODE_BAD_WORD, "bad_word", field);
    }

    fn bad_value(&mut self, field: impl Into<String>) {
        self.fail(words::CODE_BAD_VALUE, "bad_value", field);
    }

    fn missing(&mut self, field: impl Into<String>) {
        self.fail(words::CODE_MISSING_FIELD, "missing_field", field);
    }

    fn null_in_slot(&mut self, field: impl Into<String>) {
        self.fail(words::CODE_NULL_IN_READING_SLOT, "null_in_reading_slot", field);
    }

    fn read_envelope(&mut self) -> Option<Frame> {
        let members = match self.root.object() {
            Some(members) => members.to_vec(),
            None => {
                self.bad_value("root");
                return None;
            }
        };
        for pair in &members {
            // Duplicate keys are refused by name before anything else is read, because a parser that
            // merges them would let the second binding silently win.
            if members.iter().filter(|other| other.key == pair.key).count() > 1 {
                self.fail(words::CODE_DUPLICATE_KEY, "duplicate_key", pair.key.clone());
                return None;
            }
        }
        self.root = Json::Obj(members);
        let tag = match self.root.get("msg") {
            Some(Json::Text(text)) => text.clone(),
            Some(_) => {
                self.bad_value("msg");
                return None;
            }
            None => {
                self.missing("msg");
                return None;
            }
        };
        if !words::is_pinned(&words::MSG_TAG_WORDS, Some(tag.as_str())) {
            self.fail(words::CODE_UNKNOWN_MSG, "unknown_msg", "msg");
            return None;
        }
        match tag.as_str() {
            "hello" => self.read_hello(),
            "sample" => self.read_sample(),
            "bye" => self.read_bye(),
            "error" => self.read_error(),
            "diag" => self.read_diag(),
            other => {
                // Unreachable: the pin check above refused anything else. Named so a future table
                // change cannot turn it into a silent `None`.
                self.missing(format!("msg:{other}"));
                None
            }
        }
    }

    fn require_int(&mut self, name: &str) -> Option<i64> {
        match self.root.get(name) {
            None => {
                self.missing(name);
                None
            }
            Some(Json::Null) => {
                self.null_in_slot(name);
                None
            }
            Some(Json::Int(value)) => Some(*value),
            Some(_) => {
                // `1.5` where a counter belongs is refused by name, matching the peer's `TryGetInt64`.
                self.bad_value(name);
                None
            }
        }
    }

    fn require_string(&mut self, name: &str) -> Option<String> {
        match self.root.get(name) {
            None => {
                self.missing(name);
                None
            }
            Some(Json::Null) => {
                self.null_in_slot(name);
                None
            }
            Some(Json::Text(text)) => Some(text.clone()),
            Some(_) => {
                self.bad_value(name);
                None
            }
        }
    }

    fn require_bool(&mut self, name: &str) -> Option<bool> {
        match self.root.get(name) {
            None => {
                self.missing(name);
                None
            }
            Some(Json::Bool(value)) => Some(*value),
            Some(_) => {
                self.bad_value(name);
                None
            }
        }
    }

    /// The object under `name`, or `None` (without a refusal) when the key is absent. A present key of
    /// the wrong shape *is* a refusal, and that stays with the caller.
    fn optional_object(&mut self, name: &str) -> Option<Json> {
        match self.root.get(name) {
            None => None,
            Some(node @ Json::Obj(_)) => Some(node.clone()),
            Some(Json::Null) => {
                self.null_in_slot(name);
                None
            }
            Some(_) => {
                self.bad_value(name);
                None
            }
        }
    }

    /// Field naming follows `FrameCodec.cs::LineReader.RequireSelfReport` exactly: the plain key reads
    /// propagate bare (`basis`, `state`, `self_report`), while the checks that are *about the parent
    /// object* are prefixed (`driver_installed.state`, `driver_installed.value`, …). Two ends that
    /// name the same failure differently would be a needless third surface to reconcile.
    fn read_self_report(&mut self, name: &str) -> Option<SelfReport> {
        let node = match self.root.get(name) {
            None => {
                self.missing(name);
                return None;
            }
            Some(node @ Json::Obj(_)) => node.clone(),
            Some(_) => {
                self.bad_value(name);
                return None;
            }
        };
        let mut inner = Reader { root: node, refusal: None };
        let produced = inner.self_report_body(name);
        if let Some(refusal) = inner.refusal {
            self.refusal = Some(refusal);
            return None;
        }
        produced
    }

    fn self_report_body(&mut self, name: &str) -> Option<SelfReport> {
        let state = self.require_string("state")?;
        let basis = self.require_string("basis")?;
        let reported_by = self.require_string("reported_by")?;
        let mut value: Option<bool> = None;
        if let Some(slot) = self.root.get("value") {
            match slot {
                Json::Bool(flag) => value = Some(*flag),
                Json::Null => self.null_in_slot("value"),
                _ => self.bad_value("value"),
            }
        }
        let self_report = self.require_bool("self_report")?;
        if !words::is_pinned(&words::SELF_REPORT_STATE_WORDS, Some(state.as_str())) {
            self.bad_word(format!("{name}.state"));
            return None;
        }
        let provenance = match Provenance::from_wire(basis, reported_by, self_report) {
            Some(provenance) => provenance,
            None => {
                self.bad_value(format!("{name}.self_report"));
                return None;
            }
        };
        if state == "self_reported" && value.is_none() {
            self.missing(format!("{name}.value"));
            return None;
        }
        if state == "no_producer" && value.is_some() {
            self.bad_value(format!("{name}.value"));
            return None;
        }
        Some(SelfReport { state, value, provenance })
    }

    fn read_ring0_probe(&mut self) -> Option<Ring0Probe> {
        let node = self.optional_object("ring0_probe")?;
        let mut inner = Reader { root: node, refusal: None };
        let produced = inner.ring0_probe_body();
        if let Some(refusal) = inner.refusal {
            self.refusal = Some(refusal);
            return None;
        }
        produced
    }

    fn ring0_probe_body(&mut self) -> Option<Ring0Probe> {
        let outcome = self.require_string("outcome")?;
        let mut code: Option<u32> = None;
        if let Some(slot) = self.root.get("code") {
            match slot.as_int() {
                Some(raw) if (0..=u32::MAX as i64).contains(&raw) => code = Some(raw as u32),
                Some(_) => self.bad_value("code"),
                None if slot == &Json::Null => self.null_in_slot("code"),
                None => self.bad_value("code"),
            }
        }
        let mut space: Option<CodeSpace> = None;
        if let Some(slot) = self.root.get("code_space") {
            match slot.as_str().and_then(CodeSpace::from_word) {
                Some(word) => space = Some(word),
                None if slot == &Json::Null => self.null_in_slot("code_space"),
                None => self.bad_value("code_space"),
            }
        }
        if code.is_some() && space != Some(CodeSpace::Win32) {
            self.bad_word("ring0_probe.code_space");
            return None;
        }
        if code.is_none() && space.is_some() {
            self.bad_value("ring0_probe.code_space");
            return None;
        }
        let basis = self.require_string("basis")?;
        let reported_by = self.require_string("reported_by")?;
        let self_report = self.require_bool("self_report")?;
        if !words::is_pinned(&words::RING0_PROBE_WORDS, Some(outcome.as_str())) {
            self.bad_word("ring0_probe.outcome");
            return None;
        }
        let provenance = match Provenance::from_wire(basis, reported_by, self_report) {
            Some(provenance) => provenance,
            None => {
                self.bad_value("ring0_probe.self_report");
                return None;
            }
        };
        if outcome == "ring0_probe_not_run" && code.is_some() {
            self.bad_value("ring0_probe.code");
            return None;
        }
        if outcome != "ring0_probe_not_run" && code.is_none() {
            self.missing("ring0_probe.code");
            return None;
        }
        Some(Ring0Probe { outcome, code, code_space: space, provenance })
    }

    fn read_driver_presence(&mut self) -> Option<DriverPresence> {
        let node = self.optional_object("driver_presence")?;
        let mut inner = Reader { root: node, refusal: None };
        let produced = inner.driver_presence_body();
        if let Some(refusal) = inner.refusal {
            self.refusal = Some(refusal);
            return None;
        }
        produced
    }

    fn driver_presence_body(&mut self) -> Option<DriverPresence> {
        let service = self.require_string("service")?;
        let store = self.require_string("store")?;
        let basis = self.require_string("basis")?;
        let reported_by = self.require_string("reported_by")?;
        let self_report = self.require_bool("self_report")?;
        if !words::is_pinned(&words::PRESENCE_FACT_WORDS, Some(service.as_str())) {
            self.bad_word("driver_presence.service");
            return None;
        }
        if !words::is_pinned(&words::PRESENCE_FACT_WORDS, Some(store.as_str())) {
            self.bad_word("driver_presence.store");
            return None;
        }
        let provenance = match Provenance::from_wire(basis, reported_by, self_report) {
            Some(provenance) => provenance,
            None => {
                self.bad_value("driver_presence.self_report");
                return None;
            }
        };
        Some(DriverPresence { service, store, provenance })
    }

    /// Optional key on the library plane, written **last** by the peer (`FrameCodec.cs::WriteDriverVersion`,
    /// `ReadDriverVersion`). An absent key means the peer did not speak this cell at all, which is a
    /// different sentence from a present cell that says `no_producer`, and a third sentence from a cell
    /// that read a version.
    ///
    /// The provenance layer is read through [`Provenance::from_wire`] like every other self-report, so a
    /// `driver_version` object that did not mark itself `self_report: true` is refused rather than
    /// quietly accepted as a fact this host knows (ruling 12).
    fn read_driver_version(&mut self) -> Option<DriverVersionReport> {
        let node = self.optional_object("driver_version")?;
        let mut inner = Reader { root: node, refusal: None };
        let produced = inner.driver_version_body();
        if let Some(refusal) = inner.refusal {
            self.refusal = Some(refusal);
            return None;
        }
        produced
    }

    fn driver_version_body(&mut self) -> Option<DriverVersionReport> {
        let state = self.require_string("state")?;
        let basis = self.require_string("basis")?;
        let reported_by = self.require_string("reported_by")?;
        let mut value: Option<String> = None;
        if let Some(slot) = self.root.get("value") {
            match slot {
                Json::Text(text) => value = Some(text.clone()),
                Json::Null => self.null_in_slot("driver_version.value"),
                _ => self.bad_value("driver_version.value"),
            }
        }
        let self_report = self.require_bool("self_report")?;
        if !words::is_pinned(&words::SELF_REPORT_STATE_WORDS, Some(state.as_str())) {
            self.bad_word("driver_version.state");
            return None;
        }
        let provenance = match Provenance::from_wire(basis, reported_by, self_report) {
            Some(provenance) => provenance,
            None => {
                self.bad_value("driver_version.self_report");
                return None;
            }
        };
        // The peer's writer refuses both cross-combinations, so an inbound line cannot assert more than
        // an outbound one is allowed to. Whitespace is "no text read", not a version — the peer's own
        // `string.IsNullOrWhiteSpace` rule, kept on this side too.
        if state == "self_reported" && value.as_deref().map_or(true, |text| text.trim().is_empty()) {
            self.missing("driver_version.value");
            return None;
        }
        if state == "no_producer" && value.is_some() {
            self.bad_value("driver_version.value");
            return None;
        }
        Some(DriverVersionReport { state, value, provenance })
    }

    fn read_hello(&mut self) -> Option<Frame> {
        let proto_gen = self.require_int("proto_gen")?;
        let lib_version = self.require_string("lib_version")?;
        let lib_version_basis = self.require_string("lib_version_basis")?;
        if !words::is_pinned(&words::VERSION_BASIS_WORDS, Some(lib_version_basis.as_str())) {
            self.bad_word("lib_version_basis");
            return None;
        }
        let driver_installed = self.read_self_report("driver_installed")?;
        let driver_loaded = self.read_self_report("driver_loaded")?;
        let identity_word = self.require_string("identity")?;
        let transport_connected = self.require_bool("transport_connected")?;
        let probe = self.read_ring0_probe();
        if self.refusal.is_some() {
            return None;
        }
        let presence = self.read_driver_presence();
        if self.refusal.is_some() {
            return None;
        }
        let driver_version = self.read_driver_version();
        if self.refusal.is_some() {
            return None;
        }
        let identity = match identity_word.as_str() {
            "unverified" => IdentityClaim::Unverified,
            // A peer claiming `verified` is refused as an unpinned word rather than downgraded, and a
            // successful connection is not what may fill this slot (§8.1 item 1).
            other => {
                let _ = other;
                self.bad_word("identity");
                return None;
            }
        };
        Some(Frame::Hello(Hello {
            proto_gen,
            lib_version,
            lib_version_basis,
            driver_installed,
            driver_loaded,
            identity,
            transport_connected,
            probe,
            presence,
            driver_version,
        }))
    }

    fn read_channel(&mut self, node: Json, frame_update_seq: i64) -> Option<Channel> {
        let members = match node.object() {
            Some(members) => members.to_vec(),
            None => {
                self.bad_value("channels");
                return None;
            }
        };
        let mut channel = Reader { root: Json::Obj(members), refusal: None };
        let produced = channel.channel_body(frame_update_seq);
        if let Some(refusal) = channel.refusal {
            self.refusal = Some(refusal);
            return None;
        }
        produced
    }

    fn channel_body(&mut self, frame_update_seq: i64) -> Option<Channel> {
        // `read_channel` already refused a non-object node; this repeats that check instead of
        // trusting it, because a panic on hostile input is worse than a duplicated refusal.
        let Some(node_members) = self.root.object() else {
            self.bad_value("channels");
            return None;
        };
        let members = node_members.to_vec();
        for pair in &members {
            if members.iter().filter(|other| other.key == pair.key).count() > 1 {
                self.fail(words::CODE_DUPLICATE_KEY, "duplicate_key", format!("channels.{}", pair.key));
                return None;
            }
        }
        self.root = Json::Obj(members);
        let id = match self.root.get("id") {
            Some(Json::Text(text)) => text.clone(),
            Some(Json::Null) => {
                self.null_in_slot("id");
                return None;
            }
            _ => {
                self.missing("id");
                return None;
            }
        };
        let validity = match self.root.get("validity") {
            Some(Json::Text(text)) => text.clone(),
            _ => {
                self.missing("validity");
                return None;
            }
        };
        if !words::is_pinned(&words::VALIDITY_WORDS, Some(validity.as_str())) {
            self.bad_word("validity");
            return None;
        }
        let value_slot = self.root.get("value").cloned();
        if value_slot.as_ref() == Some(&Json::Null) {
            // "key present, value null" and "node absent" are two different facts. The peer never
            // emits a null here, so it gets its own code instead of being read as absence.
            self.null_in_slot("value");
            return None;
        }
        if validity == "measured" {
            let value = value_slot.as_ref().and_then(Json::as_number);
            let unit = self.root.get("unit").and_then(|slot| match slot {
                Json::Text(text) => Some(text.clone()),
                _ => None,
            });
            let from = self.root.get("from_update_seq").and_then(Json::as_int);
            let Some(value) = value else {
                self.bad_value("value");
                return None;
            };
            let Some(unit) = unit else {
                self.bad_word("unit");
                return None;
            };
            if !words::is_pinned(&words::UNIT_WORDS, Some(unit.as_str())) {
                self.bad_word("unit");
                return None;
            }
            let Some(from) = from else {
                self.bad_value("from_update_seq");
                return None;
            };
            if from != frame_update_seq {
                self.bad_value("from_update_seq");
                return None;
            }
            return Some(Channel { id, reading: Reading::Measured { value, unit, from_update_seq: from } });
        }
        // The two silent states carry no value, unit or sequence: a number in one of those slots would
        // be this reader inventing a measurement.
        if value_slot.is_some()
            || self.root.get("unit").is_some()
            || self.root.get("from_update_seq").is_some()
        {
            self.bad_value(validity);
            return None;
        }
        Some(Channel {
            id,
            reading: if validity == "node_no_value" { Reading::NodeNoValue } else { Reading::UnknownState },
        })
    }

    fn read_sample(&mut self) -> Option<Frame> {
        let seq = self.require_int("seq")?;
        let update_seq = self.require_int("update_seq")?;
        let planned_tick_ms = self.require_int("planned_tick_ms")?;
        let status_word = self.require_string("status")?;
        let status = match SourceStatus::from_word(&status_word) {
            Some(status) => status,
            None => {
                self.bad_word("status");
                return None;
            }
        };
        // Absent `tick_ms` is the first reply of a session; a `0` there would be a measured interval of
        // zero, and those are two different sentences.
        let tick_ms = match self.root.get("tick_ms") {
            None => None,
            Some(Json::Int(value)) => Some(*value),
            Some(Json::Null) => {
                self.null_in_slot("tick_ms");
                return None;
            }
            Some(_) => {
                self.bad_value("tick_ms");
                return None;
            }
        };
        let mut detail: Option<SourceDetail> = None;
        if let Some(slot) = self.root.get("detail") {
            match slot.as_str().and_then(SourceDetail::from_word) {
                Some(word) => detail = Some(word),
                None if slot == &Json::Null => self.null_in_slot("detail"),
                None => self.bad_word("detail"),
            }
            if self.refusal.is_some() {
                return None;
            }
        }
        let channels = match self.root.get("channels") {
            None => {
                self.missing("channels");
                return None;
            }
            Some(Json::Arr(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items.clone() {
                    match self.read_channel(item, update_seq) {
                        Some(channel) => out.push(channel),
                        None => return None,
                    }
                }
                out
            }
            Some(_) => {
                self.bad_value("channels");
                return None;
            }
        };
        let absent = match self.root.get("absent_channels") {
            None => {
                self.missing("absent_channels");
                return None;
            }
            Some(Json::Arr(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match item.as_str() {
                        Some(text) => out.push(text.to_string()),
                        None => {
                            self.bad_value("absent_channels");
                            return None;
                        }
                    }
                }
                out
            }
            Some(_) => {
                self.bad_value("absent_channels");
                return None;
            }
        };
        // The two refusals the peer's writer enforces, so an inbound line cannot assert more than an
        // outbound one is allowed to.
        if status != SourceStatus::Live && (!channels.is_empty() || !absent.is_empty()) {
            self.bad_value("channels");
            return None;
        }
        if status == SourceStatus::Live && channels.is_empty() && absent.is_empty() {
            self.bad_value("channels");
            return None;
        }
        // A repeated channel id is refused here, while parsing, rather than left for a
        // framing boundary: `decode_line` is called directly by the fixture (and is the
        // crate's public decoder), and `Sample::reading`'s first match must never arbitrate
        // two rows for one id. The scan covers the whole list — a duplicate in the middle or
        // at the end is not hidden by an earlier unique row.
        if let Some(duplicate) = first_duplicate_channel_id(&channels) {
            self.fail(words::CODE_DUPLICATE_KEY, "duplicate_key", format!("channels.{duplicate}"));
            return None;
        }
        Some(Frame::Sample(Sample {
            seq,
            update_seq,
            tick_ms,
            planned_tick_ms,
            status,
            detail,
            channels,
            absent,
        }))
    }

    fn read_bye(&mut self) -> Option<Frame> {
        let seq = self.require_int("seq")?;
        let reason = self.require_string("reason")?;
        if !words::is_pinned(&words::BYE_REASON_WORDS, Some(reason.as_str())) {
            self.bad_word("reason");
            return None;
        }
        Some(Frame::Bye(Bye { seq, reason }))
    }

    fn read_error(&mut self) -> Option<Frame> {
        let seq = self.require_int("seq")?;
        let status_word = self.require_string("status")?;
        let detail_word = self.require_string("detail")?;
        let code = self.require_int("code")?;
        let space_word = self.require_string("code_space")?;
        let status = match SourceStatus::from_word(&status_word) {
            Some(status) => status,
            None => {
                self.bad_word("status");
                return None;
            }
        };
        let detail = match SourceDetail::from_word(&detail_word) {
            Some(detail) => detail,
            None => {
                self.bad_word("detail");
                return None;
            }
        };
        let space = match CodeSpace::from_word(&space_word) {
            Some(space) => space,
            None => {
                self.bad_word("code_space");
                return None;
            }
        };
        if !(0..=u32::MAX as i64).contains(&code) {
            self.bad_value("code");
            return None;
        }
        let diag_id = match self.root.get("diag_id") {
            None => None,
            Some(Json::Text(text)) => Some(text.clone()),
            Some(_) => {
                self.bad_value("diag_id");
                return None;
            }
        };
        Some(Frame::Error(PeerError { seq, status, detail, code: code as u32, code_space: space, diag_id }))
    }

    fn read_diag(&mut self) -> Option<Frame> {
        let diag_id = self.require_string("diag_id")?;
        let code = self.require_int("code")?;
        let space_word = self.require_string("code_space")?;
        let text = self.require_string("text")?;
        let once = self.require_bool("emitted_once")?;
        let space = match CodeSpace::from_word(&space_word) {
            Some(space) => space,
            None => {
                self.bad_word("code_space");
                return None;
            }
        };
        if !once {
            self.bad_value("emitted_once");
            return None;
        }
        if !(0..=u32::MAX as i64).contains(&code) {
            self.bad_value("code");
            return None;
        }
        Some(Frame::Diag(Diag { diag_id, code: code as u32, code_space: space, text }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_line(channels: &str) -> String {
        format!(
            "{{\"msg\":\"sample\",\"seq\":1,\"update_seq\":1,\"planned_tick_ms\":1000,\
             \"status\":\"live\",\"channels\":[{channels}],\"absent_channels\":[]}}"
        )
    }

    fn node_no_value(id: &str) -> String {
        format!("{{\"id\":\"{id}\",\"validity\":\"node_no_value\"}}")
    }

    /// A repeated id is refused by the decoder itself, not only by a later framing boundary.
    /// This is the direct `decode_line` call the fixture makes (fixture.rs:819).
    #[test]
    fn a_repeated_channel_id_in_the_middle_of_the_array_is_refused_while_decoding() {
        let channels = [
            node_no_value("cpu/voltage/0/1"),
            node_no_value("cpu/power/0/0"),
            node_no_value("cpu/power/0/0"),
            node_no_value("cpu/fan/0/1"),
        ]
        .join(",");
        match decode_line(&sample_line(&channels)) {
            Decoded::Refused(refusal) => {
                assert_eq!(refusal.code, words::CODE_DUPLICATE_KEY);
                assert_eq!(refusal.class, "duplicate_key");
                assert_eq!(refusal.field, "channels.cpu/power/0/0");
            }
            other => panic!("a repeated id in the middle decoded as {other:?}"),
        }
    }

    /// The duplicate may be the last row, and its first occurrence may be earlier but not at
    /// index 0: the scan covers the whole array instead of stopping at the first channel.
    #[test]
    fn a_repeated_channel_id_at_the_end_of_the_array_is_refused_while_decoding() {
        let channels = [
            node_no_value("cpu/voltage/0/1"),
            node_no_value("cpu/power/0/0"),
            node_no_value("cpu/fan/0/1"),
            node_no_value("cpu/power/0/0"),
        ]
        .join(",");
        match decode_line(&sample_line(&channels)) {
            Decoded::Refused(refusal) => {
                assert_eq!(refusal.code, words::CODE_DUPLICATE_KEY);
                assert_eq!(refusal.field, "channels.cpu/power/0/0");
            }
            other => panic!("a repeated id at the end decoded as {other:?}"),
        }
        // The first id repeated at the very end is refused by the same scan.
        let channels = [
            node_no_value("cpu/voltage/0/1"),
            node_no_value("cpu/power/0/0"),
            node_no_value("cpu/voltage/0/1"),
        ]
        .join(",");
        assert!(matches!(
            decode_line(&sample_line(&channels)),
            Decoded::Refused(Refusal { field, .. }) if field == "channels.cpu/voltage/0/1"
        ));
    }

    /// Two different ids repeated in one frame name the first repeated id; either way the
    /// whole line is refused rather than arbitrated by `Sample::reading`'s first match.
    #[test]
    fn the_first_repeated_id_names_the_refusal_and_uniqueness_still_decodes() {
        let channels = [
            node_no_value("x"),
            node_no_value("x"),
            node_no_value("cpu/power/0/0"),
            node_no_value("cpu/power/0/0"),
        ]
        .join(",");
        match decode_line(&sample_line(&channels)) {
            Decoded::Refused(refusal) => {
                assert_eq!(refusal.code, words::CODE_DUPLICATE_KEY);
                assert_eq!(refusal.field, "channels.x");
            }
            other => panic!("a frame with two repeated ids decoded as {other:?}"),
        }

        let unique = [
            node_no_value("cpu/voltage/0/1"),
            node_no_value("cpu/power/0/0"),
            node_no_value("cpu/fan/0/1"),
        ]
        .join(",");
        match decode_line(&sample_line(&unique)) {
            Decoded::Frame(Frame::Sample(sample)) => {
                assert_eq!(
                    sample.channels.iter().map(|channel| channel.id.as_str()).collect::<Vec<_>>(),
                    vec!["cpu/voltage/0/1", "cpu/power/0/0", "cpu/fan/0/1"]
                );
                assert_eq!(sample.duplicate_channel_id(), None);
            }
            other => panic!("a unique channel list decoded as {other:?}"),
        }
    }
}
