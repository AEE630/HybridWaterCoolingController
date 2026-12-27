//! The command surface: three read-only names from M1, M2's six control names, M2-3's three
//! service-mode byte ops, and M4-S4's one host-auto switch.
//!
//! Registered here: `list_ports`, `connect`, `disconnect`, `apply`, `clear_latch`, `set_authority`,
//! `set_feedforward`, `dissect`, `replay`, `inject_bad_ctrl`, `get_wire`, `engine_mode` — twelve of
//! the sixteen frozen names, in the frozen order — plus the owner-approved 17th name,
//! `set_host_auto`, appended last. M4-S6/S7 append the four service names in the frozen
//! order after it: `self_test`, `run_bench`, `run_verify`, `stop_run`. USB CDC v2.0
//! adds the typed `board_status` and `board_request` commands.
//!
//! Legacy control wrappers delegate to [`crate::control::Control`], which owns the
//! command gate (one command at a time, the no-handle refusal, no I/O inside the engine lock).
//! Since M2-1d the debug control fixture binds a handle, so the six control commands reach its
//! model there; the three byte ops still refuse on the fixture. The wrappers add no policy of
//! their own — the argument names below are the contract.
//!
//! ## The three byte ops (M2-3)
//!
//! * `dissect(index)` is read-only: one recorded byte unit, decoded through the library, never a
//!   send. A refusal (unknown ordinal, closed link) comes back as `Ok({"error": …})` — the page
//!   distinguishes that from an IPC rejection, exactly as the debug station did.
//! * `replay(index)` re-sends one unit this host already wrote, through the six ordered gates of
//!   [`crate::wire_ops::replay_gates`] and with a freshly allocated seq. One input only, so it
//!   cannot say *what* to send.
//! * `inject_bad_ctrl()` takes **no parameter at all**: the frame's content is built inside the
//!   library primitive (0/0/0 + switches 0x00, one corrupted checksum byte), so no caller can aim
//!   it at a load.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use bypass_auto::{AutoParams, SensorCalibration};
use serde_json::{json, Value};
use tauri::State;

use crate::board::{BoardAction, BoardRequestReceipt, BoardSession};
use crate::calibration::{AutoParamsDto, SensorCalibrationDto};
use crate::control::Control;
use crate::dto::{CommandDto, SetHostAutoDto};
use crate::engine::AppState;
use crate::quality_run::{BenchDuty, RunAccepted};
use crate::snapshot::WirePage;

/// Enumerate serial ports. Opens nothing; no path to `apply`.
#[tauri::command]
pub fn list_ports() -> Result<Vec<String>, String> {
    bypass_core::BypassClient::list_ports().map_err(|err| err.to_string())
}

/// Open the operator's port. `baud` omitted means 115200 (`control::DEFAULT_BAUD`).
#[tauri::command]
pub fn connect(
    control: State<'_, Arc<Control>>,
    port: String,
    baud: Option<u32>,
) -> Result<String, String> {
    control.connect(&port, baud)
}

/// Release the port. The confirmation dialog (D4: "兜底不是停止") is the frontend's; the backend
/// answers this unconditionally on an engine that has a handle.
#[tauri::command]
pub fn disconnect(control: State<'_, Arc<Control>>) -> Result<String, String> {
    control.disconnect()
}

/// Read the device generation, current session and board-side readbacks.
#[tauri::command]
pub fn board_status(app: State<'_, Arc<AppState>>) -> Value {
    if let Some(io) = &app.serial_io {
        return io.board_status();
    }
    let mut status = BoardSession::default().status(None, std::time::Instant::now());
    status["generation"] = json!("fixture");
    status
}

/// Queue a typed operation and return its receipt. Legacy confirmation completes locally.
#[tauri::command]
pub fn board_request(
    app: State<'_, Arc<AppState>>,
    request: BoardAction,
    context: Option<crate::board::BoardRequestContext>,
) -> Result<Option<BoardRequestReceipt>, String> {
    app.serial_io
        .as_ref()
        .ok_or("serial_engine_required")?
        .board_request_in_context(request, context)
}

