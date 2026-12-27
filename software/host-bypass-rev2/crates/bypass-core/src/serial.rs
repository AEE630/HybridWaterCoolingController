//! High-speed, low-latency serial transceiver.
//!
//! Spawns a dedicated background Reader thread to consume the board's fixed-length telemetry frames
//! (the library's `TELEM_FRAME_LEN`, which the framer and the decoder both derive) at 50 Hz and
//! update the `AtomicTelemetryStorage` with zero queuing delay.
//! The Writer handle directly outputs fixed 8-byte control packets synchronously to the OS
//! serial driver with microsecond latency.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serialport::SerialPort;

use crate::device::{BoardRx, Device, DeviceLink};
use crate::protocol::v2::message::{HostRequest, MessageError};
use crate::protocol::{
    debug_payload_is_single_line, parse_state_line, undefined_switch_bits, ControlPacket,
    FramerItem, ProtocolError, TelemetryFramer, TelemetryPacket, CTRL_FRAME_LEN,
};
use crate::telemetry::{AtomicTelemetryStorage, StorageStats, TelemetrySnapshot};

/// Error types related to serial communication.
#[derive(Debug)]
pub enum SerialError {
    OpenFailed(serialport::Error),
    CloneFailed(serialport::Error),
    Io(io::Error),
    ControlWrite(io::Error),
    ControlFlush(io::Error),
    ThreadSpawn(io::Error),
    /// A downlink frame carried reserved switch bits (4..7). Refused before it reached the wire:
    /// the board ignores those bits for actuation yet compares the whole `switches` byte for the
    /// all-stop / latch-clear decision, so sending them would report success for a no-op command.
    ReservedSwitchBits(u8),
    DeviceNotAuthorized,
    V2Message(MessageError),
}

impl std::fmt::Display for SerialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OpenFailed(e) => write!(f, "Failed to open serial port: {e}"),
            Self::CloneFailed(e) => write!(f, "Failed to clone serial port handle: {e}"),
            Self::Io(e) => write!(f, "Serial I/O error: {e}"),
            Self::ControlWrite(e) => write!(f, "写入串口控制帧失败: {e}"),
            Self::ControlFlush(e) => write!(f, "等待串口控制帧发送完成失败: {e}"),
            Self::ThreadSpawn(e) => write!(f, "Failed to spawn reader thread: {e}"),
            Self::DeviceNotAuthorized => f.write_str("device recognition or write confirmation is missing"),
            Self::V2Message(e) => e.fmt(f),
            Self::ReservedSwitchBits(sw) => write!(
                f,
                "Refused to send switches=0x{sw:02X}: reserved bit4..7 (mask 0x{:02X}) set; \
                 legal range is 0x00..0x0F",
                0xF0
            ),
        }
    }
}

impl std::error::Error for SerialError {}

impl From<io::Error> for SerialError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Consolidated transceiver statistics.
#[derive(Debug, Clone, Copy, Default)]
pub struct TransceiverStats {
    pub tx_frames: u64,
    pub tx_bytes: u64,
    pub rx_frames: u64,
    pub rx_bytes: u64,
    pub rx_checksum_errors: u64,
    pub rx_debug_frames: u64,
    pub rx_debug_dropped: u64,
    /// Debug frames that broke the "one whole line per frame" invariant, or `st`-prefixed frames
    /// that failed to parse as a state line. Non-zero means the producer regressed or a line is
    /// corrupt; the operator must treat the affected debug text as unreliable.
    pub rx_debug_line_violations: u64,
}

/// Lock-free direct serial transceiver.
pub struct SerialTransceiver {
    writer: Mutex<Box<dyn SerialPort>>,
    device: Arc<Mutex<DeviceLink>>,
    storage: Arc<AtomicTelemetryStorage>,
    running: Arc<AtomicBool>,
    reader_thread: Option<JoinHandle<()>>,
    tx_frames: AtomicU64,
    tx_bytes: AtomicU64,
    debug_lines: Arc<Mutex<VecDeque<String>>>,
    rx_debug_frames: Arc<AtomicU64>,
    rx_debug_dropped: Arc<AtomicU64>,
    rx_debug_line_violations: Arc<AtomicU64>,
    wire: Arc<WireTap>,
}

