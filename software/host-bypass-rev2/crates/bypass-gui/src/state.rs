//! Engine state: the board's 1 Hz `st` line, its host-side freshness, and the `note` object.
//!
//! Ported from the debug station's `bypass-gui/src/link.rs` in M2-1a. Two pieces of the engine
//! state machine live here, and nothing else:
//!
//! 1. [`StateTracker`] — the accumulator that lets the board's applied state survive the raw text
//!    scrolling out of the debug log. It holds the newest parsed line (the LIBRARY's own
//!    `StateLine`, not a GUI-side re-parse), the newest line's raw text for the strict pass, and
//!    the two counters the payload republishes. `snapshot` is the projection the tick reads:
//!    the newest state with its **host-side arrival age** recomputed, plus the two counters.
//!
//!    `age_ms`/`stale` are arrival ages on purpose: the wire line carries no queueing timestamp, so
//!    nothing on a real capture can tell an operator when the board actually wrote it. That is what
//!    makes a retained burst honest rather than papered over — when a board that had been
//!    transmitting nothing comes back, its queued `st` lines arrive with a small age and old content,
//!    and the signals for *that* are `link.stale` plus the gap in `rx_frames`, not a fabricated
//!    content age the serial engine could never reproduce.
//!
//! 2. [`build_note`] — the `note` object, built from the two newest library results. Nothing is
//!    recomputed: `status_unknown` is `TelemetryPacket::unknown_status_note` on the newest telemetry
//!    frame (the library note verbatim), and `state_domain`/`state_strict_ok` come from
//!    [`StateTracker::state_note`], which calls `state_line_domain_issues` and
//!    `parse_state_line_strict` on the same objects the panel renders.
//!
//! Wired in M2-1b for the serial engine's read path: `SerialIo::service` drains the debug queue,
//! feeds [`StateTracker`] and publishes `state`/`note` in the same tick. Since M2-1d the debug
//! control fixture formats its own model `st` line and feeds it through the **same** tracker, so
//! `state`/`note` are populated there by the one parser as well.
//!
//! Lock discipline (67 §4.1): `ingest`/`snapshot` are `&mut self`/`&self` on an object the engine
//! owns, so they run inside `Hub::engine` and do no I/O and no allocation beyond one `String` per
//! state line. Nothing here may ever serialise or touch a disk.

#![allow(dead_code)] // a few tracker accessors are read by tests only; the read path is wired.

use std::time::Instant;

use bypass_core::{
    debug_payload_is_single_line, parse_state_line, parse_state_line_strict,
    state_line_domain_issues, StateLine, TelemetryPacket,
};

use crate::dto::{NoteDto, StateDto};

/// How old a telemetry snapshot may get before `link.stale` is raised. Firmware streams telemetry
/// continuously, so anything past one second is a dead or unplugged stream rather than a slow
/// device.
pub const STALE_MS: u64 = 1000;

/// Same judgement for the 1 Hz `st` line: two and a half seconds of silence means the board stopped
/// reporting its applied state, which is exactly when the panel must stop looking current.
pub const STATE_STALE_MS: u64 = 2500;

/// Upper bound of firmware debug lines taken out of the queue per tick. At 20 Hz this is 1280
/// lines/s against a firmware pump that cannot move more than 200 lines/s, so this bound is never
/// the constraint and no line is ever left behind here.
pub const DEBUG_DRAIN_PER_TICK: usize = 64;

/// One parsed `st` line with the instant it arrived on this host.
#[derive(Debug, Clone)]
struct StampedState {
    at: Instant,
    state: StateDto,
}

