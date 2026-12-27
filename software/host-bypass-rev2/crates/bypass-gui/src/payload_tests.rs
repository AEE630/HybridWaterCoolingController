//! DTO contract cases ported from the debug station's `payload_tests.rs` (M1-A2).
//!
//! The legacy file compared two renderers — the hand-written `json.rs` and serde —
//! byte for byte. M1 has exactly one renderer (serde, through
//! `serde_json::to_string`, which is the call `tauri`'s `emit` makes), so a port
//! keeps every assertion that can be made against that one writer and drops the
//! comparison half. Expected strings and numbers are the legacy ones, unchanged.
//!
//! The 19 legacy cases and their disposition:
//!
//! | legacy case | here |
//! | --- | --- |
//! | `a_fully_populated_tick_renders_identically_under_both_writers` | literal-shape assertions in [`a_fully_populated_tick_keeps_the_frozen_literal_shapes`] |
//! | `an_all_none_tick_keeps_every_absent_field_a_null_rather_than_a_missing_key` | same name, the markers that exist in the 16-key M3-S1 tick |
//! | `an_absent_applied_duty_is_a_null_object_and_never_a_zero_reading` | same name |
//! | `a_none_tagged_unit_with_empty_hex_renders_as_the_hand_writer_does` | [`a_none_tagged_unit_with_empty_hex_keeps_its_labels`] |
//! | `an_ungated_dissect_field_renders_gate_as_null` | same name (M2-3: one renderer, so the field shape is asserted directly) |
//! | `every_optional_present_together_still_matches` | same name |
//! | `integral_telemetry_floats_keep_the_hand_writers_spelling` | same name (the reference spelling is now serde's) |
//! | `serde_float_text_equals_f32_display_across_the_protocols_domain` | same name |
//! | `negative_zero_is_the_one_documented_residual_difference` | same name, minus the hand-writer comparison |
//! | `to_value_agrees_where_the_value_model_can_hold_the_number` | same name, minus the hand-writer tree |
//! | `a_stopped_heartbeat_renders_its_reason_and_null_age_under_both_writers` | [`a_stopped_heartbeat_renders_its_reason_and_null_age`] |
//! | `serde_neither_renames_nor_invents_a_single_key` | same name |
//! | `owner_undefined_survives_both_renderers_unchanged` | [`owner_undefined_survives_the_renderer_unchanged`] |
//! | `a_populated_authority_feedforward_and_source_match_byte_for_byte_under_both_writers` | [`a_populated_authority_feedforward_and_source_keep_their_frozen_shapes`] (M3-S1: one renderer, literal shape) |
//! | `the_round_two_objects_are_appended_after_note_and_move_no_existing_key` | the appended tail keeps growing; M3-S1 appends `feedforward` last, covered by `dto::tick_dto_has_the_frozen_sixteen_keys_in_order` |
//! | `the_closed_word_sets_are_the_only_words_either_writer_can_emit` | source half in [`the_source_word_sets_are_the_only_words_the_renderer_can_emit`] (the ported `source_state` owns those enums); `ControlIntent`/`EffectVerdict` do not exist in M1 |
//! | `the_detail_set_is_nine_words_and_the_two_youngest_never_borrow_a_permission_word` | same name, against the ported source enums |
//! | `feedforward_shares_one_pump_component_and_never_touches_the_command_surface` | [`feedforward_shares_one_pump_component_and_never_touches_the_command_surface`] (M3-S1) |
//! | `a_zero_feed_value_stays_a_zero_and_an_absent_one_stays_null` | [`a_zero_feed_value_stays_a_zero_and_an_absent_one_stays_null`] (M3-S1) |
//!
//! Two assertions the legacy `assert_renderers_agree` helper supplied are kept here
//! as their own case, because no single legacy case owned them: the nested objects'
//! key orders ([`nested_objects_keep_the_frozen_key_orders`]).

use crate::authority::{AuthorityDto, ControlIntent, EffectVerdict};
use crate::dto::{
    CommandDto, CountersDto, Engine, FeedforwardDto, HeartbeatDto, LinkDto, NoteDto, StateDto,
    TelemetryDto, TickDto, WireDto, WireEntryDto,
};
use crate::source_state::{SourceDetail, SourceDto, SourceStatus};

/// Top-level emission order, restated independently of `dto.rs`'s own test.
const TICK_KEYS: [&str; 16] = [
    "engine",
    "link",
    "telemetry",
    "state",
    "counters",
    "debug",
    "command",
    "wire",
    "note",
    "schema_version",
    "seq",
    "produced_at_ms",
    "session_id",
    "source",
    "authority",
    "feedforward",
];
const FEEDFORWARD_KEYS: [&str; 7] = [
    "active",
    "total_power_w",
    "filtered_power_w",
    "normalized",
    "ff_pump",
    "ff_fan",
    "max_power_w",
];
const AUTHORITY_KEYS: [&str; 5] = [
    "armed",
    "released",
    "intent",
    "last_change_age_ms",
    "effect_verdict",
];
const SOURCE_KEYS: [&str; 7] = [
    "status",
    "age_ms",
    "detail",
    "proto_generation",
    "lib_version",
    "driver_version",
    "power_w",
];

const TELEMETRY_KEYS: [&str; 24] = [
    "frame_index",
    "age_ms",
    "t_water_in_c",
    "t_water_out_c",
    "t_ambient_c",
    "delta_t_c",
    "rpm_pump_a",
    "rpm_pump_b",
    "rpm_fan",
    "flow_lpm",
    "current_ma",
    "adc_ok",
    "aht_ok",
    "ina_ok",
    "oc_latched",
    "sw_pump_a",
    "sw_pump_b",
    "sw_fan",
    "status_flags",
    "owner",
    "owner_name",
    "applied_pump_a_duty",
    "applied_pump_b_duty",
    "applied_fan_duty",
];
const STATE_KEYS: [&str; 10] = [
    "owner", "ocp", "arm", "pa", "pb", "fn_duty", "sw", "cur", "age_ms", "stale",
];
const COMMAND_KEYS: [&str; 6] = ["pump_a", "pump_b", "fan", "switches", "seq", "self_test"];
const LINK_KEYS: [&str; 7] = ["open", "port", "baud", "alive", "stale", "error", "heartbeat"];
const HEARTBEAT_KEYS: [&str; 5] = ["expected_ms", "sent", "age_ms", "running", "reason"];
const COUNTER_KEYS: [&str; 12] = [
    "tx_frames",
    "rx_frames",
    "rx_checksum_errors",
    "rx_debug_frames",
    "rx_debug_dropped",
    "rx_state_lines",
    "state_line_fragments",
    "tx_bytes",
    "rx_bytes",
    "rx_debug_line_violations",
    "debug_lines_evicted",
    "wire_units_none",
];
const WIRE_OBJECT_KEYS: [&str; 4] = ["capacity", "total", "missed", "entries"];
const WIRE_ENTRY_KEYS: [&str; 6] = ["n", "t", "dir", "tag", "len", "hex"];
const NOTE_KEYS: [&str; 3] = ["status_unknown", "state_domain", "state_strict_ok"];

