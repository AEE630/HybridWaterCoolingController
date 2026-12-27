//! Read-only serial device recognition before desktop writes.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::protocol::v2::{
    message::{BoardMessage, Hello},
    Frame, FrameDecoder, ReceivedFrame,
};
use crate::TelemetryPacket;

const LEGACY_FRAMES_REQUIRED: u8 = 3;
const LEGACY_FRESHNESS: Duration = Duration::from_millis(500);
const RX_QUEUE_LIMIT: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    Identifying,
    Legacy { confirmed: bool },
    V2(Hello),
    Unsupported { major: u8, minor: u8 },
}

#[derive(Debug, Clone)]
pub struct BoardRx {
    pub frame: Frame,
    pub received_at: Instant,
}

#[derive(Default)]
pub(crate) struct DeviceLink {
    checked: bool,
    v2: FrameDecoder,
    board: Option<Device>,
    legacy_count: u8,
    last_legacy: Option<Instant>,
    legacy_confirmed: bool,
    legacy_manual_override: bool,
    legacy_owner_was_active: bool,
    received: VecDeque<BoardRx>,
}

impl DeviceLink {
    pub(crate) fn require_detection(&mut self) {
        self.checked = true;
    }

    pub(crate) fn observe_bytes(&mut self, chunk: &[u8], now: Instant) {
        for &byte in chunk {
            match self.v2.push(byte) {
                Some(Ok(ReceivedFrame::V2(frame))) => self.observe_v2(frame, now),
                Some(Ok(ReceivedFrame::UnsupportedVersion(frame)))
                    if frame.header.kind == 1
                        && frame.header.session_id == 0
                        && frame.header.seq == 0 =>
                {
                    self.board = Some(Device::Unsupported {
                        major: frame.header.major,
                        minor: frame.header.minor,
                    });
                    self.invalidate_legacy();
                    self.received.clear();
                }
                _ => {}
            }
        }
    }

    fn observe_v2(&mut self, frame: Frame, now: Instant) {
        if let Ok(BoardMessage::Hello(hello)) = BoardMessage::decode(&frame) {
            if self.board != Some(Device::V2(hello)) {
                self.received.clear();
                self.board = Some(Device::V2(hello));
                self.invalidate_legacy();
            }
        }
        if matches!(self.board, Some(Device::V2(_))) {
            if self.received.len() == RX_QUEUE_LIMIT {
                self.received.pop_front();
            }
            self.received.push_back(BoardRx {
                frame,
                received_at: now,
            });
        }
    }

    /// Return whether this decoded packet may replace the telemetry snapshot.
    /// Unchecked readers retain the raw decoded packet for diagnostics.
    pub(crate) fn observe_legacy(&mut self, packet: &TelemetryPacket, now: Instant) -> bool {
        if self.board.is_some() {
            return !self.checked;
        }
        if !packet.is_known_owner() || !packet.applied_duties_in_domain() {
            self.reject_legacy_frame();
            return !self.checked;
        }
        if !self.legacy_fresh(now) && !self.legacy_manual_override {
            self.invalidate_legacy();
        }
        // Owner zero is also the legacy power-on value. An established control owner
        // cannot transition there during normal operation.
        if packet.owner == 0 && self.legacy_owner_was_active {
            self.invalidate_legacy();
        }
        self.legacy_owner_was_active = packet.owner != 0;
        self.last_legacy = Some(now);
        self.legacy_count = self
            .legacy_count
            .saturating_add(1)
            .min(LEGACY_FRAMES_REQUIRED);
        true
    }

    pub(crate) fn invalidate_legacy(&mut self) {
        self.legacy_count = 0;
        self.last_legacy = None;
        self.legacy_confirmed = false;
        self.legacy_manual_override = false;
        self.legacy_owner_was_active = false;
    }

    pub(crate) fn reject_legacy_frame(&mut self) {
        // The streak qualifies a connection for confirmation. Once confirmed, only
        // valid telemetry advances freshness, and invalidation ends the confirmation.
        if !self.legacy_confirmed {
            self.legacy_count = 0;
        }
    }

    fn legacy_fresh(&self, now: Instant) -> bool {
        self.last_legacy
            .is_some_and(|at| now.saturating_duration_since(at) <= LEGACY_FRESHNESS)
    }

