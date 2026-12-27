//! Ultra-lean, high-performance host-side bypass client library for RP2040.

pub mod client;
pub mod device;
pub mod protocol;
pub mod serial;
pub mod telemetry;

pub use client::{BypassClient, BypassError};
pub use protocol::{
    debug_payload_is_single_line, parse_state_line, parse_state_line_strict,
    state_line_domain_issues, status_unknown_bits, undefined_switch_bits, unknown_status_note,
    ControlPacket, DebugFrame, FramerItem, ProtocolError, StateLine, TelemetryFramer,
    TelemetryPacket, CTRL_FRAME_LEN, CTRL_SYNC0, CTRL_SYNC1, DBG_MAXLINE, DBG_SYNC1,
    OWNER_FAILSAFE, OWNER_HOST, OWNER_IDLE,
    STATE_FIELD_PRODUCER_LIMITS, STATE_FIELD_WIRE_LIMITS, STATUS_ADC_OK, STATUS_AHT_OK,
    STATUS_INA_OK, STATUS_OC_LATCHED, STATUS_SPARE, STATUS_SW_FAN, STATUS_SW_PUMP_A,
    STATUS_SW_PUMP_B, STATUS_UNKNOWN_MASK, SWITCH_FAN, SWITCH_HOST_MASK, SWITCH_OC_SELFTEST,
    SWITCH_PUMP_A, SWITCH_PUMP_B, SWITCH_RESERVED_MASK, TELEM_FRAME_LEN, TELEM_SYNC0, TELEM_SYNC1,
};
pub use serial::{
    SerialError, SerialTransceiver, SentFrame, TransceiverStats, WireDirection, WireEntry,
    WireTail, WIRE_RING_CAPACITY,
};
pub use telemetry::{AtomicTelemetryStorage, StorageStats, TelemetrySnapshot};
