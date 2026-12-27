//! The frozen frontend payload contract (read-only side of M1).
//!
//! JSON key = Rust field name, verbatim. No `rename`, no `skip_serializing_if`:
//! an absent `Option` renders as `null` and its key never disappears, because
//! "no frame yet" and "the board reports zeros" must stay distinguishable.
//! The one rename is `Engine`'s `rename_all = "lowercase"`.
//!
//! `TelemetryDto` is the frozen 24-key DTO (M1-CONTRACT §3). `TickDto` keeps the
//! legacy nine keys, 67 §4.2's four additive keys, M2-1b's appended `source`
//! object, M2-1c2's appended `authority` object and M3-S1's appended `feedforward`
//! object — sixteen keys, append-only. The first fifteen keep their exact slots.

use serde::{Deserialize, Serialize};

use crate::authority::AuthorityDto;
use crate::calibration::CalibrationSnapshot;
use crate::source_state::SourceDto;

/// The frozen heartbeat period (M1-CONTRACT §4.1: `expected_ms` 恒 500). Named here so
/// the ported `source_state` pump can borrow the broadcast number instead of restating
/// it — the legacy station derived its backoff from `serial_link::HEARTBEAT_MS`.
pub const HEARTBEAT_EXPECTED_MS: u64 = 500;

/// Render an `f32` the way the debug station's hand-written JSON writer did:
/// integral values carry no fractional part. This is a text-shape contract,
/// not a type change — the field stays a JSON number.
pub(crate) fn serialize_f32_like_json_rs<S>(value: &f32, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    if value.fract() == 0.0 && (*value as f64).abs() < 9.0e18 {
        serializer.serialize_i64(*value as i64)
    } else {
        serializer.serialize_f32(*value)
    }
}

/// The `Option<f32>` spelling of [`serialize_f32_like_json_rs`]: a present power value
/// keeps the same text shape (an integral watt reading renders `42`, not `42.0`) and an
/// absent one stays `null`. `serde`'s `serialize_with` points at the whole field, so the
/// optional case needs its own entry point rather than the scalar's.
pub(crate) fn serialize_optional_f32_like_json_rs<S>(
    value: &Option<f32>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match value {
        Some(number) => serialize_f32_like_json_rs(number, serializer),
        None => serializer.serialize_none(),
    }
}

/// Which implementation produced the snapshot. `mock` means synthetic data and
/// must be labelled on screen; release builds never compile a mock (D3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Mock,
    Serial,
}

impl Engine {
    pub const fn as_str(self) -> &'static str {
        match self {
            Engine::Mock => "mock",
            Engine::Serial => "serial",
        }
    }

    pub const fn is_mock(self) -> bool {
        matches!(self, Engine::Mock)
    }
}

/// Heartbeat posture. M1 has no command writer, so the only honest shape is
/// "no command yet" (`running=false`, `age_ms=null`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatDto {
    pub expected_ms: u64,
    pub sent: u64,
    pub age_ms: Option<u64>,
    pub running: bool,
    pub reason: Option<String>,
}

