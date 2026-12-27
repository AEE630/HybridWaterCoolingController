//! Host automatic control for the RP2040 USB CDC control profiles.

#[derive(Clone, Copy)]
pub enum Profile {
    One,
    Two,
}

#[derive(Clone, Copy)]
pub struct Inputs {
    pub flow: Option<(u32, u32)>,
    pub flow_target: u32,
    pub fan: Option<FanSample>,
    pub applied: [u8; 3],
    pub cooling_override: bool,
    pub now_ms: u32,
}

#[derive(Clone, Copy)]
pub struct FanSample {
    pub water_centi_c: i16,
    pub ambient_centi_c: i16,
    pub water_seq: u32,
    pub ambient_seq: u32,
    pub ambient_source: u8,
}

#[derive(Default)]
pub struct Controller {
    pump: Loop,
    fan: Loop,
    ambient_source: Option<u8>,
}

#[derive(Clone, Copy)]
pub struct Policy {
    pub gains: [f32; 4],
    pub fan_target_centi_c: f32,
    pub minimum: [f32; 2],
    pub maximum: [f32; 2],
    pub feed: [f32; 2],
    pub rate_limits: u8,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            gains: [0.02, 0.004, 0.025, 0.005],
            fan_target_centi_c: 700.0,
            minimum: [0.0; 2],
            maximum: [100.0; 2],
            feed: [0.0; 2],
            rate_limits: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct LoopPolicy {
    kp: f32,
    ki: f32,
    min: f32,
    max: f32,
    feed: f32,
    rate_limits: u8,
}

impl Policy {
    fn for_loop(self, index: usize) -> LoopPolicy {
        LoopPolicy {
            kp: self.gains[2 * index],
            ki: self.gains[2 * index + 1],
            min: self.minimum[index],
            max: self.maximum[index],
            feed: self.feed[index],
            rate_limits: (self.rate_limits >> (2 * index)) & 3,
        }
    }
}

#[derive(Default)]
struct Loop {
    key: Option<(u32, u32)>,
    last_ms: u32,
    integral: f32,
    feedback_duty: f32,
    seen: u8,
}

impl Controller {
    pub fn feedback(&self) -> [Option<f32>; 2] {
        [&self.pump, &self.fan].map(|state| (state.seen >= 2).then_some(state.feedback_duty))
    }

    pub fn step(&mut self, input: Inputs, profile: Profile) -> [u8; 3] {
        self.step_with_policy(input, profile, Policy::default())
    }

    pub fn step_with_policy(&mut self, input: Inputs, profile: Profile, policy: Policy) -> [u8; 3] {
        let pump_applied = input.applied[0].max(input.applied[1]);
        if input.cooling_override {
            *self = Self::default();
            return [pump_applied, pump_applied, input.applied[2]];
        }
        let pump = input.flow.map(|(value, seq)| {
            (
                (seq, 0),
                (i64::from(input.flow_target) - i64::from(value)) as f32,
            )
        });
        let source = input.fan.map(|sample| sample.ambient_source);
        if source != self.ambient_source {
            self.fan = Loop::default();
            self.ambient_source = source;
        }
        let fan = input.fan.map(|sample| {
            (
                (sample.water_seq, sample.ambient_seq),
                f32::from(sample.water_centi_c) - f32::from(sample.ambient_centi_c) - policy.fan_target_centi_c,
            )
        });
        let pump = self
            .pump
            .step(pump, pump_applied, input.now_ms, policy.for_loop(0), profile);
        let fan = self
            .fan
            .step(fan, input.applied[2], input.now_ms, policy.for_loop(1), profile);
        [pump, pump, fan]
    }
}

impl Loop {
    fn step(
        &mut self,
        sample: Option<((u32, u32), f32)>,
        applied: u8,
        now_ms: u32,
        policy: LoopPolicy,
        profile: Profile,
    ) -> u8 {
        let Some((key, error)) = sample else {
            self.seen = 0;
            return applied;
        };
        if self.key == Some(key) {
            return if self.seen < 2 { applied } else { self.duty(policy) };
        }
        self.key = Some(key);
        let p = policy.kp * error;
        if self.seen < 2 {
            self.seen += 1;
            if self.seen == 2 {
                self.last_ms = now_ms;
                self.feedback_duty = f32::from(applied) - policy.feed;
                self.integral = self.feedback_duty - p;
            }
            return applied;
        }
        let dt_s = now_ms.wrapping_sub(self.last_ms).min(2000) as f32 / 1000.0;
        self.last_ms = now_ms;
        let mut increment = policy.ki * error * dt_s;
        if (increment > 0.0 && policy.rate_limits & 1 != 0) || (increment < 0.0 && policy.rate_limits & 2 != 0) {
            increment = 0.0;
        }
        match profile {
            Profile::One => {
                let proposed = self.integral + increment;
                let proposal = p + proposed + policy.feed;
                if !((proposal > policy.max && error > 0.0) || (proposal < policy.min && error < 0.0)) {
                    self.integral = proposed;
                }
            }
            Profile::Two => {
                let before_integration = p + self.integral + policy.feed;
                let lower_increment = (policy.min - before_integration).min(0.0);
                let upper_increment = (policy.max - before_integration).max(0.0);
                self.integral += increment.clamp(lower_increment, upper_increment);
            }
        }
        self.feedback_duty = p + self.integral;
        self.duty(policy)
    }

