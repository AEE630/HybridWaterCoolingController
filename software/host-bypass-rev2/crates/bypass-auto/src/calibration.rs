//! Host-side calibration: the auto parameters the plan allows an operator to tune, and the
//! sensor corrections that feed **host display and host auto input only**.
//!
//! Owner ruling (M4): calibration must never mask a safety event. The bypass board's 5 A trip,
//! its 20/20/10 fallback and the all-stop level are computed from raw firmware values; the host
//! cannot and must not change them. This module therefore has no current or RPM calibration at
//! all: a host-side current gain could make a 5.1 A rail read 4.8 A and hide the trip. Flow is
//! display-only (the firmware never feeds it into a loop), and the temperature offsets are
//! bounded to ±5.0 °C in 0.1 °C steps so they cannot buy unlimited headroom past the 55 °C hot
//! guard. [`AutoController`](crate::AutoController) uses calibrated temperatures for the PI
//! errors and the hotter of raw and calibrated water temperatures for the host envelope, while
//! its hot guard and sensor-validity branch keep using the raw centi-°C inputs.
//!
//! **Parameter calibration** is host-auto tuning only. The bypass downlink is eight bytes of
//! duties and switches; there is no parameter channel, so nothing here is "sent to firmware".
//! The firmware AUTO constants remain the factory values:
//!
//! | Parameter | Factory | Allowed |
//! |---|---:|---|
//! | fan Kp / Ki | 5.0 / 0.5 s⁻¹ | 1..20 / 0.05..5 |
//! | pump Kp / Ki | 10.0 / 1.0 s⁻¹ | 2..40 / 0.1..10 |
//! | approach target | 8.0 °C | 4..12 |
//! | delta-rad target | 3.0 °C | 1..6 |
//! | fan / pump deadband | 0.3 / 0.5 °C | 0..1.0 |
//! | pump minimum | 30 % | 20..50 |
//!
//! Everything else is fixed and deliberately **not** a field: fan output ceiling 100 %, hot
//! guard 55 °C / 1.0 °C, slew-block threshold 1 %, slew rates, soft start, feed-forward.
//!
//! All arithmetic is `f32`, like the firmware. Validation is explicit and returns one typed
//! issue per bad field; callers must refuse the whole request, never apply the good half.

use std::fmt;

/// Fan proportional gain lower bound [% per °C]. `config.h:343` factory 5.0.
pub const FAN_KP_MIN: f32 = 1.0;
/// Fan proportional gain upper bound [% per °C].
pub const FAN_KP_MAX: f32 = 20.0;
/// Fan integral gain lower bound [% per °C per second]. `config.h:346` factory 0.5.
pub const FAN_KI_MIN: f32 = 0.05;
/// Fan integral gain upper bound [% per °C per second].
pub const FAN_KI_MAX: f32 = 5.0;
/// Pump proportional gain lower bound [% per °C]. `config.h:352` factory 10.0.
pub const PUMP_KP_MIN: f32 = 2.0;
/// Pump proportional gain upper bound [% per °C].
pub const PUMP_KP_MAX: f32 = 40.0;
/// Pump integral gain lower bound [% per °C per second]. `config.h:355` factory 1.0.
pub const PUMP_KI_MIN: f32 = 0.1;
/// Pump integral gain upper bound [% per °C per second].
pub const PUMP_KI_MAX: f32 = 10.0;
/// Approach-target lower bound [°C]. `config.h:322` factory 8.0.
pub const APPROACH_TARGET_MIN_C: f32 = 4.0;
/// Approach-target upper bound [°C].
pub const APPROACH_TARGET_MAX_C: f32 = 12.0;
/// Delta-rad target lower bound [°C]. `config.h:325` factory 3.0.
pub const DELTA_RAD_TARGET_MIN_C: f32 = 1.0;
/// Delta-rad target upper bound [°C].
pub const DELTA_RAD_TARGET_MAX_C: f32 = 6.0;
/// Dead-band lower bound [°C]. `config.h:328,331` factories 0.3 / 0.5.
pub const DEADBAND_MIN_C: f32 = 0.0;
/// Dead-band upper bound [°C]. The hot guard and slew block stay fixed regardless.
pub const DEADBAND_MAX_C: f32 = 1.0;
/// Pump minimum-duty lower bound [%]. The flow-maintenance floor may not go below 20.
pub const PUMP_MIN_PCT_MIN: f32 = 20.0;
/// Pump minimum-duty upper bound [%]. The pump output ceiling stays fixed at 100 %.
pub const PUMP_MIN_PCT_MAX: f32 = 50.0;

