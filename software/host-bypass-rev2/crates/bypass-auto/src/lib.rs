//! `bypass-auto` — a pure host replica of the mainline RP2040 **AUTO** dual-PI law.
//!
//! Owner ruling (M4): the bypass firmware has no automatic mode, so host auto reproduces
//! the mainline control law instead of inventing one. The identity is:
//!
//! * `Firmware.rp2040/src/hwcc_pi.c:84-121` `hwcc_autoloop_step`: two independent errors
//!   (`approach = t_out - t_amb`, `delta_rad = t_in - t_out`), dead bands, hot guard.
//! * `Firmware.rp2040/src/hwcc_pi.c:17-49` `pi_compute`: `u_p = Kp*e`, saturation flag,
//!   `|actual - u_raw| > 1.0 %` integrator freeze, `integ += Ki*e*dt`, dynamic integral
//!   clamp `out_min - u_p .. out_max - u_p`, output clamp.
//! * `Firmware.rp2040/src/hwcc_pi.c:51-82` `hwcc_autoloop_init`: cold start (fan 0 %,
//!   pump 30 %), and `:138-150` / `main.c:125-128` the AUTO-entry preload.
//! * `Firmware.rp2040/src/main.c:136-148`: 50 Hz call, `dt = 0.02f`, centi-°C -> °C,
//!   `(uint16_t)(u * 100.0f)` target conversion; `main.c:142` hot flag; `main.c:167-170`
//!   sensor-invalid full-speed override.
//! * `Firmware.rp2040/src/hwcc_actuator.c:44-68` with `config.h:219-237`: per-branch
//!   integer slew (fan 100/150, pump A 40/60, pump B 20/60 %/s).
//! * Values: `Firmware.rp2040/include/hwcc/config.h:322-358` (Kp 5/10, Ki 0.5/1.0,
//!   targets 8/3 °C, dead bands 0.3/0.5 °C, limits 0..100 / 30..100, hot 55 °C and 1 °C,
//!   slew block 1 %).
//!
//! All arithmetic is `f32`, because the firmware is `float`; temperatures are `i16`
//! centi-°C, because that is what the RP2040 sensor snapshot carries. The crate has no
//! I/O, clock, protocol or UI dependency: [`AutoController::step`] takes `dt_s` and the
//! board's applied duties as data and returns the three duties to write.
//! The legacy host runs [`AutoController::step_with_feedforward`] each cycle to combine
//! this law with CPU power feed-forward and the absolute water-temperature envelope.
//!
//! Two host-side facts the backend must not paper over:
//!
//! * Returned duties are **post-slew applied** values in 0.01 % units. The PI target is
//!   clamped to the firmware limits; the applied value can still be below the pump's 30 %
//!   floor while a ramp from a lower readback catches up (the firmware actuator does the
//!   same, because its `duty_min` is 0 and the 30 % lives in the PI output).
//! * Sensor-invalid force-full runs the PI first and overrides only the target. The raw
//!   invalid temperatures still move the integrators (and the firmware's dynamic clamp can
//!   move them far), so a backend that aborts auto on invalid sensors should also
//!   [`reset`](AutoController::reset) before re-arming. See [`pi`] for the exact quirk.
//!
//! **Calibration (M4-S3).** [`calibration`] owns the host-auto parameters and the sensor
//! corrections. [`AutoController::with_settings`] consumes them: the PI errors use the
//! calibrated temperatures and the configured gains/targets/dead bands, while the 55 °C hot
//! guard and the sensor-validity override keep the **raw** inputs. Factory settings reproduce
//! the firmware constants exactly, so the S2 golden vectors are unchanged.

pub mod calibration;
pub mod constants;
pub mod duty;
pub mod pi;
pub mod v2;
pub mod demand;

pub use calibration::{
    AutoParams, AutoSettings, FieldIssue, IssueKind, SensorCalibration, ValidationErrors,
};
pub use duty::{Duties, DUTY_MAX_X100};
pub use pi::{AutoController, AutoInputs};
