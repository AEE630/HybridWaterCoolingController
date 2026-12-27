//! Every number the host AUTO replica uses, with its firmware source.
//!
//! The control law is `Firmware.rp2040`; the values live there and are transcribed here
//! one-for-one. Line numbers are from the files as read on 2026-10-23 (M4-S2); a firmware
//! change that moves them must be reflected here, not re-interpreted.
//!
//! * PI gains, targets and limits: `include/hwcc/config.h:322-358`, loaded by
//!   `src/hwcc_pi.c:51-82`.
//! * Output shaping: `src/hwcc_actuator.c:39-95` with the rates at `config.h:219-237`.
//! * Water-temp hot flag: `src/main.c:110,142` with `config.h:284`.
//! * Control period: `config.h:70`; the AUTO call passes `0.02f` at `main.c:145`.
//! * Pump B follows pump A at `hwcc_pump.c:99` with `config.h:98`.

/// Fan-loop gain on `approach = t_out - t_amb` [percent per °C].
/// `HWCC_PI_FAN_KP_DEF` (`config.h:343`).
pub const FAN_KP: f32 = 5.0;

/// Fan-loop integral gain [percent per °C per second]. `HWCC_PI_FAN_KI_DEF` (`config.h:346`);
/// `hwcc_pi.c:28` multiplies by `dt_s`, never by a tick count.
pub const FAN_KI_PER_S: f32 = 0.5;

/// Pump-loop gain on `delta_rad = t_in - t_out` [percent per °C].
/// `HWCC_PI_PUMP_KP_DEF` (`config.h:352`).
pub const PUMP_KP: f32 = 10.0;

/// Pump-loop integral gain [percent per °C per second]. `HWCC_PI_PUMP_KI_DEF`
/// (`config.h:355`); same per-second rule as the fan.
pub const PUMP_KI_PER_S: f32 = 1.0;

/// Fan setpoint: `t_out - t_amb` [°C]. `HWCC_PI_APPROACH_TARGET_C` (`config.h:322`).
pub const FAN_APPROACH_TARGET_C: f32 = 8.0;

/// Pump setpoint: `t_in - t_out` [°C]. `HWCC_PI_DELTA_RAD_TARGET_C` (`config.h:325`).
pub const PUMP_DELTA_RAD_TARGET_C: f32 = 3.0;

/// Fan dead band [°C]. Strict `<` comparison, `hwcc_pi.c:99-101`;
/// `HWCC_PI_FAN_DEADBAND_C` (`config.h:328`).
pub const FAN_DEADBAND_C: f32 = 0.3;

/// Pump dead band [°C], strict `<`. `HWCC_PI_PUMP_DEADBAND_C` (`config.h:331`).
pub const PUMP_DEADBAND_C: f32 = 0.5;

/// Fan duty limits [percent]. `hwcc_pi.c:62-63` hard-codes `0.0f / 100.0f`.
pub const FAN_OUT_MIN: f32 = 0.0;
/// See [`FAN_OUT_MIN`].
pub const FAN_OUT_MAX: f32 = 100.0;

/// Pump duty limits [percent]: 30 % is the mainline flow-maintenance floor.
/// `hwcc_pi.c:72-77` hard-codes `30.0f / 100.0f`.
pub const PUMP_OUT_MIN: f32 = 30.0;
/// See [`PUMP_OUT_MIN`].
pub const PUMP_OUT_MAX: f32 = 100.0;

/// Initial pump integrator [percent]. `hwcc_pi.c:72` `al->pump.integ = 30.0f;`.
pub const PUMP_INTEGRAL_INITIAL: f32 = 30.0;

/// Initial fan integrator [percent]. `hwcc_pi.c:60` `al->fan.integ = 0.0f;`.
pub const FAN_INTEGRAL_INITIAL: f32 = 0.0;

/// Hot-water threshold [centi-°C]. `main.c:142` compares `max(t_in, t_out)` against
/// `HWCC_T_WARN_CENTI_C` (`config.h:284`, 5500 = 55.00 °C).
pub const HOT_WARN_CENTI_C: i16 = 5500;

/// Pump hot guard: when `delta_rad < 1.0 °C` the pump error may not be negative.
/// `HWCC_PI_DELTA_RAD_HOT_TH_C` (`config.h:337`), used at `hwcc_pi.c:111`.
pub const PUMP_HOT_DELTA_RAD_C: f32 = 1.0;

/// Anti-windup slew-block threshold [duty percent]. `HWCC_PI_SLEW_BLOCK_TH`
/// (`config.h:340`), used at `hwcc_pi.c:23`: the integrator is frozen while the
/// commanded value is more than this far from the applied value.
pub const SLEW_BLOCK_THRESHOLD_PCT: f32 = 1.0;

/// Fan up-rate [0.01 % per second]. `HWCC_SLEW_FAN_UP` = 10000 (`config.h:228`).
pub const FAN_SLEW_UP_X100_PER_S: u32 = 10_000;
/// Fan down-rate [0.01 % per second]. `HWCC_SLEW_FAN_DOWN` = 15000 (`config.h:231`).
pub const FAN_SLEW_DOWN_X100_PER_S: u32 = 15_000;
/// Pump A up-rate [0.01 % per second]. `HWCC_SLEW_PUMP_A_UP` = 4000 (`config.h:219`).
pub const PUMP_A_SLEW_UP_X100_PER_S: u32 = 4_000;
/// Pump B up-rate [0.01 % per second]. `HWCC_SLEW_PUMP_B_UP` = 2000 (`config.h:222`).
pub const PUMP_B_SLEW_UP_X100_PER_S: u32 = 2_000;
/// Both pumps down-rate [0.01 % per second]. `HWCC_SLEW_PUMP_DOWN` = 6000 (`config.h:225`).
pub const PUMP_SLEW_DOWN_X100_PER_S: u32 = 6_000;

/// Pump B target = pump A target x ratio / 1000. `HWCC_PUMP_RATIO_DEFAULT` = 1000
/// (`config.h:98`), applied at `hwcc_pump.c:99`; the host replica therefore mirrors A.
pub const PUMP_B_RATIO_X1000: u32 = 1_000;

/// Firmware AUTO step [s]. `main.c:145` passes `0.02f`; `config.h:70` fixes the
/// 20 ms / 50 Hz period. The host loop may pass a different `dt_s`; gains stay per second.
pub const FIRMWARE_DT_S: f32 = 0.02;