    fn duty(&self, policy: LoopPolicy) -> u8 {
        ((self.feedback_duty + policy.feed).clamp(policy.min, policy.max) + 0.5) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_profile_vectors_cover_capped_integration_saturation_and_reentry() {
        check_shared_vectors(
            Profile::One,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../../tests/fixtures/control-profile-1.csv"
            )),
        );
    }

    #[test]
    fn profile_two_reaches_both_limits_and_leaves_saturation_when_error_reverses() {
        check_shared_vectors(
            Profile::Two,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../../tests/fixtures/control-profile-2.csv"
            )),
        );
    }

    fn check_shared_vectors(profile: Profile, vectors: &str) {
        let mut auto = Controller::default();
        for row in vectors.lines().filter(|line| !line.starts_with('#')) {
            let mut columns = row.split(',').map(|value| value.parse::<u32>().unwrap());
            let now_ms = columns.next().unwrap();
            let seq = columns.next().unwrap();
            let flow = columns.next().unwrap();
            let applied = u8::try_from(columns.next().unwrap()).unwrap();
            let expected = u8::try_from(columns.next().unwrap()).unwrap();
            assert_eq!(columns.next(), None);
            let output = auto.step(
                Inputs {
                    flow: (flow != 0).then_some((flow, seq)),
                    flow_target: 5000,
                    fan: None,
                    applied: [applied, applied.saturating_sub(5), 20],
                    cooling_override: false,
                    now_ms,
                },
                profile,
            );
            assert_eq!(output, [expected, expected, 20], "{row}");
        }
    }

    #[test]
    fn each_loop_holds_on_duplicate_feedback_and_restarts_from_actual_duty() {
        let mut auto = Controller::default();
        let mut input = Inputs {
            flow: Some((1000, 1)),
            flow_target: 1500,
            fan: Some(FanSample {
                water_centi_c: 3000,
                ambient_centi_c: 2000,
                water_seq: 1,
                ambient_seq: 1,
                ambient_source: 1,
            }),
            applied: [24, 24, 32],
            cooling_override: false,
            now_ms: 0,
        };
        assert_eq!(auto.step(input, Profile::Two), [24, 24, 32]);
        input.flow = Some((1000, 2));
        input.now_ms = 500;
        assert_eq!(auto.step(input, Profile::Two), [24, 24, 32]);
        input.flow = Some((1000, 3));
        input.now_ms = 1000;
        assert_eq!(auto.step(input, Profile::Two), [25, 25, 32]);
        input.now_ms = 1500;
        assert_eq!(auto.step(input, Profile::Two), [25, 25, 32]);
        input.flow = None;
        input.applied = [37, 37, 40];
        assert_eq!(auto.step(input, Profile::Two), [37, 37, 40]);
        input.flow = Some((900, 4));
        input.fan.as_mut().unwrap().ambient_source = 2;
        assert_eq!(auto.step(input, Profile::Two), [37, 37, 40]);
        input.cooling_override = true;
        input.applied = [95, 95, 85];
        assert_eq!(auto.step(input, Profile::Two), [95, 95, 85]);
    }
}
