use bypass_core::protocol::v2::message::{
    Ack, BoardMessage, CalibrationAction, Config, FirmwareVariant, Hello, HostRequest, Telemetry, TuneAction, TuningStatus, HOST_AUTO,
    HOST_MANUAL, PROFILE_2, REOPEN_SESSION_SEQ,
};
use bypass_core::protocol::{
    v2::{encode, FrameDecoder, FrameHeader, ReceivedFrame},
    ControlPacket,
};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write as _};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Firmware {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Firmware {
    fn open() -> Self {
        let executable =
            std::env::var_os("HWCC_V2_SIMULATOR").expect("see tools/verify.ps1 -FirmwareBuilds");
        let mut child = Command::new(executable)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input,
            output,
        }
    }

    fn exchange(&mut self, command: &str) -> Vec<String> {
        writeln!(self.input, "{command}").unwrap();
        self.input.flush().unwrap();
        let mut replies = Vec::new();
        loop {
            let mut line = String::new();
            assert_ne!(
                self.output.read_line(&mut line).unwrap(),
                0,
                "board simulator exited on {command}"
            );
            let line = line.trim_end();
            if line == "." {
                return replies;
            }
            replies.push(line.to_owned());
        }
    }

    fn messages(&mut self, command: &str) -> Vec<(u32, BoardMessage)> {
        self.exchange(command)
            .into_iter()
            .map(|line| {
                let mut decoder = FrameDecoder::new();
                let bytes = (0..line.len())
                    .step_by(2)
                    .map(|index| u8::from_str_radix(&line[index..index + 2], 16).unwrap());
                let received: Vec<_> = bytes.filter_map(|byte| decoder.push(byte)).collect();
                let [Ok(ReceivedFrame::V2(frame))] = received.as_slice() else {
                    panic!("invalid board frame {line}");
                };
                (frame.header.seq, BoardMessage::decode(frame).unwrap())
            })
            .collect()
    }

    fn wire(&mut self, bytes: &[u8]) -> Vec<(u32, BoardMessage)> {
        let mut command = String::from("wire ");
        for byte in bytes {
            write!(command, "{byte:02X}").unwrap();
        }
        self.messages(&command)
    }

    fn request(&mut self, session: u64, seq: u32, request: HostRequest) -> Option<BoardMessage> {
        let reply = self.wire(&request.encode(session, seq).unwrap());
        assert!(reply.len() <= 1);
        reply.into_iter().next().map(|(_, message)| message)
    }

    fn ack(&mut self, session: u64, seq: u32, request: HostRequest, expected: u8) -> Ack {
        let Some(BoardMessage::Ack(ack)) = self.request(session, seq, request) else {
            panic!("missing ACK {seq}");
        };
        assert_eq!((ack.request_seq, ack.result), (seq, expected));
        ack
    }

    fn stop_and_wait(&mut self, session: u64, seq: u32, at: u32) {
        assert_eq!(self.request(session, seq, HostRequest::Stop), None);
        for elapsed in (100..=2000).step_by(100) {
            let replies = self.messages(&format!("tick {}", at + elapsed));
            match replies.as_slice() {
                [(_, BoardMessage::Telemetry(t))] => {
                    assert_ne!(t.switch_drives, 0);
                    assert_eq!(t.grant_id, 0);
                }
                [(_, BoardMessage::Ack(ack))] => {
                    assert_eq!((ack.request_seq, ack.result), (seq, 0));
                    assert_eq!(self.exchange("output"), ["0/0/0/0"]);
                    return;
                }
                _ => panic!("unexpected STOP response: {replies:?}"),
            }
        }
        panic!("no durable STOP acknowledgement");
    }

    fn hello(&mut self, at: u32) -> Hello {
        assert!(self.exchange("link 1").is_empty());
        let replies = self.messages(&format!("tick {at}"));
        let [(0, BoardMessage::Hello(hello))] = replies.as_slice() else {
            panic!("missing HELLO: {replies:?}");
        };
        *hello
    }

    fn telemetry(&mut self, at: u32) -> (u32, Telemetry) {
        let replies = self.messages(&format!("tick {at}"));
        let [(seq, BoardMessage::Telemetry(value))] = replies.as_slice() else {
            panic!("missing telemetry: {replies:?}");
        };
        (*seq, value.clone())
    }

    fn config(&mut self, session: u64, seq: u32) -> Config {
        let Some(BoardMessage::Config {
            request_seq,
            config,
        }) = self.request(session, seq, HostRequest::GetConfig)
        else {
            panic!("missing CONFIG {seq}");
        };
        assert_eq!(request_seq, seq);
        config
    }

    fn tuning(&mut self, session: u64, seq: u32, request: HostRequest) -> TuningStatus {
        let Some(BoardMessage::Tuning { request_seq, status }) = self.request(session, seq, request)
        else {
            panic!("missing TUNING {seq}");
        };
        assert_eq!(request_seq, seq);
        status
    }
}

