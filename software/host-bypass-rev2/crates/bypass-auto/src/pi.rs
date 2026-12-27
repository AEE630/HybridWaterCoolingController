//! The host replica of `hwcc_autoloop_step` / `pi_compute`, plus the actuator slew stage.
//!
//! The firmware AUTO path is exactly two independent PI loops and a shaping pipeline:
//!
//! | Firmware | Here |
//! |---|---|
//! | `hwcc_autoloop_init` (`hwcc_pi.c:51-82`) | [`AutoController::new`] |
//! | `hwcc_autoloop_step` (`hwcc_pi.c:84-121`): error, dead band, hot guard | [`AutoController::step`] |
//! | `pi_compute` (`hwcc_pi.c:17-49`): `u_p`, saturation, slew-block anti-windup, integral clamp, output clamp | [`pi_step`] |
//! | `hwcc_pi_reset_follow_output` (`hwcc_pi.c:138-150`), used on AUTO entry at `main.c:125-128` | [`AutoController::preload`] |
//! | `hwcc_pi_preload` (`hwcc_pi.c:123-136`), the `duty - Kp*e` variant (not used by AUTO entry) | [`AutoController::preload_with_error`] |
//! | `hwcc_actuator_tick` stages 1-2 (`hwcc_actuator.c:44-68`) and the per-unit rates (`config.h:219-237`) | [`slew_toward`] |
//! | `main.c:167-170` / `hwcc_templimit_force_full` (`hwcc_templimit.c:63-66`) | the `force_full` branch in [`AutoController::step`] |
//!
//! **Calibration (M4-S3).** [`AutoController::with_settings`] takes the operator's parameter
//! calibration and sensor offsets. Gains, targets, dead bands and the pump floor come from the
//! settings. The host water-temperature envelope takes the higher of raw and calibrated
//! inlet/outlet readings. The firmware's 55 °C hot guard, the pump's
//! 1.0 °C hot delta and the raw validity flags always read [`AutoInputs`] unchanged, so a
//! −5 °C offset cannot buy headroom past the guard and no calibration can hide a safety event.
//! The factory settings are exactly [`AutoParams::factory`](crate::AutoParams::factory) and
//! [`SensorCalibration::identity`](crate::SensorCalibration::identity), which is why every
//! golden vector below still describes `AutoController::new()`.
//!
//! Three firmware details are intentionally kept, not "fixed":
//!
//! * Temperatures arrive as `int16` **centi-°C** and are divided by 100 into `f32` exactly
//!   as `main.c:137-139` does. They are not 0.1 °C and not f64.
//! * `pi_compute` clamps the integrator to `out_min - u_p .. out_max - u_p`, not to the
//!   configured `integ_min/integ_max` fields (those are dead in the firmware). A large
//!   proportional term against a limit can therefore move the integrator far outside
//!   `out_min..out_max`; the next error release reproduces the firmware's jump. Golden
//!   tests pin this.
//! * The "slew block" in `pi_compute` is only anti-windup: it freezes the integrator while
//!   `|actual - u_raw| > 1.0 %`. The actual rate limiter is the separate actuator stage
//!   below, with different up/down rates per unit.
//!
//! Not replicated, because they are outside the cited AUTO PI path: the pump start
//! sequence and switch stagger (`hwcc_pump.c:106-275`), and the 60 °C derate / 70 °C trip
//! layer (`hwcc_templimit.c:29-61`). The bypass board's switches are fixed `0x07` and the
//! backend owns abort policy; `step` only shapes the three duty bytes.

use crate::calibration::{AutoParams, AutoSettings};
use crate::constants::{
    FAN_INTEGRAL_INITIAL, FAN_OUT_MAX, FAN_OUT_MIN, FAN_SLEW_DOWN_X100_PER_S,
    FAN_SLEW_UP_X100_PER_S, HOT_WARN_CENTI_C, PUMP_A_SLEW_UP_X100_PER_S, PUMP_B_RATIO_X1000,
    PUMP_B_SLEW_UP_X100_PER_S, PUMP_HOT_DELTA_RAD_C, PUMP_INTEGRAL_INITIAL, PUMP_OUT_MAX,
    PUMP_SLEW_DOWN_X100_PER_S, SLEW_BLOCK_THRESHOLD_PCT,
};
use crate::duty::{Duties, DUTY_MAX_X100};

/// Start of the host's linear minimum-duty curve, which reaches full duty at the hot warning.
const WATER_ENVELOPE_START_C: f32 = 40.0;