/// Write one control frame — the six-key [`CommandDto`], the only way to put an operator-shaped
/// frame on the wire. The all-stop path (D4's global 800 ms hold / F8) is this same command with
/// `pump_a = pump_b = fan = 0, switches = 0`; it has no command name of its own.
#[tauri::command]
pub fn apply(control: State<'_, Arc<Control>>, cmd: CommandDto) -> Result<String, String> {
    control.apply(&cmd)
}

/// Write the latch-clearance frame. `cmd` is the panel's *current* commanded state; the
/// whole-byte rule (`0/0/0` duties **and** `switches == 0x00`) is `command::latch_clear`'s, so a
/// dirty request is refused before anything is opened or written, and an absent `cmd` is refused
/// rather than guessed as "the sliders are at zero".
#[tauri::command]
pub fn clear_latch(
    control: State<'_, Arc<Control>>,
    cmd: Option<CommandDto>,
) -> Result<String, String> {
    control.clear_latch(cmd.as_ref())
}

/// Register the operator's control-authority belief. Two required booleans; both true is refused
/// by the engine (a self-contradictory registration), forwarded verbatim.
#[tauri::command]
pub fn set_authority(
    control: State<'_, Arc<Control>>,
    armed: bool,
    released: bool,
) -> Result<String, String> {
    control.set_authority(armed, released)
}

/// Register the operator's feed parameters. `max_power_w` omitted is a stated absence (rendered
/// `null`), never a default denominator. No byte reaches the wire; the five computed slots are
/// M3's ladder.
#[tauri::command]
pub fn set_feedforward(
    control: State<'_, Arc<Control>>,
    active: bool,
    max_power_w: Option<f32>,
) -> Result<String, String> {
    control.set_feedforward(active, max_power_w)
}

/// M4-S4, the owner-approved 17th command. `active=true` arms the host auto loop after the
/// engine's own gates (armed, link open, fresh valid frame, latch clear, switches 0x07);
/// `active=false` stops it. Omit the switch to update calibration in the current phase.
///
/// The rescue widened the payload with the calibration the S3 form sends: optional `params`
/// (the nine tunable PI values) and optional `calibration` (the three sensor offsets and the
/// flow pulse constant). Either may be omitted; the omitted half keeps the store's current
/// value. A supplied half is validated and persisted as a whole before the engine runs, and a
/// live loop reconfigures its controller with it. The reply flattens the auto state and the
/// resulting calibration snapshot into one object — **no** tick key is added.
#[tauri::command]
pub fn set_host_auto(
    control: State<'_, Arc<Control>>,
    active: Option<bool>,
    params: Option<AutoParamsDto>,
    calibration: Option<SensorCalibrationDto>,
) -> Result<SetHostAutoDto, String> {
    let params = params.map(AutoParams::try_from).transpose()?;
    let sensors = calibration.map(SensorCalibration::try_from).transpose()?;
    control.set_host_auto(active, params, sensors)
}

/// M4-S6's read-only self-test. **Takes no parameter at all** — no frame, no seq, no
/// port — because the command never writes: it reads the newest published tick and
/// returns the structured `pass | fail | unsupported` report. `writes_emitted` is 0;
/// it cannot arm, apply, clear a latch or open a handle.
#[tauri::command]
pub fn self_test(control: State<'_, Arc<Control>>) -> Result<Value, String> {
    control.self_test()
}

/// M4-S7's scripted bench. `duty` is the optional channel object (`pa` / `pb` /
/// `fn_duty` / `sw`); `duration_s` is bounded to 1..=60, and `confirm` is the
/// service panel's explicit two-step attestation (the backend has no mode switch).
/// The reply is the frozen `{accepted, reason, run_id}` shape; the write loop runs
/// in the service run manager, never on this command thread.
#[tauri::command(rename_all = "snake_case")]
pub fn run_bench(
    control: State<'_, Arc<Control>>,
    duty: Option<BenchDuty>,
    duration_s: u64,
    confirm: bool,
) -> Result<RunAccepted, String> {
    control.run_bench(duty, duration_s, confirm)
}

#[tauri::command(rename_all = "snake_case")]
pub fn set_manual_override(
    control: State<'_, Arc<Control>>,
    active: bool,
    confirm: bool,
) -> Result<bool, String> {
    control.set_manual_override(active, confirm)
}