    pub(crate) fn device(&self, now: Instant) -> Device {
        if let Some(board) = self.board {
            return board;
        }
        if self.legacy_count == LEGACY_FRAMES_REQUIRED
            && (self.legacy_fresh(now) || self.legacy_manual_override)
        {
            Device::Legacy {
                confirmed: self.legacy_confirmed,
            }
        } else {
            Device::Identifying
        }
    }

    pub(crate) fn confirm_legacy(&mut self, now: Instant) -> bool {
        if matches!(self.device(now), Device::Legacy { .. }) {
            self.legacy_confirmed = true;
            true
        } else {
            false
        }
    }

    pub(crate) fn can_send_legacy(&self, now: Instant) -> bool {
        !self.checked || matches!(self.device(now), Device::Legacy { confirmed: true })
    }

    pub(crate) fn set_legacy_manual_override(&mut self, active: bool, now: Instant) -> bool {
        if active && (!self.checked || self.device(now) != (Device::Legacy { confirmed: true })) {
            return false;
        }
        self.legacy_manual_override = active;
        true
    }

    pub(crate) fn legacy_manual_override(&self) -> bool {
        self.legacy_manual_override
    }

    pub(crate) fn drain_frames(&mut self) -> Vec<BoardRx> {
        self.received.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{FramerItem, TelemetryFramer, TELEM_CHECKSUM_INDEX};

    fn active_legacy() -> TelemetryPacket {
        TelemetryPacket {
            owner: 1,
            ..TelemetryPacket::default()
        }
    }

    #[test]
    fn manual_override_retains_legacy_confirmation_only_until_disabled_or_rebooted() {
        let start = Instant::now();
        let mut link = DeviceLink::default();
        link.require_detection();
        assert!(!link.set_legacy_manual_override(true, start));
        for _ in 0..LEGACY_FRAMES_REQUIRED {
            assert!(link.observe_legacy(&active_legacy(), start));
        }
        assert!(link.confirm_legacy(start));
        assert!(link.set_legacy_manual_override(true, start));
        let stale = start + LEGACY_FRESHNESS + Duration::from_millis(1);
        assert!(link.can_send_legacy(stale));
        assert!(link.set_legacy_manual_override(false, stale));
        assert!(!link.can_send_legacy(stale));
        for _ in 0..LEGACY_FRAMES_REQUIRED {
            assert!(link.observe_legacy(&active_legacy(), stale));
        }
        assert!(link.confirm_legacy(stale));
        assert!(link.set_legacy_manual_override(true, stale));
        let reboot = stale + LEGACY_FRESHNESS;
        assert!(link.observe_legacy(&TelemetryPacket::default(), reboot));
        assert!(!link.legacy_manual_override());
        assert!(!link.can_send_legacy(reboot));
    }

    #[test]
    fn legacy_framer_rejections_do_not_reset_a_fresh_confirmation() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let valid = active_legacy().encode();
        let mut bad_telemetry = valid;
        bad_telemetry[TELEM_CHECKSUM_INDEX] ^= 1;
        let mut bad_debug = [0x5a, 0xa6, 1, b'x', 0];
        bad_debug[4] = 1 ^ bad_debug[..4].iter().fold(0, |xor, byte| xor ^ byte);

        for corrupt in [bad_telemetry.as_slice(), bad_debug.as_slice()] {
            let mut link = DeviceLink::default();
            link.require_detection();
            let mut framer = TelemetryFramer::new();
            let mut ingest = |link: &mut DeviceLink, bytes: &[u8], now| {
                link.observe_bytes(bytes, now);
                framer.push(bytes);
                let mut rejected = 0;
                while let Some(item) = framer.next_item() {
                    match item {
                        FramerItem::Telemetry(Ok(packet)) => {
                            assert!(link.observe_legacy(&packet, now));
                        }
                        FramerItem::Telemetry(Err(_)) | FramerItem::Dropped => {
                            rejected += 1;
                            link.reject_legacy_frame();
                        }
                        FramerItem::Debug(_) => panic!("the bad debug frame decoded"),
                    }
                }
                rejected
            };

            for ms in [0, 20] {
                ingest(&mut link, &valid, at(ms));
            }
            assert_eq!(ingest(&mut link, corrupt, at(40)), 1);
            for ms in [60, 80] {
                ingest(&mut link, &valid, at(ms));
            }
            assert_eq!(link.device(at(80)), Device::Identifying);
            assert!(!link.confirm_legacy(at(80)));
            ingest(&mut link, &valid, at(100));
            assert!(link.confirm_legacy(at(100)));

            assert_eq!(ingest(&mut link, corrupt, at(120)), 1);
            assert_eq!(link.device(at(130)), Device::Legacy { confirmed: true });
            assert!(link.can_send_legacy(at(130)));
            for ms in [140, 160] {
                ingest(&mut link, &valid, at(ms));
            }
            assert_eq!(link.device(at(170)), Device::Legacy { confirmed: true });
            assert!(link.can_send_legacy(at(170)));

            assert_eq!(ingest(&mut link, corrupt, at(650)), 1);
            assert!(link.can_send_legacy(at(660)));
            assert_eq!(link.device(at(661)), Device::Identifying);
            assert!(!link.can_send_legacy(at(661)));
            for ms in [680, 700, 720] {
                ingest(&mut link, &valid, at(ms));
            }
            assert_eq!(link.device(at(720)), Device::Legacy { confirmed: false });
            assert!(!link.can_send_legacy(at(720)));
        }
    }