impl Default for HeartbeatDto {
    fn default() -> Self {
        Self {
            expected_ms: HEARTBEAT_EXPECTED_MS,
            sent: 0,
            age_ms: None,
            running: false,
            reason: Some("no_command_yet".to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LinkDto {
    pub open: bool,
    pub port: String,
    pub baud: u32,
    pub alive: bool,
    pub stale: bool,
    pub error: Option<String>,
    pub heartbeat: HeartbeatDto,
}

/// The frozen 24-key telemetry DTO. One key per uplink-frame fact; bytes 20–22
/// are the board's own applied duties (not a command echo, not a measurement).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TelemetryDto {
    pub frame_index: u64,
    pub age_ms: u64,
    #[serde(serialize_with = "serialize_f32_like_json_rs")]
    pub t_water_in_c: f32,
    #[serde(serialize_with = "serialize_f32_like_json_rs")]
    pub t_water_out_c: f32,
    #[serde(serialize_with = "serialize_f32_like_json_rs")]
    pub t_ambient_c: f32,
    #[serde(serialize_with = "serialize_f32_like_json_rs")]
    pub delta_t_c: f32,
    pub rpm_pump_a: u16,
    pub rpm_pump_b: u16,
    pub rpm_fan: u16,
    #[serde(serialize_with = "serialize_f32_like_json_rs")]
    pub flow_lpm: f32,
    pub current_ma: i16,
    pub adc_ok: bool,
    pub aht_ok: bool,
    pub ina_ok: bool,
    pub oc_latched: bool,
    pub sw_pump_a: bool,
    pub sw_pump_b: bool,
    pub sw_fan: bool,
    pub status_flags: u8,
    pub owner: u8,
    pub owner_name: &'static str,
    pub applied_pump_a_duty: u8,
    pub applied_pump_b_duty: u8,
    pub applied_fan_duty: u8,
}

/// The 1 Hz `st` line — the only channel that reports the board's applied state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateDto {
    pub owner: String,
    pub ocp: u8,
    pub arm: u8,
    pub pa: u8,
    pub pb: u8,
    pub fn_duty: u8,
    pub sw: u8,
    pub cur: i16,
    pub age_ms: u64,
    pub stale: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CountersDto {
    pub tx_frames: u64,
    pub rx_frames: u64,
    pub rx_checksum_errors: u64,
    pub rx_debug_frames: u64,
    pub rx_debug_dropped: u64,
    pub rx_state_lines: u64,
    pub state_line_fragments: u64,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub rx_debug_line_violations: u64,
    pub debug_lines_evicted: u64,
    pub wire_units_none: u64,
}

/// The echo of the last legitimate control frame this host wrote. M1 has no
/// writer, so the key stays `null`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandDto {
    pub pump_a: u8,
    pub pump_b: u8,
    pub fan: u8,
    pub switches: u8,
    pub seq: u8,
    pub self_test: bool,
}

/// `feedforward` — the operator's two slots plus the five computed ones, appended in M3-S1
/// as the sixteenth `bypass://tick` key (after `authority`). Seven keys, in this order:
/// `active`, `total_power_w`, `filtered_power_w`, `normalized`, `ff_pump`, `ff_fan`,
/// `max_power_w`.
///
/// The five computed slots are produced by `crate::feed::FeedLadder`; S1 only appends the
/// object (both engines still project the inert shape until S2 threads the ladder in). An
/// absent value renders `null` and never `0`; `total_power_w` is this tick's gated source
/// input, `filtered_power_w` the low-pass output, and `max_power_w` echoes exactly what the
/// operator stated — never the frozen 700 W default (ruling ⑥).
///
/// Two invariants are pinned at this shape and at the ladder's producer: the derived `Default`
/// (and `dto(false, None)`) is six `null`s with `active=false`, and one `ff_pump` drives **both**
/// pump bytes — there is no `ff_pump_a` / `ff_pump_b`. Since P0-A, `FeedLadder::dto` projects
/// exactly this `Default` whenever the tick had no gated input (transport, any non-`live` word,
/// an aged read, or a `live` round with no number), so a dead source shows neither a number nor
/// `active=true`; the operator's stored pair is not cleared and returns with the first fresh
/// input. Nothing here is a [`CommandDto`] field, so the 500 ms heartbeat can never replay a
/// stale component.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
pub struct FeedforwardDto {
    pub active: bool,
    #[serde(serialize_with = "serialize_optional_f32_like_json_rs")]
    pub total_power_w: Option<f32>,
    #[serde(serialize_with = "serialize_optional_f32_like_json_rs")]
    pub filtered_power_w: Option<f32>,
    #[serde(serialize_with = "serialize_optional_f32_like_json_rs")]
    pub normalized: Option<f32>,
    #[serde(serialize_with = "serialize_optional_f32_like_json_rs")]
    pub ff_pump: Option<f32>,
    #[serde(serialize_with = "serialize_optional_f32_like_json_rs")]
    pub ff_fan: Option<f32>,
    #[serde(serialize_with = "serialize_optional_f32_like_json_rs")]
    pub max_power_w: Option<f32>,
}

/// The reply of the 17th IPC command, `set_host_auto`. This is a command return value, **not**
/// a `bypass://tick` key: the tick's sixteen top-level keys stay frozen. The same shape is
/// returned for enable and disable, so a page can render the current phase/reason from one
/// reply without polling a command.
///
/// `pump_pct` / `fan_pct` are the controller's last post-slew targets in whole percent (the
/// wire's domain); `applied_*` is the board's readback from the newest observation. The
/// integrals are exposed because the S2 dynamic clamp is a firmware quirk the UI may need to
/// show, and because they prove a stop reset the controller (cold start is fan 0 / pump 30).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HostAutoDto {
    pub active: bool,
    /// `off` | `running` | `aborted`.
    pub phase: String,
    /// A stable word: `stale`, `sensor_invalid`, `owner_failsafe`, `latched`,
    /// `service_gap`, `pi_failure`, `operator_stop`, ... Never a whole sentence.
    pub reason: Option<String>,
    pub pump_pct: u8,
    pub fan_pct: u8,
    pub applied_pump_a: u8,
    pub applied_pump_b: u8,
    pub applied_fan: u8,
    pub fan_integral: f32,
    pub pump_integral: f32,
    /// The telemetry frame the reply's applied triple came from, or `null` before a frame.
    pub frame_index: Option<u64>,
    /// True while the 500 ms heartbeat is deliberately silent after an auto stop.
    pub heartbeat_suspended: bool,
}

/// The one reply of the widened 17th command: the auto state plus the calibration snapshot the
/// command left in force, flattened into one object. `params` / `sensors` / `revision` /
/// `valid` / `notice` are exactly [`CalibrationSnapshot`](crate::calibration::CalibrationSnapshot),
/// so a settings page can adopt a save reply verbatim; the auto fields beside them are
/// [`HostAutoDto`]. Still a command return value — **no** tick key was added.
///
/// `persist_error` (R-A8) is `null` on every accepted save. A **disable** stops the engine
/// first and persists afterwards, so when the disk save fails the reply still carries the
/// stopped auto state and this field holds the store's error verbatim. The caller must not
/// claim the calibration was saved; the auto loop is already stopped either way.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SetHostAutoDto {
    #[serde(flatten)]
    pub auto: HostAutoDto,
    #[serde(flatten)]
    pub calibration: CalibrationSnapshot,
    /// The failed best-effort save of a disable, or `null`. Never a reason to leave auto on.
    pub persist_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WireEntryDto {
    pub n: u64,
    pub t: u64,
    pub dir: &'static str,
    pub tag: &'static str,
    pub len: usize,
    pub hex: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WireDto {
    pub capacity: usize,
    pub total: u64,
    pub missed: u64,
    pub entries: Vec<WireEntryDto>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteDto {
    pub status_unknown: Option<String>,
    pub state_domain: Vec<String>,
    pub state_strict_ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_readback: Option<crate::readback::ReadbackDto>,
}

/// One `bypass://tick` payload: the legacy nine keys, in order, plus 67 §4.2's
/// four additive keys, plus M2's append-only `source` object (the fourteenth key),
/// M2-1c2's append-only `authority` object (the fifteenth) and M3-S1's append-only
/// `feedforward` object (the sixteenth).
#[derive(Debug, Clone, Serialize)]
pub struct TickDto {
    pub engine: Engine,
    pub link: LinkDto,
    pub telemetry: Option<TelemetryDto>,
    pub state: Option<StateDto>,
    pub counters: CountersDto,
    pub debug: Vec<String>,
    pub command: Option<CommandDto>,
    pub wire: WireDto,
    pub note: NoteDto,
    pub schema_version: u32,
    pub seq: u64,
    pub produced_at_ms: u64,
    pub session_id: u64,
    /// `source` — the external data source object, appended in M2-1b. Engine-independent:
    /// both engines read the same `SourceState` projection, and neither can invent a word
    /// the publisher did not state.
    pub source: SourceDto,
    /// `authority` — the operator's control-authority belief and its effect verdict, appended in
    /// M2-1c2 after `source` so the fourteen keys that already shipped keep their slots. The
    /// producer is `set_authority`'s engine field; since M2-1d the debug control fixture binds a
    /// belief host too, so it projects its own simulated session instead of the default.
    pub authority: AuthorityDto,
    /// `feedforward` — the operator's two slots and the ladder's five computed ones, appended in
    /// M3-S1 **after** `authority` so the fifteen keys that already shipped keep their slots.
    /// S1 appends the object; S2 makes both engines step the one `feed::FeedLadder`.
    pub feedforward: FeedforwardDto,
}

impl TickDto {
    /// A snapshot with no producer behind any optional key. Test-side shape only since
    /// M2-1b's serial engine projects a full closed snapshot; kept as the minimal
    /// `TickDto` builder the engine and lock-boundary tests use.
    #[allow(dead_code)]
    pub fn idle(engine: Engine) -> Self {
        Self {
            engine,
            link: LinkDto::default(),
            telemetry: None,
            state: None,
            counters: CountersDto::default(),
            debug: Vec::new(),
            command: None,
            wire: WireDto::default(),
            note: NoteDto::default(),
            schema_version: 0,
            seq: 0,
            produced_at_ms: 0,
            session_id: 0,
            source: SourceDto::default(),
            authority: AuthorityDto::default(),
            feedforward: FeedforwardDto::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frozen key lists, in declaration (= JSON emission) order. They are
    /// test-side on purpose: the shipped binary needs the structs, not a second
    /// copy of the names, and a release build must stay warning-free.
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

    fn sample_telemetry() -> TelemetryDto {
        TelemetryDto {
            frame_index: 1,
            age_ms: 0,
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
        }
    }

    fn assert_key_order(json: &str, keys: &[&str]) {
        let mut cursor = 0;
        for key in keys {
            let needle = format!("\"{key}\":");
            let found = json[cursor..]
                .find(&needle)
                .unwrap_or_else(|| panic!("key {key} missing after byte {cursor}"));
            cursor += found + needle.len();
        }
    }

    #[test]
    fn telemetry_dto_has_the_frozen_24_keys_in_order() {
        let json = serde_json::to_string(&sample_telemetry()).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 24);
        assert_key_order(&json, &TELEMETRY_KEYS);
    }

    #[test]
    fn tick_dto_has_the_frozen_sixteen_keys_in_order() {
        let json = serde_json::to_string(&TickDto::idle(Engine::Mock)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value.as_object().unwrap().len(), 16);
        assert_key_order(&json, &TICK_KEYS);
        // The fifteenth object is the five-key authority shape, with the two closed words
        // spelled snake_case and the age rendered null while no belief has been changed.
        assert_eq!(
            value["authority"],
            serde_json::json!({
                "armed": false,
                "released": false,
                "intent": "host_direct",
                "last_change_age_ms": null,
                "effect_verdict": "unknown",
            })
        );
        // The sixteenth (last) object is the inert feed shape: six nulls, active false, and
        // the seven keys in the contract's order. This is the literal `dto(false, None)`.
        let start = json.find("\"feedforward\":{").expect("feedforward must be present");
        assert_eq!(
            &json[start..json.len() - 1],
            "\"feedforward\":{\"active\":false,\"total_power_w\":null,\"filtered_power_w\":null,\
             \"normalized\":null,\"ff_pump\":null,\"ff_fan\":null,\"max_power_w\":null}",
            "the inert feedforward object moved or invented a value"
        );
    }

    #[test]
    fn optional_keys_are_null_never_omitted() {
        let json = serde_json::to_string(&TickDto::idle(Engine::Serial)).unwrap();
        for key in ["telemetry", "state", "command"] {
            assert!(
                json.contains(&format!("\"{key}\":null")),
                "{key} must render as null"
            );
        }
    }

    #[test]
    fn integral_floats_render_without_a_fractional_part() {
        let mut dto = sample_telemetry();
        dto.t_water_in_c = 25.0;
        let json = serde_json::to_string(&dto).unwrap();
        assert!(json.contains("\"t_water_in_c\":25,"));
        assert!(!json.contains("\"t_water_in_c\":25.0"));
    }
}
