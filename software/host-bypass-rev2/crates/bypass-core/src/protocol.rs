//! Binary protocol implementation for Hybrid Water Cooling Controller bypass.
//!
//! Protocol specifications:
//! - Downlink Control Frame: PC -> RP2040, fixed 8 bytes
//!   Byte 0: 0xA5 (SYNC0)
//!   Byte 1: 0x5A (SYNC1)
//!   Byte 2: pump_a_duty (u8, 0..100)
//!   Byte 3: pump_b_duty (u8, 0..100)
//!   Byte 4: fan_duty (u8, 0..100)
//!   Byte 5: switches (u8) bit0: Pump A, bit1: Pump B, bit2: Fan,
//!           bit3: SWITCH_OC_SELFTEST (one-shot overcurrent guard self-test injection),
//!           bit4..7: reserved - a frame carrying any of them is disqualified (never masked)
//!   Byte 6: seq (u8)
//!   Byte 7: chksum (u8, Byte 0..6 XOR)
//!
//! - Uplink Telemetry Frame: RP2040 -> PC, fixed 24 bytes (50 Hz)
//!   Byte 0: 0x5A (SYNC0)
//!   Byte 1: 0xA5 (SYNC1)
//!   Byte 2..3: t_water_in (i16, little-endian, 0.1 °C)
//!   Byte 4..5: t_water_out (i16, little-endian, 0.1 °C)
//!   Byte 6..7: t_ambient (i16, little-endian, 0.1 °C)
//!   Byte 8..9: rpm_pump_a (u16, little-endian, RPM)
//!   Byte 10..11: rpm_pump_b (u16, little-endian, RPM)
//!   Byte 12..13: rpm_fan (u16, little-endian, RPM)
//!   Byte 14..15: flow_lpm (u16, little-endian, 0.01 L/min)
//!   Byte 16..17: current_ma (i16, little-endian, mA)
//!   Byte 18: status_flags (u8) - bit map UNCHANGED by this frame growth; bit6 is BYPASS_STATUS_SPARE
//!           on the firmware (never written, reads 0); not a free bit - set = unknown generation here
//!   Byte 19: owner (u8) - who holds the outputs. 0 = idle, 1 = host, 2 = failsafe (OWNER_*)
//!   Byte 20: applied_pump_a_duty (u8, percent 0..=100) - the duty the PUMP A DRIVER IS RUNNING,
//!           read back off `hw_actuators_get_duties()`. Deliberately NOT the echo of downlink byte 2:
//!           the board stores its own applied value, including on the two paths no command triggers
//!           (host-loss fallback 20/20/10 and the overcurrent trip 0/0/0), so this byte is allowed to
//!           contradict what this host believes it sent. Bytes 21 and 22 are the same for pump B and
//!           the fan. "Applied", never "measured": the board has no per-channel sense point, so
//!           nothing here proves a load is turning.
//!   Byte 23: chksum (u8, XOR of Byte 0..22 - `TELEM_CHECKSUM_INDEX` and its span are both derived
//!           from `TELEM_FRAME_LEN`, because a literal index is how this class of break recurs)
//!
//! Cross-version hazard, stated instead of hidden, and stated as what a length mismatch does TODAY:
//! this decoder accepts one length only, `TELEM_FRAME_LEN` = 24, and there is no fallback to a
//! shorter layout and there must not be one - silently accepting both is how a generation mismatch
//! gets reported as a healthy board. The two directions do NOT fail alike:
//! - 24-byte host against a 21-byte board (the previous generation): the framer aligns on a real
//!   `5A A5`, then reads 24 bytes, so the window is one whole old frame plus the NEXT frame's first
//!   three bytes. A valid 21-byte frame XORs to 0 over its own length, so what this host expects
//!   collapses to the sync pair it swallowed from the NEXT frame, `0x5A ^ 0xA5 = 0xFF`, and what it
//!   compares is that frame's THIRD byte - `t_water_in`'s low byte. Acceptance is arithmetic, not luck:
//!   essentially nothing decodes unless the inlet temperature parks that low byte at 0xFF
//!   (25.5 °C, 51.1 °C, ...), and on such a stream the accepted "frame" is two spliced ones whose
//!   readback bytes are its predecessor's checksum plus the sync pair - 255 / 90 / 165, outside the
//!   0..=100 stated above, which is why
//!   [`TelemetryPacket::applied_duties_outside_domain`] exists instead of a clamp. Both arms are
//!   executed, not asserted in prose: `a_spliced_window_off_a_21_byte_board_can_decode_and_reads_255_90_165`
//!   and `the_usual_case_off_a_21_byte_board_is_a_checksum_error_not_a_frame`.
//! - 21-byte host against this 24-byte board: that host hashes 0..19 and compares byte 20, which is
//!   now the pump A duty, so it accepts whenever the two coincide - a slow crawl of frames whose
//!   twenty fields are each genuinely correct, minus three bytes it never learned to ask for.
//! Either way the observable is `rx_checksum_errors` against `rx_frames`, NOT a clean zero: the old
//! documentation of this file ("every single frame fails, `rx_frames` stays at 0") is retired
//! because it only holds for the 20-vs-21 pair this module used to have. Both figures above are
//! framing arithmetic from a model, not bench measurement - a real board is still owed. The rule
//! does not change: update every host first, then flash this firmware, never one host at a time.
//! The 8-byte downlink is untouched and is what keeps the mismatch a blindness rather than an
//! inability (all-stop and latch clear still travel).

use std::fmt;

pub mod v2;

pub const CTRL_SYNC0: u8 = 0xA5;
pub const CTRL_SYNC1: u8 = 0x5A;
pub const CTRL_FRAME_LEN: usize = 8;
/// Index of the downlink checksum byte, DERIVED from [`CTRL_FRAME_LEN`] rather than written as a
/// literal: the checksum is always the LAST byte of a fixed frame, so there is exactly one place
/// that number is computed (owner ruling F, same rule as [`TELEM_CHECKSUM_INDEX`]).
pub const CTRL_CHECKSUM_INDEX: usize = CTRL_FRAME_LEN - 1;

pub const TELEM_SYNC0: u8 = 0x5A;
pub const TELEM_SYNC1: u8 = 0xA5;
/// Length of one uplink telemetry frame. 20 bytes originally, 21 once `owner` was added at offset
/// 19, and **24** since the three applied-duty readback bytes joined at offsets 20/21/22, which
/// moved `chksum` to the last byte (`TELEM_CHECKSUM_INDEX`). The authority for that layout is
/// `Firmware.rp2040.bypass/include/bypass_proto.h`: its `BYPASS_TELEM_FRAME_LEN 24u` and its
/// per-field `_Static_assert(offsetof(...))` pins, not a host-side preference.
/// Every encode, decode and framer path derives its span from this constant - the framer's
/// "telemetry candidate" bound below is `TELEM_FRAME_LEN` bytes buffered, so nothing hard-codes a
/// length. See the cross-version hazard note in this module's header for what a mismatch does.
pub const TELEM_FRAME_LEN: usize = 24;
/// Index of the uplink checksum byte, DERIVED from [`TELEM_FRAME_LEN`]. This is the one place the
/// "checksum is the last byte" rule is written down: `encode` stores at it and hashes
/// `0..TELEM_CHECKSUM_INDEX`, `decode` compares against it and hashes the same range, and the
/// framer's candidate window is `TELEM_FRAME_LEN` bytes. Growing the frame therefore moves the
/// span and the index together, which is the whole point - a hard-coded `buf[20]` / `buf[0..20]`
/// pair silently keeps hashing the old span after the frame grows, and the resulting lie is a
/// cross-generation acceptance bug rather than a build failure.
pub const TELEM_CHECKSUM_INDEX: usize = TELEM_FRAME_LEN - 1;
/// The duty domain **as the wire states it**: one `uint8` percent, 0..=100. Host of
/// `BYPASS_TELEM_DUTY_MAX_PERCENT` in `bypass_proto.h`, which is tied to the driver's own ceiling
/// `ACTUATOR_DUTY_MAX_PERCENT` by a `_Static_assert` in `main.c`.
///
/// This is a statement about the field, not a guarantee about a received frame. The board clamps
/// before it stores (`hw_actuators_apply()`), so a legal producer cannot emit 101; a host reading a
/// frame from a board of another generation can and does (the module header's mismatch arithmetic
/// gives a 21 B spliced window as 255 / 90 / 165 — predecessor's checksum, `0x5A`, `0xA5`).
/// Use [`TelemetryPacket::applied_duties_outside_domain`] rather than rendering it as a percent.
pub const TELEM_DUTY_MAX_PERCENT: u8 = 100;

/// Debug frames share the uplink stream and the same 0x5A sync, and are told apart by the
/// second byte: `5A A6 | len | len ASCII bytes | xor(0..len+2)`.
pub const DBG_SYNC1: u8 = 0xA6;

pub const SWITCH_PUMP_A: u8 = 0x01;
pub const SWITCH_PUMP_B: u8 = 0x02;
pub const SWITCH_FAN: u8 = 0x04;
/// bit3: one-shot overcurrent-guard self-test injection. Legitimate to send, but it is a request,
/// not an actuator, and the firmware's uplink `sw=` echo never carries it.
pub const SWITCH_OC_SELFTEST: u8 = 0x08;
/// The three bits the firmware will actually actuate (bit0..2).
pub const SWITCH_HOST_MASK: u8 = SWITCH_PUMP_A | SWITCH_PUMP_B | SWITCH_FAN;
/// bit4..7: reserved. A downlink frame carrying any of them is disqualified, never silently masked.
pub const SWITCH_RESERVED_MASK: u8 = 0xF0;

pub const STATUS_AHT_OK: u8 = 0x01;
/// Also the only sensor the firmware's overcurrent guard depends on: it is armed while `s_ina_valid` (= this bit on-wire), `s_ina_configured` and a fresh `s_ocp_last_ok_ms` hold - this bit is necessary, not sufficient.
pub const STATUS_INA_OK: u8 = 0x02;
pub const STATUS_ADC_OK: u8 = 0x04;
pub const STATUS_SW_PUMP_A: u8 = 0x08;
pub const STATUS_SW_PUMP_B: u8 = 0x10;
pub const STATUS_SW_FAN: u8 = 0x20;
pub const STATUS_OC_LATCHED: u8 = 0x80;

/// Uplink byte 19 (`owner`) value domain: who holds the outputs right now, as the board itself
/// decides it. This byte is the 50 Hz twin of the 1 Hz `st own=` debug token - the very same three
/// tokens, `idle` / `host` / `fs` (see [`TelemetryPacket::owner_name`] and [`parse_state_line`],
/// which refuses any other token) - so a host that previously had to read `own=` off the debug
/// stream can now see the same fact in every telemetry frame. A value outside these three is
/// undefined: it is reported, never reinterpreted. See [`TelemetryPacket::is_known_owner`].
pub const OWNER_IDLE: u8 = 0;
/// The board is obeying the host: live control lease and host-shaped commands.
pub const OWNER_HOST: u8 = 1;
/// The board is in its own host-loss fallback (duties 20/20/10 with `sw=0x07`).
pub const OWNER_FAILSAFE: u8 = 2;

pub const DBG_MAXLINE: usize = 96;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolError {
    BadSync(u8, u8),
    ChecksumMismatch { expected: u8, actual: u8 },
    IncompleteFrame,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadSync(b0, b1) => write!(f, "Invalid sync header: [0x{b0:02X}, 0x{b1:02X}]"),
            Self::ChecksumMismatch { expected, actual } => {
                write!(
                    f,
                    "Checksum mismatch: expected 0x{expected:02X}, got 0x{actual:02X}"
                )
            }
            Self::IncompleteFrame => write!(f, "Incomplete frame buffer"),
        }
    }
}

