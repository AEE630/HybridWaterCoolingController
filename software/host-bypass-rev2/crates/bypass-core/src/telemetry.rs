//! Synchronized storage for the latest legacy-board telemetry snapshot.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crate::protocol::TelemetryPacket;

/// A point-in-time snapshot of telemetry with reception metadata.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TelemetrySnapshot {
    pub packet: TelemetryPacket,
    pub received_at: Instant,
    pub frame_index: u64,
}

impl TelemetrySnapshot {
    pub fn new(packet: TelemetryPacket, frame_index: u64) -> Self {
        Self {
            packet,
            received_at: Instant::now(),
            frame_index,
        }
    }

    /// Milliseconds elapsed since this snapshot was received.
    #[inline]
    pub fn age_ms(&self) -> u64 {
        self.received_at.elapsed().as_millis() as u64
    }

    /// Microseconds elapsed since this snapshot was received.
    #[inline]
    pub fn age_micros(&self) -> u64 {
        self.received_at.elapsed().as_micros() as u64
    }
}

/// Statistics collected by the telemetry storage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StorageStats {
    pub rx_frames: u64,
    /// Candidate frames whose XOR check failed. Read this TOGETHER with `rx_frames`: the pair, not
    /// either number alone, is what a frame-length mismatch looks like from the host side. The
    /// current mismatch to watch for is a board still on the previous 21-byte uplink while this host
    /// reads `TELEM_FRAME_LEN` (24) - and the honest shape is NOT "errors rise, `rx_frames` stays 0":
    /// the read window straddles two short frames, so acceptance becomes arithmetic on the next
    /// frame's bytes and an occasional spliced window can pass, carrying duties outside 0..100.
    /// `protocol.rs`'s module header states both directions and names the two tests that pin them.
    /// It is not "line noise" until the two sides agree on the length.
    pub rx_checksum_errors: u64,
    pub rx_bytes: u64,
}

/// The packet, receipt time, and frame index are published in one critical section.
pub struct AtomicTelemetryStorage {
    snapshot: Mutex<Option<TelemetrySnapshot>>,
    rx_checksum_errors: AtomicU64,
    rx_bytes: AtomicU64,
}

impl Default for AtomicTelemetryStorage {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomicTelemetryStorage {
    pub fn new() -> Self {
        Self {
            snapshot: Mutex::new(None),
            rx_checksum_errors: AtomicU64::new(0),
            rx_bytes: AtomicU64::new(0),
        }
    }

    /// Update the latest telemetry snapshot (called by the Reader thread).
    #[inline]
    pub fn update(&self, packet: TelemetryPacket) {
        let mut snapshot = self.snapshot.lock().unwrap_or_else(|error| error.into_inner());
        let frame_index = snapshot.map_or(1, |previous| previous.frame_index.wrapping_add(1));
        *snapshot = Some(TelemetrySnapshot::new(packet, frame_index));
    }

    /// Copy the latest complete snapshot, if a frame has arrived.
    #[inline]
    pub fn load(&self) -> Option<TelemetrySnapshot> {
        *self.snapshot.lock().unwrap_or_else(|error| error.into_inner())
    }