/// Accumulates the board's 1 Hz `st` line so it survives the raw text scrolling out of the debug
/// log.
///
/// Both engines feed the *same* parser the library exports (`bypass_core::parse_state_line`), which
/// is what keeps the state panel honest in exactly one place.
#[derive(Debug, Default, Clone)]
pub struct StateTracker {
    latest: Option<StampedState>,
    /// The newest parsed `st` line as the LIBRARY's own `StateLine`, kept so `note` can hand
    /// `state_line_domain_issues` and `parse_state_line_strict` the same object the panel renders —
    /// not a GUI-side re-parse. `None` until a state line has arrived this session.
    latest_line: Option<StateLine>,
    /// The newest state line's raw text, kept for the strict pass (`parse_state_line_strict` takes
    /// text, not a struct). Reset alongside `latest_line` so the two never disagree.
    latest_text: Option<String>,
    lines: u64,
    fragments: u64,
}

impl StateTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.latest = None;
        self.latest_line = None;
        self.latest_text = None;
        self.lines = 0;
        self.fragments = 0;
    }

    /// Feed one drained debug line, stamped with this host's arrival instant. Returns true when the
    /// line was a state line.
    ///
    /// Invariant, asserted rather than worked around, and asserted with the library's own predicate
    /// (`debug_payload_is_single_line`) so engine and library check the same thing: the firmware
    /// writes one whole line per `5A A6` debug frame, so a host-side reassembly buffer would be dead
    /// weight. A payload failing the predicate is counted visibly instead of being silently glued
    /// back together.
    pub fn ingest_at(&mut self, line: &str, at: Instant) -> bool {
        if !debug_payload_is_single_line(line.as_bytes()) {
            self.fragments += 1;
            debug_assert!(
                false,
                "debug frame carried a fragment: the firmware guarantees one whole line \
                 per frame, so host-side reassembly must not be added to cover this up"
            );
        }
        match parse_state_line(line) {
            Some(parsed) => {
                self.lines += 1;
                // Keep the library's parsed struct and the raw text for `note` before the struct is
                // partly consumed into the DTO below, so the panel and the dissector read the very
                // same library result rather than a second parse.
                self.latest_line = Some(parsed.clone());
                self.latest_text = Some(line.to_string());
                self.latest = Some(StampedState {
                    at,
                    state: StateDto {
                        owner: parsed.owner.clone(),
                        ocp: parsed.ocp,
                        arm: parsed.arm,
                        pa: parsed.pa,
                        pb: parsed.pb,
                        fn_duty: parsed.fn_duty,
                        sw: parsed.sw,
                        cur: parsed.cur,
                        age_ms: 0,
                        stale: false,
                    },
                });
                true
            }
            None => false,
        }
    }

    /// Feed one drained debug line, stamped now.
    pub fn ingest(&mut self, line: &str) -> bool {
        self.ingest_at(line, Instant::now())
    }

    /// The `state_domain` / `state_strict_ok` half of the `note` object, sourced by calling the
    /// library on the newest state line it already parsed — nothing recomputed here.
    ///
    /// Returns `(domain_issues, strict_ok)`:
    /// * `domain_issues` is `state_line_domain_issues` on the newest parsed line (empty when in
    ///   today's producer domain).
    /// * `strict_ok` is whether the newest line survives `parse_state_line_strict`, or `None` when
    ///   no state line has arrived — a missing line must not read as a rejected one.
    pub fn state_note(&self) -> (Vec<String>, Option<bool>) {
        match &self.latest_line {
            Some(line) => {
                let issues = state_line_domain_issues(line);
                let strict = self
                    .latest_text
                    .as_deref()
                    .map(|text| parse_state_line_strict(text).is_some());
                (issues, strict)
            }
            None => (Vec::new(), None),
        }
    }

    /// Latest state with age recomputed against `now`, plus the two counters.
    ///
    /// `now` is data rather than a clock read so the stale bound can be judged exactly, the same
    /// discipline `FeedClock` applies to the feed ladder's dt.
    pub fn snapshot_at(&self, now: Instant) -> (Option<StateDto>, u64, u64) {
        let state = self.latest.as_ref().map(|stamped| {
            let mut state = stamped.state.clone();
            state.age_ms = now
                .checked_duration_since(stamped.at)
                .map(|elapsed| elapsed.as_millis() as u64)
                .unwrap_or(0);
            state.stale = state.age_ms > STATE_STALE_MS;
            state
        });
        (state, self.lines, self.fragments)
    }

    /// [`StateTracker::snapshot_at`] against this host's clock: the projection a tick reads.
    pub fn snapshot(&self) -> (Option<StateDto>, u64, u64) {
        self.snapshot_at(Instant::now())
    }
}

