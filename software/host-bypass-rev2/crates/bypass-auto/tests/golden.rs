//! Golden vectors for the firmware AUTO law.
//!
//! Each expected triple was produced by compiling the real
//! `Firmware.rp2040/src/hwcc_pi.c` and `hwcc_actuator.c` (gcc, `-O0 -ffp-contract=off`)
//! behind a harness that performs the same calls as `main.c:136-148`, `hwcc_pump.c:83-104`
//! and `hwcc_actuator_tick`, and printing `duty_actual` after each tick. The harness is not
//! committed; these are the frozen numbers. Units are x100 (0.01 %).
//!
//! Scenario letters refer to that harness (`A`..`N`), so a number can be re-derived from
//! the firmware without trusting this file's implementation.

use bypass_auto::{AutoController, AutoInputs, Duties};

fn input(t_in: i16, t_out: i16, t_amb: i16, applied: Duties) -> AutoInputs {
    AutoInputs::new(t_in, t_out, t_amb).with_applied(applied)
}

fn assert_duties(actual: Duties, expected: Duties) {
    assert_eq!(
        (actual.pump_a_x100, actual.pump_b_x100, actual.fan_x100),
        (
            expected.pump_a_x100,
            expected.pump_b_x100,
            expected.fan_x100
        ),
        "pump_a/pump_b/fan x100 mismatch"
    );
}

fn assert_close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1.0e-4,
        "expected {expected}, got {actual}"
    );
}

/// A. Firmware `test_control_safety.c:301-304` steady case, plus the cold-start
/// integrators (`hwcc_pi.c:60,72`). e_fan = 0.2 °C is inside the 0.3 °C dead band; the pump
/// error is zero, so its output is the 30 % floor.
#[test]
fn cold_start_matches_autoloop_init_and_firmware_deadband_case() {
    let mut c = AutoController::new();
    let out = c.step(input(3600, 3320, 2500, Duties::new(3000, 3000, 0)), 0.02);
    assert_duties(out, Duties::new(3000, 3000, 0));
    assert_close(c.fan_integral(), 0.0);
    assert_close(c.pump_integral(), 30.0);
    assert!(!c.fan_saturated());
    assert!(!c.pump_saturated());
}

/// B. Strict `<` dead band at 0.3 °C: 30.01 - 21.71 - 8.0 = 0.3000011f is not zeroed,
/// 30.00 - 21.71 - 8.0 = 0.2900009f is. Fan target 1.5 % then slews 2 %/20 ms from 0.
#[test]
fn fan_deadband_is_strict_less_than() {
    let mut above = AutoController::new();
    let out = above.step(input(3301, 3001, 2171, Duties::new(3000, 3000, 0)), 0.02);
    assert_duties(out, Duties::new(3000, 3000, 150));

    let mut below = AutoController::new();
    let out = below.step(input(3300, 3000, 2171, Duties::new(3000, 3000, 0)), 0.02);
    assert_duties(out, Duties::new(3000, 3000, 0));
}

/// C. Pump dead band boundary 0.5 °C: delta 3.50 -> e = 0.5 acts (target 35 %, applied
/// 30.8 % after 0.8 %/20 ms), delta 3.49 -> e = 0.49 is zeroed.
#[test]
fn pump_deadband_is_strict_less_than() {
    let mut above = AutoController::new();
    let out = above.step(input(350, 0, 0, Duties::new(3000, 3000, 0)), 0.02);
    assert_duties(out, Duties::new(3080, 3040, 0));

    let mut below = AutoController::new();
    let out = below.step(input(349, 0, 0, Duties::new(3000, 3000, 0)), 0.02);
    assert_duties(out, Duties::new(3000, 3000, 0));
}