/// Temperature-offset bound, symmetric [°C]. The plan allows ±5.0 °C in 0.1 °C steps.
pub const TEMPERATURE_OFFSET_LIMIT_C: f32 = 5.0;
/// Temperature-offset quantisation [°C].
pub const TEMPERATURE_OFFSET_STEP_C: f32 = 0.1;
/// Flow pulse constant factory [pulses per litre]. The firmware reports flow with this value.
pub const FLOW_K_FACTORY_PPL: u16 = 450;
/// Flow pulse constant lower bound [pulses per litre].
pub const FLOW_K_MIN_PPL: u16 = 100;
/// Flow pulse constant upper bound [pulses per litre].
pub const FLOW_K_MAX_PPL: u16 = 2_000;
/// Flow pulse constant quantisation [pulses per litre].
pub const FLOW_K_STEP_PPL: u16 = 10;

/// The exact float tolerance used for a 0.1 °C step check. `0.3 / 0.1` is not exactly 3 in
/// binary floating point, so an exact comparison would reject a value the slider produces.
const STEP_EPSILON: f32 = 1.0e-4;

/// One rejected field. The pair `(min, max)` is carried so the message can state the allowed
/// domain without a second lookup table; `kind` distinguishes "not a number" from "outside".
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FieldIssue {
    /// Stable machine name, identical to the field name in the persisted JSON.
    pub field: &'static str,
    /// The rejected value. `NaN` prints as `NaN`.
    pub value: f32,
    /// Inclusive lower bound, or the step size for [`IssueKind::OffStep`].
    pub min: f32,
    /// Inclusive upper bound, or the step size for [`IssueKind::OffStep`].
    pub max: f32,
    /// Why the field was rejected.
    pub kind: IssueKind,
}

/// Why a field failed validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueKind {
    /// `NaN` or an infinity.
    NotFinite,
    /// Finite, but outside `min..=max`.
    OutOfRange,
    /// Inside the range but not on the documented step grid (`min`/`max` hold the step).
    OffStep,
}

impl fmt::Display for FieldIssue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            IssueKind::NotFinite => write!(formatter, "{} 必须是有限数", self.field),
            IssueKind::OutOfRange => write!(
                formatter,
                "{}={} 超出允许范围 {}..{}",
                self.field, self.value, self.min, self.max
            ),
            IssueKind::OffStep => write!(
                formatter,
                "{}={} 不在 {} 的步长上",
                self.field, self.value, self.min
            ),
        }
    }
}

/// Every issue found in one request. The store refuses the whole request when this is non-empty.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidationErrors(pub Vec<FieldIssue>);

impl fmt::Display for ValidationErrors {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, issue) in self.0.iter().enumerate() {
            if index > 0 {
                write!(formatter, "；")?;
            }
            write!(formatter, "{issue}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ValidationErrors {}

/// The tunable half of the host AUTO law. Factory values equal the firmware constants one for
/// one, so an uncalibrated controller reproduces the S2 golden vectors.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoParams {
    /// Fan proportional gain [% per °C].
    pub fan_kp: f32,
    /// Fan integral gain [% per °C per second].
    pub fan_ki_per_s: f32,
    /// Pump proportional gain [% per °C].
    pub pump_kp: f32,
    /// Pump integral gain [% per °C per second].
    pub pump_ki_per_s: f32,
    /// Fan setpoint `t_out - t_amb` [°C].
    pub approach_target_c: f32,
    /// Pump setpoint `t_in - t_out` [°C].
    pub delta_rad_target_c: f32,
    /// Fan error dead band [°C]; strict `<`, like the firmware.
    pub fan_deadband_c: f32,
    /// Pump error dead band [°C]; strict `<`.
    pub pump_deadband_c: f32,
    /// Pump output floor [%]. Never below [`PUMP_MIN_PCT_MIN`]; the ceiling stays 100 %.
    pub pump_min_pct: f32,
}

impl AutoParams {
    /// The firmware's own values (`config.h:322-358`), i.e. no parameter calibration.
    #[must_use]
    pub const fn factory() -> Self {
        Self {
            fan_kp: crate::constants::FAN_KP,
            fan_ki_per_s: crate::constants::FAN_KI_PER_S,
            pump_kp: crate::constants::PUMP_KP,
            pump_ki_per_s: crate::constants::PUMP_KI_PER_S,
            approach_target_c: crate::constants::FAN_APPROACH_TARGET_C,
            delta_rad_target_c: crate::constants::PUMP_DELTA_RAD_TARGET_C,
            fan_deadband_c: crate::constants::FAN_DEADBAND_C,
            pump_deadband_c: crate::constants::PUMP_DEADBAND_C,
            pump_min_pct: crate::constants::PUMP_OUT_MIN,
        }
    }

