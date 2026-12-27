use bypass_core::protocol::v2::{
    encode, Frame, FrameDecoder, FrameError, FrameHeader, ReceivedFrame, MAX_PAYLOAD_LEN,
    MAX_WIRE_LEN,
};
use bypass_core::{ControlPacket, FramerItem, TelemetryFramer, TelemetryPacket};

const FIXTURES: &str = include_str!("../../../../../tests/fixtures/usb-cdc/frames.txt");

struct Vector<'a> {
    generation: &'a str,
    name: &'a str,
    wire: Vec<u8>,
    body: Vec<u8>,
}

fn vectors() -> impl Iterator<Item = Vector<'static>> {
    FIXTURES.lines().filter_map(|line| {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let columns: Vec<_> = line.split_ascii_whitespace().collect();
        let [generation, name, wire, body] = columns.as_slice() else {
            panic!("invalid shared fixture row {line}");
        };
        Some(Vector {
            generation,
            name,
            wire: read_hex(wire),
            body: if *body == "-" { vec![] } else { read_hex(body) },
        })
    })
}

fn read_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "odd hex length in {hex}");
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
        .collect()
}

fn wire(name: &str) -> Vec<u8> {
    vectors().find(|vector| vector.name == name).unwrap().wire
}

fn decode_chunk(
    decoder: &mut FrameDecoder,
    chunk: &[u8],
) -> Vec<Result<ReceivedFrame, FrameError>> {
    chunk
        .iter()
        .filter_map(|&byte| decoder.push(byte))
        .collect()
}

fn receive_hello() -> ReceivedFrame {
    ReceivedFrame::V2(Frame {
        header: FrameHeader::v2(1, 0, 0),
        payload: read_hex("01020304057D7EA588776655443322110200"),
    })
}

#[test]
fn shared_v2_vectors_decode_and_supported_frames_encode_byte_for_byte() {
    for vector in vectors().filter(|vector| vector.generation == "v2") {
        let body = &vector.body;
        let expected_frame = Frame {
            header: FrameHeader {
                major: body[4],
                minor: body[5],
                kind: body[6],
                session_id: u64::from_le_bytes(body[9..17].try_into().unwrap()),
                seq: u32::from_le_bytes(body[17..21].try_into().unwrap()),
            },
            payload: body[21..body.len() - 4].to_vec(),
        };
        let header = expected_frame.header;
        assert_eq!(
            u16::from_le_bytes(body[7..9].try_into().unwrap()) as usize,
            expected_frame.payload.len(),
            "{}",
            vector.name,
        );
        let encoded = encode(header, &expected_frame.payload);
        let expected = if (header.major, header.minor) == (2, 0) {
            assert_eq!(encoded.unwrap(), vector.wire, "{}", vector.name);
            ReceivedFrame::V2(expected_frame)
        } else {
            assert_eq!(
                encoded,
                Err(FrameError::UnsupportedVersion {
                    major: header.major,
                    minor: header.minor,
                }),
                "{}",
                vector.name,
            );
            ReceivedFrame::UnsupportedVersion(expected_frame)
        };

        // All split positions include one directly after each escape marker.
        for split_at in 0..vector.wire.len() {
            let mut decoder = FrameDecoder::new();
            assert!(decode_chunk(&mut decoder, &vector.wire[..split_at]).is_empty());
            assert_eq!(
                decode_chunk(&mut decoder, &vector.wire[split_at..]),
                [Ok(expected.clone())],
                "{} split at {split_at}",
                vector.name,
            );
        }
    }
}

#[test]
fn shared_legacy_vectors_keep_their_existing_layout_and_decode_path() {
    let telemetry_wire = wire("TELEMETRY");
    let telemetry = TelemetryPacket {
        t_water_in: 238,
        t_water_out: 314,
        t_ambient: -25,
        rpm_pump_a: 2200,
        rpm_pump_b: 2300,
        rpm_fan: 1040,
        flow_lpm: 135,
        current_ma: 780,
        status_flags: 0x3F,
        owner: 1,
        applied_pump_a_duty: 40,
        applied_pump_b_duty: 40,
        applied_fan_duty: 15,
    };
    assert_eq!(TelemetryPacket::decode(&telemetry_wire), Ok(telemetry));
    assert_eq!(telemetry.encode().as_slice(), telemetry_wire);
    let control_wire = wire("CONTROL");
    let control = ControlPacket::new(40, 40, 15, 7, 4);
    assert_eq!(ControlPacket::decode(&control_wire), Ok(control));
    assert_eq!(control.encode().as_slice(), control_wire);

    let mut legacy_framer = TelemetryFramer::new();
    legacy_framer.push(&wire("HELLO"));
    legacy_framer.push(&telemetry_wire);
    assert_eq!(
        legacy_framer.next_item(),
        Some(FramerItem::Telemetry(Ok(telemetry)))
    );
    assert_eq!(legacy_framer.next_item(), None);
}