/// D. Warm-up from 0/30/30 with t_in 40, t_out 35, amb 25: fan PI 10 %, pump PI 50 %.
/// The slew stages are the binding limit; the fan integrator only starts moving after the
/// fan has caught up with its own proportional term (|actual - u_raw| <= 1 %).
#[test]
fn warm_up_uses_branch_slew_then_starts_integration() {
    let mut c = AutoController::new();
    let mut inputs = input(4000, 3500, 2500, Duties::new(3000, 3000, 0));
    let expected = [
        Duties::new(3080, 3040, 200),
        Duties::new(3160, 3080, 400),
        Duties::new(3240, 3120, 600),
        Duties::new(3320, 3160, 800),
        Duties::new(3400, 3200, 1000),
    ];
    for want in expected {
        let out = c.step(inputs, 0.02);
        assert_duties(out, want);
        inputs.applied = out;
    }
    assert_close(c.fan_integral(), 0.0);
    assert_close(c.pump_integral(), 30.0);

    // 20 more ticks: fan 10.4 %, pump A 50.0 %, pump B 40.0 %; the fan integral is 0.4.
    let mut out = Duties::ZERO;
    for _ in 0..20 {
        out = c.step(inputs, 0.02);
        inputs.applied = out;
    }
    assert_duties(out, Duties::new(5000, 4000, 1040));
    assert_close(c.fan_integral(), 0.4);
    assert_close(c.pump_integral(), 30.04);
}

/// E. `blocked_by_slew` (`hwcc_pi.c:23`): fan error 2 °C wants 10 %, but from 0 % the
/// integrator is frozen at 0 for all five 2 %/20 ms steps; the sixth tick, now within
/// 1 %, integrates 0.02 % and moves the target to 10.02 %.
#[test]
fn slew_block_freezes_fan_integral_until_actuator_catches_up() {
    let mut c = AutoController::new();
    let mut inputs = input(3800, 3500, 2500, Duties::new(3000, 3000, 0));
    for i in 1..=5 {
        let out = c.step(inputs, 0.02);
        assert_eq!(out.fan_x100, i * 200);
        assert_duties(out, Duties::new(3000, 3000, i * 200));
        assert_close(c.fan_integral(), 0.0);
        inputs.applied = out;
    }
    let out = c.step(inputs, 0.02);
    assert_eq!(out.fan_x100, 1002);
    assert_close(c.fan_integral(), 0.02);
}

/// F. Firmware quirk, deliberately kept: the integrator clamp is
/// `out_min - u_p .. out_max - u_p` (`hwcc_pi.c:32-39`). A large negative proportional term
/// pushes both integrators to +130 %, and when the error returns to zero the clamp pulls
/// them to 100 %, so the output jumps to full speed although e = 0. Improving this would
/// diverge from the board.
#[test]
fn negative_saturation_bumps_integrators_then_releases_full_scale() {
    let mut c = AutoController::new();
    let out = c.step(input(0, 700, 2500, Duties::new(3000, 3000, 0)), 0.02);
    assert_duties(out, Duties::new(3000, 3000, 0));
    assert_close(c.fan_integral(), 130.0);
    assert_close(c.pump_integral(), 130.0);
    assert!(c.fan_saturated());
    assert!(c.pump_saturated());

    let out = c.step(input(3700, 3400, 2500, out), 0.02);
    assert_duties(out, Duties::new(3080, 3040, 200));
    assert_close(c.fan_integral(), 95.0);
    assert_close(c.pump_integral(), 100.0);
}

/// G. Positive saturation with a matching actuator: fan holds 100 % and the integrator
/// stays at 90 % (clamped by `out_max - u_p`), then a reversed error releases to 80 %
/// immediately (saturation does not block unwinding). Fan slew is 3 %/20 ms.
#[test]
fn high_saturation_holds_then_reverses_without_windup() {
    let applied = Duties::new(3000, 3000, 9000);
    let mut c = AutoController::new();
    c.preload(applied);
    let mut inputs = input(3800, 3500, 2500, applied);
    for (i, want_fan) in [9200, 9400, 9600].into_iter().enumerate() {
        let out = c.step(inputs, 0.02);
        assert_duties(out, Duties::new(3000, 3000, want_fan));
        assert_close(c.fan_integral(), 90.0);
        assert!(c.fan_saturated(), "tick {i}");
        inputs.applied = out;
    }

    let out = c.step(input(3700, 3400, 2800, inputs.applied), 0.02);
    assert_duties(out, Duties::new(3000, 3000, 9300));
    assert_close(c.fan_integral(), 90.0);
    assert!(!c.fan_saturated());
}

