//! Frame envelope for USB CDC v2.0. Message, session, and authorization checks belong to callers.

use std::fmt;

pub mod message;

const MAGIC: [u8; 4] = *b"HWCC";
const FLAG: u8 = 0x7E;
const ESCAPE: u8 = 0x7D;
const LEGACY_SYNC: u8 = 0xA5;
const ESCAPE_MASK: u8 = 0x20;
const ESCAPED_FLAG: u8 = FLAG ^ ESCAPE_MASK;
const ESCAPED_ESCAPE: u8 = ESCAPE ^ ESCAPE_MASK;
const ESCAPED_LEGACY_SYNC: u8 = LEGACY_SYNC ^ ESCAPE_MASK;

const MAJOR: u8 = 2;
const MINOR: u8 = 0;
const LENGTH_OFFSET: usize = 7;
const SESSION_OFFSET: usize = 9;
const SEQUENCE_OFFSET: usize = 17;
const HEADER_LEN: usize = 21;
const CRC_LEN: usize = 4;
const MIN_BODY_LEN: usize = HEADER_LEN + CRC_LEN;
pub const MAX_PAYLOAD_LEN: usize = 256;
const MAX_BODY_LEN: usize = MIN_BODY_LEN + MAX_PAYLOAD_LEN;
pub const MAX_WIRE_LEN: usize = 2 + MAX_BODY_LEN * 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub major: u8,
    pub minor: u8,
    pub kind: u8,
    pub session_id: u64,
    pub seq: u32,
}

impl FrameHeader {
    pub const fn v2(kind: u8, session_id: u64, seq: u32) -> Self {
        Self {
            major: MAJOR,
            minor: MINOR,
            kind,
            session_id,
            seq,
        }
    }

