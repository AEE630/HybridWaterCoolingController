//! High-level, ultra-lean client API for Hybrid Water Cooling Controller.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use crate::device::{BoardRx, Device};
use crate::protocol::v2::message::HostRequest;
use crate::protocol::{ControlPacket, TelemetryPacket};
use crate::serial::{SentFrame, SerialError, SerialTransceiver, TransceiverStats, WireEntry, WireTail};
use crate::telemetry::TelemetrySnapshot;

#[derive(Debug)]
pub enum BypassError {
    Serial(SerialError),
    Timeout,
}

impl std::fmt::Display for BypassError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Serial(e) => write!(f, "Serial error: {e}"),
            Self::Timeout => write!(f, "Operation timed out"),
        }
    }
}

impl std::error::Error for BypassError {}

impl From<SerialError> for BypassError {
    fn from(e: SerialError) -> Self {
        Self::Serial(e)
    }
}

/// Lean, high-performance bypass client.
pub struct BypassClient {
    transceiver: SerialTransceiver,
    seq: AtomicU8,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UsbIdentity {
    vid: u16,
    pid: u16,
    serial: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PortLookupError {
    Enumeration,
    Missing,
    Ambiguous,
}

impl UsbIdentity {
    pub fn for_port(port: &str) -> Option<Self> {
        let ports = serialport::available_ports().ok()?;
        let info = ports.into_iter().find(|info| info.port_name.eq_ignore_ascii_case(port))?;
        Self::from_port_type(info.port_type)
    }

    fn from_port_type(port_type: serialport::SerialPortType) -> Option<Self> {
        let serialport::SerialPortType::UsbPort(info) = port_type else { return None; };
        let serial = info.serial_number.filter(|serial| !serial.trim().is_empty())?;
        Some(Self { vid: info.vid, pid: info.pid, serial })
    }

    /// COM assignments may change after re-enumeration. Resolve only a
    /// unique interface reporting the same USB serial identity.
    pub fn current_port(&self) -> Option<String> {
        self.resolve_port().ok()
    }

    pub fn resolve_port(&self) -> Result<String, PortLookupError> {
        let ports = serialport::available_ports().map_err(|_| PortLookupError::Enumeration)?;
        self.unique_port(ports)
    }

    fn unique_port(&self, ports: Vec<serialport::SerialPortInfo>) -> Result<String, PortLookupError> {
        let mut matching = ports.into_iter().filter_map(|info| {
            (Self::from_port_type(info.port_type).as_ref() == Some(self)).then_some(info.port_name)
        });
        let port = matching.next().ok_or(PortLookupError::Missing)?;
        if matching.next().is_some() {
            return Err(PortLookupError::Ambiguous);
        }
        Ok(port)
    }
}

impl BypassClient {
    /// Open the client on the given serial port and baud rate.
    pub fn open(port: &str, baud_rate: u32) -> Result<Self, BypassError> {
        let transceiver = SerialTransceiver::open(port, baud_rate)?;
        Ok(Self {
            transceiver,
            seq: AtomicU8::new(0),
        })
    }

    /// List all serial ports detected on the system.
    pub fn list_ports() -> Result<Vec<String>, BypassError> {
        let ports = serialport::available_ports()
            .map_err(|e| BypassError::Serial(SerialError::OpenFailed(e)))?;
        Ok(ports.into_iter().map(|p| p.port_name).collect())
    }

    /// Require read-only device discovery and an explicit confirmation before legacy traffic.
    pub fn require_device_detection(&self) {
        self.transceiver.require_device_detection();
    }

    pub fn device(&self) -> Device {
        self.transceiver.device()
    }

    pub fn confirm_legacy(&self) -> bool {
        self.transceiver.confirm_legacy()
    }

    pub fn set_legacy_manual_override(&self, active: bool) -> bool {
        self.transceiver.set_legacy_manual_override(active)
    }

    pub fn legacy_manual_override(&self) -> bool {
        self.transceiver.legacy_manual_override()
    }

    pub fn drain_v2_frames(&self) -> Vec<BoardRx> {
        self.transceiver.drain_v2_frames()
    }

    pub fn send_v2(&self, request: &HostRequest, nonce: u64, session_id: u64, seq: u32) -> Result<(), BypassError> {
        self.transceiver.send_v2(request, nonce, session_id, seq)?;
        Ok(())
    }

    /// Directly send a pre-constructed `ControlPacket`.
    #[inline]
    pub fn send_control(&self, packet: &ControlPacket) -> Result<(), BypassError> {
        self.transceiver.send_control(packet)?;
        Ok(())
    }

    /// Send a `ControlPacket` and block until the driver has drained it onto the wire.
    #[inline]
    pub fn send_control_flushed(&self, packet: &ControlPacket) -> Result<(), BypassError> {
        self.transceiver.send_control_flushed(packet)?;
        Ok(())
    }

    /// Convenience method to set duties and switches with auto-incrementing sequence number.
    pub fn set_duty(
        &self,
        pump_a: u8,
        pump_b: u8,
        fan: u8,
        switches: u8,
    ) -> Result<u8, BypassError> {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let packet = ControlPacket::new(pump_a, pump_b, fan, switches, seq);
        self.send_control(&packet)?;
        Ok(seq)
    }

    /// Non-blocking, zero-lock read of the latest telemetry snapshot.
    #[inline]
    pub fn get_telemetry(&self) -> Option<TelemetrySnapshot> {
        self.transceiver.get_telemetry()
    }

    #[inline]
    pub fn link_alive(&self) -> bool {
        self.transceiver.is_alive()
    }

    #[inline]
    pub fn get_latest_packet(&self) -> Option<TelemetryPacket> {
        self.get_telemetry().map(|s| s.packet)
    }

    /// Wait for a newer telemetry snapshot than the baseline frame index, with timeout.
    pub fn wait_for_telemetry_after(
        &self,
        baseline_frame: u64,
        timeout: Duration,
    ) -> Result<TelemetrySnapshot, BypassError> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if let Some(snap) = self.get_telemetry() {
                if snap.frame_index > baseline_frame {
                    return Ok(snap);
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Err(BypassError::Timeout)
    }

    /// Wait for the first telemetry snapshot, with timeout.
    pub fn wait_for_telemetry(&self, timeout: Duration) -> Result<TelemetrySnapshot, BypassError> {
        self.wait_for_telemetry_after(0, timeout)
    }

    #[inline]
    pub fn stats(&self) -> TransceiverStats {
        self.transceiver.stats()
    }

    #[inline]
    pub fn drain_debug(&self, max: usize) -> Vec<String> {
        self.transceiver.drain_debug(max)
    }

    /// Newest `limit` raw byte units off the wire, oldest first. Non-destructive, so a panel may
    /// poll it as often as it likes.
    #[inline]
    pub fn wire_snapshot(&self, limit: usize) -> Vec<WireEntry> {
        self.transceiver.wire_snapshot(limit)
    }

    /// One recorded raw byte unit by its `WireEntry::index`, non-destructive. `None` is the normal
    /// answer when the ring (256 units) has already overwritten it, as well as for an index that
    /// was never recorded - it is not an error.
    #[inline]
    pub fn wire_entry_at(&self, index: u64) -> Option<WireEntry> {
        self.transceiver.wire_entry_at(index)
    }

    /// Raw byte units recorded since this port was opened, including any the ring overwrote.
    #[inline]
    pub fn wire_total(&self) -> u64 {
        self.transceiver.wire_total()
    }

    /// The total **and** the newest `limit` units from one lock acquisition. A consumer that
    /// derives ring loss must use this: `wire_total()` followed by `wire_snapshot()` can straddle
    /// a recording, and the two numbers would then disagree about the same moment.
    #[inline]
    pub fn wire_tail(&self, limit: usize) -> WireTail {
        self.transceiver.wire_tail(limit)
    }

    /// Debug lines the host queue evicted at its 200-line cap (polling too slowly, not corruption).
    #[inline]
    pub fn debug_lines_evicted(&self) -> u64 {
        self.transceiver.debug_lines_evicted()
    }

    /// Send one all-stop frame (duties 0/0/0, switches 0x00) whose checksum is deliberately
    /// wrong, so the board must reject it: this proves the firmware's XOR-fail path without
    /// creating any new way to actuate a load. The primitive accepts no frame content - `seq`
    /// is the only input - and even an accept would apply all-stop. See the `serial` module for
    /// the construction and the harmless-by-construction argument.
    #[inline]
    pub fn send_rejected_all_stop_frame(&self, seq: u8) -> Result<SentFrame, BypassError> {
        Ok(self.transceiver.send_rejected_all_stop_frame(seq)?)
    }
}

#[test]
fn usb_lookup_requires_exactly_one_matching_identity_across_port_changes() {
    use serialport::{SerialPortInfo, SerialPortType, UsbPortInfo};
    let usb = UsbIdentity { vid: 1, pid: 2, serial: "board".into() };
    let port = |name: &str, serial: &str| SerialPortInfo {
        port_name: name.to_owned(),
        port_type: SerialPortType::UsbPort(UsbPortInfo {
            vid: 1, pid: 2, serial_number: Some(serial.into()),
            manufacturer: None, product: None,
        }),
    };
    assert_eq!(usb.unique_port(vec![port("COM3", "other")]), Err(PortLookupError::Missing));
    assert_eq!(usb.unique_port(vec![port("COM9", "board")]).unwrap(), "COM9");
    assert_eq!(usb.unique_port(vec![port("COM9", "board"), port("COM3", "board")]),
               Err(PortLookupError::Ambiguous));
}
