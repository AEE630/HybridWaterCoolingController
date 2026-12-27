//! USB CDC v2.0 board messages and host requests.

use super::{encode, Frame, FrameError, FrameHeader};
use serde::{Deserialize, Serialize};
use std::fmt;

const HELLO: u8 = 0x01;
const OPEN_SESSION: u8 = 0x02;
const TELEMETRY: u8 = 0x03;
const ACK: u8 = 0x04;
const DIAGNOSTIC: u8 = 0x05;
const REOPEN_SESSION: u8 = 0x06;
const SET_WRITE_PERMISSION: u8 = 0x10;
const ACQUIRE_CONTROL: u8 = 0x11;
const RELEASE_CONTROL: u8 = 0x12;
const SET_TARGETS: u8 = 0x13;
const STOP: u8 = 0x14;
const CLEAR_OCP: u8 = 0x15;
const START: u8 = 0x16;
const GET_CONFIG: u8 = 0x20;
const CONFIG: u8 = 0x21;
const WRITE_CONFIG: u8 = 0x22;
const LIST_PROBES: u8 = 0x23;
const PROBES: u8 = 0x24;
const GET_POWER: u8 = 0x34;
const POWER: u8 = 0x35;
const POWER_CONTROL: u8 = 0x36;
const GET_FIRMWARE: u8 = 0x25;
const FIRMWARE: u8 = 0x26;
const ENTER_BOOTSEL: u8 = 0x27;
const GET_TEMPERATURE_CALIBRATION: u8 = 0x28;
const TEMPERATURE_CALIBRATION: u8 = 0x29;
const SET_TEMPERATURE_CALIBRATION: u8 = 0x2A;
const GET_PROBE_TEMPERATURES: u8 = 0x2B;
const PROBE_TEMPERATURES: u8 = 0x2C;
const GET_TUNING: u8 = 0x30;
const TUNING: u8 = 0x31;
const SET_TUNING: u8 = 0x32;
const FAN_CALIBRATION: u8 = 0x33;
const CONFIG_LEN: usize = 55;
const TUNING_LEN: usize = 48;
const WATER_POINTS: usize = 4;

