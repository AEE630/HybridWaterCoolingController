//! Cheap property coverage: physical limits, finiteness, slew budget and determinism.
//! No external proptest dependency (the workspace is offline); a fixed-seed LCG is enough
//! to make every case reproducible.

use bypass_auto::constants::{
    FAN_SLEW_DOWN_X100_PER_S, FAN_SLEW_UP_X100_PER_S, PUMP_A_SLEW_UP_X100_PER_S,
    PUMP_B_SLEW_UP_X100_PER_S, PUMP_SLEW_DOWN_X100_PER_S,
};
use bypass_auto::{AutoController, AutoInputs, Duties, DUTY_MAX_X100};

struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    fn i16(&mut self) -> i16 {
        (self.next() % 16_001) as i16 - 8_000
    }

    fn u16(&mut self) -> u16 {
        (self.next() % 12_001) as u16
    }

    fn bool(&mut self) -> bool {
        self.next() & 1 == 0
    }

    fn dt(&mut self) -> f32 {
        match self.next() % 16 {
            0 => 0.0,
            1 => -0.05,
            2 => f32::NAN,
            3 => 1.0,
            4 => 0.02,
            n => 0.001 + (n as f32) * 0.03,
        }
    }
}

fn random_inputs(rng: &mut Lcg) -> AutoInputs {
    AutoInputs {
        t_in_centi_c: rng.i16(),
        t_out_centi_c: rng.i16(),
        t_amb_centi_c: rng.i16(),
        t_in_valid: rng.bool(),
        t_out_valid: rng.bool(),
        t_amb_valid: rng.bool(),
        applied: Duties {
            pump_a_x100: rng.u16(),
            pump_b_x100: rng.u16(),
            fan_x100: rng.u16(),
        },
    }
}

fn effective_dt_ms(dt_s: f32) -> u32 {
    let dt_s = if dt_s.is_finite() && dt_s > 0.0 {
        dt_s
    } else {
        0.0
    };
    (dt_s * 1000.0).round() as u32
}

fn max_delta(rate: u32, dt_ms: u32) -> i32 {
    (u64::from(rate) * u64::from(dt_ms) / 1000).min(i32::MAX as u64) as i32
}

#[test]
fn outputs_and_integrators_stay_finite_and_inside_the_duty_range() {
    let mut rng = Lcg::new(0x0055_AA55_1234_9876);
    let mut c = AutoController::new();
    for _ in 0..5_000 {
        let inputs = random_inputs(&mut rng);
        let dt = rng.dt();
        let out = c.step(inputs, dt);
        assert!(out.pump_a_x100 <= DUTY_MAX_X100);
        assert!(out.pump_b_x100 <= DUTY_MAX_X100);
        assert!(out.fan_x100 <= DUTY_MAX_X100);
        assert!(c.fan_integral().is_finite());
        assert!(c.pump_integral().is_finite());
    }
}

#[test]
fn each_tick_respects_the_largest_branch_rate_for_its_applied_readback() {
    let mut rng = Lcg::new(0xDEAD_BEEF_0BAD_F00D);
    let mut c = AutoController::new();
    for _ in 0..5_000 {
        let inputs = random_inputs(&mut rng);
        let dt = 0.001 + (rng.next() % 500) as f32 / 1000.0;
        let before = inputs.applied.clamped();
        let out = c.step(inputs, dt);
        let dt_ms = effective_dt_ms(dt);

        let fan = max_delta(FAN_SLEW_UP_X100_PER_S.max(FAN_SLEW_DOWN_X100_PER_S), dt_ms);
        let pump_a = max_delta(
            PUMP_A_SLEW_UP_X100_PER_S.max(PUMP_SLEW_DOWN_X100_PER_S),
            dt_ms,
        );
        let pump_b = max_delta(
            PUMP_B_SLEW_UP_X100_PER_S.max(PUMP_SLEW_DOWN_X100_PER_S),
            dt_ms,
        );

        assert!((i32::from(out.fan_x100) - i32::from(before.fan_x100)).abs() <= fan);
        assert!((i32::from(out.pump_a_x100) - i32::from(before.pump_a_x100)).abs() <= pump_a);
        assert!((i32::from(out.pump_b_x100) - i32::from(before.pump_b_x100)).abs() <= pump_b);
    }
}

#[test]
fn a_zero_or_invalid_dt_reproduces_the_applied_duties() {
    let mut rng = Lcg::new(0x0F0F_0F0F_1111_2222);
    for dt in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        let applied = Duties::new(1234, 2345, 3456);
        let mut c = AutoController::new();
        let inputs = random_inputs(&mut rng).with_applied(applied);
        let out = c.step(inputs, dt);
        assert_eq!(out, applied);
    }
}

#[test]
fn the_same_input_stream_is_deterministic_and_reset_replays_it() {
    let mut setup = Lcg::new(0xABCD_1234_5678_9F00);
    let mut script = Vec::new();
    for _ in 0..400 {
        script.push((random_inputs(&mut setup), rng_dt(&mut setup)));
    }

    let run = |script: &[(AutoInputs, f32)]| {
        let mut c = AutoController::new();
        script
            .iter()
            .map(|&(inputs, dt)| c.step(inputs, dt))
            .collect::<Vec<_>>()
    };

    let first = run(&script);
    let second = run(&script);
    assert_eq!(first, second);

    let mut c = AutoController::new();
    for &(inputs, dt) in script.iter().take(50) {
        let _ = c.step(inputs, dt);
    }
    c.reset();
    let replay = script
        .iter()
        .map(|&(inputs, dt)| c.step(inputs, dt))
        .collect::<Vec<_>>();
    assert_eq!(first, replay);
}

fn rng_dt(rng: &mut Lcg) -> f32 {
    match rng.next() % 10 {
        0 => 0.0,
        1 => 0.02,
        2 => 0.05,
        3 => 1.0,
        n => 0.001 + (n as f32) * 0.03,
    }
}
