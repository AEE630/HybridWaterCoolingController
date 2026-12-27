//! The closed word tables, read off the peer (`sidecar-lhm/src/Protocol/Vocabulary.cs`) and off the
//! Rust payload contract (`bypass-gui/src/dto.rs`), transcribed rather than re-derived.
//!
//! One table is the exception, and deliberately so: [`BANNED_SUBSTRINGS`] is a transcription of a gate
//! that changes when the *wire* changes, and the 22-token hand copy survived round 5 by three words too
//! many. Its count and membership are still hand-typed — what
//! `tests::the_banned_table_is_the_gui_gate_wide_table_read_off_disk` adds is a check, not a derivation:
//! it re-reads the gate's two tables off disk (the rev2 fixture until M1 ports `bypass-gui`, then
//! `bypass-gui/src/mock.rs` itself) and compares both, word for word.
//!
//! Two of these tables are **not owned by this crate**: the seven `source.status` words and the nine
//! `source.detail` words belong to `dto.rs::SourceStatus` / `dto.rs::SourceDetail`, and the pinned
//! spellings there are frozen for this wave. This module holds a transcription so the pipe client can
//! check an inbound line against the same closed set, and `tests` below assert the transcription is
//! word-for-word — an assertion that is the only cross-check that exists while `bypass-gui` does not
//! depend on this crate (adding that dependency edge is P3-R-2's job, see §9 of the seat document).
//!
//! The detail set is **nine** on all three ends: the seven this seat transcribed on 2026-10-17 plus
//! `connect_timed_out` and `elevation_required`, which the main session ruled for measured win32 codes
//! 121 and 740 on 2026-10-18 so those two numbers would not reach a panel as bare digits. The peer's
//! `Vocabulary.cs::DetailWords` carries the same nine in the same order and says so out loud — the
//! sidecar's own C08 parses `DETAIL_WORDS` and `dto.rs::SourceDetail::as_str` off disk and compares
//! symmetric differences in both directions, so a widening on one end cannot stay green on another.
//!
//! What the nine may **say**, and from where, is a second axis the tables themselves cannot express.
//! Two of the nine rows are refusals of win32 code 5, and the 2026-10-18 site ruling owns each of them by
//! site rather than by number: `open_refused` is spoken only at an open or a first use of an object, and
//! `elevation_refused` only at the elevation request itself — which this crate never makes, so on this
//! end `open_refused` has four sites, `elevation_refused` has none, and the whole account is in
//! `bypass-pipe/src/winerror.rs`'s module header and its test
//! `the_two_code_5_refusal_words_are_owned_by_their_sites_not_by_the_number`.
//!
//! Everything here is data. A word that no producer can emit is not added "for symmetry", and a word
//! the peer has never sent is not invented at decode time either.

/// `source.status` — the availability word. Spelling owned by `dto.rs::SourceStatus::as_str`.
pub const STATUS_WORDS: [&str; 7] = [
    "live",
    "transport",
    "hardware_absent",
    "ring0_channel_missing",
    "driver_missing",
    "not_permitted",
    "never_tried",
];

/// `source.detail` — the failure vocabulary. Spelling owned by `dto.rs::SourceDetail::as_str`.
/// `prompt_dismissed` and `elevation_refused` are two words on purpose (§8.1 item 3). The last two
/// rows are the words the 2026-10-18 main-session ruling added for codes 121 and 740; they are
/// appended, never inserted, so this table's order stays `dto.rs`'s declaration order.
pub const DETAIL_WORDS: [&str; 9] = [
    "peer_absent",
    "peer_busy",
    "peer_died",
    "open_refused",
    "elevation_refused",
    "prompt_dismissed",
    "ring0_open_failed",
    "connect_timed_out",
    "elevation_required",
];

/// Per-channel four-state validity word (`Vocabulary.cs::ValidityWords`). Registered by P3-S-1 for
/// this seat; the client recognises it and does not merge `node_no_value` into `unknown_state`.
pub const VALIDITY_WORDS: [&str; 3] = ["measured", "node_no_value", "unknown_state"];

/// Handshake self-report state (`Vocabulary.cs::SelfReportStateWords`). `no_producer` is NOT `false`.
pub const SELF_REPORT_STATE_WORDS: [&str; 2] = ["self_reported", "no_producer"];

