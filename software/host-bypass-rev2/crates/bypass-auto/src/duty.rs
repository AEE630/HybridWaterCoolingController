//! Duty triples in the firmware's `x100` domain (0.01 % units).
//!
//! The RP2040 keeps actuator duties as `uint16_t` percent x100: `main.c:147-148` casts
//! the PI output with `(uint16_t)(out * 100.0f)`, and `hwcc_actuator.c:55-68` slews in
//! those units (`HWCC_DUTY_MAX` = 10000, `config.h:92`). The bypass wire, by contrast,
//! is whole percent (`ControlPacket` bytes 2..4). Keeping this crate in x100 preserves
//! the firmware's 0.1 % accumulator and leaves the one rounding step to the backend.
//!
//! Field order follows the firmware's call order (pump A, pump B, fan) rather than the
//! wire's (`pump_a, pump_b, fan`), so a byte write stays a straight field read.

/// One fan/pump A/pump B duty triple, each value in 0.01 % (`0..=10000` = 0..=100 %).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Duties {
    /// Pump A applied/commanded duty, 0.01 % units.
    pub pump_a_x100: u16,
    /// Pump B applied/commanded duty, 0.01 % units.
    pub pump_b_x100: u16,
    /// Fan applied/commanded duty, 0.01 % units.
    pub fan_x100: u16,
}

impl Duties {
    /// All channels at zero (the bypass board's all-stop level).
    pub const ZERO: Self = Self {
        pump_a_x100: 0,
        pump_b_x100: 0,
        fan_x100: 0,
    };

    /// Build a triple, clamping each channel to the physical `0..=10000` range.
    #[must_use]
    pub const fn new(pump_a_x100: u16, pump_b_x100: u16, fan_x100: u16) -> Self {
        Self {
            pump_a_x100: clamp_x100(pump_a_x100),
            pump_b_x100: clamp_x100(pump_b_x100),
            fan_x100: clamp_x100(fan_x100),
        }
    }

    /// Build a triple from the whole-percent values carried by the 24 B telemetry
    /// (`applied_*_duty`, bytes 20..22). Values above 100 are clamped like the board's.
    #[must_use]
    pub const fn from_percent(pump_a: u8, pump_b: u8, fan: u8) -> Self {
        Self::new(
            clamp_percent(pump_a),
            clamp_percent(pump_b),
            clamp_percent(fan),
        )
    }

    /// Same triple with every channel clamped to `0..=10000`; invalid telemetry cannot
    /// widen the actuator range.
    #[must_use]
    pub const fn clamped(self) -> Self {
        Self::new(self.pump_a_x100, self.pump_b_x100, self.fan_x100)
    }

    /// Pump A duty in percent (`0.0..=100.0`), matching the firmware's
    /// `duty_actual / 100.0f` conversion at `main.c:140-141`.
    #[must_use]
    pub fn pump_a_percent(self) -> f32 {
        self.pump_a_x100 as f32 / 100.0
    }

    /// Pump B duty in percent.
    #[must_use]
    pub fn pump_b_percent(self) -> f32 {
        self.pump_b_x100 as f32 / 100.0
    }

    /// Fan duty in percent.
    #[must_use]
    pub fn fan_percent(self) -> f32 {
        self.fan_x100 as f32 / 100.0
    }
}

/// `HWCC_DUTY_MAX` (`config.h:92`, `hwcc_actuator.h:9`).
pub const DUTY_MAX_X100: u16 = 10_000;

const fn clamp_x100(value: u16) -> u16 {
    if value > DUTY_MAX_X100 {
        DUTY_MAX_X100
    } else {
        value
    }
}

const fn clamp_percent(value: u8) -> u16 {
    let percent = if value > 100 { 100 } else { value };
    (percent as u16) * 100
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_conversion_and_clamping_match_the_firmware_range() {
        let d = Duties::from_percent(20, 30, 10);
        assert_eq!(d, Duties::new(2_000, 3_000, 1_000));
        assert_eq!(
            Duties::new(999, 10_001, 42).clamped(),
            Duties::new(999, 10_000, 42)
        );
        assert_eq!(
            Duties::from_percent(101, 255, 0),
            Duties::new(10_000, 10_000, 0)
        );
        assert!((d.pump_a_percent() - 20.0).abs() < f32::EPSILON);
        assert!((d.pump_b_percent() - 30.0).abs() < f32::EPSILON);
        assert!((d.fan_percent() - 10.0).abs() < f32::EPSILON);
    }
}