/// H. Hot guard (`main.c:142`, `hwcc_pi.c:106-116`) at 55.00 °C: e_fan = -3 and
/// e_pump = -2.5 are both forced to zero, so a preloaded 20/40/40 stays put. At 54.99 °C
/// the same inputs decelerate to 17/38.8/38.8.
#[test]
fn hot_guard_holds_both_loops_at_fifty_five_degrees() {
    let applied = Duties::new(4000, 4000, 2000);
    let mut hot = AutoController::new();
    hot.preload(applied);
    let out = hot.step(input(5550, 5500, 5000, applied), 0.02);
    assert_duties(out, applied);

    let mut not_hot = AutoController::new();
    not_hot.preload(applied);
    let out = not_hot.step(input(5499, 5499, 5000, applied), 0.02);
    assert_duties(out, Duties::new(3880, 3880, 1700));
}

/// H2. The pump hot guard is `delta_rad < 1.0`, strict. At exactly 1.0 °C the pump may
/// decelerate (40 -> 38.8 %); at 0.99 °C it may not (40 -> 40 %).
#[test]
fn pump_hot_guard_is_strict_below_one_degree() {
    let applied = Duties::new(4000, 4000, 2000);

    let mut at_one = AutoController::new();
    at_one.preload(applied);
    let out = at_one.step(input(5600, 5500, 5500, applied), 0.02);
    assert_duties(out, Duties::new(3880, 3880, 2000));

    let mut below_one = AutoController::new();
    below_one.preload(applied);
    let out = below_one.step(input(5599, 5500, 5500, applied), 0.02);
    assert_duties(out, applied);
}

/// I. Sensor-invalid force-full (`main.c:112,167-170`): the PI runs first on the raw
/// -77.4 °C input (pump integrator moves to 1134 % through the dynamic clamp), then the
/// target is overridden to 100 %. Applied duties still obey the slew rates.
#[test]
fn invalid_temperature_forces_full_scale_after_the_pi_runs() {
    let mut c = AutoController::new();
    let inputs =
        input(-7740, 3000, 2500, Duties::new(2000, 2000, 1000)).with_validity(false, true, true);
    let out = c.step(inputs, 0.05);
    assert_duties(out, Duties::new(2200, 2100, 1500));
    assert_close(c.fan_integral(), 15.0);
    assert_close(c.pump_integral(), 1134.0);
}

/// I2. Any one invalid flag forces the same target; from a zero applied state the 50 ms
/// slew gives 2 / 0.8 / 0.4 % for fan / pump A / pump B.
#[test]
fn each_invalid_sensor_flag_forces_full_scale() {
    for (valid_in, valid_out, valid_amb) in [
        (false, true, true),
        (true, false, true),
        (true, true, false),
    ] {
        let mut c = AutoController::new();
        let inputs =
            input(3000, 3000, 2500, Duties::ZERO).with_validity(valid_in, valid_out, valid_amb);
        let out = c.step(inputs, 0.02);
        assert_duties(out, Duties::new(80, 40, 200));
    }

    // All valid: fan e = -3 -> 0 %, pump target 30 %.
    let mut c = AutoController::new();
    let out = c.step(input(3000, 3000, 2500, Duties::ZERO), 0.02);
    assert_duties(out, Duties::new(80, 40, 0));
}