// ---------------------------------------------------------------------------------------------
// text-level helpers: key order and object isolation, read off the serialised string
// ---------------------------------------------------------------------------------------------

/// The balanced `{..}` / `[..]` starting at `open`. String-aware, because a debug line
/// or a note may carry a brace inside its text.
fn balanced(json: &str, open: usize) -> &str {
    let bytes = json.as_bytes();
    assert!(
        open < bytes.len() && matches!(bytes[open], b'{' | b'['),
        "expected an opening brace at {open} of {json}"
    );
    let own_close = if bytes[open] == b'{' { b'}' } else { b']' };
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (i, byte) in bytes.iter().enumerate().skip(open) {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    assert_eq!(*byte, own_close, "mismatched close at {i} of {json}");
                    return &json[open..=i];
                }
            }
            _ => {}
        }
    }
    panic!("no balanced close for the value opened at {open} of {json}");
}

/// Every quoted string that is followed by `:`, i.e. every key, in written order and at
/// any depth. Array elements are strings too, and they are followed by `,` or a close
/// bracket, so they are correctly not counted as keys.
fn all_keys(json: &str) -> Vec<&str> {
    let mut keys = Vec::new();
    let bytes = json.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'"' {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < bytes.len() {
            match bytes[j] {
                b'\\' => j += 2,
                b'"' => break,
                _ => j += 1,
            }
        }
        let text = &json[i + 1..j];
        if bytes.get(j + 1) == Some(&b':') {
            keys.push(text);
        }
        i = j + 1;
    }
    keys
}

/// Keys of the object that `marker` introduces, or `None` when that key holds `null` or
/// an array instead of an object.
fn value_object_keys<'a>(json: &'a str, marker: &str) -> Option<Vec<&'a str>> {
    let at = json.find(marker)? + marker.len();
    let rest = json[at..].trim_start();
    if !rest.starts_with('{') {
        return None;
    }
    Some(object_keys(balanced(json, json.len() - rest.len())))
}

/// Keys of the payload's top-level object, in written order.
fn top_keys(json: &str) -> Vec<&str> {
    object_keys(balanced(json, 0))
}

/// The depth-one keys of a complete object, in written order.
fn object_keys(obj: &str) -> Vec<&str> {
    assert!(obj.starts_with('{'), "not an object: {obj}");
    let mut keys = Vec::new();
    let mut depth = 0usize;
    let bytes = obj.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let mut j = i + 1;
            while j < bytes.len() {
                match bytes[j] {
                    b'\\' => j += 2,
                    b'"' => break,
                    _ => j += 1,
                }
            }
            if depth == 1 && bytes.get(j + 1) == Some(&b':') {
                keys.push(&obj[i + 1..j]);
            }
            i = j + 1;
        } else {
            match bytes[i] {
                b'{' | b'[' => depth += 1,
                b'}' | b']' => depth -= 1,
                _ => {}
            }
            i += 1;
        }
    }
    keys
}

// ---------------------------------------------------------------------------------------------
// populated DTOs (the legacy builders, field for field)
// ---------------------------------------------------------------------------------------------

fn link(error: Option<&str>) -> LinkDto {
    LinkDto {
        open: true,
        port: "COM9".to_string(),
        baud: 115_200,
        alive: true,
        stale: false,
        error: error.map(str::to_string),
        heartbeat: HeartbeatDto {
            expected_ms: 500,
            sent: 3,
            age_ms: Some(120),
            running: true,
            reason: None,
        },
    }
}

fn telemetry(t_in: f32, t_out: f32, ambient: f32, delta: f32, flow: f32) -> TelemetryDto {
    TelemetryDto {
        // past u32 range, so a widened or truncated number cannot slip through as equal
        frame_index: 4_294_967_296,
        age_ms: 37,
        t_water_in_c: t_in,
        t_water_out_c: t_out,
        t_ambient_c: ambient,
        delta_t_c: delta,
        rpm_pump_a: 2413,
        rpm_pump_b: 0,
        rpm_fan: 1107,
        flow_lpm: flow,
        current_ma: -1234,
        adc_ok: true,
        aht_ok: false,
        ina_ok: true,
        oc_latched: false,
        sw_pump_a: true,
        sw_pump_b: false,
        sw_fan: true,
        status_flags: 0x81,
        // Deliberately an UNDEFINED owner byte rather than a legal one, and the
        // library's word for it. A byte 19 the host cannot explain reaches the page as
        // `3` and `"?"`, and the renderer must not normalise it into a real owner.
        owner: 3,
        owner_name: "?",
        // Chosen the way the undefined owner is: one value OUTSIDE the stated 0..=100
        // domain (200), one real zero (0 — a duty the board is holding at zero, which
        // must never be confused with the no-frame case), and one at the ceiling (100).
        applied_pump_a_duty: 200,
        applied_pump_b_duty: 0,
        applied_fan_duty: 100,
    }
}

fn state() -> StateDto {
    StateDto {
        owner: "fs".to_string(),
        ocp: 1,
        arm: 0,
        pa: 100,
        pb: 0,
        fn_duty: 42,
        sw: 0b101,
        cur: 2100,
        age_ms: 913,
        stale: true,
    }
}

fn counters() -> CountersDto {
    CountersDto {
        tx_frames: 512,
        rx_frames: 4096,
        rx_checksum_errors: 3,
        rx_debug_frames: 900,
        rx_debug_dropped: 1,
        rx_state_lines: 61,
        state_line_fragments: 0,
        tx_bytes: 6_144,
        rx_bytes: 82_820,
        rx_debug_line_violations: 0,
        debug_lines_evicted: 7,
        wire_units_none: 12,
    }
}