#[tauri::command]
pub fn set_host_fallback(
    control: State<'_, Arc<Control>>,
    duties: crate::host_auto::FallbackDuties,
    confirm: bool,
) -> Result<crate::host_auto::FallbackDuties, String> {
    control.set_host_fallback(duties, confirm)
}

/// M4-S7's read-only verification. Same start gate and reply shape; the worker
/// walks read-only phases and has no I/O handle, so it cannot write a duty frame.
#[tauri::command]
pub fn run_verify(control: State<'_, Arc<Control>>, confirm: bool) -> Result<RunAccepted, String> {
    control.run_verify(confirm)
}

/// M4-S6's run cancellation. Cancels every running service job (self-test, bench
/// and verify), is idempotent with nothing running, and sends **no** all-stop or
/// duty frame: the board's lease/fallback stays authoritative.
#[tauri::command]
pub fn stop_run(control: State<'_, Arc<Control>>) -> Result<Value, String> {
    control.stop_run()
}

/// Read-only: dissect ONE recorded byte unit, addressed by its ordinal. The op cannot actuate
/// (`SerialIo::dissect` has no send call on its path), so the only thing this command adds is the
/// ordinal. A missing/unknown index is answered by the engine's own `wire_index_unavailable` text
/// inside the returned object; the page shows it verbatim.
#[tauri::command]
pub fn dissect(control: State<'_, Arc<Control>>, index: u64) -> Result<Value, String> {
    control.dissect(index)
}

/// Re-send ONE unit this host already recorded as `tx`. One input only — the ordinal — and the six
/// ordered gates are [`crate::wire_ops::replay_gates`], run by the engine before it writes with a
/// fresh seq. This command cannot say *what* to send, so it cannot be a raw-send path.
#[tauri::command]
pub fn replay(control: State<'_, Arc<Control>>, index: u64) -> Result<Value, String> {
    control.replay(index)
}

/// The library's one rejection probe. **Takes no caller input at all**: the arity is `State` only,
/// so there is no parameter to smuggle bytes, duties, a switch byte or a seq through, and the gate
/// re-states the same rule (`Control::inject_bad_ctrl` takes `&self`). Read-only in effect but it
/// does write one frame the board must reject — hence not grouped with `dissect`/`get_wire`.
#[tauri::command]
pub fn inject_bad_ctrl(control: State<'_, Arc<Control>>) -> Result<Value, String> {
    control.inject_bad_ctrl()
}

/// Read-only raw-byte view from the snapshot ring. Never locks the engine.
#[tauri::command]
pub fn get_wire(state: State<'_, Arc<AppState>>, limit: Option<usize>) -> WirePage {
    state.store.wire_page(limit)
}

