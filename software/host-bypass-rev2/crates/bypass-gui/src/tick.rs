//! The 50 ms tick task and the one event name the frontend listens on.
//!
//! Mechanics copied from the debug station (and from mainline before it): one
//! coalesced `emit` per tick, `MissedTickBehavior::Delay` so a late tick is never
//! caught up by bursting, the engine work on the blocking pool, and no lock held
//! across an `await`.
//!
//! The lock boundary is four separate steps on purpose (67 §4.1, tightened by M2-1b):
//! `service_io` does the serial I/O with no engine lock, `sample` owns the engine lock
//! and gives it back, `publish` takes only the snapshot store's lock, and the `emit` that
//! serialises the payload runs with none of them held. A disk write, a JSON pass or a
//! driver call inside the engine lock would delay the heartbeat, and the board's 2 s
//! lease would then take the outputs away.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use tauri::{AppHandle, Emitter};

use crate::engine::AppState;
use crate::log::{LogEvent, Logger};

/// Frozen event name (`desktop.rs::TICK_EVENT` and 67 §0.2 confirm it is
/// `bypass://tick`; M1-CONTRACT §2).
pub const TICK_EVENT: &str = "bypass://tick";
/// 50 ms = 20 Hz (`desktop.rs::TICK_PERIOD_MS`).
pub const TICK_PERIOD_MS: u64 = 50;

pub fn spawn(app: AppHandle, state: Arc<AppState>, logger: Arc<Logger>) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(TICK_PERIOD_MS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut emit_errors: u64 = 0;
        let mut last_device = None;
        loop {
            interval.tick().await;
            let blocker = Arc::clone(&state);
            let log = Arc::clone(&logger);
            let produced = tauri::async_runtime::spawn_blocking(move || {
                // Serial I/O first, and never inside the engine lock: the heartbeat, the
                // telemetry read and the wire window are refreshed here, then `sample`
                // only projects the already-published state.
                blocker.service_io();
                // Engine lock: sample plus the four shell stamps, then released.
                let snapshot = blocker.sample();
                // Store lock only, and never inside the engine's.
                blocker.publish(Arc::clone(&snapshot));
                // M4-S8: enqueue state changes / the 1 Hz summary after both locks are gone.
                // `observe_tick` only writes to the logger's in-memory queue; disk I/O is on
                // the logger thread and can never delay this tick.
                log.observe_tick(&snapshot);
                blocker.serial_io.as_ref().map(|io| io.board_log_projection())
            })
            .await;
            let Ok(device) = produced else {
                eprintln!("bypass-gui: tick failed (blocking task panicked)");
                continue;
            };
            if device != last_device {
                if let Some(device) = &device {
                    if last_device.is_some() || device["generation"] != "disconnected" {
                        logger.record(LogEvent::info("board", "device_state", device.clone())
                            .with_session(state.session_id()));
                    }
                }
                last_device = device;
            }
            // The store keeps the newest snapshot only, so a slow UI drops middle ticks instead of
            // queueing them. No engine lock is held here, and `emit` serialises on its own path.
            let Some(snapshot) = state.store.latest() else {
                continue;
            };
            if app.emit(TICK_EVENT, snapshot.as_ref()).is_err() {
                emit_errors = emit_errors.saturating_add(1);
                state.emit_errors.store(emit_errors, Ordering::Relaxed);
                eprintln!("bypass-gui: emit {TICK_EVENT} failed (emit_errors={emit_errors})");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_contract_is_frozen() {
        assert_eq!(TICK_EVENT, "bypass://tick");
        assert_eq!(TICK_PERIOD_MS, 50);
    }
}