fn command() -> CommandDto {
    CommandDto {
        pump_a: 80,
        pump_b: 0,
        fan: 55,
        switches: 0b1011,
        seq: 200,
        self_test: true,
    }
}

fn entry(n: u64, dir: &'static str, tag: &'static str, len: usize, hex: &str) -> WireEntryDto {
    WireEntryDto {
        n,
        t: n * 5,
        dir,
        tag,
        len,
        hex: hex.to_string(),
    }
}

fn wire(entries: Vec<WireEntryDto>) -> WireDto {
    WireDto {
        capacity: bypass_core::WIRE_RING_CAPACITY,
        total: 200,
        missed: 4,
        entries,
    }
}

fn note(status_unknown: Option<&str>, state_domain: Vec<&str>, strict: Option<bool>) -> NoteDto {
    NoteDto {
        status_unknown: status_unknown.map(str::to_string),
        state_domain: state_domain.iter().map(|s| s.to_string()).collect(),
        state_strict_ok: strict,
        legacy_readback: None,
    }
}

fn feedforward(
    active: bool,
    total: Option<f32>,
    filtered: Option<f32>,
    normalized: Option<f32>,
    pump: Option<f32>,
    fan: Option<f32>,
    max: Option<f32>,
) -> FeedforwardDto {
    FeedforwardDto {
        active,
        total_power_w: total,
        filtered_power_w: filtered,
        normalized,
        ff_pump: pump,
        ff_fan: fan,
        max_power_w: max,
    }
}

fn rich_tick(
    telemetry: Option<TelemetryDto>,
    state: Option<StateDto>,
    command: Option<CommandDto>,
    entries: Vec<WireEntryDto>,
    n: NoteDto,
) -> TickDto {
    TickDto {
        engine: Engine::Serial,
        link: link(Some("serial port vanished mid-read")),
        telemetry,
        state,
        counters: counters(),
        // text that the writer must escape identically: quotes, a tab, a newline, CJK
        debug: vec![
            "hw_sensors: aht21 crc bad, retrying".to_string(),
            "带中文的调试行 \"quoted\" tab\there\nnewline".to_string(),
        ],
        command,
        wire: wire(entries),
        note: n,
        schema_version: 1,
        seq: 7,
        produced_at_ms: 1_700_000_000_000,
        session_id: 1_700_000_000_000,
        source: SourceDto::default(),
        authority: AuthorityDto::default(),
        feedforward: FeedforwardDto::default(),
    }
}

fn full_entries() -> Vec<WireEntryDto> {
    vec![
        entry(0, "tx", "ctrl", 8, "a5 5a 07 00 00 00 00 c8"),
        entry(1, "rx", "telem", 20, "5a a5 01 02 03 04 05 06 07 08"),
    ]
}

// ---------------------------------------------------------------------------------------------
// the ported cases
// ---------------------------------------------------------------------------------------------

#[test]
fn a_fully_populated_tick_keeps_the_frozen_literal_shapes() {
    let dto = rich_tick(
        Some(telemetry(26.4, 27.85, 18.3, 1.45, 1.72)),
        Some(state()),
        Some(command()),
        full_entries(),
        note(
            Some("bit6 was set by no firmware generation in this tree"),
            vec!["pa=101 is above the producer domain"],
            Some(true),
        ),
    );
    let derived = serde_json::to_string(&dto).unwrap();
    assert!(derived.contains("\"engine\":\"serial\""), "engine tag must be the lowercase string: {derived}");
    assert!(derived.contains("\"dir\":\"tx\""), "dir must stay the engine's own lowercase string: {derived}");
    assert!(derived.contains("\"dir\":\"rx\""), "{derived}");
    assert!(derived.contains("\"tag\":\"telem\""), "tag must stay a label string, never an integer: {derived}");
    assert!(derived.contains("\"current_ma\":-1234"), "a negative stays a number: {derived}");
    assert!(derived.contains("\"status_flags\":129"), "u8 stays a number, not a string: {derived}");
    assert_eq!(top_keys(&derived), TICK_KEYS.to_vec(), "the top-level order moved");
}

#[test]
fn an_all_none_tick_keeps_every_absent_field_a_null_rather_than_a_missing_key() {
    let dto = TickDto {
        engine: Engine::Mock,
        link: link(None),
        telemetry: None,
        state: None,
        counters: CountersDto::default(),
        debug: Vec::new(),
        command: None,
        wire: wire(Vec::new()),
        note: NoteDto::default(),
        schema_version: 1,
        seq: 0,
        produced_at_ms: 0,
        session_id: 0,
        source: SourceDto::default(),
        authority: AuthorityDto::default(),
        feedforward: FeedforwardDto::default(),
    };
    let derived = serde_json::to_string(&dto).unwrap();
    // `skip_serializing_if` is the failure mode this guards: an absent optional must
    // still carry its key, because the frontend reads `link.error` and distinguishes
    // "no frame yet" (`telemetry: null`) from "board reports zeros".
    for marker in [
        "\"telemetry\":null",
        "\"state\":null",
        "\"command\":null",
        "\"error\":null",
        "\"status_unknown\":null",
        "\"state_strict_ok\":null",
    ] {
        assert!(derived.contains(marker), "serde dropped or altered {marker}: {derived}");
    }
    // No age may be folded into `0` when nothing has happened: a `0` there would read
    // as "just now", which is a claim about an event that did not happen.
    assert!(!derived.contains("\"age_ms\":0,"), "an absent age must be null, not zero: {derived}");
    assert!(derived.contains("\"debug\":[]"), "empty debug stays an empty array: {derived}");
    assert!(derived.contains("\"state_domain\":[]"), "empty state_domain stays an empty array: {derived}");
    assert!(derived.contains("\"entries\":[]"), "empty wire entries stay an empty array: {derived}");
    assert!(
        derived.contains("\"wire\":{") && derived.contains("\"note\":{"),
        "wire and note stay objects even when the port was never opened: {derived}"
    );
    assert_eq!(top_keys(&derived), TICK_KEYS.to_vec(), "the top-level order moved");
}