/// `bye` reasons (`Vocabulary.cs::ByeReasonWords`). A clean close borrows no failure word.
pub const BYE_REASON_WORDS: [&str; 2] = ["operator_requested", "session_end"];

/// Frame discriminators (`Vocabulary.cs::MsgTagWords`). The first four are the periodic surface.
pub const MSG_TAG_WORDS: [&str; 5] = ["hello", "sample", "bye", "error", "diag"];

/// Which integer space a `code` came from (`Vocabulary.cs::CodeSpaceWords`).
pub const CODE_SPACE_WORDS: [&str; 2] = ["win32", "protocol"];

/// Protocol error classes (`Vocabulary.cs::ProtocolErrorClassWords`), index-aligned with
/// [`PROTOCOL_CODES`].
pub const PROTOCOL_ERROR_CLASS_WORDS: [&str; 6] = [
    "unknown_msg",
    "missing_field",
    "duplicate_key",
    "bad_word",
    "bad_value",
    "null_in_reading_slot",
];

/// `identity` (`Vocabulary.cs::IdentityWords`) — **one word**. There is no producer for a confirmed
/// identity in this tree, so the type in `src/frames.rs` has exactly one case and the client cannot
/// construct "identity verified" out of a successful connection (§8.1 item 1).
pub const IDENTITY_WORDS: [&str; 1] = ["unverified"];

/// Reading units (`Vocabulary.cs::UnitWords`), including the honest `no_unit_word` cell.
pub const UNIT_WORDS: [&str; 11] = [
    "w", "c", "rpm", "percent", "mv", "v", "mhz", "gb", "db", "ms", "no_unit_word",
];

/// Where a version string came from (`Vocabulary.cs::VersionBasisWords`).
pub const VERSION_BASIS_WORDS: [&str; 3] = [
    "loaded_assembly_file_version",
    "loaded_assembly_name_version",
    "no_version_fact",
];

/// The peer's own ring0 device-open outcomes (`Vocabulary.cs::Ring0ProbeWords`). Two of these spell
/// pinned words from the other tables (`ring0_channel_missing`, `ring0_open_failed`) because the
/// main-session ruling requires the return code to land in the existing machine words.
pub const RING0_PROBE_WORDS: [&str; 5] = [
    "ring0_channel_open",
    "ring0_channel_missing",
    "ring0_open_failed",
    "ring0_probe_not_run",
    "ring0_code_not_classified",
];

/// Driver existence facts (`Vocabulary.cs::PresenceFactWords`) — service and store are two separate
/// reads, and `*_not_read` is not `*_absent`.
pub const PRESENCE_FACT_WORDS: [&str; 6] = [
    "driver_service_present",
    "driver_service_absent",
    "driver_service_not_read",
    "driver_store_present",
    "driver_store_absent",
    "driver_store_not_read",
];

/// Which call a win32 code came out of (`Vocabulary.cs::CallSiteWords`). Codes are not
/// self-describing, so the call site is the only thing that keeps code 5 from meaning three different
/// sentences in one payload.
pub const CALL_SITE_WORDS: [&str; 11] = [
    "create_named_pipe",
    "connect_named_pipe",
    "wait_named_pipe",
    "create_file_client",
    "read_pipe",
    "write_pipe",
    "disconnect_pipe",
    "device_open",
    "shell_execute",
    "registry_read",
    "nothing_seen",
];

/// The protocol generation this client speaks (`FrameCodec.cs::FrameCodec.ProtoGeneration`).
pub const EXPECTED_PROTO_GEN: i64 = 1;

/// Longest line the peer will emit or accept (`FrameCodec.cs::FrameCodec.MaxLineBytes`).
pub const MAX_LINE_BYTES: usize = 16 * 1024;

pub const CODE_UNKNOWN_MSG: i64 = 1001;
pub const CODE_MISSING_FIELD: i64 = 1002;
pub const CODE_DUPLICATE_KEY: i64 = 1003;
pub const CODE_BAD_WORD: i64 = 1004;
pub const CODE_BAD_VALUE: i64 = 1005;
pub const CODE_NULL_IN_READING_SLOT: i64 = 1006;

/// Index-aligned (code, class) pairs, so a refusal can never invent a class for a code.
pub const PROTOCOL_CODES: [i64; 6] = [
    CODE_UNKNOWN_MSG,
    CODE_MISSING_FIELD,
    CODE_DUPLICATE_KEY,
    CODE_BAD_WORD,
    CODE_BAD_VALUE,
    CODE_NULL_IN_READING_SLOT,
];