    fn is_v2(self) -> bool {
        (self.major, self.minor) == (MAJOR, MINOR)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub header: FrameHeader,
    pub payload: Vec<u8>,
}

/// A frame with a validated envelope. Callers must still validate the message and its context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceivedFrame {
    V2(Frame),
    UnsupportedVersion(Frame),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    UnsupportedVersion { major: u8, minor: u8 },
    PayloadTooLong,
    FrameTooLong,
    InvalidEscape,
    UnescapedLegacySync,
    InvalidMagic,
    LengthMismatch,
    CrcMismatch,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion { major, minor } => {
                write!(f, "unsupported USB CDC version {major}.{minor}")
            }
            Self::PayloadTooLong => f.write_str("payload exceeds 256 bytes"),
            Self::FrameTooLong => f.write_str("frame exceeds maximum body length"),
            Self::InvalidEscape => f.write_str("invalid frame escape"),
            Self::UnescapedLegacySync => f.write_str("unescaped legacy sync byte"),
            Self::InvalidMagic => f.write_str("invalid frame magic"),
            Self::LengthMismatch => f.write_str("frame length does not match header"),
            Self::CrcMismatch => f.write_str("frame CRC mismatch"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Encode a v2.0 header and payload, including both wire delimiters.
pub fn encode(header: FrameHeader, payload: &[u8]) -> Result<Vec<u8>, FrameError> {
    if !header.is_v2() {
        return Err(FrameError::UnsupportedVersion {
            major: header.major,
            minor: header.minor,
        });
    }
    if payload.len() > MAX_PAYLOAD_LEN {
        return Err(FrameError::PayloadTooLong);
    }

    let mut body = [0; MAX_BODY_LEN];
    let payload_end = HEADER_LEN + payload.len();
    let body_len = payload_end + CRC_LEN;
    body[..MAGIC.len()].copy_from_slice(&MAGIC);
    body[MAGIC.len()..LENGTH_OFFSET].copy_from_slice(&[header.major, header.minor, header.kind]);
    body[LENGTH_OFFSET..SESSION_OFFSET].copy_from_slice(&(payload.len() as u16).to_le_bytes());
    body[SESSION_OFFSET..SEQUENCE_OFFSET].copy_from_slice(&header.session_id.to_le_bytes());
    body[SEQUENCE_OFFSET..HEADER_LEN].copy_from_slice(&header.seq.to_le_bytes());
    body[HEADER_LEN..payload_end].copy_from_slice(payload);
    let crc = crc32(&body[..payload_end]);
    body[payload_end..body_len].copy_from_slice(&crc.to_le_bytes());

    let mut wire = Vec::with_capacity(2 + body_len * 2);
    wire.push(FLAG);
    for &byte in &body[..body_len] {
        if matches!(byte, FLAG | ESCAPE | LEGACY_SYNC) {
            wire.push(ESCAPE);
            wire.push(byte ^ ESCAPE_MASK);
        } else {
            wire.push(byte);
        }
    }
    wire.push(FLAG);
    Ok(wire)
}

#[derive(Clone, Copy)]
enum DecodeState {
    Waiting,
    Body,
    Escape,
    Discard,
}

/// Reassemble frames from a continuous stream using bounded candidate storage.
pub struct FrameDecoder {
    state: DecodeState,
    body: [u8; MAX_BODY_LEN],
    len: usize,
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameDecoder {
    pub const fn new() -> Self {
        Self {
            state: DecodeState::Waiting,
            body: [0; MAX_BODY_LEN],
            len: 0,
        }
    }

    /// Forget the previous stream when the connection changes.
    pub fn reset(&mut self) {
        self.state = DecodeState::Waiting;
        self.len = 0;
    }

    /// Consume one byte. An error rejects the current candidate and a delimiter resynchronizes.
    /// A delimiter may close one candidate and open the next. Empty candidates are ignored.
    pub fn push(&mut self, byte: u8) -> Option<Result<ReceivedFrame, FrameError>> {
        if byte == FLAG {
            let result = match self.state {
                DecodeState::Escape => Some(Err(FrameError::InvalidEscape)),
                DecodeState::Body if self.len > 0 => Some(decode_body(&self.body[..self.len])),
                _ => None,
            };
            self.state = DecodeState::Body;
            self.len = 0;
            return result;
        }

        let decoded = match self.state {
            DecodeState::Waiting | DecodeState::Discard => return None,
            DecodeState::Escape => match byte {
                ESCAPED_FLAG | ESCAPED_ESCAPE | ESCAPED_LEGACY_SYNC => byte ^ ESCAPE_MASK,
                _ => return self.discard(FrameError::InvalidEscape),
            },
            DecodeState::Body => match byte {
                ESCAPE => {
                    self.state = DecodeState::Escape;
                    return None;
                }
                LEGACY_SYNC => return self.discard(FrameError::UnescapedLegacySync),
                _ => byte,
            },
        };
        if self.len == MAX_BODY_LEN {
            return self.discard(FrameError::FrameTooLong);
        }
        self.state = DecodeState::Body;
        self.body[self.len] = decoded;
        self.len += 1;
        None
    }

    fn discard(&mut self, error: FrameError) -> Option<Result<ReceivedFrame, FrameError>> {
        self.state = DecodeState::Discard;
        self.len = 0;
        Some(Err(error))
    }
}

fn decode_body(body: &[u8]) -> Result<ReceivedFrame, FrameError> {
    if body.len() < MIN_BODY_LEN {
        return Err(FrameError::LengthMismatch);
    }
    if body[..MAGIC.len()] != MAGIC {
        return Err(FrameError::InvalidMagic);
    }
    let payload_len = u16::from_le_bytes([body[LENGTH_OFFSET], body[LENGTH_OFFSET + 1]]) as usize;
    if payload_len > MAX_PAYLOAD_LEN {
        return Err(FrameError::PayloadTooLong);
    }
    if body.len() != MIN_BODY_LEN + payload_len {
        return Err(FrameError::LengthMismatch);
    }
    let payload_end = HEADER_LEN + payload_len;
    let expected_crc = u32::from_le_bytes(body[payload_end..].try_into().unwrap());
    if crc32(&body[..payload_end]) != expected_crc {
        return Err(FrameError::CrcMismatch);
    }

    let header = FrameHeader {
        major: body[4],
        minor: body[5],
        kind: body[6],
        session_id: u64::from_le_bytes(body[SESSION_OFFSET..SEQUENCE_OFFSET].try_into().unwrap()),
        seq: u32::from_le_bytes(body[SEQUENCE_OFFSET..HEADER_LEN].try_into().unwrap()),
    };
    let frame = Frame {
        header,
        payload: body[HEADER_LEN..payload_end].to_vec(),
    };
    if header.is_v2() {
        Ok(ReceivedFrame::V2(frame))
    } else {
        Ok(ReceivedFrame::UnsupportedVersion(frame))
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let low_bit = crc & 1;
            crc >>= 1;
            if low_bit != 0 {
                crc ^= 0xEDB8_8320;
            }
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::crc32;

    #[test]
    fn crc32_matches_the_iso_hdlc_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }
}