/// True when any reserved switch bit (4..7) is set. Such a frame must never reach the wire: the
/// board ignores those bits for actuation yet compares the whole `switches` byte for the all-stop /
/// latch-clear decision, so a host that let them through would report success for a command that
/// does nothing and could never clear a real fault record. Callers refuse it before encoding.
pub fn undefined_switch_bits(switches: u8) -> bool {
    (switches & SWITCH_RESERVED_MASK) != 0
}

impl std::error::Error for ProtocolError {}

/// Downlink control frame sent from PC to RP2040 (fixed 8 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlPacket {
    pub pump_a_duty: u8,
    pub pump_b_duty: u8,
    pub fan_duty: u8,
    pub switches: u8,
    pub seq: u8,
}

impl Default for ControlPacket {
    /// The safe default is every duty at 0 and every switch de-energised (`switches = 0x00`).
    /// A default value of this type must never mean "all loads energised": that was a footgun
    /// where an uninitialised or forgotten frame commanded full pump/fan power. All-stop (0/0/0
    /// and the whole switches byte == 0x00) is also the only frame the firmware accepts to clear
    /// a latched overcurrent record.
    fn default() -> Self {
        Self {
            pump_a_duty: 0,
            pump_b_duty: 0,
            fan_duty: 0,
            switches: 0,
            seq: 0,
        }
    }
}

impl ControlPacket {
    pub fn new(pump_a_duty: u8, pump_b_duty: u8, fan_duty: u8, switches: u8, seq: u8) -> Self {
        Self {
            pump_a_duty: pump_a_duty.min(100),
            pump_b_duty: pump_b_duty.min(100),
            fan_duty: fan_duty.min(100),
            switches,
            seq,
        }
    }

    #[inline]
    pub fn is_pump_a_enabled(&self) -> bool {
        (self.switches & SWITCH_PUMP_A) != 0
    }

    #[inline]
    pub fn is_pump_b_enabled(&self) -> bool {
        (self.switches & SWITCH_PUMP_B) != 0
    }

    #[inline]
    pub fn is_fan_enabled(&self) -> bool {
        (self.switches & SWITCH_FAN) != 0
    }

    /// Encode into fixed 8-byte buffer.
    pub fn encode(&self) -> [u8; CTRL_FRAME_LEN] {
        let mut buf = [0u8; CTRL_FRAME_LEN];
        buf[0] = CTRL_SYNC0;
        buf[1] = CTRL_SYNC1;
        buf[2] = self.pump_a_duty;
        buf[3] = self.pump_b_duty;
        buf[4] = self.fan_duty;
        buf[5] = self.switches;
        buf[6] = self.seq;

        // XOR checksum over every byte before the checksum slot, written into that slot. Both
        // numbers come from [`CTRL_CHECKSUM_INDEX`], i.e. from `CTRL_FRAME_LEN`.
        buf[CTRL_CHECKSUM_INDEX] = buf[0..CTRL_CHECKSUM_INDEX].iter().fold(0u8, |acc, &b| acc ^ b);
        buf
    }

    /// Decode from 8-byte slice.
    pub fn decode(buf: &[u8]) -> Result<Self, ProtocolError> {
        if buf.len() < CTRL_FRAME_LEN {
            return Err(ProtocolError::IncompleteFrame);
        }

        if buf[0] != CTRL_SYNC0 || buf[1] != CTRL_SYNC1 {
            return Err(ProtocolError::BadSync(buf[0], buf[1]));
        }

        let expected_chk = buf[0..CTRL_CHECKSUM_INDEX].iter().fold(0u8, |acc, &b| acc ^ b);
        if buf[CTRL_CHECKSUM_INDEX] != expected_chk {
            return Err(ProtocolError::ChecksumMismatch {
                expected: expected_chk,
                actual: buf[CTRL_CHECKSUM_INDEX],
            });
        }

        Ok(Self {
            pump_a_duty: buf[2],
            pump_b_duty: buf[3],
            fan_duty: buf[4],
            switches: buf[5],
            seq: buf[6],
        })
    }
}

/// Uplink telemetry frame received from RP2040 (fixed [`TELEM_FRAME_LEN`] bytes).
///
/// Fields are declared in byte order, and the three readback bytes are named exactly as
/// `bypass_telemetry_frame_t` names them, so a reader can line this struct up against the firmware
/// header without translating.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TelemetryPacket {
    pub t_water_in: i16,  // 0.1 °C
    pub t_water_out: i16, // 0.1 °C
    pub t_ambient: i16,   // 0.1 °C
    pub rpm_pump_a: u16,  // RPM
    pub rpm_pump_b: u16,  // RPM
    pub rpm_fan: u16,     // RPM
    pub flow_lpm: u16,    // 0.01 L/min
    pub current_ma: i16,  // mA
    pub status_flags: u8,
    /// Byte 19: who holds the outputs - [`OWNER_IDLE`], [`OWNER_HOST`] or [`OWNER_FAILSAFE`].
    /// Kept raw on purpose: an undefined value must stay visible, not be clamped into a legal one.
    pub owner: u8,
    /// Byte 20: the percent the pump A **driver is running** (0..=
    /// [`TELEM_DUTY_MAX_PERCENT`]), read back by the firmware from `hw_actuators_get_duties()`.
    /// This is NOT the echo of downlink byte 2: the board writes it from its own stored duty, on
    /// paths no command triggers (host-loss fallback 20/20/10, overcurrent trip 0/0/0), so it is
    /// allowed to disagree with whatever this host last sent. A host-side decode of this byte is
    /// the board's own account of its driver state; it is still not a measurement of anything
    /// (no per-channel sense point exists on this board).
    pub applied_pump_a_duty: u8,
    /// Byte 21: applied pump B duty, same domain, same source, same non-echo caveat as
    /// [`TelemetryPacket::applied_pump_a_duty`].
    pub applied_pump_b_duty: u8,
    /// Byte 22: applied fan duty, same domain, same source, same non-echo caveat as
    /// [`TelemetryPacket::applied_pump_a_duty`].
    pub applied_fan_duty: u8,
}

impl TelemetryPacket {
    #[inline]
    pub fn water_in_c(&self) -> f32 {
        self.t_water_in as f32 / 10.0
    }

    #[inline]
    pub fn water_out_c(&self) -> f32 {
        self.t_water_out as f32 / 10.0
    }

    #[inline]
    pub fn ambient_c(&self) -> f32 {
        self.t_ambient as f32 / 10.0
    }

    #[inline]
    pub fn delta_t(&self) -> f32 {
        self.water_out_c() - self.water_in_c()
    }

    #[inline]
    pub fn flow_rate_lpm(&self) -> f32 {
        self.flow_lpm as f32 / 100.0
    }

    #[inline]
    pub fn current_a(&self) -> f32 {
        self.current_ma as f32 / 1000.0
    }

    #[inline]
    pub fn is_aht_ok(&self) -> bool {
        (self.status_flags & STATUS_AHT_OK) != 0
    }

    #[inline]
    pub fn is_ina_ok(&self) -> bool {
        (self.status_flags & STATUS_INA_OK) != 0
    }

    #[inline]
    pub fn is_adc_ok(&self) -> bool {
        (self.status_flags & STATUS_ADC_OK) != 0
    }

    /// Whether the firmware's overcurrent guard can act on `current_ma` right now. On the board it is
    /// armed while `s_ina_valid`, `s_ina_configured` and a fresh `s_ocp_last_ok_ms` hold; only the first is on-wire.
    /// When this is false, `current_ma` is NOT a live measurement: it is the last valid reading kept
    /// across the sensor fault, and any value displayed without this flag can mislead.
    #[inline]
    pub fn is_ocp_armed(&self) -> bool {
        self.is_ina_ok()
    }

    /// COMMAND ECHO, not measured energisation. Status bit3 is the board echoing the latched host
    /// command byte (`hw_actuators_get_switches()` is `return s_switches;`), NOT a readback of the
    /// GPIO pin or of any duty. The level the driver holds is a different field from a different
    /// source - [`TelemetryPacket::applied_pump_a_duty`] (byte 20) - so this bit says WHO the board
    /// accepted, never AT WHAT DUTY. Do not present this as proof that Pump A is physically running.
    #[inline]
    pub fn switch_echo_a(&self) -> bool {
        (self.status_flags & STATUS_SW_PUMP_A) != 0
    }

    /// COMMAND ECHO, not measured energisation. See [`TelemetryPacket::switch_echo_a`].
    #[inline]
    pub fn switch_echo_b(&self) -> bool {
        (self.status_flags & STATUS_SW_PUMP_B) != 0
    }

    /// COMMAND ECHO, not measured energisation. See [`TelemetryPacket::switch_echo_a`].
    #[inline]
    pub fn switch_echo_fan(&self) -> bool {
        (self.status_flags & STATUS_SW_FAN) != 0
    }

    #[inline]
    pub fn is_oc_latched(&self) -> bool {
        (self.status_flags & STATUS_OC_LATCHED) != 0
    }

    /// Encode into a fixed [`TELEM_FRAME_LEN`]-byte buffer, byte for byte in the order
    /// `bypass_telemetry_frame_t` declares.
    pub fn encode(&self) -> [u8; TELEM_FRAME_LEN] {
        let mut buf = [0u8; TELEM_FRAME_LEN];
        buf[0] = TELEM_SYNC0;
        buf[1] = TELEM_SYNC1;

        buf[2..4].copy_from_slice(&self.t_water_in.to_le_bytes());
        buf[4..6].copy_from_slice(&self.t_water_out.to_le_bytes());
        buf[6..8].copy_from_slice(&self.t_ambient.to_le_bytes());
        buf[8..10].copy_from_slice(&self.rpm_pump_a.to_le_bytes());
        buf[10..12].copy_from_slice(&self.rpm_pump_b.to_le_bytes());
        buf[12..14].copy_from_slice(&self.rpm_fan.to_le_bytes());
        buf[14..16].copy_from_slice(&self.flow_lpm.to_le_bytes());
        buf[16..18].copy_from_slice(&self.current_ma.to_le_bytes());
        buf[18] = self.status_flags;
        buf[19] = self.owner;
        // The applied-duty readback, in wire order. Explicit stores, never an OR and never copied
        // from a `ControlPacket`: this host can only write what it decoded, which is why a mock or
        // a test can put 255 here without pretending the board clamps it.
        buf[20] = self.applied_pump_a_duty;
        buf[21] = self.applied_pump_b_duty;
        buf[22] = self.applied_fan_duty;

        // XOR checksum over every byte before the checksum slot, written into that slot. The span
        // and the index are both [`TELEM_CHECKSUM_INDEX`], i.e. both derived from
        // `TELEM_FRAME_LEN`, mirroring the firmware's
        // `bypass_calc_xor_checksum(&frame, BYPASS_TELEM_FRAME_LEN - 1)`: every payload byte the
        // board sends is covered, so a byte flipped in transit cannot decode.
        buf[TELEM_CHECKSUM_INDEX] =
            buf[0..TELEM_CHECKSUM_INDEX].iter().fold(0u8, |acc, &b| acc ^ b);
        buf
    }