impl Drop for Firmware {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "run using the C controller simulator in tools/verify.ps1 -FirmwareBuilds"]
fn probe_temperatures_are_available_before_binding_or_write_permission() {
    let mut board = Firmware::open();
    let session = 42;
    let hello = board.hello(100);
    board.ack(session, 1, HostRequest::OpenSession { nonce: hello.nonce }, 0);
    board.exchange("bath 2925");
    board.telemetry(200);
    let a = [0x28, 1, 2, 3, 4, 5, 6, 0x9e];
    let b = [0x28, 2, 2, 3, 4, 5, 6, 0xc7];
    assert_eq!(
        board.request(session, 2, HostRequest::GetProbeTemperatures),
        Some(BoardMessage::ProbeTemperatures {
            request_seq: 2,
            readings: vec![(a, Some(2925)), (b, None)],
        })
    );
    assert_eq!(
        board.request(session, 3, HostRequest::ListProbes),
        Some(BoardMessage::Probes {
            request_seq: 3,
            roms: vec![a, b],
        })
    );
    assert_eq!(board.config(session, 4).probe_rom, [[0; 8]; 4]);
}

#[test]
#[ignore = "run using the C controller simulator in tools/verify.ps1 -FirmwareBuilds"]
fn tuning_requires_stopped_outputs_and_confirmed_values_survive_reboot() {
    let mut board = Firmware::open();
    let session = 41;
    let hello = board.hello(100);
    board.ack(session, 1, HostRequest::OpenSession { nonce: hello.nonce }, 0);
    let default = board.tuning(session, 2, HostRequest::GetTuning);
    assert!(!default.saved && !default.trial);
    let mut settings = default.stored.clone();
    settings.gains[0] += 150;
    let save = HostRequest::SetTuning {
        action: TuneAction::Save,
        revision: default.revision,
        settings: Some(settings.clone()),
    };
    board.ack(session, 3, save.clone(), 2);
    board.ack(session, 4, HostRequest::SetWritePermission { enabled: true }, 0);
    board.ack(session, 5, save.clone(), 4);
    board.stop_and_wait(session, 6, 100);
    let saved = board.tuning(session, 7, save.clone());
    assert!(saved.saved && !saved.trial);
    assert_eq!(saved.revision, default.revision + 1);
    assert_eq!(saved.stored, settings);
    assert_eq!(saved.effective, settings);
    assert_eq!(board.tuning(session, 7, save), saved);

    board.exchange("reset");
    let hello = board.hello(200);
    board.ack(session + 1, 1, HostRequest::OpenSession { nonce: hello.nonce }, 0);
    assert_eq!(board.tuning(session + 1, 2, HostRequest::GetTuning), saved);
}