    /// `true` exactly when every field equals [`AutoParams::factory`].
    #[must_use]
    pub fn is_factory(&self) -> bool {
        *self == Self::factory()
    }

    /// Explicit bounds check. One issue per bad field; all issues are returned, so the UI can
    /// mark several inputs in one pass.
    pub fn validate(&self) -> Result<(), ValidationErrors> {
        let mut issues = Vec::new();
        check_range(&mut issues, "fan_kp", self.fan_kp, FAN_KP_MIN, FAN_KP_MAX);
        check_range(
            &mut issues,
            "fan_ki_per_s",
            self.fan_ki_per_s,
            FAN_KI_MIN,
            FAN_KI_MAX,
        );
        check_range(&mut issues, "pump_kp", self.pump_kp, PUMP_KP_MIN, PUMP_KP_MAX);
        check_range(
            &mut issues,
            "pump_ki_per_s",
            self.pump_ki_per_s,
            PUMP_KI_MIN,
            PUMP_KI_MAX,
        );
        check_range(
            &mut issues,
            "approach_target_c",
            self.approach_target_c,
            APPROACH_TARGET_MIN_C,
            APPROACH_TARGET_MAX_C,
        );
        check_range(
            &mut issues,
            "delta_rad_target_c",
            self.delta_rad_target_c,
            DELTA_RAD_TARGET_MIN_C,
            DELTA_RAD_TARGET_MAX_C,
        );
        check_range(
            &mut issues,
            "fan_deadband_c",
            self.fan_deadband_c,
            DEADBAND_MIN_C,
            DEADBAND_MAX_C,
        );
        check_range(
            &mut issues,
            "pump_deadband_c",
            self.pump_deadband_c,
            DEADBAND_MIN_C,
            DEADBAND_MAX_C,
        );
        check_range(
            &mut issues,
            "pump_min_pct",
            self.pump_min_pct,
            PUMP_MIN_PCT_MIN,
            PUMP_MIN_PCT_MAX,
        );
        if issues.is_empty() {
            Ok(())
        } else {
            Err(ValidationErrors(issues))
        }
    }
}

impl Default for AutoParams {
    fn default() -> Self {
        Self::factory()
    }
}

/// The host-side sensor corrections. Temperature carries an **offset only** (a gain would
/// double-correct a wire that is already 0.1 °C); flow carries the pulse constant, which
/// behaves like a gain but is display-only. Current and RPM have no field on purpose.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SensorCalibration {
    /// Added to the raw water-inlet temperature [°C], -5.0..=5.0 in 0.1 steps.
    pub t_in_offset_c: f32,
    /// Added to the raw water-outlet temperature [°C].
    pub t_out_offset_c: f32,
    /// Added to the raw ambient temperature [°C].
    pub t_amb_offset_c: f32,
    /// Flow pulse constant [pulses per litre], 100..=2000 in 10 p/L steps.
    pub flow_k_ppl: u16,
}