    /// Decode from a slice of exactly [`TELEM_FRAME_LEN`] bytes (longer slices are read at fixed
    /// offsets, shorter ones are refused as `IncompleteFrame`).
    ///
    /// The checksum spans `0..TELEM_CHECKSUM_INDEX` and is read at [`TELEM_CHECKSUM_INDEX`], both
    /// derived from the frame length. A board of an older, shorter generation therefore fails here
    /// on essentially every frame rather than decoding with stale fields: see the cross-version
    /// hazard note in this module's header for what the mismatch actually costs, which is NOT the
    /// same shape in both directions.
    pub fn decode(buf: &[u8]) -> Result<Self, ProtocolError> {
        if buf.len() < TELEM_FRAME_LEN {
            return Err(ProtocolError::IncompleteFrame);
        }

        if buf[0] != TELEM_SYNC0 || buf[1] != TELEM_SYNC1 {
            return Err(ProtocolError::BadSync(buf[0], buf[1]));
        }

        let expected_chk = buf[0..TELEM_CHECKSUM_INDEX].iter().fold(0u8, |acc, &b| acc ^ b);
        if buf[TELEM_CHECKSUM_INDEX] != expected_chk {
            return Err(ProtocolError::ChecksumMismatch {
                expected: expected_chk,
                actual: buf[TELEM_CHECKSUM_INDEX],
            });
        }

        let t_water_in = i16::from_le_bytes([buf[2], buf[3]]);
        let t_water_out = i16::from_le_bytes([buf[4], buf[5]]);
        let t_ambient = i16::from_le_bytes([buf[6], buf[7]]);
        let rpm_pump_a = u16::from_le_bytes([buf[8], buf[9]]);
        let rpm_pump_b = u16::from_le_bytes([buf[10], buf[11]]);
        let rpm_fan = u16::from_le_bytes([buf[12], buf[13]]);
        let flow_lpm = u16::from_le_bytes([buf[14], buf[15]]);
        let current_ma = i16::from_le_bytes([buf[16], buf[17]]);
        let status_flags = buf[18];
        let owner = buf[19];

        Ok(Self {
            t_water_in,
            t_water_out,
            t_ambient,
            rpm_pump_a,
            rpm_pump_b,
            rpm_fan,
            flow_lpm,
            current_ma,
            status_flags,
            owner,
            // Bytes 20/21/22, carried verbatim. Nothing here clamps them into 0..=100, masks them,
            // or substitutes the command this host believes it sent: a readback that cannot disagree
            // with the command is not a readback.
            applied_pump_a_duty: buf[20],
            applied_pump_b_duty: buf[21],
            applied_fan_duty: buf[22],
        })
    }
}

/// A decoded debug line frame: length-prefixed ASCII string sharing the CDC stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugFrame {
    pub text: [u8; DBG_MAXLINE],
    pub len: usize,
}

impl DebugFrame {
    pub fn as_bytes(&self) -> &[u8] {
        &self.text[..self.len]
    }

    pub fn text(&self) -> &str {
        std::str::from_utf8(&self.text[..self.len]).unwrap_or("<invalid utf-8>")
    }

    /// The firmware guarantees exactly one whole line per debug frame by construction
    /// (`BYPASS_DBG_MAXLINE` is both the print-buffer size and the frame data width, so a line is
    /// never split across frames). This asserts that invariant on the host: after stripping at most
    /// one trailing newline (and an optional CR before it), the payload must contain no further
    /// CR/LF. A frame failing this means the producer regressed to cross-frame splitting - the host
    /// must report it loudly and must NOT try to reassemble it (there is deliberately no
    /// `DebugTextStream`).
    pub fn is_single_line(&self) -> bool {
        debug_payload_is_single_line(self.as_bytes())
    }
}

/// Free-function form of [`DebugFrame::is_single_line`] so the reader thread can assert on the raw
/// payload without constructing a frame. See that method for the contract this encodes.
pub fn debug_payload_is_single_line(payload: &[u8]) -> bool {
    let mut p = payload;
    if let Some(&last) = p.last() {
        if last == b'\n' {
            p = &p[..p.len() - 1];
        }
        if let Some(&before) = p.last() {
            if before == b'\r' {
                p = &p[..p.len() - 1];
            }
        }
    }
    !p.contains(&b'\n') && !p.contains(&b'\r')
}

/// Result of demuxing one frame from the incoming byte stream.
#[derive(Debug, PartialEq, Eq)]
pub enum FramerItem {
    Telemetry(Result<TelemetryPacket, ProtocolError>),
    Debug(DebugFrame),
    Dropped,
}

/// Streaming framer that handles byte fragmentation and sync recovery.
pub struct TelemetryFramer {
    buf: Vec<u8>,
}

impl Default for TelemetryFramer {
    fn default() -> Self {
        Self::new()
    }
}

impl TelemetryFramer {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(256),
        }
    }

    #[inline]
    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    pub fn next_item(&mut self) -> Option<FramerItem> {
        while self.buf.len() >= 2 {
            let start = self
                .buf
                .windows(2)
                .position(|w| w[0] == TELEM_SYNC0 && (w[1] == TELEM_SYNC1 || w[1] == DBG_SYNC1));

            match start {
                Some(0) => {}
                Some(idx) => {
                    self.buf.drain(..idx);
                }
                None => {
                    if self.buf.last() == Some(&TELEM_SYNC0) {
                        self.buf.drain(..self.buf.len() - 1);
                    } else {
                        self.buf.clear();
                    }
                    return None;
                }
            }

            if self.buf[1] == DBG_SYNC1 {
                if self.buf.len() < 3 {
                    return None;
                }
                let dlen = self.buf[2] as usize;
                let total = 3 + dlen + 1;
                if dlen == 0 || dlen > DBG_MAXLINE {
                    self.buf.drain(..1);
                    return Some(FramerItem::Dropped);
                }
                if self.buf.len() < total {
                    return None;
                }
                let expected = self.buf[..total - 1].iter().fold(0u8, |acc, &b| acc ^ b);
                let actual = self.buf[total - 1];
                if expected != actual {
                    self.buf.drain(..1);
                    return Some(FramerItem::Dropped);
                }
                let mut frame = DebugFrame {
                    text: [0u8; DBG_MAXLINE],
                    len: dlen,
                };
                frame.text[..dlen].copy_from_slice(&self.buf[3..3 + dlen]);
                self.buf.drain(..total);
                return Some(FramerItem::Debug(frame));
            }

            // Telemetry candidate = TELEM_FRAME_LEN bytes buffered: the wait bound, the slice width
            // and (through `decode`) the checksum index and span all derive from the one constant,
            // so growing the frame 20 -> 21 -> 24 cannot leave this framer with a stale hard-coded
            // number. A shorter board is not rejected here as "too short": the window simply
            // straddles two frames and the XOR decides, which is the cross-version arithmetic in
            // this module's header.
            if self.buf.len() < TELEM_FRAME_LEN {
                return None;
            }

            let candidate = &self.buf[..TELEM_FRAME_LEN];
            match TelemetryPacket::decode(candidate) {
                Ok(packet) => {
                    self.buf.drain(..TELEM_FRAME_LEN);
                    return Some(FramerItem::Telemetry(Ok(packet)));
                }
                Err(e) => {
                    self.buf.drain(..1);
                    return Some(FramerItem::Telemetry(Err(e)));
                }
            }
        }

        None
    }

    pub fn next_packet(&mut self) -> Option<Result<TelemetryPacket, ProtocolError>> {
        while let Some(item) = self.next_item() {
            match item {
                FramerItem::Telemetry(res) => return Some(res),
                FramerItem::Debug(_) | FramerItem::Dropped => continue,
            }
        }
        None
    }

    #[inline]
    pub fn clear(&mut self) {
        self.buf.clear();
    }
}

/// Parsed fields of a 1 Hz state line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateLine {
    pub owner: String,
    pub ocp: u8,
    pub arm: u8,
    pub pa: u8,
    pub pb: u8,
    pub fn_duty: u8,
    pub sw: u8,
    pub cur: i16,
}