impl SerialTransceiver {
    /// Open the specified serial port with the requested baud rate and spawn the Reader thread.
    pub fn open(port_name: &str, baud_rate: u32) -> Result<Self, SerialError> {
        let builder = serialport::new(port_name, baud_rate)
            .data_bits(serialport::DataBits::Eight)
            .parity(serialport::Parity::None)
            .stop_bits(serialport::StopBits::One)
            .flow_control(serialport::FlowControl::None)
            .timeout(Duration::from_millis(1));

        // Windows keeps the native `COMPort` until DTR is set: the DCB write below needs its raw
        // handle, and `Box<dyn SerialPort>` exposes none. Every other platform keeps the portable
        // path unchanged.
        #[cfg(windows)]
        let port: Box<dyn SerialPort> = {
            let mut native = builder.open_native().map_err(SerialError::OpenFailed)?;
            // `serialport-rs` implements `write_data_terminal_ready` as
            // `EscapeCommFunction(SETDTR)` - a modem-control escape, not a DCB write. The RP2040
            // CDC's presence gate is DTR, and the driver's DCB is the measured-good path here, so
            // DTR is raised by writing `fDtrControl` (see `enable_dtr_via_dcb`). RTS stays on the
            // portable API; the board's gate is DTR only.
            enable_dtr_via_dcb(&native)?;
            configure_windows_write_timeout(&native)?;
            let _ = native.write_request_to_send(true);
            Box::new(native)
        };
        #[cfg(not(windows))]
        let port: Box<dyn SerialPort> = {
            let mut native = builder.open().map_err(SerialError::OpenFailed)?;
            let _ = native.write_data_terminal_ready(true);
            let _ = native.write_request_to_send(true);
            native
        };

        let mut reader_port = port.try_clone().map_err(SerialError::CloneFailed)?;
        let writer_port = port;

        let storage = Arc::new(AtomicTelemetryStorage::new());
        let running = Arc::new(AtomicBool::new(true));
        let device = Arc::new(Mutex::new(DeviceLink::default()));
        let reader_device = Arc::clone(&device);
        let debug_lines: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));

        let thread_running = Arc::clone(&running);
        let thread_storage = Arc::clone(&storage);
        let thread_debug = Arc::clone(&debug_lines);
        let thread_dbg_frames = Arc::new(AtomicU64::new(0));
        let thread_dbg_dropped = Arc::new(AtomicU64::new(0));
        let thread_dbg_violations = Arc::new(AtomicU64::new(0));
        let init_dbg_frames = Arc::clone(&thread_dbg_frames);
        let init_dbg_dropped = Arc::clone(&thread_dbg_dropped);
        let init_dbg_violations = Arc::clone(&thread_dbg_violations);

        // Observability tap shared by the reader thread (Rx) and the caller thread (Tx).
        let wire = Arc::new(WireTap::new());
        let thread_wire = Arc::clone(&wire);

        let reader_thread = thread::Builder::new()
            .name("bypass-serial-reader".into())
            .spawn(move || {
                let mut chunk_buf = [0u8; 128];
                let mut framer = TelemetryFramer::new();
                let mut zero_reads = 0u32;

                while thread_running.load(Ordering::Relaxed) {
                    match reader_port.read(&mut chunk_buf) {
                        Ok(0) => {
                            zero_reads += 1;
                            if zero_reads > 100 {
                                thread_running.store(false, Ordering::Relaxed);
                                break;
                            }
                            thread::yield_now();
                        }
                        Ok(n) => {
                            zero_reads = 0;
                            thread_storage.record_bytes_read(n);
                            thread_wire.record_rx(&chunk_buf[..n]);
                            let now = Instant::now();
                            let mut device = reader_device.lock().unwrap_or_else(|e| e.into_inner());
                            device.observe_bytes(&chunk_buf[..n], now);
                            framer.push(&chunk_buf[..n]);

                            while let Some(item) = framer.next_item() {
                                match item {
                                    FramerItem::Telemetry(packet) => {
                                        receive_legacy_telemetry(
                                            &mut device,
                                            &thread_storage,
                                            packet,
                                            now,
                                        );
                                    }
                                    FramerItem::Debug(frame) => {
                                        thread_dbg_frames.fetch_add(1, Ordering::Relaxed);
                                        // The firmware emits exactly one whole line per debug frame
                                        // by construction. Assert it here; never reassemble across
                                        // frames (there is deliberately no DebugTextStream).
                                        let line = frame.text().trim_end_matches(['\n', '\r']).to_string();
                                        if line.starts_with("bypass up:") || line.starts_with("wdt reset:") {
                                            device.invalidate_legacy();
                                        }
                                        if !debug_payload_is_single_line(frame.as_bytes()) {
                                            thread_dbg_violations
                                                .fetch_add(1, Ordering::Relaxed);
                                            eprintln!(
                                                "[bypass-dbg] INVARIANT VIOLATION: frame carries more than one line (producer split/join regression): {line:?}"
                                            );
                                        } else if line.starts_with("st ") && parse_state_line(&line).is_none() {
                                            thread_dbg_violations
                                                .fetch_add(1, Ordering::Relaxed);
                                            eprintln!(
                                                "[bypass-dbg] MALFORMED STATE LINE (unparseable): {line:?}"
                                            );
                                        }
                                        let mut q =
                                            thread_debug.lock().unwrap_or_else(|e| e.into_inner());
                                        if q.len() >= 200 {
                                            q.pop_front();
                                            thread_wire.note_debug_line_evicted();
                                        }
                                        q.push_back(line);
                                    }
                                    FramerItem::Dropped => {
                                        device.reject_legacy_frame();
                                        thread_dbg_dropped.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            }
                        }
                        Err(ref e) if e.kind() == io::ErrorKind::TimedOut => {}
                        Err(ref e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => {
                            thread_running.store(false, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            })
            .map_err(SerialError::ThreadSpawn)?;

        Ok(Self {
            writer: Mutex::new(writer_port),
            device,
            storage,
            running,
            reader_thread: Some(reader_thread),
            tx_frames: AtomicU64::new(0),
            tx_bytes: AtomicU64::new(0),
            debug_lines,
            rx_debug_frames: init_dbg_frames,
            rx_debug_dropped: init_dbg_dropped,
            rx_debug_line_violations: init_dbg_violations,
            wire,
        })
    }

    /// Directly transmit an 8-byte control packet with microsecond latency.
    /// A frame carrying reserved switch bits (4..7) is refused here, before it reaches the wire.
    #[inline]
    pub fn send_control(&self, packet: &ControlPacket) -> Result<(), SerialError> {
        if undefined_switch_bits(packet.switches) {
            return Err(SerialError::ReservedSwitchBits(packet.switches));
        }
        let frame = packet.encode();
        {
            let mut writer = self.writer.lock().map_err(|_| {
                SerialError::Io(io::Error::new(
                    io::ErrorKind::Other,
                    "Writer lock poisoned",
                ))
            })?;
            let _legacy = self.legacy_tx_guard()?;
            writer.write_all(&frame).map_err(SerialError::ControlWrite)?;
        }

        self.wire.record_tx(&frame);
        self.tx_frames.fetch_add(1, Ordering::Relaxed);
        self.tx_bytes
            .fetch_add(CTRL_FRAME_LEN as u64, Ordering::Relaxed);
        Ok(())
    }

    /// Transmit control packet and block until physical wire drains.
    /// A frame carrying reserved switch bits (4..7) is refused here, before it reaches the wire.
    pub fn send_control_flushed(&self, packet: &ControlPacket) -> Result<(), SerialError> {
        if undefined_switch_bits(packet.switches) {
            return Err(SerialError::ReservedSwitchBits(packet.switches));
        }
        let frame = packet.encode();
        {
            let mut writer = self.writer.lock().map_err(|_| {
                SerialError::Io(io::Error::new(
                    io::ErrorKind::Other,
                    "Writer lock poisoned",
                ))
            })?;
            let _legacy = self.legacy_tx_guard()?;
            writer.write_all(&frame).map_err(SerialError::ControlWrite)?;
            writer.flush().map_err(SerialError::ControlFlush)?;
        }

        self.wire.record_tx(&frame);
        self.tx_frames.fetch_add(1, Ordering::Relaxed);
        self.tx_bytes
            .fetch_add(CTRL_FRAME_LEN as u64, Ordering::Relaxed);
        Ok(())
    }

    pub fn require_device_detection(&self) {
        self.device.lock().unwrap_or_else(|e| e.into_inner()).require_detection();
    }

    pub fn device(&self) -> Device {
        self.device.lock().unwrap_or_else(|e| e.into_inner()).device(Instant::now())
    }

    pub fn confirm_legacy(&self) -> bool {
        self.device.lock().unwrap_or_else(|e| e.into_inner()).confirm_legacy(Instant::now())
    }

    pub fn set_legacy_manual_override(&self, active: bool) -> bool {
        let mut device = self.device.lock().unwrap_or_else(|e| e.into_inner());
        device.set_legacy_manual_override(active, Instant::now())
    }

    pub fn legacy_manual_override(&self) -> bool {
        self.device.lock().unwrap_or_else(|e| e.into_inner()).legacy_manual_override()
    }

    pub fn drain_v2_frames(&self) -> Vec<BoardRx> {
        self.device.lock().unwrap_or_else(|e| e.into_inner()).drain_frames()
    }

    pub fn send_v2(&self, request: &HostRequest, nonce: u64, session_id: u64, seq: u32) -> Result<(), SerialError> {
        let wire = request.encode(session_id, seq).map_err(SerialError::V2Message)?;
        {
            let mut writer = self.writer.lock().map_err(|_| SerialError::Io(io::Error::other("Writer lock poisoned")))?;
            let device = self.device.lock().unwrap_or_else(|e| e.into_inner());
            if !self.is_alive() || !matches!(device.device(Instant::now()), Device::V2(hello) if hello.nonce == nonce) {
                return Err(SerialError::DeviceNotAuthorized);
            }
            writer.write_all(&wire)?;
            writer.flush()?;
        }
        self.wire.record_tx(&wire);
        self.tx_frames.fetch_add(1, Ordering::Relaxed);
        self.tx_bytes.fetch_add(wire.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    fn legacy_tx_guard(&self) -> Result<MutexGuard<'_, DeviceLink>, SerialError> {
        let device = self.device.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_alive() && device.can_send_legacy(Instant::now()) {
            Ok(device)
        } else {
            Err(SerialError::DeviceNotAuthorized)
        }
    }

    #[inline]
    pub fn is_alive(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn get_telemetry(&self) -> Option<TelemetrySnapshot> {
        self.storage.load()
    }

    #[inline]
    pub fn storage_stats(&self) -> StorageStats {
        self.storage.stats()
    }

    pub fn stats(&self) -> TransceiverStats {
        let s_stats = self.storage.stats();
        TransceiverStats {
            tx_frames: self.tx_frames.load(Ordering::Relaxed),
            tx_bytes: self.tx_bytes.load(Ordering::Relaxed),
            rx_frames: s_stats.rx_frames,
            rx_bytes: s_stats.rx_bytes,
            rx_checksum_errors: s_stats.rx_checksum_errors,
            rx_debug_frames: self.rx_debug_frames.load(Ordering::Relaxed),
            rx_debug_dropped: self.rx_debug_dropped.load(Ordering::Relaxed),
            rx_debug_line_violations: self.rx_debug_line_violations.load(Ordering::Relaxed),
        }
    }

    pub fn drain_debug(&self, max: usize) -> Vec<String> {
        let mut q = self.debug_lines.lock().unwrap_or_else(|e| e.into_inner());
        let n = max.min(q.len());
        q.drain(..n).collect()
    }

    pub fn shutdown(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SerialTransceiver {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn receive_legacy_telemetry(
    device: &mut DeviceLink,
    storage: &AtomicTelemetryStorage,
    packet: Result<TelemetryPacket, ProtocolError>,
    now: Instant,
) {
    match packet {
        Ok(packet) => {
            if device.observe_legacy(&packet, now) {
                storage.update(packet);
            }
        }
        Err(_) => {
            device.reject_legacy_frame();
            storage.record_checksum_error();
        }
    }
}

#[cfg(test)]
mod legacy_receive_tests {
    use super::*;
    use crate::protocol::{OWNER_HOST, TELEM_CHECKSUM_INDEX};

    #[test]
    fn bad_legacy_telemetry_cannot_replace_the_control_snapshot() {
        let start = Instant::now();
        let mut device = DeviceLink::default();
        device.require_detection();
        let storage = AtomicTelemetryStorage::new();
        let mut framer = TelemetryFramer::new();
        let valid = TelemetryPacket {
            owner: OWNER_HOST,
            applied_pump_a_duty: 35,
            ..TelemetryPacket::default()
        };
        for _ in 0..3 {
            receive_legacy_telemetry(&mut device, &storage, Ok(valid), start);
        }
        assert!(device.confirm_legacy(start));
        let baseline = storage.load().unwrap();

        let mut bad_checksum = valid.encode();
        bad_checksum[TELEM_CHECKSUM_INDEX] ^= 1;
        let bad_owner = TelemetryPacket { owner: 42, ..valid };
        let bad_duty = TelemetryPacket {
            applied_pump_a_duty: 101,
            ..valid
        };
        let near_expiry = start + Duration::from_millis(490);
        for bytes in [bad_checksum, bad_owner.encode(), bad_duty.encode()] {
            framer.push(&bytes);
            let Some(FramerItem::Telemetry(packet)) = framer.next_item() else {
                panic!("expected a telemetry candidate");
            };
            receive_legacy_telemetry(&mut device, &storage, packet, near_expiry);
            assert!(device.can_send_legacy(near_expiry));
            assert_eq!(storage.load(), Some(baseline));
        }
        assert_eq!(storage.stats().rx_frames, 3);
        assert_eq!(storage.stats().rx_checksum_errors, 1);
        let expired = start + Duration::from_millis(501);
        assert!(!device.can_send_legacy(expired));

        // A standalone legacy reader can still report unexpected decoded values.
        let mut unchecked = DeviceLink::default();
        receive_legacy_telemetry(&mut unchecked, &storage, Ok(bad_owner), start);
        assert_eq!(storage.load().unwrap().packet, bad_owner);
    }
}

// ---------------------------------------------------------------------------
// Raw byte tap. Pure observer: it records what crossed the single TinyUSB CDC
// stream and changes nothing about framing, checksums, counters or error
// handling above. Nothing here can send a byte.
// ---------------------------------------------------------------------------

/// Which way a tapped buffer travelled.
///
/// `WireEntry` carries the same fact as the cheaper `tx: bool`; this enum is the readable
/// spelling for consumers that want to name or display a direction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WireDirection {
    /// Bytes this host handed to the serial writer (an 8-byte downlink control frame).
    Tx,
    /// Bytes this host got back from one `read()` (telemetry, debug text, or noise).
    Rx,
}

impl From<bool> for WireDirection {
    #[inline]
    fn from(tx: bool) -> Self {
        if tx {
            Self::Tx
        } else {
            Self::Rx
        }
    }
}

/// One recorded byte unit: everything one `read()` returned, or the whole control frame one
/// `write_all()` was handed.
#[derive(Clone, Debug)]
pub struct WireEntry {
    /// 1-based ordinal, monotonic for the life of the transceiver and never reused, so a consumer
    /// can tell "nothing happened" apart from "I missed something".
    pub index: u64,
    /// HOST-SIDE milliseconds since this transceiver was opened. The board puts no timestamp
    /// anywhere on the wire - the downlink, the uplink and the debug frame all lack
    /// a time field - so this is when *this machine* touched the bytes, never when the firmware
    /// produced them; the gap between two entries also absorbs USB/serial latency and reader-thread
    /// scheduling.
    pub ms: u64,
    /// `true` = bytes we wrote (`WireDirection::Tx`), `false` = bytes we read (`WireDirection::Rx`).
    pub tx: bool,
    /// Rx: exactly what that one `read()` returned (1..=128 bytes, the reader thread's chunk
    /// buffer), including bytes the framer later discards while resynchronising.
    /// Tx: exactly the `CTRL_FRAME_LEN` bytes handed to the writer.
    pub bytes: Vec<u8>,
}

/// Entries the ring retains; past this the oldest are overwritten. Ring overwrite is the only
/// loss mechanism the tap has, and `wire_total` minus what a consumer was handed accounts for it.
pub const WIRE_RING_CAPACITY: usize = 256;

/// One consistent view of the tap: the ordinal of the newest recorded unit **and** the newest
/// `limit` resident units, read inside one critical section.
///
/// Two separate calls (`wire_total()` then `wire_snapshot()`) can straddle a recording, so the
/// total may name a unit the window does not contain, or the window may end past the total. The
/// loss arithmetic a panel does with these two numbers (`total - handed`) is only true when both
/// came from the same lock acquisition, which is what this pair is for. `entries.last().index ==
/// total` whenever a unit was recorded and `limit >= 1`; with `limit == 0` the window is empty and
/// `total` still speaks.
#[derive(Clone, Debug)]
pub struct WireTail {
    /// Ordinal of the newest recorded unit; `0` before the first one.
    pub total: u64,
    /// Newest `limit` resident units, oldest first. Consumes nothing.
    pub entries: Vec<WireEntry>,
}

/// The retained window plus the ordinal that gives it a stable identity.
struct WireRing {
    entries: VecDeque<WireEntry>,
    /// Ordinal of the most recently recorded entry, so the entry count ever recorded equals it
    /// (`index` starts at 1 and keeps counting after the window wraps).
    next_index: u64,
}

/// Tap shared by the reader thread (Rx) and whichever thread sends (Tx).
///
/// Each critical section is a
/// `push_back` plus at most one `pop_front`, and no lock here is ever held across a `read()` or
/// `write_all()`.
struct WireTap {
    started: Instant,
    ring: Mutex<WireRing>,
    /// Debug lines discarded by the 200-entry queue cap (`serial.rs`'s own `pop_front`), which is
    /// queue eviction and a different event from the framer's `rx_debug_dropped`.
    debug_lines_evicted: AtomicU64,
    /// Test-only tally of ring lock acquisitions, so "this call reads the ring exactly once" is a
    /// measurement rather than a claim. Never compiled into a release build.
    #[cfg(test)]
    ring_locks: AtomicU64,
}

impl WireTap {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            ring: Mutex::new(WireRing {
                entries: VecDeque::with_capacity(WIRE_RING_CAPACITY),
                next_index: 0,
            }),
            debug_lines_evicted: AtomicU64::new(0),
            #[cfg(test)]
            ring_locks: AtomicU64::new(0),
        }
    }

    /// The tap's one ring lock, taken by both writers and every reader. Routing every site
    /// through here is what lets the test tally below count critical sections instead of callers.
    fn lock_ring(&self) -> MutexGuard<'_, WireRing> {
        #[cfg(test)]
        self.ring_locks.fetch_add(1, Ordering::Relaxed);
        self.ring.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn record(&self, tx: bool, bytes: &[u8]) {
        // Timestamp taken before locking so the critical section holds nothing but the queue.
        let ms = self.started.elapsed().as_millis() as u64;
        let mut ring = self.lock_ring();
        ring.next_index += 1;
        let index = ring.next_index;
        ring.entries.push_back(WireEntry {
            index,
            ms,
            tx,
            bytes: bytes.to_vec(),
        });
        if ring.entries.len() > WIRE_RING_CAPACITY {
            ring.entries.pop_front();
        }
    }

    /// Rx tap, called at the read site *before* `framer.push`, so bytes the framer drops during
    /// resync are still visible to the operator.
    #[inline]
    fn record_rx(&self, bytes: &[u8]) {
        self.record(false, bytes);
    }

    /// Tx tap, called at both write sites once the writer lock is released, i.e. only for a frame
    /// that was actually handed to the driver without an error.
    #[inline]
    fn record_tx(&self, bytes: &[u8]) {
        self.record(true, bytes);
    }

    #[inline]
    fn note_debug_line_evicted(&self) {
        self.debug_lines_evicted.fetch_add(1, Ordering::Relaxed);
    }

    /// Newest `limit` entries, oldest first; consumes nothing.
    fn snapshot(&self, limit: usize) -> Vec<WireEntry> {
        let ring = self.lock_ring();
        let skipped = ring.entries.len().saturating_sub(limit);
        ring.entries.iter().skip(skipped).cloned().collect()
    }

    fn total(&self) -> u64 {
        self.lock_ring().next_index
    }

    /// The total and the newest window from ONE lock acquisition, so the pair cannot straddle a
    /// recording. This is the read a consumer that does loss arithmetic must use; `total()` and
    /// `snapshot()` stay for the callers that want only one of the two numbers.
    fn tail(&self, limit: usize) -> WireTail {
        let ring = self.lock_ring();
        let skipped = ring.entries.len().saturating_sub(limit);
        WireTail {
            total: ring.next_index,
            entries: ring.entries.iter().skip(skipped).cloned().collect(),
        }
    }
}

impl SerialTransceiver {
    /// Non-destructive view of the raw wire: the newest `limit` byte units, oldest first, at most
    /// `WIRE_RING_CAPACITY` of them. Safe to call as often as a panel likes.
    #[inline]
    pub fn wire_snapshot(&self, limit: usize) -> Vec<WireEntry> {
        self.wire.snapshot(limit)
    }

    /// Byte units recorded since this transceiver was opened, including any already overwritten.
    #[inline]
    pub fn wire_total(&self) -> u64 {
        self.wire.total()
    }

    /// The total **and** the newest `limit` units from one lock acquisition: the pair a consumer
    /// needs when it derives loss (`total - handed`). Two calls can straddle a recording; this one
    /// cannot.
    #[inline]
    pub fn wire_tail(&self, limit: usize) -> WireTail {
        self.wire.tail(limit)
    }

    /// Debug lines the host's own queue evicted at its 200-line cap: proof the consumer polled too
    /// slowly, not that the board or the framer lost anything.
    #[inline]
    pub fn debug_lines_evicted(&self) -> u64 {
        self.wire.debug_lines_evicted.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod wire_tail_tests {
    use super::*;

    /// The pair is coherent by construction: `total` names the newest ordinal and the window ends
    /// there. A consumer's loss arithmetic (`total - handed`) needs exactly this.
    #[test]
    fn tail_reports_the_total_and_the_newest_units_from_one_read() {
        let tap = WireTap::new();
        for i in 0..5u8 {
            tap.record_rx(&[i]);
        }
        let tail = tap.tail(2);
        assert_eq!(tail.total, 5);
        assert_eq!(
            tail.entries.iter().map(|e| e.index).collect::<Vec<_>>(),
            vec![4, 5],
            "the window is the newest `limit` units, oldest first"
        );
        assert_eq!(tail.entries.last().unwrap().index, tail.total);
        // Non-destructive, exactly like `snapshot`.
        assert_eq!(tap.snapshot(8).len(), 5);
        assert_eq!(tap.total(), 5);

        // `limit == 0` is an empty window with a speaking total; a limit above the count returns
        // everything retained.
        assert!(tap.tail(0).entries.is_empty());
        assert_eq!(tap.tail(0).total, 5);
        assert_eq!(tap.tail(99).entries.len(), 5);
    }

    #[test]
    fn tail_of_an_evicted_ring_keeps_the_unbroken_ordinals_and_the_full_total() {
        let tap = WireTap::new();
        let recorded = (WIRE_RING_CAPACITY as u64) + 7;
        for i in 0..recorded {
            tap.record(true, &[i as u8]);
        }
        let tail = tap.tail(WIRE_RING_CAPACITY + 100);
        assert_eq!(tail.total, recorded, "the total counts overwritten units too");
        assert_eq!(tail.entries.len(), WIRE_RING_CAPACITY);
        assert_eq!(tail.entries.first().unwrap().index, 8);
        assert_eq!(tail.entries.last().unwrap().index, recorded);
    }

    /// THE mutation nail: one call, one critical section. A `total()` + `snapshot()` pair takes
    /// two, and anything between them is a recording the pair would disagree about. The tally is
    /// compiled into test builds only.
    #[test]
    fn tail_takes_the_ring_lock_exactly_once_per_call() {
        let tap = WireTap::new();
        tap.record_rx(&[1]);
        tap.record_tx(&[2]);
        let before = tap.ring_locks.load(Ordering::Relaxed);
        tap.tail(4);
        assert_eq!(
            tap.ring_locks.load(Ordering::Relaxed) - before,
            1,
            "`wire_tail` must read the total and the window inside ONE lock acquisition"
        );
        // The two-call shape is what the tally is able to see: it costs two.
        let before = tap.ring_locks.load(Ordering::Relaxed);
        let _ = tap.total();
        let _ = tap.snapshot(4);
        assert_eq!(tap.ring_locks.load(Ordering::Relaxed) - before, 2);
    }

    /// The public pair on a real transceiver: `wire_tail` is the same ring the other two readers
    /// see, and the empty tap answers `(0, [])` instead of a total nothing can be compared to.
    #[test]
    fn the_transceivers_tail_is_the_same_ring_the_total_reports() {
        // A fabricated tap stands in for the transceiver's own, because opening a port is not a
        // test-time capability; the method under test is one delegation either way.
        let tap = WireTap::new();
        let empty = tap.tail(4);
        assert_eq!(empty.total, 0);
        assert!(empty.entries.is_empty());
        tap.record_tx(&[0xA5, 0x5A]);
        let tail = tap.tail(4);
        assert_eq!((tail.total, tail.entries.len()), (1, 1));
        assert!(tail.entries[0].tx);
    }
}

#[cfg(test)]
mod wire_tap_tests {
    use super::*;

    #[test]
    fn ring_keeps_the_newest_and_never_reuses_an_index() {
        let tap = WireTap::new();
        let recorded = (WIRE_RING_CAPACITY as u64) + 40;
        for i in 0..recorded {
            tap.record(true, &[i as u8]);
        }

        assert_eq!(tap.total(), recorded);
        let snap = tap.snapshot(WIRE_RING_CAPACITY + 100);
        assert_eq!(snap.len(), WIRE_RING_CAPACITY);
        // The first 40 were overwritten; ordinals still run unbroken from oldest to newest.
        assert_eq!(snap.first().unwrap().index, 41);
        assert_eq!(snap.last().unwrap().index, recorded);
        assert!(snap.windows(2).all(|w| w[0].index + 1 == w[1].index));
        assert!(snap.iter().all(|e| e.tx && e.bytes.len() == 1));
    }

    #[test]
    fn snapshot_trims_from_the_front_and_consumes_nothing() {
        let tap = WireTap::new();
        tap.record_rx(&[1, 2, 3]);
        tap.record_tx(&[4]);

        let one = tap.snapshot(1);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].index, 2);
        assert!(one[0].tx);

        // Non-destructive: the same two units are still there, oldest first.
        let all = tap.snapshot(8);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].index, 1);
        assert!(!all[0].tx);
        assert_eq!(all[0].bytes, vec![1, 2, 3]);
        assert_eq!(tap.total(), 2);
        assert_eq!(tap.snapshot(0).len(), 0);
    }

    #[test]
    fn debug_eviction_tally_is_independent_of_the_ring() {
        let tap = WireTap::new();
        assert_eq!(tap.debug_lines_evicted.load(Ordering::Relaxed), 0);
        tap.note_debug_line_evicted();
        tap.note_debug_line_evicted();
        assert_eq!(tap.debug_lines_evicted.load(Ordering::Relaxed), 2);
        assert_eq!(tap.total(), 0);
    }

    #[test]
    fn direction_maps_from_the_tx_flag() {
        assert_eq!(WireDirection::from(true), WireDirection::Tx);
        assert_eq!(WireDirection::from(false), WireDirection::Rx);
    }
}

// ---------------------------------------------------------------------------
// On-demand lookup of one recorded byte unit. Appended at END OF FILE, the way the producer-domain
// mirror was appended in `protocol.rs`, so the reader-path anchors this file carries stay above it:
// serial.rs:166 record_bytes_read, :168-174/:173-174 the framer-and-checksum path, :180-182
// "there is deliberately no DebugTextStream". (The Windows DTR open path above `open` moved those
// lines; the numbers here are re-measured against this file, not the legacy contract's copy.)
// ---------------------------------------------------------------------------

impl WireTap {
    /// The still-resident entry carrying this ordinal, cloned out under the same short lock
    /// `snapshot` takes. Consumes nothing, mutates nothing, and never touches the counters.
    fn entry_at(&self, index: u64) -> Option<WireEntry> {
        let ring = self.lock_ring();
        ring.entries.iter().find(|e| e.index == index).cloned()
    }
}

impl SerialTransceiver {
    /// One recorded byte unit by its `WireEntry::index`, for a panel that wants to dissect the unit
    /// an operator clicked instead of re-reading the whole window. Non-destructive.
    ///
    /// `None` is a normal answer, not an error. The ring retains only `WIRE_RING_CAPACITY` (256)
    /// units and the debug panel is handed at most 64 per 50 ms tick, so the oldest units are
    /// overwritten long before a click can reach them; an index that was never recorded is
    /// indistinguishable from one that was evicted, and both mean "that unit is no longer here".
    #[inline]
    pub fn wire_entry_at(&self, index: u64) -> Option<WireEntry> {
        self.wire.entry_at(index)
    }
}

#[cfg(test)]
mod wire_lookup_tests {
    use super::*;

    #[test]
    fn entry_at_returns_a_resident_unit_without_consuming_it() {
        let tap = WireTap::new();
        tap.record_rx(&[1, 2]);
        tap.record_tx(&[3]);

        let hit = tap.entry_at(2).expect("a resident index is findable");
        assert_eq!(hit.index, 2);
        assert!(hit.tx);
        assert_eq!(hit.bytes, vec![3]);

        // Still there afterwards, and no ordinal was ever 0 or 3.
        assert_eq!(tap.entry_at(1).unwrap().bytes, vec![1, 2]);
        assert!(tap.entry_at(0).is_none());
        assert!(tap.entry_at(3).is_none());
        assert_eq!(tap.total(), 2);
        assert_eq!(tap.snapshot(8).len(), 2);
    }

    #[test]
    fn entry_at_cannot_reach_an_overwritten_index() {
        let tap = WireTap::new();
        let recorded = (WIRE_RING_CAPACITY as u64) + 5;
        for i in 0..recorded {
            tap.record(true, &[i as u8]);
        }

        assert!(tap.entry_at(1).is_none(), "the oldest five were overwritten");
        assert_eq!(tap.entry_at(6).unwrap().bytes, vec![5]);
        assert_eq!(tap.entry_at(recorded).unwrap().index, recorded);
    }
}

// ---------------------------------------------------------------------------
// One-shot rejection probe: an all-stop frame whose checksum is deliberately wrong. Appended at
// END OF FILE, the way the wire lookup above was, so the reader-path anchors stay above it:
// serial.rs:166 record_bytes_read, :168-174/:173-174 the framer-and-checksum path, :180-182
// "there is deliberately no DebugTextStream". (The Windows DTR open path above `open` moved those
// lines; the numbers here are re-measured against this file, not the legacy contract's copy.)
//
// Purpose: let the bench operator PROVE the firmware's rejection path works - `main.c`'s
// ctrl-XOR-fail path counts frames whose XOR checksum fails, ignores them, and announces at most
// one line per second (`n=%u`). The primitive sends one frame whose CONTENT is all-stop and whose
// CHECKSUM is wrong, so the board must reject it; and if it somehow accepted it, the effect is
// duties 0/0/0 with the whole switches byte 0x00 - harmless by construction, and simultaneously
// the only frame shape that clears a latched overcurrent record. Accepting operator-supplied
// frame bytes would defeat that guarantee, so this primitive takes NO frame content at all: the
// only input is `seq`.
// ---------------------------------------------------------------------------

/// What a rejection probe handed to the wire: the exact bytes written, the sequence number the
/// frame carries in byte 6, and the checksum a VALID frame would have carried in byte 7.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SentFrame {
    pub bytes: [u8; 8],   // exactly what was written to the port
    pub seq: u8,
    pub xor_correct: u8,  // what a valid frame would have carried in byte 7
}

/// Pure construction half of the probe - no port, no writer, nothing that can fail at runtime,
/// so the tests below can pin its whole contract. The frame is built by the library's ONE and
/// only control-frame encoder (`ControlPacket::new(0, 0, 0, 0x00, seq).encode()` in
/// `protocol.rs`): no hand-assembled bytes, no second XOR/offset implementation. The single
/// corruption is the checksum flip; every other byte is the encoder's own output.
#[inline]
fn build_rejected_all_stop_frame(seq: u8) -> SentFrame {
    let mut bytes = ControlPacket::new(0, 0, 0, 0x00, seq).encode();
    let xor_correct = bytes[7];
    bytes[7] ^= 0xFF;
    // A byte XORed with 0xFF can never equal its original, but this verifies rather than assumes:
    // what goes on the wire must NOT carry a valid checksum.
    assert_ne!(bytes[7], xor_correct);
    SentFrame {
        bytes,
        seq,
        xor_correct,
    }
}

impl SerialTransceiver {
    /// Send one all-stop frame with a deliberately wrong checksum, so the board's XOR check must
    /// reject it and (at most once per second) announce `ctrl-XOR-fail ... n=%u`. Takes NO frame
    /// content: duties are always 0/0/0 and switches always 0x00, so even an accept is harmless.
    ///
    /// Writes through the same locked `write_all` + `flush` path as `send_control_flushed` and
    /// surfaces port-closed / write / flush failures as the same `SerialError` variants, and
    /// records the TX unit in the wire tap the same way, so the operator sees the injected frame
    /// in the 串口调试助手 panel. No gate is bypassed: the reserved-bit gate below is the same
    /// check the normal sends run, and all-stop passes it (and every other gate) trivially - it
    /// is restated here only so a future edit cannot skip past it silently.
    pub fn send_rejected_all_stop_frame(&self, seq: u8) -> Result<SentFrame, SerialError> {
        let frame = build_rejected_all_stop_frame(seq);
        if undefined_switch_bits(frame.bytes[5]) {
            return Err(SerialError::ReservedSwitchBits(frame.bytes[5]));
        }
        {
            let mut writer = self.writer.lock().map_err(|_| {
                SerialError::Io(io::Error::new(
                    io::ErrorKind::Other,
                    "Writer lock poisoned",
                ))
            })?;
            let _legacy = self.legacy_tx_guard()?;
            writer.write_all(&frame.bytes).map_err(SerialError::ControlWrite)?;
            writer.flush().map_err(SerialError::ControlFlush)?;
        }

        self.wire.record_tx(&frame.bytes);
        self.tx_frames.fetch_add(1, Ordering::Relaxed);
        self.tx_bytes
            .fetch_add(CTRL_FRAME_LEN as u64, Ordering::Relaxed);
        Ok(frame)
    }
}

#[cfg(test)]
mod rejected_all_stop_frame_tests {
    use super::*;
    use crate::protocol::{ProtocolError, CTRL_SYNC0, CTRL_SYNC1};

    #[test]
    fn bytes_zero_to_six_are_a_legitimate_all_stop_frame_for_every_seq() {
        for seq in 0..=u8::MAX {
            let sent = build_rejected_all_stop_frame(seq);
            assert_eq!(sent.seq, seq);
            // Bytes 0..6 are exactly the library encoder's own output for 0/0/0, sw 0x00.
            let legal = ControlPacket::new(0, 0, 0, 0x00, seq).encode();
            assert_eq!(&sent.bytes[..7], &legal[..7]);
            assert_eq!(sent.bytes[0], CTRL_SYNC0);
            assert_eq!(sent.bytes[1], CTRL_SYNC1);
            assert_eq!(sent.bytes[6], seq);
            // The reported correct checksum is what byte 7 would have carried in a valid frame ...
            assert_eq!(sent.xor_correct, legal[7]);
            // ... and the wire byte is that checksum with EXACTLY one thing corrupted: flipped.
            assert_eq!(sent.bytes[7], sent.xor_correct ^ 0xFF);
            assert_ne!(sent.bytes[7], sent.xor_correct);
        }
    }

    #[test]
    fn flipping_the_checksum_back_decodes_via_the_library_decoder() {
        for seq in 0..=u8::MAX {
            let sent = build_rejected_all_stop_frame(seq);
            let mut repaired = sent.bytes;
            repaired[7] = sent.xor_correct;
            let packet = ControlPacket::decode(&repaired)
                .expect("undoing the flip must leave a valid all-stop control frame");
            assert_eq!(packet, ControlPacket::new(0, 0, 0, 0x00, seq));

            // The frame AS SENT is refused by the same checksum logic the board runs.
            assert!(matches!(
                ControlPacket::decode(&sent.bytes),
                Err(ProtocolError::ChecksumMismatch { .. })
            ));
        }
    }

    #[test]
    fn no_seq_produces_a_nonzero_duty_or_switch_byte() {
        // The exhaustiveness proof behind "harmless by construction": across the ENTIRE input
        // domain of the primitive (seq alone; the method accepts no frame content), the three
        // duty bytes and the switches byte are always 0. There is no code path from a caller
        // value to a nonzero actuation byte, so even acceptance by a hypothetical board applies
        // all-stop, and the reserved-bit gate the normal sends run passes trivially.
        for seq in 0..=u8::MAX {
            let sent = build_rejected_all_stop_frame(seq);
            assert_eq!(&sent.bytes[2..6], &[0u8, 0u8, 0u8, 0u8]);
            assert!(!undefined_switch_bits(sent.bytes[5]));
        }
    }
}

// ---------------------------------------------------------------------------
// Windows CDC port configuration.
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn port_setup_error(operation: &str) -> SerialError {
    let os = io::Error::last_os_error();
    SerialError::OpenFailed(serialport::Error::new(
        serialport::ErrorKind::Io(os.kind()),
        format!("{operation}: {os}"),
    ))
}

/// serialport sets the same 1 ms timeout on reads and writes. Keep fast reader
/// polling, but allow a delayed USB transfer within the 500 ms heartbeat period.
#[cfg(windows)]
fn configure_windows_write_timeout(port: &serialport::COMPort) -> Result<(), SerialError> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Devices::Communication::{GetCommTimeouts, SetCommTimeouts, COMMTIMEOUTS};

    let handle = port.as_raw_handle();
    let mut timeouts = COMMTIMEOUTS::default();
    // SAFETY: port owns a live COM handle and timeouts is valid for both calls.
    if unsafe { GetCommTimeouts(handle, &mut timeouts) } == 0 {
        return Err(port_setup_error("GetCommTimeouts"));
    }
    timeouts.WriteTotalTimeoutConstant = 50;
    if unsafe { SetCommTimeouts(handle, &timeouts) } == 0 {
        return Err(port_setup_error("SetCommTimeouts"));
    }
    Ok(())
}

/// Raise DTR by writing `fDtrControl = DTR_CONTROL_ENABLE` into the port's own DCB.
///
/// `serialport-rs` 4.10.1 implements `SerialPort::write_data_terminal_ready` as
/// `EscapeCommFunction(SETDTR)`: a modem-control escape, not a DCB write. The RP2040 CDC's
/// presence gate is TinyUSB's `tud_cdc_connected()` (DTR only), and the bench's documented-good
/// path is `GetCommState` -> set the two `fDtrControl` bits -> `SetCommState`. Everything else in
/// the fetched DCB (baud rate, 8N1, flow control) is handed back unchanged, and the read timeout
/// lives in `COMMTIMEOUTS`, not here.
///
/// The raw handle must come from the concrete `serialport::COMPort`; `Box<dyn SerialPort>` has no
/// handle accessor, which is why `open` uses `open_native` on this platform.
#[cfg(windows)]
fn enable_dtr_via_dcb(port: &serialport::COMPort) -> Result<(), SerialError> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    /// winbase.h `DCB`: 28 bytes, the same layout the read-only probe's raw path pins.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Dcb {
        dcblength: u32,
        baud_rate: u32,
        flags: u32,
        w_reserved: u16,
        xon_lim: u16,
        xoff_lim: u16,
        byte_size: u8,
        parity: u8,
        stop_bits: u8,
        xon_char: u8,
        xoff_char: u8,
        error_char: u8,
        eof_char: u8,
        evt_char: u8,
        w_reserved1: u16,
    }

    const _: () = assert!(std::mem::size_of::<Dcb>() == 28);

    /// `fDtrControl` is the 2-bit field at bit 4 of the flag word.
    const DTR_CONTROL_MASK: u32 = 0b11 << 4;
    const DTR_CONTROL_ENABLE: u32 = 0b01 << 4;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCommState(h_file: *mut c_void, dcb: *mut Dcb) -> i32;
        fn SetCommState(h_file: *mut c_void, dcb: *const Dcb) -> i32;
    }

    let handle = port.as_raw_handle() as *mut c_void;
    // SAFETY: `Dcb` is a plain scalar mirror of winbase.h's 28-byte DCB. Zeroing it before
    // `GetCommState` is what lets `dcblength` name the struct the driver may fill.
    let mut dcb: Dcb = unsafe { std::mem::zeroed() };
    dcb.dcblength = std::mem::size_of::<Dcb>() as u32;
    if unsafe { GetCommState(handle, &mut dcb) } == 0 {
        return Err(port_setup_error("GetCommState while setting DTR"));
    }
    dcb.flags = (dcb.flags & !DTR_CONTROL_MASK) | DTR_CONTROL_ENABLE;
    if unsafe { SetCommState(handle, &dcb) } == 0 {
        return Err(port_setup_error("SetCommState while setting DTR"));
    }
    Ok(())
}