impl SensorCalibration {
    /// The identity calibration: zero offsets and the firmware's 450 p/L constant.
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            t_in_offset_c: 0.0,
            t_out_offset_c: 0.0,
            t_amb_offset_c: 0.0,
            flow_k_ppl: FLOW_K_FACTORY_PPL,
        }
    }

    /// `true` when the calibration changes neither a temperature nor the flow scale.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.t_in_offset_c == 0.0
            && self.t_out_offset_c == 0.0
            && self.t_amb_offset_c == 0.0
            && self.flow_k_ppl == FLOW_K_FACTORY_PPL
    }

    /// Explicit bounds, range first and step second, one issue per field.
    pub fn validate(&self) -> Result<(), ValidationErrors> {
        let mut issues = Vec::new();
        check_stepped(
            &mut issues,
            "t_in_offset_c",
            self.t_in_offset_c,
            -TEMPERATURE_OFFSET_LIMIT_C,
            TEMPERATURE_OFFSET_LIMIT_C,
            TEMPERATURE_OFFSET_STEP_C,
        );
        check_stepped(
            &mut issues,
            "t_out_offset_c",
            self.t_out_offset_c,
            -TEMPERATURE_OFFSET_LIMIT_C,
            TEMPERATURE_OFFSET_LIMIT_C,
            TEMPERATURE_OFFSET_STEP_C,
        );
        check_stepped(
            &mut issues,
            "t_amb_offset_c",
            self.t_amb_offset_c,
            -TEMPERATURE_OFFSET_LIMIT_C,
            TEMPERATURE_OFFSET_LIMIT_C,
            TEMPERATURE_OFFSET_STEP_C,
        );
        let k = f32::from(self.flow_k_ppl);
        if !(FLOW_K_MIN_PPL..=FLOW_K_MAX_PPL).contains(&self.flow_k_ppl) {
            issues.push(FieldIssue {
                field: "flow_k_ppl",
                value: k,
                min: f32::from(FLOW_K_MIN_PPL),
                max: f32::from(FLOW_K_MAX_PPL),
                kind: IssueKind::OutOfRange,
            });
        } else if self.flow_k_ppl % FLOW_K_STEP_PPL != 0 {
            issues.push(FieldIssue {
                field: "flow_k_ppl",
                value: k,
                min: f32::from(FLOW_K_STEP_PPL),
                max: f32::from(FLOW_K_STEP_PPL),
                kind: IssueKind::OffStep,
            });
        }
        if issues.is_empty() {
            Ok(())
        } else {
            Err(ValidationErrors(issues))
        }
    }

    /// Calibrated water-inlet temperature [°C] from a raw reading [°C].
    #[must_use]
    pub fn calibrate_t_in_c(&self, raw_c: f32) -> f32 {
        calibrate_temperature_c(raw_c, self.t_in_offset_c)
    }

    /// Calibrated water-outlet temperature [°C].
    #[must_use]
    pub fn calibrate_t_out_c(&self, raw_c: f32) -> f32 {
        calibrate_temperature_c(raw_c, self.t_out_offset_c)
    }

    /// Calibrated ambient temperature [°C].
    #[must_use]
    pub fn calibrate_t_amb_c(&self, raw_c: f32) -> f32 {
        calibrate_temperature_c(raw_c, self.t_amb_offset_c)
    }

    /// Inverse of [`calibrate_t_in_c`](Self::calibrate_t_in_c).
    #[must_use]
    pub fn inverse_t_in_c(&self, calibrated_c: f32) -> f32 {
        inverse_temperature_c(calibrated_c, self.t_in_offset_c)
    }

    /// Inverse of [`calibrate_t_out_c`](Self::calibrate_t_out_c).
    #[must_use]
    pub fn inverse_t_out_c(&self, calibrated_c: f32) -> f32 {
        inverse_temperature_c(calibrated_c, self.t_out_offset_c)
    }

    /// Inverse of [`calibrate_t_amb_c`](Self::calibrate_t_amb_c).
    #[must_use]
    pub fn inverse_t_amb_c(&self, calibrated_c: f32) -> f32 {
        inverse_temperature_c(calibrated_c, self.t_amb_offset_c)
    }

    /// Calibrated inlet temperature in the controller's centi-°C domain. The offset is stored in
    /// 0.1 °C, so it is scaled by ten; `saturating_add` keeps an extreme raw value from wrapping.
    #[must_use]
    pub fn calibrate_t_in_centi_c(&self, raw_centi_c: i16) -> i16 {
        calibrate_temperature_centi_c(raw_centi_c, self.t_in_offset_c)
    }

    /// Calibrated outlet temperature in centi-°C.
    #[must_use]
    pub fn calibrate_t_out_centi_c(&self, raw_centi_c: i16) -> i16 {
        calibrate_temperature_centi_c(raw_centi_c, self.t_out_offset_c)
    }

    /// Calibrated ambient temperature in centi-°C.
    #[must_use]
    pub fn calibrate_t_amb_centi_c(&self, raw_centi_c: i16) -> i16 {
        calibrate_temperature_centi_c(raw_centi_c, self.t_amb_offset_c)
    }

    /// Calibrated flow [L/min] from the firmware's flow reading [L/min].
    ///
    /// The host never sees pulses, only the firmware's already-scaled L/min. With `K` pulses per
    /// litre, the firmware's number is `pulses / K_fw`; the true flow is `pulses / K`, so the
    /// host can only scale by `K_fw / K`. Display-only: flow is not an auto input.
    #[must_use]
    pub fn calibrate_flow_lpm(&self, raw_lpm: f32) -> f32 {
        calibrate_flow_lpm(raw_lpm, self.flow_k_ppl)
    }

    /// Inverse of [`calibrate_flow_lpm`](Self::calibrate_flow_lpm).
    #[must_use]
    pub fn inverse_flow_lpm(&self, calibrated_lpm: f32) -> f32 {
        inverse_flow_lpm(calibrated_lpm, self.flow_k_ppl)
    }
}