/// J. Per-branch up-slew from zero, forced by the 100 % target: at 20 ms fan 2 %,
/// pump A 0.8 %, pump B 0.4 %; at 50 ms 5 / 2 / 1 %.
#[test]
fn up_slew_rates_are_per_branch() {
    let mut c20 = AutoController::new();
    let inputs = input(3000, 3000, 2500, Duties::ZERO).with_validity(false, true, true);
    assert_duties(c20.step(inputs, 0.02), Duties::new(80, 40, 200));

    let mut c50 = AutoController::new();
    assert_duties(c50.step(inputs, 0.05), Duties::new(200, 100, 500));
}

/// K. Per-branch down-slew from 100 %: fan 150 %/s, pumps 60 %/s. At 20 ms that is
/// 3 / 1.2 / 1.2 %; at 50 ms 7.5 / 3 / 3 %.
#[test]
fn down_slew_rates_are_per_branch() {
    let applied = Duties::new(10_000, 10_000, 10_000);
    let inputs = input(3000, 3000, 3000, applied);

    let mut c20 = AutoController::new();
    assert_duties(c20.step(inputs, 0.02), Duties::new(9880, 9880, 9700));

    let mut c50 = AutoController::new();
    assert_duties(c50.step(inputs, 0.05), Duties::new(9700, 9700, 9250));
}

/// L. Long dt is integrated in seconds and slewed against the same integer ms budget.
/// A 1 s tick from 0 with a 100 % target reaches 40 / 20 / 100 % (pump A/B caps).
#[test]
fn long_dt_respects_the_rate_caps() {
    let mut c = AutoController::new();
    let inputs = input(3000, 3000, 2500, Duties::ZERO).with_validity(false, true, true);
    assert_duties(c.step(inputs, 1.0), Duties::new(4000, 2000, 10_000));
}

/// L2. Long-dt integral: two 1 s ticks from fan 10 %, e = 0.300001 °C. The first catches
/// the actuator up (no integration because the 1.5 % gap is still > 1 %), the second adds
/// `Ki*e*1 s` = 0.150001 %.
#[test]
fn long_dt_integrates_by_seconds_not_ticks() {
    let applied = Duties::new(3000, 3000, 1000);
    let mut c = AutoController::new();
    c.preload(applied);
    let mut inputs = input(3301, 3001, 2171, applied);

    let out = c.step(inputs, 1.0);
    assert_duties(out, Duties::new(3000, 3000, 1150));
    assert_close(c.fan_integral(), 10.0);
    inputs.applied = out;

    let out = c.step(inputs, 1.0);
    assert_duties(out, Duties::new(3000, 3000, 1165));
    assert_close(c.fan_integral(), 10.150_001);
}

/// M/N. `hwcc_pi_preload` (`duty - Kp*e`) and `hwcc_pi_reset_follow_output`
/// (`duty`, clamped) are different firmware helpers; both are exposed.
#[test]
fn preload_helpers_match_the_two_firmware_functions() {
    let applied = Duties::new(2000, 0, 11_000);
    let mut follow = AutoController::new();
    follow.preload(applied);
    assert_close(follow.fan_integral(), 100.0);
    assert_close(follow.pump_integral(), 30.0);

    let mut with_error = AutoController::new();
    with_error.preload_with_error(Duties::new(3000, 0, 5500), 2.0, -3.0);
    assert_close(with_error.fan_integral(), 45.0);
    assert_close(with_error.pump_integral(), 60.0);
}

/// Reset restores the cold start exactly, including after the quirk in case F.
#[test]
fn reset_restores_cold_start() {
    let mut c = AutoController::new();
    let _ = c.step(input(0, 700, 2500, Duties::new(3000, 3000, 0)), 0.02);
    assert_close(c.fan_integral(), 130.0);
    c.reset();
    assert_close(c.fan_integral(), 0.0);
    assert_close(c.pump_integral(), 30.0);
    let out = c.step(input(3600, 3320, 2500, Duties::new(3000, 3000, 0)), 0.02);
    assert_duties(out, Duties::new(3000, 3000, 0));
}