    #[test]
    fn desktop_legacy_write_requires_a_fresh_streak_and_local_confirmation() {
        let now = Instant::now();
        let mut link = DeviceLink::default();
        link.require_detection();
        let packet = active_legacy();
        for _ in 0..2 {
            link.observe_legacy(&packet, now);
        }
        assert!(!link.confirm_legacy(now));
        link.reject_legacy_frame();
        link.observe_legacy(&packet, now);
        assert_eq!(link.device(now), Device::Identifying);
        link.observe_legacy(&packet, now);
        link.observe_legacy(&packet, now);
        assert_eq!(link.device(now), Device::Legacy { confirmed: false });
        assert!(!link.can_send_legacy(now));
        assert!(link.confirm_legacy(now));
        assert!(link.can_send_legacy(now));
        let stale = now + LEGACY_FRESHNESS + Duration::from_millis(1);
        assert!(!link.can_send_legacy(stale));
        for _ in 0..3 {
            link.observe_legacy(&packet, stale);
        }
        assert_eq!(link.device(stale), Device::Legacy { confirmed: false });
        assert!(link.confirm_legacy(stale));
        link.observe_legacy(&TelemetryPacket::default(), stale);
        assert!(
            !link.can_send_legacy(stale),
            "legacy owner reboot signal must revoke local consent"
        );
        for _ in 0..2 {
            link.observe_legacy(&TelemetryPacket::default(), stale);
        }
        assert_eq!(link.device(stale), Device::Legacy { confirmed: false });
        assert!(!link.can_send_legacy(stale));
        assert!(link.confirm_legacy(stale));

        let mut reconnected = DeviceLink::default();
        reconnected.require_detection();
        assert_eq!(reconnected.device(stale), Device::Identifying);
        for _ in 0..3 {
            reconnected.observe_legacy(&packet, stale);
        }
        assert_eq!(reconnected.device(stale), Device::Legacy { confirmed: false });
        assert!(!reconnected.can_send_legacy(stale));
    }

    #[test]
    fn new_protocol_hellos_disable_legacy_even_with_a_preceding_confirmation() {
        let now = Instant::now();
        let packet = active_legacy();
        let fixture = include_str!("../../../../../tests/fixtures/usb-cdc/frames.txt");
        for (prefix, supported) in [("v2 HELLO ", true), ("v2 HELLO_UNSUPPORTED ", false)] {
            let mut link = DeviceLink::default();
            link.require_detection();
            for _ in 0..3 {
                link.observe_legacy(&packet, now);
            }
            assert!(link.confirm_legacy(now));
            let wire = fixture
                .lines()
                .find_map(|line| line.strip_prefix(prefix))
                .unwrap()
                .split_ascii_whitespace()
                .next()
                .unwrap();
            let wire: Vec<_> = (0..wire.len())
                .step_by(2)
                .map(|at| u8::from_str_radix(&wire[at..at + 2], 16).unwrap())
                .collect();
            link.observe_bytes(&wire, now);
            if supported {
                assert!(matches!(link.device(now), Device::V2(_)));
                assert_eq!(link.drain_frames().len(), 1);
            } else {
                assert_eq!(link.device(now), Device::Unsupported { major: 3, minor: 0 });
            }
            for _ in 0..4 {
                assert!(!link.observe_legacy(&packet, now));
            }
            assert!(!link.confirm_legacy(now));
            assert!(!link.can_send_legacy(now));
        }
    }
}