/// The applied-duty family's share of the same discipline: a decoder that has no frame
/// yet can be written to answer "0 %", and on these three bytes that is not a neutral
/// default — it is a report that the board is holding its drivers at zero, which is
/// exactly what an overcurrent trip says. Absence is `telemetry: null` (the object is
/// missing, so no key of theirs can be rendered at all), and a real zero is only ever a
/// zero a frame carried.
#[test]
fn an_absent_applied_duty_is_a_null_object_and_never_a_zero_reading() {
    let dto = TickDto {
        engine: Engine::Mock,
        link: link(None),
        telemetry: None,
        state: None,
        counters: CountersDto::default(),
        debug: Vec::new(),
        command: None,
        wire: wire(Vec::new()),
        note: NoteDto::default(),
        schema_version: 1,
        seq: 0,
        produced_at_ms: 0,
        session_id: 0,
        source: SourceDto::default(),
        authority: AuthorityDto::default(),
        feedforward: FeedforwardDto::default(),
    };
    let derived = serde_json::to_string(&dto).expect("serde renders an all-none tick");
    assert!(
        derived.contains("\"telemetry\":null"),
        "no frame yet must render the whole telemetry object as null: {derived}"
    );
    for key in [
        "applied_pump_a_duty",
        "applied_pump_b_duty",
        "applied_fan_duty",
    ] {
        assert!(
            !derived.contains(key),
            "an absent applied duty was rendered as a measurement under `{key}`: {derived}"
        );
    }

    // And the same three keys with a frame present: a genuine zero stays a zero, and
    // the out-of-domain byte stays out of the domain instead of being folded into it.
    let mut with_frame = dto;
    with_frame.telemetry = Some(telemetry(25.5, 28.0, 21.0, 2.5, 1.6));
    let derived = serde_json::to_string(&with_frame).unwrap();
    assert!(
        derived.contains("\"applied_pump_a_duty\":200"),
        "byte 20 was clamped or rewritten on the way to the page: {derived}"
    );
    assert!(
        derived.contains("\"applied_pump_b_duty\":0"),
        "a duty the board really is holding at zero vanished: {derived}"
    );
    assert!(
        derived.contains("\"applied_fan_duty\":100"),
        "byte 22 lost its ceiling value: {derived}"
    );
}

#[test]
fn a_none_tagged_unit_with_empty_hex_keeps_its_labels() {
    let dto = rich_tick(
        None,
        None,
        None,
        vec![entry(7, "rx", "none", 0, "")],
        NoteDto::default(),
    );
    let derived = serde_json::to_string(&dto).unwrap();
    assert!(derived.contains("\"tag\":\"none\""), "the `none` label must survive verbatim: {derived}");
    assert!(derived.contains("\"hex\":\"\""), "an empty hex stays an empty string, never null: {derived}");
    assert!(derived.contains("\"len\":0"), "len stays a number: {derived}");
    assert!(!derived.contains("\"hex\":null"), "{derived}");
    // The entry's six keys, in declaration order — the legacy `assert_renderers_agree`
    // checked this through the hand writer; with one renderer the string itself is the
    // baseline.
    let marker = "\"entries\":[";
    let at = derived.find(marker).unwrap() + marker.len();
    assert_eq!(object_keys(balanced(&derived, at)), WIRE_ENTRY_KEYS.to_vec());
}

#[test]
fn every_optional_present_together_still_matches() {
    let dto = rich_tick(
        Some(telemetry(25.0, 30.0, 20.0, 0.0, 0.0)),
        Some(state()),
        Some(command()),
        full_entries(),
        note(Some("unknown bit"), vec!["one issue", "another"], Some(false)),
    );
    let derived = serde_json::to_string(&dto).unwrap();
    assert!(derived.contains("\"state_strict_ok\":false"), "a real false must not read as null: {derived}");
    assert!(derived.contains("\"oc_latched\":false"), "booleans stay booleans: {derived}");
    assert!(derived.contains("\"self_test\":true"), "{derived}");
    assert!(derived.contains("\"port\":\"COM9\""), "{derived}");
}

#[test]
fn integral_telemetry_floats_keep_the_hand_writers_spelling() {
    // The live divergence: the reference writer printed `0.0f32` as `0` (Rust
    // `Display` drops the fraction) while serde_json's float path prints `0.0`.
    // `delta_t_c` and `flow_lpm` are both exactly 0.0 on every tick whose outputs are
    // off, so this fires on real payloads.
    let dto = rich_tick(Some(telemetry(25.0, 30.0, 20.0, 0.0, 0.0)), None, None, Vec::new(), NoteDto::default());
    let derived = serde_json::to_string(&dto).unwrap();
    assert!(derived.contains("\"delta_t_c\":0,"), "the reference spelling is 0, not 0.0: {derived}");
    assert!(derived.contains("\"flow_lpm\":0,"), "and the same for an idle flow: {derived}");
    assert!(derived.contains("\"t_water_in_c\":25,"), "25.0f32 renders as 25: {derived}");
    assert!(
        serde_json::to_string(&25.0f32).unwrap() == "25.0",
        "the raw serde_json float path is what the serialize_with exists to avoid"
    );
}

/// One `f32` sitting in the position the payload puts it in — a struct field carrying
/// `serialize_f32_like_json_rs`. Serialising a bare `f32` would bypass that attribute
/// and prove nothing about the payload.
#[derive(serde::Serialize)]
struct FloatProbe {
    #[serde(serialize_with = "crate::dto::serialize_f32_like_json_rs")]
    v: f32,
}

/// The value text the payload's float path produces for `v`.
fn rendered_by_the_payload_path(v: f32) -> String {
    let text = serde_json::to_string(&FloatProbe { v }).unwrap();
    text["{\"v\":".len()..text.len() - 1].to_string()
}

#[test]
fn serde_float_text_equals_f32_display_across_the_protocols_domain() {
    // Whole-domain proof of the `serialize_f32_like_json_rs` choice instead of a
    // five-value sample: 0.1 degC across the temperature range, 0.01 L/min across the
    // flow range, and the delta range where an exponential form would show up.
    let mut checked = 0usize;
    let mut one = |v: f32| {
        assert_eq!(
            rendered_by_the_payload_path(v),
            v.to_string(),
            "serde and the reference spelling disagree on {v:?}"
        );
        checked += 1;
    };
    for i in -500..=1_500 {
        one(i as f32 / 10.0); // -50.0 ..= 150.0 degC at 0.1
    }
    for i in 0..=3_000 {
        one(i as f32 / 100.0); // 0.00 ..= 30.00 L/min at 0.01
    }
    for i in -2_000..=2_000 {
        one(i as f32 / 100.0); // small deltas, both signs, incl. 0
    }
    assert!(checked > 6_000, "the sweep must actually run, checked={checked}");
}