/// One firmware AUTO tick's inputs.
///
/// Temperatures are the raw 24 B uplink values in centi-°C (firmware `t_*_centi_c`); the
/// host telemetry exposes 0.1 °C, so multiply those by 10 before filling this struct.
/// `applied` is the board's *applied* triple (bytes 20..22), not the last command: the
/// firmware feeds its actuators' `duty_actual` back into `pi_compute` for anti-windup
/// (`main.c:140-141`), and the slew stage needs the same starting point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoInputs {
    /// Water inlet temperature, centi-°C (firmware `snap.t_in_centi_c`).
    pub t_in_centi_c: i16,
    /// Water outlet temperature, centi-°C (`snap.t_out_centi_c`).
    pub t_out_centi_c: i16,
    /// Ambient temperature, centi-°C (`snap.t_amb_centi_c`).
    pub t_amb_centi_c: i16,
    /// `snap.t_in_valid`; `false` forces full speed at `main.c:112,167-170`.
    pub t_in_valid: bool,
    /// `snap.t_out_valid`; `false` forces full speed.
    pub t_out_valid: bool,
    /// `snap.t_amb_valid`; `false` forces full speed.
    pub t_amb_valid: bool,
    /// Applied duties read back from the board, 0.01 % units.
    pub applied: Duties,
}

impl AutoInputs {
    /// Valid sensors, zero applied duties, supplied temperatures.
    #[must_use]
    pub const fn new(t_in_centi_c: i16, t_out_centi_c: i16, t_amb_centi_c: i16) -> Self {
        Self {
            t_in_centi_c,
            t_out_centi_c,
            t_amb_centi_c,
            t_in_valid: true,
            t_out_valid: true,
            t_amb_valid: true,
            applied: Duties::ZERO,
        }
    }

    /// Set the board's applied triple (builder form).
    #[must_use]
    pub const fn with_applied(mut self, applied: Duties) -> Self {
        self.applied = applied;
        self
    }

    /// Set the three sensor-valid flags (builder form).
    #[must_use]
    pub const fn with_validity(mut self, t_in: bool, t_out: bool, t_amb: bool) -> Self {
        self.t_in_valid = t_in;
        self.t_out_valid = t_out;
        self.t_amb_valid = t_amb;
        self
    }
}

/// One PI loop's surviving state. `kd` is zero in the firmware and unused by
/// `pi_compute`; the `integ_min/integ_max` fields are dead there too, so neither exists
/// here.
#[derive(Clone, Copy, Debug)]
struct PiState {
    integ: f32,
    saturated: bool,
}

/// The four `hwcc_pi_t` values `pi_compute` actually reads. The firmware's
/// `integ_min/integ_max` fields are dead, so they are not carried.
#[derive(Clone, Copy, Debug)]
struct LoopLaw {
    kp: f32,
    ki: f32,
    out_min: f32,
    out_max: f32,
}

impl LoopLaw {
    /// The fan and pump laws from the operator's parameters. The ceilings stay fixed at 100 %;
    /// only the pump floor is calibratable (20..50 %, validated upstream).
    fn from_params(params: &AutoParams) -> (Self, Self) {
        (
            Self {
                kp: params.fan_kp,
                ki: params.fan_ki_per_s,
                out_min: FAN_OUT_MIN,
                out_max: FAN_OUT_MAX,
            },
            Self {
                kp: params.pump_kp,
                ki: params.pump_ki_per_s,
                out_min: params.pump_min_pct,
                out_max: PUMP_OUT_MAX,
            },
        )
    }
}

/// Dual independent PI with the firmware's integral state.
///
/// There are no clocks, I/O or protocol types: the caller supplies `dt_s` and the applied
/// duty readback, and receives the three duties to write this tick.
///
/// [`AutoController::new`] is the firmware identity (factory parameters, identity sensor
/// calibration). [`AutoController::with_settings`] swaps in the operator's parameter and
/// sensor calibration; the hot guard and the validity override still read the raw inputs.
#[derive(Clone, Debug)]
pub struct AutoController {
    fan: PiState,
    pump: PiState,
    settings: AutoSettings,
    fan_law: LoopLaw,
    pump_law: LoopLaw,
}

impl Default for AutoController {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoController {
    /// Cold start, exactly `hwcc_autoloop_init` (`hwcc_pi.c:51-82`): fan integrator 0 %,
    /// pump integrator 30 % (flow-maintenance floor), no saturation latched. Factory settings
    /// make this the firmware identity.
    #[must_use]
    pub fn new() -> Self {
        Self::with_settings(&AutoSettings::factory())
    }

    /// Cold start with the operator's calibration.
    ///
    /// The caller is responsible for [`AutoSettings::validate`] (the calibration store refuses
    /// an invalid request whole). An invalid settings object still produces a deterministic
    /// controller here; it never panics and never touches the wire.
    #[must_use]
    pub fn with_settings(settings: &AutoSettings) -> Self {
        let (fan_law, pump_law) = LoopLaw::from_params(&settings.params);
        Self {
            fan: PiState {
                integ: FAN_INTEGRAL_INITIAL,
                saturated: false,
            },
            pump: PiState {
                integ: PUMP_INTEGRAL_INITIAL,
                saturated: false,
            },
            settings: *settings,
            fan_law,
            pump_law,
        }
    }

    /// The settings this controller was built with.
    #[must_use]
    pub fn settings(&self) -> AutoSettings {
        self.settings
    }

