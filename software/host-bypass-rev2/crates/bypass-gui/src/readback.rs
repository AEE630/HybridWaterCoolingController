use std::collections::VecDeque;
use std::time::{Duration, Instant};

use bypass_core::TelemetrySnapshot;
use serde::{Deserialize, Serialize};

use crate::dto::CommandDto;

// Candidate timing for software replay. Keep these independent so field
// measurements can set the transport allowance and confirmation windows.
const APPLY_DELAY: Duration = Duration::from_millis(160);
const MISMATCH_CONFIRM: Duration = Duration::from_millis(300);
const MATCH_CONFIRM: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    #[default]
    Unknown,
    Equal,
    Diff,
    Unavailable,
    OutOfDomain,
    Limited,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Comparison {
    pub relation: Relation,
    pub pending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Limit {
    Overcurrent,
    Fallback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ReadbackDto {
    pub channels: [Comparison; 3],
    pub limit: Option<Limit>,
    pub write_age_ms: Option<u64>,
}

#[derive(Clone, Copy)]
struct Target {
    at: Instant,
    duty: [u8; 3],
}

#[derive(Default)]
struct Channel {
    confirmed: Relation,
    candidate: Option<(Relation, Instant)>,
    pending: bool,
}

impl Channel {
    fn observe(&mut self, candidate: Relation, at: Instant) {
        let window = match candidate {
            Relation::Equal => MATCH_CONFIRM,
            Relation::Diff => MISMATCH_CONFIRM,
            Relation::Unknown => {
                self.candidate = None;
                self.pending = true;
                return;
            }
            immediate => {
                self.confirmed = immediate;
                self.candidate = None;
                self.pending = false;
                return;
            }
        };
        if candidate == self.confirmed {
            self.candidate = None;
            self.pending = false;
            return;
        }
        if matches!(self.confirmed, Relation::Unavailable | Relation::Limited | Relation::OutOfDomain) {
            self.confirmed = Relation::Unknown;
        }
        let since = match self.candidate {
            Some((value, since)) if value == candidate => since,
            _ => {
                self.candidate = Some((candidate, at));
                at
            }
        };
        self.pending = at.saturating_duration_since(since) < window;
        if !self.pending {
            self.confirmed = candidate;
            self.candidate = None;
        }
    }
}

#[derive(Default)]
pub struct LegacyReadback {
    trajectory: OutputReadback,
    limit: Option<Limit>,
}

#[derive(Default)]
pub(crate) struct OutputReadback {
    targets: VecDeque<Target>,
    channels: [Channel; 3],
    frame: Option<u64>,
}

impl OutputReadback {
    pub fn written(&mut self, duty: [u8; 3], at: Instant) {
        let previous = self.targets.back().map(|target| target.duty);
        if previous == Some(duty) {
            return;
        }
        for (index, channel) in self.channels.iter_mut().enumerate() {
            if previous.is_none_or(|value| value[index] != duty[index]) {
                channel.pending = !matches!(channel.confirmed,
                    Relation::Unavailable | Relation::OutOfDomain | Relation::Limited);
            }
        }
        self.targets.push_back(Target { at, duty });
        // Writes can proceed while the reader is stalled. Keep one older
        // target as the comparison basis for the newest allowance window.
        self.prune(at);
    }

    fn prune(&mut self, at: Instant) {
        while self.targets.get(1).is_some_and(|target| {
            at.saturating_duration_since(target.at) >= APPLY_DELAY && target.at <= at
        }) {
            self.targets.pop_front();
        }
    }

    pub fn sample(&mut self, frame: u64, at: Instant, duties: [Option<u8>; 3], limited: [bool; 3]) {
        let Some(first) = self.targets.front().copied() else { return };
        if self.frame.is_some_and(|seen| frame <= seen) { return; }
        self.frame = Some(frame);
        self.prune(at);
        let eligible = self.targets.iter().take_while(|target| target.at <= at);
        let latest = eligible.clone().last();
        for (index, channel) in self.channels.iter_mut().enumerate() {
            let candidate = match duties[index] {
                None => Relation::OutOfDomain,
                Some(_) if limited[index] => Relation::Limited,
                Some(applied) if latest.is_some_and(|target| target.duty[index] == applied) => Relation::Equal,
                Some(applied) if latest.is_none() || at.saturating_duration_since(first.at) < APPLY_DELAY
                    || eligible.clone().any(|target| target.duty[index] == applied) => Relation::Unknown,
                Some(_) => Relation::Diff,
            };
            channel.observe(candidate, at);
        }
    }

    pub fn unavailable(&mut self, now: Instant) {
        for channel in &mut self.channels {
            channel.observe(Relation::Unavailable, now);
        }
    }

    pub fn channels(&self, fresh: bool) -> [Comparison; 3] {
        self.channels.each_ref().map(|channel| Comparison {
            relation: if fresh { channel.confirmed } else { Relation::Unavailable },
            pending: fresh && channel.pending,
        })
    }
}

impl LegacyReadback {
    pub fn written(&mut self, command: CommandDto, at: Instant) {
        self.trajectory.written([command.pump_a, command.pump_b, command.fan], at);
    }

    pub fn observe(
        &mut self,
        snapshot: Option<&TelemetrySnapshot>,
        fresh: bool,
        now: Instant,
    ) -> Option<ReadbackDto> {
        let last = *self.trajectory.targets.back()?;
        if let Some(snapshot) = snapshot.filter(|_| fresh) {
            if self.trajectory.frame.is_none_or(|frame| snapshot.frame_index > frame) {
                let packet = &snapshot.packet;
                self.limit = if packet.is_oc_latched() {
                    Some(Limit::Overcurrent)
                } else if packet.owner_name() == "fs" {
                    Some(Limit::Fallback)
                } else {
                    None
                };
                let duties = [packet.applied_pump_a_duty, packet.applied_pump_b_duty, packet.applied_fan_duty];
                self.trajectory.sample(snapshot.frame_index, snapshot.received_at,
                    duties.map(|duty| (duty <= 100).then_some(duty)), [self.limit.is_some(); 3]);
            }
        } else {
            self.limit = None;
            self.trajectory.unavailable(now);
        }
        Some(ReadbackDto {
            channels: self.trajectory.channels(fresh),
            limit: self.limit,
            write_age_ms: Some(now.saturating_duration_since(last.at).as_millis() as u64),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bypass_core::protocol::{TelemetryPacket, OWNER_HOST, OWNER_FAILSAFE};

    fn command(duty: u8, seq: u8) -> CommandDto {
        CommandDto { pump_a: duty, pump_b: duty, fan: duty, switches: 7, seq, self_test: false }
    }

    fn sample(at: Instant, frame_index: u64, duty: u8, owner: u8) -> TelemetrySnapshot {
        TelemetrySnapshot { received_at: at, frame_index, packet: TelemetryPacket {
            t_water_in: 300, t_water_out: 310, t_ambient: 240,
            rpm_pump_a: 1200, rpm_pump_b: 1200, rpm_fan: 900, flow_lpm: 150, current_ma: 210,
            status_flags: 0, owner, applied_pump_a_duty: duty, applied_pump_b_duty: duty, applied_fan_duty: duty,
        } }
    }

    #[test]
    fn continuous_changes_cannot_hide_a_sustained_difference() {
        let mut tracker = LegacyReadback::default();
        let start = Instant::now();
        for i in 0..15 {
            let at = start + Duration::from_millis(i * 50);
            tracker.written(command(40 + i as u8, i as u8), at);
            let frame = sample(at + Duration::from_millis(10), i + 1, 10, OWNER_HOST);
            let compared = tracker.observe(Some(&frame), true, frame.received_at).unwrap().channels[0];
            if i < 9 {
                assert!(compared.pending);
                assert_eq!(compared.relation, Relation::Unknown);
            } else {
                assert!(!compared.pending);
                assert_eq!(compared.relation, Relation::Diff);
            }
        }
    }

    #[test]
    fn delayed_echo_waits_without_flashing_a_confirmed_match() {
        let mut tracker = LegacyReadback::default();
        let start = Instant::now();
        tracker.written(command(40, 1), start);
        let compare = |tracker: &mut LegacyReadback, ms, seq, duty| {
            let at = start + Duration::from_millis(ms);
            let frame = sample(at, seq, duty, OWNER_HOST);
            tracker.observe(Some(&frame), true, at).unwrap().channels[0]
        };
        assert!(compare(&mut tracker, 10, 1, 40).pending);
        assert!(compare(&mut tracker, 200, 1, 40).pending, "duplicate frame cannot confirm");
        assert_eq!(compare(&mut tracker, 200, 2, 40).relation, Relation::Equal);
        tracker.written(command(55, 2), start + Duration::from_millis(210));
        let waiting = compare(&mut tracker, 270, 3, 40);
        assert!(waiting.pending);
        assert_eq!(waiting.relation, Relation::Equal);
        assert!(!compare(&mut tracker, 330, 4, 55).pending);
        assert_eq!(compare(&mut tracker, 470, 5, 10).relation, Relation::Equal);
        tracker.written(command(55, 3), start + Duration::from_millis(500));
        assert_eq!(compare(&mut tracker, 790, 6, 10).relation, Relation::Diff);
        let restricted = sample(start + Duration::from_millis(800), 7, 20, OWNER_FAILSAFE);
        assert_eq!(tracker.observe(Some(&restricted), true, restricted.received_at).unwrap().limit, Some(Limit::Fallback));
        assert_eq!(tracker.observe(Some(&restricted), false, restricted.received_at).unwrap().channels[0].relation,
            Relation::Unavailable);
    }
}