impl Default for SensorCalibration {
    fn default() -> Self {
        Self::identity()
    }
}

/// Everything the AUTO controller needs that an operator may calibrate.
///
/// The factory value reproduces `AutoController::new()` exactly. A calibrated value is applied
/// inside [`crate::AutoController::step`]: parameters shape the law, sensor offsets shape the PI
/// errors, and the raw inputs still drive the hot guard and the sensor-validity override.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoSettings {
    /// Tunable PI values.
    pub params: AutoParams,
    /// Sensor corrections for PI errors and the host's absolute water-temperature envelope.
    pub sensors: SensorCalibration,
}

impl AutoSettings {
    /// The firmware's parameters with the identity sensor calibration.
    #[must_use]
    pub const fn factory() -> Self {
        Self {
            params: AutoParams::factory(),
            sensors: SensorCalibration::identity(),
        }
    }

    /// Factory parameters **and** factory sensors.
    #[must_use]
    pub fn is_factory(&self) -> bool {
        self.params.is_factory() && self.sensors.is_identity()
    }

    /// Both halves, all issues together; one rejected field refuses the whole settings object.
    pub fn validate(&self) -> Result<(), ValidationErrors> {
        let mut issues = Vec::new();
        if let Err(params) = self.params.validate() {
            issues.extend(params.0);
        }
        if let Err(sensors) = self.sensors.validate() {
            issues.extend(sensors.0);
        }
        if issues.is_empty() {
            Ok(())
        } else {
            Err(ValidationErrors(issues))
        }
    }
}

impl Default for AutoSettings {
    fn default() -> Self {
        Self::factory()
    }
}

/// Offset a raw temperature [°C]; a non-finite reading is passed through untouched so callers
/// can keep "missing" distinct from "zero".
#[must_use]
pub fn calibrate_temperature_c(raw_c: f32, offset_c: f32) -> f32 {
    if raw_c.is_finite() {
        raw_c + offset_c
    } else {
        raw_c
    }
}

/// Remove a temperature offset [°C].
#[must_use]
pub fn inverse_temperature_c(calibrated_c: f32, offset_c: f32) -> f32 {
    if calibrated_c.is_finite() {
        calibrated_c - offset_c
    } else {
        calibrated_c
    }
}

/// The 0.1 °C offset in the controller's centi-°C domain.
#[must_use]
pub fn offset_centi_c(offset_c: f32) -> i16 {
    (offset_c * 100.0).round() as i16
}

/// Offset a raw centi-°C temperature. `saturating_add` is deliberate: an out-of-domain raw
/// reading cannot wrap around the integrator's input.
#[must_use]
pub fn calibrate_temperature_centi_c(raw_centi_c: i16, offset_c: f32) -> i16 {
    raw_centi_c.saturating_add(offset_centi_c(offset_c))
}