    /// Swap the calibration of a live controller **without** dropping its integrators. The laws
    /// and sensor offsets move. Sensor-only updates preserve the full PI state. When the
    /// PI parameters change, each integrator is clamped into the new output band so a raised
    /// pump floor takes effect on this tick and a lowered one cannot leave the state outside it.
    /// Saturation flags are cleared because they described the old law.
    ///
    /// The caller is responsible for [`AutoSettings::validate`]; this method is deterministic
    /// for any settings and never panics.
    pub fn reconfigure(&mut self, settings: &AutoSettings) {
        let params_changed = self.settings.params != settings.params;
        self.settings = *settings;
        if !params_changed {
            // Sensor-only saves preserve the dynamic PI state, including negative integrals.
            return;
        }
        let (fan_law, pump_law) = LoopLaw::from_params(&settings.params);
        self.fan_law = fan_law;
        self.pump_law = pump_law;
        self.fan.integ = clamp(self.fan.integ, fan_law.out_min, fan_law.out_max);
        self.pump.integ = clamp(self.pump.integ, pump_law.out_min, pump_law.out_max);
        self.fan.saturated = false;
        self.pump.saturated = false;
    }

    /// Drop both integrators and saturation flags back to the cold-start values. The parameters
    /// and sensor calibration survive: re-arming auto must not silently revert an operator's
    /// calibration.
    pub fn reset(&mut self) {
        let settings = self.settings;
        *self = Self::with_settings(&settings);
    }

    /// Handover preload used by the firmware on entering AUTO: `hwcc_pi_reset_follow_output`
    /// (`hwcc_pi.c:138-150`, called at `main.c:125-128`).
    ///
    /// Each integrator becomes the **applied** duty of its loop (fan, pump A), clamped to
    /// the loop's output range. With a non-zero error the next [`step`](Self::step) still
    /// adds `Kp * e`, so this alone does not guarantee "first frame == applied"; see
    /// [`preload_with_error`](Self::preload_with_error) and the module note.
    pub fn preload(&mut self, applied: Duties) {
        let applied = applied.clamped();
        let (fan_law, pump_law) = (self.fan_law, self.pump_law);
        self.fan.integ = clamp(applied.fan_percent(), fan_law.out_min, fan_law.out_max);
        self.pump.integ = clamp(applied.pump_a_percent(), pump_law.out_min, pump_law.out_max);
    }

    /// The other firmware preload, `hwcc_pi_preload` (`hwcc_pi.c:123-136`):
    /// `integ = clamp(applied - Kp * e)`. Used with the error of the first frame, it makes
    /// that frame reproduce `applied`. It is not the call `main.c` uses on AUTO entry.
    ///
    /// `fan_error_c` / `pump_error_c` are the caller's **already conditioned** errors (the
    /// `e_now` argument in firmware terms). Non-finite errors are folded to zero rather
    /// than poisoning the integrator.
    pub fn preload_with_error(&mut self, applied: Duties, fan_error_c: f32, pump_error_c: f32) {
        let applied = applied.clamped();
        let fan_error = finite_or_zero(fan_error_c);
        let pump_error = finite_or_zero(pump_error_c);
        let (fan_law, pump_law) = (self.fan_law, self.pump_law);
        self.fan.integ = clamp(
            applied.fan_percent() - fan_law.kp * fan_error,
            fan_law.out_min,
            fan_law.out_max,
        );
        self.pump.integ = clamp(
            applied.pump_a_percent() - pump_law.kp * pump_error,
            pump_law.out_min,
            pump_law.out_max,
        );
    }

    /// Fan integrator [percent]. It is **not** guaranteed to stay inside 0..100: the
    /// firmware's dynamic clamp is `out_min - u_p .. out_max - u_p` (`hwcc_pi.c:32-39`).
    #[must_use]
    pub fn fan_integral(&self) -> f32 {
        self.fan.integ
    }

    /// Pump integrator [percent]; same dynamic-clamp caveat as [`fan_integral`](Self::fan_integral).
    #[must_use]
    pub fn pump_integral(&self) -> f32 {
        self.pump.integ
    }

    /// `pi->saturated` after the last step (`hwcc_pi.c:22-25`).
    #[must_use]
    pub fn fan_saturated(&self) -> bool {
        self.fan.saturated
    }

    /// `pi->saturated` after the last step.
    #[must_use]
    pub fn pump_saturated(&self) -> bool {
        self.pump.saturated
    }

    /// One reference AUTO tick using the firmware temperature law.
    ///
    /// Order is the firmware's: PI targets from the current applied readback
    /// (`hwcc_autoloop_step`, `main.c:136-148`), the `force_full` override
    /// (`main.c:167-170`), then the actuator slew stage. The host additionally floors
    /// each hot-guarded target at that channel's applied duty before slew limiting.
    ///
    /// * `dt_s` is the elapsed time in seconds; a non-finite or non-positive value is
    ///   treated as 0 (no integration, no slew movement). It is rounded to whole
    ///   milliseconds for the slew stage, matching `dt_ms` in `hwcc_actuator_tick`.
    /// * The returned duties are **post-slew applied** values. The PI targets are
    ///   `(u * 100.0) as u16`, exactly `main.c:147-148`, before the slew stage. During a
    ///   ramp a pump channel can therefore be below the configured pump floor even though every
    ///   PI target is clamped to it.
    /// * On any invalid temperature sensor, the target triple is forced to
    ///   `10000/10000/10000` (100 %) after the PI has run, exactly as `main.c` does; the
    ///   PI state still advances with the (possibly invalid) temperatures.
    /// * Calibration: the PI errors use the settings' sensor offsets and parameters; the hot
    ///   guard (`max(raw t_in, raw t_out) >= 55 °C` and the raw `t_in - t_out < 1.0 °C` pump
    ///   guard) and the validity flags read `inputs` **unchanged**. `inputs` is not modified.
    #[must_use]
    pub fn step(&mut self, inputs: AutoInputs, dt_s: f32) -> Duties {
        self.step_inner(inputs, dt_s, 0.0, 0.0, false)
    }

