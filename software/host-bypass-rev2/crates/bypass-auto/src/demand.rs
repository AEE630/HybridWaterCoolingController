//! Host automatic demands from two independently available heat sources.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub rise_s: f32,
    pub fall_s: f32,
}

impl Response {
    fn valid(self) -> bool {
        [self.rise_s, self.fall_s].into_iter().all(nonnegative)
    }

    fn approach(self, current: f32, target: f32, seconds: f32) -> f32 {
        let tau = if target >= current { self.rise_s } else { self.fall_s };
        let fraction = if tau == 0.0 { 1.0 } else { -(-seconds / tau).exp_m1() };
        current + fraction * (target - current)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TemperaturePoint {
    pub temperature_c: f32,
    pub duty: f32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HeatSettings {
    pub weight: f32,
    pub temperature_curve: Vec<TemperaturePoint>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub sources: [HeatSettings; 2],
    pub pump_response: Response,
    pub fan_response: Response,
    pub temperature_response: Response,
    pub flow_ml_min_per_w: f32,
    pub maximum_flow_ml_min: u32,
    pub boost_pct_per_w: f32,
    pub boost_max_pct: f32,
    pub boost_decay_s: f32,
    pub fan_pct_per_w: f32,
    pub fan_max_pct: f32,
}

fn nonnegative(value: f32) -> bool {
    value.is_finite() && value >= 0.0
}

impl Settings {
    pub fn valid(&self) -> bool {
        self.sources.iter().all(|source| {
            nonnegative(source.weight) && source.temperature_curve.len() <= 8
                && source.temperature_curve.iter().all(|point| {
                    point.temperature_c.is_finite() && (0.0..=100.0).contains(&point.duty)
                })
                && source.temperature_curve.windows(2).all(|pair| {
                    pair[0].temperature_c < pair[1].temperature_c && pair[0].duty <= pair[1].duty
                })
        }) && self.pump_response.valid() && self.fan_response.valid() && self.temperature_response.valid()
            && [self.flow_ml_min_per_w, self.boost_pct_per_w, self.boost_decay_s, self.fan_pct_per_w]
                .into_iter().all(nonnegative)
            && self.maximum_flow_ml_min <= 30000
            && (0.0..=100.0).contains(&self.boost_max_pct)
            && (0.0..=100.0).contains(&self.fan_max_pct)
    }
}

#[derive(Clone, Copy, Default)]
pub struct Sample {
    pub watts: Option<f32>,
    pub temperature_c: Option<f32>,
}

pub struct Inputs {
    pub now_ms: u32,
    pub sampled_ms: u32,
    pub seq: u64,
    pub base_flow_ml_min: u32,
    pub sources: [Sample; 2],
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Output {
    pub base_flow_ml_min: u32,
    pub flow_ml_min: u32,
    pub pump_watts: [f32; 2],
    pub fan_watts: [f32; 2],
    pub boost_pct: f32,
    pub fan_pct: f32,
    pub temperature_floor: [f32; 2],
}

#[derive(Default)]
pub struct Demand {
    last_step: Option<u32>,
    last_sample: Option<(u64, u32)>,
    previous_power: [Option<f32>; 2],
    pump_watts: [f32; 2],
    fan_watts: [f32; 2],
    temperature_floor: [f32; 2],
    boost: f32,
}

fn curve_at(points: &[TemperaturePoint], temperature: f32) -> f32 {
    let Some(first) = points.first() else { return 0.0; };
    if temperature <= first.temperature_c { return first.duty; }
    for pair in points.windows(2) {
        let [lower, upper] = [pair[0], pair[1]];
        if temperature <= upper.temperature_c {
            let ratio = (temperature - lower.temperature_c) / (upper.temperature_c - lower.temperature_c);
            return lower.duty + ratio * (upper.duty - lower.duty);
        }
    }
    points.last().expect("nonempty curve").duty
}

impl Demand {
    pub fn rebind(&mut self, changed: [bool; 2]) {
        for (index, changed) in changed.into_iter().enumerate() {
            if changed { self.previous_power[index] = None; }
        }
        self.last_sample = None;
        self.boost = 0.0;
    }

    pub fn update(&mut self, settings: &Settings, input: Inputs) -> Output {
        let seconds = self.last_step.replace(input.now_ms)
            .map_or(0.0, |last| input.now_ms.wrapping_sub(last).min(2500) as f32 / 1000.0);
        let new_sample = self.last_sample.is_none_or(|(seq, _)| seq != input.seq);
        let sample_seconds = if new_sample {
            self.last_sample.replace((input.seq, input.sampled_ms)).map_or(seconds, |(_, last)| {
                input.sampled_ms.wrapping_sub(last).min(2500) as f32 / 1000.0
            })
        } else {
            0.0
        };
        self.boost = Response { rise_s: 0.0, fall_s: settings.boost_decay_s }
            .approach(self.boost, 0.0, seconds);
        let mut change_watts = 0.0f64;
        for (index, (sample, source)) in input.sources.into_iter().zip(&settings.sources).enumerate() {
            let power = sample.watts.filter(|w| nonnegative(*w))
                .map(|w| w * source.weight).filter(|w| w.is_finite());
            if new_sample || power.is_none() {
                let elapsed = if self.previous_power[index].is_some() && power.is_some() {
                    sample_seconds
                } else {
                    seconds
                };
                let target = power.unwrap_or_default();
                if let Some(previous) = self.previous_power[index] {
                    change_watts += f64::from(target) - f64::from(previous);
                }
                self.pump_watts[index] = settings.pump_response.approach(self.pump_watts[index], target, elapsed);
                self.fan_watts[index] = settings.fan_response.approach(self.fan_watts[index], target, elapsed);
                self.previous_power[index] = power;
            }
            let floor = sample.temperature_c.filter(|value| value.is_finite())
                .map_or(0.0, |value| curve_at(&source.temperature_curve, value));
            self.temperature_floor[index] = settings.temperature_response
                .approach(self.temperature_floor[index], floor, seconds);
        }
        if change_watts < 0.0 {
            self.boost = 0.0;
        } else if change_watts > 0.0 && settings.boost_pct_per_w > 0.0 {
            self.boost += (change_watts * f64::from(settings.boost_pct_per_w)) as f32;
        }
        self.boost = self.boost.min(settings.boost_max_pct);

        let base = input.base_flow_ml_min;
        let ceiling = base.max(settings.maximum_flow_ml_min);
        let flow_delta = (self.pump_watts.iter().sum::<f32>() * settings.flow_ml_min_per_w) as u32;
        let fan_pct = if settings.fan_pct_per_w == 0.0 { 0.0 } else {
            (self.fan_watts.iter().sum::<f32>() * settings.fan_pct_per_w).min(settings.fan_max_pct)
        };
        Output {
            base_flow_ml_min: base,
            flow_ml_min: base.saturating_add(flow_delta).min(ceiling),
            pump_watts: self.pump_watts, fan_watts: self.fan_watts,
            boost_pct: self.boost, fan_pct, temperature_floor: self.temperature_floor,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings {
            sources: [
                HeatSettings { weight: 1.0, temperature_curve: vec![TemperaturePoint { temperature_c: 70.0, duty: 60.0 }] },
                HeatSettings { weight: 2.0, temperature_curve: vec![TemperaturePoint { temperature_c: 60.0, duty: 65.0 }] },
            ],
            pump_response: Response { rise_s: 0.0, fall_s: 0.1 },
            fan_response: Response { rise_s: 0.0, fall_s: 2.0 },
            temperature_response: Response { rise_s: 0.0, fall_s: 0.5 },
            flow_ml_min_per_w: 5.0, maximum_flow_ml_min: 3000,
            boost_pct_per_w: 0.2, boost_max_pct: 20.0, boost_decay_s: 0.2,
            fan_pct_per_w: 0.2, fan_max_pct: 40.0,
        }
    }

    #[test]
    fn a_duplicate_cannot_retrigger_boost_and_load_removal_ends_it() {
        let mut controller = Demand::default();
        let settings = settings();
        let mut observe = |seq, now_ms, cpu, gpu| {
            controller.update(&settings, Inputs { seq, now_ms, sampled_ms: now_ms, base_flow_ml_min: 1500,
                sources: [Sample { watts: cpu, temperature_c: Some(72.0) },
                          Sample { watts: gpu, temperature_c: Some(64.0) }],
            })
        };
        let idle = observe(1, 0, Some(20.0), Some(20.0));
        assert_eq!(idle.flow_ml_min, 1800);
        let rise = observe(2, 1000, Some(120.0), Some(90.0));
        assert_eq!(rise.flow_ml_min, 3000);
        assert_eq!(rise.boost_pct, 20.0);
        assert_eq!(rise.temperature_floor, [60.0, 65.0]);
        let repeated = observe(2, 1200, Some(120.0), Some(90.0));
        assert!(repeated.boost_pct < rise.boost_pct);
        let release = observe(3, 1400, Some(20.0), None);
        assert_eq!(release.boost_pct, 0.0);
        assert!(release.flow_ml_min < rise.flow_ml_min);
        assert!(release.fan_pct > idle.fan_pct);
        assert!(release.pump_watts[0] > 20.0 && release.pump_watts[1] > 0.0);
    }
}