#[test]
#[ignore = "run using the C controller simulator in tools/verify.ps1 -FirmwareBuilds"]
fn cup_calibration_round_trips_through_usb_and_survives_reboot() {
    let mut board = Firmware::open();
    let session = 41;
    let hello = board.hello(100);
    board.ack(
        session,
        1,
        HostRequest::OpenSession { nonce: hello.nonce },
        0,
    );
    board.ack(
        session,
        2,
        HostRequest::SetWritePermission { enabled: true },
        0,
    );
    board.stop_and_wait(session, 3, 100);
    let mut config = board.config(session, 4);
    for (probe, (id, crc)) in config
        .probe_rom
        .iter_mut()
        .zip([(1, 0x29), (2, 0x70), (3, 0x47)])
    {
        *probe = [0x28, id, 0, 0, 0, 0, 0, crc];
    }
    let revision = board
        .ack(session, 5, HostRequest::WriteConfig(config), 0)
        .config_revision;
    let command = |action| HostRequest::SetTemperatureCalibration {
        action,
        revision,
        cold_target_centi_c: if action == CalibrationAction::Begin {
            3000
        } else {
            0
        },
    };
    let Some(BoardMessage::TemperatureCalibration {
        request_seq: 6,
        status,
    }) = board.request(session, 6, command(CalibrationAction::Begin))
    else {
        panic!("no collection confirmation");
    };
    assert!(status.collecting && status.settling);
    assert_eq!(status.cold_target_centi_c, 3000);
    board.ack(session, 7, command(CalibrationAction::Save), 9);

    let mut at = 34_000;
    for reference in (2650..=5450).rev().step_by(3) {
        board.exchange(&format!("bath {reference}"));
        board.telemetry(at);
        at += 4000;
    }
    let Some(BoardMessage::TemperatureCalibration {
        request_seq: 8,
        status,
    }) = board.request(session, 8, HostRequest::GetTemperatureCalibration)
    else {
        panic!("no collection progress");
    };
    assert!(status.ready && status.samples >= 120 && status.cold_bin <= 30);
    let Some(BoardMessage::TemperatureCalibration {
        request_seq: 9,
        status: saved,
    }) = board.request(session, 9, command(CalibrationAction::Save))
    else {
        panic!("no persisted calibration confirmation");
    };
    assert_eq!(saved.revision, revision + 1);
    assert!(!saved.collecting);
    assert!(saved
        .curves
        .unwrap()
        .iter()
        .all(|curve| curve.rmse_centi_c < 5));

    board.exchange("reset");
    let hello = board.hello(at);
    board.ack(
        session + 1,
        1,
        HostRequest::OpenSession { nonce: hello.nonce },
        0,
    );
    let Some(BoardMessage::TemperatureCalibration {
        request_seq: 2,
        status,
    }) = board.request(session + 1, 2, HostRequest::GetTemperatureCalibration)
    else {
        panic!("no calibration readback after reboot");
    };
    assert_eq!(status, saved);
    board.exchange("bath 4000");
    let (_, telemetry) = board.telemetry(at + 20);
    for sensor in &telemetry.temperature[..3] {
        assert!((sensor.value - 4000).abs() <= 5);
    }
}

#[test]
#[ignore = "run using the C controller simulator in tools/verify.ps1 -FirmwareBuilds"]
fn a_lost_open_ack_and_normal_session_recovery_preserve_read_only_handshake_rules() {
    let mut board = Firmware::open();
    let first = board.hello(100);
    let old_session = 0x0123_4567_89AB_CDEF;
    let first_open = HostRequest::OpenSession { nonce: first.nonce };
    let _lost_ack = board.ack(old_session, 1, first_open.clone(), 0);
    board.telemetry(120);
    board.ack(old_session, 1, first_open, 0);
    board.ack(
        old_session,
        2,
        HostRequest::SetWritePermission { enabled: true },
        0,
    );
    let grant = board
        .ack(
            old_session,
            3,
            HostRequest::AcquireControl { mode: HOST_MANUAL },
            0,
        )
        .grant_id;
    assert_ne!(grant, 0);

    let new_session = old_session + 1;
    let reopen = HostRequest::ReopenSession { nonce: first.nonce };
    assert_eq!(
        board.request(new_session, REOPEN_SESSION_SEQ, reopen.clone()),
        None
    );
    assert_eq!(
        board.request(
            old_session,
            REOPEN_SESSION_SEQ,
            HostRequest::ReopenSession {
                nonce: first.nonce + 1
            }
        ),
        None
    );
    let normal_seq = encode(
        FrameHeader::v2(0x06, old_session, 4),
        &first.nonce.to_le_bytes(),
    )
    .unwrap();
    assert!(board.wire(&normal_seq).is_empty());
    let wrong_kind = encode(FrameHeader::v2(0x14, old_session, REOPEN_SESSION_SEQ), &[]).unwrap();
    assert!(board.wire(&wrong_kind).is_empty());
    assert_eq!(board.telemetry(140).1.grant_id, grant);

    assert_eq!(
        board.request(old_session, REOPEN_SESSION_SEQ, reopen.clone()),
        None
    );
    assert_eq!(
        board.request(old_session, REOPEN_SESSION_SEQ, reopen.clone()),
        None
    );
    let second = board.hello(160);
    assert_eq!(first.device_id, second.device_id);
    assert_ne!(first.nonce, second.nonce);
    assert_eq!(
        board.request(
            old_session,
            1,
            HostRequest::OpenSession { nonce: first.nonce }
        ),
        None
    );
    board.ack(
        new_session,
        1,
        HostRequest::OpenSession {
            nonce: second.nonce,
        },
        0,
    );
    assert_eq!(
        board.request(old_session, REOPEN_SESSION_SEQ, reopen.clone()),
        None
    );
    assert_eq!(board.request(new_session, REOPEN_SESSION_SEQ, reopen), None);
    assert_eq!(board.telemetry(180).1.grant_id, 0);
    board.ack(new_session, 2, HostRequest::Stop, 2);
}