    /// One legacy host AUTO tick. Zero feed keeps the absolute water-temperature envelope active.
    /// Feed values are duty percentage points added to the PI targets before applying the floors.
    #[must_use]
    pub fn step_with_feedforward(
        &mut self,
        inputs: AutoInputs,
        dt_s: f32,
        pump_feed_pct: f32,
        fan_feed_pct: f32,
    ) -> Duties {
        self.step_inner(inputs, dt_s, pump_feed_pct, fan_feed_pct, true)
    }

    fn step_inner(
        &mut self,
        inputs: AutoInputs,
        dt_s: f32,
        pump_feed_pct: f32,
        fan_feed_pct: f32,
        use_water_envelope: bool,
    ) -> Duties {
        let dt_s = if dt_s.is_finite() && dt_s > 0.0 {
            dt_s
        } else {
            0.0
        };

        let applied = inputs.applied.clamped();
        let fan_actual = applied.fan_percent();
        let pump_actual = applied.pump_a_percent();

        // The PI sees calibrated temperatures; the safety branches below keep the raw ones.
        let settings = self.settings;
        let t_in_c = f32::from(settings.sensors.calibrate_t_in_centi_c(inputs.t_in_centi_c)) / 100.0;
        let t_out_c =
            f32::from(settings.sensors.calibrate_t_out_centi_c(inputs.t_out_centi_c)) / 100.0;
        let t_amb_c =
            f32::from(settings.sensors.calibrate_t_amb_centi_c(inputs.t_amb_centi_c)) / 100.0;
        let raw_t_in_c = f32::from(inputs.t_in_centi_c) / 100.0;
        let raw_t_out_c = f32::from(inputs.t_out_centi_c) / 100.0;
        let raw_delta_rad = raw_t_in_c - raw_t_out_c;

        // hwcc_pi.c:92-96. Two independent controlled variables; no cross-coupling.
        let approach = t_out_c - t_amb_c;
        let delta_rad = t_in_c - t_out_c;
        let mut e_fan = approach - settings.params.approach_target_c;
        let mut e_pump = delta_rad - settings.params.delta_rad_target_c;

        // hwcc_pi.c:98-104. Strict `<`: exactly 0.3 / 0.5 °C still acts.
        if e_fan.abs() < settings.params.fan_deadband_c {
            e_fan = 0.0;
        }
        if e_pump.abs() < settings.params.pump_deadband_c {
            e_pump = 0.0;
        }

        // main.c:110,142: hot_warn is `max(t_in, t_out) >= 55.00 °C`, raw integer domain.
        // Calibration is not allowed to move this threshold or the pump's raw 1.0 °C delta
        // guard; that is the owner's "never mask a safety event" rule made structural.
        let hot_warn = inputs.t_in_centi_c.max(inputs.t_out_centi_c) >= HOT_WARN_CENTI_C;
        let pump_hot_guard = hot_warn && raw_delta_rad < PUMP_HOT_DELTA_RAD_C;
        if hot_warn {
            if e_fan < 0.0 {
                e_fan = 0.0;
            }
            if pump_hot_guard && e_pump < 0.0 {
                e_pump = 0.0;
            }
        }

        // hwcc_pi.c:119-120, with the actual duties of main.c:140-141.
        let (fan_law, pump_law) = (self.fan_law, self.pump_law);
        let fan_out = pi_step(&mut self.fan, e_fan, dt_s, fan_actual, &fan_law, fan_feed_pct);
        let pump_out = pi_step(&mut self.pump, e_pump, dt_s, pump_actual, &pump_law, pump_feed_pct);

        // main.c:147-148: float percent -> uint16 x100, truncating cast.
        let mut fan_target = (fan_out * 100.0) as u16;
        let mut pump_target = (pump_out * 100.0) as u16;

        if use_water_envelope {
            let hottest_c = raw_t_in_c.max(raw_t_out_c).max(t_in_c).max(t_out_c);
            let full_c = f32::from(HOT_WARN_CENTI_C) / 100.0;
            let fraction = ((hottest_c - WATER_ENVELOPE_START_C) / (full_c - WATER_ENVELOPE_START_C))
                .clamp(0.0, 1.0);
            let pump_floor_pct = pump_law.out_min + fraction * (PUMP_OUT_MAX - pump_law.out_min);
            fan_target = fan_target.max((fraction * f32::from(DUTY_MAX_X100)) as u16);
            pump_target = pump_target.max((pump_floor_pct * 100.0) as u16);
        }

        // main.c:112,167-170 (hwcc_templimit_force_full): any water/ambient sensor
        // invalid -> pump and fan 100 %, after the PI state has already advanced.
        if !(inputs.t_in_valid && inputs.t_out_valid && inputs.t_amb_valid) {
            fan_target = DUTY_MAX_X100;
            pump_target = DUTY_MAX_X100;
        }

        // hwcc_pump.c:99-103: pump B follows pump A through the 1.000 ratio, then its own
        // slew; hwcc_pump.c:89 keeps the fan target independent.
        let mut pump_b_target = ((u32::from(pump_target) * PUMP_B_RATIO_X1000) / 1000)
            .min(u32::from(DUTY_MAX_X100)) as u16;

        // Removing a negative error still leaves the integral free to command less than
        // the applied duty. Hold each guarded actuator at its own readback in that case.
        if hot_warn {
            fan_target = fan_target.max(applied.fan_x100);
        }
        if pump_hot_guard {
            pump_target = pump_target.max(applied.pump_a_x100);
            pump_b_target = pump_b_target.max(applied.pump_b_x100);
        }

        let dt_ms = dt_ms(dt_s);
        let fan_next = slew_toward(
            applied.fan_x100,
            fan_target,
            FAN_SLEW_UP_X100_PER_S,
            FAN_SLEW_DOWN_X100_PER_S,
            dt_ms,
        );
        let pump_a_next = slew_toward(
            applied.pump_a_x100,
            pump_target,
            PUMP_A_SLEW_UP_X100_PER_S,
            PUMP_SLEW_DOWN_X100_PER_S,
            dt_ms,
        );
        let pump_b_next = slew_toward(
            applied.pump_b_x100,
            pump_b_target,
            PUMP_B_SLEW_UP_X100_PER_S,
            PUMP_SLEW_DOWN_X100_PER_S,
            dt_ms,
        );

        Duties {
            pump_a_x100: pump_a_next,
            pump_b_x100: pump_b_next,
            fan_x100: fan_next,
        }
    }
}

/// Temperature PI with an additive feed-forward term on the actuator command.
///
/// `actual_out` and the output are duty percent (`f32`), not x100; `dt_s` is seconds.
/// `saturated` is latched into `pi` even though the AUTO path never reads it back.
fn pi_step(
    pi: &mut PiState,
    e: f32,
    dt_s: f32,
    actual_out: f32,
    law: &LoopLaw,
    feed_pct: f32,
) -> f32 {
    let feed_pct = finite_or_zero(feed_pct).clamp(0.0, 100.0);
    let u_p = law.kp * e;
    let u_raw = u_p + pi.integ;

    // hwcc_pi.c:22-23. Note the direction test: a saturated integral may still unwind.
    // Compare readback with the combined demand. Count only the feed that fits
    // below the ceiling, so a saturated boost can still unwind on a negative error.
    let combined = u_raw + feed_pct.min((law.out_max - u_raw).max(0.0));
    let saturated = (combined >= law.out_max && e > 0.0) || (u_raw <= law.out_min && e < 0.0);
    let blocked_by_slew = (actual_out - combined).abs() > SLEW_BLOCK_THRESHOLD_PCT;

    pi.saturated = saturated;

    // hwcc_pi.c:27-29. Ki is per second; no tick-count accumulation.
    if !saturated && !blocked_by_slew {
        pi.integ += law.ki * e * dt_s;
    }

    // hwcc_pi.c:31-39. Dynamic limits, not the dead struct fields.
    let integ_min = law.out_min - u_p;
    let integ_max = law.out_max - u_p;
    if pi.integ < integ_min {
        pi.integ = integ_min;
    }
    if pi.integ > integ_max {
        pi.integ = integ_max;
    }

    // hwcc_pi.c:41-47.
    let mut out = u_p + pi.integ;
    if out < law.out_min {
        out = law.out_min;
    }
    if out > law.out_max {
        out = law.out_max;
    }
    (out + feed_pct).min(law.out_max)
}

/// Stages 1-2 of `hwcc_actuator_tick` (`hwcc_actuator.c:44-68`): range clamp is already
/// guaranteed by [`Duties`], then a direction-dependent integer slew.
///
/// `max_delta = rate * dt_ms / 1000`, truncated as in the firmware. Values are x100
/// (0.01 %); the rates are x100 per second.
fn slew_toward(actual: u16, target: u16, up: u32, down: u32, dt_ms: u32) -> u16 {
    let rate = if target > actual { up } else { down };
    let max_delta = (u64::from(rate) * u64::from(dt_ms) / 1000).min(i32::MAX as u64) as i32;
    let diff = i32::from(target) - i32::from(actual);
    let limited = diff.clamp(-max_delta, max_delta);
    (i32::from(actual) + limited) as u16
}

/// `dt_ms` for the slew stage: elapsed seconds rounded to the nearest whole millisecond.
/// `0.02f32 * 1000.0` is 19.9999995, so truncation would lose the firmware's 20 ms tick.
fn dt_ms(dt_s: f32) -> u32 {
    (dt_s * 1000.0).round() as u32
}

fn clamp(value: f32, min: f32, max: f32) -> f32 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dt_is_rounded_to_whole_milliseconds() {
        // The firmware's own 0.02f must come back as 20, not 19.
        assert_eq!(dt_ms(f32::from_bits(0x3ca3d70a)), 20);
        assert_eq!(dt_ms(0.05), 50);
        assert_eq!(dt_ms(1.0), 1000);
        assert_eq!(dt_ms(0.0), 0);
        assert_eq!(dt_ms(-1.0), 0);
    }