/// Build the `note` object from the two newest library results. Nothing is recomputed here:
/// * `status_unknown` is `TelemetryPacket::unknown_status_note` on the newest telemetry frame (the
///   library note verbatim, containing its own English word "can"; not rewritten, because that
///   would fork the library's one diagnostic — see the note in `dto::NoteDto`).
/// * `state_domain` / `state_strict_ok` come from [`StateTracker::state_note`], which calls
///   `state_line_domain_issues` and `parse_state_line_strict`.
///
/// `telem` is the newest telemetry packet, if any has arrived this session.
pub fn build_note(telem: Option<&TelemetryPacket>, tracker: &StateTracker) -> NoteDto {
    let (state_domain, state_strict_ok) = tracker.state_note();
    NoteDto {
        status_unknown: telem.and_then(TelemetryPacket::unknown_status_note),
        state_domain,
        state_strict_ok,
        legacy_readback: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{build_note, StateTracker, STALE_MS, STATE_STALE_MS};
    use bypass_core::TelemetryPacket;
    use std::time::{Duration, Instant};

    /// A line today's firmware can print: `pa`/`pb`/`fn` inside the 0..=100 producer domain and
    /// `sw` inside the host mask.
    const CLEAN: &str = "st own=host ocp=0 arm=1 pa=40 pb=40 fn=25 sw=7 cur=820";

    /// The arrival stamp is the host's, not the board's, and the snapshot recomputes the age from
    /// it every time it is asked — never from a cached number.
    #[test]
    fn a_state_line_is_stamped_by_arrival_and_ages_on_the_hosts_clock() {
        let t0 = Instant::now();
        let mut tracker = StateTracker::new();
        assert!(tracker.ingest_at(CLEAN, t0), "a clean st line must parse");
        let (state, lines, fragments) = tracker.snapshot_at(t0 + Duration::from_millis(700));
        let state = state.expect("a parsed line must project");
        assert_eq!(state.age_ms, 700);
        assert!(!state.stale);
        assert_eq!((lines, fragments), (1, 0));
        // The fields are the library's, field for field.
        assert_eq!(state.owner, "host");
        assert_eq!((state.ocp, state.arm, state.pa, state.pb), (0, 1, 40, 40));
        assert_eq!((state.fn_duty, state.sw, state.cur), (25, 7, 820));

        let (later, _, _) = tracker.snapshot_at(t0 + Duration::from_millis(1200));
        assert_eq!(later.expect("still held").age_ms, 1200);
    }

    /// The two freshness bounds are numbers the contract states (1000 ms telemetry, 2500 ms `st`),
    /// and the `st` one bites only PAST its bound — `>` not `>=`.
    #[test]
    fn the_state_stale_bound_is_two_and_a_half_seconds_and_a_missing_line_is_absent_not_stale() {
        assert_eq!(STALE_MS, 1000, "the telemetry staleness bound moved");
        assert_eq!(STATE_STALE_MS, 2500, "the state staleness bound moved");
        let t0 = Instant::now();
        let mut tracker = StateTracker::new();
        // Nothing arrived: `state` is absent, and absence is not a stale reading — even long after
        // the bound has passed.
        assert_eq!(tracker.snapshot_at(t0).0, None);
        assert_eq!(tracker.snapshot_at(t0 + Duration::from_secs(60)).0, None);
        tracker.ingest_at(CLEAN, t0);

        let (at_bound, _, _) = tracker.snapshot_at(t0 + Duration::from_millis(STATE_STALE_MS));
        assert!(
            !at_bound.expect("held").stale,
            "a line exactly at the bound is still current"
        );
        let (past, _, _) = tracker.snapshot_at(t0 + Duration::from_millis(STATE_STALE_MS + 1));
        assert!(past.expect("held").stale, "one ms past the bound is stale");
    }

    /// A line the grammar cannot parse is not a state line: it is counted as nothing, it does not
    /// replace the newest state, and it does not fabricate a `?` owner.
    #[test]
    fn a_line_the_grammar_cannot_parse_is_not_a_state_line_and_the_counter_says_so() {
        let mut tracker = StateTracker::new();
        for line in ["boot v1.2", "st own=host", "st own=host ocp=0 arm=1 pa=40"] {
            assert!(!tracker.ingest(line), "{line:?} was read as a state line");
        }
        let (state, lines, fragments) = tracker.snapshot();
        assert_eq!(state, None);
        assert_eq!((lines, fragments), (0, 0));

        // A real line after the noise is still the first one counted.
        assert!(tracker.ingest(CLEAN));
        let (state, lines, _) = tracker.snapshot();
        assert_eq!(lines, 1);
        assert_eq!(state.expect("held").owner, "host");
    }

    /// The `note` object is the two library answers, never a host-side re-derivation: the status
    /// word comes from the frame's own unknown bits, and the domain verdict from the same parsed
    /// line the panel renders.
    #[test]
    fn the_note_speaks_the_librarys_words_for_the_status_byte_and_the_state_domain() {
        // bit6 is `BYPASS_STATUS_SPARE`: named in the header, never written by this firmware, so a
        // frame carrying it is not of a generation this host understands.
        let unknown = TelemetryPacket {
            status_flags: 0x40,
            ..TelemetryPacket::default()
        };
        let known = TelemetryPacket {
            status_flags: 0x3F,
            ..TelemetryPacket::default()
        };
        let mut tracker = StateTracker::new();
        let note = build_note(Some(&unknown), &tracker);
        assert_eq!(note.status_unknown, unknown.unknown_status_note());
        assert!(
            note.status_unknown.is_some(),
            "bit6 must be reported, not ignored"
        );
        assert_eq!((note.state_domain.len(), note.state_strict_ok), (0, None));
        assert_eq!(build_note(Some(&known), &tracker).status_unknown, None);
        assert_eq!(build_note(None, &tracker).status_unknown, None);

        // `pa=120` parses (the wire allows 0..=255) but is above what this firmware can hold.
        assert!(tracker.ingest("st own=host ocp=0 arm=1 pa=120 pb=40 fn=25 sw=7 cur=820"));
        let note = build_note(None, &tracker);
        assert_eq!(note.state_domain.len(), 1, "{:?}", note.state_domain);
        assert_eq!(note.state_strict_ok, Some(false));
        assert!(
            note.status_unknown.is_none(),
            "no frame means no status word"
        );

        // The clean line inverts both fields, so neither arm is a constant.
        let mut clean = StateTracker::new();
        assert!(clean.ingest(CLEAN));
        let note = build_note(None, &clean);
        assert!(note.state_domain.is_empty(), "{:?}", note.state_domain);
        assert_eq!(note.state_strict_ok, Some(true));
    }

    /// `reset` is a session boundary: the line, the text behind the strict pass and both counters
    /// go together, so no field can describe a line the others forgot.
    #[test]
    fn reset_forgets_the_line_the_text_and_the_counters_together() {
        let mut tracker = StateTracker::new();
        tracker.ingest("st own=host ocp=0 arm=1 pa=120 pb=40 fn=25 sw=7 cur=820");
        assert_eq!(tracker.snapshot().1, 1);
        assert_eq!(tracker.state_note().1, Some(false));
        tracker.reset();
        assert_eq!(tracker.snapshot(), (None, 0, 0));
        assert_eq!(tracker.state_note(), (Vec::new(), None));
    }
}