pub fn parse_state_line(text: &str) -> Option<StateLine> {
    let mut s = text;
    if let Some(stripped) = s.strip_suffix('\n') {
        s = stripped;
    }
    if let Some(stripped) = s.strip_suffix('\r') {
        s = stripped;
    }
    if !s.starts_with("st ") {
        return None;
    }
    let parts: Vec<&str> = s.split(' ').collect();
    if parts.len() != 9 || parts[0] != "st" {
        return None;
    }

    let keys = ["own", "ocp", "arm", "pa", "pb", "fn", "sw", "cur"];
    let mut vals = [("", ""); 8];
    for (i, expected_key) in keys.iter().enumerate() {
        let token = parts[i + 1];
        let mut sub = token.split('=');
        let k = sub.next()?;
        let v = sub.next()?;
        if sub.next().is_some() || k != *expected_key || v.is_empty() {
            return None;
        }
        vals[i] = (k, v);
    }

    let owner = vals[0].1;
    if owner != "idle" && owner != "host" && owner != "fs" {
        return None;
    }

    let parse_u8 = |val_str: &str, limit: u8| -> Option<u8> {
        if !val_str.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let n: u64 = val_str.parse().ok()?;
        if n > limit as u64 {
            None
        } else {
            Some(n as u8)
        }
    };

    let ocp = parse_u8(vals[1].1, 1)?;
    let arm = parse_u8(vals[2].1, 1)?;
    let pa = parse_u8(vals[3].1, 255)?;
    let pb = parse_u8(vals[4].1, 255)?;
    let fn_duty = parse_u8(vals[5].1, 255)?;
    let sw = parse_u8(vals[6].1, 255)?;

    let cur_str = vals[7].1;
    let cur = if let Some(neg_digits) = cur_str.strip_prefix('-') {
        if neg_digits.is_empty() || !neg_digits.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let n: i64 = neg_digits.parse().ok()?;
        if -n < i16::MIN as i64 {
            return None;
        }
        (-n) as i16
    } else {
        if !cur_str.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let n: i64 = cur_str.parse().ok()?;
        if n > i16::MAX as i64 {
            return None;
        }
        n as i16
    };

    Some(StateLine {
        owner: owner.to_string(),
        ocp,
        arm,
        pa,
        pb,
        fn_duty,
        sw,
        cur,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_control_packet_roundtrip() {
        let pkt = ControlPacket::new(80, 85, 100, SWITCH_PUMP_A | SWITCH_FAN, 42);
        let encoded = pkt.encode();
        assert_eq!(encoded[0], CTRL_SYNC0);
        assert_eq!(encoded[1], CTRL_SYNC1);
        assert_eq!(encoded[2], 80);
        assert_eq!(encoded[3], 85);
        assert_eq!(encoded[4], 100);
        assert_eq!(encoded[5], 0x05);
        assert_eq!(encoded[6], 42);

        let xor = encoded[0..7].iter().fold(0u8, |acc, &b| acc ^ b);
        assert_eq!(encoded[7], xor);

        let decoded = ControlPacket::decode(&encoded).expect("Decode should succeed");
        assert_eq!(decoded, pkt);
        assert!(decoded.is_pump_a_enabled());
        assert!(!decoded.is_pump_b_enabled());
        assert!(decoded.is_fan_enabled());
    }

    #[test]
    fn test_control_packet_checksum_fail() {
        let pkt = ControlPacket::new(50, 50, 50, 0x07, 1);
        let mut encoded = pkt.encode();
        encoded[7] ^= 0xFF;
        assert!(matches!(
            ControlPacket::decode(&encoded),
            Err(ProtocolError::ChecksumMismatch { .. })
        ));
    }

    #[test]
    fn test_telemetry_packet_roundtrip() {
        let telem = TelemetryPacket {
            t_water_in: 250,
            t_water_out: 285,
            t_ambient: -15,
            rpm_pump_a: 3200,
            rpm_pump_b: 3150,
            rpm_fan: 1450,
            flow_lpm: 215,
            current_ma: 1250,
            status_flags: 0x03,
            owner: OWNER_HOST,
            // Deliberately DIFFERENT from the duty this host would have commanded on the downlink:
            // this is the failsafe level set, and the round trip must carry it, not overwrite it.
            applied_pump_a_duty: 20,
            applied_pump_b_duty: 20,
            applied_fan_duty: 10,
        };

        let encoded = telem.encode();
        assert_eq!(encoded.len(), TELEM_FRAME_LEN);
        assert_eq!(encoded[0], TELEM_SYNC0);
        assert_eq!(encoded[1], TELEM_SYNC1);
        assert_eq!(encoded[19], OWNER_HOST, "owner lives at byte 19");

        let xor = encoded[0..TELEM_CHECKSUM_INDEX]
            .iter()
            .fold(0u8, |acc, &b| acc ^ b);
        assert_eq!(encoded[TELEM_CHECKSUM_INDEX], xor);

        let decoded = TelemetryPacket::decode(&encoded).expect("Decode should succeed");
        assert_eq!(decoded, telem);
        assert_eq!(decoded.applied_pump_a_duty, 20, "byte 20 is the pump A readback");
        assert_eq!(decoded.applied_pump_b_duty, 20, "byte 21 is the pump B readback");
        assert_eq!(decoded.applied_fan_duty, 10, "byte 22 is the fan readback");
        assert_eq!(decoded.applied_duties_outside_domain(), Vec::<String>::new());
        assert!((decoded.water_in_c() - 25.0).abs() < 1e-4);
        assert!((decoded.water_out_c() - 28.5).abs() < 1e-4);
        assert!((decoded.ambient_c() - (-1.5)).abs() < 1e-4);
        assert!((decoded.delta_t() - 3.5).abs() < 1e-4);
        assert!((decoded.flow_rate_lpm() - 2.15).abs() < 1e-4);
        assert!((decoded.current_a() - 1.25).abs() < 1e-4);
        assert!(decoded.is_aht_ok());
        assert!(decoded.is_ina_ok());
        assert!(!decoded.is_adc_ok());
        assert_eq!(decoded.owner, OWNER_HOST);
        assert!(decoded.is_host_owned());
    }

    /// 05 §3.3.2 / §6.1 V18: the wire word is the only flow fact the host owns. These are
    /// the operator-visible boundaries (0.00 / 0.05 / 0.10 / … / 20.00 L/min) plus the field
    /// maximum; decoding must stay a pure `/100` and never a calibrated/decayed value.
    #[test]
    fn flow_boundary_words_decode_as_raw_hundredths_without_a_scale_drift() {
        for (word, lpm) in [
            (0u16, 0.00f32),
            (5, 0.05),
            (10, 0.10),
            (20, 0.20),
            (25, 0.25),
            (50, 0.50),
            (100, 1.00),
            (200, 2.00),
            (500, 5.00),
            (1_000, 10.00),
            (2_000, 20.00),
            (u16::MAX, 655.35),
        ] {
            let packet = TelemetryPacket {
                flow_lpm: word,
                ..TelemetryPacket::default()
            };
            let encoded = packet.encode();
            assert_eq!(
                &encoded[14..16],
                &word.to_le_bytes(),
                "flow lives at byte 14..15 little-endian"
            );
            let decoded = TelemetryPacket::decode(&encoded).expect("Decode should succeed");
            assert_eq!(decoded.flow_lpm, word);
            assert!(
                (decoded.flow_rate_lpm() - lpm).abs() < 1e-4,
                "{word} decodes to {} not {lpm}",
                decoded.flow_rate_lpm()
            );
        }
    }

    #[test]
    fn test_overcurrent_latch_bit() {
        let mut telem = TelemetryPacket::default();
        telem.status_flags = STATUS_OC_LATCHED;
        let decoded = TelemetryPacket::decode(&telem.encode()).expect("Decode should succeed");
        assert!(decoded.is_oc_latched());
        assert!(!decoded.is_adc_ok());
        assert!(!decoded.is_aht_ok());
        assert!(!decoded.is_ina_ok());
    }

    #[test]
    fn test_parse_state_line() {
        let text = "st own=host ocp=0 arm=1 pa=50 pb=50 fn=50 sw=7 cur=1250\n";
        let parsed = parse_state_line(text).expect("State line must parse");
        assert_eq!(parsed.owner, "host");
        assert_eq!(parsed.ocp, 0);
        assert_eq!(parsed.arm, 1);
        assert_eq!(parsed.pa, 50);
        assert_eq!(parsed.pb, 50);
        assert_eq!(parsed.fn_duty, 50);
        assert_eq!(parsed.sw, 7);
        assert_eq!(parsed.cur, 1250);
    }

    #[test]
    fn test_control_packet_default_is_all_off() {
        // S6: the default value of the type must never mean "all loads energised".
        let d = ControlPacket::default();
        assert_eq!(d.pump_a_duty, 0);
        assert_eq!(d.pump_b_duty, 0);
        assert_eq!(d.fan_duty, 0);
        assert_eq!(d.switches, 0x00);
        assert!(!d.is_pump_a_enabled());
        assert!(!d.is_pump_b_enabled());
        assert!(!d.is_fan_enabled());
    }

    #[test]
    fn test_undefined_switch_bits_flags_only_reserved() {
        // S5: bit4..7 are reserved-and-refused; bit0..3 (incl. the OCP self-test) are sendable.
        for sw in 0u16..=0x0F {
            assert!(!undefined_switch_bits(sw as u8), "0x{sw:02X} must be sendable");
        }
        for sw in 0x10u16..=0xFF {
            assert!(undefined_switch_bits(sw as u8), "0x{sw:02X} carries a reserved bit");
        }
        assert!(!undefined_switch_bits(SWITCH_HOST_MASK));
        assert!(!undefined_switch_bits(SWITCH_OC_SELFTEST));
        assert!(undefined_switch_bits(SWITCH_RESERVED_MASK));
    }

    #[test]
    fn worst_case_state_line_fits_host_and_producer_ceiling() {
        // Three ceilings that must never be conflated. BYPASS_DBG_MAXLINE = 80 is the board's debug
        // frame data width AND print-buffer size (bypass_dbg.h:42); BYPASS_DBG_STATE_MAXLINE = 61 is
        // the FIRMWARE's worst case for one state line, forced newline included (bypass_dbg.h:67).
        const FIRMWARE_DBG_MAXLINE: usize = 80;
        const FIRMWARE_STATE_MAXLINE: usize = 61;

        // 63 is NOT a firmware number. It is this host's own wider accept bound for one state line,
        // taken from bypass_client.py's worst_case_state_line(), which sizes pa/pb/fn/sw with the
        // ceilings of the C types the firmware prints (%u of a uint8_t = 255) because a host that
        // stops parsing when a producer widens a field goes blind on an upgrade. Below it is
        // re-derived from that same field arithmetic instead of being trusted as a literal.
        const FIXED_TEXT_CHARS: usize = 38; // "st " "own=" " ocp=" " arm=" " pa=" " pb=" " fn=" " sw=" " cur="
        const HOST_VALUE_CHARS: usize = 4 + 1 + 1 + 3 + 3 + 3 + 3 + 6; // host/1/1/255/255/255/255/-32768
        const HOST_STATE_MAXLINE: usize = FIXED_TEXT_CHARS + HOST_VALUE_CHARS + 1;
        assert_eq!(
            HOST_STATE_MAXLINE, 63,
            "the host's advertised state-line bound no longer follows from the field widths \
             the host parser actually accepts"
        );

        // The producer's own arithmetic, re-derived the way bypass_dbg.h:67 states it: the same
        // fixed text, but duties are clamped to 0..100 (hw_actuators.c) and sw is masked to 0..7
        // (bypass_proto.h:72-74) before the board can store or echo either, so sw is ONE digit - and
        // then the single newline bypass_dbg_printf() forces.
        const FIRMWARE_VALUE_CHARS: usize = 4 + 1 + 1 + 3 + 3 + 3 + 1 + 6; // host/1/1/100/100/100/7/-32768
        const FIRMWARE_EMITTABLE_CHARS: usize = FIXED_TEXT_CHARS + FIRMWARE_VALUE_CHARS;
        assert_eq!(
            FIRMWARE_EMITTABLE_CHARS + 1,
            FIRMWARE_STATE_MAXLINE,
            "BYPASS_DBG_STATE_MAXLINE (61) is no longer what the format string actually emits \
             - the header's arithmetic and this mirror have diverged"
        );

        // Build the longest state line the firmware can emit: every field at its widest legal value
        // (owner "host"/"idle" = 4 chars, duties at 100, sw bounded to 0..7, cur at i16::MIN).
        let worst = "st own=host ocp=1 arm=1 pa=100 pb=100 fn=100 sw=7 cur=-32768";
        assert!(
            parse_state_line(worst).is_some(),
            "worst-case line must parse"
        );
        assert_eq!(
            worst.len(),
            FIRMWARE_EMITTABLE_CHARS,
            "the widest line the firmware can print is not what this test builds: the format \
             string in main.c changed and neither the header nor this mirror was re-derived"
        );
        let with_newline = worst.len() + 1; // producer forces a trailing newline

        // The producer must be able to queue one whole line per frame.
        assert!(
            with_newline <= FIRMWARE_DBG_MAXLINE,
            "worst-case state line ({with_newline} B incl newline) exceeds the producer buffer"
        );
        // Mirrors the _Static_assert at bypass_dbg.h:69 - both are firmware-internal, so this one
        // only fires when the firmware's own pair diverges.
        assert!(FIRMWARE_STATE_MAXLINE <= FIRMWARE_DBG_MAXLINE);

        // THE FALSIFIABLE ONE. Everything above compared two host-side numbers and could never
        // fail; this one tests the producer's ceiling against the widest line the producer can
        // actually emit. Shrink BYPASS_DBG_STATE_MAXLINE below 61 in bypass_dbg.h:67 (or widen the
        // format in main.c) and this assert fires here, on the host, before the board splits a line
        // across two debug frames and the HIL sees a fragment.
        assert!(
            with_newline <= FIRMWARE_STATE_MAXLINE,
            "the firmware's own state-line ceiling ({FIRMWARE_STATE_MAXLINE} B) no longer covers \
             the widest line it can emit ({with_newline} B incl newline): bypass_dbg.h:67 shrank, \
             or main.c's format grew"
        );

        // The host accept ceiling (DBG_MAXLINE = 96) must be at least as wide as the producer's,
        // so no whole line the board can emit is dropped as malformed by the framer.
        assert!(
            FIRMWARE_DBG_MAXLINE <= DBG_MAXLINE,
            "host ceiling {DBG_MAXLINE} would drop a {FIRMWARE_DBG_MAXLINE}-byte producer frame"
        );
        assert!(with_newline <= DBG_MAXLINE);

        // The host's accept bound must stay at or above the producer's emit bound: the host being
        // WIDER than the producer is the adjudicated design (forward compatibility), so the
        // producer outgrowing the host is the only direction that may not happen.
        assert!(
            FIRMWARE_STATE_MAXLINE <= HOST_STATE_MAXLINE,
            "producer state-line worst case {FIRMWARE_STATE_MAXLINE} exceeds the host's own \
             accept bound {HOST_STATE_MAXLINE} - the host would go blind on a line the board \
             legally emits"
        );

        // And the host's own bound still has to fit one host frame, or the widest line the host is
        // willing to parse is a line the framer would drop.
        assert!(
            HOST_STATE_MAXLINE <= DBG_MAXLINE,
            "host state-line bound {HOST_STATE_MAXLINE} no longer fits the host accept ceiling \
             {DBG_MAXLINE}"
        );
    }

    #[test]
    fn test_debug_payload_single_line_invariant() {
        // One whole line per frame, optionally terminated by a single newline / CRLF.
        assert!(debug_payload_is_single_line(b"st own=host cur=1250"));
        assert!(debug_payload_is_single_line(b"st own=host cur=1250\n"));
        assert!(debug_payload_is_single_line(b"st own=host cur=1250\r\n"));
        assert!(debug_payload_is_single_line(b""));
        // Interior newline / CR means the producer split a line across frames (or merged two):
        // the host must flag it, never silently rejoin it.
        assert!(!debug_payload_is_single_line(b"line1\nline2"));
        assert!(!debug_payload_is_single_line(b"a\nb\n"));
        assert!(!debug_payload_is_single_line(b"carriage\rreturn"));
    }
}

// ---------------------------------------------------------------------------
// Producer-domain mirrors (appended at END OF FILE on purpose: the HIL contract anchors PROVENANCE
// rows in this file by LINE NUMBER, and the uplink frame growths 20 -> 21 and 21 -> 24 moved every
// one of them. By owner ruling PROVENANCE is unfrozen for this round, so the ledger seat re-takes
// those coordinates; nothing here claims a number any more. Appending below this line is still the
// convention, because it keeps the growth cost confined to the region that is already moving.)
//
// `parse_state_line` is deliberately WIDER than the firmware: it accepts the ceilings of the C
// types the producer prints (pa/pb/fn/sw are `%u` of a uint8_t, so 0..255) because a host that
// refuses a field the moment a producer widens it goes blind on an upgrade. That is an adjudicated
// choice, pinned by the HIL's 87-case three-way grammar corpus, and it is NOT a licence to use the
// value. These items are the Rust mirror of what the Python side already ships
// (bypass_client.py: STATE_FIELD_PRODUCER_LIMITS / outside_producer_domain /
// state_line_domain_issues / parse_state_line_strict / STATUS_UNKNOWN_MASK / unknown_status_note),
// so both hosts can tell "decoded" apart from "understood".
// ---------------------------------------------------------------------------

/// bit6 of the uplink status byte is `BYPASS_STATUS_SPARE` (named in `bypass_proto.h`), and no code
/// path in the firmware's telemetry builder sets it. A frame that does set it did not come from a
/// generation this host understands - it is not a flag to ignore.
///
/// The applied-duty readback that grew this frame to [`TELEM_FRAME_LEN`] bytes went into NEW bytes
/// 20..22 rather than onto this bit, so the tripwire below is untouched by that change: this host
/// still spends no bit6 on anything, and the firmware still has no bit6 write point.
pub const STATUS_SPARE: u8 = 0x40;

/// Every status bit whose meaning is documented beside `BYPASS_STATUS_AHT_OK` ..
/// `BYPASS_STATUS_OC_LATCHED` in `bypass_proto.h`.
pub const STATUS_KNOWN_MASK: u8 = STATUS_AHT_OK
    | STATUS_INA_OK
    | STATUS_ADC_OK
    | STATUS_SW_PUMP_A
    | STATUS_SW_PUMP_B
    | STATUS_SW_FAN
    | STATUS_OC_LATCHED;

/// The bits a board may not legally set: the complement of [`STATUS_KNOWN_MASK`], i.e. bit6 today.
/// The mirror of `bypass_client.STATUS_UNKNOWN_MASK`.
pub const STATUS_UNKNOWN_MASK: u8 = !STATUS_KNOWN_MASK;

/// Which bits of a raw status byte this host cannot interpret. 0 means every set bit is documented.
///
/// Decoding a frame is not the same as understanding it: the XOR checksum and the field layout say
/// nothing about whether the producer's status layout is the one in `bypass_proto.h`.
#[inline]
pub fn status_unknown_bits(flags: u8) -> u8 {
    flags & STATUS_UNKNOWN_MASK
}

/// Operator-readable refusal of an unknown-generation status byte, or `None` when the byte is fully
/// understood. A caller that renders a status byte MUST surface this; silently reading 0x40 as
/// "nothing special" is how an unknown firmware generation gets reported as a healthy board.
pub fn unknown_status_note(flags: u8) -> Option<String> {
    let unknown = status_unknown_bits(flags);
    if unknown == 0 {
        return None;
    }
    Some(format!(
        "status 0x{flags:02X} sets bit(s) 0x{unknown:02X} that no firmware generation in this tree \
         can set (bypass_proto.h's BYPASS_STATUS_SPARE requires bit6 to read 0) - this frame \
         decodes, but it is NOT evidence of a healthy, understood board"
    ))
}

impl TelemetryPacket {
    /// Bits of `status_flags` this host has no documented interpretation for (see
    /// [`STATUS_UNKNOWN_MASK`]). Nonzero means the board is not of this generation.
    #[inline]
    pub fn unknown_status_bits(&self) -> u8 {
        status_unknown_bits(self.status_flags)
    }

    /// True when the frame decodes but its status byte cannot be fully explained from
    /// `bypass_proto.h`. Callers must not present such a frame as understood board truth.
    #[inline]
    pub fn is_unknown_status_generation(&self) -> bool {
        self.unknown_status_bits() != 0
    }

    /// See [`unknown_status_note`].
    pub fn unknown_status_note(&self) -> Option<String> {
        unknown_status_note(self.status_flags)
    }

    /// The `st own=` token for this frame's `owner` byte: `"idle"`, `"host"` or `"fs"` - the exact
    /// three strings [`parse_state_line`] accepts on the 1 Hz debug line, so one operator-facing word
    /// means the same thing at 1 Hz and at 50 Hz.
    ///
    /// Any other value (byte 19 = 3..=255) maps to `"?"`. That is a decision, not an omission: the
    /// alternatives were to alias an undefined owner onto a legal token - which would let a board of
    /// another generation be displayed as a real owner, and "host" is the dangerous one - or to return
    /// an `Option`/`Result` from a formatting helper every caller must unwrap. `"?"` is a token the
    /// debug grammar can never produce, so no consumer can mistake it for a defined owner, and
    /// [`TelemetryPacket::is_known_owner`] plus [`TelemetryPacket::undefined_owner_note`] carry the
    /// reportable fact.
    #[inline]
    pub fn owner_name(&self) -> &'static str {
        match self.owner {
            OWNER_IDLE => "idle",
            OWNER_HOST => "host",
            OWNER_FAILSAFE => "fs",
            _ => "?",
        }
    }

    /// True ONLY for the exact value [`OWNER_HOST`] (1). `self.owner >= OWNER_HOST` would be the
    /// tempting rewrite and it is wrong: it would report an undefined owner byte (3, 4, ...) as
    /// "the host is in control", which is the one misreading this accessor must never allow.
    #[inline]
    pub fn is_host_owned(&self) -> bool {
        self.owner == OWNER_HOST
    }

    /// True when byte 19 is one of the three defined owners. A frame can decode perfectly and still
    /// carry an owner value this host cannot explain - exactly the case [`STATUS_UNKNOWN_MASK`]
    /// covers for bit6 of the status byte.
    #[inline]
    pub fn is_known_owner(&self) -> bool {
        matches!(self.owner, OWNER_IDLE | OWNER_HOST | OWNER_FAILSAFE)
    }

    /// Operator-readable report of an undefined `owner` byte, or `None` when it is defined. The frame
    /// still decodes - layout and checksum are fine - so this is where "accepted but not understood"
    /// surfaces instead of being hidden by a successful parse. Mirrors [`unknown_status_note`].
    pub fn undefined_owner_note(&self) -> Option<String> {
        if self.is_known_owner() {
            return None;
        }
        Some(format!(
            "owner byte 0x{:02X} ({}) is outside the defined set 0=idle / 1=host / 2=failsafe - \
             this frame decodes, but its owner is NOT evidence of a board this host understands; it \
             is reported as {:?} and never reinterpreted as host",
            self.owner,
            self.owner,
            self.owner_name()
        ))
    }
}

/// What the state-line FORMAT can express: the widths of the C types `main.c` prints (`%u` of a
/// uint8_t for the duties and `sw`, `%d` of a bool for ocp/arm). `parse_state_line` accepts exactly
/// this, and nothing here narrows it.
pub const STATE_FIELD_WIRE_LIMITS: [(&str, u8); 6] = [
    ("ocp", 1),
    ("arm", 1),
    ("pa", 255),
    ("pb", 255),
    ("fn", 255),
    ("sw", 255),
];

/// What today's FIRMWARE can actually print: duties are clamped to 0..100 by `hw_actuators_apply()`
/// before they are stored, and `sw` is masked with `BYPASS_SW_HOST_MASK` (0x07) before it is latched
/// or echoed (`bypass_proto.h:72-74`, `main.c`'s `bypass_emit_state_line`). A value above these limits
/// is legal on the wire but is NOT a duty the board can hold, so `pa=255` must never be rendered as
/// "255 %" and `sw=255` not as eight switches.
pub const STATE_FIELD_PRODUCER_LIMITS: [(&str, u8); 6] = [
    ("ocp", 1),
    ("arm", 1),
    ("pa", 100),
    ("pb", 100),
    ("fn", 100),
    ("sw", SWITCH_HOST_MASK),
];

impl StateLine {
    /// The value the producer-domain check documents for `key`, or `None` for a key this struct does
    /// not carry (the `cur` field is bounded by int16 on both the wire and the producer side).
    fn producer_field(&self, key: &str) -> Option<u8> {
        match key {
            "ocp" => Some(self.ocp),
            "arm" => Some(self.arm),
            "pa" => Some(self.pa),
            "pb" => Some(self.pb),
            "fn" => Some(self.fn_duty),
            "sw" => Some(self.sw),
            _ => None,
        }
    }

    /// Fields that are grammatically valid and within the wire widths, but above what the current
    /// firmware can ever print. See [`state_line_domain_issues`].
    #[inline]
    pub fn outside_producer_domain(&self) -> Vec<String> {
        state_line_domain_issues(self)
    }

    /// True when every field is inside today's producer domain.
    #[inline]
    pub fn is_in_producer_domain(&self) -> bool {
        self.outside_producer_domain().is_empty()
    }
}

/// Fields of a parsed state line that the CURRENT producer can never print.
///
/// Empty means the line is inside today's firmware domain. Non-empty means the board - or something
/// claiming to be one - sent a value outside it: most likely a producer that widened a field, or a
/// board of another generation. Callers must read this before using `pa`/`pb`/`fn` as duties or `sw`
/// as a switch echo, because the parse succeeding does NOT bound them.
pub fn state_line_domain_issues(line: &StateLine) -> Vec<String> {
    let mut issues = Vec::new();
    for (key, limit) in STATE_FIELD_PRODUCER_LIMITS {
        if let Some(value) = line.producer_field(key) {
            if value > limit {
                issues.push(format!(
                    "{key}={value} is above the producer's ceiling {limit}"
                ));
            }
        }
    }
    issues
}

/// The narrow reading of [`parse_state_line`]: a line outside the producer domain returns `None`.
///
/// For a caller that must not act on a value today's firmware cannot have produced. Kept separate
/// from `parse_state_line` so the pinned permissive grammar (and the HIL corpus built on it) stays
/// the default, and so the anchored `parse_state_line_strict` signature itself does not move.
pub fn parse_state_line_strict(text: &str) -> Option<StateLine> {
    let line = parse_state_line(text)?;
    if line.is_in_producer_domain() {
        Some(line)
    } else {
        None
    }
}

#[cfg(test)]
mod producer_domain_tests {
    use super::*;

    /// The wire-width worst case: parses (the host stays blind-proof), but NONE of those four fields
    /// is a value the board can hold, so it must be flagged rather than printed as board truth.
    const WIRE_WIDE_LINE: &str = "st own=host ocp=1 arm=1 pa=255 pb=255 fn=255 sw=255 cur=-32768";

    #[test]
    fn wire_wide_line_parses_but_is_flagged_out_of_domain() {
        let line =
            parse_state_line(WIRE_WIDE_LINE).expect("the permissive grammar must still accept it");
        let issues = line.outside_producer_domain();
        assert_eq!(issues.len(), 4, "{issues:?}");
        assert!(
            issues[0].starts_with("pa=255 is above the producer's ceiling 100"),
            "{issues:?}"
        );
        assert!(issues[1].starts_with("pb=255"), "{issues:?}");
        assert!(issues[2].starts_with("fn=255"), "{issues:?}");
        assert!(
            issues[3].starts_with("sw=255 is above the producer's ceiling 7"),
            "{issues:?}"
        );
        assert!(!line.is_in_producer_domain());
        assert!(
            parse_state_line_strict(WIRE_WIDE_LINE).is_none(),
            "strict must refuse it"
        );
    }

    #[test]
    fn producer_worst_case_is_in_domain_and_survives_strict() {
        // Exactly the line bypass_dbg.h:67 sizes at 60 characters + newline.
        let line = parse_state_line("st own=host ocp=1 arm=1 pa=100 pb=100 fn=100 sw=7 cur=-32768")
            .expect("the producer's own widest line must parse");
        assert_eq!(line.outside_producer_domain(), Vec::<String>::new());
        assert!(parse_state_line_strict(
            "st own=host ocp=1 arm=1 pa=100 pb=100 fn=100 sw=7 cur=-32768"
        )
        .is_some());
    }

    #[test]
    fn domain_check_flags_only_the_fields_that_are_off_by_one() {
        // 101 and 8 are the values a masking bug would produce: inside the wire widths, one step
        // outside the producer - and they must not drag the in-domain fields into the report.
        let line = parse_state_line("st own=idle ocp=0 arm=0 pa=101 pb=50 fn=50 sw=8 cur=0")
            .expect("must parse");
        let issues = line.outside_producer_domain();
        assert_eq!(issues.len(), 2, "{issues:?}");
        assert_eq!(issues[0], "pa=101 is above the producer's ceiling 100");
        assert_eq!(issues[1], "sw=8 is above the producer's ceiling 7");
        assert!(!line.is_in_producer_domain());
        assert!(
            parse_state_line_strict("st own=idle ocp=0 arm=0 pa=101 pb=50 fn=50 sw=8 cur=0")
                .is_none()
        );
    }

    #[test]
    fn bit6_of_the_status_byte_is_an_unknown_generation_not_a_flag() {
        // bypass_proto.h's BYPASS_STATUS_SPARE names bit6; the firmware never writes it (the
        // status byte is assembled from 0 in hw_sensors_fill_telemetry()). "Nonzero = unknown
        // generation" is this host's STATUS_UNKNOWN_MASK
        // complement, not a firmware symbol. 0x40 alone or mixed into a healthy byte must be caught.
        assert_eq!(STATUS_UNKNOWN_MASK, STATUS_SPARE);
        let mut telem = TelemetryPacket::default();
        telem.status_flags = STATUS_SPARE;
        let decoded = TelemetryPacket::decode(&telem.encode()).expect("the wire must keep the bit");
        assert_eq!(
            decoded.unknown_status_bits(),
            0x40,
            "decode must not mask bit6 away"
        );
        assert!(decoded.is_unknown_status_generation());
        let note = decoded
            .unknown_status_note()
            .expect("a note must be produced");
        assert!(note.contains("BYPASS_STATUS_SPARE requires bit6 to read 0"), "{note}");

        telem.status_flags = 0xFF;
        assert_eq!(telem.unknown_status_bits(), 0x40);

        // Every documented bit set and no spare bit: fully understood, so no note.
        telem.status_flags = STATUS_KNOWN_MASK;
        assert_eq!(telem.unknown_status_bits(), 0);
        assert!(!telem.is_unknown_status_generation());
        assert!(telem.unknown_status_note().is_none());
        assert_eq!(status_unknown_bits(0x00), 0);
    }

    /// Assemble a state line from the six unsigned fields, in the key order the parser requires.
    fn line_with(ocp: u8, arm: u8, pa: u8, pb: u8, fn_duty: u8, sw: u8) -> String {
        format!("st own=host ocp={ocp} arm={arm} pa={pa} pb={pb} fn={fn_duty} sw={sw} cur=0")
    }

    #[test]
    fn wire_and_producer_limit_tables_agree_with_the_parser() {
        // The two tables must not drift from each other or from the parser's own ceilings: same
        // keys, same order, and no producer ceiling above the wire ceiling it sits inside.
        assert_eq!(
            STATE_FIELD_WIRE_LIMITS.map(|(k, _)| k),
            STATE_FIELD_PRODUCER_LIMITS.map(|(k, _)| k)
        );
        for ((wk, wv), (pk, pv)) in STATE_FIELD_WIRE_LIMITS
            .iter()
            .zip(&STATE_FIELD_PRODUCER_LIMITS)
        {
            assert_eq!(wk, pk);
            assert!(
                *pv <= *wv,
                "{wk}: producer ceiling {pv} exceeds the wire ceiling {wv}"
            );
        }

        // Every field AT its producer ceiling is in domain (this is the producer's own widest
        // legal line); the same field one step ABOVE it is flagged but still parses, and at the
        // wire ceiling it parses while strict refuses it.
        let at_producer = [
            line_with(1, 1, 100, 100, 100, 7),
            line_with(1, 1, 100, 100, 100, 7),
            line_with(1, 1, 100, 100, 100, 7),
            line_with(1, 1, 100, 100, 100, 7),
            line_with(1, 1, 100, 100, 100, 7),
            line_with(1, 1, 100, 100, 100, 7),
        ];
        let above_producer = [
            line_with(2, 1, 100, 100, 100, 7),
            line_with(1, 2, 100, 100, 100, 7),
            line_with(1, 1, 101, 100, 100, 7),
            line_with(1, 1, 100, 101, 100, 7),
            line_with(1, 1, 100, 100, 101, 7),
            line_with(1, 1, 100, 100, 100, 8),
        ];
        for i in 0..STATE_FIELD_PRODUCER_LIMITS.len() {
            let (key, producer) = STATE_FIELD_PRODUCER_LIMITS[i];
            let (wire_key, wire) = STATE_FIELD_WIRE_LIMITS[i];
            assert_eq!(key, wire_key);
            let parsed = parse_state_line(&at_producer[i]).unwrap_or_else(|| {
                panic!(
                    "{key} at its producer ceiling must parse: {}",
                    at_producer[i]
                )
            });
            assert!(
                parsed.is_in_producer_domain(),
                "{} sits at the producer ceilings and must be in domain",
                at_producer[i]
            );
            assert!(parse_state_line_strict(&at_producer[i]).is_some());

            if producer == wire {
                assert_eq!(
                    parse_state_line(&above_producer[i]),
                    None,
                    "{key} above both the producer and the wire ceiling ({producer}) must not parse"
                );
                continue;
            }
            let over = parse_state_line(&above_producer[i]).unwrap_or_else(|| {
                panic!(
                    "{key} one step above the producer ceiling is still inside the wire \
                         widths, so the permissive grammar must parse it: {}",
                    above_producer[i]
                )
            });
            assert!(
                !over.is_in_producer_domain(),
                "{}={} was accepted but not flagged",
                key,
                producer + 1
            );
            assert!(parse_state_line_strict(&above_producer[i]).is_none());

            let at_wire = match key {
                "ocp" => line_with(wire, 1, 100, 100, 100, 7),
                "arm" => line_with(1, wire, 100, 100, 100, 7),
                "pa" => line_with(1, 1, wire, 100, 100, 7),
                "pb" => line_with(1, 1, 100, wire, 100, 7),
                "fn" => line_with(1, 1, 100, 100, wire, 7),
                "sw" => line_with(1, 1, 100, 100, 100, wire),
                _ => unreachable!(),
            };
            assert!(
                parse_state_line(&at_wire).is_some(),
                "the host must still parse {key} at its wire width {wire}: {at_wire}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Owner byte (uplink telemetry 20 -> 21 bytes). Appended at END OF FILE, the way the
// producer-domain mirror and the rejection probe were appended in this file and in `serial.rs`, so
// this addition costs the PROVENANCE anchors nothing beyond what the frame growth above already
// cost them.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod owner_byte_tests {
    use super::*;

    /// Build a 20-byte PRE-OWNER frame: that board's own layout - no owner byte, and its last byte
    /// (19) carrying the XOR of bytes 0..18. The literals here describe the PRODUCER, which this
    /// host does not own, so they are deliberately not derived from `TELEM_FRAME_LEN`: deriving them
    /// would make the fixture track the host and stop being an old board at all. This generation is
    /// now two behind (20 -> 21 added `owner`, 21 -> 24 added the readback), and it is kept because
    /// a board of it can still be sitting in a drawer next to a 21-byte one.
    fn legacy_20_byte_frame(status: u8) -> [u8; 20] {
        let mut old = [0u8; 20];
        old[0] = TELEM_SYNC0;
        old[1] = TELEM_SYNC1;
        old[18] = status;
        old[19] = old[0..19].iter().fold(0u8, |acc, &b| acc ^ b);
        old
    }

    /// A valid frame whose byte 19 is set to `owner`, with the checksum rebuilt over the span the
    /// host actually uses (`0..TELEM_CHECKSUM_INDEX`, derived from the frame length), so the test
    /// only ever varies the owner byte.
    fn frame_with_owner_byte(owner: u8, status: u8) -> [u8; TELEM_FRAME_LEN] {
        let pkt = TelemetryPacket {
            status_flags: status,
            owner,
            ..TelemetryPacket::default()
        };
        let mut buf = pkt.encode();
        buf[19] = owner;
        buf[TELEM_CHECKSUM_INDEX] =
            buf[0..TELEM_CHECKSUM_INDEX].iter().fold(0u8, |acc, &b| acc ^ b);
        buf
    }

    #[test]
    fn owner_survives_encode_then_decode_for_every_defined_value() {
        for owner in [OWNER_IDLE, OWNER_HOST, OWNER_FAILSAFE] {
            let pkt = TelemetryPacket {
                t_water_in: -123,
                rpm_pump_a: 4321,
                current_ma: -2000,
                status_flags: STATUS_KNOWN_MASK,
                owner,
                ..TelemetryPacket::default()
            };
            let encoded = pkt.encode();
            assert_eq!(encoded.len(), TELEM_FRAME_LEN);
            assert_eq!(encoded[19], owner, "owner is byte 19, not byte 18 or 20");
            let decoded = TelemetryPacket::decode(&encoded)
                .unwrap_or_else(|e| panic!("owner={owner} must round-trip: {e}"));
            assert_eq!(decoded, pkt);
            assert_eq!(decoded.owner, owner);
            assert!(decoded.is_known_owner());
            assert!(decoded.undefined_owner_note().is_none());
        }
        // Default means idle/boot, not host: a zero-initialised packet must never look owned.
        let d = TelemetryPacket::default();
        assert_eq!(d.owner, OWNER_IDLE);
        assert!(!d.is_host_owned());
        assert_eq!(d.owner_name(), "idle");
    }

    #[test]
    fn owner_name_emits_the_same_three_tokens_the_state_line_grammar_accepts() {
        assert_eq!(OWNER_IDLE, 0);
        assert_eq!(OWNER_HOST, 1);
        assert_eq!(OWNER_FAILSAFE, 2);

        let table = [
            (OWNER_IDLE, "idle"),
            (OWNER_HOST, "host"),
            (OWNER_FAILSAFE, "fs"),
        ];
        for (owner, token) in table {
            let pkt = TelemetryPacket {
                owner,
                ..TelemetryPacket::default()
            };
            assert_eq!(pkt.owner_name(), token, "owner={owner} must render as {token:?}");
            // The token really is the 1 Hz debug word: parse_state_line accepts it and echoes it back.
            let line = format!(
                "st own={token} ocp=0 arm=1 pa=50 pb=50 fn=50 sw=7 cur=1250"
            );
            let parsed = parse_state_line(&line)
                .unwrap_or_else(|| panic!("the debug grammar must accept {token}: {line}"));
            assert_eq!(parsed.owner, token);
        }

        // `fs` is the failsafe token; nothing in the grammar says "failsafe", and the telemetry side
        // must not invent a fourth word either.
        assert_eq!(
            parse_state_line("st own=failsafe ocp=0 arm=1 pa=50 pb=50 fn=50 sw=7 cur=0"),
            None
        );
    }

    #[test]
    fn undefined_owner_byte_decodes_and_is_reported_not_reinterpreted_as_host() {
        // Byte 19 = 3 is not in the defined set. The frame still has a legal sync and a legal
        // checksum over 0..19, so the decoder accepts it: refusing it would throw away the other 18
        // bytes of valid measurement. What it must NOT do is pick a legal owner for it.
        for undefined in [3u8, 4, 127, 0x40, 0xFF] {
            let buf = frame_with_owner_byte(undefined, STATUS_AHT_OK | STATUS_INA_OK);
            let decoded = TelemetryPacket::decode(&buf)
                .unwrap_or_else(|e| panic!("0x{undefined:02X} must decode: {e}"));
            assert_eq!(decoded.owner, undefined, "the raw byte must survive, unmasked");
            assert!(!decoded.is_known_owner());
            assert!(
                !decoded.is_host_owned(),
                "owner 0x{undefined:02X} was reinterpreted as host"
            );
            assert_eq!(
                decoded.owner_name(),
                "?",
                "an undefined owner must render as a token the debug grammar cannot produce"
            );
            let note = decoded
                .undefined_owner_note()
                .expect("an undefined owner must be reported, not hidden");
            assert!(note.contains("outside the defined set"), "{note}");
            // And the rest of the frame is untouched: the status bit map did not shift with owner.
            assert!(decoded.is_aht_ok());
            assert!(decoded.is_ina_ok());
            assert_eq!(decoded.unknown_status_bits(), 0);
        }

        // 0x40 in the OWNER byte is not bit6 of the STATUS byte: the unknown-generation tripwire is
        // still exactly the status byte, and owner cannot arm or spoof it.
        let status_0x40 = TelemetryPacket {
            status_flags: STATUS_SPARE,
            owner: OWNER_HOST,
            ..TelemetryPacket::default()
        };
        assert!(status_0x40.is_unknown_status_generation());
        assert!(status_0x40.is_host_owned());
        let owner_0x40 = TelemetryPacket {
            status_flags: STATUS_AHT_OK,
            owner: 0x40,
            ..TelemetryPacket::default()
        };
        assert!(!owner_0x40.is_unknown_status_generation());
        assert!(!owner_0x40.is_host_owned());

        // bit6 of status is BYPASS_STATUS_SPARE (named in bypass_proto.h): never written, so reads 0 - not a free
        // bit: set = unknown generation to hosts via STATUS_UNKNOWN_MASK; owner joined no known-status bit.
        assert_eq!(STATUS_UNKNOWN_MASK, STATUS_SPARE);
        assert_eq!(STATUS_KNOWN_MASK & STATUS_SPARE, 0);
    }

    #[test]
    fn a_shortened_checksum_span_is_rejected_proving_the_span_covers_every_payload_byte() {
        // The span, not the length, is what this pins. A checksum written at the last byte but
        // hashed over a SHORTER prefix must be refused - which is the exact shape of the bug
        // owner ruling F is about: `buf[20] = buf[0..20]` would survive a 21-byte frame and then
        // quietly cover 3 bytes too few on a 24-byte one.
        let pkt = TelemetryPacket {
            t_water_in: -123,
            rpm_pump_a: 4321,
            current_ma: -2000,
            status_flags: STATUS_KNOWN_MASK,
            owner: OWNER_HOST,
            applied_pump_a_duty: 20,
            applied_pump_b_duty: 20,
            applied_fan_duty: 10,
            ..TelemetryPacket::default()
        };
        let good = pkt.encode();
        assert_eq!(TELEM_CHECKSUM_INDEX, TELEM_FRAME_LEN - 1);

        for end in 0..TELEM_CHECKSUM_INDEX {
            let mut buf = good;
            buf[TELEM_CHECKSUM_INDEX] = buf[0..end].iter().fold(0u8, |acc, &b| acc ^ b);
            // If the omitted bytes happen to XOR to 0 the two spans agree and the case proves
            // nothing, so skip it rather than assert a tautology.
            let omitted = buf[end..TELEM_CHECKSUM_INDEX]
                .iter()
                .fold(0u8, |acc, &b| acc ^ b);
            if omitted == 0 {
                continue;
            }
            assert!(
                matches!(
                    TelemetryPacket::decode(&buf),
                    Err(ProtocolError::ChecksumMismatch { .. })
                ),
                "a checksum over 0..{end} was accepted although the covered span reaches only \
                 byte {TELEM_CHECKSUM_INDEX}"
            );
        }

        // EVERY payload byte - byte 19 (owner) and bytes 20/21/22 (the readback) included - is
        // inside the covered span: flipping any one of them alone breaks the checksum. This is the
        // loop a reverted `0..20` literal reddens, because then bytes 20..22 are free to change.
        // Bytes 0 and 1 are the sync pair and are refused before the XOR is ever reached, so they
        // get their own variant instead of being counted as covered by the checksum.
        for index in 0..TELEM_CHECKSUM_INDEX {
            let mut tampered = good;
            tampered[index] ^= 0x01;
            if index < 2 {
                assert!(
                    matches!(
                        TelemetryPacket::decode(&tampered),
                        Err(ProtocolError::BadSync(..))
                    ),
                    "byte {index} is the sync pair and must be refused as such"
                );
                continue;
            }
            assert!(
                matches!(
                    TelemetryPacket::decode(&tampered),
                    Err(ProtocolError::ChecksumMismatch { .. })
                ),
                "byte {index} is payload and must be covered by the checksum"
            );
        }
        assert_eq!(
            TelemetryPacket::decode(&good)
                .expect("the encoder's own frame decodes")
                .owner,
            OWNER_HOST
        );

        // A frame is only correct if the WHOLE thing, checksum included, XORs to 0 - the identity
        // the cross-version arithmetic in the module header is derived from. It holds here and it
        // fails the moment the checksum is stored anywhere other than the last byte.
        assert_eq!(good.iter().fold(0u8, |acc, &b| acc ^ b), 0);

        // One byte short is simply incomplete now, never a short-correct frame.
        assert_eq!(
            TelemetryPacket::decode(&good[..TELEM_CHECKSUM_INDEX]),
            Err(ProtocolError::IncompleteFrame)
        );
    }

    #[test]
    fn framer_waits_for_a_whole_frame_length_before_attempting_a_decode() {
        let pkt = TelemetryPacket {
            owner: OWNER_FAILSAFE,
            applied_pump_a_duty: 20,
            applied_pump_b_duty: 20,
            applied_fan_duty: 10,
            ..TelemetryPacket::default()
        };
        let bytes = pkt.encode();
        let mut framer = TelemetryFramer::new();

        // One byte short of the current length is not a candidate: the framer withholds instead of
        // decoding a short frame, because TELEM_FRAME_LEN is the only source of that bound.
        framer.push(&bytes[..TELEM_FRAME_LEN - 1]);
        assert!(framer.next_item().is_none());
        assert!(framer.next_packet().is_none());

        framer.push(&bytes[TELEM_FRAME_LEN - 1..]);
        match framer.next_item() {
            Some(FramerItem::Telemetry(Ok(got))) => {
                assert_eq!(got, pkt);
                assert_eq!(got.owner, OWNER_FAILSAFE);
                assert_eq!(got.owner_name(), "fs");
            }
            other => panic!(
                "the last byte of a {}-byte frame must complete the candidate, got {other:?}",
                TELEM_FRAME_LEN
            ),
        }
        assert!(
            framer.next_item().is_none(),
            "the buffer must drain by exactly TELEM_FRAME_LEN ({}), not by a previous \
             generation's length",
            TELEM_FRAME_LEN
        );

        // Two whole frames in one push come out as two, which is only true if the drain step and
        // the candidate width are the same derived number.
        framer.push(&bytes);
        framer.push(&bytes);
        for _ in 0..2 {
            assert!(
                matches!(framer.next_item(), Some(FramerItem::Telemetry(Ok(_)))),
                "a second frame of the same derived length must decode"
            );
        }
        assert!(framer.next_item().is_none());
    }

    #[test]
    fn a_pre_owner_20_byte_board_is_accepted_never_on_this_streams_quiet_payload() {
        // The cross-version hazard from the module header, as an executable statement for the
        // 20-byte generation. It is scoped honestly: what makes these frames fail is the splice
        // arithmetic on THIS payload, not a rule that an old board can never decode - see
        // `a_spliced_window_off_a_21_byte_board_can_decode_and_reads_a_duty_of_165_percent`,
        // which is the same hazard in the direction where it DOES accept.
        let old = legacy_20_byte_frame(STATUS_AHT_OK);
        let mut accepted = 0usize;
        let mut checksum_errors = 0usize;
        let mut framer = TelemetryFramer::new();
        framer.push(&old);
        framer.push(&old);
        while let Some(item) = framer.next_item() {
            match item {
                FramerItem::Telemetry(Ok(_)) => accepted += 1,
                FramerItem::Telemetry(Err(ProtocolError::ChecksumMismatch { .. })) => {
                    checksum_errors += 1;
                }
                other => panic!("an old board must not surface {other:?} as a good frame"),
            }
        }
        assert_eq!(accepted, 0, "a 20-byte board must never yield an accepted frame");
        assert!(
            checksum_errors > 0,
            "the observable signature is checksum-error growth, saw {checksum_errors}"
        );
        // The old frame's last byte is a checksum over its own 0..19; this host compares
        // `TELEM_CHECKSUM_INDEX`, and the bytes in between are the NEXT frame's sync pair plus its
        // first payload bytes, which on this payload hash to 0xFF against a 0x00.
        let mut joined = [0u8; 2 * 20];
        joined[..20].copy_from_slice(&old);
        joined[20..].copy_from_slice(&old);
        assert!(
            matches!(
                TelemetryPacket::decode(&joined[..TELEM_FRAME_LEN]),
                Err(ProtocolError::ChecksumMismatch { .. })
            ),
            "a 20-byte board's checksum must not validate at byte {TELEM_CHECKSUM_INDEX}"
        );
    }
}

// ---------------------------------------------------------------------------
// Applied-duty readback (uplink telemetry 21 -> 24 bytes): the three percent bytes the board's
// driver reports about itself, plus the domain reporter for a frame that did not come from a board
// which clamps before it stores. Same end-of-file convention as the two sections above.
//
// What these bytes are NOT, stated once because every consumer is tempted by the same wrong
// reading: they are not an echo of the downlink duty bytes (2/3/4 of a `ControlPacket`), they are
// not a measurement, and a host-side decode of them is not board confirmation of anything physical.
// They are the value the driver holds, from `hw_actuators_get_duties()`, which the board also
// writes on the two paths no host command triggers (host-loss fallback 20/20/10 and the
// overcurrent trip 0/0/0). The whole point is that they may disagree with this host's own belief.
// ---------------------------------------------------------------------------

impl TelemetryPacket {
    /// Readback bytes outside the duty domain the wire states
    /// ([`TELEM_DUTY_MAX_PERCENT`], i.e. percent 0..=100), one sentence per offending field.
    ///
    /// Empty for a frame from a board that clamps before it stores - `hw_actuators_apply()` clamps
    /// to 100, so a legal producer cannot emit 101. Non-empty therefore means the frame is NOT
    /// evidence of a board running a pump at that percent: the ordinary cause is the
    /// window-straddling splice in this module's header, whose accepted "frame" reads
    /// 255 / 90 / 165 off a 21-byte board. Report it. Do NOT clamp it here: clamping is exactly
    /// what would turn a generation mismatch back into a plausible-looking healthy board.
    pub fn applied_duties_outside_domain(&self) -> Vec<String> {
        let mut issues = Vec::new();
        for (key, value) in [
            ("applied_pump_a_duty", self.applied_pump_a_duty),
            ("applied_pump_b_duty", self.applied_pump_b_duty),
            ("applied_fan_duty", self.applied_fan_duty),
        ] {
            if value > TELEM_DUTY_MAX_PERCENT {
                issues.push(format!(
                    "{key}={value} is above the duty ceiling {TELEM_DUTY_MAX_PERCENT} the wire \
                     states - a board of this generation clamps before it stores, so this frame is \
                     NOT evidence of a load driven that hard"
                ));
            }
        }
        issues
    }

    /// True when all three readback bytes are inside the stated percent domain. Convenience over
    /// [`TelemetryPacket::applied_duties_outside_domain`]; it carries no extra judgement.
    #[inline]
    pub fn applied_duties_in_domain(&self) -> bool {
        self.applied_duties_outside_domain().is_empty()
    }
}

#[cfg(test)]
mod applied_duty_readback_tests {
    use super::*;

    /// A frame in the PREVIOUS (21-byte) generation's own layout: no readback bytes, checksum at
    /// byte 20 over 0..19. Those literals are the old producer's contract, which this host does not
    /// own, so they are deliberately NOT derived from `TELEM_FRAME_LEN` - deriving them would build
    /// a 24-byte frame and the fixture would stop being an old board.
    fn legacy_21_byte_frame(t_water_in: i16, status: u8, owner: u8) -> [u8; 21] {
        let mut old = [0u8; 21];
        old[0] = TELEM_SYNC0;
        old[1] = TELEM_SYNC1;
        old[2..4].copy_from_slice(&t_water_in.to_le_bytes());
        old[18] = status;
        old[19] = owner;
        old[20] = old[0..20].iter().fold(0u8, |acc, &b| acc ^ b);
        old
    }

    #[test]
    fn the_frame_length_is_the_boards_and_the_readback_bytes_have_their_firmware_names() {
        // One cross-end pin, stated as a literal because it is checked against the header, not
        // derived from host preference: `BYPASS_TELEM_FRAME_LEN 24u` and the
        // `_Static_assert(offsetof(bypass_telemetry_frame_t, applied_*))` trio in
        // `Firmware.rp2040.bypass/include/bypass_proto.h`.
        assert_eq!(TELEM_FRAME_LEN, 24, "bypass_proto.h states BYPASS_TELEM_FRAME_LEN 24u");
        assert_eq!(TELEM_CHECKSUM_INDEX, 23, "chksum moved to the last byte, byte 23");
        assert_eq!(TELEM_DUTY_MAX_PERCENT, 100, "BYPASS_TELEM_DUTY_MAX_PERCENT");
        // The tripwire was not spent on the readback: bit6 is still the only unknown-generation bit.
        assert_eq!(STATUS_UNKNOWN_MASK, STATUS_SPARE);

        // Every byte position carries its own value, so a reordered field cannot pass by keeping the
        // frame the same length.
        let mut raw = [0u8; TELEM_FRAME_LEN];
        for (i, b) in raw.iter_mut().enumerate() {
            *b = i as u8;
        }
        raw[0] = TELEM_SYNC0;
        raw[1] = TELEM_SYNC1;
        raw[TELEM_CHECKSUM_INDEX] = raw[0..TELEM_CHECKSUM_INDEX]
            .iter()
            .fold(0u8, |acc, &b| acc ^ b);
        let pkt = TelemetryPacket::decode(&raw).expect("a positional frame must decode");
        assert_eq!(pkt.t_water_in, i16::from_le_bytes([2, 3]));
        assert_eq!(pkt.status_flags, 18);
        assert_eq!(pkt.owner, 19);
        assert_eq!(pkt.applied_pump_a_duty, 20, "byte 20");
        assert_eq!(pkt.applied_pump_b_duty, 21, "byte 21");
        assert_eq!(pkt.applied_fan_duty, 22, "byte 22");

        // And the same through the encoder, in the other direction.
        let encoded = pkt.encode();
        assert_eq!(encoded[20], pkt.applied_pump_a_duty);
        assert_eq!(encoded[21], pkt.applied_pump_b_duty);
        assert_eq!(encoded[22], pkt.applied_fan_duty);
        assert_eq!(encoded[TELEM_CHECKSUM_INDEX], raw[TELEM_CHECKSUM_INDEX]);
    }

    #[test]
    fn a_readback_is_not_an_echo_and_the_decoder_never_substitutes_the_command() {
        // The failsafe level set, against a host command that asked for something else. The library
        // has no route from a `ControlPacket` to these bytes, and this test is the statement of
        // that: the decoded packet keeps 20/20/10 while the command says 90/90/90.
        let commanded = ControlPacket::new(90, 90, 90, SWITCH_HOST_MASK, 7);
        let frame = TelemetryPacket {
            owner: OWNER_FAILSAFE,
            status_flags: STATUS_AHT_OK | STATUS_INA_OK,
            applied_pump_a_duty: 20,
            applied_pump_b_duty: 20,
            applied_fan_duty: 10,
            ..TelemetryPacket::default()
        };
        let decoded = TelemetryPacket::decode(&frame.encode()).expect("round trip");
        assert_eq!(decoded.applied_pump_a_duty, 20);
        assert_eq!(decoded.applied_pump_b_duty, 20);
        assert_eq!(decoded.applied_fan_duty, 10);
        assert!(!decoded.is_host_owned());
        assert_eq!(decoded.owner_name(), "fs");
        // The downlink bytes the host believes it sent are a different object entirely.
        assert_eq!(commanded.pump_a_duty, 90);
        assert_ne!(
            decoded.applied_pump_a_duty, commanded.pump_a_duty,
            "a readback that cannot disagree with the command is not a readback"
        );
    }

    #[test]
    fn domain_reporter_fires_only_above_the_wire_ceiling_and_never_clamps() {
        let in_domain = TelemetryPacket {
            applied_pump_a_duty: TELEM_DUTY_MAX_PERCENT,
            applied_pump_b_duty: 0,
            applied_fan_duty: 100,
            ..TelemetryPacket::default()
        };
        assert!(in_domain.applied_duties_in_domain());
        assert_eq!(in_domain.applied_duties_outside_domain(), Vec::<String>::new());

        // One step over, and the extremes: reported, and still carried verbatim through encode.
        let over = TelemetryPacket {
            applied_pump_a_duty: 101,
            applied_pump_b_duty: 200,
            applied_fan_duty: 255,
            ..TelemetryPacket::default()
        };
        let issues = over.applied_duties_outside_domain();
        assert_eq!(issues.len(), 3, "{issues:?}");
        assert!(issues[0].starts_with("applied_pump_a_duty=101"), "{issues:?}");
        assert!(issues[1].starts_with("applied_pump_b_duty=200"), "{issues:?}");
        assert!(issues[2].starts_with("applied_fan_duty=255"), "{issues:?}");
        let back = TelemetryPacket::decode(&over.encode()).expect("still a legal frame");
        assert_eq!(back.applied_pump_a_duty, 101, "the reporter must not clamp the field away");
        assert_eq!(back.applied_pump_b_duty, 200);
        assert_eq!(back.applied_fan_duty, 255);
    }

    #[test]
    fn a_spliced_window_off_a_21_byte_board_can_decode_and_reads_255_90_165() {
        // The module header's cross-version claim, executed instead of asserted in prose. Two valid
        // 21-byte frames (each XORs to 0 over its own length) sit in one stream, so this host's
        // 24-byte window is frame A whole plus B's first three bytes: the span it hashes therefore
        // ends at B[1] and collapses to `0x5A ^ 0xA5 = 0xFF`, and the byte it compares is B[2] -
        // `t_water_in`'s low byte. Give B an inlet temperature of 255 (low byte 0xFF) and the two
        // agree: it ACCEPTS. That is why "rx_frames stays at 0" is no longer a signature this host
        // can promise about an old board.
        let a = legacy_21_byte_frame(0, STATUS_AHT_OK, OWNER_HOST);
        let b = legacy_21_byte_frame(255, STATUS_AHT_OK, OWNER_HOST);
        assert_eq!(a.iter().fold(0u8, |acc, &x| acc ^ x), 0);
        assert_eq!(b.iter().fold(0u8, |acc, &x| acc ^ x), 0);

        let mut framer = TelemetryFramer::new();
        framer.push(&a);
        framer.push(&b);
        let spliced = match framer.next_item() {
            Some(FramerItem::Telemetry(Ok(pkt))) => pkt,
            other => panic!(
                "the splice window is the documented accept case, got {other:?}"
            ),
        };
        // What it reads for the three new bytes is A's checksum then B's two sync bytes.
        assert_eq!(spliced.applied_pump_a_duty, 0xFF, "A's own checksum byte");
        assert_eq!(spliced.applied_pump_b_duty, 90, "0x5A, the next frame's SYNC0");
        assert_eq!(spliced.applied_fan_duty, 165, "0xA5, the next frame's SYNC1");
        // The frame looks healthy in every field the tripwires cover, which is the hazard:
        assert_eq!(spliced.unknown_status_bits(), 0, "status came off a real frame");
        assert!(spliced.is_host_owned(), "owner came off a real frame");
        assert_eq!(spliced.water_in_c(), 0.0);
        // and the domain reporter is the only thing that says so.
        let issues = spliced.applied_duties_outside_domain();
        assert_eq!(issues.len(), 2, "{issues:?}");
        assert!(issues[0].starts_with("applied_pump_a_duty=255"), "{issues:?}");
        assert!(issues[1].starts_with("applied_fan_duty=165"), "{issues:?}");
        assert!(!spliced.applied_duties_in_domain());
        // The rest of B is consumed as payload and lost: the splice does not merely misread the
        // duties, it eats the board's real frame.
        assert!(framer.next_item().is_none(), "18 leftover bytes are not a frame");
    }

    #[test]
    fn the_usual_case_off_a_21_byte_board_is_a_checksum_error_not_a_frame() {
        // The other arm of the same arithmetic: an inlet temperature whose low byte is not 0xFF
        // makes the spliced window fail, which is the common case the header means by "essentially
        // nothing decodes". Kept separate from the accept case so neither can quietly replace
        // the other.
        let a = legacy_21_byte_frame(0, STATUS_AHT_OK, OWNER_HOST);
        let b = legacy_21_byte_frame(250, STATUS_AHT_OK, OWNER_HOST); // low byte 0xFA, not 0xFF
        let mut accepted = 0usize;
        let mut refused = 0usize;
        let mut framer = TelemetryFramer::new();
        for round in 0..3 {
            framer.push(&a);
            framer.push(&b);
            while let Some(item) = framer.next_item() {
                match item {
                    FramerItem::Telemetry(Ok(_)) => accepted += 1,
                    FramerItem::Telemetry(Err(ProtocolError::ChecksumMismatch { .. })) => {
                        refused += 1
                    }
                    other => panic!("a 21-byte board must not surface {other:?} as a good frame"),
                }
            }
            assert!(round < 3);
        }
        assert_eq!(accepted, 0, "a non-0xFF low byte must not be accepted");
        assert!(refused > 0, "the observable is error growth, saw {refused}");
    }

    #[test]
    fn bit6_still_trips_for_every_status_byte_that_is_not_of_this_generation() {
        // The tripwire, exhaustively: over all 256 status bytes, "unknown generation" is exactly
        // bit6, and nothing about the three new readback bytes moves it. A shrunk
        // `STATUS_UNKNOWN_MASK` - or bit6 spent on the readback - reddens here first.
        for flags in 0u16..=0xFF {
            let flags = flags as u8;
            let pkt = TelemetryPacket {
                status_flags: flags,
                applied_pump_a_duty: 20,
                applied_pump_b_duty: 20,
                applied_fan_duty: 10,
                ..TelemetryPacket::default()
            };
            assert_eq!(
                pkt.unknown_status_bits(),
                flags & 0x40,
                "status 0x{flags:02X}: the unknown set must be bit6 and nothing else"
            );
            assert_eq!(pkt.is_unknown_status_generation(), (flags & 0x40) != 0);
            assert_eq!(
                pkt.unknown_status_note().is_some(),
                (flags & 0x40) != 0,
                "a note must exist exactly when bit6 is set"
            );
            // The readback bytes cannot arm or disarm it, and the bit survives the wire both ways.
            let decoded = TelemetryPacket::decode(&pkt.encode()).expect("round trip");
            assert_eq!(decoded.status_flags, flags);
            assert_eq!(decoded.unknown_status_bits(), flags & 0x40);
            assert_eq!(decoded.applied_pump_a_duty, 20);
            assert_eq!(decoded.applied_pump_b_duty, 20);
            assert_eq!(decoded.applied_fan_duty, 10);
        }
        assert_eq!(STATUS_UNKNOWN_MASK, 0x40);
        assert_eq!(STATUS_UNKNOWN_MASK.count_ones(), 1);
        // The firmware still has no bit6 write point and did not spend it here.
        assert_eq!(STATUS_KNOWN_MASK, 0xBF);
    }
}