    #[test]
    fn slew_stage_uses_separate_up_and_down_rates() {
        // 20 ms: fan 2 %/3 %, pump A 0.8 %/1.2 %, pump B 0.4 %/1.2 %.
        assert_eq!(slew_toward(0, 10_000, 10_000, 15_000, 20), 200);
        assert_eq!(slew_toward(10_000, 0, 10_000, 15_000, 20), 9_700);
        assert_eq!(slew_toward(0, 10_000, 4_000, 6_000, 20), 80);
        assert_eq!(slew_toward(10_000, 0, 4_000, 6_000, 20), 9_880);
        assert_eq!(slew_toward(0, 10_000, 2_000, 6_000, 20), 40);
        // A target inside one step reaches it exactly.
        assert_eq!(slew_toward(1_000, 1_001, 10_000, 15_000, 20), 1_001);
    }

    // Calibration (M4-S3) --------------------------------------------------

    fn settings_with(mutate: impl FnOnce(&mut AutoSettings)) -> AutoSettings {
        let mut settings = AutoSettings::factory();
        mutate(&mut settings);
        settings.validate().expect("test settings must be valid");
        settings
    }

    #[test]
    fn reset_keeps_the_operator_calibration_and_the_cold_start() {
        let settings = settings_with(|settings| {
            settings.params.pump_min_pct = 50.0;
            settings.sensors.t_in_offset_c = 0.5;
        });
        let mut controller = AutoController::with_settings(&settings);
        let _ = controller.step(AutoInputs::new(4_000, 3_500, 2_500), 1.0);
        controller.reset();
        assert_eq!(controller.settings(), settings, "reset reverted the calibration");
        assert_eq!(controller.fan_integral(), FAN_INTEGRAL_INITIAL);
        assert_eq!(controller.pump_integral(), PUMP_INTEGRAL_INITIAL);
    }

