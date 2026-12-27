//! Finite experiment scoring shared by live trials and offline replay.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Measurement {
    pub monotonic_ms: u64,
    pub telemetry_seq: u32,
    pub phase: String,
    pub power_w: f64,
    pub water_c: f64,
    pub ambient_c: f64,
    pub source_c: f64,
    pub source_temperatures_c: [Option<f64>; 2],
    pub source_powers_w: [Option<f64>; 2],
    pub flow_ml_min: f64,
    pub target_flow_ml_min: f64,
    pub flow_seq: u32,
    pub delta_c: f64,
    pub target_delta_c: f64,
    pub temperature_seq: [u32; 2],
    pub fan_rpm: f64,
    pub duty: [u8; 3],
    pub raw: serde_json::Value,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ScenarioScore {
    pub water_peak_c: f64,
    pub source_rise_peak_c: f64,
    pub source_rise_peaks_c: [Option<f64>; 2],
    pub flow_error_ml: f64,
    pub delta_error_c_s: f64,
    pub seconds: f64,
    pub fan_rpm_mean: f64,
    pub duty_variation: f64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Score {
    pub scenarios: BTreeMap<String, ScenarioScore>,
    pub worst_tracking: f64,
    pub fan_rpm_mean: f64,
    pub duty_variation: f64,
    pub tracking_spread: f64,
    pub fan_spread: f64,
    pub duty_spread: f64,
}

/// Every stage needs two samples. Integrals use sample intervals and independent sensor
/// sequence numbers so repeated publication of one physical sample never multiplies it.
pub fn score(samples: &[Measurement], phases: &[String]) -> Result<Score, String> {
    let first = samples.first().ok_or("no_measurements")?;
    let mut result = Score::default();
    for phase in phases {
        let points: Vec<_> = samples.iter().filter(|m| &m.phase == phase).collect();
        if points.len() < 2 {
            return Err(format!("phase_samples_missing:{phase}"));
        }
        let mut item = ScenarioScore {
            water_peak_c: f64::NEG_INFINITY,
            source_rise_peak_c: f64::NEG_INFINITY,
            ..ScenarioScore::default()
        };
        for point in &points {
            item.water_peak_c = item.water_peak_c.max(point.water_c);
            item.source_rise_peak_c = item.source_rise_peak_c.max(point.source_c - first.source_c);
            for index in 0..2 {
                if let (Some(value), Some(initial)) = (
                    point.source_temperatures_c[index],
                    first.source_temperatures_c[index],
                ) {
                    item.source_rise_peaks_c[index] = Some(
                        item.source_rise_peaks_c[index]
                            .unwrap_or(f64::NEG_INFINITY)
                            .max(value - initial),
                    );
                }
            }
        }
        let mut last_flow = points[0];
        let mut last_temperature = points[0];
        let mut rpm_seconds = 0.0;
        for pair in points.windows(2) {
            let previous = pair[0];
            let current = pair[1];
            let dt = (current.monotonic_ms.saturating_sub(previous.monotonic_ms)) as f64 / 1000.0;
            if dt > 2.5 || dt <= 0.0 {
                return Err("measurement_gap".into());
            }
            item.seconds += dt;
            rpm_seconds += (previous.fan_rpm + current.fan_rpm) * 0.5 * dt;
            item.duty_variation += previous
                .duty
                .into_iter()
                .zip(current.duty)
                .map(|(a, b)| (f64::from(a) - f64::from(b)).abs())
                .sum::<f64>();
            if current.flow_seq != last_flow.flow_seq {
                let elapsed =
                    (current.monotonic_ms.saturating_sub(last_flow.monotonic_ms)) as f64 / 1000.0;
                item.flow_error_ml += ((last_flow.flow_ml_min - last_flow.target_flow_ml_min)
                    .abs()
                    + (current.flow_ml_min - current.target_flow_ml_min).abs())
                    * 0.5
                    * elapsed
                    / 60.0; // ml/min integrated over seconds
                last_flow = current;
            }
            if current.temperature_seq != last_temperature.temperature_seq {
                let elapsed = (current
                    .monotonic_ms
                    .saturating_sub(last_temperature.monotonic_ms))
                    as f64
                    / 1000.0;
                item.delta_error_c_s +=
                    ((last_temperature.delta_c - last_temperature.target_delta_c).abs()
                        + (current.delta_c - current.target_delta_c).abs())
                        * 0.5
                        * elapsed;
                last_temperature = current;
            }
        }
        item.fan_rpm_mean = rpm_seconds / item.seconds.max(f64::EPSILON);
        result.scenarios.insert(phase.clone(), item);
    }
    Ok(result)
}

/// Thermal measurements gate eligibility against the paired baseline. Once eligible, extra
/// cooling never bypasses the registered tracking, fan speed, and output movement ordering.
pub fn compare_to_baseline(candidate: &mut Score, baseline: &Score) -> Result<bool, String> {
    candidate.worst_tracking = 0.0;
    candidate.duty_variation = 0.0;
    let mut rpm_seconds = 0.0;
    let mut seconds = 0.0;
    let mut eligible = true;
    for (phase, value) in &candidate.scenarios {
        let base = baseline
            .scenarios
            .get(phase)
            .ok_or("baseline_phase_missing")?;
        if (value.seconds - base.seconds).abs() > 2.5 {
            return Err("different_comparison_window".into());
        }
        eligible &= value.water_peak_c <= base.water_peak_c + 0.01
            && value
                .source_rise_peaks_c
                .into_iter()
                .zip(base.source_rise_peaks_c)
                .all(|(value, base)| match (value, base) {
                    (Some(value), Some(base)) => value <= base + 0.01,
                    (None, None) => true,
                    _ => false,
                });
        let flow_scale = if base.flow_error_ml > 0.0 {
            base.flow_error_ml
        } else {
            base.seconds / 60.0
        };
        let delta_scale = if base.delta_error_c_s > 0.0 {
            base.delta_error_c_s
        } else {
            0.01 * base.seconds
        };
        candidate.worst_tracking = candidate
            .worst_tracking
            .max(value.flow_error_ml / flow_scale.max(f64::EPSILON))
            .max(value.delta_error_c_s / delta_scale.max(f64::EPSILON));
        candidate.duty_variation += value.duty_variation;
        rpm_seconds += value.fan_rpm_mean * value.seconds;
        seconds += value.seconds;
    }
    candidate.fan_rpm_mean = rpm_seconds / seconds.max(f64::EPSILON);
    Ok(eligible)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThermalDecision {
    Eligible,
    Rejected,
    Retest,
}

/// Paired repetitions expose observed thermal and ranking fluctuation. A positive thermal
/// difference whose interval crosses the sensor resolution remains pending for another pair.
pub fn repeated_comparison(
    candidates: &[Score],
    baselines: &[Score],
) -> Result<(Score, ThermalDecision), String> {
    if candidates.len() < 2 || candidates.len() != baselines.len() {
        return Err("paired_repetitions_required".into());
    }
    let mut compared = candidates.to_vec();
    for (candidate, baseline) in compared.iter_mut().zip(baselines) {
        compare_to_baseline(candidate, baseline)?;
    }
    let mut combined = compared[0].clone();
    let mean = |values: Vec<f64>| values.iter().sum::<f64>() / values.len() as f64;
    let range = |values: Vec<f64>| {
        values.iter().copied().fold(f64::NEG_INFINITY, f64::max)
            - values.iter().copied().fold(f64::INFINITY, f64::min)
    };
    combined.worst_tracking = mean(compared.iter().map(|score| score.worst_tracking).collect());
    combined.fan_rpm_mean = mean(compared.iter().map(|score| score.fan_rpm_mean).collect());
    combined.duty_variation = mean(compared.iter().map(|score| score.duty_variation).collect());
    combined.tracking_spread = range(compared.iter().map(|score| score.worst_tracking).collect());
    combined.fan_spread = range(compared.iter().map(|score| score.fan_rpm_mean).collect());
    combined.duty_spread = range(compared.iter().map(|score| score.duty_variation).collect());
    let mut decision = ThermalDecision::Eligible;
    for phase in candidates[0].scenarios.keys() {
        for metric in 0..3 {
            let mut differences = Vec::new();
            for (candidate, baseline) in candidates.iter().zip(baselines) {
                let candidate = candidate
                    .scenarios
                    .get(phase)
                    .ok_or("candidate_phase_missing")?;
                let baseline = baseline
                    .scenarios
                    .get(phase)
                    .ok_or("baseline_phase_missing")?;
                let pair = if metric == 0 {
                    Some((candidate.water_peak_c, baseline.water_peak_c))
                } else {
                    candidate.source_rise_peaks_c[metric - 1]
                        .zip(baseline.source_rise_peaks_c[metric - 1])
                };
                if let Some((candidate, baseline)) = pair {
                    differences.push(candidate - baseline);
                }
            }
            if differences.is_empty() {
                continue;
            }
            let average = mean(differences.clone());
            let uncertainty = range(differences);
            if average - uncertainty > 0.01 {
                return Ok((combined, ThermalDecision::Rejected));
            }
            if average + uncertainty > 0.01 {
                decision = ThermalDecision::Retest;
            }
        }
    }
    Ok((combined, decision))
}

/// A strict lexicographic order is transitive. Spread is an uncertainty report, while exact
/// equal means remain tied and are kept together by the caller.
pub fn ranking(left: &Score, right: &Score) -> Ordering {
    left.worst_tracking
        .total_cmp(&right.worst_tracking)
        .then_with(|| left.fan_rpm_mean.total_cmp(&right.fan_rpm_mean))
        .then_with(|| left.duty_variation.total_cmp(&right.duty_variation))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    pub(crate) fn measured(ms: u64, flow: f64, duty: [u8; 3]) -> Measurement {
        Measurement {
            monotonic_ms: ms,
            telemetry_seq: ms as u32 + 1,
            phase: "load".into(),
            power_w: 90.0,
            water_c: 30.0,
            ambient_c: 20.0,
            source_c: 50.0,
            source_temperatures_c: [Some(50.0), None],
            source_powers_w: [Some(90.0), None],
            flow_ml_min: flow,
            target_flow_ml_min: 100.0,
            flow_seq: ms as u32 + 1,
            delta_c: 4.0,
            target_delta_c: 4.0,
            temperature_seq: [ms as u32 + 1; 2],
            fan_rpm: 900.0,
            duty,
            raw: serde_json::Value::Null,
        }
    }
    #[test]
    fn movement_is_componentwise_and_fan_speed_excludes_pumps() {
        let s = score(
            &[
                measured(0, 100.0, [10, 20, 30]),
                measured(1000, 100.0, [20, 10, 30]),
            ],
            &["load".into()],
        )
        .unwrap();
        assert_eq!(s.scenarios["load"].duty_variation, 20.0);
        assert_eq!(s.scenarios["load"].fan_rpm_mean, 900.0);
    }
    #[test]
    fn same_sensor_sequence_is_counted_once() {
        let mut middle = measured(1000, 0.0, [0; 3]);
        middle.flow_seq = 1;
        let mut end = measured(2000, 100.0, [0; 3]);
        end.flow_seq = 2;
        let s = score(&[measured(0, 100.0, [0; 3]), middle, end], &["load".into()]).unwrap();
        assert_eq!(s.scenarios["load"].flow_error_ml, 0.0);
    }
    #[test]
    fn flow_integral_is_milliliters_and_the_raw_pair_reports_its_totals() {
        let mut trial = score(
            &[measured(0, 160.0, [10; 3]), measured(1000, 160.0, [15; 3])],
            &["load".into()],
        )
        .unwrap();
        assert_eq!(trial.scenarios["load"].flow_error_ml, 1.0);
        let base = trial.clone();
        compare_to_baseline(&mut trial, &base).unwrap();
        assert_eq!(trial.worst_tracking, 1.0);
        assert_eq!(trial.fan_rpm_mean, 900.0);
        assert_eq!(trial.duty_variation, 15.0);
    }
    #[test]
    fn zero_baseline_uses_one_resolution_unit_over_same_window() {
        let base = score(
            &[measured(0, 100.0, [0; 3]), measured(1000, 100.0, [0; 3])],
            &["load".into()],
        )
        .unwrap();
        let mut candidate = score(
            &[measured(0, 99.0, [0; 3]), measured(1000, 99.0, [0; 3])],
            &["load".into()],
        )
        .unwrap();
        assert!(compare_to_baseline(&mut candidate, &base).unwrap());
        assert_eq!(candidate.worst_tracking, 1.0);
    }
    #[test]
    fn paired_comparison_reports_uncertainty_and_worse_thermal_result() {
        let baseline = score(
            &[measured(0, 100.0, [0; 3]), measured(1000, 100.0, [0; 3])],
            &["load".into()],
        )
        .unwrap();
        let mut slightly_worse = baseline.clone();
        slightly_worse
            .scenarios
            .get_mut("load")
            .unwrap()
            .water_peak_c = 30.015;
        let mut cleaner = baseline.clone();
        cleaner.scenarios.get_mut("load").unwrap().water_peak_c = 30.0;
        let (score, decision) = repeated_comparison(
            &[slightly_worse.clone(), cleaner.clone()],
            &[baseline.clone(), baseline.clone()],
        )
        .unwrap();
        assert_eq!(decision, ThermalDecision::Retest);
        assert_eq!(score.scenarios["load"].water_peak_c, 30.015);
        let clearly_worse = baseline.clone();
        let mut clearly_worse = clearly_worse;
        clearly_worse
            .scenarios
            .get_mut("load")
            .unwrap()
            .water_peak_c = 30.1;
        let (_, decision) = repeated_comparison(
            &[clearly_worse.clone(), clearly_worse],
            &[baseline.clone(), baseline],
        )
        .unwrap();
        assert_eq!(decision, ThermalDecision::Rejected);
    }

    #[test]
    fn strict_ranking_is_transitive_across_overlapping_repeat_spreads() {
        let mut a = Score {
            worst_tracking: 0.0,
            fan_rpm_mean: 0.0,
            duty_variation: 0.0,
            tracking_spread: 2.0,
            ..Score::default()
        };
        let mut b = Score {
            worst_tracking: 1.0,
            fan_rpm_mean: 0.0,
            duty_variation: 0.0,
            tracking_spread: 2.0,
            ..Score::default()
        };
        let mut c = Score {
            worst_tracking: 2.0,
            fan_rpm_mean: 0.0,
            duty_variation: 0.0,
            tracking_spread: 2.0,
            ..Score::default()
        };
        assert_eq!(ranking(&a, &b), Ordering::Less);
        assert_eq!(ranking(&b, &c), Ordering::Less);
        assert_eq!(ranking(&a, &c), Ordering::Less);
        a.tracking_spread = 0.0;
        b.tracking_spread = 0.0;
        c.tracking_spread = 0.0;
    }

    #[test]
    fn cooler_candidate_does_not_override_tracking_order() {
        let base = score(
            &[measured(0, 90.0, [0; 3]), measured(1000, 90.0, [0; 3])],
            &["load".into()],
        )
        .unwrap();
        let mut cooler = base.clone();
        cooler.scenarios.get_mut("load").unwrap().water_peak_c = 29.0;
        let mut stable = score(
            &[measured(0, 95.0, [0; 3]), measured(1000, 95.0, [0; 3])],
            &["load".into()],
        )
        .unwrap();
        assert_eq!(stable.scenarios["load"].flow_error_ml, 5.0 / 60.0);
        assert!(compare_to_baseline(&mut cooler, &base).unwrap());
        assert!(compare_to_baseline(&mut stable, &base).unwrap());
        assert_eq!(ranking(&stable, &cooler), Ordering::Less);
    }
}