    #[inline]
    pub fn record_bytes_read(&self, count: usize) {
        self.rx_bytes.fetch_add(count as u64, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_checksum_error(&self) {
        self.rx_checksum_errors.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn stats(&self) -> StorageStats {
        StorageStats {
            rx_frames: self.load().map_or(0, |snapshot| snapshot.frame_index),
            rx_checksum_errors: self.rx_checksum_errors.load(Ordering::Relaxed),
            rx_bytes: self.rx_bytes.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn test_storage_initial_none() {
        let storage = AtomicTelemetryStorage::new();
        assert!(storage.load().is_none());
        let stats = storage.stats();
        assert_eq!(stats.rx_frames, 0);
        assert_eq!(stats.rx_checksum_errors, 0);
    }

    #[test]
    fn test_storage_update_load() {
        let storage = AtomicTelemetryStorage::new();
        let mut pkt = TelemetryPacket::default();
        pkt.t_water_in = 300;
        pkt.rpm_pump_a = 2800;
        // The snapshot carries the whole decoded packet, the new owner byte included: a consumer
        // that reads `packet.owner` out of storage must see exactly what the framer decoded.
        pkt.owner = crate::protocol::OWNER_FAILSAFE;
        // And the three applied-duty readback bytes travel the same way: the snapshot is a
        // `TelemetryPacket`, so growing the packet grows the snapshot. These are the LEVEL THE
        // BOARD'S DRIVER HOLDS, not what this host commanded - so the numbers below deliberately
        // disagree with anything an operator might have last sent.
        pkt.applied_pump_a_duty = 20;
        pkt.applied_pump_b_duty = 20;
        pkt.applied_fan_duty = 10;

        storage.update(pkt);
        let snap = storage.load().expect("Should have snapshot");
        assert_eq!(snap.frame_index, 1);
        assert_eq!(snap.packet.t_water_in, 300);
        assert_eq!(snap.packet.rpm_pump_a, 2800);
        assert_eq!(snap.packet.owner, crate::protocol::OWNER_FAILSAFE);
        assert_eq!(snap.packet.owner_name(), "fs");
        assert!(!snap.packet.is_host_owned());
        assert_eq!(snap.packet.applied_pump_a_duty, 20);
        assert_eq!(snap.packet.applied_pump_b_duty, 20);
        assert_eq!(snap.packet.applied_fan_duty, 10);
        assert!(snap.packet.applied_duties_in_domain());
        assert_eq!(storage.stats().rx_frames, 1);
    }

    /// The frame-to-snapshot path, end to end, on the 24-byte uplink: a framer decoding one whole
    /// frame of the current length must hand the storage the readback bytes too. Kept separate from
    /// `test_storage_update_load`, which injects a packet directly and therefore cannot notice a
    /// field that `protocol.rs::TelemetryPacket::decode` stopped reading.
    #[test]
    fn a_decoded_frame_reaches_the_snapshot_with_its_readback_bytes() {
        use crate::protocol::TelemetryFramer;

        let sent = TelemetryPacket {
            t_water_in: 255,
            status_flags: crate::protocol::STATUS_AHT_OK,
            owner: crate::protocol::OWNER_HOST,
            applied_pump_a_duty: 97,
            applied_pump_b_duty: 4,
            applied_fan_duty: 100,
            ..TelemetryPacket::default()
        };
        let mut framer = TelemetryFramer::new();
        let storage = AtomicTelemetryStorage::new();

        // Byte-at-a-time, so no accident of a single large read hides a length assumption.
        for b in sent.encode() {
            framer.push(&[b]);
            while let Some(item) = framer.next_item() {
                match item {
                    crate::protocol::FramerItem::Telemetry(Ok(packet)) => {
                        storage.update(packet);
                    }
                    other => panic!("a current-length frame must not surface {other:?}"),
                }
            }
        }

        let snap = storage.load().expect("the frame must reach storage");
        assert_eq!(snap.packet, sent, "the whole packet, readback included");
        assert_eq!(snap.packet.applied_pump_a_duty, 97);
        assert_eq!(snap.packet.applied_pump_b_duty, 4);
        assert_eq!(snap.packet.applied_fan_duty, 100);
        assert_eq!(storage.stats().rx_frames, 1);
        assert_eq!(storage.stats().rx_checksum_errors, 0);
    }

    /// A board of the previous 21-byte generation: this host never silently fills the three
    /// readback bytes with a plausible number. Either the window is refused, or - when the splice
    /// arithmetic happens to pass - the values it yields are the sync pair, outside the duty
    /// domain, and the reporter says so. Both arms are pinned in `protocol.rs`; this one pins what
    /// the storage does with the accepted case: it stores it, uninterpreted.
    #[test]
    fn an_older_21_byte_board_never_becomes_a_clean_zero_duty_snapshot() {
        use crate::protocol::TelemetryFramer;

        // Two valid 21-byte frames, the second carrying t_water_in = 255 so the spliced 24-byte
        // window is accepted (see `protocol.rs::a_spliced_window_off_a_21_byte_board_can_decode_and_reads_255_90_165`).
        let mut a = [0u8; 21];
        a[0] = crate::protocol::TELEM_SYNC0;
        a[1] = crate::protocol::TELEM_SYNC1;
        a[18] = crate::protocol::STATUS_AHT_OK;
        a[19] = crate::protocol::OWNER_HOST;
        a[20] = a[0..20].iter().fold(0u8, |acc, &b| acc ^ b);
        let mut b = a;
        b[2] = 0xFF;
        b[20] = b[0..20].iter().fold(0u8, |acc, &b| acc ^ b);

        let mut framer = TelemetryFramer::new();
        framer.push(&a);
        framer.push(&b);
        let mut stored = None;
        while let Some(item) = framer.next_item() {
            if let crate::protocol::FramerItem::Telemetry(Ok(packet)) = item {
                stored = Some(packet);
            }
        }
        let snap_packet = stored.expect("the documented accept case must reach the host");
        assert_eq!(
            snap_packet.applied_fan_duty, 165,
            "a spliced window must be stored as what it read, not as a tidy 0"
        );
        assert!(!snap_packet.applied_duties_in_domain());
        assert_eq!(snap_packet.applied_duties_outside_domain().len(), 2);
    }

    #[test]
    fn test_storage_concurrent_snapshots() {
        let storage = Arc::new(AtomicTelemetryStorage::new());
        let writer_storage = Arc::clone(&storage);

        let writer_handle = thread::spawn(move || {
            for i in 1..=10_000 {
                let mut pkt = TelemetryPacket::default();
                pkt.t_water_in = (i % 500) as i16;
                pkt.t_water_out = ((i % 500) + 10) as i16;
                pkt.rpm_pump_a = (i % 4000) as u16;
                pkt.rpm_pump_b = (i % 4000) as u16;
                writer_storage.update(pkt);
            }
        });

        let mut reader_handles = Vec::new();
        for _ in 0..4 {
            let r_storage = Arc::clone(&storage);
            reader_handles.push(thread::spawn(move || {
                let mut reads = 0;
                while reads < 50_000 {
                    if let Some(snap) = r_storage.load() {
                        assert_eq!(
                            snap.packet.t_water_out - snap.packet.t_water_in,
                            10,
                            "Torn read detected!"
                        );
                        reads += 1;
                    }
                }
            }));
        }

        writer_handle.join().unwrap();
        for h in reader_handles {
            h.join().unwrap();
        }

        let stats = storage.stats();
        assert_eq!(stats.rx_frames, 10_000);
    }
}