#[test]
#[ignore = "run using the C controller simulator in tools/verify.ps1 -FirmwareBuilds"]
fn firmware_version_and_bootsel_require_an_authorized_durable_stop() {
    let mut board = Firmware::open();
    let hello = board.hello(100);
    let session = 0x0123_4567_89AB_CDEF;
    board.ack(
        session,
        1,
        HostRequest::OpenSession { nonce: hello.nonce },
        0,
    );
    let Some(BoardMessage::Firmware { request_seq, info }) =
        board.request(session, 2, HostRequest::GetFirmware)
    else {
        panic!("firmware version is available in a read-only session");
    };
    assert_eq!(request_seq, 2);
    assert_ne!(info.version, [0; 3]);
    assert!(info.outputs_confirmed);
    assert_eq!(info.variant, Some(FirmwareVariant::Panel));
    board.ack(session, 3, HostRequest::EnterBootsel, 2);
    board.ack(
        session,
        4,
        HostRequest::SetWritePermission { enabled: true },
        0,
    );
    board.ack(session, 5, HostRequest::EnterBootsel, 4);
    board.stop_and_wait(session, 6, 100);
    let (_, stopped) = board.telemetry(2120);
    assert_eq!(stopped.applied_duty, [0; 3]);
    assert_eq!(stopped.switch_drives, 0);
    assert_eq!(
        stopped.output_state,
        bypass_core::protocol::v2::message::STOPPED
    );
    board.ack(session, 7, HostRequest::EnterBootsel, 0);
    assert_eq!(
        board.request(
            session,
            8,
            HostRequest::Start {
                confirm_uncertain: true
            }
        ),
        None
    );
    assert!(board.messages("tick 2150").is_empty());
}

#[test]
#[ignore = "run using the C controller simulator in tools/verify.ps1 -FirmwareBuilds"]
fn rust_host_and_c_board_agree_on_session_control_protection_and_durable_config() {
    let mut board = Firmware::open();
    let first = board.hello(100);
    assert_eq!(
        (first.device_id, first.control_profile),
        (0xA57E_7D05_0403_0201, PROFILE_2)
    );
    assert!(board
        .wire(&ControlPacket::new(80, 80, 80, 7, 11).encode())
        .is_empty());
    let session = 0xA57D_7E00_1234_5678;
    board.ack(
        session,
        1,
        HostRequest::OpenSession { nonce: first.nonce },
        0,
    );
    board.ack(
        session,
        2,
        HostRequest::AcquireControl { mode: HOST_MANUAL },
        2,
    );
    let (_, running) = board.telemetry(200);
    assert_eq!(
        (
            running.output_state,
            running.flow.value,
            running.temperature[4].value
        ),
        (1, 1450, 3400)
    );
    let mut config = board.config(session, 3);
    assert_eq!((config.revision, config.flow_target_ml_min), (1, 1500));
    assert_eq!(
        board.request(session, 4, HostRequest::ListProbes),
        Some(BoardMessage::Probes {
            request_seq: 4,
            roms: vec![]
        })
    );
    board.ack(
        session,
        5,
        HostRequest::SetWritePermission { enabled: true },
        0,
    );
    let grant = board
        .ack(
            session,
            6,
            HostRequest::AcquireControl { mode: HOST_MANUAL },
            0,
        )
        .grant_id;
    assert_ne!(grant, 0);
    board.ack(
        session,
        7,
        HostRequest::SetTargets {
            grant_id: grant,
            config_revision: 1,
            seen_telemetry_seq: 0,
            duty: [35, 42, 20],
            switches: 7,
        },
        0,
    );
    assert_eq!(board.exchange("output"), ["35/42/20/7"]);
    let legacy_stop = ControlPacket::new(0, 0, 0, 0, 11).encode();
    assert!(board.wire(&legacy_stop).is_empty());
    assert_eq!(board.exchange("output"), ["35/42/20/7"]);
    board.ack(
        session,
        8,
        HostRequest::ReleaseControl { grant_id: grant },
        0,
    );
    let auto = board
        .ack(
            session,
            9,
            HostRequest::AcquireControl { mode: HOST_AUTO },
            0,
        )
        .grant_id;
    assert_ne!(auto, grant);
    let (telem_seq, status) = board.telemetry(240);
    assert_eq!((status.mode, status.grant_id), (HOST_AUTO, auto));
    let targets = |seen_telemetry_seq| HostRequest::SetTargets {
        grant_id: auto,
        config_revision: 1,
        seen_telemetry_seq,
        duty: [44, 44, 22],
        switches: 7,
    };
    board.ack(session, 10, targets(telem_seq + 500), 5);
    board.ack(session, 11, targets(telem_seq), 0);
    config.flow_target_ml_min = 1600;
    config.temperature_offset_centi_c = [-125, 200, 0, 0, 0];
    board.ack(session, 12, HostRequest::WriteConfig(config.clone()), 4);
    board.stop_and_wait(session, 13, 240);
    assert_eq!(board.exchange("output"), ["0/0/0/0"]);
    assert_eq!(
        board
            .ack(session, 14, HostRequest::WriteConfig(config.clone()), 0)
            .config_revision,
        2
    );
    assert_eq!(
        board
            .ack(session, 14, HostRequest::WriteConfig(config.clone()), 0)
            .config_revision,
        2
    );
    config.revision = 2;
    assert_eq!(board.config(session, 15), config);
    assert_eq!(board.telemetry(2260).1.output_state, 2);

    board.exchange("reset");
    let second = board.hello(300);
    assert_ne!(second.nonce, first.nonce);
    assert_eq!(
        board.request(session, 1, HostRequest::OpenSession { nonce: first.nonce }),
        None
    );
    let session = session + 1;
    board.ack(
        session,
        1,
        HostRequest::OpenSession {
            nonce: second.nonce,
        },
        0,
    );
    assert_eq!(board.telemetry(340).1.output_state, 2);
    assert_eq!(board.config(session, 2), config);
    board.ack(
        session,
        3,
        HostRequest::Start {
            confirm_uncertain: false,
        },
        2,
    );
    board.ack(
        session,
        4,
        HostRequest::SetWritePermission { enabled: true },
        0,
    );
    board.ack(
        session,
        5,
        HostRequest::Start {
            confirm_uncertain: false,
        },
        0,
    );
    for ms in (380..=4780).step_by(200) {
        let (_, state) = board.telemetry(ms);
        assert_eq!(state.output_state, 0);
        let switches = match ms {
            ..2380 => 1,
            2380..4380 => 5,
            _ => 7,
        };
        assert_eq!(state.switch_drives, switches);
    }
    assert_eq!(board.telemetry(4980).1.output_state, 1);
    board.exchange("current 5100");
    board.telemetry(5000);
    assert_eq!(board.telemetry(5020).1.output_state, 3);
    assert_eq!(board.exchange("output"), ["0/0/0/0"]);
    board.exchange("current 600");
    board.telemetry(5040);
    board.ack(session, 6, HostRequest::ClearOcp, 0);
    assert_eq!(board.telemetry(5060).1.output_state, 4);
    assert_eq!(board.exchange("output"), ["0/0/0/0"]);
}

