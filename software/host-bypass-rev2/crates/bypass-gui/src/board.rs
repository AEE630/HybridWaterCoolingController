//! USB CDC v2.0 session on the existing desktop serial link.

use std::collections::hash_map::RandomState;
use std::collections::VecDeque;
use std::hash::BuildHasher;
use std::time::{Duration, Instant};

use bypass_auto::demand;
use bypass_auto::v2 as auto;
use bypass_core::device::{BoardRx, Device};
use bypass_core::protocol::v2::message::{
    Ack, BoardMessage, CalibrationAction, Config, FanCalibrationSpec, FirmwareInfo, Hello,
    HostRequest, PowerStatus, ProbeRom, Sample, Telemetry, TemperatureCalibration, TuneAction, Tuning,
    TuningStatus, HOST_AUTO, HOST_MANUAL, PROFILE_1, PROFILE_2, REOPEN_SESSION_SEQ, RUNNING,
    STOPPED, STOPPED_FLAG, STORAGE_ERROR,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::readback::OutputReadback;
use crate::serial_link::SessionClient;
use crate::source_state::HeatSnapshot;

const POWER_PREPARED: u8 = 1;
const POWER_STANDBY: u8 = 2;
const POWER_RESUMED: u8 = 3;
const CHECK_COMPLETE: u8 = 5;
const ALL_CHANNELS: u8 = 7;

const FRAME_FRESH_MS: u32 = 500;
const AUTO_SERVICE_TIMEOUT: Duration = Duration::from_millis(500);
const EXPIRE_SESSION_MS: u32 = 4000;
const FLOW_FRESH_MS: u32 = 2000;
const TEMPERATURE_FRESH_MS: u32 = 2500;
const REQUEST_RETRY: Duration = Duration::from_millis(200);
const REQUEST_TIMEOUT: Duration = Duration::from_millis(900);
// STOP is acknowledged after the nominal two-second ramp and flash commit.
const STOP_TIMEOUT: Duration = Duration::from_secs(3);
const HANDSHAKE_RETRY: Duration = Duration::from_secs(1);
const CONFIG_RETRY_DELAY: Duration = Duration::from_secs(1);
const FIRMWARE_RETRY_DELAY: Duration = Duration::from_secs(5);
const TARGET_PERIOD: Duration = Duration::from_millis(500);
const TUNING_PERIOD: Duration = Duration::from_secs(1);
const REQUEST_RESULT_LIMIT: usize = 16;

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum BoardAction {
    ConfirmLegacy,
    SetWritePermission {
        enabled: bool,
    },
    AcquireControl {
        mode: u8,
    },
    ReleaseControl,
    SetTargets {
        duty: [u8; 3],
        switches: u8,
    },
    Stop,
    ClearOcp,
    Start {
        confirm_uncertain: bool,
    },
    GetConfig,
    WriteConfig {
        config: ConfigInput,
    },
    ListProbes,
    BeginTemperatureCalibration {
        revision: u32,
        cold_target_centi_c: u16,
    },
    SaveTemperatureCalibration {
        revision: u32,
    },
    CancelTemperatureCalibration {
        revision: u32,
    },
    ResetTemperatureCalibration {
        revision: u32,
    },
    GetTuning,
    SetTuning {
        operation: TuneAction,
        revision: u32,
        settings: Option<Tuning>,
    },
    ConfigureHeat {
        config: Option<HeatConfig>,
    },
    FanCalibration {
        revision: u32,
        spec: Option<FanCalibrationSpec>,
    },
}

impl BoardAction {
    pub(crate) fn cancels_resume(&self) -> bool {
        matches!(
            self,
            Self::Stop | Self::ReleaseControl | Self::SetWritePermission { enabled: false }
        )
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardRequestContext {
    pub device_id: String,
    pub protocol_session: String,
    pub intent_epoch: u64,
    pub config_revision: Option<u32>,
    pub mode: Option<u8>,
    pub output_state: Option<u8>,
    pub grant_id: Option<u32>,
    pub flags: Option<u16>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HeatConfig {
    /// Each pair is an explicitly selected power and temperature channel.
    /// CPU and GPU are independent and either reading may be disabled.
    pub(crate) channels: [[Option<String>; 2]; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gpu_physical_device_id: Option<String>,
    pub(crate) settings: demand::Settings,
}

impl HeatConfig {
    fn reading(&self, sample: &HeatSnapshot, id: &str) -> Option<f32> {
        if !id.starts_with("heat/gpu_") {
            return sample.reading(id);
        }
        let expected = self.gpu_physical_device_id.as_ref()?;
        sample.channels.iter().find(|channel| {
            channel.id == id && channel.physical_device_id.as_ref() == Some(expected)
        })?.value
    }

    pub(crate) fn valid(&self, base_flow: u32) -> bool {
        if self.channels[1].iter().any(Option::is_some)
            && self.gpu_physical_device_id.as_deref().is_none_or(|id| id.trim().is_empty())
        {
            return false;
        }
        if !self.settings.valid()
            || (self.settings.flow_ml_min_per_w > 0.0
                && self.settings.maximum_flow_ml_min <= base_flow)
        {
            return false;
        }
        for (pair, roles) in self.channels.iter().zip([
            ["heat/cpu_power/", "heat/cpu_temperature/"],
            ["heat/gpu_power/", "heat/gpu_temperature/"],
        ]) {
            let mut device = None;
            for (id, prefix) in pair.iter().zip(roles) {
                let Some(id) = id else {
                    continue;
                };
                let Some((identity, sensor_index)) =
                    id.strip_prefix(prefix).and_then(|id| id.rsplit_once('/'))
                else {
                    return false;
                };
                if identity.is_empty()
                    || sensor_index.parse::<u32>().is_err()
                    || device.is_some_and(|previous| previous != identity)
                {
                    return false;
                }
                device = Some(identity);
            }
        }
        true
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigInput {
    revision: u32,
    flow_target_ml_min: u32,
    flow_k_ppl: u32,
    ambient_preferred: u8,
    temperature_offset_centi_c: [i16; 5],
    probe_rom: [String; 4],
}

impl TryFrom<ConfigInput> for Config {
    type Error = String;

    fn try_from(value: ConfigInput) -> Result<Self, Self::Error> {
        let mut probe_rom = [[0; 8]; 4];
        for (rom, text) in probe_rom.iter_mut().zip(value.probe_rom) {
            let text = text.trim();
            if text.len() != 16 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("invalid_probe_rom".into());
            }
            for (i, byte) in rom.iter_mut().enumerate() {
                *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16)
                    .map_err(|_| "invalid_probe_rom")?;
            }
        }
        let config = Config {
            revision: value.revision,
            flow_target_ml_min: value.flow_target_ml_min,
            flow_k_ppl: value.flow_k_ppl,
            ambient_preferred: value.ambient_preferred,
            temperature_offset_centi_c: value.temperature_offset_centi_c,
            probe_rom,
        };
        config.validate().map_err(|e| e.to_string())?;
        Ok(config)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Targets {
    duty: [u8; 3],
    switches: u8,
}

impl Targets {
    fn compare_values(&self) -> [u8; 3] {
        std::array::from_fn(|index| self.duty[index] | ((self.switches >> index) & 1) << 7)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BoardRequestReceipt {
    session: String,
    seq: u32,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum RequestState {
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Serialize)]
struct RequestResult {
    receipt: BoardRequestReceipt,
    state: RequestState,
    error: Option<String>,
}

#[derive(Debug)]
struct Pending {
    request: HostRequest,
    seq: u32,
    sent: Option<(Instant, Instant)>,
    background: bool,
    readback: Option<Config>,
    receipt: Option<BoardRequestReceipt>,
}

impl Pending {
    fn is_trial_renewal(&self) -> bool {
        self.background
            && matches!(self.request, HostRequest::SetTuning { action: TuneAction::Try, .. })
    }

    fn name(&self) -> &'static str {
        match self.request {
            HostRequest::OpenSession { .. } => "open_session",
            HostRequest::ReopenSession { .. } => "reopen_session",
            HostRequest::SetWritePermission { .. } => "set_write_permission",
            HostRequest::AcquireControl { .. } => "acquire_control",
            HostRequest::ReleaseControl { .. } => "release_control",
            HostRequest::SetTargets { .. } => "set_targets",
            HostRequest::Stop => "stop",
            HostRequest::ClearOcp => "clear_ocp",
            HostRequest::Start { .. } => "start",
            HostRequest::GetConfig if self.readback.is_some() => "write_config",
            HostRequest::GetConfig => "get_config",
            HostRequest::WriteConfig(_) => "write_config",
            HostRequest::ListProbes | HostRequest::GetProbeTemperatures => "list_probes",
            HostRequest::GetPower => "get_power",
            HostRequest::PowerControl { .. } => "power_control",
            HostRequest::GetFirmware => "get_firmware",
            HostRequest::EnterBootsel => "enter_bootsel",
            HostRequest::GetTemperatureCalibration => "get_temperature_calibration",
            HostRequest::SetTemperatureCalibration { .. } => "temperature_calibration",
            HostRequest::GetTuning => "get_tuning",
            HostRequest::SetTuning { .. } => "set_tuning",
            HostRequest::FanCalibration { .. } => "fan_calibration",
        }
    }
}

struct Stamped {
    value: Telemetry,
    seq: u32,
    at: Instant,
}

#[derive(Clone, Copy)]
struct Grant {
    id: u32,
    mode: u8,
    at_seq: u32,
    accepted_at: Instant,
}

// Only operator intent crosses a USB outage. Session IDs, grants, pending
// commands and computed automatic targets belong to the old handshake.
struct ResumeControl {
    device: Hello,
    revision: u32,
    mode: u8,
    manual: Option<Targets>,
    heat_config: Option<HeatConfig>,
}

fn resume_allowed(t: &Telemetry) -> bool {
    // CURRENT_READY is the only normal status bit. A protection override,
    // degraded input or latched fault takes precedence over reconnection.
    t.output_state == RUNNING && t.flags == 1 && t.mode != 1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BootTicket {
    pub device: u64,
    pub profile: u16,
    pub revision: u32,
    pub id: u64,
    pub automatic: bool,
    pub heat: Option<HeatConfig>,
}

struct BootRestore {
    ticket: BootTicket,
    deadline: Instant,
    requested: bool,
    operator_permission: bool,
    warm_permission: Option<BoardRequestReceipt>,
    manual: Option<(u64, BoardRequestReceipt)>,
}

#[derive(Default)]
pub struct BoardSession {
    resume: Option<ResumeControl>,
    intent_epoch: u64,
    active_experiment: Option<u64>,
    // Only a sequence of protection flag changes can be crossed for cleanup.
    experiment_flag_epochs: Option<(u64, u64)>,
    experiment_outputs_aborted: bool,
    original_heat: Option<HeatConfig>,
    hello: Option<Hello>,
    id: u64,
    next_seq: u32,
    last_board_seq: u32,
    opened: bool,
    opened_at: Option<Instant>,
    last_activity: Option<Instant>,
    last_service: Option<Instant>,
    write_enabled: bool,
    grant: Option<Grant>,
    stop_ack_seq: u32,
    telemetry: Option<Stamped>,
    config: Option<Config>,
    probes: Vec<ProbeRom>,
    probe_temperatures: Option<std::collections::BTreeMap<String, Option<i16>>>,
    probes_at: Option<Instant>,
    probe_temperatures_unsupported: bool,
    power: Option<PowerStatus>,
    power_at: Option<Instant>,
    power_unsupported: bool,
    power_due: Option<Instant>,
    closing: bool,
    shutdown_request: Option<HostRequest>,
    shutdown_confirmed: bool,
    shutdown_automatic: bool,
    shutdown_retry: Option<(u32, HostRequest)>,
    shutdown_deadline: Option<Instant>,
    shutdown_retried: bool,
    boot: Option<BootRestore>,
    // The startup worker can register its ticket after the first operator action.
    boot_cancelled: bool,
    boot_result: Option<&'static str>,
    firmware: Option<FirmwareInfo>,
    firmware_checked: bool,
    firmware_legacy_format: bool,
    firmware_retry_at: Option<Instant>,
    requested: Option<Targets>,
    readback: OutputReadback,
    manual: Option<Targets>,
    next_renew: Option<Instant>,
    controller: auto::Controller,
    pending: Option<Pending>,
    deferred_read: Option<Pending>,
    request_results: VecDeque<RequestResult>,
    error: Option<String>,
    diagnostic: Option<String>,
    config_seen_revision: Option<u32>,
    config_retry_at: Option<Instant>,
    temperature_calibration: Option<TemperatureCalibration>,
    calibration_unsupported: bool,
    calibration_poll_at: Option<Instant>,
    tuning: Option<TuningStatus>,
    tuning_at: Option<Instant>,
    tuning_unsupported: bool,
    tuning_poll_at: Option<Instant>,
    tuning_trial: Option<(u32, Tuning)>,
    fan_calibration: Option<(u32, FanCalibrationSpec)>,
    heat: HeatSnapshot,
    previous_heat: Option<HeatSnapshot>,
    heat_config: Option<HeatConfig>,
    releasing_heat: Option<HeatConfig>,
    demand: demand::Demand,
    demand_output: Option<demand::Output>,
}

impl BoardSession {
    pub(crate) fn begin_experiment(&mut self) -> Result<u64, String> {
        if self.closing || self.boot.is_some() { return Err("power_transition".into()); }
        if self.active_experiment.is_some() {
            return Err("calibration_already_running".into());
        }
        self.cancel_resume();
        self.original_heat = self.heat_config.clone();
        self.experiment_outputs_aborted = false;
        let token = RandomState::new()
            .hash_one((self.id, Instant::now(), self.intent_epoch))
            .max(1);
        self.active_experiment = Some(token);
        self.experiment_flag_epochs = None;
        self.intent_epoch = self.intent_epoch.wrapping_add(1);
        Ok(token)
    }

    pub(crate) fn end_experiment(&mut self, token: u64) -> Result<(), String> {
        if self.active_experiment != Some(token) {
            return Err("calibration_experiment_stale".into());
        }
        self.cancel_experiment(true);
        Ok(())
    }

    pub(crate) fn configure_calibration_heat(
        &mut self,
        config: Option<HeatConfig>,
        expected_current: &Option<HeatConfig>,
        expected_epoch: u64,
        restoring: bool,
        token: u64,
    ) -> Result<u64, String> {
        if self.active_experiment != Some(token) {
            return Err("calibration_experiment_not_active".into());
        }
        if self.intent_epoch != expected_epoch || &self.heat_config != expected_current {
            return Err("calibration_authority_changed".into());
        }
        if restoring && config != self.original_heat {
            return Err("calibration_baseline_mismatch".into());
        }
        self.configure_heat_inner(config)?;
        Ok(self.intent_epoch)
    }

    pub(crate) fn check_request_context(
        &self,
        context: &BoardRequestContext,
        action: &BoardAction,
    ) -> Result<(), String> {
        let same_device = self
            .hello
            .is_some_and(|hello| format!("{:016X}", hello.device_id) == context.device_id);
        if !self.opened || !same_device || format!("{:016X}", self.id) != context.protocol_session {
            return Err("board_session_changed".into());
        }
        if matches!(action, BoardAction::Stop) {
            return Ok(());
        }
        if context.intent_epoch != self.intent_epoch {
            return Err("stale_intent".into());
        }
        let telemetry = self.telemetry.as_ref().map(|sample| &sample.value);
        if telemetry.map(|t| t.config_revision) != context.config_revision
            || telemetry.map(|t| t.mode) != context.mode
            || telemetry.map(|t| t.output_state) != context.output_state
            || telemetry.map(|t| t.grant_id) != context.grant_id
            || telemetry.map(|t| t.flags) != context.flags
        {
            return Err("stale_intent".into());
        }
        Ok(())
    }

    fn remember_control(&mut self) {
        if self.closing || self.boot.is_some() { return; }
        if self.active_experiment.is_some() || self.resume.is_some() || !self.write_enabled {
            return;
        }
        let (Some(device), Some(t)) = (self.hello, self.telemetry.as_ref()) else {
            return;
        };
        if !resume_allowed(&t.value) {
            return;
        }
        let mode = match self.grant {
            Some(g) if g.id == t.value.grant_id && g.mode == t.value.mode => g.mode,
            None if t.value.mode == 0
                && self.error.is_none()
                && self.pending.as_ref().is_none_or(|p| p.background)
                && self.tuning_trial.is_none()
                && self.fan_calibration.is_none() =>
            {
                0
            }
            _ => return,
        };
        self.resume = Some(ResumeControl {
            device,
            revision: t.value.config_revision,
            mode,
            manual: self.manual,
            heat_config: self.heat_config.clone(),
        });
    }

    pub(crate) fn link_lost(&mut self) {
        self.remember_control();
        let resume = if self.active_experiment.is_some() {
            None
        } else {
            self.resume.take()
        };
        *self = Self {
            resume,
            boot_cancelled: true,
            intent_epoch: self.intent_epoch.wrapping_add(1),
            ..Self::default()
        };
    }

    pub(crate) fn cancel_resume(&mut self) {
        if self.resume.is_some() {
            self.intent_epoch = self.intent_epoch.wrapping_add(1);
        }
        if self.resume.take().is_some()
            && self.pending.as_ref().is_some_and(|p| {
                matches!(
                    p.request,
                    HostRequest::SetWritePermission { enabled: true }
                        | HostRequest::AcquireControl { .. }
                )
            })
        {
            self.cancel_pending("board_request_superseded");
        }
    }

    pub(crate) fn abort_experiment(&mut self) {
        self.intent_epoch = self.intent_epoch.wrapping_add(1);
        self.tuning_trial = None;
        self.fan_calibration = None;
        if self.pending.as_ref().is_some_and(|pending| {
            matches!(
                pending.request,
                HostRequest::SetTuning {
                    action: TuneAction::Try,
                    ..
                } | HostRequest::FanCalibration { .. }
            )
        }) {
            self.cancel_pending("experiment_cancelled");
        }
    }

    fn cancel_experiment(&mut self, restore_heat: bool) {
        if self.active_experiment.take().is_some() {
            let original = self.original_heat.take();
            if restore_heat && self.heat_config != original {
                self.heat_config = original;
                self.releasing_heat = None;
                self.demand = demand::Demand::default();
                self.demand_output = None;
            }
            if self.grant.is_some_and(|grant| grant.mode == HOST_AUTO) {
                self.remove_grant("experiment_cancelled");
            }
            if self.pending.as_ref().is_some_and(|pending| {
                matches!(pending.request, HostRequest::AcquireControl { mode: HOST_AUTO })
            }) {
                self.cancel_pending("experiment_cancelled");
            }
            self.abort_experiment();
            self.experiment_outputs_aborted = false;
        }
    }

    pub(crate) fn experiment_active(&self, token: u64) -> bool {
        self.active_experiment == Some(token)
    }

    pub(crate) fn calibration_projection(&self, device: Option<Device>, now: Instant, stop_epoch: u64) -> Value {
        let mut state = self.log_projection(device, now);
        state["stop_epoch"] = json!(stop_epoch);
        state["intent_epoch"] = json!(self.intent_epoch);
        state["config_flow_target_ml_min"] = json!(self.config.as_ref().map(|c| c.flow_target_ml_min));
        if let Some((first, last)) = self.experiment_flag_epochs {
            if self.active_experiment.is_some() && last == self.intent_epoch {
                state["cleanup_from_epoch"] = json!(first);
            }
        }
        state
    }

    pub(crate) fn abort_calibration_outputs(&mut self, token: u64) -> Result<(), String> {
        if self.active_experiment != Some(token) {
            return Err("calibration_experiment_stale".into());
        }
        self.abort_experiment();
        self.experiment_outputs_aborted = true;
        if self.pending.as_ref().is_some_and(|pending| {
            matches!(pending.request, HostRequest::SetTargets { .. })
        }) {
            self.cancel_pending("experiment_cancelled");
        }
        self.next_renew = None;
        self.controller = auto::Controller::default();
        self.demand = demand::Demand::default();
        self.demand_output = None;
        Ok(())
    }

    fn resume_control(&mut self, now: Instant) {
        let (Some(resume), Some(t)) = (&self.resume, &self.telemetry) else {
            return;
        };
        let Some(config) = &self.config else { return };
        if self.hello == Some(resume.device) || self.telemetry_stale(now) {
            return;
        }
        if config.revision != resume.revision {
            self.cancel_resume();
            return;
        }
        if let Some(grant) = self.grant {
            if t.seq > grant.at_seq && self.control_telemetry(now, grant).is_some() {
                self.manual = resume.manual;
                self.resume = None;
            }
            return;
        }
        if resume.mode == HOST_AUTO && !self.automatic_config_ready(resume.revision) {
            return;
        }
        if !self.write_enabled {
            self.heat_config = resume
                .heat_config
                .clone()
                .filter(|heat| heat.valid(config.flow_target_ml_min));
            let _ = self.queue(
                HostRequest::SetWritePermission { enabled: true },
                false,
                None,
            );
        } else if resume.mode == 0 {
            self.resume = None;
        } else {
            let mode = resume.mode;
            let _ = self.queue(HostRequest::AcquireControl { mode }, false, None);
        }
    }

    pub fn matches_hello(&self, hello: Hello) -> bool {
        self.hello == Some(hello)
    }

    pub fn telemetry_stale(&self, now: Instant) -> bool {
        self.telemetry
            .as_ref()
            .is_some_and(|telemetry| elapsed_ms(now, telemetry.at) > FRAME_FRESH_MS)
    }

    pub(crate) fn observe_heat(&mut self, sample: HeatSnapshot) {
        if sample.seq != self.heat.seq {
            self.previous_heat = Some(std::mem::take(&mut self.heat));
        }
        self.heat = sample;
    }

    fn effective_heat_sources(&self, now: Instant) -> [Option<String>; 2] {
        if self.demand_output.is_none()
            || self.telemetry_stale(now)
            || !self.grant.is_some_and(|grant| grant.mode == HOST_AUTO)
        {
            return [None, None];
        }
        let Some(config) = self.heat_config.as_ref().or(self.releasing_heat.as_ref()) else {
            return [None, None];
        };
        let sample_age = self
            .heat
            .at
            .filter(|at| *at <= now)
            .map(|at| elapsed_ms(now, at));
        std::array::from_fn(|index| {
            let id = config.channels[index][1].as_ref()?;
            sample_age.filter(|&age| age <= TEMPERATURE_FRESH_MS)?;
            config.reading(&self.heat, id).map(|_| id.clone())
        })
    }

    pub(crate) fn configure_heat(&mut self, config: Option<HeatConfig>) -> Result<(), String> {
        if self.closing { return Err("shutdown_pending".into()); }
        self.stop_boot_restore("cancelled");
        if let Some(candidate) = &config {
            for id in candidate.channels[1].iter().flatten() {
                if self.heat.channels.iter().any(|channel| {
                    channel.id == *id && channel.physical_device_id != candidate.gpu_physical_device_id
                }) {
                    return Err("gpu_adapter_physical_identity_unverified".into());
                }
            }
        }
        self.configure_heat_inner(config)?;
        self.cancel_experiment(false);
        Ok(())
    }

    fn configure_heat_inner(&mut self, config: Option<HeatConfig>) -> Result<(), String> {
        if !self.opened {
            return Err("no_read_only_session".into());
        }
        if let Some(candidate) = &config {
            let board = self
                .config
                .as_ref()
                .ok_or("matching_board_config_required")?;
            if !candidate.valid(board.flow_target_ml_min) {
                return Err("invalid_heat_configuration".into());
            }
        }
        if let Some(candidate) = &config {
            let old = self.heat_config.as_ref().or(self.releasing_heat.as_ref());
            let changed = std::array::from_fn(|index| {
                old.is_none_or(|config| {
                    config.channels[index] != candidate.channels[index]
                        || (index == 1 && config.gpu_physical_device_id != candidate.gpu_physical_device_id)
                })
            });
            if changed.into_iter().any(|changed| changed) {
                self.demand.rebind(changed);
            }
            self.releasing_heat = None;
        } else if let Some(mut active) = self.heat_config.take() {
            active.channels = std::array::from_fn(|_| [None, None]);
            self.releasing_heat = Some(active);
        }
        // Heat only drives automatic control. It cannot invalidate a manual
        // edit under a confirmed grant, even if the settings IPC finishes late.
        let manual = self.write_enabled && self.active_experiment.is_none()
            && self.grant.is_some_and(|g| g.mode == HOST_MANUAL && self.telemetry.as_ref()
                .is_some_and(|t| t.value.mode == HOST_MANUAL && t.value.grant_id == g.id));
        if !manual {
            self.intent_epoch = self.intent_epoch.wrapping_add(1);
        }
        self.heat_config = config;
        Ok(())
    }

    pub(crate) fn power_binding(&self, now: Instant) -> Option<(u64, u16)> {
        let hello = self.hello?;
        let power = self.power?;
        (self.opened
            && power.vbus & 3 == 3
            && elapsed_ms(now, self.power_at?) < 3500
            && !self.telemetry_stale(now))
        .then_some((hello.device_id, hello.control_profile))
    }

    pub(crate) fn prepare_shutdown(&mut self, now: Instant) -> Option<BootTicket> {
        let (device, profile) = self.power_binding(now)?;
        let t = &self.telemetry.as_ref()?.value;
        if self.closing
            || t.output_state != RUNNING
            || t.config_revision == 0
            || self.pending.as_ref().is_some_and(|p| {
                matches!(
                    p.request,
                    HostRequest::Stop
                        | HostRequest::ReleaseControl { .. }
                        | HostRequest::SetWritePermission { enabled: false }
                )
            })
        {
            return None;
        }
        // A new grant ACK can arrive one telemetry frame before its mode.
        let telemetry_seq = self.telemetry.as_ref()?.seq;
        let (mode, grant) = match self.grant {
            Some(g) if g.at_seq > telemetry_seq => (g.mode, g.id),
            _ => (t.mode, t.grant_id),
        };
        let automatic = self.active_experiment.is_none()
            && self.grant.is_some_and(|g| g.mode == HOST_AUTO && mode == HOST_AUTO && g.id == grant)
            && self.write_enabled;
        let id = RandomState::new().hash_one((self.id, now)).max(1);
        let ticket = BootTicket {
            device,
            profile,
            revision: t.config_revision,
            id,
            automatic,
            heat: if automatic {
                self.heat_config.clone()
            } else {
                None
            },
        };
        let request = HostRequest::PowerControl {
            prepare: true,
            id,
            revision: ticket.revision,
            mode,
            grant,
        };
        self.closing = true;
        self.shutdown_automatic = automatic;
        self.shutdown_deadline = Some(now + Duration::from_millis(1150));
        self.boot = None;
        self.cancel_resume();
        self.cancel_experiment(true);
        self.cancel_pending("shutdown_pending");
        self.remove_grant("shutdown_pending");
        self.tuning_trial = None;
        self.fan_calibration = None;
        if self.write_enabled {
            self.queue(request, false, None).ok()?;
        } else {
            self.shutdown_request = Some(request);
            self.queue(
                HostRequest::SetWritePermission { enabled: true },
                false,
                None,
            )
            .ok()?;
        }
        Some(ticket)
    }

    fn retry_shutdown_after_refusal(&mut self, now: Instant) {
        let Some((after, _)) = &self.shutdown_retry else { return };
        let Some(t) = &self.telemetry else { return };
        if t.seq <= *after || self.pending.is_some() {
            return;
        }
        let Some((_, HostRequest::PowerControl { id, revision, mode, grant, .. })) =
            self.shutdown_retry.take() else { return };
        let value = &t.value;
        if self.shutdown_deadline.is_none_or(|deadline| now >= deadline)
            || self.power_binding(now).is_none() || !self.write_enabled
            || value.output_state != RUNNING || value.config_revision != revision
            || (value.mode, value.grant_id) == (mode, grant)
            || (self.shutdown_automatic && value.mode != HOST_AUTO)
        {
            return;
        }
        // Only an explicit rejection allows a new sequence. Keep the same ticket.
        let request = HostRequest::PowerControl {
            prepare: true, id, revision, mode: value.mode, grant: value.grant_id,
        };
        let _ = self.queue(request, false, None);
    }

    pub(crate) fn shutdown_confirmed(&self) -> bool {
        self.shutdown_confirmed
    }

    pub(crate) fn restore_on_open(&mut self, ticket: BootTicket, now: Instant) {
        if self.boot_cancelled {
            self.boot_result = Some("cancelled");
            return;
        }
        // A manual permission request belongs to the operator on both sides
        // of its ACK. Only the matching warm-restart cancellation may follow.
        let operator_permission = self.write_enabled || self.pending.as_ref().is_some_and(|p| {
            p.receipt.is_some() && matches!(p.request, HostRequest::SetWritePermission { enabled: true })
        });
        if self.opened
            && !self.closing
            && self.grant.is_none()
            && self.resume.is_none()
            && self.active_experiment.is_none()
            && self.hello.is_some_and(|h| {
                h.device_id == ticket.device && h.control_profile == ticket.profile
            })
        {
            self.boot = Some(BootRestore {
                ticket,
                deadline: now + Duration::from_secs(45),
                requested: false,
                operator_permission,
                warm_permission: None,
                manual: None,
            });
            self.boot_result = Some("waiting");
        } else {
            self.boot_result = Some("mismatch");
        }
    }

    pub(crate) fn startup_notice(&mut self, reason: &'static str) {
        self.boot_result = Some(reason);
    }

    pub(crate) fn matches_binding(&self, device: u64, profile: u16) -> bool {
        self.hello.is_some_and(|h| h.device_id == device && h.control_profile == profile)
    }

    pub(crate) fn opened(&self) -> bool {
        self.opened
    }

    pub(crate) fn poll_power(&mut self, now: Instant) {
        if self.opened
            && self.pending.is_none()
            && !self.power_unsupported
            && !self.closing
            && self.next_seq != REOPEN_SESSION_SEQ
            && self.power_due.is_none_or(|due| now >= due)
        {
            self.power_due = Some(now + Duration::from_secs(1));
            let _ = self.queue(HostRequest::GetPower, true, None);
        }
    }

    pub(crate) fn stop_boot_restore(&mut self, reason: &'static str) {
        let Some(boot) = self.boot.take() else { return };
        self.boot_result = Some(reason);
        if let Some((_, receipt)) = boot.manual {
            self.record_result(receipt, RequestState::Cancelled, Some("startup_cancelled"));
        }
        if boot.requested && !boot.operator_permission {
            self.cancel_pending("startup_cancelled");
            self.remove_grant("startup_cancelled");
            self.write_enabled = false;
            let _ = self.queue(
                HostRequest::SetWritePermission { enabled: false },
                false,
                None,
            );
        }
    }

    fn restore_after_boot(&mut self, now: Instant) {
        let Some(boot) = self.boot.as_ref() else {
            return;
        };
        if now >= boot.deadline || self.power_unsupported {
            let reason = if boot.ticket.heat.is_some() && self.boot_result == Some("heat_wait") {
                "heat_timeout"
            } else {
                "timeout"
            };
            self.stop_boot_restore(reason);
            return;
        }
        let (Some(t), Some(power)) = (&self.telemetry, self.power) else {
            return;
        };
        let value = &t.value;
        let ticket = &boot.ticket;
        let waiting_for_vbus = power.state == POWER_STANDBY && value.output_state == STOPPED;
        if self.telemetry_stale(now)
            || ticket.revision != value.config_revision
            || power.shutdown_id != ticket.id
            || !matches!(power.state, POWER_PREPARED | POWER_STANDBY | POWER_RESUMED)
            || value.mode == 1
            || (value.output_state >= 2 && !waiting_for_vbus)
        {
            self.stop_boot_restore("blocked");
            return;
        }
        // Cancelling a matching shutdown protects the healthy channels even
        // when the self-test forbids a subsequent host takeover.
        if power.state == POWER_PREPARED {
            if self.pending.is_none() && power.vbus & 3 == 3 {
                let request = if self.write_enabled {
                    HostRequest::PowerControl {
                        prepare: false,
                        id: ticket.id,
                        revision: ticket.revision,
                        mode: 0,
                        grant: 0,
                    }
                } else {
                    HostRequest::SetWritePermission { enabled: true }
                };
                self.boot.as_mut().unwrap().requested = true;
                let session = self.id;
                if let Ok(pending) = self.queue(request, false, None) {
                    if matches!(pending.request, HostRequest::SetWritePermission { enabled: true }) {
                        let receipt = BoardRequestReceipt {
                            session: format!("{session:016X}"),
                            seq: pending.seq,
                        };
                        pending.receipt = Some(receipt.clone());
                        self.boot.as_mut().unwrap().warm_permission = Some(receipt);
                    }
                }
            }
            return;
        }
        if boot.operator_permission {
            let manual = boot.manual.clone();
            self.boot = None;
            self.boot_result = Some("cancelled");
            if let Some((epoch, receipt)) = manual {
                if self.intent_epoch != epoch || !self.write_enabled || value.output_state != RUNNING {
                    self.record_result(receipt, RequestState::Cancelled, Some("stale_intent"));
                } else {
                    match self.queue(HostRequest::AcquireControl { mode: HOST_MANUAL }, false, None) {
                        Ok(pending) => pending.receipt = Some(receipt),
                        Err(reason) => self.record_result(receipt, RequestState::Failed, Some(&reason)),
                    }
                }
            }
            return;
        }
        if power.stalled | power.invalid != 0 {
            self.stop_boot_restore("blocked");
            return;
        }
        if value.output_state != RUNNING || power.state == POWER_STANDBY
            || power.stage != CHECK_COMPLETE || power.passed != ALL_CHANNELS
        {
            return;
        }
        if !ticket.automatic {
            if boot.requested {
                self.stop_boot_restore("onboard");
                return;
            }
            self.boot = None;
            self.boot_result = Some("onboard");
            return;
        }
        if !resume_allowed(value) {
            if boot.requested {
                self.stop_boot_restore("blocked");
            }
            return;
        }
        if self.automatic_profile().is_none() || !self.automatic_config_ready(ticket.revision) {
            if boot.requested && self.pending.as_ref().is_some_and(|p| matches!(
                p.request, HostRequest::AcquireControl { .. } | HostRequest::SetTargets { .. }
            )) {
                self.stop_boot_restore("blocked");
            }
            return;
        }
        if self.pending.is_none() && self.grant.is_none() && (value.mode != 0 || value.grant_id != 0) {
            self.stop_boot_restore("blocked");
            return;
        }
        if let Some(heat) = &ticket.heat {
            let config = self.config.as_ref().expect("matched config");
            if !heat.valid(config.flow_target_ml_min) {
                self.stop_boot_restore("mismatch");
                return;
            }
            if heat.channels.iter().flatten().flatten().any(|id| {
                self.heat
                    .at
                    .is_none_or(|at| at > now || elapsed_ms(now, at) > TEMPERATURE_FRESH_MS)
                    || heat.reading(&self.heat, id).is_none()
            }) {
                if boot.warm_permission.is_some() && self.grant.is_none() && self.pending.is_none() {
                    // Warm cancellation did not require heat. Drop its temporary
                    // permission while waiting for the sidecar to come online.
                    let boot = self.boot.as_mut().unwrap();
                    boot.warm_permission = None;
                    boot.requested = false;
                    self.write_enabled = false;
                    self.boot_result = Some("heat_wait");
                    let _ = self.queue(HostRequest::SetWritePermission { enabled: false }, false, None);
                } else if boot.requested {
                    self.stop_boot_restore("blocked");
                } else {
                    self.boot_result = Some("heat_wait");
                }
                return;
            }
        }
        if self.pending.is_some() {
            return;
        }
        if self.grant.is_some() {
            if self.requested.is_some() {
                self.boot = None;
                self.boot_result = Some("host_auto");
            }
            return;
        }
        if self.power_at.is_none_or(|at| elapsed_ms(now, at) > 2000) {
            return;
        }
        self.boot_result = Some("waiting");
        self.heat_config.clone_from(&ticket.heat);
        let request = if !self.write_enabled {
            HostRequest::SetWritePermission { enabled: true }
        } else {
            HostRequest::AcquireControl { mode: HOST_AUTO }
        };
        let boot = self.boot.as_mut().unwrap();
        boot.requested = true;
        boot.warm_permission = None;
        let _ = self.queue(request, false, None);
    }

    pub fn service(&mut self, client: &dyn SessionClient, device: Device, now: Instant) {
        let Device::V2(hello) = device else {
            if self.hello.is_some() || self.resume.is_some() {
                self.cancel_pending("board_session_changed");
                *self = Self {
                    boot_cancelled: true,
                    intent_epoch: self.intent_epoch.wrapping_add(1),
                    request_results: std::mem::take(&mut self.request_results),
                    ..Self::default()
                };
            }
            return;
        };
        if self.hello != Some(hello) {
            self.remember_control();
            let resume = self.resume.take().filter(|r| {
                r.device.device_id == hello.device_id
                    && r.device.control_profile == hello.control_profile
            });
            self.cancel_pending("board_session_changed");
            // Choose a fresh identifier for each challenge, including after recovery.
            let id = RandomState::new()
                .hash_one((hello.device_id, hello.nonce, now))
                .max(1);
            *self = Self {
                intent_epoch: self.intent_epoch.wrapping_add(1),
                boot_cancelled: self.boot_cancelled || self.hello.is_some(),
                hello: Some(hello),
                id: if id == self.id {
                    id.wrapping_add(1).max(1)
                } else {
                    id
                },
                next_seq: 1,
                resume,
                request_results: std::mem::take(&mut self.request_results),
                ..Self::default()
            };
            let _ = self.queue(HostRequest::OpenSession { nonce: hello.nonce }, false, None);
        }
        // The reader can keep buffering fresh telemetry while the control task is stalled.
        let service_timed_out = self
            .last_service
            .replace(now)
            .is_some_and(|last| now.saturating_duration_since(last) > AUTO_SERVICE_TIMEOUT);
        if service_timed_out {
            self.stop_boot_restore("blocked");
            if self.resume.as_ref().is_some_and(|r| r.mode == HOST_AUTO) {
                self.cancel_resume();
            }
            self.tuning_trial = None;
            self.fan_calibration = None;
            if let Some(pending) = self.pending.take_if(|pending| {
                matches!(
                    pending.request,
                    HostRequest::SetTuning {
                        action: TuneAction::Try,
                        ..
                    } | HostRequest::FanCalibration { spec: Some(_), .. }
                )
            }) {
                // Finish only the timed-out operation so a queued read can proceed.
                self.finish_request(
                    &pending,
                    RequestState::Cancelled,
                    Some("tuning_service_timeout"),
                );
            }
            let acquiring_auto = self.pending.as_ref().is_some_and(|p| {
                p.sent.is_some()
                    && matches!(p.request, HostRequest::AcquireControl { mode: HOST_AUTO })
            });
            if acquiring_auto || self.grant.is_some_and(|grant| grant.mode == HOST_AUTO) {
                if acquiring_auto {
                    self.cancel_pending("auto_service_timeout");
                }
                self.remove_grant("auto_service_timeout");
                self.error = Some("auto_service_timeout".into());
            }
        }
        for board_rx in client.drain_board_frames() {
            self.expire_if_silent(board_rx.received_at);
            self.ingest(board_rx);
        }
        self.expire_if_silent(now);

        if self.grant.is_some_and(|grant| {
            self.telemetry.as_ref().map_or_else(
                || elapsed_ms(now, grant.accepted_at) > FRAME_FRESH_MS,
                |t| elapsed_ms(now, t.at.max(grant.accepted_at)) > FRAME_FRESH_MS,
            )
        }) {
            self.remember_control();
            self.stop_boot_restore("blocked");
            self.remove_grant("telemetry_stream_stale");
            self.error = Some("telemetry_stream_stale".into());
        }

        if self.closing {
            self.retry_shutdown_after_refusal(now);
            self.drive_pending(client, now);
            return;
        }
        if self.pending.as_ref().is_some_and(|p| matches!(p.request, HostRequest::GetPower))
            && ((self.grant.is_some() && self.next_renew.is_none_or(|due| now >= due))
                || ((self.tuning_trial.is_some() || self.fan_calibration.is_some())
                    && self.tuning_poll_at.is_none_or(|due| now >= due))) {
            self.pending = None;
        }
        self.restore_after_boot(now);
        if self.opened && self.pending.is_none() && self.resume.is_some() {
            self.resume_control(now);
            if self.resume.is_some() && self.grant.is_some() {
                // Wait for telemetry confirming the new grant before polling
                // background settings or sending the first target.
                return;
            }
        }
        if self.opened && self.pending.is_none() {
            if self.next_seq == REOPEN_SESSION_SEQ {
                self.begin_reopen("sequence_exhausted_reconnect");
            } else if let Some(request) = self.renewal(now) {
                let _ = self.queue(request, true, None);
            } else {
                self.refresh_config_if_needed(now);
                if self.pending.is_none() {
                    self.refresh_temperature_calibration(now);
                }
                if self.pending.is_none() {
                    self.refresh_tuning(now);
                }
                if self.pending.is_none() {
                    self.identify_probe_telemetry(now);
                }
            }
        }
        self.drive_pending(client, now);
    }

    fn expire_if_silent(&mut self, now: Instant) {
        if self.opened
            && self
                .last_activity
                .or(self.opened_at)
                .is_some_and(|last| elapsed_ms(now, last) > EXPIRE_SESSION_MS)
        {
            self.begin_reopen("session_silent_reconnect");
        }
    }

    fn begin_reopen(&mut self, reason: &str) {
        self.remember_control();
        let hello = self
            .hello
            .expect("only an open session can require reopening");
        self.cancel_pending(reason);
        *self = Self {
            boot_cancelled: true,
            intent_epoch: self.intent_epoch.wrapping_add(1),
            resume: self.resume.take(),
            hello: Some(hello),
            id: self.id,
            pending: Some(Pending {
                request: HostRequest::ReopenSession { nonce: hello.nonce },
                seq: REOPEN_SESSION_SEQ,
                sent: None,
                background: false,
                readback: None,
                receipt: None,
            }),
            request_results: std::mem::take(&mut self.request_results),
            error: Some(reason.into()),
            ..Self::default()
        };
    }

    pub fn submit(
        &mut self,
        action: BoardAction,
        now: Instant,
    ) -> Result<BoardRequestReceipt, String> {
        self.submit_inner(action, now, false)
    }

    pub(crate) fn submit_experiment(
        &mut self,
        action: BoardAction,
        now: Instant,
        token: u64,
    ) -> Result<BoardRequestReceipt, String> {
        if self.active_experiment != Some(token) {
            return Err("calibration_experiment_not_active".into());
        }
        self.submit_inner(action, now, true)
    }

    fn submit_inner(
        &mut self,
        action: BoardAction,
        now: Instant,
        experiment_request: bool,
    ) -> Result<BoardRequestReceipt, String> {
        if self.closing && !matches!(action, BoardAction::Stop) {
            return Err("shutdown_pending".into());
        }
        if !matches!(
            action,
            BoardAction::GetConfig | BoardAction::GetTuning | BoardAction::ListProbes
                | BoardAction::SetWritePermission { enabled: true }
        ) {
            self.boot_cancelled = true;
        }
        if matches!(action, BoardAction::Stop) {
            self.shutdown_request = None;
            self.shutdown_retry = None;
            self.shutdown_deadline = None;
        }
        // After explicit confirmation, a STOP may need the same authorization
        // already requested by boot recovery. Transfer its receipt without
        // queueing a competing revoke or advancing the protocol sequence.
        if matches!(action, BoardAction::SetWritePermission { enabled: true })
            && self.boot.as_ref().is_some_and(|boot| boot.requested)
        {
            let warm = self.power.is_some_and(|power| power.state == POWER_PREPARED);
            if warm {
                // The permission can already be acknowledged with CANCEL in
                // flight. Never use the cancellation receipt as proof of permission.
                let boot = self.boot.as_mut().unwrap();
                if let Some(receipt) = boot.warm_permission.clone() {
                    boot.operator_permission = true;
                    return Ok(receipt);
                }
            }
            if let Some(pending) = self.pending.as_mut().filter(|p| {
                matches!(p.request, HostRequest::SetWritePermission { enabled: true })
            }) {
                self.boot = None;
                self.boot_result = Some("cancelled");
                let receipt = BoardRequestReceipt {
                    session: format!("{:016X}", self.id),
                    seq: pending.seq,
                };
                pending.receipt = Some(receipt.clone());
                return Ok(receipt);
            }
            if self.write_enabled {
                // The ACK arrived in Rust before the UI saw it. Supersede the
                // recovery request, then acknowledge the operator's permission.
                self.boot = None;
                self.boot_result = Some("cancelled");
                self.cancel_pending("startup_cancelled");
                self.remove_grant("startup_cancelled");
            }
        }
        let mut wait_for_power = false;
        if matches!(
            action,
            BoardAction::Stop | BoardAction::SetWritePermission { enabled: false }
        ) {
            if let Some(boot) = self.boot.as_mut() {
                // The operator's own STOP or revoke supersedes any recovery write.
                boot.operator_permission = true;
                self.stop_boot_restore("cancelled");
            }
        } else if let Some(boot) = self.boot.as_mut() {
            match action {
                BoardAction::GetConfig | BoardAction::GetTuning | BoardAction::ListProbes => {}
                BoardAction::AcquireControl { mode: HOST_MANUAL } if self.write_enabled => {
                    if boot.manual.is_some() {
                        return Err("board_request_in_progress".into());
                    }
                    // Keep the confirmed permission. A matching warm preparation
                    // must be cancelled before firmware will grant manual control.
                    boot.operator_permission = true;
                    wait_for_power = self.power.is_none_or(|p| p.state == POWER_PREPARED);
                    if !wait_for_power {
                        if self.pending.as_ref().is_some_and(|p|
                            matches!(p.request, HostRequest::AcquireControl { mode: HOST_AUTO })) {
                            self.cancel_pending("startup_cancelled");
                        }
                        self.stop_boot_restore("cancelled");
                    }
                }
                BoardAction::SetWritePermission { enabled: true }
                    if !boot.requested && self.power.is_none_or(|p| p.state == POWER_PREPARED) =>
                {
                    // The first power poll can still be outstanding. Only cancel
                    // a matching preparation once the board reports its ticket.
                    if self.pending.as_ref().is_some_and(|p| !p.background) {
                        return Err("board_request_in_progress".into());
                    }
                    boot.operator_permission = true;
                }
                _ if boot.operator_permission => return Err("board_request_in_progress".into()),
                _ => self.stop_boot_restore("cancelled"),
            }
        }
        let cancels_experiment = !matches!(
            action,
            BoardAction::GetConfig | BoardAction::GetTuning | BoardAction::ListProbes
        );
        if action.cancels_resume() && !experiment_request {
            self.intent_epoch = self.intent_epoch.wrapping_add(1);
            self.cancel_resume();
        }
        if !self.opened {
            return Err("no_read_only_session".into());
        }
        if let Some(stop) = self
            .pending
            .as_ref()
            .filter(|p| matches!(p.request, HostRequest::Stop))
        {
            // Keep the same sequence and retry deadline until the board answers STOP.
            return if matches!(action, BoardAction::Stop) {
                Ok(stop.receipt.clone().expect("operator submitted STOP"))
            } else {
                Err("board_request_in_progress".into())
            };
        }
        let cancelling_prepare = wait_for_power && self.pending.as_ref().is_some_and(|p| {
            matches!(p.request, HostRequest::PowerControl { prepare: false, .. })
        });
        if !action.cancels_resume() && !cancelling_prepare && self.foreground_request().is_some() {
            return Err("board_request_in_progress".into());
        }
        let fresh = self
            .telemetry
            .as_ref()
            .filter(|t| elapsed_ms(now, t.at) <= FRAME_FRESH_MS);
        let request = match action {
            BoardAction::ConfirmLegacy => return Err("legacy_device_not_ready".into()),
            BoardAction::SetWritePermission { enabled } => {
                if !enabled {
                    self.write_enabled = false;
                    self.tuning_trial = None;
                    self.fan_calibration = None;
                    self.remove_grant("board_request_superseded");
                }
                HostRequest::SetWritePermission { enabled }
            }
            BoardAction::GetConfig => HostRequest::GetConfig,
            BoardAction::GetTuning => HostRequest::GetTuning,
            BoardAction::ListProbes if self.probe_temperatures_unsupported => HostRequest::ListProbes,
            BoardAction::ListProbes => HostRequest::GetProbeTemperatures,
            action => {
                if !self.write_enabled {
                    return Err("write_not_authorized".into());
                }
                match action {
                    BoardAction::AcquireControl { mode } => {
                        if !matches!(mode, HOST_MANUAL | HOST_AUTO) {
                            return Err("invalid_mode".into());
                        }
                        if mode == HOST_AUTO && self.automatic_profile().is_none() {
                            return Err("unsupported_control_profile".into());
                        }
                        let t = fresh.ok_or("fresh_telemetry_required")?;
                        if t.value.output_state != RUNNING || t.value.mode == 1 {
                            return Err("board_state_blocked".into());
                        }
                        if mode == HOST_AUTO
                            && !self.automatic_config_ready(t.value.config_revision)
                        {
                            return Err("matching_board_config_required".into());
                        }
                        self.remove_grant("board_request_superseded");
                        self.tuning_trial = None;
                        self.fan_calibration = None;
                        HostRequest::AcquireControl { mode }
                    }
                    BoardAction::ReleaseControl => {
                        let grant = self
                            .grant
                            .or_else(|| {
                                fresh
                                    .filter(|t| {
                                        t.seq > self.stop_ack_seq
                                            && matches!(t.value.mode, HOST_MANUAL | HOST_AUTO)
                                            && t.value.grant_id != 0
                                    })
                                    .map(|t| Grant {
                                        id: t.value.grant_id,
                                        mode: t.value.mode,
                                        at_seq: t.seq,
                                        accepted_at: t.at,
                                    })
                            })
                            .ok_or("grant_not_current")?;
                        self.remove_grant("board_request_superseded");
                        HostRequest::ReleaseControl { grant_id: grant.id }
                    }
                    BoardAction::SetTargets { duty, switches } => {
                        if duty.iter().any(|duty| *duty > 100) || switches > 7 {
                            return Err("invalid_targets".into());
                        }
                        let t = fresh.ok_or("fresh_telemetry_required")?;
                        let grant = self
                            .grant
                            .filter(|g| g.mode == HOST_MANUAL)
                            .ok_or("manual_grant_required")?;
                        if t.value.output_state != RUNNING {
                            return Err("board_state_blocked".into());
                        }
                        HostRequest::SetTargets {
                            grant_id: grant.id,
                            config_revision: t.value.config_revision,
                            seen_telemetry_seq: 0,
                            duty,
                            switches,
                        }
                    }
                    BoardAction::Stop => {
                        self.remove_grant("board_request_superseded");
                        self.tuning_trial = None;
                        self.fan_calibration = None;
                        HostRequest::Stop
                    }
                    BoardAction::ClearOcp => HostRequest::ClearOcp,
                    BoardAction::Start { confirm_uncertain } => {
                        HostRequest::Start { confirm_uncertain }
                    }
                    BoardAction::WriteConfig { config } => {
                        let config: Config = config.try_into()?;
                        let t = fresh.ok_or("fresh_telemetry_required")?;
                        if t.value.output_state != STOPPED || !outputs_off(&t.value) {
                            return Err("explicit_all_stop_required".into());
                        }
                        if t.value.config_revision != config.revision {
                            return Err("config_revision_conflict".into());
                        }
                        HostRequest::WriteConfig(config)
                    }
                    BoardAction::BeginTemperatureCalibration {
                        revision,
                        cold_target_centi_c,
                    } => self.calibration_request(
                        CalibrationAction::Begin,
                        revision,
                        cold_target_centi_c,
                        fresh,
                    )?,
                    BoardAction::SaveTemperatureCalibration { revision } => {
                        self.calibration_request(CalibrationAction::Save, revision, 0, fresh)?
                    }
                    BoardAction::CancelTemperatureCalibration { revision } => {
                        self.calibration_request(CalibrationAction::Cancel, revision, 0, fresh)?
                    }
                    BoardAction::ResetTemperatureCalibration { revision } => {
                        self.calibration_request(CalibrationAction::Reset, revision, 0, fresh)?
                    }
                    BoardAction::SetTuning {
                        operation,
                        revision,
                        settings,
                    } => {
                        if self.tuning.is_none() || self.tuning_unsupported {
                            return Err("unsupported_action".into());
                        }
                        let t = &fresh.ok_or("fresh_telemetry_required")?.value;
                        if revision == 0 || revision != t.config_revision {
                            return Err("config_revision_conflict".into());
                        }
                        match operation {
                            TuneAction::Try
                                if t.mode != 0
                                    || t.output_state != RUNNING
                                    || t.flags & (1 << 3) != 0 =>
                            {
                                return Err("board_state_blocked".into());
                            }
                            TuneAction::Save if t.output_state != STOPPED || !outputs_off(t) => {
                                return Err("explicit_all_stop_required".into());
                            }
                            _ => {}
                        }
                        if (operation == TuneAction::Cancel) != settings.is_none() {
                            return Err("invalid_tuning".into());
                        }
                        if let Some(settings) = &settings {
                            settings.validate().map_err(|_| "invalid_tuning")?;
                        }
                        self.tuning_trial = None;
                        HostRequest::SetTuning {
                            action: operation,
                            revision,
                            settings,
                        }
                    }
                    BoardAction::FanCalibration { revision, spec } => {
                        let tuning = self.tuning.as_ref().ok_or("unsupported_action")?;
                        let t = &fresh.ok_or("fresh_telemetry_required")?.value;
                        if !revision.eq(&t.config_revision) || revision == 0 {
                            return Err("config_revision_conflict".into());
                        }
                        if let Some(spec) = spec {
                            if !spec.valid() {
                                return Err("invalid_tuning".into());
                            }
                            if t.mode != 0
                                || t.output_state != RUNNING
                                || t.flags & (1 << 3) != 0
                                || tuning.trial
                                || tuning.fan_calibration.phase != 0
                            {
                                return Err("board_state_blocked".into());
                            }
                        }
                        self.fan_calibration = None;
                        HostRequest::FanCalibration { revision, spec }
                    }
                    _ => unreachable!("permissions and reads handled separately"),
                }
            }
        };
        if matches!(
            request,
            HostRequest::AcquireControl { .. }
                | HostRequest::SetTargets { .. }
                | HostRequest::SetWritePermission { .. }
        ) {
            self.cancel_resume();
        }
        if !experiment_request && cancels_experiment {
            self.cancel_experiment(true);
        }
        let session = format!("{:016X}", self.id);
        if wait_for_power {
            // Reserve the operator receipt independently of the GET_POWER and
            // optional cancellation sequences. Recheck intent before sending.
            let receipt = BoardRequestReceipt { session, seq: self.next_seq };
            self.next_seq = self.next_seq.checked_add(1).ok_or("sequence_exhausted_reconnect")?;
            let boot = self.boot.as_mut().expect("manual takeover during boot");
            boot.manual = Some((self.intent_epoch, receipt.clone()));
            self.error = None;
            self.poll_power(now);
            return Ok(receipt);
        }
        let pending = self.queue(request, false, None)?;
        let receipt = BoardRequestReceipt {
            session,
            seq: pending.seq,
        };
        pending.receipt = Some(receipt.clone());
        self.error = None;
        Ok(receipt)
    }

    fn calibration_request(
        &self,
        action: CalibrationAction,
        revision: u32,
        cold_target_centi_c: u16,
        fresh: Option<&Stamped>,
    ) -> Result<HostRequest, String> {
        if self.temperature_calibration.is_none() || self.calibration_unsupported {
            return Err("unsupported_action".into());
        }
        let t = &fresh.ok_or("fresh_telemetry_required")?.value;
        if action != CalibrationAction::Cancel
            && (t.output_state != STOPPED || t.switch_drives != 0 || t.applied_duty != [0; 3])
        {
            return Err("explicit_all_stop_required".into());
        }
        if t.config_revision != revision {
            return Err("config_revision_conflict".into());
        }
        Ok(HostRequest::SetTemperatureCalibration {
            action,
            revision,
            cold_target_centi_c,
        })
    }

    fn foreground_request(&self) -> Option<&Pending> {
        self.deferred_read
            .as_ref()
            .or(self.pending.as_ref())
            .filter(|p| !p.background)
    }

    fn queue(
        &mut self,
        request: HostRequest,
        background: bool,
        readback: Option<Config>,
    ) -> Result<&mut Pending, String> {
        let seq = self.next_seq;
        let Some(next_seq) = seq.checked_add(1) else {
            self.begin_reopen("sequence_exhausted_reconnect");
            return Err("sequence_exhausted_reconnect".into());
        };
        self.next_seq = next_seq;
        let next = Pending {
            request,
            seq,
            sent: None,
            background,
            readback,
            receipt: None,
        };
        // Only a matching Try reply can authorize the next renewal. Keep the
        // read visible to the operator while that reply is outstanding.
        if !background
            && self.pending.as_ref().is_some_and(Pending::is_trial_renewal)
            && matches!(
                next.request,
                HostRequest::GetConfig | HostRequest::GetTuning
                    | HostRequest::GetProbeTemperatures | HostRequest::ListProbes
            )
        {
            return Ok(self.deferred_read.insert(next));
        }
        self.cancel_pending("board_request_superseded");
        Ok(self.pending.insert(next))
    }

    fn drive_pending(&mut self, client: &dyn SessionClient, now: Instant) {
        let Some(pending) = self.pending.as_mut() else {
            return;
        };
        let handshake = matches!(
            pending.request,
            HostRequest::OpenSession { .. } | HostRequest::ReopenSession { .. }
        );
        if let Some((first, last)) = pending.sent {
            let timeout = if matches!(pending.request, HostRequest::Stop) {
                STOP_TIMEOUT
            } else {
                REQUEST_TIMEOUT
            };
            let retry = if now.saturating_duration_since(first) >= timeout {
                if !handshake {
                    let pending = self.pending.take().expect("was pending");
                    self.handle_failure(&pending, "reply_timeout", now);
                    return;
                }
                // The OPEN may already have reached the board. Keep its identity and accept
                // a delayed ACK even while reducing the retry rate.
                if matches!(pending.request, HostRequest::OpenSession { .. }) {
                    self.error
                        .get_or_insert_with(|| "open_session: reply_timeout".into());
                }
                HANDSHAKE_RETRY
            } else {
                REQUEST_RETRY
            };
            if now.saturating_duration_since(last) < retry {
                return;
            }
        }
        let Some(hello) = self.hello else { return };
        match client.send_board_request(&pending.request, hello.nonce, self.id, pending.seq) {
            Ok(()) => pending.sent = Some((pending.sent.map_or(now, |sent| sent.0), now)),
            Err(error) if handshake || matches!(pending.request, HostRequest::Stop) => {
                pending.sent = Some((pending.sent.map_or(now, |sent| sent.0), now));
                self.error = Some(format!("{}: {error}", pending.name()));
            }
            Err(error) => {
                let pending = self.pending.take().expect("was pending");
                if matches!(pending.request, HostRequest::SetTargets { .. }) {
                    self.remember_control();
                }
                self.handle_failure(&pending, &error, now);
            }
        }
    }

    fn ingest(&mut self, rx: BoardRx) {
        let h = rx.frame.header;
        if h.session_id != self.id
            || h.seq <= self.last_board_seq
            || self
                .pending
                .as_ref()
                .is_some_and(|p| matches!(p.request, HostRequest::ReopenSession { .. }))
        {
            return;
        }
        let Ok(message) = BoardMessage::decode(&rx.frame) else {
            return;
        };
        self.last_board_seq = h.seq;
        self.last_activity = Some(rx.received_at);
        if let BoardMessage::Ack(ack) = message {
            self.accept_ack(ack, h.seq, rx.received_at);
            return;
        }
        if !self.opened {
            return;
        }
        match message {
            BoardMessage::Telemetry(value) => {
                // A protection transition can clear the trial between two polls.
                if value.mode != 0 || value.output_state != RUNNING || value.flags & (1 << 3) != 0 {
                    self.tuning_trial = None;
                    if self.pending.as_ref().is_some_and(Pending::is_trial_renewal) {
                        self.pending = self.deferred_read.take();
                    }
                }
                if let Some(previous) = &self.telemetry {
                    let previous = &previous.value;
                    let authority_changed = previous.mode != value.mode
                        || previous.output_state != value.output_state
                        || previous.config_revision != value.config_revision
                        || previous.grant_id != value.grant_id;
                    if authority_changed || previous.flags != value.flags {
                        let before = self.intent_epoch;
                        self.intent_epoch = before.wrapping_add(1);
                        if !authority_changed && self.active_experiment.is_some() {
                            let first = match self.experiment_flag_epochs {
                                Some((start, end)) if end == before => start,
                                _ => before,
                            };
                            self.experiment_flag_epochs = Some((first, self.intent_epoch));
                        }
                    }
                }
                if self.resume.as_ref().is_some_and(|r| {
                    !resume_allowed(&value)
                        || value.config_revision != r.revision
                        || self.hello == Some(r.device)
                        || (self.grant.is_none() && (value.mode != 0 || value.grant_id != 0))
                }) {
                    self.cancel_resume();
                    if self.grant.is_some() {
                        self.remove_grant("board_reclaimed_control");
                    }
                }
                if let Some(grant) = self.grant {
                    if h.seq > grant.at_seq
                        && (value.grant_id != grant.id
                            || value.mode != grant.mode
                            || value.output_state != RUNNING)
                    {
                        self.cancel_resume();
                        self.stop_boot_restore("blocked");
                        self.remove_grant("board_reclaimed_control");
                        self.error = Some("board_reclaimed_control".into());
                    }
                }
                if self
                    .config
                    .as_ref()
                    .is_some_and(|c| c.revision != value.config_revision)
                {
                    self.config = None;
                }
                self.sample_output_readback(&value, h.seq, rx.received_at);
                self.telemetry = Some(Stamped {
                    value,
                    seq: h.seq,
                    at: rx.received_at,
                });
                // Consume transitions in receive order, even when several frames are in one tick
                // or another request is pending. Only renewal sends the computed target.
                let _ = self.update_automatic(rx.received_at);
            }
            BoardMessage::Config {
                request_seq,
                config,
            } if self.expects(request_seq, |r| matches!(r, HostRequest::GetConfig)) => {
                let pending = self.pending.take().expect("matched pending");
                if pending
                    .readback
                    .as_ref()
                    .is_some_and(|expected| *expected != config)
                {
                    self.handle_failure(
                        &pending,
                        "configuration_readback_mismatch",
                        rx.received_at,
                    );
                } else {
                    if self
                        .resume
                        .as_ref()
                        .is_some_and(|resume| resume.revision != config.revision)
                    {
                        self.cancel_resume();
                    }
                    if self.config.as_ref() != Some(&config) {
                        self.intent_epoch = self.intent_epoch.wrapping_add(1);
                    }
                    self.config_seen_revision = Some(config.revision);
                    self.config = Some(config);
                    self.config_retry_at = None;
                    if self
                        .error
                        .as_deref()
                        .is_some_and(|error| error.starts_with("get_config: "))
                    {
                        self.error = None;
                    }
                    self.finish_request(&pending, RequestState::Succeeded, None);
                }
            }
            BoardMessage::ProbeTemperatures { request_seq, readings }
                if self.expects(request_seq, |r| matches!(r, HostRequest::GetProbeTemperatures)) =>
            {
                let pending = self.pending.take().expect("matched pending");
                self.probes = readings.iter().map(|(rom, _)| *rom).collect();
                self.probe_temperatures = Some(readings.iter()
                    .map(|(rom, value)| (rom_text(rom), *value)).collect());
                self.probes_at = Some(rx.received_at);
                self.finish_request(&pending, RequestState::Succeeded, None);
            }
            BoardMessage::Probes { request_seq, roms }
                if self.expects(request_seq, |r| matches!(r, HostRequest::ListProbes)) =>
            {
                let pending = self.pending.take().expect("matched pending");
                self.probes = roms;
                self.probe_temperatures = None;
                self.probes_at = Some(rx.received_at);
                self.finish_request(&pending, RequestState::Succeeded, None);
            }
            BoardMessage::Power { request_seq, status }
                if self.expects(request_seq, |r| matches!(r, HostRequest::GetPower)) =>
            {
                self.pending = None;
                self.power = Some(status);
                self.power_at = Some(rx.received_at);
            }
            BoardMessage::Firmware { request_seq, info }
                if self.expects(request_seq, |r| matches!(r, HostRequest::GetFirmware)) =>
            {
                self.pending = None;
                self.firmware = Some(info);
                self.firmware_checked = true;
                // The decoder returns variant=None for both old replies and unknown IDs.
                self.firmware_legacy_format = rx.frame.payload.len() == 11;
            }
            BoardMessage::TemperatureCalibration {
                request_seq,
                status,
            } if self.expects(request_seq, |r| {
                matches!(
                    r,
                    HostRequest::GetTemperatureCalibration
                        | HostRequest::SetTemperatureCalibration { .. }
                )
            }) =>
            {
                let pending = self.pending.take().expect("matched pending");
                if let HostRequest::SetTemperatureCalibration {
                    action,
                    revision,
                    cold_target_centi_c,
                } = pending.request
                {
                    let confirmed = match action {
                        CalibrationAction::Begin => {
                            status.revision == revision
                                && status.collecting
                                && status.cold_target_centi_c == cold_target_centi_c
                        }
                        CalibrationAction::Cancel => {
                            status.revision == revision && !status.collecting
                        }
                        CalibrationAction::Save => {
                            revision.checked_add(1) == Some(status.revision)
                                && !status.collecting
                                && status.curves.is_some()
                        }
                        CalibrationAction::Reset => {
                            revision.checked_add(1) == Some(status.revision)
                                && !status.collecting
                                && status.curves.is_none()
                        }
                    };
                    if !confirmed {
                        self.handle_failure(
                            &pending,
                            "configuration_readback_mismatch",
                            rx.received_at,
                        );
                        return;
                    }
                }
                self.temperature_calibration = Some(status);
                self.finish_request(&pending, RequestState::Succeeded, None);
            }
            BoardMessage::Diagnostic(message) => self.diagnostic = Some(message),
            BoardMessage::Tuning {
                request_seq,
                status,
            } if self.expects(request_seq, |r| {
                matches!(
                    r,
                    HostRequest::GetTuning
                        | HostRequest::SetTuning { .. }
                        | HostRequest::FanCalibration { .. }
                )
            }) =>
            {
                let pending = self.pending.take().expect("matched pending");
                if let HostRequest::SetTuning {
                    action,
                    revision,
                    settings,
                } = &pending.request
                {
                    let confirmed = match action {
                        TuneAction::Try => {
                            status.revision == *revision
                                && status.trial
                                && settings.as_ref() == Some(&status.effective)
                        }
                        TuneAction::Cancel => status.revision == *revision && !status.trial,
                        TuneAction::Save => {
                            revision.checked_add(1) == Some(status.revision)
                                && status.saved
                                && !status.trial
                                && settings.as_ref() == Some(&status.stored)
                        }
                    };
                    if !confirmed {
                        self.tuning_trial = None;
                        self.handle_failure(
                            &pending,
                            "configuration_readback_mismatch",
                            rx.received_at,
                        );
                        return;
                    }
                    if *action == TuneAction::Try {
                        self.tuning_trial = Some((*revision, status.effective.clone()));
                    }
                }
                if let HostRequest::FanCalibration { revision, spec } = pending.request {
                    if status.revision != revision
                        || (spec.is_none() && status.fan_calibration.phase != 0)
                        || (spec.is_some()
                            && !pending.background
                            && !status.fan_calibration.active())
                    {
                        self.handle_failure(
                            &pending,
                            "configuration_readback_mismatch",
                            rx.received_at,
                        );
                        return;
                    }
                    if status.fan_calibration.active() {
                        self.fan_calibration = spec.map(|spec| (revision, spec));
                    }
                }
                // Reading the current trial does not extend its lease.
                let reading_trial = matches!(pending.request, HostRequest::GetTuning)
                    && self.tuning_trial.as_ref().is_some_and(|(revision, settings)| {
                        status.trial && *revision == status.revision && *settings == status.effective
                    });
                if !reading_trial {
                    if matches!(pending.request, HostRequest::GetTuning) {
                        self.tuning_trial = None;
                    }
                    self.tuning_poll_at = Some(rx.received_at + TUNING_PERIOD);
                }
                if self
                    .tuning
                    .as_ref()
                    .is_none_or(|old| old.stored != status.stored)
                {
                    self.controller = auto::Controller::default();
                }
                self.tuning_unsupported = false;
                self.tuning_at = Some(rx.received_at);
                self.tuning = Some(status);
                self.finish_request(&pending, RequestState::Succeeded, None);
            }
            _ => {}
        }
    }

    fn accept_ack(&mut self, ack: Ack, board_seq: u32, received_at: Instant) {
        if !self.expects(ack.request_seq, |_| true) {
            return;
        }
        let pending = self.pending.take().expect("matched pending");
        if matches!(pending.request, HostRequest::GetProbeTemperatures)
            && ack.refusal() == Some("unsupported_action")
        {
            self.probe_temperatures_unsupported = true;
            match self.queue(HostRequest::ListProbes, false, None) {
                Ok(list) => list.receipt = pending.receipt,
                Err(reason) => self.finish_request(&pending, RequestState::Failed, Some(&reason)),
            }
            return;
        }
        if matches!(pending.request, HostRequest::GetTemperatureCalibration)
            && ack.refusal() == Some("unsupported_action")
        {
            self.calibration_unsupported = true;
            return;
        }
        if matches!(pending.request, HostRequest::GetTuning)
            && ack.refusal() == Some("unsupported_action")
        {
            self.tuning_unsupported = true;
            self.tuning = None;
            self.tuning_at = None;
            self.finish_request(&pending, RequestState::Failed, ack.refusal());
            return;
        }
        if let Some(reason) = ack.refusal() {
            if self.closing && !self.shutdown_retried && reason == "board_state_blocked"
                && matches!(pending.request, HostRequest::PowerControl { prepare: true, .. })
            {
                self.shutdown_retried = true;
                self.shutdown_retry = Some((board_seq, pending.request));
                return;
            }
            if matches!(pending.request, HostRequest::GetConfig)
                && pending.readback.is_none()
                && reason == "board_state_blocked"
                && ack.config_revision == 0
            {
                // The protocol reports an uninitialized configuration as a refusal with revision zero.
                self.config_seen_revision = Some(0);
                self.config = None;
                self.config_retry_at = None;
                if self
                    .error
                    .as_deref()
                    .is_some_and(|error| error.starts_with("get_config: "))
                {
                    self.error = None;
                }
                self.finish_request(&pending, RequestState::Succeeded, None);
                return;
            }
            self.handle_failure(&pending, reason, received_at);
            if matches!(pending.request, HostRequest::OpenSession { .. }) {
                self.pending = Some(pending);
            }
            return;
        }
        match &pending.request {
            HostRequest::OpenSession { .. } => {
                self.opened = true;
                self.opened_at = Some(received_at);
                self.write_enabled = false;
                self.error = None;
            }
            HostRequest::SetWritePermission { enabled } => {
                self.write_enabled = *enabled;
                if *enabled {
                    if let Some(request) = self.shutdown_request.take() {
                        let _ = self.queue(request, false, None);
                    }
                }
            }
            HostRequest::PowerControl { prepare, .. } => {
                if *prepare { self.shutdown_confirmed = true; }
                else if let Some(power) = self.power.as_mut() { power.state = POWER_RESUMED; }
            }
            HostRequest::AcquireControl { mode } => {
                if ack.grant_id == 0 {
                    self.handle_failure(&pending, "invalid_grant_reply", received_at);
                    return;
                }
                self.grant = Some(Grant {
                    id: ack.grant_id,
                    mode: *mode,
                    at_seq: board_seq,
                    accepted_at: received_at,
                });
                if let Some(status) = self.tuning.as_mut().filter(|status| status.trial) {
                    // ACQUIRE revokes the trial without changing the saved revision.
                    // Discard its live limit evidence and poll again after the first target.
                    status.trial = false;
                    status.effective.clone_from(&status.stored);
                    status.water_floor = None;
                    status.rate_limits = 0;
                    status.automatic_feedback = None;
                    self.tuning_at = None;
                    self.tuning_poll_at = None;
                }
                self.next_renew = None;
            }
            HostRequest::SetTargets { duty, switches, .. } => {
                let targets = Targets {
                    duty: *duty,
                    switches: *switches,
                };
                self.readback.written(targets.compare_values(), received_at);
                self.requested = Some(targets);
                if self.grant.is_some_and(|grant| grant.mode == HOST_MANUAL) {
                    self.manual = Some(targets);
                }
                self.next_renew = Some(received_at + TARGET_PERIOD);
            }
            HostRequest::Stop => {
                self.stop_ack_seq = board_seq;
                self.error = None;
            }
            HostRequest::WriteConfig(config) => {
                if ack.config_revision <= config.revision {
                    self.handle_failure(
                        &pending,
                        "invalid_configuration_revision_reply",
                        received_at,
                    );
                    return;
                }
                let mut config = config.clone();
                config.revision = ack.config_revision;
                self.config = None;
                self.config_seen_revision = None;
                self.config_retry_at = None;
                match self.queue(HostRequest::GetConfig, false, Some(config)) {
                    Ok(readback) => readback.receipt = pending.receipt,
                    Err(reason) => {
                        self.finish_request(&pending, RequestState::Failed, Some(&reason))
                    }
                }
                return;
            }
            HostRequest::GetConfig
            | HostRequest::GetPower
            | HostRequest::GetFirmware
            | HostRequest::ListProbes
            | HostRequest::GetProbeTemperatures
            | HostRequest::GetTemperatureCalibration
            | HostRequest::SetTemperatureCalibration { .. }
            | HostRequest::GetTuning
            | HostRequest::SetTuning { .. }
            | HostRequest::FanCalibration { .. } => {
                self.handle_failure(&pending, "unexpected_ack_without_payload", received_at);
                return;
            }
            _ => {}
        }
        self.finish_request(&pending, RequestState::Succeeded, None);
    }

    fn expects(&self, seq: u32, is_expected: impl FnOnce(&HostRequest) -> bool) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.sent.is_some() && p.seq == seq && is_expected(&p.request))
    }

    fn handle_failure(&mut self, p: &Pending, reason: &str, now: Instant) {
        if matches!(p.request, HostRequest::SetWritePermission { enabled: true }) {
            self.boot_cancelled = true;
        }
        if matches!(
            p.request,
            HostRequest::SetWritePermission { .. } | HostRequest::AcquireControl { .. }
        ) {
            self.resume = None;
        }
        if matches!(p.request, HostRequest::SetWritePermission { .. } | HostRequest::AcquireControl { .. }
            | HostRequest::PowerControl { .. } | HostRequest::SetTargets { .. }) {
            self.stop_boot_restore("blocked");
        }
        if matches!(p.request, HostRequest::GetPower) {
            self.power_unsupported = reason == "unsupported_action";
            self.power_due = Some(now + FIRMWARE_RETRY_DELAY);
            if self.boot.as_ref().is_some_and(|boot| boot.manual.is_some()) {
                self.stop_boot_restore("blocked");
            }
            return;
        }
        if matches!(p.request, HostRequest::GetFirmware) {
            self.firmware_checked = reason == "unsupported_action";
            self.firmware_retry_at = Some(now + FIRMWARE_RETRY_DELAY);
            return;
        }
        if p.background && matches!(p.request, HostRequest::GetTemperatureCalibration) {
            return;
        }
        if matches!(
            p.request,
            HostRequest::SetTargets { .. } | HostRequest::AcquireControl { .. }
        ) {
            self.remove_grant("board_reclaimed_control");
        }
        if matches!(p.request, HostRequest::GetConfig) && self.config.is_none() {
            self.config_seen_revision = None;
            self.config_retry_at = Some(now + CONFIG_RETRY_DELAY);
        }
        let reason = if p.readback.is_some() && reason == "reply_timeout" {
            "configuration_readback_timeout"
        } else {
            reason
        };
        self.error = Some(format!("{}: {reason}", p.name()));
        self.finish_request(p, RequestState::Failed, Some(reason));
    }

    fn finish_request(&mut self, p: &Pending, state: RequestState, error: Option<&str>) {
        if p.is_trial_renewal() {
            self.pending = self.deferred_read.take();
        }
        if let Some(receipt) = p.receipt.clone() {
            self.record_result(receipt, state, error);
        }
    }

    fn record_result(&mut self, receipt: BoardRequestReceipt, state: RequestState, error: Option<&str>) {
        if self.request_results.len() == REQUEST_RESULT_LIMIT {
            self.request_results.pop_front();
        }
        self.request_results.push_back(RequestResult { receipt, state, error: error.map(str::to_owned) });
    }

    fn cancel_pending(&mut self, reason: &str) {
        if let Some(read) = self.deferred_read.take() {
            self.finish_request(&read, RequestState::Cancelled, Some(reason));
        }
        if let Some(pending) = self.pending.take() {
            self.finish_request(&pending, RequestState::Cancelled, Some(reason));
        }
    }

    fn remove_grant(&mut self, reason: &str) {
        self.intent_epoch = self.intent_epoch.wrapping_add(1);
        self.grant = None;
        self.manual = None;
        self.requested = None;
        self.readback = OutputReadback::default();
        self.next_renew = None;
        self.controller = auto::Controller::default();
        self.demand = demand::Demand::default();
        self.demand_output = None;
        self.releasing_heat = None;
        if self
            .pending
            .as_ref()
            .is_some_and(|p| matches!(p.request, HostRequest::SetTargets { .. }))
        {
            self.cancel_pending(reason);
        }
    }

    fn refresh_config_if_needed(&mut self, now: Instant) {
        if self.config_retry_at.is_some_and(|retry_at| now < retry_at) {
            return;
        }
        let revision = self.telemetry.as_ref().map(|t| t.value.config_revision);
        if self.config_seen_revision.is_none()
            || revision.is_some_and(|r| Some(r) != self.config_seen_revision)
        {
            let _ = self.queue(HostRequest::GetConfig, true, None);
        }
    }

    fn refresh_temperature_calibration(&mut self, now: Instant) {
        if self.calibration_unsupported || self.calibration_poll_at.is_some_and(|next| now < next) {
            return;
        }
        let Some(telemetry) = self.telemetry.as_ref() else {
            return;
        };
        if !self
            .config
            .as_ref()
            .is_some_and(|config| config.revision == telemetry.value.config_revision)
        {
            return;
        }
        if telemetry.value.output_state == STOPPED
            || self
                .temperature_calibration
                .as_ref()
                .is_none_or(|s| s.collecting || s.revision != telemetry.value.config_revision)
        {
            self.calibration_poll_at = Some(now + CONFIG_RETRY_DELAY);
            let _ = self.queue(HostRequest::GetTemperatureCalibration, true, None);
        }
    }

    fn automatic_profile(&self) -> Option<auto::Profile> {
        match self.hello?.control_profile {
            PROFILE_1 => Some(auto::Profile::One),
            PROFILE_2 => Some(auto::Profile::Two),
            _ => None,
        }
    }

    fn automatic_config_ready(&self, revision: u32) -> bool {
        self.config
            .as_ref()
            .is_some_and(|config| config.revision == revision)
            && (self.tuning_unsupported
                || self
                    .tuning
                    .as_ref()
                    .is_some_and(|status| status.revision == revision))
    }

    fn refresh_tuning(&mut self, now: Instant) {
        if self.tuning_unsupported
            || (self.temperature_calibration.is_none() && !self.calibration_unsupported)
            || self.tuning_poll_at.is_some_and(|due| now < due)
            || self.grant.is_some_and(|grant| {
                self.requested.is_none()
                    && now.saturating_duration_since(grant.accepted_at) < TUNING_PERIOD
            })
        {
            return;
        }
        let Some(t) = self
            .telemetry
            .as_ref()
            .filter(|t| elapsed_ms(now, t.at) <= FRAME_FRESH_MS)
        else {
            self.tuning_trial = None;
            self.fan_calibration = None;
            return;
        };
        let eligible = self.write_enabled
            && t.value.mode == 0
            && t.value.output_state == RUNNING
            && t.value.flags & (1 << 3) == 0;
        let trial = self
            .tuning_trial
            .take()
            .filter(|(revision, _)| eligible && *revision == t.value.config_revision);
        let calibration = self
            .fan_calibration
            .take()
            .filter(|(revision, _)| eligible && *revision == t.value.config_revision);
        let request = if let Some((revision, spec)) = calibration {
            HostRequest::FanCalibration {
                revision,
                spec: Some(spec),
            }
        } else if let Some((revision, settings)) = trial {
            HostRequest::SetTuning {
                action: TuneAction::Try,
                revision,
                settings: Some(settings),
            }
        } else {
            HostRequest::GetTuning
        };
        self.tuning_poll_at = Some(now + TUNING_PERIOD);
        let _ = self.queue(request, true, None);
    }

    fn control_telemetry(&self, now: Instant, grant: Grant) -> Option<&Stamped> {
        let t = self.telemetry.as_ref()?;
        (self.write_enabled
            && elapsed_ms(now, t.at) <= FRAME_FRESH_MS
            && t.value.grant_id == grant.id
            && t.value.mode == grant.mode
            && t.value.output_state == RUNNING)
            .then_some(t)
    }

    fn sent_target(&self) -> Option<Targets> {
        let pending = self.pending.as_ref().filter(|p| p.sent.is_some())?;
        let HostRequest::SetTargets { duty, switches, .. } = pending.request else {
            return None;
        };
        Some(Targets { duty, switches })
    }

    fn sample_output_readback(&mut self, value: &Telemetry, seq: u32, at: Instant) {
        let Some(requested) = self.requested else {
            return;
        };
        if self.telemetry_stale(at) {
            self.readback.unavailable(at);
        }
        let applied = Targets {
            duty: value.applied_duty,
            switches: value.switch_drives,
        }
        .compare_values();
        let expected = requested.compare_values();
        let automatic = value.mode == HOST_AUTO;
        let tuning = self.current_tuning_trace(value.config_revision, at);
        let limited = std::array::from_fn(|index| {
            if value.flags & (1 << 3) != 0 {
                return true;
            }
            if !automatic || applied[index] == expected[index] {
                return false;
            }
            let loop_index = usize::from(index == 2);
            let phase = if index == 2 {
                value.fan_loop
            } else {
                value.pump_loop
            };
            phase != 2
                || tuning.is_some_and(|t| {
                    let duty = requested.duty[index];
                    duty < t.effective.minimum[loop_index]
                        || duty > t.effective.maximum[loop_index]
                        || t.water_floor.is_some_and(|floor| duty < floor[loop_index])
                        || (t.rate_limits >> (2 * loop_index)) & 3 != 0
                        || (index == 2 && (t.fan_attempts != 0 || t.fan_flags & 1 != 0))
                })
        });
        self.readback
            .sample(u64::from(seq), at, applied.map(Some), limited);
    }

    fn current_tuning_trace(&self, revision: u32, now: Instant) -> Option<&TuningStatus> {
        let at = self.tuning_at?;
        (now.saturating_duration_since(at) <= TUNING_PERIOD + AUTO_SERVICE_TIMEOUT)
            .then_some(self.tuning.as_ref()?)
            .filter(|status| status.revision == revision)
    }

    fn update_automatic(&mut self, now: Instant) -> Option<Targets> {
        let profile = self.automatic_profile()?;
        let grant = self.grant.filter(|grant| grant.mode == HOST_AUTO)?;
        let t = self.control_telemetry(now, grant)?;
        let config = self.config.as_ref()?;
        if !self.automatic_config_ready(t.value.config_revision) {
            return None;
        }
        let age = elapsed_ms(now, t.at);
        // A board trial only applies in onboard automatic mode. Only an explicit
        // unsupported reply from older firmware permits using the default policy.
        let tuning = self.tuning.as_ref().map(|status| &status.stored);
        let flow_fresh_ms = tuning.map_or(FLOW_FRESH_MS, |tuning| {
            let configured = tuning.flow_stop_ms;
            if configured == 0 {
                FLOW_FRESH_MS
            } else {
                u32::from(configured)
            }
        });
        let flow = (t.value.flow.value != 0 && t.value.flow.usable(age, flow_fresh_ms))
            .then_some((t.value.flow.value, t.value.flow.seq));
        let mut inputs = auto::Inputs {
            flow,
            flow_target: config.flow_target_ml_min,
            fan: fan_sample(&t.value, age),
            applied: t.value.applied_duty,
            cooling_override: t.value.flags & (1 << 3) != 0,
            now_ms: t.value.uptime_ms,
        };
        let mut policy = auto::Policy::default();
        if let Some(stored) = tuning {
            policy.gains = stored.gains.map(|gain| f32::from(gain) / 100000.0);
            policy.fan_target_centi_c = f32::from(stored.fan_target_centi_c);
            policy.minimum = stored.minimum.map(f32::from);
            policy.maximum = stored.maximum.map(f32::from);
        }
        if let Some(trace) = self.current_tuning_trace(config.revision, now) {
            policy.rate_limits = trace.rate_limits;
            if let Some(floor) = trace.water_floor {
                for (minimum, floor) in policy.minimum.iter_mut().zip(floor) {
                    *minimum = minimum.max(f32::from(floor));
                }
            }
        }
        if inputs.cooling_override {
            self.demand = demand::Demand::default();
        }
        self.demand_output = (!inputs.cooling_override)
            .then_some(())
            .and(self.heat_config.as_ref().or(self.releasing_heat.as_ref()))
            .and_then(|heat| {
                // Buffered frames can predate the latest publication. Keep the
                // prior power baseline until the new sequence is eligible.
                let sample = if self.heat.at.is_none_or(|at| at <= now) {
                    self.previous_heat = None;
                    &self.heat
                } else {
                    match &self.previous_heat {
                        Some(previous) if previous.at.is_none_or(|at| at <= now) => previous,
                        _ if self.releasing_heat.is_some() => &HeatSnapshot::default(),
                        _ => return self.demand_output,
                    }
                };
                let sample_age = sample.at.map(|at| elapsed_ms(now, at));
                let sources = heat.channels.each_ref().map(|channels| {
                    let reading = |id: &Option<String>| {
                        sample_age.filter(|&age| age <= TEMPERATURE_FRESH_MS)?;
                        heat.reading(sample, id.as_deref()?)
                    };
                    demand::Sample {
                        watts: reading(&channels[0]),
                        temperature_c: reading(&channels[1]),
                    }
                });
                Some(self.demand.update(
                    &heat.settings,
                    demand::Inputs {
                        now_ms: inputs.now_ms,
                        sampled_ms: inputs.now_ms.wrapping_sub(sample_age.unwrap_or_default()),
                        seq: sample.seq,
                        base_flow_ml_min: config.flow_target_ml_min,
                        sources,
                    },
                ))
            });
        if let Some(demand) = self.demand_output {
            inputs.flow_target = demand.flow_ml_min;
            policy.feed = [demand.boost_pct, demand.fan_pct];
            policy.minimum[0] = demand
                .temperature_floor
                .into_iter()
                .fold(policy.minimum[0], f32::max)
                .min(policy.maximum[0]);
            if self.releasing_heat.is_some()
                && demand.flow_ml_min == demand.base_flow_ml_min
                && demand.boost_pct < 0.05
                && demand.fan_pct < 0.05
                && demand
                    .temperature_floor
                    .into_iter()
                    .all(|floor| floor < 0.05)
            {
                self.releasing_heat = None;
                self.demand_output = None;
            }
        }
        Some(Targets {
            duty: self.controller.step_with_policy(inputs, profile, policy),
            switches: 7,
        })
    }

    fn renewal(&mut self, now: Instant) -> Option<HostRequest> {
        if self.experiment_outputs_aborted {
            return None;
        }
        if self.resume.is_some() {
            return None;
        }
        let grant = self.grant?;
        let t = self.control_telemetry(now, grant)?;
        let (telemetry_seq, config_revision) = (t.seq, t.value.config_revision);
        let targets = if grant.mode == HOST_AUTO {
            self.update_automatic(now)?
        } else if let Some(manual) = self.manual {
            manual
        } else {
            // Hold the board's actual outputs while the first manual edit is
            // pending. Never turn a forced cooling override into a manual target.
            if t.seq <= grant.at_seq
                || now.saturating_duration_since(grant.accepted_at) < TARGET_PERIOD
                || t.value.flags & (1 << 3) != 0
            {
                return None;
            }
            Targets {
                duty: t.value.applied_duty,
                switches: t.value.switch_drives,
            }
        };
        if self.next_renew.is_some_and(|due| now < due) {
            return None;
        }
        Some(HostRequest::SetTargets {
            grant_id: grant.id,
            config_revision,
            seen_telemetry_seq: if grant.mode == HOST_AUTO {
                telemetry_seq
            } else {
                0
            },
            duty: targets.duty,
            switches: targets.switches,
        })
    }

    #[cfg(windows)]
    pub fn firmware(&self, hello: Hello) -> Option<FirmwareInfo> {
        (self.opened && self.matches_hello(hello))
            .then_some(self.firmware)
            .flatten()
    }

    fn identify_probe_telemetry(&mut self, now: Instant) {
        // A missing firmware reply can outlast a target or trial renewal deadline.
        if self.firmware_checked
            || self.firmware_retry_at.is_some_and(|due| now < due)
            || self.resume.is_some()
            || self.grant.is_some()
            || self.tuning_trial.is_some()
            || self.fan_calibration.is_some()
            || self.active_experiment.is_some()
        {
            return;
        }
        if self
            .config
            .as_ref()
            .is_some_and(|config| config.probe_rom.iter().any(|rom| *rom != [0; 8]))
        {
            let _ = self.probe_firmware();
        }
    }

    fn probe_telemetry_supported(&self) -> bool {
        match self.firmware {
            Some(info) => info
                .variant
                .map_or(self.firmware_legacy_format, |variant| !variant.is_backport()),
            None => self.firmware_checked, // Only an explicit unsupported reply qualifies.
        }
    }

    pub fn probe_firmware(&mut self) -> Result<Option<FirmwareInfo>, String> {
        if self.firmware_checked {
            return self
                .firmware
                .map(Some)
                .ok_or_else(|| "firmware_info_unavailable".into());
        }
        if self.pending.is_none() {
            self.queue(HostRequest::GetFirmware, true, None)?;
        }
        Ok(None)
    }

    #[cfg(windows)]
    pub fn can_update_firmware(&self, now: Instant) -> bool {
        self.telemetry.as_ref().is_some_and(|t| {
            elapsed_ms(now, t.at) <= FRAME_FRESH_MS
                && t.value.flags & (STOPPED_FLAG | STORAGE_ERROR) == STOPPED_FLAG
                && outputs_off(&t.value)
        })
    }

    #[cfg(windows)]
    pub fn enter_bootsel(&mut self, now: Instant) -> Result<(), String> {
        if !self.write_enabled {
            return Err("firmware_write_required".into());
        }
        if !self.can_update_firmware(now) {
            return Err("firmware_stop_required".into());
        }
        if self.foreground_request().is_some() {
            return Err("board_request_in_progress".into());
        }
        self.error = None;
        self.queue(HostRequest::EnterBootsel, false, None)?;
        Ok(())
    }

    pub fn status(&self, device: Option<Device>, now: Instant) -> Value {
        let (generation, version, id, profile, ready, confirmed) = match device {
            None => ("disconnected", Value::Null, None, None, false, false),
            Some(Device::Identifying) => ("identifying", Value::Null, None, None, false, false),
            Some(Device::Legacy { confirmed }) => {
                ("legacy", Value::Null, None, None, true, confirmed)
            }
            Some(Device::V2(hello)) => (
                "v2",
                json!({"major": 2, "minor": 0}),
                Some(format!("{:016X}", hello.device_id)),
                Some(hello.control_profile),
                false,
                false,
            ),
            Some(Device::Unsupported { major, minor }) => (
                "unsupported",
                json!({"major": major, "minor": minor}),
                None,
                None,
                false,
                false,
            ),
        };
        let active = matches!(device, Some(Device::V2(hello)) if self.hello == Some(hello));
        let live = active.then_some(self);
        let sent = live.and_then(Self::sent_target);
        let mut status = json!({
            "generation": generation, "legacy_ready": ready, "legacy_confirmed": confirmed,
            "version": version, "device_id": id, "control_profile": profile,
            "protocol_session": live.filter(|s| s.opened).map(|s| format!("{:016X}", s.id)),
            "intent_epoch": live.map(|s| s.intent_epoch),
            "session_open": live.is_some_and(|s| s.opened),
            "write_enabled": live.is_some_and(|s| s.write_enabled),
            "telemetry": live.and_then(|s| s.telemetry.as_ref()).map(|t| telemetry_value(&t.value)),
            "telemetry_seq": live.and_then(|s| s.telemetry.as_ref()).map(|t| t.seq),
            "telemetry_age_ms": live.and_then(|s| s.telemetry.as_ref()).map(|t| elapsed_ms(now, t.at)),
            "config": live.and_then(|s| s.config.as_ref()).map(config_value),
            "temperature_calibration": live.and_then(|s| s.temperature_calibration.as_ref())
                .map(calibration_value),
            "tuning": live.and_then(|s| s.tuning.as_ref()),
            "tuning_unsupported": live.is_some_and(|s| s.tuning_unsupported),
            "tuning_age_ms": live.and_then(|s| s.tuning_at).map(|at| elapsed_ms(now, at)),
            "heat": live.map(|s| &s.heat),
            "heat_names": live.map(|s| s.heat.channels.iter().filter_map(|channel| {
                Some((&channel.id, channel.display_name.as_ref()?))
            }).collect::<std::collections::BTreeMap<_, _>>()),
            "heat_config": live.and_then(|s| s.heat_config.as_ref()),
            "heat_demand": live.and_then(|s| s.demand_output),
            "heat_effective_sources": live.map(|s| s.effective_heat_sources(now)),
            "host_feedback": live.filter(|s| s.grant.is_some_and(|g| g.mode == HOST_AUTO))
                .map(|s| s.controller.feedback()),
            "probe_temperatures": live.and_then(|s| s.probe_temperatures.as_ref()),
            "probe_telemetry_supported": live.is_some_and(Self::probe_telemetry_supported),
            "probes_age_ms": live.and_then(|s| s.probes_at).map(|at| elapsed_ms(now, at)),
            "probes": live.map(|s| s.probes.iter().map(rom_text).collect::<Vec<_>>()).unwrap_or_default(),
            "requested_duty": live.and_then(|s| s.requested).map(|t| t.duty),
            "requested_switches": live.and_then(|s| s.requested).map(|t| t.switches),
            "sent_duty": sent.map(|t| t.duty),
            "sent_switches": sent.map(|t| t.switches),
            "output_readback": live.filter(|s| s.requested.is_some())
                .map(|s| s.readback.channels(!s.telemetry_stale(now))),
            "pending": live.and_then(Self::foreground_request).map(Pending::name),
            "pending_request": live.and_then(Self::foreground_request).and_then(|p| p.receipt.as_ref()),
            "request_results": self.request_results,
            "error": live.and_then(|s| s.error.as_ref()),
            "diagnostic": live.and_then(|s| s.diagnostic.as_ref()),
        });
        if let Some((_, receipt)) = live.and_then(|s| s.boot.as_ref()).and_then(|b| b.manual.as_ref()) {
            status["pending"] = json!("acquire_control");
            status["pending_request"] = json!(receipt);
        }
        status["power"] = live
            .and_then(|s| s.power)
            .map(|p| {
                let mut data = json!(p);
                data["shutdown_id"] = json!(format!("{:016X}", p.shutdown_id));
                data["age_ms"] = json!(self.power_at.map(|at| elapsed_ms(now, at)));
                data
            })
            .unwrap_or(Value::Null);
        status["power_unsupported"] = json!(live.is_some_and(|s| s.power_unsupported));
        // Discovery and handshake errors occur before a live board exists.
        status["boot_result"] = json!(self.boot_result);
        status["closing"] = json!(self.closing);
        status
    }

    pub fn has_telemetry(&self, device: Option<Device>) -> bool {
        matches!(device, Some(Device::V2(hello)) if self.matches_hello(hello))
            && self.telemetry.is_some()
    }

    pub fn log_projection(&self, device: Option<Device>, now: Instant) -> Value {
        let active = matches!(device, Some(Device::V2(hello)) if self.matches_hello(hello));
        let frame = self.telemetry.as_ref().filter(|_| active);
        let telemetry = frame.map(|t| &t.value);
        let (generation, device_id, control_profile, version) = match device {
            None => ("disconnected", None, None, None),
            Some(Device::Identifying) => ("identifying", None, None, None),
            Some(Device::Legacy { .. }) => ("legacy", None, None, None),
            Some(Device::V2(hello)) => (
                "v2",
                Some(format!("{:016X}", hello.device_id)),
                Some(hello.control_profile),
                Some([2, 0]),
            ),
            Some(Device::Unsupported { major, minor }) => {
                ("unsupported", None, None, Some([major, minor]))
            }
        };
        json!({
            "generation": generation, "device_id": device_id, "version": version,
            "control_profile": control_profile,
            "protocol_session": (active && self.id != 0).then(|| format!("{:016X}", self.id)),
            "legacy_confirmed": matches!(device, Some(Device::Legacy { confirmed: true })),
            "session_open": active && self.opened, "write_enabled": active && self.write_enabled,
            "mode": telemetry.map(|t| t.mode), "grant_id": telemetry.map(|t| t.grant_id),
            "output_state": telemetry.map(|t| t.output_state), "flags": telemetry.map(|t| t.flags),
            "applied_duty": telemetry.map(|t| t.applied_duty), "switch_drives": telemetry.map(|t| t.switch_drives),
            "requested_duty": self.requested.filter(|_| active).map(|t| t.duty),
            "requested_switches": self.requested.filter(|_| active).map(|t| t.switches),
            "sent_duty": active.then(|| self.sent_target().map(|t| t.duty)).flatten(),
            "sent_switches": active.then(|| self.sent_target().map(|t| t.switches)).flatten(),
            "config_revision": telemetry.map(|t| t.config_revision),
            "telemetry": telemetry.map(telemetry_value),
            "telemetry_seq": frame.map(|t| t.seq),
            "telemetry_age_ms": frame.map(|t| elapsed_ms(now, t.at)),
            "output_readback": (active && self.requested.is_some())
                .then(|| self.readback.channels(!self.telemetry_stale(now))),
            "heat_config": self.heat_config.as_ref().filter(|_| active),
            "heat": active.then_some(&self.heat),
            "heat_demand": active.then_some(self.demand_output).flatten(),
            "host_feedback": (active && self.grant.is_some_and(|g| g.mode == HOST_AUTO))
                .then(|| self.controller.feedback()),
            "tuning": active.then_some(self.tuning.as_ref()).flatten(),
            "tuning_unsupported": active && self.tuning_unsupported,
            "tuning_age_ms": self.tuning_at.filter(|_| active).map(|at| elapsed_ms(now, at)),
            "config_readback_revision": self.config.as_ref().filter(|_| active).map(|c| c.revision),
            "pending": self.foreground_request().filter(|_| active).map(Pending::name),
            "error": self.error.as_ref().filter(|_| active),
            "diagnostic": self.diagnostic.as_ref().filter(|_| active),
        })
    }
}

fn outputs_off(telemetry: &Telemetry) -> bool {
    telemetry.switch_drives == 0 && telemetry.applied_duty == [0; 3]
}

fn elapsed_ms(now: Instant, at: Instant) -> u32 {
    now.saturating_duration_since(at)
        .as_millis()
        .min(u128::from(u32::MAX)) as u32
}

fn fan_sample(t: &Telemetry, age: u32) -> Option<auto::FanSample> {
    let water = t.temperature[1];
    let ambient = match t.ambient_active {
        1 => t.temperature[4],
        2 => t.temperature[2],
        _ => return None,
    };
    (water.usable(age, TEMPERATURE_FRESH_MS) && ambient.usable(age, TEMPERATURE_FRESH_MS))
        .then_some(auto::FanSample {
            water_centi_c: water.value,
            ambient_centi_c: ambient.value,
            water_seq: water.seq,
            ambient_seq: ambient.seq,
            ambient_source: t.ambient_active,
        })
}

fn rom_text(rom: &ProbeRom) -> String {
    rom.iter().map(|byte| format!("{byte:02X}")).collect()
}

fn calibration_value(status: &TemperatureCalibration) -> Value {
    json!({
        "revision": status.revision, "probes_bound": status.probes_bound,
        "collecting": status.collecting, "ready": status.ready, "settling": status.settling,
        "waiting_for_slow_cooling": status.waiting_for_slow_cooling,
        "samples": status.samples, "bins": status.bins, "cold_bin": status.cold_bin,
        "hot_bin": status.hot_bin,
        "cold_target_centi_c": status.cold_target_centi_c,
        "curves": status.curves.map(|pair| pair.map(|curve| json!({
            "raw_min": curve.raw_min, "raw_max": curve.raw_max, "rmse_centi_c": curve.rmse_centi_c,
        }))),
    })
}

fn config_value(c: &Config) -> Value {
    json!({
        "revision": c.revision, "flow_target_ml_min": c.flow_target_ml_min,
        "flow_k_ppl": c.flow_k_ppl, "ambient_preferred": c.ambient_preferred,
        "temperature_offset_centi_c": c.temperature_offset_centi_c,
        "probe_rom": c.probe_rom.each_ref().map(rom_text),
    })
}

fn sample_value<T: serde::Serialize>(sample: &Sample<T>) -> Value {
    json!({"value": sample.value, "quality": sample.quality, "age_ms": sample.age_ms, "seq": sample.seq})
}

fn telemetry_value(t: &Telemetry) -> Value {
    json!({
        "uptime_ms": t.uptime_ms, "mode": t.mode, "output_state": t.output_state,
        "flags": t.flags, "grant_id": t.grant_id, "config_revision": t.config_revision,
        "applied_duty": t.applied_duty, "switch_drives": t.switch_drives, "rpm": t.rpm,
        "rpm_valid": t.rpm_valid, "current_ma": t.current_ma, "current_quality": t.current_quality,
        "current_age_ms": t.current_age_ms, "flow": sample_value(&t.flow),
        "temperature": t.temperature.each_ref().map(sample_value),
        "ambient_preferred": t.ambient_preferred, "ambient_active": t.ambient_active,
        "pump_loop": t.pump_loop, "fan_loop": t.fan_loop,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bypass_core::protocol::v2::{Frame, FrameHeader};
    use bypass_core::{
        ControlPacket, SentFrame, TelemetrySnapshot, TransceiverStats, WireEntry, WireTail,
    };
    use std::sync::Mutex;

    #[derive(Default)]
    struct MockPort {
        rx: Mutex<Vec<BoardRx>>,
        tx: Mutex<Vec<(HostRequest, u64, u32)>>,
    }

    impl SessionClient for MockPort {
        fn link_alive(&self) -> bool {
            true
        }
        fn get_telemetry(&self) -> Option<TelemetrySnapshot> {
            None
        }
        fn send_control_flushed(&self, _: &ControlPacket) -> Result<(), String> {
            panic!("legacy send")
        }
        fn send_rejected_all_stop_frame(&self, _: u8) -> Result<SentFrame, String> {
            panic!("legacy send")
        }
        fn wire_entry_at(&self, _: u64) -> Option<WireEntry> {
            None
        }
        fn wire_tail(&self, _: usize) -> WireTail {
            WireTail {
                total: 0,
                entries: vec![],
            }
        }
        fn stats(&self) -> TransceiverStats {
            TransceiverStats::default()
        }
        fn drain_debug(&self, _: usize) -> Vec<String> {
            vec![]
        }
        fn debug_lines_evicted(&self) -> u64 {
            0
        }
        fn drain_board_frames(&self) -> Vec<BoardRx> {
            std::mem::take(&mut *self.rx.lock().unwrap())
        }
        fn send_board_request(
            &self,
            request: &HostRequest,
            _: u64,
            session: u64,
            seq: u32,
        ) -> Result<(), String> {
            self.tx
                .lock()
                .unwrap()
                .push((request.clone(), session, seq));
            Ok(())
        }
    }

    struct Rig {
        host: BoardSession,
        port: MockPort,
        hello: Hello,
        now: Instant,
        board_seq: u32,
    }

    impl Rig {
        fn new() -> Self {
            Self {
                host: BoardSession::default(),
                port: MockPort::default(),
                now: Instant::now(),
                hello: Hello {
                    device_id: 33,
                    nonce: 41,
                    control_profile: PROFILE_2,
                },
                board_seq: 0,
            }
        }

        fn tick(&mut self, ms: u64) {
            self.now += Duration::from_millis(ms);
            self.host
                .service(&self.port, Device::V2(self.hello), self.now);
        }

        fn action(&mut self, action: BoardAction) -> BoardRequestReceipt {
            let receipt = self.host.submit(action, self.now).unwrap();
            self.tick(0);
            receipt
        }

        fn last(&self) -> (HostRequest, u64, u32) {
            self.port
                .tx
                .lock()
                .unwrap()
                .last()
                .expect("request")
                .clone()
        }

        fn rx(&mut self, kind: u8, payload: Vec<u8>) {
            self.board_seq += 1;
            self.port.rx.lock().unwrap().push(BoardRx {
                frame: Frame {
                    header: FrameHeader::v2(kind, self.host.id, self.board_seq),
                    payload,
                },
                received_at: self.now,
            });
        }

        fn ack(&mut self, reply_to: u32, result: u8, grant: u32, revision: u32) {
            let mut bytes = reply_to.to_le_bytes().to_vec();
            bytes.push(result);
            bytes.extend(grant.to_le_bytes());
            bytes.extend(revision.to_le_bytes());
            self.rx(4, bytes);
            self.tick(0);
        }

        fn queue_telemetry(&mut self, mode: u8, output: u8, grant: u32, revision: u32) {
            let mut bytes = vec![0; 108];
            bytes[4] = mode;
            bytes[5] = output;
            bytes[6] = 1; // CURRENT_READY
            bytes[8..12].copy_from_slice(&grant.to_le_bytes());
            bytes[12..16].copy_from_slice(&revision.to_le_bytes());
            bytes[104] = 1;
            self.rx(3, bytes);
        }

        fn telemetry(&mut self, mode: u8, output: u8, grant: u32, revision: u32) {
            self.queue_telemetry(mode, output, grant, revision);
            self.tick(0);
        }

        fn config_reply(&mut self, request_seq: u32, revision: u32, target_ml_min: u32) {
            self.config_with_probe(request_seq, revision, target_ml_min, [0; 8]);
        }

        fn config_with_probe(
            &mut self,
            request_seq: u32,
            revision: u32,
            target_ml_min: u32,
            rom: ProbeRom,
        ) {
            let mut bytes = request_seq.to_le_bytes().to_vec();
            bytes.extend(revision.to_le_bytes());
            bytes.extend(target_ml_min.to_le_bytes());
            bytes.extend(450_u32.to_le_bytes());
            bytes.push(1);
            bytes.extend([0; 34]);
            bytes.extend(rom);
            self.rx(0x21, bytes);
            self.tick(0);
        }

        fn open_and_allow_write(&mut self) {
            self.tick(0);
            let (req, id, seq) = self.last();
            assert!(id != 0);
            assert_eq!(
                req,
                HostRequest::OpenSession {
                    nonce: self.hello.nonce
                }
            );
            assert_eq!(seq, 1);
            self.ack(seq, 0, 0, 1);
            let (request, _, seq) = self.last();
            assert_eq!(request, HostRequest::GetConfig);
            self.config_reply(seq, 1, 1500);
            assert!(self.host.opened);
            assert!(!self.host.write_enabled);
            assert_eq!(
                self.host.submit(BoardAction::Stop, self.now),
                Err("write_not_authorized".into())
            );
            self.action(BoardAction::SetWritePermission { enabled: true });
            assert!(!self.host.write_enabled);
            self.ack(self.last().2, 0, 0, 1);
            assert!(self.host.write_enabled);
        }

        fn request_initial_tuning(&mut self) {
            self.telemetry(0, RUNNING, 0, 1);
            assert_eq!(self.last().0, HostRequest::GetTemperatureCalibration);
            self.ack(self.last().2, 8, 0, 1);
            assert_eq!(self.last().0, HostRequest::GetTuning);
        }

        fn poll_power(&mut self, state: u8, shutdown_id: u64) {
            self.host.poll_power(self.now);
            self.tick(1);
            assert_eq!(self.last().0, HostRequest::GetPower);
            let mut bytes = vec![0; 34];
            bytes[..4].copy_from_slice(&self.last().2.to_le_bytes());
            bytes[4] = 3;
            bytes[9] = state;
            bytes[10..18].copy_from_slice(&shutdown_id.to_le_bytes());
            bytes[18] = CHECK_COMPLETE;
            bytes[19] = ALL_CHANNELS;
            self.rx(0x35, bytes);
            self.tick(1);
            assert_eq!(self.host.power.unwrap().state, state);
        }

        fn identify_older_firmware(&mut self) {
            self.request_initial_tuning();
            self.ack(self.last().2, 8, 0, 1);
            assert_eq!(self.status()["tuning_unsupported"], true);
        }

        fn take_control(&mut self, mode: u8) {
            self.open_and_allow_write();
            self.identify_older_firmware();
            self.action(BoardAction::AcquireControl { mode });
            self.ack(self.last().2, 0, 7, 1);
            self.telemetry(mode, RUNNING, 7, 1);
            if mode == HOST_MANUAL {
                self.action(BoardAction::SetTargets {
                    duty: [50, 70, 65],
                    switches: 5,
                });
            }
            self.ack(self.last().2, 0, 7, 1);
        }

        fn reconnect(&mut self) {
            self.host.link_lost();
            self.hello.nonce += 1;
            self.tick(2000);
            assert!(matches!(self.last().0, HostRequest::OpenSession { .. }));
            self.ack(1, 0, 0, 1);
            assert_eq!(self.last().0, HostRequest::GetConfig);
            self.config_reply(self.last().2, 1, 1500);
        }

        fn trial_reply(&mut self, revision: u32) {
            assert_eq!(self.last().0, HostRequest::GetTuning);
            self.tuning_reply(self.last().2, revision, true);
        }

        fn tuning_reply(&mut self, seq: u32, revision: u32, trial: bool) {
            let mut bytes = vec![0; 118];
            bytes[..4].copy_from_slice(&seq.to_le_bytes());
            bytes[4..8].copy_from_slice(&revision.to_le_bytes());
            bytes[8] = if trial { 3 } else { 1 };
            bytes[11..14].copy_from_slice(&[1, 90, 0]); // Trial water floor.
            for (offset, minimum, gain) in [(19, 45, 2000_u16), (67, 75, 2150)] {
                bytes[offset..offset + 2].copy_from_slice(&gain.to_le_bytes());
                bytes[offset + 10] = minimum;
                bytes[offset + 12..offset + 14].copy_from_slice(&[100, 100]);
            }
            if !trial {
                bytes.copy_within(19..67, 67);
            }
            self.rx(0x31, bytes);
            self.tick(0);
        }

        fn start_trial_renewal(&mut self) -> u32 {
            self.open_and_allow_write();
            self.request_initial_tuning();
            self.tuning_reply(self.last().2, 1, false);
            let mut settings = self.host.tuning.as_ref().unwrap().stored.clone();
            settings.gains[0] = 2150;
            settings.minimum[0] = 75;
            let start = self.action(BoardAction::SetTuning {
                operation: TuneAction::Try,
                revision: 1,
                settings: Some(settings),
            });
            let trial = self.last().0;
            self.tuning_reply(start.seq, 1, true);
            self.tick(500);
            self.telemetry(0, RUNNING, 0, 1);
            self.tick(500);
            assert_eq!(self.last().0, trial);
            assert_ne!(self.last().2, start.seq);
            self.last().2
        }

        fn status(&self) -> Value {
            self.host.status(Some(Device::V2(self.hello)), self.now)
        }

        fn request_context(&self) -> BoardRequestContext {
            let telemetry = self.host.telemetry.as_ref().map(|sample| &sample.value);
            BoardRequestContext {
                device_id: format!("{:016X}", self.hello.device_id),
                protocol_session: format!("{:016X}", self.host.id),
                intent_epoch: self.host.intent_epoch,
                config_revision: telemetry.map(|value| value.config_revision),
                mode: telemetry.map(|value| value.mode),
                output_state: telemetry.map(|value| value.output_state),
                grant_id: telemetry.map(|value| value.grant_id),
                flags: telemetry.map(|value| value.flags),
            }
        }
    }

    #[test]
    fn target_readback_waits_for_ack_and_fresh_telemetry_and_reports_cooling() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.telemetry(0, RUNNING, 0, 1);
        let grant = rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
        rig.ack(grant.seq, 0, 8, 1);
        rig.telemetry(HOST_MANUAL, RUNNING, 8, 1);
        let target = rig.action(BoardAction::SetTargets {
            duty: [0; 3],
            switches: 0,
        });
        assert_eq!(rig.status()["sent_duty"], json!([0, 0, 0]));
        assert!(rig.status()["requested_duty"].is_null());
        rig.ack(target.seq, 0, 8, 1);
        assert_eq!(rig.status()["output_readback"][0]["pending"], true);
        rig.telemetry(HOST_MANUAL, RUNNING, 8, 1);
        assert_eq!(rig.status()["output_readback"][0]["relation"], "unknown");
        rig.tick(120);
        rig.telemetry(HOST_MANUAL, RUNNING, 8, 1);
        assert_eq!(rig.status()["output_readback"][0]["relation"], "equal");
        rig.queue_telemetry(HOST_MANUAL, RUNNING, 8, 1);
        rig.port
            .rx
            .lock()
            .unwrap()
            .last_mut()
            .unwrap()
            .frame
            .payload[6] = 1 << 3;
        rig.tick(0);
        assert_eq!(rig.status()["output_readback"][0]["relation"], "limited");
        rig.now += Duration::from_millis(501);
        assert_eq!(
            rig.status()["output_readback"][0]["relation"],
            "unavailable"
        );
    }

    fn flow(rig: &mut Rig, uptime_ms: u32, seq: u32, value: u32, quality: u8, applied: u8) {
        let mut bytes = vec![0; 108];
        bytes[..4].copy_from_slice(&uptime_ms.to_le_bytes());
        bytes[4] = HOST_AUTO;
        bytes[5] = RUNNING;
        bytes[8..12].copy_from_slice(&7_u32.to_le_bytes());
        bytes[12..16].copy_from_slice(&1_u32.to_le_bytes());
        bytes[16..19].copy_from_slice(&[applied, applied, 35]);
        bytes[19] = 7;
        bytes[36..40].copy_from_slice(&value.to_le_bytes());
        bytes[40] = quality;
        bytes[45..49].copy_from_slice(&seq.to_le_bytes());
        bytes[104] = 1;
        rig.rx(3, bytes);
    }

    fn check_reads_during_trial_renewal(delay_ms: u64) {
        for action in [BoardAction::GetConfig, BoardAction::GetTuning, BoardAction::ListProbes] {
            let mut rig = Rig::new();
            let renewal = rig.start_trial_renewal();
            let trial = rig.last().0;
            let read = rig.action(action);
            assert_eq!(rig.status()["pending_request"], json!(read));
            assert_eq!(rig.last().2, renewal);
            // Telemetry keeps arriving while the control service is paused.
            for _ in 0..delay_ms / 100 {
                rig.now += Duration::from_millis(100);
                rig.queue_telemetry(0, RUNNING, 0, 1);
            }
            rig.now += Duration::from_millis(delay_ms % 100);
            rig.tuning_reply(renewal, 1, true);
            assert_eq!(rig.last().2, read.seq, "service gap {delay_ms} ms");
            match rig.last().0 {
                HostRequest::GetConfig => rig.config_reply(read.seq, 1, 1500),
                HostRequest::GetTuning => rig.tuning_reply(read.seq, 1, true),
                HostRequest::GetProbeTemperatures => {
                    let mut bytes = read.seq.to_le_bytes().to_vec();
                    bytes.push(0);
                    rig.rx(0x2C, bytes);
                    rig.tick(0);
                }
                other => panic!("unexpected read: {other:?}"),
            }
            let status = rig.status();
            let result = status["request_results"].as_array().unwrap().last().unwrap();
            assert_eq!(result["receipt"], json!(read));
            assert_eq!(result["state"], "succeeded");
            rig.tick(500);
            rig.telemetry(0, RUNNING, 0, 1);
            rig.tick(500);
            if delay_ms > 500 {
                assert_eq!(rig.last().0, HostRequest::GetTuning);
            } else {
                assert_eq!(rig.last().0, trial);
            }
            assert!(rig.last().2 > read.seq);
        }
    }

    #[test]
    fn reads_during_trial_renewal_keep_the_next_try() {
        check_reads_during_trial_renewal(0);
        check_reads_during_trial_renewal(500);
    }

    #[test]
    fn reads_during_trial_renewal_survive_service_timeout() {
        check_reads_during_trial_renewal(501);
    }

    #[test]
    fn failed_or_interrupted_trial_renewal_cannot_be_revived_by_a_read() {
        for event in ["refused", "mismatch", "timeout", "cooling", "stop", "revoke", "cancel"] {
            let mut rig = Rig::new();
            let renewal = rig.start_trial_renewal();
            if event == "cancel" {
                let cancel = rig.action(BoardAction::SetTuning {
                    operation: TuneAction::Cancel,
                    revision: 1,
                    settings: None,
                });
                rig.tuning_reply(cancel.seq, 1, false);
            } else {
                let read = rig.action(BoardAction::GetConfig);
                match event {
                    "refused" => rig.ack(renewal, 8, 0, 1),
                    "mismatch" => rig.tuning_reply(renewal, 1, false),
                    "timeout" => {
                        rig.tick(500);
                        rig.telemetry(0, RUNNING, 0, 1);
                        rig.tick(400);
                        rig.tick(0);
                    }
                    "cooling" => {
                        rig.queue_telemetry(0, RUNNING, 0, 1);
                        rig.port.rx.lock().unwrap()[0].frame.payload[6] |= 1 << 3;
                        rig.telemetry(0, RUNNING, 0, 1);
                    }
                    "stop" | "revoke" => {
                        let action = if event == "stop" {
                            BoardAction::Stop
                        } else {
                            BoardAction::SetWritePermission { enabled: false }
                        };
                        let command = rig.action(action);
                        assert_eq!(rig.last().2, command.seq);
                        rig.ack(command.seq, 0, 0, 1);
                    }
                    _ => unreachable!(),
                }
                if !matches!(event, "stop" | "revoke") {
                    assert_eq!(rig.last().2, read.seq, "{event}");
                    rig.config_reply(read.seq, 1, 1500);
                }
            }
            rig.tuning_reply(renewal, 1, true);
            rig.tick(500);
            rig.telemetry(0, RUNNING, 0, 1);
            rig.tick(500);
            assert_eq!(rig.last().0, HostRequest::GetTuning, "{event}");
        }
    }

    #[test]
    fn automatic_takeover_requires_matching_tuning_or_explicit_unsupported_reply() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.request_initial_tuning();
        for revision in [None, Some(2)] {
            if let Some(revision) = revision {
                rig.trial_reply(revision);
            }
            assert_eq!(rig.status()["tuning_unsupported"], false);
            assert_eq!(
                rig.host
                    .submit(BoardAction::AcquireControl { mode: HOST_AUTO }, rig.now),
                Err("matching_board_config_required".into())
            );
        }
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.identify_older_firmware();
        rig.action(BoardAction::AcquireControl { mode: HOST_AUTO });
    }

    #[test]
    fn automatic_takeover_uses_saved_limits_before_the_trial_refresh_returns() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.request_initial_tuning();
        rig.trial_reply(1);
        let request = rig.action(BoardAction::AcquireControl { mode: HOST_AUTO });
        rig.ack(request.seq, 0, 7, 1);
        let status = rig.status();
        assert_eq!(status["tuning"]["trial"], false);
        assert_eq!(status["tuning"]["effective"], status["tuning"]["stored"]);
        assert!(status["tuning_age_ms"].is_null());
        for seq in 1..=3 {
            flow(&mut rig, seq * 20, seq, 1500, 1, 20);
        }
        rig.tick(0);
        assert!(matches!(
            rig.last().0,
            HostRequest::SetTargets {
                duty: [45, 45, 35],
                ..
            }
        ));
        rig.ack(rig.last().2, 0, 7, 1);
        assert_eq!(rig.last().0, HostRequest::GetTuning);
    }

    #[test]
    fn automatic_control_rebases_on_applied_duty_for_every_telemetry_batch_size() {
        for batch_size in [1, 2, 3] {
            let mut rig = Rig::new();
            rig.open_and_allow_write();
            rig.identify_older_firmware();
            rig.action(BoardAction::AcquireControl { mode: HOST_AUTO });
            rig.ack(rig.last().2, 0, 7, 1);
            flow(&mut rig, 20, 1, 1500, 1, 80);
            rig.tick(0);
            assert!(matches!(
                rig.last().0,
                HostRequest::SetTargets {
                    duty: [80, 80, 35],
                    ..
                }
            ));
            rig.ack(rig.last().2, 0, 7, 1);
            flow(&mut rig, 40, 2, 1500, 1, 80);
            rig.tick(0);

            let tx_before = rig.port.tx.lock().unwrap().len();
            for batch in [(120, 2, 0, 6), (220, 3, 1500, 1), (320, 4, 1500, 1)].chunks(batch_size) {
                // Frames from a single serial read share the host receipt time.
                rig.now += Duration::from_millis(batch.len() as u64 * 100);
                for &(uptime_ms, seq, value, quality) in batch {
                    flow(&mut rig, uptime_ms, seq, value, quality, 40);
                }
                rig.tick(0);
            }
            assert_eq!(rig.port.tx.lock().unwrap().len(), tx_before);
            rig.tick(200);
            assert_eq!(rig.port.tx.lock().unwrap().len(), tx_before + 1);
            assert_eq!(
                rig.last().0,
                HostRequest::SetTargets {
                    grant_id: 7,
                    config_revision: 1,
                    seen_telemetry_seq: rig.board_seq,
                    duty: [40, 40, 35],
                    switches: 7,
                },
                "batch size {batch_size}"
            );
        }
    }

    #[test]
    fn only_supported_control_profiles_can_request_host_auto() {
        for (profile, supported) in [(PROFILE_1, true), (PROFILE_2, true), (3, false)] {
            let mut rig = Rig::new();
            rig.hello.control_profile = profile;
            rig.open_and_allow_write();
            rig.identify_older_firmware();
            let result = rig
                .host
                .submit(BoardAction::AcquireControl { mode: HOST_AUTO }, rig.now);
            if supported {
                assert!(result.is_ok());
            } else {
                assert_eq!(result, Err("unsupported_control_profile".into()));
                assert!(rig
                    .host
                    .submit(BoardAction::AcquireControl { mode: HOST_MANUAL }, rig.now)
                    .is_ok());
            }
        }
    }

    #[test]
    fn stop_preempts_a_target_and_retries_only_the_stop_with_the_same_sequence() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.telemetry(0, RUNNING, 0, 1);
        rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
        rig.ack(rig.last().2, 0, 7, 1);
        rig.telemetry(HOST_MANUAL, RUNNING, 7, 1);
        rig.action(BoardAction::SetTargets {
            duty: [20, 30, 40],
            switches: 7,
        });
        let target_seq = rig.last().2;
        rig.action(BoardAction::Stop);
        let stop = rig.last();
        assert!(stop.2 > target_seq);
        assert_eq!(stop.0, HostRequest::Stop);
        rig.ack(target_seq, 0, 0, 1);
        assert!(rig.host.grant.is_none());
        assert_eq!(rig.status()["pending"], "stop");
        rig.tick(250);
        assert_eq!(rig.last(), stop);
        rig.ack(stop.2, 0, 0, 1);
        assert!(rig.status()["pending"].is_null());
        assert!(rig.status()["requested_duty"].is_null());
        assert_eq!(
            rig.port
                .tx
                .lock()
                .unwrap()
                .iter()
                .filter(|(request, _, _)| matches!(request, HostRequest::SetTargets { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn queued_and_sent_stop_refuse_permission_disable_and_release_until_acknowledged() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.telemetry(0, RUNNING, 0, 1);
        rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
        rig.ack(rig.last().2, 0, 7, 1);
        rig.telemetry(HOST_MANUAL, RUNNING, 7, 1);

        let stop_seq = rig.host.next_seq;
        let receipt = rig.host.submit(BoardAction::Stop, rig.now).unwrap();
        for sent in [false, true] {
            assert_eq!(rig.host.pending.as_ref().unwrap().sent.is_some(), sent);
            for action in [
                BoardAction::SetWritePermission { enabled: false },
                BoardAction::ReleaseControl,
            ] {
                assert_eq!(
                    rig.host.submit(action, rig.now),
                    Err("board_request_in_progress".into())
                );
            }
            assert_eq!(
                rig.host.submit(BoardAction::Stop, rig.now).unwrap(),
                receipt
            );
            assert_eq!(rig.host.next_seq, stop_seq + 1);
            assert_eq!(rig.status()["pending"], "stop");
            assert_eq!(rig.status()["pending_request"], json!(receipt));
            assert!(rig.host.write_enabled);
            rig.tick(0);
        }

        let stop = (HostRequest::Stop, rig.host.id, stop_seq);
        assert_eq!(rig.last(), stop);
        rig.tick(250);
        assert_eq!(rig.last(), stop);
        rig.ack(stop_seq, 0, 0, 1);
        assert!(rig.host.grant.is_none());
        assert_eq!(
            rig.host.submit(BoardAction::ReleaseControl, rig.now),
            Err("grant_not_current".into()),
            "pre-STOP telemetry cannot reintroduce the revoked grant"
        );
        let disable = HostRequest::SetWritePermission { enabled: false };
        rig.action(BoardAction::SetWritePermission { enabled: false });
        assert_eq!(rig.last(), (disable.clone(), rig.host.id, stop_seq + 1));
        let relevant_sends: Vec<_> = rig
            .port
            .tx
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, _, seq)| *seq >= stop_seq)
            .map(|(request, _, _)| request.clone())
            .collect();
        assert_eq!(
            relevant_sends,
            [HostRequest::Stop, HostRequest::Stop, disable]
        );
    }

    #[test]
    fn stop_accepts_the_ack_after_two_seconds_of_ramping_and_a_flash_commit() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.action(BoardAction::Stop);
        let stop = rig.last();
        for _ in 0..10 {
            rig.tick(200);
            assert_eq!(rig.last(), stop);
            assert_eq!(rig.status()["pending"], "stop");
        }
        rig.tick(100);
        rig.ack(stop.2, 0, 0, 1);
        assert_eq!(rig.host.stop_ack_seq, rig.host.last_board_seq);
        assert!(rig.status()["pending"].is_null());
        assert!(rig.status()["error"].is_null());
    }

    #[test]
    fn repeated_stop_preserves_its_timeout_and_late_ack_cannot_confirm_a_new_stop() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.action(BoardAction::Stop);
        let first_seq = rig.last().2;
        rig.tick(2999);
        rig.host.submit(BoardAction::Stop, rig.now).unwrap();
        rig.tick(1);
        assert_eq!(rig.status()["error"], "stop: reply_timeout");
        assert!(rig.status()["pending"].is_null());

        rig.action(BoardAction::Stop);
        let second_seq = rig.last().2;
        assert!(second_seq > first_seq);
        rig.ack(first_seq, 0, 0, 0);
        assert_eq!(rig.status()["pending"], "stop");
        rig.ack(second_seq, 0, 0, 0);
        assert!(rig.status()["pending"].is_null());
        assert!(rig.status()["error"].is_null());
    }

    #[test]
    fn initial_open_retries_the_same_identity_after_a_full_timeout() {
        let mut rig = Rig::new();
        rig.tick(0);
        let open = rig.last();
        assert_eq!(
            open.0,
            HostRequest::OpenSession {
                nonce: rig.hello.nonce
            }
        );
        assert_eq!(open.2, 1);

        rig.tick(900);
        assert_eq!(rig.status()["error"], "open_session: reply_timeout");
        assert_eq!(rig.port.tx.lock().unwrap().len(), 1);
        rig.tick(100);
        assert_eq!(
            rig.port.tx.lock().unwrap().as_slice(),
            &[open.clone(), open]
        );

        rig.ack(1, 0, 0, 1);
        assert!(rig.host.opened);
        assert!(!rig.host.write_enabled);
        assert!(rig.status()["error"].is_null());
        assert_eq!(rig.last().0, HostRequest::GetConfig);
        assert_eq!(rig.last().2, 2);
    }

    #[test]
    fn request_context_rechecks_state_after_permission_and_preserves_stop_priority() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.identify_older_firmware();
        let snapshot = rig.host.telemetry.as_ref().unwrap().value.clone();
        let context = rig.request_context();
        let action = BoardAction::AcquireControl { mode: HOST_MANUAL };
        assert_eq!(rig.host.check_request_context(&context, &action), Ok(()));
        for changed in ["revision", "mode", "output", "grant", "flags"] {
            let telemetry = &mut rig.host.telemetry.as_mut().unwrap().value;
            *telemetry = snapshot.clone();
            match changed {
                "revision" => telemetry.config_revision += 1,
                "mode" => telemetry.mode = 1,
                "output" => telemetry.output_state = STOPPED,
                "grant" => telemetry.grant_id = 9,
                "flags" => telemetry.flags |= 1 << 3,
                _ => unreachable!(),
            }
            assert_eq!(
                rig.host.check_request_context(&context, &action),
                Err("stale_intent".into()),
                "{changed}"
            );
            assert_eq!(
                rig.host.check_request_context(&context, &BoardAction::Stop),
                Ok(())
            );
            assert_eq!(
                rig.host.check_request_context(
                    &context,
                    &BoardAction::SetWritePermission { enabled: false }
                ),
                Err("stale_intent".into())
            );
        }
        rig.hello.nonce += 1;
        rig.tick(0);
        for action in [
            BoardAction::Stop,
            BoardAction::SetWritePermission { enabled: false },
        ] {
            assert_eq!(
                rig.host.check_request_context(&context, &action),
                Err("board_session_changed".into())
            );
        }
    }

    #[test]
    fn intent_epoch_cancels_late_writes_before_telemetry_reflects_operator_cancellation() {
        for cancellation in ["stop", "release", "revoke", "experiment"] {
            let mut rig = Rig::new();
            rig.take_control(HOST_MANUAL);
            let context = rig.request_context();
            match cancellation {
                "stop" => {
                    rig.action(BoardAction::Stop);
                }
                "release" => {
                    rig.action(BoardAction::ReleaseControl);
                }
                "revoke" => {
                    rig.action(BoardAction::SetWritePermission { enabled: false });
                }
                "experiment" => rig.host.abort_experiment(),
                _ => unreachable!(),
            }
            assert_eq!(
                rig.host.telemetry.as_ref().unwrap().value.mode,
                context.mode.unwrap()
            );
            assert!(
                rig.host.intent_epoch > context.intent_epoch,
                "{cancellation}"
            );
            assert_eq!(rig.status()["intent_epoch"], rig.host.intent_epoch);
            for action in [
                BoardAction::SetTargets {
                    duty: [99; 3],
                    switches: 7,
                },
                BoardAction::SetWritePermission { enabled: true },
                BoardAction::Start {
                    confirm_uncertain: true,
                },
            ] {
                assert_eq!(
                    rig.host.check_request_context(&context, &action),
                    Err("stale_intent".into()),
                    "{cancellation}"
                );
            }
            assert_eq!(
                rig.host.check_request_context(&context, &BoardAction::Stop),
                Ok(())
            );
        }
    }

    #[test]
    fn calibration_experiment_token_is_invalidated_by_operator_control_intent() {
        let mut rig = Rig::new();
        rig.take_control(HOST_MANUAL);
        let token = rig.host.begin_experiment().unwrap();

        rig.action(BoardAction::SetTargets {
            duty: [55, 65, 75],
            switches: 7,
        });

        assert!(!rig.host.experiment_active(token));
        assert_eq!(
            rig.host.submit_experiment(
                BoardAction::SetTargets {
                    duty: [90, 90, 90],
                    switches: 7,
                },
                rig.now,
                token,
            ),
            Err("calibration_experiment_not_active".into())
        );
    }

    #[test]
    fn calibration_configuration_compare_and_swap_checks_token_epoch_and_expected_value() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        let token = rig.host.begin_experiment().unwrap();
        let epoch = rig.host.intent_epoch;
        let next_epoch = rig.host
            .configure_calibration_heat(None, &None, epoch, false, token)
            .unwrap();
        assert!(next_epoch > epoch);
        assert_eq!(
            rig.host.configure_calibration_heat(None, &None, epoch, false, token),
            Err("calibration_authority_changed".into())
        );
        assert_eq!(
            rig.host.configure_calibration_heat(None, &None, next_epoch, false, token + 1),
            Err("calibration_experiment_not_active".into())
        );
        rig.host.end_experiment(token).unwrap();
        assert!(!rig.host.experiment_active(token));
    }

    #[test]
    fn calibration_active_host_auto_is_never_saved_for_disconnect_resume() {
        let mut rig = Rig::new();
        rig.take_control(HOST_AUTO);
        let token = rig.host.begin_experiment().unwrap();
        assert!(rig.host.resume.is_none());

        rig.host.link_lost();

        assert!(!rig.host.experiment_active(token));
        assert!(rig.host.resume.is_none());
        rig.hello.nonce += 1;
        rig.tick(2000);
        rig.ack(1, 0, 0, 1);
        assert_eq!(rig.last().0, HostRequest::GetConfig);
        rig.config_reply(rig.last().2, 1, 1500);
        rig.telemetry(0, RUNNING, 0, 1);
        assert!(!matches!(rig.last().0, HostRequest::AcquireControl { mode: HOST_AUTO }));
    }

    fn heat_config() -> HeatConfig {
        serde_json::from_value(json!({
            "channels": [[null, null], [null, null]],
            "settings": {
                "sources": [{"weight": 1, "temperature_curve": []}, {"weight": 1, "temperature_curve": []}],
                "pump_response": {"rise_s": 0, "fall_s": 0},
                "fan_response": {"rise_s": 0, "fall_s": 0},
                "temperature_response": {"rise_s": 0, "fall_s": 0},
                "flow_ml_min_per_w": 1, "maximum_flow_ml_min": 3000,
                "boost_pct_per_w": 0, "boost_max_pct": 0, "boost_decay_s": 0,
                "fan_pct_per_w": 0, "fan_max_pct": 0
            }
        })).unwrap()
    }

    #[test]
    fn cached_telemetry_does_not_consume_later_heat_sample() {
        use crate::source_state::HeatChannel;

        let mut rig = Rig::new();
        rig.take_control(HOST_AUTO);
        let cpu = "heat/cpu_power/intelcpu/0/0";
        let mut config = heat_config();
        config.channels[0][0] = Some(cpu.into());
        config.settings.fan_pct_per_w = 0.2;
        config.settings.fan_max_pct = 40.0;
        config.settings.boost_pct_per_w = 0.1;
        config.settings.boost_max_pct = 20.0;
        config.settings.boost_decay_s = 1.0;
        rig.host.configure_heat(Some(config)).unwrap();
        let mut sample = HeatSnapshot {
            seq: 1,
            at: Some(rig.now),
            channels: vec![HeatChannel {
                id: cpu.into(),
                physical_device_id: None,
                display_name: None,
                value: Some(20.0),
                unit: "w",
                validity: "measured",
            }],
            ..HeatSnapshot::default()
        };
        rig.host.observe_heat(sample.clone());
        rig.tick(0);
        assert_eq!(rig.host.demand_output.unwrap().flow_ml_min, 1520);

        rig.now += Duration::from_millis(100);
        flow(&mut rig, 100, 1, 1500, 1, 40);
        sample.seq += 1;
        sample.at = Some(rig.now + Duration::from_millis(5));
        sample.channels[0].value = Some(120.0);
        rig.host.observe_heat(sample.clone());
        rig.tick(10);
        let output = rig.host.demand_output.unwrap();
        assert_eq!(output.flow_ml_min, 1620);
        assert_eq!(output.fan_pct, 24.0);
        assert_eq!(output.boost_pct, 10.0);

        flow(&mut rig, 110, 2, 1500, 1, 40);
        rig.tick(0);
        let repeated = rig.host.demand_output.unwrap();
        assert_eq!(repeated.flow_ml_min, 1620);
        assert!(repeated.boost_pct > 0.0 && repeated.boost_pct < output.boost_pct);

        // Keep telemetry and the grant live while the same power sample expires.
        for uptime in (610..=2610).step_by(500) {
            rig.now += Duration::from_millis(500);
            flow(&mut rig, uptime, uptime, 1500, 1, 40);
            rig.tick(0);
            rig.ack(rig.last().2, 0, 7, 1);
        }
        assert_eq!(rig.host.demand_output.unwrap().flow_ml_min, 1500);

        sample.seq += 1;
        sample.at = Some(rig.now + Duration::from_millis(5));
        sample.channels[0].value = Some(200.0);
        rig.host.observe_heat(sample);
        rig.tick(0);
        assert_eq!(rig.host.demand_output.unwrap().flow_ml_min, 1500);
        rig.tick(5);
        assert_eq!(rig.host.demand_output.unwrap().flow_ml_min, 1700);
        rig.host.configure_heat(None).unwrap();
        rig.tick(0);
        assert!(rig.host.demand_output.is_none());
        assert!(rig.host.releasing_heat.is_none());
    }

    #[test]
    fn gpu_heat_requires_identity_and_rechecks_each_measurement_during_control() {
        use crate::source_state::HeatChannel;

        let mut rig = Rig::new();
        rig.take_control(HOST_AUTO);
        let cpu = "heat/cpu_power/intelcpu/0/0";
        let gpu = "heat/gpu_power/gpu-nvidia/0/0";
        let core = "heat/gpu_temperature/gpu-nvidia/0/1";
        let mut config = heat_config();
        config.channels[0][0] = Some(cpu.into());
        assert!(config.valid(1500));
        config.channels[1] = [Some(gpu.into()), Some(core.into())];
        let legacy: HeatConfig = serde_json::from_value(json!(config)).unwrap();
        assert!(rig.host.configure_heat(Some(legacy)).is_err());
        config.gpu_physical_device_id = Some(" ".into());
        assert!(!config.valid(1500));
        config.gpu_physical_device_id = Some("PCI-A".into());
        config.settings.sources[1].temperature_curve.push(demand::TemperaturePoint {
            temperature_c: 50.0,
            duty: 65.0,
        });
        let channel = |id: &str, physical: Option<&str>, value, unit| HeatChannel {
            id: id.into(),
            physical_device_id: physical.map(str::to_owned),
            display_name: None,
            value: Some(value),
            unit,
            validity: "measured",
        };
        let mut sample = HeatSnapshot {
            seq: 1,
            at: Some(rig.now),
            channels: vec![
                channel(cpu, None, 40.0, "w"),
                channel(gpu, Some("PCI-A"), 120.0, "w"),
                channel(core, Some("PCI-A"), 55.0, "c"),
            ],
            ..HeatSnapshot::default()
        };
        rig.host.observe_heat(sample.clone());
        rig.host.configure_heat(Some(config.clone())).unwrap();
        rig.host.update_automatic(rig.now).unwrap();
        let output = rig.host.demand_output.unwrap();
        assert_eq!(output.pump_watts, [40.0, 120.0]);
        assert_eq!(output.temperature_floor[1], 65.0);
        assert_eq!(rig.host.effective_heat_sources(rig.now)[1].as_deref(), Some(core));

        sample.seq += 1;
        sample.channels[2].physical_device_id = Some("PCI-B".into());
        rig.host.observe_heat(sample.clone());
        assert!(rig.host.configure_heat(Some(config.clone())).is_err());
        rig.host.update_automatic(rig.now).unwrap();
        let output = rig.host.demand_output.unwrap();
        assert_eq!(output.pump_watts, [40.0, 120.0]);
        assert_eq!(output.temperature_floor[1], 0.0);
        assert_eq!(rig.host.effective_heat_sources(rig.now)[1], None);

        sample.seq += 1;
        sample.channels[1].physical_device_id = Some("PCI-B".into());
        sample.channels.push(channel("heat/gpu_power/gpu-nvidia/1/0", Some("PCI-A"), 200.0, "w"));
        rig.host.observe_heat(sample.clone());
        rig.host.update_automatic(rig.now).unwrap();
        assert_eq!(rig.host.demand_output.unwrap().pump_watts, [40.0, 0.0]);

        sample.seq += 1;
        sample.channels[1].physical_device_id = None;
        sample.channels[2].physical_device_id = Some("PCI-A".into());
        rig.host.observe_heat(sample);
        rig.host.update_automatic(rig.now).unwrap();
        let output = rig.host.demand_output.unwrap();
        assert_eq!(output.pump_watts, [40.0, 0.0]);
        assert_eq!(output.temperature_floor[1], 65.0);
        config.channels[1][0] = None;
        rig.host.configure_heat(Some(config)).unwrap();
    }

    #[test]
    fn confirmed_stop_discards_the_temporary_host_heat_configuration() {
        let mut rig = Rig::new();
        rig.take_control(HOST_AUTO);
        let candidate = heat_config();
        let token = rig.host.begin_experiment().unwrap();
        let epoch = rig.host.intent_epoch;
        rig.host.configure_calibration_heat(Some(candidate), &None, epoch, false, token).unwrap();

        rig.action(BoardAction::Stop);

        assert!(!rig.host.experiment_active(token));
        assert!(rig.host.heat_config.is_none());
        assert!(rig.host.releasing_heat.is_none());
        assert!(rig.host.grant.is_none());
        assert!(rig.status()["telemetry_seq"].as_u64().is_some());
    }

    #[test]
    fn calibration_abort_stops_renewal_but_keeps_grant_for_baseline_restore_and_release() {
        let mut rig = Rig::new();
        rig.take_control(HOST_AUTO);
        let token = rig.host.begin_experiment().unwrap();
        let grant = rig.host.grant.expect("host-auto grant");
        let sends_before_abort = rig.port.tx.lock().unwrap().len();

        rig.host.abort_calibration_outputs(token).unwrap();
        for _ in 0..10 {
            rig.tick(100);
            rig.telemetry(HOST_AUTO, RUNNING, grant.id, 1);
        }

        assert_eq!(rig.host.grant.map(|current| current.id), Some(grant.id));
        assert!(rig.host.experiment_active(token));
        assert!(rig.host.demand_output.is_none());
        assert!(rig.port.tx.lock().unwrap()[sends_before_abort..]
            .iter()
            .all(|(request, _, _)| !matches!(request, HostRequest::SetTargets { .. })));

        rig.action(BoardAction::ReleaseControl);
        assert!(matches!(rig.last().0, HostRequest::ReleaseControl { grant_id } if grant_id == grant.id));
    }

    #[test]
    fn successful_permission_allows_its_original_intent_until_a_state_transition() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.identify_older_firmware();
        rig.action(BoardAction::SetWritePermission { enabled: false });
        rig.ack(rig.last().2, 0, 0, 1);
        let context = rig.request_context();
        let receipt = rig.action(BoardAction::SetWritePermission { enabled: true });
        assert_eq!(rig.host.intent_epoch, context.intent_epoch);
        rig.ack(receipt.seq, 0, 0, 1);
        assert_eq!(rig.host.intent_epoch, context.intent_epoch);
        assert_eq!(
            rig.host.check_request_context(
                &context,
                &BoardAction::AcquireControl { mode: HOST_MANUAL }
            ),
            Ok(())
        );
        rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
        rig.ack(rig.last().2, 0, 7, 1);
        rig.telemetry(HOST_MANUAL, RUNNING, 7, 1);
        assert!(rig.host.intent_epoch > context.intent_epoch);
        let manual_context = rig.request_context();
        rig.action(BoardAction::SetTargets {
            duty: [20, 30, 40],
            switches: 7,
        });
        rig.ack(rig.last().2, 0, 7, 1);
        assert_eq!(rig.host.intent_epoch, manual_context.intent_epoch);
    }

    #[test]
    fn experiment_cleanup_can_cross_only_protection_flag_changes() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.identify_older_firmware();
        rig.host.begin_experiment().unwrap();
        let epoch = rig.host.intent_epoch;
        let cleanup_from = |rig: &Rig| {
            rig.host.calibration_projection(Some(Device::V2(rig.hello)), rig.now, 0)["cleanup_from_epoch"].as_u64()
        };
        rig.queue_telemetry(0, RUNNING, 0, 1);
        rig.port.rx.lock().unwrap().last_mut().unwrap().frame.payload[6] |= 1 << 4;
        rig.tick(0);
        assert_ne!(rig.host.intent_epoch, epoch);
        assert_eq!(cleanup_from(&rig), Some(epoch));
        rig.host.abort_experiment();
        let cleanup_epoch = rig.host.intent_epoch;
        rig.telemetry(0, RUNNING, 0, 1);
        assert_eq!(cleanup_from(&rig), Some(cleanup_epoch));
        rig.telemetry(0, STOPPED, 0, 1);
        rig.telemetry(0, RUNNING, 0, 1);
        assert_eq!(cleanup_from(&rig), None);
    }

    #[test]
    fn intent_epoch_records_state_transitions_even_when_the_state_later_returns() {
        for transition in ["mode", "output", "flags", "revision", "grant"] {
            let mut rig = Rig::new();
            rig.open_and_allow_write();
            rig.identify_older_firmware();
            let context = rig.request_context();
            rig.queue_telemetry(0, RUNNING, 0, 1);
            {
                let mut frames = rig.port.rx.lock().unwrap();
                let payload = &mut frames.last_mut().unwrap().frame.payload;
                match transition {
                    "mode" => payload[4] = 1,
                    "output" => payload[5] = STOPPED,
                    "flags" => payload[6] |= 1 << 3,
                    "revision" => payload[12..16].copy_from_slice(&2_u32.to_le_bytes()),
                    "grant" => payload[8..12].copy_from_slice(&9_u32.to_le_bytes()),
                    _ => unreachable!(),
                }
            }
            rig.tick(0);
            rig.telemetry(0, RUNNING, 0, 1);
            assert!(rig.host.intent_epoch > context.intent_epoch, "{transition}");
            assert_eq!(
                rig.host.check_request_context(
                    &context,
                    &BoardAction::SetWritePermission { enabled: true }
                ),
                Err("stale_intent".into()),
                "{transition}"
            );
        }
    }

    #[test]
    fn permission_ack_from_an_old_session_cannot_authorize_a_matching_sequence() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        let old_permission = rig.last();
        rig.reconnect();
        let receipt = rig.action(BoardAction::SetWritePermission { enabled: true });
        assert_eq!(receipt.seq, old_permission.2);
        assert_ne!(rig.host.id, old_permission.1);
        let mut bytes = receipt.seq.to_le_bytes().to_vec();
        bytes.push(0);
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(1_u32.to_le_bytes());
        rig.rx(4, bytes);
        rig.port
            .rx
            .lock()
            .unwrap()
            .last_mut()
            .unwrap()
            .frame
            .header
            .session_id = old_permission.1;
        rig.tick(0);
        assert!(!rig.host.write_enabled);
        assert_eq!(rig.status()["pending_request"], json!(receipt));
        rig.ack(receipt.seq, 0, 0, 1);
        assert!(rig.host.write_enabled);
    }

    #[test]
    fn permission_revocation_cancels_authorization_and_ignores_its_late_ack() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        let permission = rig.action(BoardAction::SetWritePermission { enabled: true });
        let revoke = rig.action(BoardAction::SetWritePermission { enabled: false });
        assert!(!rig.host.write_enabled);
        assert_eq!(
            rig.status()["request_results"].as_array().unwrap().last(),
            Some(&json!({
                "receipt": permission, "state": "cancelled", "error": "board_request_superseded"
            }))
        );
        rig.ack(permission.seq, 0, 0, 1);
        assert!(!rig.host.write_enabled);
        assert_eq!(rig.status()["pending_request"], json!(revoke));
        rig.ack(revoke.seq, 0, 0, 1);
        assert!(!rig.host.write_enabled);
        assert_eq!(
            rig.host
                .submit(BoardAction::AcquireControl { mode: HOST_MANUAL }, rig.now),
            Err("write_not_authorized".into())
        );
    }

    #[test]
    fn stop_preempts_control_acquisition_and_late_grant_cannot_resume_outputs() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.identify_older_firmware();
        let acquire = rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
        let stop = rig.action(BoardAction::Stop);
        rig.ack(acquire.seq, 0, 9, 1);
        assert!(rig.host.grant.is_none());
        assert_eq!(rig.status()["pending_request"], json!(stop));
        assert_eq!(rig.last().0, HostRequest::Stop);
        rig.ack(stop.seq, 0, 0, 1);
        rig.telemetry(0, STOPPED, 0, 1);
        assert!(rig.host.grant.is_none());
        assert!(rig.host.manual.is_none());
        assert!(rig.host.resume.is_none());
        assert!(rig
            .port
            .tx
            .lock()
            .unwrap()
            .iter()
            .all(|(request, _, _)| !matches!(request, HostRequest::SetTargets { .. })));
    }

    #[test]
    fn reconnect_cancels_mode_recovery_when_configuration_readback_changes() {
        for mode in [HOST_MANUAL, HOST_AUTO] {
            let mut rig = Rig::new();
            rig.take_control(mode);
            rig.host.link_lost();
            rig.hello.nonce += 1;
            rig.tick(2000);
            rig.ack(1, 0, 0, 2);
            assert_eq!(rig.last().0, HostRequest::GetConfig);
            rig.config_reply(rig.last().2, 2, 1600);
            let before = rig.port.tx.lock().unwrap().len();
            rig.telemetry(0, RUNNING, 0, 1);
            assert!(rig.host.resume.is_none());
            assert!(!rig.host.write_enabled);
            assert!(rig.host.manual.is_none());
            assert!(rig.port.tx.lock().unwrap()[before..]
                .iter()
                .all(|(request, _, _)| !matches!(
                    request,
                    HostRequest::SetWritePermission { enabled: true }
                        | HostRequest::AcquireControl { .. }
                        | HostRequest::SetTargets { .. }
                )));
        }
    }

    #[test]
    fn reconnect_auto_recomputes_from_new_applied_outputs_instead_of_old_targets() {
        let mut rig = Rig::new();
        rig.take_control(HOST_AUTO);
        flow(&mut rig, 20, 1, 1500, 1, 80);
        rig.port
            .rx
            .lock()
            .unwrap()
            .last_mut()
            .unwrap()
            .frame
            .payload[6] = 1;
        rig.tick(0);
        rig.tick(500);
        assert!(matches!(
            rig.last().0,
            HostRequest::SetTargets {
                duty: [80, 80, 35],
                ..
            }
        ));
        rig.ack(rig.last().2, 0, 7, 1);
        rig.reconnect();
        rig.identify_older_firmware();
        assert_eq!(
            rig.last().0,
            HostRequest::SetWritePermission { enabled: true }
        );
        rig.ack(rig.last().2, 0, 0, 1);
        rig.ack(rig.last().2, 0, 11, 1);
        flow(&mut rig, 4000, 1, 1500, 1, 40);
        {
            let mut frames = rig.port.rx.lock().unwrap();
            let payload = &mut frames.last_mut().unwrap().frame.payload;
            payload[6] = 1;
            payload[8..12].copy_from_slice(&11_u32.to_le_bytes());
        }
        rig.tick(0);
        assert_eq!(
            rig.last().0,
            HostRequest::SetTargets {
                grant_id: 11,
                config_revision: 1,
                seen_telemetry_seq: rig.board_seq,
                duty: [40, 40, 35],
                switches: 7,
            }
        );
    }

    #[test]
    fn reconnect_restores_confirmed_manual_targets_under_a_fresh_grant() {
        let mut rig = Rig::new();
        rig.take_control(HOST_MANUAL);
        let old_id = rig.host.id;
        rig.action(BoardAction::SetTargets {
            duty: [90; 3],
            switches: 7,
        });
        rig.tick(300);
        rig.tick(250);
        for _ in 0..9 {
            rig.tick(400);
        }
        assert!(matches!(rig.last().0, HostRequest::ReopenSession { .. }));
        rig.reconnect();
        assert_ne!(old_id, rig.host.id);
        rig.telemetry(0, RUNNING, 0, 1);
        assert_eq!(
            rig.last().0,
            HostRequest::SetWritePermission { enabled: true }
        );
        rig.ack(rig.last().2, 0, 0, 1);
        assert_eq!(
            rig.last().0,
            HostRequest::AcquireControl { mode: HOST_MANUAL }
        );
        rig.ack(rig.last().2, 0, 9, 1);
        assert!(!matches!(rig.last().0, HostRequest::SetTargets { .. }));
        rig.telemetry(HOST_MANUAL, RUNNING, 9, 1);
        assert_eq!(
            rig.last().0,
            HostRequest::SetTargets {
                grant_id: 9,
                config_revision: 1,
                seen_telemetry_seq: 0,
                duty: [50, 70, 65],
                switches: 5,
            }
        );
    }

    #[test]
    fn reconnect_keeps_read_only_and_onboard_modes_without_acquiring_control() {
        for writable in [false, true] {
            let mut rig = Rig::new();
            rig.open_and_allow_write();
            rig.identify_older_firmware();
            if !writable {
                rig.action(BoardAction::SetWritePermission { enabled: false });
                rig.ack(rig.last().2, 0, 0, 1);
            }
            rig.reconnect();
            rig.telemetry(0, RUNNING, 0, 1);
            if writable {
                assert_eq!(
                    rig.last().0,
                    HostRequest::SetWritePermission { enabled: true }
                );
                rig.ack(rig.last().2, 0, 0, 1);
            }
            assert_eq!(rig.host.write_enabled, writable);
            assert!(rig.host.grant.is_none());
            assert_eq!(rig.last().0, HostRequest::GetTemperatureCalibration);
        }
    }

    #[test]
    fn repeated_disconnect_during_permission_request_preserves_only_uncancelled_intent() {
        for cancel in [false, true] {
            let mut rig = Rig::new();
            rig.take_control(HOST_MANUAL);
            rig.reconnect();
            rig.telemetry(0, RUNNING, 0, 1);
            assert_eq!(
                rig.last().0,
                HostRequest::SetWritePermission { enabled: true }
            );
            rig.host.link_lost();
            if cancel {
                assert!(rig
                    .host
                    .submit(BoardAction::ReleaseControl, rig.now)
                    .is_err());
            }
            rig.reconnect();
            rig.telemetry(0, RUNNING, 0, 1);
            if cancel {
                assert_eq!(rig.last().0, HostRequest::GetTemperatureCalibration);
            } else {
                assert_eq!(
                    rig.last().0,
                    HostRequest::SetWritePermission { enabled: true }
                );
                rig.ack(rig.last().2, 0, 0, 1);
                assert_eq!(
                    rig.last().0,
                    HostRequest::AcquireControl { mode: HOST_MANUAL }
                );
            }
        }
    }

    #[test]
    fn reconnect_cannot_reacquire_after_the_board_revokes_the_new_grant() {
        let mut rig = Rig::new();
        rig.take_control(HOST_MANUAL);
        rig.reconnect();
        rig.telemetry(0, RUNNING, 0, 1);
        rig.ack(rig.last().2, 0, 0, 1);
        assert_eq!(
            rig.last().0,
            HostRequest::AcquireControl { mode: HOST_MANUAL }
        );
        rig.ack(rig.last().2, 0, 9, 1);
        rig.telemetry(0, RUNNING, 0, 1);
        assert!(rig.host.resume.is_none());
        assert!(rig.host.grant.is_none());
        assert_eq!(rig.host.error.as_deref(), Some("board_reclaimed_control"));
    }

    #[test]
    fn shutdown_keeps_only_confirmed_automatic_mode_and_stop_preempts_it() {
        for mode in [HOST_AUTO, HOST_MANUAL] {
            let mut rig = Rig::new();
            rig.take_control(mode);
            rig.host.power = Some(power_report(POWER_NORMAL, 0));
            rig.host.power_at = Some(rig.now);
            let ticket = rig.host.prepare_shutdown(rig.now).unwrap();
            assert_eq!(ticket.automatic, mode == HOST_AUTO);
            assert!(rig.host.grant.is_none() && rig.host.manual.is_none());
            rig.tick(0);
            assert!(
                matches!(rig.last().0, HostRequest::PowerControl {prepare:true, id, grant:7, ..} if id==ticket.id)
            );
            let seq = rig.last().2;
            let stop = rig.action(BoardAction::Stop);
            rig.ack(seq, 0, 0, 1);
            assert!(!rig.host.shutdown_confirmed());
            assert_eq!(rig.last().2, stop.seq);
            assert_eq!(rig.last().0, HostRequest::Stop);
        }
    }

    const POWER_NORMAL: u8 = 0;
    const PUMP_B: u8 = 1 << 1;
    const BOOT_USB: u8 = 3;
    const STOP_PC: u8 = 2;

    fn power_report(state: u8, shutdown_id: u64) -> PowerStatus {
        PowerStatus {
            vbus: 3,
            edge_ms: 1,
            state,
            shutdown_id,
            stage: CHECK_COMPLETE,
            passed: ALL_CHANNELS,
            stalled: 0,
            invalid: 0,
            boot_reason: BOOT_USB,
            stop_reason: STOP_PC,
            last_low_ms: 0,
            delta_ma: [0; 3],
        }
    }

    fn boot_ticket(automatic: bool) -> BootTicket {
        BootTicket {
            device: 33,
            profile: PROFILE_2,
            revision: 1,
            id: 42,
            automatic,
            heat: None,
        }
    }

    fn boot_rig(automatic: bool, board_ticket: u64) -> Rig {
        let mut rig = Rig::new();
        rig.tick(0);
        rig.ack(1, 0, 0, 1);
        rig.config_reply(rig.last().2, 1, 1500);
        rig.request_initial_tuning();
        rig.tuning_reply(rig.last().2, 1, false);
        rig.host.restore_on_open(boot_ticket(automatic), rig.now);
        rig.host.power = Some(power_report(POWER_RESUMED, board_ticket));
        rig.host.power_at = Some(rig.now);
        rig
    }

    #[test]
    fn cold_boot_does_not_replay_manual_or_mismatched_tickets() {
        for (automatic, id, result) in [(false, 42, "onboard"), (true, 55, "blocked")] {
            let mut rig = boot_rig(automatic, id);
            let last = rig.last().2;
            rig.tick(1);
            assert_eq!(rig.host.boot_result, Some(result));
            assert_eq!(rig.last().2, last);
            assert!(!rig.host.write_enabled);
        }
        let mut rig = boot_rig(true, 42);
        let report = rig.host.power.as_mut().unwrap();
        report.passed = ALL_CHANNELS & !PUMP_B;
        report.stalled = PUMP_B;
        rig.tick(1);
        assert_eq!(rig.host.boot_result, Some("blocked"));
        assert!(!rig.host.write_enabled);
    }

    #[test]
    fn startup_failure_is_visible_before_device_handshake() {
        let mut session = BoardSession::default();
        for failure in ["port_missing", "port_ambiguous", "port_open", "port_lookup_timeout", "port_open_timeout", "handshake_timeout"] {
            session.startup_notice(failure);
            assert_eq!(session.status(None, Instant::now())["boot_result"], failure);
            assert!(session.pending.is_none());
        }
    }

    #[test]
    fn confirmed_stop_adopts_pending_boot_permission_and_preempts_restore() {
        let mut rig = boot_rig(true, 42);
        rig.tick(1);
        let (_, _, permission) = rig.last();
        let receipt = rig.action(BoardAction::SetWritePermission { enabled: true });
        assert_eq!(receipt.seq, permission);
        rig.ack(permission, 0, 0, 1);
        assert!(rig.host.write_enabled);
        assert_eq!(rig.host.boot_result, Some("cancelled"));
        assert_eq!(rig.status()["request_results"][0]["state"], "succeeded");
        rig.action(BoardAction::Stop);
        assert_eq!(rig.last().0, HostRequest::Stop);
        assert!(!rig.port.tx.lock().unwrap().iter().any(|(request, _, _)|
            matches!(request, HostRequest::AcquireControl { .. })));
    }

    #[test]
    fn stop_permission_can_cross_a_boot_ack_not_yet_seen_by_the_ui() {
        use std::process::{Command, Stdio};
        let mut rig = boot_rig(true, 42);
        rig.tick(1);
        let before = rig.status();
        rig.ack(rig.last().2, 0, 0, 1);
        assert_eq!(rig.last().0, HostRequest::AcquireControl { mode: HOST_AUTO });
        let acquire = rig.last().2;
        let receipt = rig.action(BoardAction::SetWritePermission { enabled: true });
        rig.ack(acquire, 0, 7, 1);
        rig.ack(receipt.seq, 0, 0, 1);
        let after = rig.status();
        assert_ne!(before["intent_epoch"], after["intent_epoch"]);
        // Replay the two real snapshots through the same client as the confirmation dialog.
        let mut client = Command::new("node")
            .arg("../../tools/ui-preview/replay-stop.mjs")
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn().unwrap();
        serde_json::to_writer(client.stdin.take().unwrap(), &json!([before, receipt, after])).unwrap();
        let result = client.wait_with_output().unwrap();
        assert!(result.status.success());
        let sent: Value = serde_json::from_slice(&result.stdout).unwrap();
        let action: BoardAction = serde_json::from_value(sent["request"].clone()).unwrap();
        let context = serde_json::from_value(sent["context"].clone()).unwrap();
        rig.host.check_request_context(&context, &action).unwrap();
        rig.action(action);
        assert_eq!(rig.last().0, HostRequest::Stop);
        assert!(rig.host.grant.is_none());
    }

    #[test]
    fn operator_permission_preserves_warm_restart_cancel_but_not_auto_takeover() {
        for automatic in [false, true] {
            let mut rig = boot_rig(automatic, 42);
            rig.host.power = Some(power_report(POWER_PREPARED, 42));
            rig.tick(1);
            let permission = rig.last().2;
            let receipt = rig.action(BoardAction::SetWritePermission { enabled: true });
            assert_eq!(permission, receipt.seq);
            rig.ack(permission, 0, 0, 1);
            assert!(matches!(rig.last().0, HostRequest::PowerControl {
                prepare: false, id: 42, revision: 1, ..
            }));
            rig.ack(rig.last().2, 0, 0, 1);
            assert!(rig.host.write_enabled);
            assert!(rig.host.boot.is_none());
            assert!(rig.host.grant.is_none());
            assert!(!rig.port.tx.lock().unwrap().iter().any(|(request, _, _)|
                matches!(request, HostRequest::AcquireControl { .. })));
        }
    }

    #[test]
    fn manual_edit_survives_heat_only_changes_but_not_authority_changes() {
        let mut rig = Rig::new();
        rig.take_control(HOST_MANUAL);
        let context = rig.request_context();
        let action = BoardAction::SetTargets { duty: [70, 70, 65], switches: 5 };
        rig.host.configure_heat(Some(heat_config())).unwrap();
        rig.host.check_request_context(&context, &action).unwrap();
        rig.host.configure_heat(None).unwrap();
        rig.host.check_request_context(&context, &action).unwrap();
        rig.action(BoardAction::SetWritePermission { enabled: false });
        assert!(rig.host.check_request_context(&context, &action).is_err());
    }

    #[test]
    fn boot_first_target_can_be_superseded_by_explicit_manual_control() {
        let mut rig = boot_rig(true, 42);
        rig.tick(1);
        rig.ack(rig.last().2, 0, 0, 1);
        rig.ack(rig.last().2, 0, 19, 1);
        rig.telemetry(HOST_AUTO, RUNNING, 19, 1);
        let target = rig.last().2;
        assert!(matches!(rig.last().0, HostRequest::SetTargets { .. }));
        let manual = rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
        assert_eq!(rig.last().0, HostRequest::AcquireControl { mode: HOST_MANUAL });
        rig.ack(target, 0, 19, 1);
        rig.ack(manual.seq, 0, 20, 1);
        assert!(rig.host.write_enabled && rig.host.boot.is_none());
        assert_eq!(rig.host.grant.unwrap().mode, HOST_MANUAL);
        assert!(rig.host.requested.is_none());
    }

    #[test]
    fn manual_takeover_before_power_poll_waits_for_matching_warm_cancel() {
        for state in [POWER_RESUMED, POWER_PREPARED] {
            let mut rig = boot_rig(true, 42);
            rig.host.power = None;
            let permission = rig.action(BoardAction::SetWritePermission { enabled: true });
            rig.ack(permission.seq, 0, 0, 1);
            let manual = rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
            rig.poll_power(state, 42);
            if state == POWER_PREPARED {
                assert!(matches!(rig.last().0, HostRequest::PowerControl { prepare: false, id: 42, .. }));
                rig.ack(rig.last().2, 0, 0, 1);
            }
            assert_eq!(rig.last().0, HostRequest::AcquireControl { mode: HOST_MANUAL });
            rig.ack(rig.last().2, 0, 20, 1);
            assert_eq!(rig.status()["request_results"][1]["receipt"], json!(manual));
            assert_eq!(rig.status()["request_results"][1]["state"], "succeeded");
            assert!(rig.host.write_enabled && rig.host.boot.is_none());
        }
    }

    #[test]
    fn manual_request_during_warm_cancel_keeps_both_receipts_distinct() {
        let mut rig = boot_rig(true, 42);
        rig.host.power = Some(power_report(POWER_PREPARED, 42));
        rig.tick(1);
        let permission = rig.action(BoardAction::SetWritePermission { enabled: true });
        rig.ack(permission.seq, 0, 0, 1);
        let cancel = rig.last().2;
        let manual = rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
        assert_eq!(rig.last().2, cancel);
        assert_eq!(rig.status()["pending_request"], json!(manual));
        rig.ack(cancel, 0, 0, 1);
        assert_eq!(rig.last().0, HostRequest::AcquireControl { mode: HOST_MANUAL });
        assert_eq!(rig.status()["request_results"].as_array().unwrap().len(), 1);
        rig.ack(rig.last().2, 0, 21, 1);
        assert_eq!(rig.status()["request_results"][1]["receipt"], json!(manual));
    }

    #[test]
    fn stop_and_revoke_cancel_manual_takeover_while_waiting_for_power() {
        for action in [BoardAction::Stop, BoardAction::SetWritePermission { enabled: false }] {
            let mut rig = boot_rig(true, 42);
            rig.host.power = None;
            let permission = rig.action(BoardAction::SetWritePermission { enabled: true });
            rig.ack(permission.seq, 0, 0, 1);
            let manual = rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
            assert_eq!(rig.last().0, HostRequest::GetPower);
            let override_request = rig.action(action);
            rig.ack(override_request.seq, 0, 0, 1);
            assert_eq!(rig.status()["request_results"][1]["receipt"], json!(manual));
            assert_eq!(rig.status()["request_results"][1]["state"], "cancelled");
            rig.tick(200);
            assert!(!rig.port.tx.lock().unwrap().iter().any(|(r, _, _)|
                matches!(r, HostRequest::AcquireControl { .. } | HostRequest::SetTargets { .. })));
        }
    }

    #[test]
    fn operator_permission_before_the_first_power_poll_preserves_a_matching_cancel() {
        let mut rig = boot_rig(true, 42);
        rig.host.power = None;
        let permission = rig.action(BoardAction::SetWritePermission { enabled: true });
        rig.ack(permission.seq, 0, 0, 1);
        rig.host.power = Some(power_report(POWER_PREPARED, 42));
        rig.tick(1);
        assert!(matches!(rig.last().0, HostRequest::PowerControl { prepare: false, id: 42, .. }));
        rig.ack(rig.last().2, 0, 0, 1);
        assert!(rig.host.write_enabled && rig.host.boot.is_none() && rig.host.grant.is_none());
    }

    #[test]
    fn boot_registration_preserves_operator_permission_in_every_ack_order() {
        for when in ["before_permission", "before_ack", "after_ack"] {
            let mut rig = Rig::new();
            rig.tick(0);
            rig.ack(1, 0, 0, 1);
            if when == "before_permission" {
                rig.host.restore_on_open(boot_ticket(true), rig.now);
            }
            let permission = rig.action(BoardAction::SetWritePermission { enabled: true });
            if when == "before_ack" {
                rig.host.restore_on_open(boot_ticket(true), rig.now);
            }
            rig.ack(permission.seq, 0, 0, 1);
            if when == "after_ack" {
                rig.host.restore_on_open(boot_ticket(true), rig.now);
            }
            assert_eq!(rig.status()["request_results"][0]["receipt"], json!(permission));
            assert_eq!(rig.status()["request_results"][0]["state"], "succeeded");
            rig.config_reply(rig.last().2, 1, 1500);
            rig.request_initial_tuning();
            rig.tuning_reply(rig.last().2, 1, false);
            rig.poll_power(POWER_PREPARED, 42);
            assert_eq!(
                rig.last().0,
                HostRequest::PowerControl {
                    prepare: false, id: 42, revision: 1, mode: 0, grant: 0,
                },
                "{when}"
            );
            rig.ack(rig.last().2, 0, 0, 1);
            assert_eq!(rig.host.boot_result, Some("cancelled"), "{when}");
            assert!(rig.host.write_enabled && rig.host.boot.is_none() && rig.host.grant.is_none());
            let sent = rig.port.tx.lock().unwrap();
            assert_eq!(sent.iter().filter(|(request, _, _)| matches!(
                request, HostRequest::SetWritePermission { .. }
            )).count(), 1, "{when}");
            assert!(!sent.iter().any(|(request, _, _)| matches!(
                request, HostRequest::AcquireControl { .. } | HostRequest::SetTargets { .. }
            )), "{when}");
        }
    }

    #[test]
    fn late_boot_registration_cannot_revive_revoked_or_stopped_control() {
        for stop in [false, true] {
            for before_ack in [true, false] {
                let mut rig = Rig::new();
                rig.tick(0);
                rig.ack(1, 0, 0, 1);
                let permission = rig.action(BoardAction::SetWritePermission { enabled: true });
                rig.ack(permission.seq, 0, 0, 1);
                let cancel = rig.action(if stop {
                    BoardAction::Stop
                } else {
                    BoardAction::SetWritePermission { enabled: false }
                });
                if before_ack {
                    rig.host.restore_on_open(boot_ticket(true), rig.now);
                }
                rig.ack(cancel.seq, 0, 0, 1);
                if !before_ack {
                    rig.host.restore_on_open(boot_ticket(true), rig.now);
                }
                rig.config_reply(rig.last().2, 1, 1500);
                rig.request_initial_tuning();
                rig.tuning_reply(rig.last().2, 1, false);
                rig.poll_power(POWER_PREPARED, 42);
                assert_eq!(rig.last().0, HostRequest::GetPower);
                assert!(rig.host.boot.is_none() && rig.host.grant.is_none());
                assert_eq!(rig.host.write_enabled, stop);
            }
        }
    }

    #[test]
    fn late_boot_registration_cannot_follow_a_replaced_protocol_session() {
        let mut rig = Rig::new();
        rig.tick(0);
        rig.ack(1, 0, 0, 1);
        let permission = rig.action(BoardAction::SetWritePermission { enabled: true });
        rig.reconnect();
        rig.ack(permission.seq, 0, 0, 1);
        rig.host.restore_on_open(boot_ticket(true), rig.now);
        rig.request_initial_tuning();
        rig.tuning_reply(rig.last().2, 1, false);
        rig.poll_power(POWER_RESUMED, 42);
        assert_eq!(rig.last().0, HostRequest::GetPower);
        assert!(!rig.host.write_enabled && rig.host.boot.is_none() && rig.host.grant.is_none());
    }

    #[test]
    fn warm_permission_ack_remains_distinct_from_cancel_and_stop_preempts_cancel() {
        let mut rig = boot_rig(true, 42);
        rig.host.power = Some(power_report(POWER_PREPARED, 42));
        rig.tick(1);
        let permission = rig.last().2;
        rig.ack(permission, 0, 0, 1);
        let cancel = rig.last().2;
        let receipt = rig.action(BoardAction::SetWritePermission { enabled: true });
        assert_eq!(receipt.seq, permission);
        assert_eq!(rig.status()["request_results"][0]["state"], "succeeded");
        assert_eq!(rig.last().2, cancel);
        let stop = rig.action(BoardAction::Stop);
        rig.ack(cancel, 0, 0, 1);
        assert_eq!(rig.last().2, stop.seq);
        assert_eq!(rig.last().0, HostRequest::Stop);
    }

    #[test]
    fn warm_cancel_can_finish_before_a_delayed_heat_source_becomes_ready() {
        let mut rig = boot_rig(true, 42);
        rig.host.power = Some(power_report(POWER_PREPARED, 42));
        let mut heat = heat_config();
        heat.channels[0][0] = Some("heat/cpu_power/intelcpu/0/0".into());
        rig.host.boot.as_mut().unwrap().ticket.heat = Some(heat);
        rig.tick(1);
        rig.ack(rig.last().2, 0, 0, 1);
        assert!(matches!(rig.last().0, HostRequest::PowerControl { prepare: false, .. }));
        rig.ack(rig.last().2, 0, 0, 1);
        assert_eq!(rig.last().0, HostRequest::SetWritePermission { enabled: false });
        rig.ack(rig.last().2, 0, 0, 1);
        assert_eq!(rig.host.boot_result, Some("heat_wait"));
        assert!(!rig.host.write_enabled);
        assert!(rig.host.boot.is_some());
    }

    #[test]
    fn heat_loss_preempts_boot_permission_grant_and_first_target_retries() {
        use crate::source_state::HeatChannel;
        for phase in ["permission", "grant", "target"] {
            let mut rig = boot_rig(true, 42);
            let cpu = "heat/cpu_power/intelcpu/0/0";
            let mut heat = heat_config();
            heat.channels[0][0] = Some(cpu.into());
            rig.host.boot.as_mut().unwrap().ticket.heat = Some(heat);
            rig.host.observe_heat(HeatSnapshot {
                seq: 1,
                at: Some(rig.now),
                channels: vec![HeatChannel {
                    id: cpu.into(), physical_device_id: None, display_name: None,
                    value: Some(20.0), unit: "w", validity: "measured",
                }],
                ..Default::default()
            });
            rig.tick(1);
            if phase != "permission" {
                rig.ack(rig.last().2, 0, 0, 1);
                assert_eq!(rig.last().0, HostRequest::AcquireControl { mode: HOST_AUTO });
            }
            if phase == "target" {
                rig.ack(rig.last().2, 0, 19, 1);
                rig.telemetry(HOST_AUTO, RUNNING, 19, 1);
                assert!(matches!(rig.last().0, HostRequest::SetTargets { .. }));
            }
            let seq = rig.last().2;
            rig.host.observe_heat(HeatSnapshot::default());
            rig.tick(200);
            assert_eq!(rig.last().0, HostRequest::SetWritePermission { enabled: false });
            rig.ack(seq, 0, 19, 1);
            assert!(rig.host.grant.is_none());
            assert_eq!(rig.host.boot_result, Some("blocked"));
            assert_eq!(rig.port.tx.lock().unwrap().iter().filter(|tx| tx.2 == seq).count(), 1);
        }
    }

    #[test]
    fn warm_restart_cancels_preparation_before_rejecting_a_degraded_takeover() {
        let mut rig = boot_rig(true, 42);
        let mut report = power_report(POWER_PREPARED, 42);
        report.passed = ALL_CHANNELS & !PUMP_B;
        report.stalled = PUMP_B;
        rig.host.power = Some(report);
        rig.tick(1);
        rig.ack(rig.last().2, 0, 0, 1);
        assert!(matches!(rig.last().0, HostRequest::PowerControl { prepare: false, id: 42, .. }));
        rig.ack(rig.last().2, 0, 0, 1);
        assert_eq!(rig.last().0, HostRequest::SetWritePermission { enabled: false });
        assert_eq!(rig.host.boot_result, Some("blocked"));
        assert!(rig.host.grant.is_none());
    }

    #[test]
    fn shutdown_uses_newer_acquire_ack_until_telemetry_catches_up() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.identify_older_firmware();
        rig.host.power = Some(power_report(POWER_NORMAL, 0));
        rig.host.power_at = Some(rig.now);
        rig.action(BoardAction::AcquireControl { mode: HOST_AUTO });
        rig.ack(rig.last().2, 0, 7, 1);
        let ticket = rig.host.prepare_shutdown(rig.now).unwrap();
        assert!(ticket.automatic);
        rig.tick(0);
        assert!(matches!(rig.last().0, HostRequest::PowerControl {
            prepare: true, grant: 7, mode: HOST_AUTO, .. }));
    }

    #[test]
    fn shutdown_retry_during_manual_transition_keeps_onboard_intent() {
        let mut rig = Rig::new();
        rig.take_control(HOST_AUTO);
        rig.host.power = Some(power_report(POWER_NORMAL, 0));
        rig.host.power_at = Some(rig.now);
        let late = rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
        let ticket = rig.host.prepare_shutdown(rig.now).unwrap();
        assert!(!ticket.automatic);
        rig.tick(0);
        let refused = rig.last().2;
        rig.ack(late.seq, 0, 8, 1);
        rig.ack(refused, 4, 8, 1);
        rig.telemetry(HOST_MANUAL, RUNNING, 8, 1);
        assert!(matches!(rig.last().0, HostRequest::PowerControl {
            prepare: true, mode: HOST_MANUAL, grant: 8, id, .. } if id == ticket.id));
        rig.ack(rig.last().2, 0, 0, 1);
        assert!(rig.host.shutdown_confirmed());
    }

    #[test]
    fn shutdown_retry_does_not_carry_confirmed_auto_into_a_later_manual_mode() {
        let mut rig = Rig::new();
        rig.take_control(HOST_AUTO);
        rig.host.power = Some(power_report(POWER_NORMAL, 0));
        rig.host.power_at = Some(rig.now);
        let ticket = rig.host.prepare_shutdown(rig.now).unwrap();
        assert!(ticket.automatic);
        rig.tick(0);
        let refused = rig.last().2;
        rig.ack(refused, 4, 8, 1);
        rig.telemetry(HOST_MANUAL, RUNNING, 8, 1);
        assert_eq!(rig.last().2, refused);
        assert!(!rig.host.shutdown_confirmed());
    }

    #[test]
    fn shutdown_resamples_once_after_a_refused_mode_and_stop_cancels_retry() {
        for stop in [false, true] {
            let mut rig = Rig::new();
            rig.open_and_allow_write();
            rig.identify_older_firmware();
            rig.host.power = Some(power_report(POWER_NORMAL, 0));
            rig.host.power_at = Some(rig.now);
            let ticket = rig.host.prepare_shutdown(rig.now).unwrap();
            rig.tick(0);
            let seq = rig.last().2;
            rig.ack(seq, 4, 7, 1);
            assert_eq!(rig.last().2, seq);
            if stop { rig.action(BoardAction::Stop); }
            rig.telemetry(HOST_MANUAL, RUNNING, 7, 1);
            if stop {
                assert_eq!(rig.last().0, HostRequest::Stop);
            } else {
                assert!(matches!(rig.last().0, HostRequest::PowerControl {
                    prepare: true, mode: HOST_MANUAL, grant: 7, id, .. } if id == ticket.id));
                let retry = rig.last().2;
                rig.ack(retry, 4, 0, 1);
                rig.telemetry(0, RUNNING, 0, 1);
                assert_eq!(rig.last().2, retry);
            }
        }
    }

    #[test]
    fn warm_restart_cancels_preparation_and_returns_monitoring_to_read_only() {
        let mut rig = boot_rig(false, 42);
        rig.host.power = Some(power_report(POWER_PREPARED, 42));
        rig.tick(1);
        assert_eq!(
            rig.last().0,
            HostRequest::SetWritePermission { enabled: true }
        );
        rig.ack(rig.last().2, 0, 0, 1);
        assert!(matches!(
            rig.last().0,
            HostRequest::PowerControl {
                prepare: false,
                id: 42,
                ..
            }
        ));
        rig.ack(rig.last().2, 0, 0, 1);
        assert_eq!(
            rig.last().0,
            HostRequest::SetWritePermission { enabled: false }
        );
        rig.ack(rig.last().2, 0, 0, 1);
        assert!(!rig.host.write_enabled);
        assert!(rig.host.grant.is_none());
        assert_eq!(rig.host.boot_result, Some("onboard"));
    }

    #[test]
    fn read_only_shutdown_requires_permission_ack_and_cancels_late_edits() {
        let mut rig = boot_rig(false, 42);
        rig.tick(1);
        let ticket = rig.host.prepare_shutdown(rig.now).unwrap();
        assert!(!ticket.automatic);
        rig.tick(1);
        assert_eq!(
            rig.last().0,
            HostRequest::SetWritePermission { enabled: true }
        );
        assert!(rig
            .host
            .submit(BoardAction::AcquireControl { mode: HOST_MANUAL }, rig.now)
            .is_err());
        rig.ack(rig.last().2, 0, 0, 1);
        assert!(
            matches!(rig.last().0,HostRequest::PowerControl {prepare:true,id,..} if id == ticket.id)
        );
        rig.ack(rig.last().2, 0, 0, 1);
        assert!(rig.host.shutdown_confirmed());
    }

    #[test]
    fn cold_boot_requires_new_grant_fresh_telemetry_and_matching_target_ack() {
        let mut rig = boot_rig(true, 42);
        rig.tick(1);
        assert_eq!(
            rig.last().0,
            HostRequest::SetWritePermission { enabled: true }
        );
        rig.ack(rig.last().2, 0, 0, 1);
        assert_eq!(
            rig.last().0,
            HostRequest::AcquireControl { mode: HOST_AUTO }
        );
        rig.ack(rig.last().2, 0, 19, 1);
        rig.telemetry(HOST_AUTO, RUNNING, 19, 1);
        assert!(
            matches!(rig.last().0,HostRequest::SetTargets {grant_id:19,seen_telemetry_seq,..}
                         if seen_telemetry_seq==rig.board_seq)
        );
        assert_eq!(rig.host.boot_result, Some("waiting"));
        rig.ack(rig.last().2, 0, 19, 1);
        assert_eq!(rig.host.boot_result, Some("host_auto"));
    }

    #[test]
    fn reconnect_auto_uses_the_new_telemetry_and_new_grant() {
        let mut rig = Rig::new();
        rig.take_control(HOST_AUTO);
        rig.tick(300);
        rig.tick(250);
        rig.reconnect();
        rig.identify_older_firmware();
        assert_eq!(
            rig.last().0,
            HostRequest::SetWritePermission { enabled: true }
        );
        rig.ack(rig.last().2, 0, 0, 1);
        assert_eq!(
            rig.last().0,
            HostRequest::AcquireControl { mode: HOST_AUTO }
        );
        rig.ack(rig.last().2, 0, 11, 1);
        rig.telemetry(HOST_AUTO, RUNNING, 11, 1);
        assert!(matches!(rig.last().0, HostRequest::SetTargets {
            grant_id: 11, seen_telemetry_seq, ..
        } if seen_telemetry_seq == rig.board_seq));
    }

    #[test]
    fn reconnect_cancelled_by_operator_protection_or_device_change_stays_cancelled() {
        for cause in [
            "stop",
            "release",
            "disable",
            "device",
            "profile",
            "revision",
            "local",
            "protection",
            "override",
            "service_timeout",
            "refusal",
        ] {
            let mut rig = Rig::new();
            rig.take_control(HOST_AUTO);
            match cause {
                "stop" => {
                    rig.action(BoardAction::Stop);
                }
                "release" => {
                    rig.action(BoardAction::ReleaseControl);
                }
                "disable" => {
                    rig.action(BoardAction::SetWritePermission { enabled: false });
                }
                "device" => rig.hello.device_id += 1,
                "profile" => rig.hello.control_profile = PROFILE_1,
                "service_timeout" => rig.tick(501),
                _ => {}
            }
            rig.reconnect();
            match cause {
                "revision" => rig.telemetry(0, RUNNING, 0, 2),
                "local" => rig.telemetry(1, RUNNING, 0, 1),
                "protection" => rig.telemetry(0, STOPPED, 0, 1),
                "override" => {
                    rig.queue_telemetry(0, RUNNING, 0, 1);
                    rig.port.rx.lock().unwrap()[0].frame.payload[6] |= 1 << 3;
                    rig.tick(0);
                }
                "refusal" => {
                    rig.identify_older_firmware();
                    assert_eq!(
                        rig.last().0,
                        HostRequest::SetWritePermission { enabled: true }
                    );
                    rig.ack(rig.last().2, 2, 0, 1);
                }
                _ => {}
            }
            assert!(rig.host.resume.is_none(), "{cause}");
            assert!(!rig.host.write_enabled, "{cause}");
            let before = rig.port.tx.lock().unwrap().len();
            rig.telemetry(0, RUNNING, 0, 1);
            assert!(
                rig.port.tx.lock().unwrap()[before..]
                    .iter()
                    .all(|(request, _, _)| !matches!(
                        request,
                        HostRequest::SetWritePermission { .. }
                            | HostRequest::AcquireControl { .. }
                            | HostRequest::SetTargets { .. }
                    )),
                "{cause}"
            );
        }
    }

    #[test]
    fn a_silent_session_reopens_with_a_fresh_hello_and_no_cached_authority() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.telemetry(0, RUNNING, 0, 1);
        rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
        rig.ack(rig.last().2, 0, 7, 1);
        rig.telemetry(HOST_MANUAL, RUNNING, 7, 1);
        rig.action(BoardAction::SetTargets {
            duty: [20, 30, 40],
            switches: 7,
        });
        rig.ack(rig.last().2, 0, 0, 1);
        assert!(rig.host.requested.is_some());
        let old_id = rig.host.id;
        let nonce = rig.hello.nonce;
        rig.now += Duration::from_millis(4001);
        // A newly arriving frame after the silence must not revive the expired session.
        rig.telemetry(HOST_MANUAL, RUNNING, 7, 1);
        let reopen = (
            HostRequest::ReopenSession { nonce },
            old_id,
            REOPEN_SESSION_SEQ,
        );
        assert_eq!(rig.last(), reopen);
        assert!(!rig.host.opened);
        assert!(!rig.host.write_enabled);
        assert!(rig.host.telemetry.is_none());
        assert!(rig.host.requested.is_none());
        assert!(rig.host.grant.is_none());
        assert_eq!(rig.status()["error"], "session_silent_reconnect");
        rig.ack(REOPEN_SESSION_SEQ, 0, 7, 1);
        assert_eq!(rig.status()["pending"], "reopen_session");
        rig.tick(200);
        assert_eq!(rig.last(), reopen);

        rig.hello.nonce += 1;
        rig.tick(0);
        let new_id = rig.host.id;
        assert_ne!(new_id, old_id);
        assert_eq!(
            rig.last(),
            (HostRequest::OpenSession { nonce: nonce + 1 }, new_id, 1)
        );
        rig.port.rx.lock().unwrap().push(BoardRx {
            frame: Frame {
                header: FrameHeader::v2(4, old_id, rig.board_seq + 1),
                payload: vec![1, 0, 0, 0, 0, 7, 0, 0, 0, 1, 0, 0, 0],
            },
            received_at: rig.now,
        });
        rig.tick(0);
        assert!(!rig.host.opened);
        rig.ack(1, 0, 0, 1);
        assert!(rig.host.opened);
        assert!(!rig.host.write_enabled);
        assert!(rig.host.grant.is_none());
        assert!(rig.host.requested.is_none());
    }

    #[test]
    fn the_last_normal_sequence_finishes_before_the_session_reopens() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        let last_seq = REOPEN_SESSION_SEQ - 1;
        rig.host.next_seq = last_seq;
        rig.action(BoardAction::Stop);
        assert_eq!(rig.last(), (HostRequest::Stop, rig.host.id, last_seq));
        rig.tick(200);
        assert_eq!(rig.last(), (HostRequest::Stop, rig.host.id, last_seq));
        rig.ack(last_seq, 0, 0, 1);
        assert_eq!(
            rig.last(),
            (
                HostRequest::ReopenSession {
                    nonce: rig.hello.nonce
                },
                rig.host.id,
                REOPEN_SESSION_SEQ
            )
        );
        assert_eq!(rig.status()["error"], "sequence_exhausted_reconnect");
        assert!(!rig.host.opened);
        assert!(!rig.host.write_enabled);
        rig.hello.nonce += 1;
        rig.tick(0);
        rig.ack(1, 0, 0, 1);
        assert!(rig.host.opened);
        assert!(!rig.host.write_enabled);
    }

    #[test]
    fn a_service_pause_stops_auto_even_with_fresh_buffered_frames() {
        for ack_target in [false, true] {
            let mut rig = Rig::new();
            rig.open_and_allow_write();
            rig.identify_older_firmware();
            rig.action(BoardAction::AcquireControl { mode: HOST_AUTO });
            rig.ack(rig.last().2, 0, 7, 1);
            rig.telemetry(HOST_AUTO, RUNNING, 7, 1);
            assert!(matches!(rig.last().0, HostRequest::SetTargets { .. }));
            if ack_target {
                rig.ack(rig.last().2, 0, 7, 1);
            }
            let sent = rig.port.tx.lock().unwrap().len();
            for _ in 0..40 {
                rig.now += Duration::from_millis(20);
                rig.queue_telemetry(HOST_AUTO, RUNNING, 7, 1);
            }
            rig.tick(0);
            rig.telemetry(HOST_AUTO, RUNNING, 7, 1);
            assert_eq!(rig.host.error.as_deref(), Some("auto_service_timeout"));
            assert!(rig.host.grant.is_none() && rig.host.requested.is_none());
            assert!(rig.port.tx.lock().unwrap()[sent..]
                .iter()
                .all(|(request, _, _)| !matches!(request, HostRequest::SetTargets { .. })));
            rig.action(BoardAction::AcquireControl { mode: HOST_AUTO });
            rig.ack(rig.last().2, 0, 8, 1);
            rig.telemetry(HOST_AUTO, RUNNING, 8, 1);
            assert!(matches!(
                rig.last().0,
                HostRequest::SetTargets { grant_id: 8, .. }
            ));
        }
    }

    #[test]
    fn a_delayed_acquire_ack_cannot_restart_auto_after_the_service_timeout() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.identify_older_firmware();
        let receipt = rig.action(BoardAction::AcquireControl { mode: HOST_AUTO });
        rig.now += AUTO_SERVICE_TIMEOUT + Duration::from_millis(1);
        rig.ack(receipt.seq, 0, 7, 1);
        rig.telemetry(HOST_AUTO, RUNNING, 7, 1);
        let status = rig.status();
        let result = status["request_results"]
            .as_array()
            .unwrap()
            .last()
            .unwrap();
        assert_eq!(result["receipt"], json!(receipt));
        assert_eq!(result["state"], "cancelled");
        assert_eq!(result["error"], "auto_service_timeout");
        assert!(rig.host.grant.is_none());
        assert!(!matches!(rig.last().0, HostRequest::SetTargets { .. }));
    }

    #[test]
    fn stale_telemetry_cancels_target_retries_and_reboot_loses_write_confirmation() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.telemetry(0, RUNNING, 0, 1);
        rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
        rig.ack(rig.last().2, 0, 7, 1);
        rig.telemetry(HOST_MANUAL, RUNNING, 7, 1);
        rig.action(BoardAction::SetTargets {
            duty: [20, 30, 40],
            switches: 7,
        });
        let sent = rig.port.tx.lock().unwrap().len();
        let old_session = rig.host.id;
        rig.tick(501);
        assert_eq!(rig.port.tx.lock().unwrap().len(), sent);
        assert!(rig.host.grant.is_none());
        assert!(rig.host.write_enabled);
        assert!(rig.host.opened, "STOP is still available on this session");
        rig.hello.nonce += 1;
        rig.tick(0);
        assert_ne!(rig.host.id, old_session);
        assert!(!rig.host.write_enabled);
        assert!(!rig.host.opened);
        assert_eq!(rig.last().2, 1);
    }

    #[test]
    fn manual_grant_holds_applied_outputs_while_operator_edits_first_target() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.identify_older_firmware();
        rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
        rig.ack(rig.last().2, 0, 7, 1);
        let mut renewed_at = rig.now;
        for _ in 0..25 {
            rig.now += Duration::from_millis(100);
            if rig.now.duration_since(renewed_at) >= Duration::from_secs(2) {
                rig.telemetry(0, RUNNING, 0, 1);
                break;
            }
            rig.queue_telemetry(HOST_MANUAL, RUNNING, 7, 1);
            {
                let mut frames = rig.port.rx.lock().unwrap();
                let payload = &mut frames.last_mut().unwrap().frame.payload;
                payload[16..20].copy_from_slice(&[40, 0, 20, 5]);
            }
            rig.tick(0);
            if let Some(pending) = &rig.host.pending {
                assert_eq!(rig.now.duration_since(renewed_at), TARGET_PERIOD);
                assert_eq!(
                    pending.request,
                    HostRequest::SetTargets {
                        grant_id: 7,
                        config_revision: 1,
                        seen_telemetry_seq: 0,
                        duty: [40, 0, 20],
                        switches: 5,
                    }
                );
                renewed_at = rig.now;
                rig.ack(pending.seq, 0, 7, 1);
            }
        }
        assert_eq!(rig.status()["error"], Value::Null);
        rig.action(BoardAction::SetTargets {
            duty: [45, 0, 20],
            switches: 5,
        });
        rig.ack(rig.last().2, 0, 7, 1);
        assert_eq!(rig.status()["requested_duty"], json!([45, 0, 20]));
    }

    #[test]
    fn switching_back_to_manual_never_replays_old_targets_or_latches_forced_cooling() {
        let mut rig = Rig::new();
        rig.take_control(HOST_MANUAL);
        rig.action(BoardAction::AcquireControl { mode: HOST_AUTO });
        rig.ack(rig.last().2, 0, 8, 1);
        rig.telemetry(HOST_AUTO, RUNNING, 8, 1);
        assert!(matches!(rig.last().0, HostRequest::SetTargets { grant_id: 8, .. }));
        rig.ack(rig.last().2, 0, 8, 1);
        rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
        rig.ack(rig.last().2, 0, 9, 1);
        rig.now += TARGET_PERIOD;
        rig.queue_telemetry(HOST_MANUAL, RUNNING, 9, 1);
        {
            let mut frames = rig.port.rx.lock().unwrap();
            let payload = &mut frames.last_mut().unwrap().frame.payload;
            payload[6] |= 1 << 3;
            payload[16..20].copy_from_slice(&[100, 100, 100, 7]);
        }
        rig.tick(0);
        assert!(rig.host.manual.is_none());
        assert!(!matches!(rig.last().0, HostRequest::SetTargets { .. }));
        rig.telemetry(HOST_MANUAL, RUNNING, 9, 1);
        assert!(matches!(
            rig.last().0,
            HostRequest::SetTargets { grant_id: 9, duty: [0, 0, 0], switches: 0, .. }
        ));
    }

    #[test]
    fn manual_targets_renew_only_for_the_current_grant_and_receive_fresh_sequences() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.telemetry(0, RUNNING, 0, 1);
        rig.action(BoardAction::AcquireControl { mode: HOST_MANUAL });
        rig.ack(rig.last().2, 0, 7, 1);
        rig.telemetry(HOST_MANUAL, RUNNING, 7, 1);
        rig.action(BoardAction::SetTargets {
            duty: [20, 30, 40],
            switches: 7,
        });
        let first = rig.last();
        rig.ack(first.2, 0, 0, 1);
        rig.tick(499);
        assert_eq!(rig.last(), first);
        rig.tick(1);
        let renewed = rig.last();
        assert_eq!(renewed.0, first.0);
        assert!(renewed.2 > first.2);
        rig.telemetry(1, RUNNING, 0, 1);
        rig.tick(250);
        assert_eq!(rig.last(), renewed);
        assert_eq!(rig.status()["error"], "board_reclaimed_control");
    }

    #[test]
    fn blank_board_config_is_a_successful_read_and_can_be_saved_after_stop() {
        let mut rig = Rig::new();
        rig.tick(0);
        rig.ack(rig.last().2, 0, 0, 0);
        assert_eq!(rig.last().0, HostRequest::GetConfig);
        rig.ack(rig.last().2, 4, 0, 0);
        rig.telemetry(0, 5, 0, 0);
        assert_eq!(rig.status()["session_open"], true);
        assert!(rig.status()["config"].is_null());
        assert!(rig.status()["error"].is_null(), "{}", rig.status()["error"]);
        assert_eq!(rig.host.config_seen_revision, Some(0));
        assert!(rig.host.config_retry_at.is_none());

        let read = rig.action(BoardAction::GetConfig);
        rig.ack(read.seq, 4, 0, 0);
        assert!(rig.status()["error"].is_null());
        assert_eq!(
            rig.status()["request_results"].as_array().unwrap().last(),
            Some(&json!({"receipt": read, "state": "succeeded", "error": null}))
        );

        rig.action(BoardAction::SetWritePermission { enabled: true });
        rig.ack(rig.last().2, 0, 0, 0);
        rig.action(BoardAction::Stop);
        rig.ack(rig.last().2, 0, 0, 0);
        rig.telemetry(0, STOPPED, 0, 0);
        let save = rig.action(BoardAction::WriteConfig {
            config: ConfigInput {
                revision: 0,
                flow_target_ml_min: 1500,
                flow_k_ppl: 450,
                ambient_preferred: 1,
                temperature_offset_centi_c: [0; 5],
                probe_rom: std::array::from_fn(|_| "0000000000000000".into()),
            },
        });
        rig.ack(save.seq, 0, 0, 1);
        assert_eq!(rig.last().0, HostRequest::GetConfig);
        rig.config_reply(rig.last().2, 1, 1500);
        rig.telemetry(0, STOPPED, 0, 1);
        assert_eq!(rig.status()["config"]["revision"], 1);
        assert_eq!(
            rig.status()["request_results"].as_array().unwrap().last(),
            Some(&json!({"receipt": save, "state": "succeeded", "error": null}))
        );
    }

    #[test]
    fn config_refusals_keep_other_errors_and_failed_write_readback_visible() {
        for (result, revision, error) in [
            (4, 1, "get_config: board_state_blocked"),
            (7, 0, "get_config: board_save_failed"),
        ] {
            let mut rig = Rig::new();
            rig.tick(0);
            rig.ack(rig.last().2, 0, 0, revision);
            assert_eq!(rig.last().0, HostRequest::GetConfig);
            rig.ack(rig.last().2, result, 0, revision);
            assert_eq!(rig.status()["error"], error);
            assert!(rig.host.config_retry_at.is_some());
        }

        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.telemetry(0, STOPPED, 0, 1);
        let save = rig.action(BoardAction::WriteConfig {
            config: ConfigInput {
                revision: 1,
                flow_target_ml_min: 1600,
                flow_k_ppl: 450,
                ambient_preferred: 1,
                temperature_offset_centi_c: [0; 5],
                probe_rom: std::array::from_fn(|_| "0000000000000000".into()),
            },
        });
        rig.ack(save.seq, 0, 0, 2);
        assert_eq!(rig.last().0, HostRequest::GetConfig);
        rig.ack(rig.last().2, 4, 0, 0);
        assert_eq!(rig.status()["error"], "write_config: board_state_blocked");
        assert_eq!(
            rig.status()["request_results"].as_array().unwrap().last(),
            Some(&json!({"receipt": save, "state": "failed", "error": "board_state_blocked"}))
        );
    }

    #[test]
    fn a_config_write_needs_all_stop_and_matching_full_readback() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        let config = || ConfigInput {
            revision: 0,
            flow_target_ml_min: 1500,
            flow_k_ppl: 450,
            ambient_preferred: 1,
            temperature_offset_centi_c: [0; 5],
            probe_rom: std::array::from_fn(|_| "0000000000000000".into()),
        };
        rig.telemetry(0, RUNNING, 0, 0);
        assert_eq!(
            rig.host
                .submit(BoardAction::WriteConfig { config: config() }, rig.now),
            Err("explicit_all_stop_required".into())
        );
        rig.telemetry(0, STOPPED, 0, 0);
        let receipt = rig.action(BoardAction::WriteConfig { config: config() });
        rig.ack(rig.last().2, 0, 0, 1);
        assert_eq!(rig.last().0, HostRequest::GetConfig);
        assert_eq!(rig.status()["pending"], "write_config");
        assert_eq!(rig.status()["pending_request"], json!(receipt));
        assert!(rig.status()["config"].is_null());
        rig.config_reply(rig.last().2, 1, 1500);
        rig.telemetry(0, STOPPED, 0, 1);
        assert_eq!(rig.status()["config"]["revision"], 1);
        assert!(rig.status()["pending"].is_null());
        assert_eq!(
            rig.status()["request_results"].as_array().unwrap().last(),
            Some(&json!({"receipt": receipt, "state": "succeeded", "error": null}))
        );
    }

    #[cfg(windows)]
    #[test]
    fn firmware_update_accepts_a_persisted_stop_with_overcurrent_latched() {
        const OCP: u8 = 3;
        const OCP_FLAG: u16 = 1 << 1;
        let mut rig = Rig::new();
        rig.open_and_allow_write();

        let report = |rig: &mut Rig, flags: u16, duty: [u8; 3], switches: u8| {
            let mut bytes = vec![0; 108];
            bytes[5] = OCP;
            bytes[6..8].copy_from_slice(&flags.to_le_bytes());
            bytes[12..16].copy_from_slice(&1_u32.to_le_bytes());
            bytes[16..19].copy_from_slice(&duty);
            bytes[19] = switches;
            bytes[104] = 1;
            rig.rx(3, bytes);
            rig.tick(0);
        };
        let stopped = OCP_FLAG | STOPPED_FLAG;
        for (flags, duty, switches) in [
            (OCP_FLAG, [0; 3], 0),
            (stopped | STORAGE_ERROR, [0; 3], 0),
            (stopped, [0, 1, 0], 0),
            (stopped, [0; 3], 1),
        ] {
            report(&mut rig, flags, duty, switches);
            assert_eq!(
                rig.host.enter_bootsel(rig.now),
                Err("firmware_stop_required".into())
            );
        }

        report(&mut rig, stopped, [0; 3], 0);
        let config = ConfigInput {
            revision: 1,
            flow_target_ml_min: 1500,
            flow_k_ppl: 450,
            ambient_preferred: 1,
            temperature_offset_centi_c: [0; 5],
            probe_rom: std::array::from_fn(|_| "0000000000000000".into()),
        };
        assert_eq!(
            rig.host
                .submit(BoardAction::WriteConfig { config }, rig.now),
            Err("explicit_all_stop_required".into())
        );
        assert!(!rig
            .host
            .can_update_firmware(rig.now + Duration::from_millis(501)));
        assert_eq!(rig.host.enter_bootsel(rig.now), Ok(()));
        rig.tick(0);
        assert_eq!(rig.last().0, HostRequest::EnterBootsel);
    }

    #[test]
    fn readback_timeout_keeps_its_failure_and_background_config_read_eventually_recovers() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        rig.telemetry(0, STOPPED, 0, 1);
        let config = ConfigInput {
            revision: 1,
            flow_target_ml_min: 1600,
            flow_k_ppl: 450,
            ambient_preferred: 1,
            temperature_offset_centi_c: [0; 5],
            probe_rom: std::array::from_fn(|_| "0000000000000000".into()),
        };
        let receipt = rig.action(BoardAction::WriteConfig { config });
        rig.ack(receipt.seq, 0, 0, 2);
        assert_eq!(rig.status()["pending_request"], json!(receipt));
        rig.telemetry(0, STOPPED, 0, 2);
        let readback = rig.last();
        rig.tick(900);
        let failure = json!({"receipt": receipt, "state": "failed", "error": "configuration_readback_timeout"});
        assert_eq!(
            rig.status()["request_results"].as_array().unwrap().last(),
            Some(&failure)
        );
        assert!(rig.status()["pending_request"].is_null());
        assert!(rig.status()["config"].is_null());
        rig.tick(999);
        assert_eq!(rig.last(), readback);
        rig.tick(1);
        assert_eq!(rig.last().0, HostRequest::GetConfig);
        assert!(rig.last().2 > readback.2);
        rig.tick(900);
        let first_retry = rig.last().2;
        rig.tick(1000);
        assert!(rig.last().2 > first_retry);
        rig.config_reply(rig.last().2, 2, 1600);
        assert_eq!(rig.status()["config"]["revision"], 2);
        assert_eq!(
            rig.status()["request_results"].as_array().unwrap().last(),
            Some(&failure)
        );
    }

    fn open_with_bound_probe() -> Rig {
        let mut rig = Rig::new();
        rig.tick(0);
        rig.ack(rig.last().2, 0, 0, 1);
        assert_eq!(rig.last().0, HostRequest::GetConfig);
        rig.config_with_probe(rig.last().2, 1, 1500, [40, 5, 2, 3, 4, 5, 6, 66]);
        assert_eq!(rig.last().0, HostRequest::GetFirmware);
        assert_eq!(rig.status()["probe_telemetry_supported"], false);
        rig
    }

    #[test]
    fn probe_telemetry_requires_identification_in_the_current_session() {
        for (variant, supported) in [
            (Some(5), false),
            (Some(6), false),
            (Some(1), true),
            (Some(2), true),
            (Some(3), true),
            (Some(4), true),
            (None, true),
            (Some(7), false),
        ] {
            let mut rig = open_with_bound_probe();
            let mut bytes = rig.last().2.to_le_bytes().to_vec();
            bytes.extend([0, 0, 2, 0, 0, 0, 1]);
            bytes.extend(variant);
            rig.rx(0x26, bytes);
            rig.tick(0);
            assert_eq!(
                rig.status()["probe_telemetry_supported"],
                supported,
                "{variant:?}"
            );
            rig.reconnect();
            assert_eq!(rig.status()["probe_telemetry_supported"], false);
        }
    }

    #[test]
    fn probe_telemetry_distinguishes_unsupported_firmware_query_from_timeout() {
        let mut rig = open_with_bound_probe();
        rig.ack(rig.last().2, 8, 0, 1);
        assert_eq!(rig.status()["probe_telemetry_supported"], true);

        let mut rig = open_with_bound_probe();
        let seq = rig.last().2;
        rig.tick(900);
        rig.tick(100);
        assert_eq!(rig.last().2, seq);
        assert_eq!(rig.status()["probe_telemetry_supported"], false);
        rig.identify_older_firmware();
        rig.tick(2500);
        rig.telemetry(0, RUNNING, 0, 1);
        rig.tick(2400);
        assert_eq!(rig.last().0, HostRequest::GetFirmware);
        assert!(rig.last().2 > seq);
    }

    #[test]
    fn probe_identification_yields_to_reads_and_target_renewal() {
        let mut rig = open_with_bound_probe();
        let scan = rig.action(BoardAction::ListProbes);
        assert_eq!(rig.last().0, HostRequest::GetProbeTemperatures);
        rig.ack(scan.seq, 8, 0, 1);
        assert_eq!(rig.last().0, HostRequest::ListProbes);
        let mut bytes = rig.last().2.to_le_bytes().to_vec();
        bytes.push(0);
        rig.rx(0x24, bytes);
        rig.tick(0);
        assert_eq!(rig.last().0, HostRequest::GetFirmware);
        assert_eq!(rig.status()["probe_telemetry_supported"], false);

        let mut rig = Rig::new();
        rig.take_control(HOST_MANUAL);
        let read = rig.action(BoardAction::GetConfig);
        rig.config_with_probe(read.seq, 1, 1500, [40, 5, 2, 3, 4, 5, 6, 66]);
        rig.tick(500);
        assert!(matches!(rig.last().0, HostRequest::SetTargets { .. }));
    }

    #[test]
    fn probe_readings_are_keyed_by_rom_and_old_boards_keep_the_original_receipt() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        let first = rig.action(BoardAction::ListProbes);
        assert_eq!(rig.last().0, HostRequest::GetProbeTemperatures);
        let mut bytes = first.seq.to_le_bytes().to_vec();
        bytes.push(2);
        bytes.extend([40, 1, 2, 3, 4, 5, 6, 158]);
        bytes.extend((-1013_i16).to_le_bytes());
        bytes.extend([40, 2, 2, 3, 4, 5, 6, 199]);
        bytes.extend(i16::MIN.to_le_bytes());
        rig.rx(0x2C, bytes);
        rig.tick(0);
        let status = rig.status();
        assert_eq!(status["probe_temperatures"][status["probes"][0].as_str().unwrap()], -1013);
        assert!(status["probe_temperatures"][status["probes"][1].as_str().unwrap()].is_null());

        let second = rig.action(BoardAction::ListProbes);
        rig.ack(second.seq, 8, 0, 1);
        assert_eq!(rig.last().0, HostRequest::ListProbes);
        let mut bytes = rig.last().2.to_le_bytes().to_vec();
        bytes.push(0);
        rig.rx(0x24, bytes);
        rig.tick(0);
        let status = rig.status();
        assert!(status["probe_temperatures"].is_null());
        let result = status["request_results"].as_array().unwrap().last().unwrap();
        assert_eq!(result["receipt"], json!(second));
        assert_eq!(result["state"], "succeeded");
    }

    #[test]
    fn a_new_hello_reports_the_original_request_as_cancelled() {
        let mut rig = Rig::new();
        rig.open_and_allow_write();
        let old = rig.action(BoardAction::ListProbes);
        assert_eq!(rig.status()["pending_request"], json!(old));
        rig.hello.nonce += 1;
        rig.tick(0);
        let cancelled =
            json!({"receipt": old, "state": "cancelled", "error": "board_session_changed"});
        assert_eq!(rig.status()["generation"], "v2");
        assert_eq!(
            rig.status()["request_results"].as_array().unwrap().last(),
            Some(&cancelled)
        );
        assert!(rig.status()["pending_request"].is_null());

        rig.ack(1, 0, 0, 1);
        let new = rig.action(BoardAction::ListProbes);
        assert_ne!(new.session, old.session);
        rig.ack(new.seq, 2, 0, 1);
        let rejected = json!({"receipt": new, "state": "failed", "error": "write_not_authorized"});
        let status = rig.status();
        assert!(status["request_results"]
            .as_array()
            .unwrap()
            .ends_with(&[cancelled, rejected]));
        assert!(status["pending_request"].is_null());
    }
}