    #[test]
    fn pump_floor_parameter_moves_the_output_floor_not_the_ceiling() {
        // Raw delta 0 < target 3, so the pump wants its floor; applied 50 % downslews to it.
        let inputs = AutoInputs::new(3_500, 3_500, 2_500).with_applied(Duties::new(5_000, 5_000, 0));

        let mut factory = AutoController::new();
        let out = factory.step(inputs, 0.02);
        assert_eq!(out.pump_a_x100, 4_880, "factory target 30 %, down 1.2 %/20 ms");
        assert_eq!(out.pump_b_x100, 4_880);

        let settings = settings_with(|settings| settings.params.pump_min_pct = 50.0);
        let mut calibrated = AutoController::with_settings(&settings);
        let out = calibrated.step(inputs, 0.02);
        assert_eq!(out.pump_a_x100, 5_000, "calibrated 50 % floor");
        assert_eq!(out.pump_b_x100, 5_000);
    }

    #[test]
    fn temperature_offset_changes_the_pi_error_and_therefore_the_pump_target() {
        let inputs = AutoInputs::new(4_000, 3_500, 2_500).with_applied(Duties::new(3_000, 3_000, 0));

        let mut factory = AutoController::new();
        let out = factory.step(inputs, 1.0);
        assert_eq!(out.pump_a_x100, 5_000, "raw delta 5 -> e 2 -> 50 %");

        let settings = settings_with(|settings| settings.sensors.t_in_offset_c = -1.0);
        let mut offset = AutoController::with_settings(&settings);
        let out = offset.step(inputs, 1.0);
        assert_eq!(out.pump_a_x100, 4_000, "calibrated delta 4 -> e 1 -> 40 %");
    }

    #[test]
    fn power_feed_is_added_once_to_the_pi_target_and_follows_each_slew_rate() {
        let mut controller = AutoController::new();
        let mut applied = Duties::from_percent(30, 30, 20);
        controller.preload(applied);
        let input = AutoInputs::new(3500, 3200, 2400); // both errors zero
        for cycle in 0..120 {
            applied = controller.step_with_feedforward(input.with_applied(applied), 0.05, 15.0, 40.0);
            if cycle == 0 {
                assert_eq!(applied, Duties::from_percent(32, 31, 25));
            }
        }
        assert_eq!(applied, Duties::from_percent(45, 45, 60));
        for _ in 0..20 {
            applied = controller.step_with_feedforward(input.with_applied(applied), 0.05, 7.5, 20.0);
        }
        assert_eq!(applied, Duties::new(3750, 3750, 4000));
        let hot = AutoInputs::new(5500, 5500, 5000).with_applied(applied);
        applied = controller.step_with_feedforward(hot, 0.05, 0.0, 0.0);
        assert_eq!(applied, Duties::new(3950, 3850, 4500));
        for _ in 0..20 {
            applied = controller.step_with_feedforward(input.with_applied(applied), 0.05, 0.0, 0.0);
        }
        assert_eq!(applied, Duties::from_percent(30, 30, 20));
    }