/// Scale a firmware flow reading [L/min] to the operator's pulse constant. A zero or invalid
/// constant never divides; it returns the raw reading unchanged.
#[must_use]
pub fn calibrate_flow_lpm(raw_lpm: f32, flow_k_ppl: u16) -> f32 {
    if !raw_lpm.is_finite() || flow_k_ppl == 0 {
        return raw_lpm;
    }
    raw_lpm * f32::from(FLOW_K_FACTORY_PPL) / f32::from(flow_k_ppl)
}

/// Inverse of [`calibrate_flow_lpm`].
#[must_use]
pub fn inverse_flow_lpm(calibrated_lpm: f32, flow_k_ppl: u16) -> f32 {
    if !calibrated_lpm.is_finite() || flow_k_ppl == 0 {
        return calibrated_lpm;
    }
    calibrated_lpm * f32::from(flow_k_ppl) / f32::from(FLOW_K_FACTORY_PPL)
}

fn check_range(issues: &mut Vec<FieldIssue>, field: &'static str, value: f32, min: f32, max: f32) {
    if !value.is_finite() {
        issues.push(FieldIssue {
            field,
            value,
            min,
            max,
            kind: IssueKind::NotFinite,
        });
    } else if value < min || value > max {
        issues.push(FieldIssue {
            field,
            value,
            min,
            max,
            kind: IssueKind::OutOfRange,
        });
    }
}