/// The tokens the bypass protocol has no producer for — the GUI gate's **wide** table
/// (`bypass-gui/src/mock.rs::the_wire_payload_carries_no_field_the_protocol_has_no_producer_for`, the
/// one that scans the whole rendered payload), which is the strictest of the two frozen Rust tables and
/// therefore the one this client must not fall behind: this crate's output lands in the payload that
/// gate scans.
///
/// **Nineteen, and both the nineteen and the words are still typed by hand here.** This line used to
/// be `[&str; 22]`, transcribed by hand as "short table (15) then the long table's additions (7)" —
/// the long table's additions *as they read before round 5*. Round 5 put bytes 20/21/22
/// (`applied_pump_a_duty` / `applied_pump_b_duty` / `applied_fan_duty`) on the uplink, and the Rust
/// wide table went 22 → 19 with the peer's `Vocabulary.cs::BannedSubstrings` following it down to the
/// same nineteen. The three words that retired (`duty_readback`, `duty_a`, `duty_b`) were **never on
/// the wire** — the emitted keys are `applied_pump_a_duty` and its siblings, which contain none of
/// them — so banning those three never refused a real payload, then or now; the retirement was an
/// accuracy fix, not a loosening of a live refusal. What it pinned then: "no duty readback may reach
/// the wire at all", a claim the wire outgrew. What it pins now: exactly the wide table's nineteen
/// tokens, hand-kept here, and `tests::the_banned_table_is_the_gui_gate_wide_table_read_off_disk`
/// re-reads the gate's tables off disk (the rev2 fixture until M1 ports `bypass-gui`) and compares this
/// one against them, count and membership word by word, so the next widening or retirement reddens
/// here instead of rotting here.
pub const BANNED_SUBSTRINGS: [&str; 19] = [
    "param", "calib", "mode", "pid", "kp", "ki", "can", "ble", "s1", "s2", "lhm", "slip", "esp32",
    "tauri", "webview", "ack", "rtt", "timestamp", "rssi",
];

/// True when `word` is in `table`. Every inbound word goes through this; nothing is accepted because
/// it "looks like" a word.
pub fn is_pinned(table: &[&str], word: Option<&str>) -> bool {
    match word {
        Some(candidate) => table.contains(&candidate),
        None => false,
    }
}