    #[test]
    fn water_envelope_competes_with_feed_and_releases_as_water_cools() {
        let mut controller = AutoController::new();
        let mut applied = Duties::from_percent(30, 30, 20);
        controller.preload(applied);
        // Both PI errors stay zero as the entire loop and the intake air warm and cool.
        for (inlet, pump_feed, fan_feed, expected) in [
            (4000, 0.0, 0.0, Duties::from_percent(30, 30, 20)),
            (4300, 15.0, 40.0, Duties::from_percent(45, 45, 60)),
            (4750, 0.0, 0.0, Duties::from_percent(65, 65, 50)),
            (5500, 0.0, 0.0, Duties::from_percent(100, 100, 100)),
            (4750, 0.0, 0.0, Duties::from_percent(65, 65, 50)),
            (3900, 0.0, 0.0, Duties::from_percent(30, 30, 20)),
        ] {
            let sample = AutoInputs::new(inlet, inlet - 300, inlet - 1100);
            for _ in 0..100 {
                applied = controller.step_with_feedforward(sample.with_applied(applied), 0.05, pump_feed, fan_feed);
            }
            assert_eq!(applied, expected, "inlet {inlet}");
        }
    }

    #[test]
    fn water_envelope_uses_the_hotter_probe_and_calibration_cannot_mask_heat() {
        for (outlet, offset) in [(5500, -5.0), (5000, 5.0)] {
            let settings = settings_with(|s| s.sensors.t_out_offset_c = offset);
            let mut controller = AutoController::with_settings(&settings);
            let sample = AutoInputs::new(4900, outlet, 5500);
            let mut applied = Duties::ZERO;
            for _ in 0..110 {
                applied = controller.step_with_feedforward(sample.with_applied(applied), 0.05, 0.0, 0.0);
            }
            assert_eq!(applied, Duties::from_percent(100, 100, 100));
        }
    }

    #[test]
    fn pi_integrates_at_the_combined_readback_and_stops_at_the_output_ceiling() {
        let mut controller = AutoController::new();
        let mut applied = Duties::from_percent(90, 90, 50);
        controller.preload(applied);
        let input = AutoInputs::new(3690, 3300, 2400); // positive errors on both loops
        for _ in 0..80 {
            applied = controller.step_with_feedforward(input.with_applied(applied), 0.05, 15.0, 40.0);
        }
        assert_eq!(applied.pump_a_x100, DUTY_MAX_X100);
        assert!(controller.pump_saturated());
        assert_eq!(controller.pump_integral(), 90.0);
        assert!(controller.fan_integral() > 50.0, "feed must not permanently block fan integration");
    }

    #[test]
    fn hot_guard_holds_each_applied_channel_when_the_proportional_term_drops() {
        let mut controller = AutoController::new();
        let mut applied = Duties::from_percent(40, 40, 40);
        controller.preload(applied);
        for _ in 0..12 {
            applied = controller.step(AutoInputs::new(5900, 5400, 2800).with_applied(applied), 0.05);
        }
        assert!(applied.pump_a_x100 > applied.pump_b_x100 && applied.pump_b_x100 > 4000);
        assert!(applied.fan_x100 > 4000);
        let hot = AutoInputs::new(5500, 5500, 5000).with_applied(applied);
        assert_eq!(controller.step(hot, 0.05), applied);
        let cool = AutoInputs::new(5490, 5490, 5000).with_applied(applied);
        let next = controller.step(cool, 0.05);
        assert!(next.pump_a_x100 < applied.pump_a_x100 && next.pump_b_x100 < applied.pump_b_x100);
        assert!(next.fan_x100 < applied.fan_x100);
    }

    #[test]
    fn flow_display_calibration_preserves_live_integrals_and_targets() {
        let mut unchanged = AutoController::new();
        let mut applied = Duties::from_percent(50, 50, 50);
        unchanged.preload(applied);
        applied = unchanged.step(AutoInputs::new(4500, 3000, 2200).with_applied(applied), 0.05);
        assert!(unchanged.pump_integral() < 0.0);
        let mut edited = unchanged.clone();
        let mut settings = edited.settings();
        settings.sensors.flow_k_ppl = 500;
        edited.reconfigure(&settings);
        assert_eq!(edited.settings(), settings);
        assert_eq!(edited.pump_integral(), unchanged.pump_integral());
        for _ in 0..20 {
            let sample = AutoInputs::new(3900, 3000, 2200).with_applied(applied);
            applied = unchanged.step(sample, 0.05);
            assert_eq!(edited.step(sample, 0.05), applied);
        }
    }