pub const PROFILE_1: u16 = 1;
pub const PROFILE_2: u16 = 2;
pub const HOST_MANUAL: u8 = 2;
pub const HOST_AUTO: u8 = 3;
pub const RUNNING: u8 = 1;
pub const STOPPED: u8 = 2;
pub const STORAGE_ERROR: u16 = 1 << 6;
pub const STOPPED_FLAG: u16 = 1 << 7;
pub const REOPEN_SESSION_SEQ: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hello {
    pub device_id: u64,
    pub nonce: u64,
    pub control_profile: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ack {
    pub request_seq: u32,
    pub result: u8,
    pub grant_id: u32,
    pub config_revision: u32,
}

impl Ack {
    pub fn refusal(self) -> Option<&'static str> {
        Some(match self.result {
            0 => return None,
            1 => "invalid_payload",
            2 => "write_not_authorized",
            3 => "grant_not_current",
            4 => "board_state_blocked",
            5 => "stale_telemetry",
            6 => "config_revision_conflict",
            7 => "board_save_failed",
            8 => "unsupported_action",
            9 => "calibration_needs_samples",
            10 => "calibration_bad_fit",
            _ => "unknown_result",
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sample<T> {
    pub value: T,
    pub quality: u8,
    pub age_ms: u32,
    pub seq: u32,
}

impl<T> Sample<T> {
    pub fn usable(&self, elapsed_ms: u32, max_age_ms: u32) -> bool {
        self.quality == 1 && self.seq != 0 && self.age_ms.saturating_add(elapsed_ms) <= max_age_ms
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Telemetry {
    pub uptime_ms: u32,
    pub mode: u8,
    pub output_state: u8,
    pub flags: u16,
    pub grant_id: u32,
    pub config_revision: u32,
    pub applied_duty: [u8; 3],
    pub switch_drives: u8,
    pub rpm: [u16; 3],
    pub rpm_valid: u8,
    pub current_ma: i32,
    pub current_quality: u8,
    pub current_age_ms: u32,
    pub flow: Sample<u32>,
    pub temperature: [Sample<i16>; 5],
    pub ambient_preferred: u8,
    pub ambient_active: u8,
    pub pump_loop: u8,
    pub fan_loop: u8,
}

pub type ProbeRom = [u8; 8];

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WaterPoint {
    pub temperature_centi_c: u16,
    pub floor: [u8; 2],
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tuning {
    pub gains: [u16; 4],
    pub fan_target_centi_c: u16,
    pub minimum: [u8; 2],
    pub maximum: [u8; 2],
    pub rise_pct_s: [u16; 2],
    pub fall_pct_s: [u16; 2],
    pub flow_stop_ms: u16,
    pub water: Vec<WaterPoint>,
    pub fan_start_duty: u8,
    pub fan_fault_duty: u8,
    pub fan_retries: u8,
    pub fan_spinup_ms: u16,
    pub fan_retry_ms: u16,
}

impl Tuning {
    pub fn validate(&self) -> Result<(), MessageError> {
        let fan_duties = [self.fan_start_duty, self.fan_fault_duty];
        if self.fan_target_centi_c > 10000
            || (self.flow_stop_ms != 0 && !(400..=3000).contains(&self.flow_stop_ms))
            || self.minimum.iter().zip(self.maximum).any(|(&min, max)| min > max || max > 100)
            || self.water.len() > WATER_POINTS
            || self.water.iter().any(|point| {
                point.temperature_centi_c > 10000
                    || point.floor.iter().zip(self.maximum).any(|(&floor, max)| floor > max)
            })
            || self.water.windows(2).any(|pair| {
                pair[0].temperature_centi_c >= pair[1].temperature_centi_c
                    || pair[0].floor.iter().zip(pair[1].floor).any(|(&first, second)| first > second)
            })
            || fan_duties.iter().any(|&duty| duty > 100)
            || (self.fan_retries != 0
                && (self.minimum[1] == 0 || self.fan_spinup_ms < 400 || self.fan_retry_ms < 200
                    || fan_duties.iter().any(|duty| !(self.minimum[1]..=self.maximum[1]).contains(duty))))
        {
            return Err(MessageError::InvalidField);
        }
        Ok(())
    }

    fn encode(&self, payload: &mut Vec<u8>) {
        for value in self.gains { payload.extend(value.to_le_bytes()); }
        payload.extend(self.fan_target_centi_c.to_le_bytes());
        payload.extend(self.minimum);
        payload.extend(self.maximum);
        for value in self.rise_pct_s.into_iter().chain(self.fall_pct_s) { payload.extend(value.to_le_bytes()); }
        payload.extend(self.flow_stop_ms.to_le_bytes());
        payload.push(self.water.len() as u8);
        for point in &self.water {
            payload.extend(point.temperature_centi_c.to_le_bytes());
            payload.extend(point.floor);
        }
        payload.resize(payload.len() + 4 * (WATER_POINTS - self.water.len()), 0);
        payload.extend([self.fan_start_duty, self.fan_fault_duty, self.fan_retries]);
        payload.extend(self.fan_spinup_ms.to_le_bytes());
        payload.extend(self.fan_retry_ms.to_le_bytes());
    }

    fn read(p: &mut Payload<'_>) -> Result<Self, MessageError> {
        let gains = std::array::from_fn(|_| p.u16());
        let fan_target_centi_c = p.u16();
        let minimum = p.take();
        let maximum = p.take();
        let rise_pct_s = std::array::from_fn(|_| p.u16());
        let fall_pct_s = std::array::from_fn(|_| p.u16());
        let flow_stop_ms = p.u16();
        let count = usize::from(p.u8());
        if count > WATER_POINTS { return Err(MessageError::InvalidField); }
        let mut water = Vec::with_capacity(count);
        for i in 0..WATER_POINTS {
            let point = WaterPoint { temperature_centi_c: p.u16(), floor: p.take() };
            if i < count { water.push(point); }
        }
        let tuning = Self {
            gains, fan_target_centi_c, minimum, maximum, rise_pct_s, fall_pct_s, flow_stop_ms, water,
            fan_start_duty: p.u8(), fan_fault_duty: p.u8(), fan_retries: p.u8(),
            fan_spinup_ms: p.u16(), fan_retry_ms: p.u16(),
        };
        tuning.validate()?;
        Ok(tuning)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TuningStatus {
    pub revision: u32,
    pub saved: bool,
    pub trial: bool,
    pub fan_attempts: u8,
    pub fan_flags: u8,
    pub water_floor: Option<[u8; 2]>,
    pub fan_calibration: FanCalibrationStatus,
    pub stored: Tuning,
    pub effective: Tuning,
    pub rate_limits: u8,
    pub automatic_feedback: Option<[u8; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FanCalibrationSpec {
    pub ceiling: u8,
    pub step: u8,
    pub dwell_ms: u16,
    pub max_water_centi_c: u16,
}

impl FanCalibrationSpec {
    pub fn valid(self) -> bool {
        self.step != 0 && self.ceiling > self.step && self.ceiling <= 100
            && self.dwell_ms >= 400 && (1..=5000).contains(&self.max_water_centi_c)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct FanCalibrationStatus {
    pub phase: u8,
    pub runs: u8,
    pub duty: u8,
    pub starting: u8,
    pub sustaining: u8,
}

impl FanCalibrationStatus {
    pub fn active(self) -> bool {
        (1..=4).contains(&self.phase)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[repr(u8)]
#[serde(rename_all = "snake_case")]
pub enum TuneAction {
    Try = 1,
    Cancel = 2,
    Save = 3,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub revision: u32,
    pub flow_target_ml_min: u32,
    pub flow_k_ppl: u32,
    pub ambient_preferred: u8,
    pub temperature_offset_centi_c: [i16; 5],
    pub probe_rom: [ProbeRom; 4],
}

impl Config {
    pub fn validate(&self) -> Result<(), MessageError> {
        let probes = &self.probe_rom;
        if !(1..=30_000).contains(&self.flow_target_ml_min)
            || !(1..=100_000).contains(&self.flow_k_ppl)
            || !(1..=2).contains(&self.ambient_preferred)
            || self
                .temperature_offset_centi_c
                .iter()
                .any(|value| !(-2000..=2000).contains(value))
            || probes.iter().enumerate().any(|(index, rom)| {
                *rom != [0; 8] && (!valid_probe_rom(rom) || probes[..index].contains(rom))
            })
        {
            return Err(MessageError::InvalidField);
        }
        Ok(())
    }

    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(CONFIG_LEN);
        bytes.extend(self.revision.to_le_bytes());
        bytes.extend(self.flow_target_ml_min.to_le_bytes());
        bytes.extend(self.flow_k_ppl.to_le_bytes());
        bytes.push(self.ambient_preferred);
        for offset in self.temperature_offset_centi_c {
            bytes.extend(offset.to_le_bytes());
        }
        for rom in self.probe_rom {
            bytes.extend(rom);
        }
        bytes
    }

    fn read(bytes: &mut Payload<'_>) -> Self {
        Self {
            revision: bytes.u32(),
            flow_target_ml_min: bytes.u32(),
            flow_k_ppl: bytes.u32(),
            ambient_preferred: bytes.u8(),
            temperature_offset_centi_c: std::array::from_fn(|_| bytes.i16()),
            probe_rom: std::array::from_fn(|_| bytes.take()),
        }
    }
}

pub fn valid_probe_rom(rom: &ProbeRom) -> bool {
    let mut crc = 0_u8;
    for byte in &rom[..7] {
        crc ^= byte;
        for _ in 0..8 {
            crc = if crc & 1 == 0 {
                crc >> 1
            } else {
                (crc >> 1) ^ 0x8C
            };
        }
    }
    rom[0] == 0x28 && crc == rom[7]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FirmwareVariant {
    Panel = 1,
    Headless = 2,
    DisplayOnly = 3,
    PanelDma = 4,
    V1Backport = 5,
    V1BackportUsbRecovery = 6,
}

impl FirmwareVariant {
    pub fn from_wire(id: u8) -> Option<Self> {
        match id {
            1 => Some(Self::Panel),
            2 => Some(Self::Headless),
            3 => Some(Self::DisplayOnly),
            4 => Some(Self::PanelDma),
            5 => Some(Self::V1Backport),
            6 => Some(Self::V1BackportUsbRecovery),
            _ => None,
        }
    }

    pub fn is_backport(self) -> bool {
        matches!(self, Self::V1Backport | Self::V1BackportUsbRecovery)
    }

    pub fn release_name(self) -> &'static str {
        match self {
            Self::Panel => "panel",
            Self::Headless => "headless",
            Self::DisplayOnly => "display-only",
            Self::PanelDma => "panel-dma",
            Self::V1Backport => "v1backport",
            Self::V1BackportUsbRecovery => "v1backport-usb-recovery",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FirmwareInfo {
    pub version: [u16; 3],
    pub outputs_confirmed: bool,
    pub variant: Option<FirmwareVariant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CalibrationAction {
    Begin = 1,
    Save,
    Cancel,
    Reset,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CurveSummary {
    pub raw_min: u16,
    pub raw_max: u16,
    pub rmse_centi_c: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemperatureCalibration {
    pub revision: u32,
    pub probes_bound: bool,
    pub collecting: bool,
    pub ready: bool,
    pub settling: bool,
    pub waiting_for_slow_cooling: bool,
    pub samples: u16,
    pub bins: u8,
    pub cold_bin: u8,
    pub hot_bin: u8,
    pub cold_target_centi_c: u16,
    pub curves: Option<[CurveSummary; 2]>,
}

impl TemperatureCalibration {
    fn read(p: &mut Payload<'_>) -> Result<Self, MessageError> {
        let revision = p.u32();
        let flags = p.u8();
        let samples = p.u16();
        let bins = p.u8();
        let cold_bin = p.u8();
        let hot_bin = p.u8();
        let cold_target_centi_c = p.u16();
        let curves: [CurveSummary; 2] = std::array::from_fn(|_| CurveSummary {
            raw_min: p.u16(),
            raw_max: p.u16(),
            rmse_centi_c: p.u16(),
        });
        let probes_bound = flags & 1 != 0;
        let collecting = flags & 2 != 0;
        let ready = flags & 4 != 0;
        let saved = flags & 8 != 0;
        let settling = flags & 16 != 0;
        let waiting_for_slow_cooling = flags & 32 != 0;
        if flags & !63 != 0
            || ((collecting || saved) && (!probes_bound || revision == 0))
            || (ready
                && (!collecting
                    || settling
                    || samples < 120
                    || bins < 12
                    || hot_bin.saturating_sub(cold_bin) < 15
                    || u16::from(cold_bin) * 100 > cold_target_centi_c))
            || (!collecting
                && (settling
                    || waiting_for_slow_cooling
                    || samples != 0
                    || cold_target_centi_c != 0))
            || (settling && waiting_for_slow_cooling)
            || cold_target_centi_c > 6900
            || bins > 86
            || hot_bin > 85
            || cold_bin > hot_bin
            || (bins == 0 && (cold_bin != 0 || hot_bin != 0))
            || samples < u16::from(bins) * 4
            || (saved
                && curves.iter().any(|curve| {
                    curve.raw_max > 8500
                        || curve.raw_max.saturating_sub(curve.raw_min) < 1200
                        || curve.rmse_centi_c > 25
                }))
            || (!saved && curves != [CurveSummary::default(); 2])
        {
            return Err(MessageError::InvalidField);
        }
        Ok(Self {
            revision,
            probes_bound,
            collecting,
            ready,
            settling,
            waiting_for_slow_cooling,
            samples,
            bins,
            cold_bin,
            hot_bin,
            cold_target_centi_c,
            curves: saved.then_some(curves),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PowerStatus {
    pub vbus: u8,
    pub edge_ms: u32,
    pub state: u8,
    pub shutdown_id: u64,
    pub stage: u8,
    pub passed: u8,
    pub stalled: u8,
    pub invalid: u8,
    pub boot_reason: u8,
    pub stop_reason: u8,
    pub last_low_ms: u32,
    pub delta_ma: [i16; 3],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoardMessage {
    Hello(Hello),
    Telemetry(Telemetry),
    Ack(Ack),
    Diagnostic(String),
    Config {
        request_seq: u32,
        config: Config,
    },
    ProbeTemperatures {
        request_seq: u32,
        readings: Vec<(ProbeRom, Option<i16>)>,
    },
    Probes {
        request_seq: u32,
        roms: Vec<ProbeRom>,
    },
    Power { request_seq: u32, status: PowerStatus },
    Firmware {
        request_seq: u32,
        info: FirmwareInfo,
    },
    TemperatureCalibration {
        request_seq: u32,
        status: TemperatureCalibration,
    },
    Tuning { request_seq: u32, status: TuningStatus },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostRequest {
    OpenSession {
        nonce: u64,
    },
    ReopenSession {
        nonce: u64,
    },
    SetWritePermission {
        enabled: bool,
    },
    AcquireControl {
        mode: u8,
    },
    ReleaseControl {
        grant_id: u32,
    },
    SetTargets {
        grant_id: u32,
        config_revision: u32,
        seen_telemetry_seq: u32,
        duty: [u8; 3],
        switches: u8,
    },
    Stop,
    ClearOcp,
    Start {
        confirm_uncertain: bool,
    },
    GetConfig,
    WriteConfig(Config),
    ListProbes,
    GetProbeTemperatures,
    GetPower,
    PowerControl { prepare: bool, id: u64, revision: u32, mode: u8, grant: u32 },
    GetFirmware,
    EnterBootsel,
    GetTemperatureCalibration,
    SetTemperatureCalibration {
        action: CalibrationAction,
        revision: u32,
        cold_target_centi_c: u16,
    },
    GetTuning,
    SetTuning { action: TuneAction, revision: u32, settings: Option<Tuning> },
    FanCalibration { revision: u32, spec: Option<FanCalibrationSpec> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageError {
    InvalidHeader,
    WrongLength,
    InvalidField,
    UnknownKind(u8),
    Frame(FrameError),
}

impl fmt::Display for MessageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHeader => f.write_str("invalid message header"),
            Self::WrongLength => f.write_str("invalid message payload length"),
            Self::InvalidField => f.write_str("invalid message field"),
            Self::UnknownKind(kind) => write!(f, "unknown board message type {kind:#04x}"),
            Self::Frame(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for MessageError {}

impl HostRequest {
    pub fn encode(&self, session_id: u64, seq: u32) -> Result<Vec<u8>, MessageError> {
        if session_id == 0
            || seq == 0
            || (seq == REOPEN_SESSION_SEQ) != matches!(self, Self::ReopenSession { .. })
        {
            return Err(MessageError::InvalidHeader);
        }
        let (kind, payload) = match self {
            Self::OpenSession { nonce } if *nonce != 0 && seq == 1 => {
                (OPEN_SESSION, nonce.to_le_bytes().to_vec())
            }
            Self::ReopenSession { nonce } if *nonce != 0 => {
                (REOPEN_SESSION, nonce.to_le_bytes().to_vec())
            }
            Self::SetWritePermission { enabled } => {
                (SET_WRITE_PERMISSION, vec![u8::from(*enabled)])
            }
            Self::AcquireControl { mode } if matches!(*mode, HOST_MANUAL | HOST_AUTO) => {
                (ACQUIRE_CONTROL, vec![*mode])
            }
            Self::ReleaseControl { grant_id } if *grant_id != 0 => {
                (RELEASE_CONTROL, grant_id.to_le_bytes().to_vec())
            }
            Self::SetTargets {
                grant_id,
                config_revision,
                seen_telemetry_seq,
                duty,
                switches,
            } if *grant_id != 0 && duty.iter().all(|duty| *duty <= 100) && *switches <= 7 => {
                let mut bytes = Vec::with_capacity(16);
                for value in [grant_id, config_revision, seen_telemetry_seq] {
                    bytes.extend(value.to_le_bytes());
                }
                bytes.extend(duty);
                bytes.push(*switches);
                (SET_TARGETS, bytes)
            }
            Self::Stop => (STOP, vec![]),
            Self::ClearOcp => (CLEAR_OCP, vec![]),
            Self::Start { confirm_uncertain } => (START, vec![u8::from(*confirm_uncertain)]),
            Self::GetConfig => (GET_CONFIG, vec![]),
            Self::WriteConfig(config) => {
                config.validate()?;
                (WRITE_CONFIG, config.encode())
            }
            Self::GetProbeTemperatures => (GET_PROBE_TEMPERATURES, vec![]),
            Self::ListProbes => (LIST_PROBES, vec![]),
            Self::GetPower => (GET_POWER, vec![]),
            Self::PowerControl { prepare, id, revision, mode, grant } => {
                if *id == 0 || *mode > HOST_AUTO || *revision == 0 {
                    return Err(MessageError::InvalidField);
                }
                let mut data = vec![u8::from(*prepare)];
                data.extend(id.to_le_bytes());
                data.extend(revision.to_le_bytes());
                data.push(*mode);
                data.extend(grant.to_le_bytes());
                (POWER_CONTROL, data)
            }
            Self::GetFirmware => (GET_FIRMWARE, vec![]),
            Self::EnterBootsel => (ENTER_BOOTSEL, vec![]),
            Self::GetTemperatureCalibration => (GET_TEMPERATURE_CALIBRATION, vec![]),
            Self::GetTuning => (GET_TUNING, vec![]),
            Self::FanCalibration { revision, spec } if *revision != 0 && spec.is_none_or(FanCalibrationSpec::valid) => {
                let mut payload = vec![if spec.is_some() { 1 } else { 2 }];
                payload.extend(revision.to_le_bytes());
                if let Some(spec) = spec {
                    payload.extend([spec.ceiling, spec.step]);
                    payload.extend(spec.dwell_ms.to_le_bytes());
                    payload.extend(spec.max_water_centi_c.to_le_bytes());
                }
                (FAN_CALIBRATION, payload)
            }
            Self::SetTuning { action, revision, settings }
                if *revision != 0 && (*action == TuneAction::Cancel) == settings.is_none() =>
            {
                let mut payload = vec![*action as u8];
                payload.extend(revision.to_le_bytes());
                if let Some(settings) = settings {
                    settings.validate()?;
                    settings.encode(&mut payload);
                }
                (SET_TUNING, payload)
            }
            Self::SetTemperatureCalibration {
                action,
                revision,
                cold_target_centi_c,
            } if (*action == CalibrationAction::Begin && *cold_target_centi_c <= 6900)
                || (*action != CalibrationAction::Begin && *cold_target_centi_c == 0) =>
            {
                let mut payload = vec![*action as u8];
                payload.extend(revision.to_le_bytes());
                payload.extend(cold_target_centi_c.to_le_bytes());
                (SET_TEMPERATURE_CALIBRATION, payload)
            }
            _ => return Err(MessageError::InvalidField),
        };
        encode(FrameHeader::v2(kind, session_id, seq), &payload).map_err(MessageError::Frame)
    }
}

impl BoardMessage {
    pub fn decode(frame: &Frame) -> Result<Self, MessageError> {
        let h = frame.header;
        if h.major != 2
            || h.minor != 0
            || (h.kind == HELLO && (h.session_id != 0 || h.seq != 0))
            || (h.kind != HELLO && (h.session_id == 0 || h.seq == 0))
        {
            return Err(MessageError::InvalidHeader);
        }
        let data = frame.payload.as_slice();
        let mut p = Payload(data);
        let message = match h.kind {
            HELLO => {
                p.exactly(18)?;
                let hello = Hello {
                    device_id: p.u64(),
                    nonce: p.u64(),
                    control_profile: p.u16(),
                };
                if hello.device_id == 0 || hello.nonce == 0 {
                    return Err(MessageError::InvalidField);
                }
                Self::Hello(hello)
            }
            TELEMETRY => {
                p.exactly(108)?;
                Self::Telemetry(read_telemetry(&mut p)?)
            }
            ACK => {
                p.exactly(13)?;
                let ack = Ack {
                    request_seq: p.u32(),
                    result: p.u8(),
                    grant_id: p.u32(),
                    config_revision: p.u32(),
                };
                if ack.request_seq == 0 || ack.result > 10 {
                    return Err(MessageError::InvalidField);
                }
                Self::Ack(ack)
            }
            CONFIG => {
                p.exactly(4 + CONFIG_LEN)?;
                let request_seq = p.u32();
                let config = Config::read(&mut p);
                if request_seq == 0 || config.revision == 0 {
                    return Err(MessageError::InvalidField);
                }
                config.validate()?;
                Self::Config {
                    request_seq,
                    config,
                }
            }
            POWER => {
                p.exactly(34)?;
                let request_seq = p.u32();
                let status = PowerStatus {
                    vbus: p.u8(), edge_ms: p.u32(), state: p.u8(), shutdown_id: p.u64(),
                    stage: p.u8(), passed: p.u8(), stalled: p.u8(), invalid: p.u8(),
                    boot_reason: p.u8(), stop_reason: p.u8(),
                    last_low_ms: p.u32(), delta_ma: std::array::from_fn(|_| p.i16()),
                };
                if request_seq == 0 || status.vbus > 7 || status.state > 4 || status.stage > 5
                    || status.boot_reason > 4 || status.stop_reason > 8
                    || (status.passed | status.stalled | status.invalid) > 7
                    || (status.passed & (status.stalled | status.invalid)) != 0
                    || status.stalled & status.invalid != 0
                    || (matches!(status.state, 1..=3) != (status.shutdown_id != 0))
                {
                    return Err(MessageError::InvalidField);
                }
                Self::Power { request_seq, status }
            }
            FIRMWARE => {
                if !matches!(data.len(), 11 | 12) {
                    return Err(MessageError::WrongLength);
                }
                let request_seq = p.u32();
                let version = std::array::from_fn(|_| p.u16());
                let profile = p.u8();
                if request_seq == 0 || profile > 1 {
                    return Err(MessageError::InvalidField);
                }
                Self::Firmware {
                    request_seq,
                    info: FirmwareInfo {
                        version,
                        outputs_confirmed: profile != 0,
                        variant: data.get(11).copied().and_then(FirmwareVariant::from_wire),
                    },
                }
            }
            PROBES | PROBE_TEMPERATURES => {
                if data.len() < 5 {
                    return Err(MessageError::WrongLength);
                }
                let request_seq = p.u32();
                let count = usize::from(p.u8());
                let with_temperature = h.kind == PROBE_TEMPERATURES;
                p.exactly(count * if with_temperature { 10 } else { 8 })?;
                if request_seq == 0 || count > 16 {
                    return Err(MessageError::InvalidField);
                }
                let mut readings = Vec::with_capacity(count);
                for _ in 0..count {
                    let rom = p.take();
                    if !valid_probe_rom(&rom) || readings.iter().any(|(seen, _)| *seen == rom) {
                        return Err(MessageError::InvalidField);
                    }
                    let value = if with_temperature {
                        match p.i16() {
                            i16::MIN => None,
                            t @ -5500..=12500 => Some(t),
                            _ => return Err(MessageError::InvalidField),
                        }
                    } else {
                        None
                    };
                    readings.push((rom, value));
                }
                if with_temperature {
                    Self::ProbeTemperatures { request_seq, readings }
                } else {
                    Self::Probes {
                        request_seq,
                        roms: readings.into_iter().map(|(rom, _)| rom).collect(),
                    }
                }
            }
            TEMPERATURE_CALIBRATION => {
                p.exactly(28)?;
                let request_seq = p.u32();
                if request_seq == 0 {
                    return Err(MessageError::InvalidField);
                }
                Self::TemperatureCalibration {
                    request_seq,
                    status: TemperatureCalibration::read(&mut p)?,
                }
            }
            TUNING => {
                p.exactly(22 + 2 * TUNING_LEN)?;
                let request_seq = p.u32();
                let revision = p.u32();
                let flags = p.u8();
                let fan_attempts = p.u8();
                let fan_flags = p.u8();
                let water_valid = p.u8();
                let water_floor: [u8; 2] = p.take();
                let fan_calibration = FanCalibrationStatus {
                    phase: p.u8(), runs: p.u8(), duty: p.u8(), starting: p.u8(), sustaining: p.u8(),
                };
                if request_seq == 0 || flags > 3 || fan_flags > 3 || water_valid > 1
                    || water_floor.iter().any(|&duty| duty > 100)
                    || (water_valid == 0 && water_floor != [0; 2])
                    || fan_calibration.phase > 6 || fan_calibration.runs > 3
                    || [fan_calibration.duty, fan_calibration.starting, fan_calibration.sustaining]
                        .into_iter().any(|duty| duty > 100)
                {
                    return Err(MessageError::InvalidField);
                }
                let stored = Tuning::read(&mut p)?;
                let effective = Tuning::read(&mut p)?;
                let control_flags = p.u8();
                let feedback: [u8; 2] = p.take();
                let trial = flags & 2 != 0;
                if (!trial && stored != effective) || (revision == 0 && flags != 0)
                    || control_flags > 31 || feedback.iter().any(|&duty| duty > 100)
                    || (control_flags & 16 == 0 && (control_flags != 0 || feedback != [0; 2]))
                {
                    return Err(MessageError::InvalidField);
                }
                Self::Tuning {
                    request_seq, status: TuningStatus {
                        revision, saved: flags & 1 != 0, trial, fan_attempts, fan_flags,
                        water_floor: (water_valid != 0).then_some(water_floor),
                        fan_calibration, stored, effective, rate_limits: control_flags & 15,
                        automatic_feedback: (control_flags & 16 != 0).then_some(feedback),
                    },
                }
            }
            DIAGNOSTIC => Self::Diagnostic(
                String::from_utf8(data.to_vec()).map_err(|_| MessageError::InvalidField)?,
            ),
            kind => return Err(MessageError::UnknownKind(kind)),
        };
        Ok(message)
    }
}

fn read_telemetry(p: &mut Payload<'_>) -> Result<Telemetry, MessageError> {
    let t = Telemetry {
        uptime_ms: p.u32(),
        mode: p.u8(),
        output_state: p.u8(),
        flags: p.u16(),
        grant_id: p.u32(),
        config_revision: p.u32(),
        applied_duty: p.take(),
        switch_drives: p.u8(),
        rpm: std::array::from_fn(|_| p.u16()),
        rpm_valid: p.u8(),
        current_ma: i32::from_le_bytes(p.take()),
        current_quality: p.u8(),
        current_age_ms: p.u32(),
        flow: Sample {
            value: p.u32(),
            quality: p.u8(),
            age_ms: p.u32(),
            seq: p.u32(),
        },
        temperature: std::array::from_fn(|_| Sample {
            value: p.i16(),
            quality: p.u8(),
            age_ms: p.u32(),
            seq: p.u32(),
        }),
        ambient_preferred: p.u8(),
        ambient_active: p.u8(),
        pump_loop: p.u8(),
        fan_loop: p.u8(),
    };
    if t.mode > HOST_AUTO
        || t.output_state > 5
        || t.flags > 255
        || t.applied_duty.iter().any(|duty| *duty > 100)
        || t.switch_drives > 7
        || t.rpm_valid > 7
        || t.current_quality > 5
        || !sample_valid(&t.flow, 6)
        || t.temperature.iter().any(|sample| !sample_valid(sample, 5))
        || !(1..=2).contains(&t.ambient_preferred)
        || t.ambient_active > 2
        || t.pump_loop > 4
        || t.fan_loop > 4
    {
        return Err(MessageError::InvalidField);
    }
    Ok(t)
}

fn sample_valid<T>(sample: &Sample<T>, max_quality: u8) -> bool {
    sample.quality <= max_quality
        && (sample.quality != 1 || (sample.seq != 0 && sample.age_ms != u32::MAX))
}

// Callers verify the exact payload length before reading sequential fields.
struct Payload<'a>(&'a [u8]);

impl Payload<'_> {
    fn exactly(&self, len: usize) -> Result<(), MessageError> {
        if self.0.len() == len {
            Ok(())
        } else {
            Err(MessageError::WrongLength)
        }
    }

    fn take<const N: usize>(&mut self) -> [u8; N] {
        let (bytes, left) = self.0.split_at(N);
        self.0 = left;
        bytes.try_into().expect("length checked before decoding")
    }

    fn u8(&mut self) -> u8 {
        self.take::<1>()[0]
    }
    fn i16(&mut self) -> i16 {
        i16::from_le_bytes(self.take())
    }
    fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.take())
    }
    fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.take())
    }
    fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.take())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuning_uses_the_shared_request_and_response_vectors() {
        const SESSION_ID: u64 = 0x0123_4567_89AB_CDEF;
        assert_eq!(HostRequest::GetTuning.encode(SESSION_ID, 14).unwrap(), shared_wire("GET_TUNING"));
        let BoardMessage::Tuning { request_seq, status } =
            BoardMessage::decode(&shared_board_frame("TUNING_TRIAL")).unwrap() else {
                panic!("expected tuning readback");
            };
        assert_eq!(request_seq, 15);
        assert_eq!(status.revision, 4);
        assert!(!status.saved && status.trial);
        assert_eq!(status.stored.flow_stop_ms, 0);
        assert_eq!(status.effective.flow_stop_ms, 0);
        assert_eq!(status.effective.water[1].floor, [75, 65]);
        assert_eq!(status.water_floor, Some([45, 35]));
        assert_eq!(status.rate_limits, 2);
        assert_eq!(status.automatic_feedback, Some([40, 35]));
        let request = HostRequest::SetTuning {
            action: TuneAction::Try, revision: status.revision, settings: Some(status.effective),
        };
        assert_eq!(request.encode(SESSION_ID, 15).unwrap(), shared_wire("TRY_TUNING"));
    }
    use crate::protocol::v2::{FrameDecoder, ReceivedFrame};

    fn shared_wire(name: &str) -> Vec<u8> {
        let fixtures = include_str!("../../../../../../../tests/fixtures/usb-cdc/frames.txt");
        let hex = fixtures
            .lines()
            .find_map(|line| {
                let mut cols = line.split_ascii_whitespace();
                (cols.next() == Some("v2") && cols.next() == Some(name))
                    .then(|| cols.next().unwrap())
            })
            .unwrap();
        (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect()
    }

    fn shared_board_frame(name: &str) -> Frame {
        let mut decoder = FrameDecoder::new();
        let ReceivedFrame::V2(frame) = shared_wire(name)
            .into_iter()
            .find_map(|byte| decoder.push(byte))
            .unwrap()
            .unwrap()
        else {
            panic!("version")
        };
        frame
    }

    #[test]
    fn typed_targets_and_hello_match_the_shared_vectors() {
        let typed = HostRequest::SetTargets {
            grant_id: 1,
            config_revision: 4,
            seen_telemetry_seq: 25,
            duty: [40, 40, 15],
            switches: 7,
        };
        assert_eq!(
            typed.encode(0x0123_4567_89AB_CDEF, 4).unwrap(),
            shared_wire("SET_TARGETS")
        );
        let reopen = HostRequest::ReopenSession {
            nonce: 0x1122_3344_5566_7788,
        };
        assert_eq!(
            reopen
                .encode(0x0123_4567_89AB_CDEF, REOPEN_SESSION_SEQ)
                .unwrap(),
            shared_wire("REOPEN_SESSION")
        );
        assert_eq!(reopen.encode(1, 2), Err(MessageError::InvalidHeader));
        assert_eq!(
            HostRequest::Stop.encode(1, REOPEN_SESSION_SEQ),
            Err(MessageError::InvalidHeader)
        );
        assert_eq!(
            BoardMessage::decode(&shared_board_frame("HELLO")),
            Ok(BoardMessage::Hello(Hello {
                device_id: 0xA57E_7D05_0403_0201,
                nonce: 0x1122_3344_5566_7788,
                control_profile: PROFILE_2,
            }))
        );
        let session = 0x0123_4567_89AB_CDEF;
        assert_eq!(
            HostRequest::GetFirmware.encode(session, 6).unwrap(),
            shared_wire("GET_FIRMWARE")
        );
        assert_eq!(
            HostRequest::EnterBootsel.encode(session, 7).unwrap(),
            shared_wire("ENTER_BOOTSEL")
        );
        assert_eq!(
            BoardMessage::decode(&shared_board_frame("FIRMWARE")).unwrap(),
            BoardMessage::Firmware {
                request_seq: 6,
                info: FirmwareInfo {
                    version: [0, 2, 0],
                    outputs_confirmed: true,
                    variant: None,
                },
            },
        );
        let mut frame = shared_board_frame("FIRMWARE_HEADLESS");
        for (id, expected) in [
            (2, Some(FirmwareVariant::Headless)),
            (5, Some(FirmwareVariant::V1Backport)),
            (6, Some(FirmwareVariant::V1BackportUsbRecovery)),
            (0, None),
            (7, None),
            (255, None),
        ] {
            frame.payload[11] = id;
            assert_eq!(
                BoardMessage::decode(&frame).unwrap(),
                BoardMessage::Firmware {
                    request_seq: 6,
                    info: FirmwareInfo {
                        version: [0, 2, 1],
                        outputs_confirmed: true,
                        variant: expected,
                    },
                },
            );
        }
    }

    #[test]
    fn temperature_calibration_matches_shared_wire_vectors() {
        const SESSION: u64 = 0x0123_4567_89AB_CDEF;
        let begin = HostRequest::SetTemperatureCalibration {
            action: CalibrationAction::Begin,
            revision: 4,
            cold_target_centi_c: 2700,
        };
        assert_eq!(
            begin.encode(SESSION, 7).unwrap(),
            shared_wire("SET_TEMPERATURE_CALIBRATION")
        );
        assert_eq!(
            HostRequest::GetTemperatureCalibration
                .encode(SESSION, 8)
                .unwrap(),
            shared_wire("GET_TEMPERATURE_CALIBRATION")
        );
        let status = BoardMessage::decode(&shared_board_frame("TEMPERATURE_CALIBRATION")).unwrap();
        let BoardMessage::TemperatureCalibration {
            request_seq: 8,
            status,
        } = status
        else {
            panic!("wrong reply");
        };
        assert_eq!(
            status,
            TemperatureCalibration {
                revision: 4,
                probes_bound: true,
                collecting: true,
                ready: true,
                settling: false,
                waiting_for_slow_cooling: false,
                samples: 240,
                bins: 22,
                cold_bin: 26,
                hot_bin: 53,
                cold_target_centi_c: 2700,
                curves: Some([
                    CurveSummary {
                        raw_min: 2630,
                        raw_max: 5240,
                        rmse_centi_c: 4
                    },
                    CurveSummary {
                        raw_min: 2670,
                        raw_max: 5293,
                        rmse_centi_c: 5
                    },
                ]),
            }
        );
        for (vector, result, reason) in [
            ("CALIBRATION_NEEDS_SAMPLES", 9, "calibration_needs_samples"),
            ("CALIBRATION_BAD_FIT", 10, "calibration_bad_fit"),
        ] {
            let BoardMessage::Ack(ack) = BoardMessage::decode(&shared_board_frame(vector)).unwrap()
            else {
                panic!("wrong acknowledgement");
            };
            assert_eq!(ack.result, result);
            assert_eq!(ack.refusal(), Some(reason));
        }
    }
    #[test]
    fn power_extension_matches_shared_frames() {
        let session = 0x0123456789abcdef;
        assert_eq!(
            HostRequest::GetPower.encode(session, 32).unwrap(),
            shared_wire("GET_POWER")
        );
        for (prepare, mode, grant, seq, name) in [
            (true, 3, 2, 33, "POWER_PREPARE"),
            (false, 0, 0, 34, "POWER_CANCEL"),
        ] {
            let request = HostRequest::PowerControl {
                prepare,
                id: 42,
                revision: 4,
                mode,
                grant,
            };
            assert_eq!(request.encode(session, seq).unwrap(), shared_wire(name));
        }
        let mut f = shared_board_frame("POWER");
        let BoardMessage::Power {
            request_seq,
            status,
        } = BoardMessage::decode(&f).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (request_seq, status.shutdown_id, status.passed),
            (32, 42, 7)
        );
        f.payload[20] = 2;
        assert_eq!(BoardMessage::decode(&f), Err(MessageError::InvalidField));
        f.payload[19] = 5;
        assert!(matches!(BoardMessage::decode(&f), Ok(BoardMessage::Power { .. })));
        f.payload[19] = 7;
        f.payload[20] = 1;
        assert_eq!(BoardMessage::decode(&f), Err(MessageError::InvalidField));
    }
}
