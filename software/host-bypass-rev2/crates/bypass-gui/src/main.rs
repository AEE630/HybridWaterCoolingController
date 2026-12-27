#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! M1-A1: the read-only Tauri 2 shell; M2 adds the control plane and the byte ops.
//!
//! It owns one engine, one 50 ms tick task and one telemetry event (`bypass://tick`).
//! `tray.rs` also emits a UI-only exit request, outside the frozen data payload. The
//! snapshot contract lives in `dto.rs`; the command surface is `commands.rs` — three read-only
//! names plus `connect` / `disconnect` / `apply` / `clear_latch` / `set_authority` /
//! `set_feedforward`, all behind `control.rs`'s command gate, M2-3's `dissect` / `replay` /
//! `inject_bad_ctrl` behind the same gate, M4-S4's owner-approved 17th `set_host_auto`, and
//! M4-S6/S7's service names: read-only `self_test` / `stop_run` plus the hard-gated
//! `run_bench` / `run_verify`. The legacy command names and tick structure are kept.
//! `board_status` and `board_request` expose USB CDC v2.0 on the same port.
//! Sidecar launch and opt-in Windows startup are independent of the telemetry path.
//!
//! R9 (67 §6.4, evaluated 2026-10-30): the window ships a strict CSP from
//! `tauri.conf.json`'s `app.security.csp` — `default-src` / `script-src` /
//! `style-src` are `'self'`, `img-src` adds `data:` for the inline `data:,`
//! favicon, and `connect-src` is `ipc: http://ipc.localhost` for the v2 IPC
//! bridge (`ipc:` on Linux/macOS, `http://ipc.localhost` on Windows). Tauri
//! serves the policy as a response header on the HTML asset, so the same string
//! covers debug (`frontendDist` + fixture engine) and release; there is no
//! `devCsp`. No inline script/style and no external origin is allowed, and none
//! is needed: `index.html` loads `styles.css` / `app.js` by relative URL, and the
//! only dynamic sizing (`service.js`'s progress bar) is a CSSOM property write,
//! which CSP does not restrict. `withGlobalTauri` stays `true` — the
//! frontend has no bundler (C1) and `frontend/bridge.js` reads
//! `window.__TAURI__`, which Tauri injects as a WebView2 initialization script
//! outside the document (no nonce or hash involved). Shrinking the global API is
//! a packaging decision, not a security one; `tests/csp_gate.rs` pins the policy
//! and `analysis/next-wave-2026-10-30/07-csp.md` records the evaluation. The
//! capability is `core:default` plus `core:window:allow-destroy` only — the latter is the D4
//! close guard's one write (WebView2 ignores `window.close()` for a host window);
//! no fs, shell, http or general window permission. M4-S8's JSONL log and
//! diagnostics export are Rust-side file work under the fixed app-data directory
//! (D6/D7): they add no Tauri command, no fs/shell plugin and no capability.
//!
//! Debug builds compile `fixture.rs` (a labelled synthetic snapshot plus, since M2-1d, the
//! six-command control model behind `BYPASS_GUI_ENGINE` selection); release builds do not declare
//! the module at all, so no mock entry point exists (D3).

/// The control-authority belief and its effect verdict, projected as the fifteenth tick key in
/// M2-1c2. See `authority.rs`'s header.
mod authority;
mod auto_calibration;
mod board;
/// M4-S3's calibration store: `auto-params.json`, the parameter/sensor halves, and the
/// snapshot the `set_host_auto` reply and `engine_mode` expose. Never a tick key.
mod calibration;
#[cfg(windows)]
mod calibration_gpu;
mod command;
mod commands;
/// The command gate: one command at a time, the fixture refusal, and no driver call inside the
/// engine lock. See `control.rs`'s header.
mod control;
mod dto;
mod engine;
/// M4-S8 diagnostics bundles under the fixed app-data directory (no new command).
mod export;
/// The feed-forward ladder and its clock, ported in M3-S1. S1 owns the primitives and the
/// seven-key `feedforward` payload object; S2 threads the ladder into both engines.
/// `#[allow(dead_code)]` until that wiring lands: the only S1 callers are the tests.
#[allow(dead_code)]
mod feed;
#[cfg(debug_assertions)]
mod fixture;
/// M4-S4's host auto state machine: gates, the 20 Hz session step, abort policy and the
/// controller reset. Pure session policy — the serial engine's service step calls it under
/// the session lock; the fixture model calls the same functions on its stated beat.
mod host_auto;
/// M4-S8 JSONL event log: bounded queue + writer thread, 10 MiB × 5 under the app-data dir.
mod log;
mod program_files;
/// M4-S7's scripted bench and read-only verify: the start/step gates, the
/// progress phases and the worker loops. See the module header for the write
/// path and the no-write evidence.
mod quality_run;
mod readback;
mod serial_link;
/// M4-S6 service runs: the read-only self-test report and the run manager `stop_run`
/// drives. No I/O handle, no tick key; status is appended to `engine_mode`.
mod service_run;
mod sidecar;
mod startup;
mod snapshot;
/// The payload's `source` object, ported in M1-A2 and appended as the fourteenth
/// tick key in M2-1b. `engine::build_engine` starts its producer: the named-pipe
/// client pump (serial) or the debug fixture's synthetic probe. The pump reads a
/// stream of samples after verifying the server. Both engines read the same
/// `SourceState` projection. Startup and manual launch share the same launcher.
mod source_state;
/// The board's 1 Hz `st` line and the `note` object, ported in M2-1a and wired by the serial
/// engine's service step in M2-1b. The fixture synthesises its own `st` line from the model and
/// feeds it through the same `StateTracker`, so both engines publish `state`/`note` from here.
/// See `state.rs`'s header.
mod state;
mod tick;
mod tray;
mod update;
/// The service-mode byte operations (`dissect` / `replay` / `inject_bad_ctrl`): the dissect field
/// table, the six ordered replay gates and the reply shapes. Policy only — the engine in
/// `serial_link.rs` feeds it data, and the gate in `control.rs` serializes the calls. See
/// `wire_ops.rs`'s header.
mod wire_ops;