    #[test]
    fn hot_guard_condition_uses_raw_temperatures_not_calibrated_ones() {
        // Raw 55/55 at ambient 55: both errors are negative. The -5 °C offsets make the
        // calibrated temperatures 50 °C, *below* the 55 °C threshold; a guard that tested
        // calibrated values would not fire and both loops would decelerate. The raw condition
        // fires and zeroes the negative errors, so the preloaded 40/40/40 holds.
        let settings = settings_with(|settings| {
            settings.sensors.t_in_offset_c = -5.0;
            settings.sensors.t_out_offset_c = -5.0;
        });
        let applied = Duties::new(4_000, 4_000, 4_000);
        let mut controller = AutoController::with_settings(&settings);
        controller.preload(applied);
        let out = controller.step(
            AutoInputs::new(5_500, 5_500, 5_500).with_applied(applied),
            0.02,
        );
        assert_eq!(out, applied, "the hot guard tested calibrated temperatures");
    }

    #[test]
    fn pump_hot_delta_reads_the_raw_delta_not_the_calibrated_one() {
        // Raw delta exactly 1.0 °C is not below the guard, so the pump may decelerate. The
        // -5 °C offset makes the calibrated delta -4 °C, which would make a calibrated guard
        // clamp the negative error and hold the pump. Raw wins: 40 % downslews to 38.8 %.
        let settings = settings_with(|settings| settings.sensors.t_in_offset_c = -5.0);
        let applied = Duties::new(4_000, 4_000, 2_000);
        let mut controller = AutoController::with_settings(&settings);
        controller.preload(applied);
        let out = controller.step(
            AutoInputs::new(5_600, 5_500, 5_500).with_applied(applied),
            0.02,
        );
        assert_eq!(out.pump_a_x100, 3_880, "the raw 1.0 °C delta blocked deceleration");
    }

    #[test]
    fn the_55_degree_threshold_stays_raw_even_at_five_degrees_of_offset() {
        // 54.9 raw with +5 offset is 59.9 calibrated; the firmware threshold is raw 55.0, so
        // this tick is not hot and may decelerate.
        let settings = settings_with(|settings| settings.sensors.t_in_offset_c = 5.0);
        let applied = Duties::new(4_000, 4_000, 2_000);
        let mut controller = AutoController::with_settings(&settings);
        controller.preload(applied);
        let out = controller.step(
            AutoInputs::new(5_490, 5_490, 5_500).with_applied(applied),
            0.02,
        );
        assert!(
            out.fan_x100 < applied.fan_x100,
            "a raw 54.9 °C tick was treated as hot: {out:?}"
        );
    }

    #[test]
    fn invalid_sensors_still_force_full_scale_under_calibration() {
        let settings = settings_with(|settings| {
            settings.sensors.t_in_offset_c = -5.0;
            settings.sensors.t_out_offset_c = 5.0;
            settings.sensors.t_amb_offset_c = 3.0;
            settings.params.pump_min_pct = 50.0;
        });
        let inputs = AutoInputs::new(-7_740, 3_000, 2_500)
            .with_validity(false, true, true)
            .with_applied(Duties::new(2_000, 2_000, 1_000));
        let mut controller = AutoController::with_settings(&settings);
        let out = controller.step(inputs, 0.05);
        assert_eq!(out, Duties::new(2_200, 2_100, 1_500));
    }

    #[test]
    fn flow_constant_never_reaches_the_controller() {
        let inputs = AutoInputs::new(4_000, 3_500, 2_500).with_applied(Duties::new(3_000, 3_000, 0));
        let mut low = AutoController::with_settings(&settings_with(|settings| {
            settings.sensors.flow_k_ppl = 100;
        }));
        let mut high = AutoController::with_settings(&settings_with(|settings| {
            settings.sensors.flow_k_ppl = 2_000;
        }));
        assert_eq!(low.step(inputs, 1.0), high.step(inputs, 1.0));
    }

    #[test]
    fn reconfigure_keeps_the_integrators_inside_the_new_law() {
        let settings = settings_with(|settings| settings.sensors.t_in_offset_c = 1.0);
        let mut controller = AutoController::with_settings(&settings);
        assert_eq!(controller.pump_integral(), 30.0, "cold start is the 30 % floor");

        let tight = settings_with(|settings| settings.params.pump_min_pct = 50.0);
        controller.reconfigure(&tight);
        assert_eq!(controller.settings(), tight, "reconfigure did not store the settings");
        assert_eq!(controller.pump_integral(), 50.0, "the raised floor did not clamp");
        assert_eq!(controller.fan_integral(), 0.0, "an unrelated integral moved");

        let loose = settings_with(|settings| settings.params.pump_min_pct = 20.0);
        controller.reconfigure(&loose);
        assert_eq!(controller.pump_integral(), 50.0, "lowering the floor must not move state");

        // The new sensor offset is live on the next step: raw delta 5 becomes 4 -> e 1 ->
        // 10 + 50 = 60 % target, slew-limited from the applied 40 % by 2 %/50 ms.
        let inputs =
            AutoInputs::new(4_000, 3_500, 2_500).with_applied(Duties::new(4_000, 4_000, 2_000));
        let out = controller.step(inputs, 0.05);
        assert_eq!(out.pump_a_x100, 4_200, "the new offset did not reach the PI error");
    }
}