#[test]
fn negative_zero_is_the_one_documented_residual_difference() {
    // The exception the sweep above cannot cover, pinned rather than hidden.
    //
    // The reference writer prints `-0.0f32` as `-0` (Rust `Display` keeps the sign but
    // drops the fraction); nothing in serde's data model can produce that text — the
    // integer path gives `0` and the float path gives `-0.0`. It is reachable on the
    // real wire, because the mock's own quantiser is `(x * 10.0).round() / 10.0`, and a
    // `delta_t_c` in `(-0.05, 0)` rounds to `-0.0`.
    //
    // `0` is chosen over `-0.0` because it is the smaller change: the two are the same
    // number (`-0 == 0`), so a panel that formats, compares or sums the value cannot
    // tell them apart, whereas `-0.0` would differ from the reference renderer in a
    // digit that is not a sign.
    assert_eq!((-0.0f32).to_string(), "-0", "the reference renderer's spelling");
    assert_eq!(rendered_by_the_payload_path(-0.0f32), "0", "serde's nearest approach");
    assert_eq!(serde_json::to_string(&-0.0f32).unwrap(), "-0.0", "and the raw float path");
    let dto = rich_tick(Some(telemetry(25.0, 25.0, 20.0, -0.0, 1.0)), None, None, Vec::new(), NoteDto::default());
    let derived = serde_json::to_string(&dto).unwrap();
    assert!(derived.contains("\"delta_t_c\":0,"), "the sign of zero is the only residual: {derived}");
    assert!(!derived.contains("\"delta_t_c\":-0.0"), "{derived}");
    let parsed: serde_json::Value = serde_json::from_str(&derived).unwrap();
    assert_eq!(
        parsed["telemetry"]["delta_t_c"].as_f64(),
        Some(0.0),
        "the value is the same number, so no consumer can observe the difference"
    );
}

#[test]
fn to_value_agrees_where_the_value_model_can_hold_the_number() {
    // The string comparison is the authoritative one across an `f32`:
    // `serde_json::to_value` widens (`Number::from_f32` does `f as f64`), so `26.4f32`
    // becomes `26.400001525878906`, while parsing the text `26.4` yields the nearest
    // `f64` to 26.4 — and serde_json compares `Number` by variant, so `Float` never
    // equals an integral `PosInt` either.
    let values: Vec<serde_json::Value> = vec![
        serde_json::to_value(link(Some("boom"))).unwrap(),
        serde_json::to_value(link(None)).unwrap(),
        serde_json::to_value(counters()).unwrap(),
        serde_json::to_value(state()).unwrap(),
        serde_json::to_value(command()).unwrap(),
        serde_json::to_value(wire(full_entries())).unwrap(),
        serde_json::to_value(NoteDto::default()).unwrap(),
        serde_json::to_value(Engine::Mock).unwrap(),
    ];
    for value in values {
        let text = serde_json::to_string(&value).unwrap();
        let reparsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value, reparsed, "to_value must survive a round trip: {text}");
    }

    // Pinning the trap so nobody later swaps a payload check for a bare `to_value` on
    // telemetry and reads the failure as a renderer bug:
    assert_ne!(
        serde_json::to_value(26.4f32).unwrap(),
        serde_json::from_str::<serde_json::Value>("26.4").unwrap(),
        "f32 widening inside serde_json's own Value model, not a dto.rs difference"
    );
    assert_eq!(serde_json::to_string(&26.4f32).unwrap(), "26.4", "the rendered text is what agrees");
}

#[test]
fn a_stopped_heartbeat_renders_its_reason_and_null_age() {
    // The HB-5 self-check's stopped shape: `age_ms` null (no legal write has ever
    // renewed a lease this session) and `reason` one of the closed strings, never
    // skipped, never an empty string. The frontend reads these exact tokens.
    let mut dto = rich_tick(
        Some(telemetry(26.4, 27.85, 18.3, 1.45, 1.72)),
        Some(state()),
        Some(command()),
        full_entries(),
        NoteDto::default(),
    );
    dto.link.heartbeat = HeartbeatDto {
        expected_ms: 500,
        sent: 0,
        age_ms: None,
        running: false,
        reason: Some("suspended_selftest".to_string()),
    };
    let expected = "\"heartbeat\":{\"expected_ms\":500,\"sent\":0,\"age_ms\":null,\
                    \"running\":false,\"reason\":\"suspended_selftest\"}";
    let derived = serde_json::to_string(&dto).unwrap();
    assert!(derived.contains(expected), "the heartbeat object moved: {derived}");
    assert_eq!(
        value_object_keys(&derived, "\"heartbeat\":").unwrap(),
        HEARTBEAT_KEYS.to_vec(),
        "the heartbeat key order moved"
    );

    // The HB-7 stopped shape, pinned the same way: a latched board is a `running=false`
    // reason, not a running heartbeat with a caveat, and the token the frontend matches
    // on is exactly `latched`.
    dto.link.heartbeat = HeartbeatDto {
        expected_ms: 500,
        sent: 0,
        age_ms: Some(912),
        running: false,
        reason: Some("latched".to_string()),
    };
    let derived = serde_json::to_string(&dto).unwrap();
    assert!(
        derived.contains(
            "\"heartbeat\":{\"expected_ms\":500,\"sent\":0,\"age_ms\":912,\
             \"running\":false,\"reason\":\"latched\"}"
        ),
        "the latched heartbeat object moved: {derived}"
    );

    // And the running shape: `reason` is `null`, never omitted.
    dto.link.heartbeat = HeartbeatDto {
        expected_ms: 500,
        sent: 7,
        age_ms: Some(118),
        running: true,
        reason: None,
    };
    let derived = serde_json::to_string(&dto).unwrap();
    assert!(
        derived
            .contains("\"heartbeat\":{\"expected_ms\":500,\"sent\":7,\"age_ms\":118,\"running\":true,\"reason\":null}"),
        "the running heartbeat must carry a null reason, not a missing one: {derived}"
    );
}