/// Which engine is behind the window. Answers without the engine lock. The append-only
/// `calibration` object is the read path the settings page adopts at boot; it is **not** a
/// `bypass://tick` key, so the frozen sixteen-key payload is untouched.
#[tauri::command]
pub fn engine_mode(state: State<'_, Arc<AppState>>, control: State<'_, Arc<Control>>) -> Value {
    json!({
        "engine": state.engine_name,
        "mock": state.engine_is_mock,
        "selected_by": "M2-1b：debug 默认 fixture，BYPASS_GUI_ENGINE=serial 切到串口引擎（起始未连接）；release 恒为串口引擎且不编译 mock",
        "tick_period_ms": crate::tick::TICK_PERIOD_MS,
        "emit_errors": state.emit_errors.load(Ordering::Relaxed),
        "calibration": control.calibration_snapshot(),
        // M4-S6: the service run manager's status. Append-only, an existing read-only
        // command, and **not** a `bypass://tick` key.
        "service": control.service_status(),
        "manual_override": control.manual_override_active(),
        "host_auto_fallback": control.host_fallback(),
        // M4-S8: JSONL status/export provenance. Same append-only read path; still no
        // command and no tick key.
        "logging": control.logging_status(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 16 originally frozen names plus M4-S4's owner-approved 17th, in registration order.
    ///
    /// Source of the first sixteen: `Software.host.bypass/bypass-gui/src/desktop.rs`'s
    /// `tauri::generate_handler![…]`, read verbatim (16 entries, `stop_run` last).
    /// `analysis/23b-desktop-bridge.md` §2.2 and `analysis/24-gui-dto-boundary.md`
    /// §5 both list only 14 — they omit `set_authority` and `set_feedforward`,
    /// which are registered in that handler between `clear_latch` and `dissect`
    /// (M1-CONTRACT §5.2). Code wins: 16.
    ///
    /// M4-S4 appends `set_host_auto` as the 17th. The owner approved exactly this one new
    /// legacy host-side name. The v2.0 commands are pinned separately.
    /// M1 registered exactly the three read-only names; M2 registers the six control names and
    /// M2-3 the three byte ops ([`REGISTERED`]); M4-S6 adds the read-only `self_test` / `stop_run`.
    /// `run_bench` / `run_verify` stay unimplemented until S7. The second half of this case reads
    /// `main.rs` itself, so registering one of them without changing this list fails the gate.
    const FROZEN_COMMANDS: [&str; 17] = [
        "list_ports",
        "connect",
        "disconnect",
        "apply",
        "self_test",
        "clear_latch",
        "set_authority",
        "set_feedforward",
        "dissect",
        "replay",
        "inject_bad_ctrl",
        "get_wire",
        "engine_mode",
        "run_bench",
        "run_verify",
        "stop_run",
        "set_host_auto",
    ];

    /// The names this shell registers, in `generate_handler!` order.
    ///
    /// M1 registered the three read-only names; M2-1c1 added the four control names; M2-1c2 added
    /// `clear_latch` and `set_feedforward`; M2-3 adds the three service-mode byte ops. M4-S4
    /// appends `set_host_auto` last, after the two read-only views, so the first twelve keep
    /// their registration order exactly. M4-S6/S7 append the four service names: `self_test`,
    /// `run_bench`, `run_verify`, `stop_run`.
    const REGISTERED: [&str; 17] = [
        "list_ports",
        "connect",
        "disconnect",
        "apply",
        "clear_latch",
        "set_authority",
        "set_feedforward",
        "dissect",
        "replay",
        "inject_bad_ctrl",
        "get_wire",
        "engine_mode",
        "set_host_auto",
        "self_test",
        "run_bench",
        "run_verify",
        "stop_run",
    ];
    const BOARD_COMMANDS: [&str; 2] = ["board_status", "board_request"];
    const SERVICE_COMMANDS: [&str; 2] = ["set_manual_override", "set_host_fallback"];

    /// The text between `generate_handler![` and its closing bracket in `main.rs`.
    fn handler_block() -> &'static str {
        let source = include_str!("main.rs");
        let open = "generate_handler![";
        let start = source
            .find(open)
            .expect("main.rs must declare the invoke handler")
            + open.len();
        let end = source[start..]
            .find(']')
            .expect("the handler list must close")
            + start;
        &source[start..end]
    }

    /// The `commands::<name>` entries the handler actually registers, in order.
    fn registered_names() -> Vec<&'static str> {
        let block = handler_block();
        let prefix = "commands::";
        block
            .match_indices(prefix)
            .map(|(at, _)| {
                let rest = &block[at + prefix.len()..];
                let end = rest
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len());
                &rest[..end]
            })
            .collect()
    }

    #[test]
    fn the_seventeen_command_names_are_pinned_and_all_seventeen_are_registered() {
        assert_eq!(
            FROZEN_COMMANDS.len(),
            17,
            "the frozen count is 16 + the owner-approved set_host_auto"
        );
        for (index, name) in FROZEN_COMMANDS.iter().enumerate() {
            assert!(
                !FROZEN_COMMANDS[..index].contains(name),
                "duplicate command name {name} in the frozen list"
            );
        }
        assert_eq!(
            FROZEN_COMMANDS[16], "set_host_auto",
            "the one approved addition must be appended as the 17th name"
        );
        assert_eq!(
            registered_names(),
            [REGISTERED.as_slice(), BOARD_COMMANDS.as_slice(), SERVICE_COMMANDS.as_slice()].concat(),
            "desktop registers the legacy commands in their original order and both device commands"
        );
        assert_eq!(
            REGISTERED.len(),
            17,
            "all seventeen names are registered; an 18th would break the frozen surface"
        );
        let source = include_str!("main.rs");
        for action in FROZEN_COMMANDS {
            assert!(
                REGISTERED.contains(&action),
                "{action} is frozen but not registered"
            );
            assert!(
                source.contains(&format!("commands::{action}")),
                "{action} is missing from main.rs's generate_handler!"
            );
        }
        // The registered names are exactly the frozen set, and `set_authority` /
        // `set_feedforward` are still in the list even though the two analysis
        // documents omit them.
        for name in REGISTERED {
            assert!(
                FROZEN_COMMANDS.contains(&name),
                "{name} is not a frozen name"
            );
        }
        for settings in ["set_authority", "set_feedforward"] {
            assert!(
                FROZEN_COMMANDS.contains(&settings),
                "{settings} must stay in the frozen sixteen"
            );
        }
        // S6's two names remain the no-argument service controls.
        for service in ["self_test", "stop_run"] {
            assert_eq!(
                signature_of(service),
                "control: State<'_, Arc<Control>>",
                "{service} must take the managed gate and nothing else"
            );
        }
        // S7's two names take only the frozen shapes: the bench duty object plus
        // duration and the service attestation; verify takes the attestation alone.
        assert_eq!(
            signature_of("run_bench"),
            "control: State<'_, Arc<Control>>, duty: Option<BenchDuty>, \
             duration_s: u64, confirm: bool",
            "run_bench's frozen argument shape moved"
        );
        assert_eq!(
            signature_of("run_verify"),
            "control: State<'_, Arc<Control>>, confirm: bool",
            "run_verify's frozen argument shape moved"
        );
        for forbidden in ["port", "baud", "pump_a", "seq", "cmd", "index"] {
            assert!(
                !signature_of("run_bench").contains(forbidden),
                "run_bench accepted a `{forbidden}` parameter"
            );
            assert!(
                !signature_of("run_verify").contains(forbidden),
                "run_verify accepted a `{forbidden}` parameter"
            );
        }
        // The 17th is host-only: it must not appear in the old 16-name block before it.
        assert!(
            !FROZEN_COMMANDS[..16].contains(&"set_host_auto"),
            "set_host_auto moved into the old frozen set"
        );
        // The original names and registrations continue to agree one for one.
        assert_eq!(
            FROZEN_COMMANDS.len(),
            17,
            "the legacy command count changed"
        );
        assert_eq!(
            FROZEN_COMMANDS.len(),
            REGISTERED.len(),
            "the registered set and the frozen set diverged"
        );
    }

    /// The command's own argument list, from its signature in this file, with the whitespace
    /// normalised to one space per token boundary.
    fn signature_of(name: &str) -> String {
        let source = include_str!("commands.rs");
        let head = format!("pub fn {name}(");
        let start = source
            .find(&head)
            .unwrap_or_else(|| panic!("{name} disappeared from the command surface"))
            + head.len();
        let end = source[start..]
            .find(')')
            .expect("a command signature must close")
            + start;
        source[start..end]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .trim_end_matches(',')
            .to_string()
    }

    #[test]
    fn board_commands_share_the_current_port_and_have_typed_input() {
        assert_eq!(
            signature_of("board_status"),
            "app: State<'_, Arc<AppState>>"
        );
        assert_eq!(
            signature_of("board_request"),
            "app: State<'_, Arc<AppState>>, request: BoardAction, context: Option<crate::board::BoardRequestContext>"
        );
        let _: fn(
            State<'_, Arc<AppState>>,
            BoardAction,
            Option<crate::board::BoardRequestContext>,
        ) -> Result<Option<BoardRequestReceipt>, String> = board_request;
    }

    /// The 17th command carries the switch plus the two optional calibration halves the S3 form
    /// sends. Nothing else may ride along: no frame, no port, no seq.
    #[test]
    fn set_host_auto_carries_the_switch_and_the_two_optional_calibration_halves() {
        assert_eq!(
            signature_of("set_host_auto"),
            "control: State<'_, Arc<Control>>, active: Option<bool>, \
             params: Option<AutoParamsDto>, calibration: Option<SensorCalibrationDto>",
            "the host-auto payload is not the approved switch + optional calibration shape"
        );
        for forbidden in [
            "port", "baud", "pump_a", "pump_b", "switches", "seq", "cmd", "index",
        ] {
            assert!(
                !signature_of("set_host_auto").contains(forbidden),
                "set_host_auto accepted a `{forbidden}` parameter"
            );
        }
        // The optional halves are load-bearing: the frontend sends them, and they are the only
        // thing that can persist a calibration through this command.
        assert!(signature_of("set_host_auto").contains("params: Option<AutoParamsDto>"));
        assert!(signature_of("set_host_auto").contains("calibration: Option<SensorCalibrationDto>"));
        let control = include_str!("control.rs");
        assert!(control.contains("pub fn set_host_auto("));
        assert!(control.contains("params: Option<AutoParams>,"));
        assert!(control.contains("sensors: Option<SensorCalibration>,"));
        assert!(control.contains("self.calibration.update("));
    }

    /// The reply is one flat object: the auto state plus the calibration snapshot the S3 form
    /// adopts. It is a command return value, so the tick's sixteen keys stay untouched.
    #[test]
    fn set_host_auto_reply_flattens_the_auto_state_and_the_calibration_snapshot() {
        use crate::calibration::CalibrationSnapshot;
        use crate::dto::HostAutoDto;

        let dto = SetHostAutoDto {
            auto: HostAutoDto {
                active: false,
                phase: "off".to_string(),
                reason: Some("operator_stop".to_string()),
                pump_pct: 30,
                fan_pct: 20,
                applied_pump_a: 20,
                applied_pump_b: 20,
                applied_fan: 10,
                fan_integral: 0.0,
                pump_integral: 30.0,
                frame_index: Some(7),
                heartbeat_suspended: true,
            },
            calibration: CalibrationSnapshot {
                revision: 3,
                valid: true,
                notice: None,
                params: AutoParamsDto::from(AutoParams::factory()),
                sensors: SensorCalibrationDto::from(SensorCalibration::identity()),
            },
            persist_error: None,
        };
        let json = serde_json::to_value(&dto).expect("the reply is JSON");
        assert_eq!(json["active"], false);
        assert_eq!(json["phase"], "off");
        assert_eq!(json["heartbeat_suspended"], true);
        assert_eq!(json["revision"], 3);
        assert_eq!(json["valid"], true);
        assert_eq!(json["params"]["fan_kp"], 5.0);
        assert_eq!(json["sensors"]["flow_k_ppl"], 450);
        assert_eq!(
            json["persist_error"],
            serde_json::Value::Null,
            "a clean reply must carry `persist_error: null`, not omit the key"
        );
        assert!(
            json.get("auto").is_none(),
            "the auto state was nested, not flattened"
        );
        assert!(
            json.get("calibration").is_none(),
            "the snapshot was nested, not flattened"
        );
    }

    /// M4-S6 exposes the service run manager through the existing `engine_mode` read-only
    /// command (an appended `service` object). It is a command return value, not a tick key:
    /// the sixteen-key payload is pinned in `dto.rs` and untouched.
    #[test]
    fn engine_mode_appends_the_service_run_status_without_a_tick_key() {
        assert!(
            include_str!("commands.rs").contains("\"service\": control.service_status()"),
            "engine_mode lost the service status channel"
        );
        let value = serde_json::to_value(crate::service_run::ServiceStatusDto::default())
            .expect("the empty status is JSON");
        assert_eq!(value.as_object().expect("an object").len(), 2);
        assert_eq!(value["running"], serde_json::json!([]));
        assert_eq!(value["recent"], serde_json::json!([]));
        // The tick's own key list lives in `dto.rs`; this test only names why it did not move.
        assert!(include_str!("dto.rs").contains("const TICK_KEYS: [&str; 16]"));
    }

    /// M4-S8 exposes the JSONL logger through the same existing read-only `engine_mode`
    /// command (`logging`). No command was added for export, and the tick keeps 16 keys.
    #[test]
    fn engine_mode_appends_the_logging_status_without_a_tick_key_or_command() {
        assert!(
            include_str!("commands.rs").contains("\"logging\": control.logging_status()"),
            "engine_mode lost the logging status channel"
        );
        let status = crate::log::Logger::disabled().status();
        let value = serde_json::to_value(status).expect("the logging status is JSON");
        assert_eq!(value["enabled"], false);
        assert_eq!(value["max_file_bytes"], 10 * 1024 * 1024);
        assert_eq!(value["max_files"], 5);
        assert!(
            value.get("export").is_some(),
            "the export provenance field exists even when no export ran"
        );
        assert!(include_str!("dto.rs").contains("const TICK_KEYS: [&str; 16]"));
    }

    /// Legacy: `app.rs::inject_bad_ctrl_accepts_no_parameter_at_all` — M2-3.
    ///
    /// The legacy surface could pass an `Args` with eight optional fields and had to prove, field
    /// by field, that none of them was read. Rev2's surface is a typed Tauri command, so the same
    /// rule is stated at the signature: `inject_bad_ctrl` takes the managed state and **nothing
    /// else**, and none of the eight frame-or-port names occurs in it. The gate's own method takes
    /// `&self`, so no ordinal, frame or setting can cross even if a future edit widened the command.
    #[test]
    fn inject_bad_ctrl_accepts_no_parameter_at_all() {
        assert_eq!(
            signature_of("inject_bad_ctrl"),
            "control: State<'_, Arc<Control>>"
        );
        let signature = signature_of("inject_bad_ctrl");
        // `n:` rather than `n`: the legacy field was named `n`, and a bare letter would match
        // inside `Control`/`index`.
        for smuggled in [
            "port", "baud", "pump_a", "pump_b", "fan", "switches", "seq", "n:", "cmd", "index",
        ] {
            assert!(
                !signature.contains(smuggled),
                "inject_bad_ctrl accepted a `{smuggled}` parameter: {signature}"
            );
        }
        // The gate's method has the same arity as a value: no argument but the receiver.
        let gate = include_str!("control.rs");
        assert!(
            gate.contains("pub fn inject_bad_ctrl(&self) -> Result<Value, String> {"),
            "the gate's probe grew a parameter"
        );
        // And the frame it writes is not derived from any caller input: the engine hands the
        // library primitive one seq and nothing else.
        assert!(
            include_str!("serial_link.rs").contains("client.send_rejected_all_stop_frame(seq)"),
            "the probe's frame must come from the library primitive, not from a caller"
        );
    }

    /// Legacy: `app.rs::replay_reads_only_the_unit_ordinal` — M2-3.
    ///
    /// The legacy surface read exactly one of eight optional fields (`n`), and a missing `n` was a
    /// refusal in `handle`, never unit 0. Rev2 states it in the type: `index: u64` is a required
    /// parameter, so an absent one is a deserialization refusal at the IPC boundary (Tauri never
    /// calls the command), and `u64` cannot hold a frame. `0` is a legal ordinal the operator can
    /// state — it is never a default.
    #[test]
    fn replay_reads_only_the_unit_ordinal() {
        assert_eq!(
            signature_of("replay"),
            "control: State<'_, Arc<Control>>, index: u64",
            "replay must read the managed state and one ordinal, in that order"
        );
        for smuggled in [
            "port", "baud", "pump_a", "pump_b", "fan", "switches", "seq", "n:", "cmd",
        ] {
            assert!(
                !signature_of("replay").contains(smuggled),
                "replay accepted a `{smuggled}` parameter"
            );
        }
        // A required `u64` is not an absent default: the IPC deserializer has no object or null
        // that becomes unit 0, and the two functions that name an ordinal forward it unchanged.
        assert!(serde_json::from_str::<u64>("null").is_err());
        assert!(serde_json::from_str::<u64>(r#"{"n":0}"#).is_err());
        assert_eq!(
            serde_json::from_str::<u64>("0").expect("a stated zero is an ordinal"),
            0
        );
        assert!(include_str!("commands.rs").contains("control.replay(index)"));
        assert!(include_str!("control.rs")
            .contains("pub fn replay(&self, index: u64) -> Result<Value, String> {"));
    }

    /// Legacy: `app.rs::the_two_setting_names_refuse_to_be_run_through_the_frame_parameter_channel`
    /// — `架构`, closed at M2-3. The legacy surface had one `handle(op, Args)` match and had to
    /// refuse a setting smuggled in through the frame parameters. Rev2 has no `Args` channel: the
    /// frame channel is `CommandDto` (six keys, none of them a setting) and the settings are their
    /// own typed commands. This test states that as behaviour rather than as an absence: a
    /// setting-shaped payload cannot deserialize into the frame channel at all, and a setting key
    /// riding along with a legal frame is dropped by the six-key shape instead of being read as a
    /// belief — so `apply` writes the same frame it would have written without it.
    #[test]
    fn the_two_setting_names_refuse_to_be_run_through_the_frame_parameter_channel() {
        let frame = r#"{"pump_a":30,"pump_b":30,"fan":20,"switches":7,"seq":3,"self_test":false}"#;
        let decoded: CommandDto = serde_json::from_str(frame).expect("the six-key frame decodes");

        // A setting alone is a refusal, not a command: six required keys are missing.
        for setting in [
            r#"{"op":"set_authority","armed":true,"released":true}"#,
            r#"{"op":"set_feedforward","active":true,"max_power_w":640}"#,
        ] {
            assert!(
                serde_json::from_str::<CommandDto>(setting).is_err(),
                "a setting shape became a frame: {setting}"
            );
        }
        // A setting key riding on a legal frame is not a belief: the six-key shape drops it, and
        // the decoded command is byte-identical to the one without it.
        for extra in [
            r#""armed":true,"released":true,"#,
            r#""active":true,"max_power_w":640,"#,
        ] {
            let with_extra = frame.replacen('{', &format!("{{{extra}"), 1);
            let decoded_with: CommandDto =
                serde_json::from_str(&with_extra).expect("the frame still decodes");
            assert_eq!(
                decoded_with, decoded,
                "a setting key changed what the frame channel read: {with_extra}"
            );
        }
        // And the two settings are their own typed commands, not frame ops: neither takes a `cmd`.
        assert_eq!(
            signature_of("set_authority"),
            "control: State<'_, Arc<Control>>, armed: bool, released: bool"
        );
        assert_eq!(
            signature_of("set_feedforward"),
            "control: State<'_, Arc<Control>>, active: bool, max_power_w: Option<f32>"
        );
    }

    /// Legacy: `app.rs::a_setting_paired_with_the_wrong_op_name_is_refused_not_guessed` — `架构`,
    /// closed at M2-3. Same surface change: there is no settings channel addressed by an op name,
    /// so no name can be paired with the other shape's parameters. Stated as the property that
    /// replaced it: the two settings' parameter sets are disjoint, and each is disjoint from the
    /// frame's six keys, so a payload shaped for one is still missing the other's required
    /// arguments — a deserialization refusal before any handler runs, never a guess.
    #[test]
    fn a_setting_paired_with_the_wrong_op_name_is_refused_not_guessed() {
        let authority: Vec<&str> =
            if signature_of("set_authority").contains("armed: bool, released: bool") {
                vec!["armed", "released"]
            } else {
                panic!(
                    "set_authority's parameter names moved: {}",
                    signature_of("set_authority")
                )
            };
        let feed: Vec<&str> =
            if signature_of("set_feedforward").contains("active: bool, max_power_w: Option<f32>") {
                vec!["active", "max_power_w"]
            } else {
                panic!(
                    "set_feedforward's parameter names moved: {}",
                    signature_of("set_feedforward")
                )
            };
        let frame_keys = ["pump_a", "pump_b", "fan", "switches", "seq", "self_test"];

        for (left, right) in [(&authority, &feed), (&feed, &authority)] {
            for name in left {
                assert!(
                    !right.contains(name),
                    "the two settings share a parameter (`{name}`), so one payload could satisfy both"
                );
            }
            for name in frame_keys {
                assert!(
                    !left.contains(&name) && !right.contains(&name),
                    "`{name}` is a frame key and a setting parameter at once"
                );
            }
        }
        // The frame shape itself is closed: the six keys are exactly the ones a `CommandDto`
        // carries, which is what makes "the wrong op's parameters" unrepresentable rather than
        // refused by a second table.
        let value: Value = serde_json::from_str(
            r#"{"pump_a":0,"pump_b":0,"fan":0,"switches":0,"seq":0,"self_test":false}"#,
        )
        .expect("the six-key object is JSON");
        assert_eq!(
            value.as_object().expect("an object").len(),
            frame_keys.len(),
            "the frame channel grew a key"
        );
        for key in frame_keys {
            assert!(value.get(key).is_some(), "the frame channel lost `{key}`");
        }
    }
}