fn check_stepped(
    issues: &mut Vec<FieldIssue>,
    field: &'static str,
    value: f32,
    min: f32,
    max: f32,
    step: f32,
) {
    if !value.is_finite() {
        issues.push(FieldIssue {
            field,
            value,
            min,
            max,
            kind: IssueKind::NotFinite,
        });
        return;
    }
    if value < min || value > max {
        issues.push(FieldIssue {
            field,
            value,
            min,
            max,
            kind: IssueKind::OutOfRange,
        });
        return;
    }
    let units = value / step;
    if (units - units.round()).abs() > STEP_EPSILON {
        issues.push(FieldIssue {
            field,
            value,
            min: step,
            max: step,
            kind: IssueKind::OffStep,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue_for<'a>(errors: &'a ValidationErrors, field: &str) -> &'a FieldIssue {
        errors
            .0
            .iter()
            .find(|issue| issue.field == field)
            .unwrap_or_else(|| panic!("no issue for {field}: {errors}"))
    }

    #[test]
    fn factory_values_are_the_firmware_constants_and_the_identity_calibration() {
        let params = AutoParams::factory();
        assert_eq!(params.fan_kp, 5.0);
        assert_eq!(params.fan_ki_per_s, 0.5);
        assert_eq!(params.pump_kp, 10.0);
        assert_eq!(params.pump_ki_per_s, 1.0);
        assert_eq!(params.approach_target_c, 8.0);
        assert_eq!(params.delta_rad_target_c, 3.0);
        assert_eq!(params.fan_deadband_c, 0.3);
        assert_eq!(params.pump_deadband_c, 0.5);
        assert_eq!(params.pump_min_pct, 30.0);
        assert!(params.is_factory());
        assert_eq!(params.validate(), Ok(()));

        let sensors = SensorCalibration::identity();
        assert_eq!(sensors.t_in_offset_c, 0.0);
        assert_eq!(sensors.t_out_offset_c, 0.0);
        assert_eq!(sensors.t_amb_offset_c, 0.0);
        assert_eq!(sensors.flow_k_ppl, 450);
        assert!(sensors.is_identity());
        assert_eq!(sensors.validate(), Ok(()));

        let settings = AutoSettings::factory();
        assert!(settings.is_factory());
        assert_eq!(settings.validate(), Ok(()));
    }

    #[test]
    fn parameter_bounds_accept_the_edges_and_refuse_each_side_and_nan() {
        for (field, min, max) in [
            ("fan_kp", FAN_KP_MIN, FAN_KP_MAX),
            ("fan_ki_per_s", FAN_KI_MIN, FAN_KI_MAX),
            ("pump_kp", PUMP_KP_MIN, PUMP_KP_MAX),
            ("pump_ki_per_s", PUMP_KI_MIN, PUMP_KI_MAX),
            ("approach_target_c", APPROACH_TARGET_MIN_C, APPROACH_TARGET_MAX_C),
            ("delta_rad_target_c", DELTA_RAD_TARGET_MIN_C, DELTA_RAD_TARGET_MAX_C),
            ("fan_deadband_c", DEADBAND_MIN_C, DEADBAND_MAX_C),
            ("pump_deadband_c", DEADBAND_MIN_C, DEADBAND_MAX_C),
            ("pump_min_pct", PUMP_MIN_PCT_MIN, PUMP_MIN_PCT_MAX),
        ] {
            let mut at_min = AutoParams::factory();
            set_param(&mut at_min, field, min);
            assert_eq!(at_min.validate(), Ok(()), "{field} rejected its lower bound");
            let mut at_max = AutoParams::factory();
            set_param(&mut at_max, field, max);
            assert_eq!(at_max.validate(), Ok(()), "{field} rejected its upper bound");

            let mut below = AutoParams::factory();
            set_param(&mut below, field, min - 0.01);
            let errors = below.validate().expect_err("below-min must be refused");
            assert_eq!(issue_for(&errors, field).kind, IssueKind::OutOfRange, "{field}");

            let mut above = AutoParams::factory();
            set_param(&mut above, field, max + 0.01);
            let errors = above.validate().expect_err("above-max must be refused");
            assert_eq!(issue_for(&errors, field).kind, IssueKind::OutOfRange, "{field}");

            let mut nan = AutoParams::factory();
            set_param(&mut nan, field, f32::NAN);
            let errors = nan.validate().expect_err("NaN must be refused");
            assert_eq!(issue_for(&errors, field).kind, IssueKind::NotFinite, "{field}");
        }
    }

    #[test]
    fn every_parameter_issue_is_reported_together_not_stopped_at_the_first() {
        let params = AutoParams {
            fan_kp: 0.0,
            pump_ki_per_s: f32::INFINITY,
            pump_min_pct: 99.0,
            ..AutoParams::factory()
        };
        let errors = params.validate().expect_err("three bad fields");
        assert_eq!(errors.0.len(), 3, "not all issues were reported: {errors}");
        assert_eq!(issue_for(&errors, "fan_kp").kind, IssueKind::OutOfRange);
        assert_eq!(issue_for(&errors, "pump_ki_per_s").kind, IssueKind::NotFinite);
        assert_eq!(issue_for(&errors, "pump_min_pct").kind, IssueKind::OutOfRange);
        assert!(errors.to_string().contains("fan_kp"));
    }

    #[test]
    fn temperature_offsets_are_bounded_to_five_degrees_in_tenths() {
        for value in [-5.0, -0.3, 0.0, 0.1, 4.9, 5.0] {
            let sensors = SensorCalibration {
                t_in_offset_c: value,
                ..SensorCalibration::identity()
            };
            assert_eq!(sensors.validate(), Ok(()), "{value} must be accepted");
        }
        for (value, kind) in [
            (-5.1, IssueKind::OutOfRange),
            (5.1, IssueKind::OutOfRange),
            (0.15, IssueKind::OffStep),
            (f32::NAN, IssueKind::NotFinite),
            (f32::INFINITY, IssueKind::NotFinite),
        ] {
            for field in ["t_in_offset_c", "t_out_offset_c", "t_amb_offset_c"] {
                let mut sensors = SensorCalibration::identity();
                match field {
                    "t_in_offset_c" => sensors.t_in_offset_c = value,
                    "t_out_offset_c" => sensors.t_out_offset_c = value,
                    _ => sensors.t_amb_offset_c = value,
                }
                let errors = sensors.validate().expect_err("bad offset");
                assert_eq!(issue_for(&errors, field).kind, kind, "{field}={value}");
            }
        }
    }

    #[test]
    fn flow_constant_is_bounded_and_ten_pulses_per_litre_stepped() {
        for k in [100, 450, 2000] {
            let sensors = SensorCalibration {
                flow_k_ppl: k,
                ..SensorCalibration::identity()
            };
            assert_eq!(sensors.validate(), Ok(()));
        }
        for k in [99, 2001] {
            let sensors = SensorCalibration {
                flow_k_ppl: k,
                ..SensorCalibration::identity()
            };
            let errors = sensors.validate().expect_err("out of range");
            assert_eq!(issue_for(&errors, "flow_k_ppl").kind, IssueKind::OutOfRange);
        }
        for k in [451, 1001] {
            let sensors = SensorCalibration {
                flow_k_ppl: k,
                ..SensorCalibration::identity()
            };
            let errors = sensors.validate().expect_err("off step");
            assert_eq!(issue_for(&errors, "flow_k_ppl").kind, IssueKind::OffStep);
        }
    }

    #[test]
    fn temperature_apply_and_inverse_round_trip_in_both_domains() {
        let sensors = SensorCalibration {
            t_in_offset_c: 0.7,
            t_out_offset_c: -1.2,
            t_amb_offset_c: 2.5,
            ..SensorCalibration::identity()
        };
        assert!((sensors.calibrate_t_in_c(24.8) - 25.5).abs() < 1.0e-6);
        assert!((sensors.inverse_t_in_c(25.5) - 24.8).abs() < 1.0e-6);
        assert!((sensors.calibrate_t_out_c(31.2) - 30.0).abs() < 1.0e-6);
        assert!((sensors.inverse_t_out_c(30.0) - 31.2).abs() < 1.0e-6);
        assert!((sensors.calibrate_t_amb_c(23.1) - 25.6).abs() < 1.0e-6);
        assert!((sensors.inverse_t_amb_c(25.6) - 23.1).abs() < 1.0e-6);

        // The wire is 0.1 °C; 0.7 °C is 7 ticks, i.e. 70 centi-°C.
        assert_eq!(sensors.calibrate_t_in_centi_c(2_480), 2_550);
        assert_eq!(sensors.calibrate_t_out_centi_c(3_120), 3_000);
        assert_eq!(sensors.calibrate_t_amb_centi_c(2_310), 2_560);
        // Saturation, not wrap: i16::MAX plus a positive offset stays at i16::MAX.
        assert_eq!(sensors.calibrate_t_in_centi_c(i16::MAX), i16::MAX);
    }

    #[test]
    fn non_finite_temperature_readings_are_passed_through_not_zeroed() {
        let sensors = SensorCalibration {
            t_in_offset_c: 1.0,
            ..SensorCalibration::identity()
        };
        assert!(sensors.calibrate_t_in_c(f32::NAN).is_nan());
        assert_eq!(sensors.calibrate_t_in_c(f32::INFINITY), f32::INFINITY);
        assert!(sensors.inverse_t_in_c(f32::NEG_INFINITY).is_infinite());
    }

    #[test]
    fn flow_scaling_is_the_pulse_constant_ratio_and_inverts() {
        let identity = SensorCalibration::identity();
        assert!((identity.calibrate_flow_lpm(1.42) - 1.42).abs() < 1.0e-6);
        assert!((identity.inverse_flow_lpm(1.42) - 1.42).abs() < 1.0e-6);

        let sensor = SensorCalibration {
            flow_k_ppl: 500,
            ..SensorCalibration::identity()
        };
        let raw = 1.5_f32;
        let calibrated = sensor.calibrate_flow_lpm(raw);
        assert!((calibrated - raw * 450.0 / 500.0).abs() < 1.0e-6);
        assert!((sensor.inverse_flow_lpm(calibrated) - raw).abs() < 1.0e-6);
        assert!(sensor.calibrate_flow_lpm(f32::NAN).is_nan());
        assert_eq!(
            SensorCalibration {
                flow_k_ppl: 0,
                ..SensorCalibration::identity()
            }
            .calibrate_flow_lpm(raw),
            raw,
            "an invalid zero constant must not divide"
        );
    }

    fn set_param(params: &mut AutoParams, field: &str, value: f32) {
        match field {
            "fan_kp" => params.fan_kp = value,
            "fan_ki_per_s" => params.fan_ki_per_s = value,
            "pump_kp" => params.pump_kp = value,
            "pump_ki_per_s" => params.pump_ki_per_s = value,
            "approach_target_c" => params.approach_target_c = value,
            "delta_rad_target_c" => params.delta_rad_target_c = value,
            "fan_deadband_c" => params.fan_deadband_c = value,
            "pump_deadband_c" => params.pump_deadband_c = value,
            "pump_min_pct" => params.pump_min_pct = value,
            other => panic!("unknown parameter {other}"),
        }
    }
}