#[test]
fn serde_neither_renames_nor_invents_a_single_key() {
    // The ban `no_forbidden_fields_leak_into_the_payload` imposes on the hand renderer
    // applies to serde just as hard: a derive must not smuggle in a field the contract
    // lacks, or capitalise one it names.
    let dto = rich_tick(
        Some(telemetry(26.4, 27.85, 18.3, 1.45, 1.72)),
        Some(state()),
        Some(command()),
        full_entries(),
        note(Some("unknown bit"), vec!["pa=101 above domain"], Some(true)),
    );
    let derived = serde_json::to_string(&dto).unwrap();
    assert_eq!(top_keys(&derived), TICK_KEYS.to_vec(), "serde's top-level key set is not the contract's");
    assert!(!derived.contains("\"Engine\""), "no capitalised variant spelling may reach the wire: {derived}");
    assert!(!derived.contains("\"Mock\""), "{derived}");
    assert!(!derived.contains("\"Serial\""), "{derived}");
    assert!(!derived.contains("\"Tx\""), "{derived}");
    assert!(!derived.contains("\"None\""), "a Rust enum must not be spelled out where a label string belongs: {derived}");
    assert!(!derived.contains("isMock"), "{derived}");
    assert!(!derived.contains("asStr"), "{derived}");
    // The key multiset has no duplicate spelling either: every key in `all_keys` appears
    // once per occurrence in the object tree. `age_ms` is the one key with four homes
    // since M2-1b appended `source`: telemetry, state, link.heartbeat and source.
    let keys = all_keys(&derived);
    for (key, expected) in [
        ("owner", 2usize),
        ("age_ms", 4),
        ("stale", 2),
        ("status_flags", 1),
        ("schema_version", 1),
    ] {
        assert_eq!(keys.iter().filter(|candidate| **candidate == key).count(), expected, "{key} in {keys:?}");
    }
}

#[test]
fn owner_undefined_survives_the_renderer_unchanged() {
    // Byte 19 outside the defined set is the case the owner half of this contract
    // exists to get right: `telemetry.owner` must reach the page as the NUMBER the board
    // sent, and `telemetry.owner_name` as the library's word for it.
    //
    // 3 / 200 / 255 are not reachable from the board this mock models; they are
    // reachable from a board of another generation, which is precisely why the DTO
    // carries a `u8` and not an enum.
    let mut dto = rich_tick(
        Some(telemetry(26.4, 27.85, 18.3, 1.45, 1.72)),
        Some(state()),
        Some(command()),
        full_entries(),
        NoteDto::default(),
    );
    for (owner, name) in [
        (0u8, "idle"),
        (1u8, "host"),
        (2u8, "fs"),
        (3u8, "?"),
        (200u8, "?"),
        (255u8, "?"),
    ] {
        let mut frame = dto.telemetry.clone().unwrap();
        frame.owner = owner;
        frame.owner_name = name;
        dto.telemetry = Some(frame);

        let derived = serde_json::to_string(&dto).unwrap();
        let expected = format!("\"owner\":{owner},\"owner_name\":\"{name}\"");
        assert!(
            derived.contains(&expected),
            "byte 19 was rewritten or reordered (wanted {expected}): {derived}"
        );
    }

    // The refusal stated positively: an undefined owner is never rendered as a defined
    // one. Sliced to the telemetry object by hand, because `state` carries its OWN
    // `owner` key, as a string.
    let mut frame = dto.telemetry.clone().unwrap();
    frame.owner = 3;
    frame.owner_name = "?";
    dto.telemetry = Some(frame);
    let derived = serde_json::to_string(&dto).unwrap();
    let start = derived
        .find("\"telemetry\":{")
        .expect("a tick with telemetry present");
    let telemetry_object = &derived[start..];
    let telemetry_object = match telemetry_object.find(",\"state\":") {
        Some(end) => &telemetry_object[..end],
        None => telemetry_object,
    };
    for aliased in ["\"owner\":0", "\"owner\":1", "\"owner\":2"] {
        assert!(
            !telemetry_object.contains(aliased),
            "an undefined owner was aliased onto a defined one ({aliased}): {telemetry_object}"
        );
    }
    for word in ["\"owner_name\":\"idle\"", "\"owner_name\":\"host\""] {
        assert!(
            !telemetry_object.contains(word),
            "an undefined owner was flattered into a real owner ({word}): {telemetry_object}"
        );
    }
}

#[test]
fn nested_objects_keep_the_frozen_key_orders() {
    let dto = rich_tick(
        Some(telemetry(26.4, 27.85, 18.3, 1.45, 1.72)),
        Some(state()),
        Some(command()),
        full_entries(),
        note(Some("unknown bit"), vec!["one"], Some(true)),
    );
    let derived = serde_json::to_string(&dto).unwrap();
    for (marker, expected) in [
        ("\"link\":", LINK_KEYS.to_vec()),
        ("\"heartbeat\":", HEARTBEAT_KEYS.to_vec()),
        ("\"telemetry\":", TELEMETRY_KEYS.to_vec()),
        ("\"state\":", STATE_KEYS.to_vec()),
        ("\"counters\":", COUNTER_KEYS.to_vec()),
        ("\"command\":", COMMAND_KEYS.to_vec()),
        ("\"wire\":", WIRE_OBJECT_KEYS.to_vec()),
        ("\"note\":", NOTE_KEYS.to_vec()),
    ] {
        assert_eq!(
            value_object_keys(&derived, marker).unwrap_or_else(|| panic!("no object at {marker}: {derived}")),
            expected,
            "the key order at {marker} is not the contract's"
        );
    }
    let marker = "\"entries\":[";
    let at = derived.find(marker).unwrap() + marker.len();
    assert_eq!(object_keys(balanced(&derived, at)), WIRE_ENTRY_KEYS.to_vec());
}

// ---------------------------------------------------------------------------------------------
// closed word sets (the `source_state` enums)
// ---------------------------------------------------------------------------------------------

const SOURCE_STATUS_WORDS: [(SourceStatus, &str); 7] = [
    (SourceStatus::Live, "live"),
    (SourceStatus::Transport, "transport"),
    (SourceStatus::HardwareAbsent, "hardware_absent"),
    (SourceStatus::Ring0ChannelMissing, "ring0_channel_missing"),
    (SourceStatus::DriverMissing, "driver_missing"),
    (SourceStatus::NotPermitted, "not_permitted"),
    (SourceStatus::NeverTried, "never_tried"),
];
const SOURCE_DETAIL_WORDS: [(SourceDetail, &str); 9] = [
    (SourceDetail::PeerAbsent, "peer_absent"),
    (SourceDetail::PeerBusy, "peer_busy"),
    (SourceDetail::PeerDied, "peer_died"),
    (SourceDetail::OpenRefused, "open_refused"),
    (SourceDetail::ElevationRefused, "elevation_refused"),
    (SourceDetail::PromptDismissed, "prompt_dismissed"),
    (SourceDetail::Ring0OpenFailed, "ring0_open_failed"),
    (SourceDetail::ConnectTimedOut, "connect_timed_out"),
    (SourceDetail::ElevationRequired, "elevation_required"),
];