#[cfg(test)]
mod close_capability;
#[cfg(test)]
mod m2_pending;
#[cfg(test)]
mod payload_tests;

use std::sync::Arc;

fn main() {
    if auto_calibration::load::run_worker_if_requested() {
        return;
    }
    let Some(instance) = startup::Instance::claim().expect("failed to claim desktop instance") else {
        return;
    };
    let engine = engine::build_engine();
    let state = Arc::new(engine::AppState::new(engine));
    // The host writes logs next to the executable unless a config directory was specified.
    let logger = log::Logger::production();
    // `config.json` stores calibration; automatic operation is session-scoped.
    let control = control::Control::with_calibration_and_logger(
        Arc::clone(&state),
        calibration::CalibrationStore::production(),
        Arc::clone(&logger),
    );
    let managed = Arc::clone(&state);
    let calibration_runs = Arc::new(auto_calibration::CalibrationRuns::default());
    let tick_state = Arc::clone(&state);
    let tick_logger = Arc::clone(&logger);
    let builder = tauri::Builder::default();
    #[cfg(windows)]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    let result = builder
        .manage(update::Updates::default())
        .manage(Arc::new(sidecar::Launcher::default()))
        .manage(Arc::clone(&calibration_runs))
        .manage(managed)
        .manage(control)
        .invoke_handler(tauri::generate_handler![
            commands::list_ports,
            commands::connect,
            commands::disconnect,
            commands::apply,
            commands::clear_latch,
            commands::set_authority,
            commands::set_feedforward,
            commands::dissect,
            commands::replay,
            commands::inject_bad_ctrl,
            commands::get_wire,
            commands::engine_mode,
            commands::set_host_auto,
            commands::self_test,
            commands::run_bench,
            commands::run_verify,
            commands::stop_run,
            commands::board_status,
            commands::board_request,
            auto_calibration::calibration_status,
            auto_calibration::start_calibration,
            auto_calibration::stop_calibration,
            auto_calibration::save_calibration,
            commands::set_manual_override,
            commands::set_host_fallback,
            sidecar::start_sidecar,
            startup::startup_settings,
            program_files::ui_settings,
            program_files::heat_preset,
            update::update_status,
            update::check_update,
            update::install_update
        ])
        .setup(move |app| {
            tray::install(app)?;
            startup::install(app, instance)?;
            tick::spawn(app.handle().clone(), tick_state, tick_logger);
            Ok(())
        })
        .on_window_event(tray::on_window_event)
        .build(tauri::generate_context!())
        .map(|application| {
            let supervised = Arc::clone(&calibration_runs);
            application.run(move |_, event| {
                if matches!(
                    event,
                    tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit
                ) {
                    supervised.shutdown();
                }
            });
        });
    // M4-S8: one last bundle on a clean exit (the tray Exit guard destroys the window without a
    // `disconnect` command), then drain the writer. Both are Rust-side; no IPC command was
    // added for export and no capability changed.
    calibration_runs.shutdown();
    logger.flush(std::time::Duration::from_millis(1_500));
    // An idle launch that never wrote an event does not earn an empty bundle; a session that
    // logged anything gets one final bundle covering the close-without-disconnect path.
    if logger.status().records > 0 {
        let snapshot = state.store.latest();
        let wire = state
            .store
            .wire_page(Some(export::MAX_EXPORT_FRAMES))
            .entries;
        let v2_telemetry_present = state
            .serial_io
            .as_ref()
            .is_some_and(|io| io.v2_telemetry_present());
        logger.export_now(snapshot, wire, "exit", v2_telemetry_present);
    }
    logger.shutdown();
    result.expect("failed to run the bypass GUI read-only shell");
}