#[test]
#[ignore = "run using the C controller simulator in tools/verify.ps1 -FirmwareBuilds"]
fn prepared_shutdown_and_standby_wake_cross_the_real_codec() {
    let mut board = Firmware::open();
    let session = 762;
    let hello = board.hello(100);
    board.ack(
        session,
        1,
        HostRequest::OpenSession { nonce: hello.nonce },
        0,
    );
    let request = HostRequest::PowerControl {
        prepare: true,
        id: 0xA57E7D,
        revision: 1,
        mode: 0,
        grant: 0,
    };
    board.ack(session, 2, request.clone(), 2);
    board.ack(
        session,
        3,
        HostRequest::SetWritePermission { enabled: true },
        0,
    );
    board.ack(session, 4, request.clone(), 0);
    board.ack(session, 4, request, 0);
    board.exchange("link 0");
    board.exchange("vbus 0");
    for ms in (200..=3200).step_by(200) {
        board.exchange(&format!("tick {ms}"));
    }
    assert_ne!(board.exchange("output"), ["0/0/0/0"]);
    for ms in (3300..=5200).step_by(100) {
        board.exchange(&format!("tick {ms}"));
    }
    assert_eq!(board.exchange("output"), ["0/0/0/0"]);
    board.exchange("reset");
    board.exchange("tick 5300");
    board.exchange("vbus 1");
    for ms in (5400..=10400).step_by(200) {
        board.exchange(&format!("tick {ms}"));
    }
    let hello = board.hello(10500);
    board.ack(
        session + 1,
        1,
        HostRequest::OpenSession { nonce: hello.nonce },
        0,
    );
    let Some(BoardMessage::Power {
        request_seq: 2,
        status,
    }) = board.request(session + 1, 2, HostRequest::GetPower)
    else {
        panic!("missing wake report");
    };
    assert_eq!(
        (
            status.state,
            status.shutdown_id,
            status.passed,
            status.stage
        ),
        (3, 0xA57E7D, 7, 5)
    );
    let (_, t) = board.telemetry(10600);
    assert_eq!((t.mode, t.output_state, t.switch_drives), (0, 1, 7));
}