#[test]
fn the_source_word_sets_are_the_only_words_the_renderer_can_emit() {
    // `as_str()` and serde's `rename_all` are two spellings of one contract, and this is
    // the case that makes them the same fact instead of a coincidence: a variant whose
    // attribute and `as_str` disagree would move bytes on the wire.
    for (word, expected) in SOURCE_STATUS_WORDS {
        assert_eq!(word.as_str(), expected, "SourceStatus::as_str drifted from the contract");
        assert_eq!(serde_json::to_string(&word).unwrap(), format!("\"{expected}\""));
        let dto = SourceDto { status: word, ..SourceDto::default() };
        let json = serde_json::to_string(&dto).unwrap();
        assert!(json.contains(&format!("\"status\":\"{expected}\"")), "{json}");
    }
    for (word, expected) in SOURCE_DETAIL_WORDS {
        assert_eq!(word.as_str(), expected, "SourceDetail::as_str drifted from the contract");
        assert_eq!(serde_json::to_string(&word).unwrap(), format!("\"{expected}\""));
        let dto = SourceDto { detail: Some(word), ..SourceDto::default() };
        let json = serde_json::to_string(&dto).unwrap();
        assert!(json.contains(&format!("\"detail\":\"{expected}\"")), "{json}");
    }
}

#[test]
fn the_detail_set_is_nine_words_and_the_two_youngest_never_borrow_a_permission_word() {
    // The count itself is a pin: the array is fixed-size, so a variant added to
    // `SourceDetail` without a row here fails to compile rather than passing untested.
    assert_eq!(SOURCE_DETAIL_WORDS.len(), 9, "the set was seven words until the 2026-10-18 ruling");
    // `connect_timed_out` (win32 121) and `elevation_required` (win32 740) are the two
    // that ruling added. Their reason for existing is that they are NOT any of the words
    // they could be folded into, so the foldings are asserted rather than trusted.
    let words: [&str; 9] = SOURCE_DETAIL_WORDS.map(|(_, spelling)| spelling);
    assert!(words.contains(&"connect_timed_out"), "{words:?}");
    assert!(words.contains(&"elevation_required"), "{words:?}");
    // No `source.status` word may ever be spelled in the `source.detail` slot: folding a
    // status into a detail (or the other way round) is what makes the two slots stop
    // being two facts. The word `prompt_dismissed` legitimately lives here and
    // `not_permitted` legitimately lives there.
    for never in SOURCE_STATUS_WORDS.map(|(_, spelling)| spelling) {
        assert!(!words.contains(&never), "status word {never} must not become a detail word: {words:?}");
    }
    // The two new detail words and the one status word that reads closest to them are
    // three different slots of the same payload, and the payload keeps all three
    // separable.
    let dto = SourceDto {
        status: SourceStatus::Transport,
        detail: Some(SourceDetail::ElevationRequired),
        ..SourceDto::default()
    };
    let json = serde_json::to_string(&dto).unwrap();
    assert!(
        json.contains("\"status\":\"transport\",\"age_ms\":null,\"detail\":\"elevation_required\""),
        "the status word and the detail word must not overwrite each other: {json}"
    );
    assert!(!json.contains("not_permitted"), "740 was never allowed to become a permission claim: {json}");
}

#[test]
fn command_dto_keeps_the_frozen_six_keys() {
    // The command-surface half of the legacy feedforward/ruling-⑧ case: the object the
    // wire is built from is six keys and nothing else, so a feed quantity cannot reach
    // it. M1 registers no writer, which is why this is a shape pin rather than a
    // control-plane case.
    let derived = serde_json::to_string(&command()).unwrap();
    assert_eq!(object_keys(&derived), COMMAND_KEYS.to_vec(), "the command surface grew a field");
    for feed_word in ["feedforward", "ff_pump", "ff_fan", "normalized", "total_power_w", "max_power_w"] {
        assert!(!derived.contains(feed_word), "a feed quantity reached `command` as {feed_word}: {derived}");
    }
}

/// The feed object's own discipline: one shared pump component (no `ff_pump_a`/`ff_pump_b`
/// anywhere in the payload) and nothing that looks like a command field. The five computed
/// slots render as numbers, and the command surface stays its frozen six keys.
#[test]
fn feedforward_shares_one_pump_component_and_never_touches_the_command_surface() {
    let mut dto = rich_tick(None, None, Some(command()), Vec::new(), NoteDto::default());
    dto.feedforward = feedforward(
        true,
        Some(350.0),
        Some(330.0),
        Some(0.5),
        Some(0.075),
        Some(0.2),
        Some(700.0),
    );
    let derived = serde_json::to_string(&dto).unwrap();
    assert!(derived.contains("\"ff_pump\":0.075"), "the pump component moved: {derived}");
    assert!(derived.contains("\"ff_fan\":0.2"), "the fan component moved: {derived}");
    let keys = all_keys(&derived);
    assert_eq!(keys.iter().filter(|key| **key == "ff_pump").count(), 1, "{keys:?}");
    assert_eq!(keys.iter().filter(|key| **key == "ff_fan").count(), 1, "{keys:?}");
    for split in ["ff_pump_a", "ff_pump_b", "pump_ff", "fan_ff"] {
        assert!(
            !derived.contains(split),
            "a per-branch feed key reached the payload as {split}: {derived}"
        );
    }
    let command_json = serde_json::to_string(dto.command.as_ref().unwrap()).unwrap();
    assert_eq!(object_keys(&command_json), COMMAND_KEYS.to_vec());
    for feed_word in ["feedforward", "ff_pump", "ff_fan", "normalized", "total_power_w", "max_power_w"] {
        assert!(
            !command_json.contains(feed_word),
            "a feed quantity reached `command` as {feed_word}: {command_json}"
        );
    }
}