#[test]
fn v2_reassembles_contiguous_frames_and_ignores_legacy_frames_for_acceptance() {
    let hello = wire("HELLO");
    let legacy_telemetry = wire("TELEMETRY");
    let legacy_control = wire("CONTROL");
    let stream = [
        legacy_telemetry.as_slice(),
        &hello,
        &hello[1..],
        &legacy_control,
        &hello,
        &hello,
    ]
    .concat();
    let mut decoder = FrameDecoder::new();
    assert_eq!(
        decode_chunk(&mut decoder, &stream),
        [
            Ok(receive_hello()),
            Ok(receive_hello()),
            Err(FrameError::UnescapedLegacySync),
            Ok(receive_hello()),
            Ok(receive_hello()),
        ]
    );
}

#[test]
fn malformed_candidates_are_rejected_and_next_delimiter_resynchronizes() {
    let hello = wire("HELLO");
    let mut bad_crc = wire("HELLO_UNSUPPORTED");
    let crc_last_byte = bad_crc.len() - 2;
    bad_crc[crc_last_byte] ^= 1;
    let mut bad_magic = hello.clone();
    bad_magic[1] = b'X';
    let mut wrong_length = hello.clone();
    wrong_length[8] = 17;
    let mut oversized_payload = hello.clone();
    oversized_payload[8..10].copy_from_slice(&257_u16.to_le_bytes());
    let mut oversized_body = vec![0x55; MAX_WIRE_LEN];
    oversized_body[0] = 0x7E;
    let cases = [
        (bad_crc.as_slice(), FrameError::CrcMismatch),
        (&bad_magic, FrameError::InvalidMagic),
        (&wrong_length, FrameError::LengthMismatch),
        (&oversized_payload, FrameError::PayloadTooLong),
        (&oversized_body, FrameError::FrameTooLong),
        (&hello[..9], FrameError::LengthMismatch),
        (&[0x7E, 0x7D, 0x5F], FrameError::InvalidEscape),
        (&[0x7E, 0x7D, 0x7E], FrameError::InvalidEscape),
        (&[0x7E, 0xA5], FrameError::UnescapedLegacySync),
    ];

    for (malformed, error) in cases {
        let mut decoder = FrameDecoder::new();
        let stream = [malformed, &hello].concat();
        assert_eq!(
            decode_chunk(&mut decoder, &stream),
            [Err(error), Ok(receive_hello())],
            "{error}",
        );
    }
}

#[test]
fn max_payload_preserves_every_byte_and_uses_bounded_wire_encoding() {
    let payload: Vec<u8> = (0..=u8::MAX).collect();
    assert_eq!(payload.len(), MAX_PAYLOAD_LEN);
    let header = FrameHeader::v2(0x05, 0x7DA5_7E00_00A5_7E7D, 0x7D7E_A501);
    let wire = encode(header, &payload).unwrap();
    assert!(wire.len() <= MAX_WIRE_LEN);
    assert!(!wire[1..wire.len() - 1].contains(&0x7E));
    assert!(!wire.contains(&0xA5));
    assert_eq!(
        decode_chunk(&mut FrameDecoder::new(), &wire),
        [Ok(ReceivedFrame::V2(Frame { header, payload }))]
    );
    assert_eq!(
        encode(header, &[0; MAX_PAYLOAD_LEN + 1]),
        Err(FrameError::PayloadTooLong)
    );
}

#[test]
fn reset_drops_partial_frame_state_between_connections() {
    let hello = wire("HELLO");
    let split_at = hello.iter().position(|&byte| byte == 0x7D).unwrap() + 1;
    let mut decoder = FrameDecoder::new();
    assert!(decode_chunk(&mut decoder, &hello[..split_at]).is_empty());
    decoder.reset();
    assert!(decode_chunk(&mut decoder, &hello[split_at..]).is_empty());
    assert_eq!(decode_chunk(&mut decoder, &hello), [Ok(receive_hello())]);
}