/// Every banned substring of `line`, lowercased, in table order. Same scan shape as
/// `BannedSubstrings.Scan` on the peer: a substring match, not a token match, which is what makes
/// `available` (contains `ble`) and `handed_back` (contains `ack`) unusable as words.
pub fn banned_scan(line: &str) -> Vec<&'static str> {
    let lower = line.to_lowercase();
    BANNED_SUBSTRINGS
        .iter()
        .filter(|token| lower.contains(*token))
        .copied()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_and_detail_tables_are_the_dto_word_sets_in_dto_order() {
        // Transcribed from `bypass-gui/src/dto.rs::SourceStatus::as_str` (seven words) and
        // `dto.rs::SourceDetail::as_str` (nine words since the 2026-10-18 ruling), live code read in
        // this session. If either enum's `as_str` changes spelling, this table must change with it and
        // P3-R-2's mapping tests are where the two ends are wired together.
        assert_eq!(
            STATUS_WORDS.as_slice(),
            &["live", "transport", "hardware_absent", "ring0_channel_missing", "driver_missing", "not_permitted", "never_tried"][..]
        );
        assert_eq!(
            DETAIL_WORDS.as_slice(),
            &["peer_absent", "peer_busy", "peer_died", "open_refused", "elevation_refused", "prompt_dismissed", "ring0_open_failed", "connect_timed_out", "elevation_required"][..]
        );
    }

    #[test]
    fn the_two_split_words_are_kept_split() {
        // Ruling 4 split `no_data` into two words and ruling 8.1/3 split dismissal from refusal. A
        // table that lost either half would let a panel fold them back together.
        assert!(STATUS_WORDS.contains(&"hardware_absent"));
        assert!(STATUS_WORDS.contains(&"ring0_channel_missing"));
        assert!(!STATUS_WORDS.contains(&"no_data"), "the retired word must not come back");
        assert_eq!(STATUS_WORDS.len(), 7);
        assert!(DETAIL_WORDS.contains(&"prompt_dismissed"));
        assert!(DETAIL_WORDS.contains(&"elevation_refused"));
        assert_eq!(DETAIL_WORDS.len(), 9, "seven original words plus the 2026-10-18 additions");
        // And the two additions are kept apart from the words they could have been folded into: 740
        // is this machine's receipt, not the peer's permission claim and not the operator's click.
        assert!(DETAIL_WORDS.contains(&"connect_timed_out"));
        assert!(DETAIL_WORDS.contains(&"elevation_required"));
        assert!(!DETAIL_WORDS.contains(&"not_permitted"), "a status word is not a detail word");
        assert!(!DETAIL_WORDS.contains(&"cancelled"), "the banned-by-substring original spelling");
    }

    #[test]
    fn the_enum_spellings_and_the_transcribed_tables_are_the_same_words_each() {
        // The one cross-check that exists while `bypass-gui` does not depend on this crate: the enums in
        // `src/frames.rs` and the transcribed tables here must agree word for word, in the same order,
        // and both must agree with `dto.rs::SourceStatus::as_str` / `SourceDetail::as_str`. P3-R-2 turns
        // this into a real compile-time pairing by mapping the two ends; until then this is the pin.
        use crate::frames::{SourceDetail, SourceStatus};
        let status: Vec<&str> = [
            SourceStatus::Live,
            SourceStatus::Transport,
            SourceStatus::HardwareAbsent,
            SourceStatus::Ring0ChannelMissing,
            SourceStatus::DriverMissing,
            SourceStatus::NotPermitted,
            SourceStatus::NeverTried,
        ]
        .iter()
        .map(|word| word.as_str())
        .collect();
        assert_eq!(status, STATUS_WORDS.to_vec(), "source.status spelling drift");
        let detail: Vec<&str> = [
            SourceDetail::PeerAbsent,
            SourceDetail::PeerBusy,
            SourceDetail::PeerDied,
            SourceDetail::OpenRefused,
            SourceDetail::ElevationRefused,
            SourceDetail::PromptDismissed,
            SourceDetail::Ring0OpenFailed,
            SourceDetail::ConnectTimedOut,
            SourceDetail::ElevationRequired,
        ]
        .iter()
        .map(|word| word.as_str())
        .collect();
        assert_eq!(detail, DETAIL_WORDS.to_vec(), "source.detail spelling drift");
        // Strength is not allowed to drop when the set grows: this enumerates nine words on each side,
        // and dropping one from `frames.rs` would shorten `detail` against a fixed-length table.
        assert_eq!(detail.len(), 9, "the detail enum lost a variant since the 2026-10-18 ruling");
        assert_eq!(status.len(), 7, "the status set is still seven words");
        // And the two directions of the mapping are inverses, so a decode followed by a render cannot
        // change a word: that is how the panel gets what the peer said, verbatim.
        for word in STATUS_WORDS {
            assert_eq!(SourceStatus::from_word(word).map(SourceStatus::as_str), Some(word), "{word}");
        }
        for word in DETAIL_WORDS {
            assert_eq!(SourceDetail::from_word(word).map(SourceDetail::as_str), Some(word), "{word}");
        }
        // The words that are *not* in the closed sets must not round-trip.
        for bogus in ["no_data", "cancelled", "unavailable", "handed_back", ""] {
            assert_eq!(SourceStatus::from_word(bogus), None, "{bogus} must stay unspellable");
            assert_eq!(SourceDetail::from_word(bogus), None, "{bogus} must stay unspellable");
        }
    }

    #[test]
    fn the_two_rows_of_code_5_stay_two_rows_and_their_sites_stay_named() {
        // The 2026-10-18 site ruling owns the two refusal rows of win32 code 5 by **site**, so the table
        // level job is to keep both rows and both site names available: "open_refused" for an open or a
        // first use of an object, "elevation_refused" for the elevation request itself. A seat that tried
        // to end the ambiguity by dropping either row would be caught here, and so would one that dropped
        // `shell_execute` from the call-site table — the site has to stay nameable precisely because the
        // peer's frames name it. Which of the two rows this crate can actually speak is the judgement in
        // `winerror::classify`, and `winerror`'s
        // `the_two_code_5_refusal_words_are_owned_by_their_sites_not_by_the_number` enumerates all eleven
        // sites against it.
        assert_eq!(DETAIL_WORDS[3], "open_refused");
        assert_eq!(DETAIL_WORDS[4], "elevation_refused");
        assert_ne!(DETAIL_WORDS[3], DETAIL_WORDS[4], "one number is not one sentence");
        assert!(CALL_SITE_WORDS.contains(&"create_file_client"), "the open site stays nameable");
        assert!(CALL_SITE_WORDS.contains(&"device_open"), "and so does the ring0 open");
        assert!(CALL_SITE_WORDS.contains(&"shell_execute"), "and so does the elevation request");
        assert_eq!(CALL_SITE_WORDS.len(), 11, "no site was dropped to make a mapping simpler");
        assert_eq!(DETAIL_WORDS.len(), 9, "and no detail row was dropped either");
    }

    #[test]
    fn identity_has_exactly_one_word_and_it_is_not_verified() {
        assert_eq!(IDENTITY_WORDS.as_slice(), &["unverified"][..]);
        assert!(!is_pinned(&IDENTITY_WORDS, Some("verified")));
        assert!(!is_pinned(&IDENTITY_WORDS, None));
        assert!(is_pinned(&IDENTITY_WORDS, Some("unverified")));
    }

    #[test]
    fn code_and_class_are_index_aligned() {
        assert_eq!(PROTOCOL_CODES.len(), PROTOCOL_ERROR_CLASS_WORDS.len());
        assert_eq!((PROTOCOL_CODES[0], PROTOCOL_ERROR_CLASS_WORDS[0]), (1001, "unknown_msg"));
        assert_eq!((PROTOCOL_CODES[5], PROTOCOL_ERROR_CLASS_WORDS[5]), (1006, "null_in_reading_slot"));
    }

    #[test]
    fn every_pinned_word_passes_the_banned_scan() {
        // The same gate the peer runs over its eleven tables (P3-S-1 C10), because a word this client
        // can spell is a word that can end up in `tick_json`.
        let tables: &[(&str, &[&str])] = &[
            ("status", &STATUS_WORDS),
            ("detail", &DETAIL_WORDS),
            ("validity", &VALIDITY_WORDS),
            ("self_report_state", &SELF_REPORT_STATE_WORDS),
            ("bye_reason", &BYE_REASON_WORDS),
            ("msg_tag", &MSG_TAG_WORDS),
            ("code_space", &CODE_SPACE_WORDS),
            ("protocol_error_class", &PROTOCOL_ERROR_CLASS_WORDS),
            ("identity", &IDENTITY_WORDS),
            ("unit", &UNIT_WORDS),
            ("version_basis", &VERSION_BASIS_WORDS),
            ("ring0_probe", &RING0_PROBE_WORDS),
            ("presence_fact", &PRESENCE_FACT_WORDS),
            ("call_site", &CALL_SITE_WORDS),
        ];
        let mut checked = 0usize;
        for (name, table) in tables {
            for word in *table {
                let hits = banned_scan(word);
                assert!(hits.is_empty(), "word {word} from table {name} collides with {hits:?}");
                checked += 1;
            }
        }
        assert!(checked > 60, "the gate counted {checked} words; a lower number means a table lost words");
    }

    #[test]
    fn the_banned_scan_is_a_substring_scan_not_a_token_scan() {
        // Three real spellings this wave has already proved unusable, asserted rather than remembered.
        assert_eq!(banned_scan("Available"), vec!["ble"]);
        assert_eq!(banned_scan("handed_back"), vec!["ack"]);
        assert_eq!(banned_scan("sidecar-lhm"), vec!["lhm"], "a directory name is not a payload token");
        assert!(banned_scan("unavailable").contains(&"ble"));
        assert!(banned_scan("{\"status\":\"live\"}").is_empty());
    }

    /// A repository file read relative to `CARGO_MANIFEST_DIR` (= `bypass-pipe/`). The same move
    /// `bypass-feed/src/constants.rs` makes for `host-frozen`: a cross-crate pin compares the live text
    /// off disk, because a copy of it is exactly the thing that rots.
    fn read_repo_file(rel: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
        std::fs::read_to_string(&path).unwrap_or_else(|error| {
            panic!("cannot read {} for the banned-table pin: {error}", path.display())
        })
    }

    /// Every `"…"` word inside a bracket body that contains no nested brackets.
    fn quoted_words(body: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut current = String::new();
        let mut inside = false;
        for ch in body.chars() {
            if ch == '"' {
                if inside {
                    out.push(std::mem::take(&mut current));
                }
                inside = !inside;
            } else if inside {
                current.push(ch);
            }
        }
        out
    }

    /// The `for banned in [ … ]` tables declared in `bypass-gui/src/mock.rs`, in declaration order.
    /// Prose that merely *names* the construct is not a table: only whitespace may stand between the
    /// phrase and its `[`, which is what keeps the file's own comment about "the two `for banned in`
    /// tables" from being parsed as a third one.
    fn mock_banned_tables(mock: &str) -> Vec<Vec<String>> {
        const NEEDLE: &str = "for banned in";
        let mut tables = Vec::new();
        let mut from = 0usize;
        while let Some(offset) = mock[from..].find(NEEDLE) {
            let at = from + offset;
            let after = mock[at + NEEDLE.len()..].trim_start_matches([' ', '\t', '\r', '\n']);
            if let Some(body) = after
                .strip_prefix('[')
                .and_then(|rest| rest.find(']').map(|end| &rest[..end]))
            {
                tables.push(quoted_words(body));
            }
            from = at + NEEDLE.len();
        }
        tables
    }

    /// [`BANNED_SUBSTRINGS`] is a transcription, so it needs the pin a transcription cannot give itself:
    /// this compares it against `mock.rs` read off disk, membership and count together, and types no
    /// width anywhere. The GUI gate owns two frozen tables with different scan scopes and the wide one
    /// (the whole rendered payload, hex view included) is the strictest, so it is the one this client
    /// must never fall behind — the payload this crate produces is what that gate scans.
    ///
    /// Round 5 is why this case exists: the transcription kept three tokens (`duty_readback`, `duty_a`,
    /// `duty_b`) after the uplink bytes 20/21/22 gave them producers, so the client was refusing words
    /// the product emits while the gate had already stopped banning them.
    #[test]
    fn the_banned_table_is_the_gui_gate_wide_table_read_off_disk() {
        // rev2 does not carry bypass-gui yet, so "off disk" is served by
        // `tests/fixtures/gui_mock_banned_tables.txt`: a checked-in, verbatim copy of the gate's two
        // tables, annotated as a fixture. Only the source path changed; every assertion below still
        // compares BANNED_SUBSTRINGS against the gate text, membership and order included.
        //
        // M1 RE-CONNECTION POINT: when bypass-gui lands in rev2, delete the fixture and restore
        // `read_repo_file("../bypass-gui/src/mock.rs")`. Keep the assertions as they are.
        let mock = read_repo_file("tests/fixtures/gui_mock_banned_tables.txt");
        let tables = mock_banned_tables(&mock);
        assert_eq!(
            tables.len(),
            2,
            "`mock.rs` must declare exactly two `for banned in` tables, or which one this \
             transcription follows is no longer decided by the text: {tables:?}"
        );
        let wide = tables.iter().max_by_key(|t| t.len()).expect("two tables parsed above");
        let narrow = tables.iter().min_by_key(|t| t.len()).expect("two tables parsed above");
        assert!(
            wide.len() > narrow.len(),
            "the two scan scopes must stay distinguishable by size, or max/min picks arbitrarily: \
             wide {} vs narrow {}",
            wide.len(),
            narrow.len()
        );
        // The narrow table is contained in the wide one, which is what makes the wide one the ceiling
        // this transcription has to sit on.
        for word in narrow {
            assert!(
                wide.contains(word),
                "the narrow table grew a word the wide table does not ban: {word}"
            );
        }
        assert_eq!(
            BANNED_SUBSTRINGS.to_vec(),
            *wide,
            "words.rs::BANNED_SUBSTRINGS ⇔ mock.rs's wide `for banned in` table must be the same words \
             in the same order; this client may not ban what the gate emits, nor allow what it refuses"
        );
        // The retirement is the direction this pin exists to keep: a re-added duty token means someone
        // un-sent bytes 20/21/22, and that is a contract change, not a word-list change.
        for retired in ["duty_readback", "duty_a", "duty_b"] {
            assert!(
                !BANNED_SUBSTRINGS.contains(&retired),
                "`{retired}` is produced by uplink byte 20/21/22 since round 5; banning it here would \
                 make this client refuse a word the gate itself emits"
            );
            assert!(
                !wide.iter().any(|word| word == retired),
                "`{retired}` is back in the gate's wide table while this file still claims round 5 gave \
                 it a producer — the two ends must be re-derived together"
            );
        }
    }
}