/// `0` is a measurement and `null` is an absence — at the renderer as well as in the ladder.
/// A measured zero watt reading renders exactly `0` (no `.0`, no null), while every absent slot
/// keeps its key and renders `null`. A non-finite hand-built slot a ladder cannot produce still
/// renders `null`, never `NaN`.
#[test]
fn a_zero_feed_value_stays_a_zero_and_an_absent_one_stays_null() {
    let mut dto = rich_tick(None, None, None, Vec::new(), NoteDto::default());
    dto.feedforward = feedforward(
        true,
        Some(0.0),
        Some(0.0),
        Some(0.0),
        Some(0.0),
        Some(0.0),
        Some(700.0),
    );
    let derived = serde_json::to_string(&dto).unwrap();
    for key in ["total_power_w", "filtered_power_w", "normalized", "ff_pump", "ff_fan"] {
        assert!(
            derived.contains(&format!("\"{key}\":0,")),
            "a measured zero was rendered as something else under {key}: {derived}"
        );
        assert!(
            !derived.contains(&format!("\"{key}\":0.0")),
            "the zero grew a fractional part under {key}: {derived}"
        );
    }

    dto.feedforward = FeedforwardDto::default();
    let derived = serde_json::to_string(&dto).unwrap();
    for key in ["total_power_w", "filtered_power_w", "normalized", "ff_pump", "ff_fan", "max_power_w"] {
        assert!(
            derived.contains(&format!("\"{key}\":null")),
            "an absent feed slot was rendered as a number under {key}: {derived}"
        );
    }
    assert!(derived.contains("\"active\":false"), "{derived}");

    dto.feedforward = feedforward(
        true,
        Some(f32::NAN),
        Some(f32::INFINITY),
        Some(f32::NEG_INFINITY),
        Some(f32::NAN),
        Some(0.0),
        Some(700.0),
    );
    let derived = serde_json::to_string(&dto).unwrap();
    for key in ["total_power_w", "filtered_power_w", "normalized", "ff_pump"] {
        assert!(
            derived.contains(&format!("\"{key}\":null")),
            "a non-finite slot under {key} did not render null: {derived}"
        );
    }
    assert!(!derived.contains("NaN") && !derived.contains("inf"), "{derived}");
    assert!(derived.contains("\"ff_fan\":0,"), "the finite zero beside them moved: {derived}");
}

/// The populated M2/M3 tail: `source` (seven keys), `authority` (five) and `feedforward`
/// (seven) each keep their frozen order and values, and the whole payload keeps the frozen
/// sixteen-key order. One renderer now, so the legacy "both writers" comparison is the literal
/// shape itself.
#[test]
fn a_populated_authority_feedforward_and_source_keep_their_frozen_shapes() {
    let mut dto = rich_tick(
        Some(telemetry(26.4, 27.85, 18.3, 1.45, 1.72)),
        Some(state()),
        Some(command()),
        full_entries(),
        NoteDto::default(),
    );
    dto.source = SourceDto {
        status: SourceStatus::Live,
        age_ms: Some(120),
        detail: None,
        proto_generation: Some("1".to_string()),
        lib_version: Some("0.3.0".to_string()),
        driver_version: Some("2.0.0".to_string()),
        power_w: Some(42.0),
    };
    dto.authority = AuthorityDto {
        armed: true,
        released: false,
        intent: ControlIntent::HostDirect,
        last_change_age_ms: Some(900),
        effect_verdict: EffectVerdict::Matching,
    };
    dto.feedforward = feedforward(
        true,
        Some(42.0),
        Some(17.4),
        Some(0.06),
        Some(0.009),
        Some(0.024),
        Some(700.0),
    );

    let derived = serde_json::to_string(&dto).unwrap();
    assert_eq!(top_keys(&derived), TICK_KEYS.to_vec(), "the top-level order moved");
    for (marker, expected) in [
        ("\"source\":", SOURCE_KEYS.to_vec()),
        ("\"authority\":", AUTHORITY_KEYS.to_vec()),
        ("\"feedforward\":", FEEDFORWARD_KEYS.to_vec()),
    ] {
        assert_eq!(
            value_object_keys(&derived, marker).unwrap_or_else(|| panic!("no object at {marker}: {derived}")),
            expected,
            "the key order at {marker} is not the contract's"
        );
    }
    let value: serde_json::Value = serde_json::from_str(&derived).unwrap();
    assert_eq!(value["source"]["status"], serde_json::json!("live"));
    assert_eq!(value["source"]["power_w"], serde_json::json!(42));
    assert_eq!(value["authority"]["effect_verdict"], serde_json::json!("matching"));
    assert_eq!(value["feedforward"]["total_power_w"], serde_json::json!(42));
    assert_eq!(value["feedforward"]["filtered_power_w"], serde_json::json!(17.4));
    assert_eq!(value["feedforward"]["max_power_w"], serde_json::json!(700));
    assert_eq!(value.as_object().unwrap().len(), 16);
}

#[test]
fn an_ungated_dissect_field_renders_gate_as_null() {
    // Legacy `payload_tests.rs::an_ungated_dissect_field_renders_gate_as_null`, ported at M2-3
    // when `FieldValue` became a real reply payload (`wire_ops.rs`). The legacy compared the
    // hand-written `json.rs` array against serde's; M2 has one renderer, so the assertion that
    // survives is the shape itself: the three frozen keys in order, `gate` null for a field the
    // protocol gives no validity bit, and `v` the already-rendered string (never a number).
    use crate::wire_ops::FieldValue;

    const FIELD_KEYS: [&str; 3] = ["k", "v", "gate"];
    let fields = vec![
        FieldValue {
            k: "rpm_pump_a".to_string(),
            v: "2413".to_string(),
            gate: None,
        },
        FieldValue {
            k: "t_water_in_c".to_string(),
            v: "26.4".to_string(),
            gate: Some("adc_ok".to_string()),
        },
    ];
    let single = serde_json::to_string(&fields[0]).unwrap();
    assert_eq!(single, "{\"k\":\"rpm_pump_a\",\"v\":\"2413\",\"gate\":null}");
    assert_eq!(object_keys(&single), FIELD_KEYS.to_vec());
    assert!(
        !single.contains("\"gate\":\"\""),
        "an ungated field must not gain an empty-string gate: {single}"
    );
    assert!(
        single.contains("\"v\":\"2413\""),
        "v is the already-rendered string, not a number: {single}"
    );
    let gated = serde_json::to_string(&fields[1]).unwrap();
    assert_eq!(gated, "{\"k\":\"t_water_in_c\",\"v\":\"26.4\",\"gate\":\"adc_ok\"}");
}
