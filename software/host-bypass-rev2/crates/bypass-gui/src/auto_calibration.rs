//! Supervised board-side PI experiments and human-confirmed persistence.

#[path = "calibration_load.rs"]
pub(crate) mod load;
#[path = "auto_calibration_score.rs"]
mod scoring;

use crate::board::{BoardAction, HeatConfig};
use crate::engine::AppState;
use crate::serial_link::SerialIo;
use bypass_core::protocol::v2::message::{FirmwareVariant, TuneAction, Tuning, PROFILE_2};
use scoring::{Measurement, Score, ThermalDecision};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::State;

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Identity {
    pub device_id: String,
    pub session: String,
    pub revision: u32,
    pub stop_epoch: u64,
    pub intent_epoch: u64,
    pub mode: u8,
    pub grant_id: u32,
    pub experiment_token: u64,
}
impl Identity {
    pub(crate) fn same_session(&self, state: &Value) -> bool {
        state["device_id"].as_str() == Some(self.device_id.as_str())
            && state["protocol_session"].as_str() == Some(self.session.as_str())
    }
    pub(crate) fn check_identity(&self, state: &Value) -> Result<(), String> {
        if !self.same_session(state)
            || state["telemetry"]["config_revision"].as_u64() != Some(u64::from(self.revision))
        {
            return Err("calibration_device_session_or_revision_changed".into());
        }
        Ok(())
    }
    pub(crate) fn check_running(&self, state: &Value) -> Result<(), String> {
        self.check_cleanup(state)?;
        if state["intent_epoch"].as_u64() != Some(self.intent_epoch) {
            return Err("calibration_authority_changed".into());
        }
        check_measurements(state, self.mode)
    }
    // Failed measurements must stop new loads without blocking Cancel or Release.
    pub(crate) fn check_cleanup(&self, state: &Value) -> Result<(), String> {
        self.check_identity(state)?;
        if state["stop_epoch"].as_u64() != Some(self.stop_epoch) {
            return Err("calibration_stopped".into());
        }
        if (state["intent_epoch"].as_u64() != Some(self.intent_epoch)
            && state["cleanup_from_epoch"].as_u64() != Some(self.intent_epoch))
            || state["telemetry"]["mode"].as_u64() != Some(u64::from(self.mode))
            || state["telemetry"]["grant_id"].as_u64() != Some(u64::from(self.grant_id))
        {
            return Err("calibration_authority_changed".into());
        }
        check_session(state)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    PumpPi,
    FanPi,
    HostFlow,
    HostBoost,
    HostFan,
    CpuEnvelope,
    GpuEnvelope,
}
impl Group {
    fn board(&self) -> bool {
        matches!(self, Self::PumpPi | Self::FanPi)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Phase {
    pub name: String,
    pub cpu_percent: u8,
    #[serde(default)]
    pub gpu_percent: u8,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RunRequest {
    pub group: Group,
    /// Encoded proportional/integral values. Each discrete pair belongs to the registered set.
    #[serde(default)]
    pub gain_pairs: Vec<[u16; 2]>,
    #[serde(default)]
    pub host_candidates: Vec<HeatConfig>,
    pub cpu_power_channel: Option<String>,
    pub cpu_temperature_channel: Option<String>,
    pub gpu_power_channel: Option<String>,
    pub gpu_temperature_channel: Option<String>,
    pub gpu_adapter_id: Option<String>,
    pub trajectory: Vec<Phase>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TrialPair {
    candidate_id: String,
    baseline_id: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Trial {
    pub id: String,
    pub pair: Option<TrialPair>,
    pub settings: Tuning,
    pub heat_settings: Option<HeatConfig>,
    pub valid: bool,
    pub reason: Option<String>,
    pub eligible: bool,
    pub score: Option<Score>,
    pub samples: Vec<Measurement>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Manifest {
    format_version: u32,
    experiment_id: String,
    software_version: String,
    identity: Identity,
    firmware: Value,
    request: RunRequest,
    baseline: Tuning,
    fixed_configuration: Value,
    host_heat_configuration: Value,
    adapter_version: String,
    scoring: Value,
    candidates: Vec<Candidate>,
    #[serde(skip)]
    current_heat: Option<HeatConfig>,
}
#[derive(Clone, Debug, Serialize)]
struct Candidate {
    tuning: Tuning,
    heat: Option<HeatConfig>,
}

#[derive(Clone, Debug, Serialize)]
struct SaveTarget {
    device_id: String,
    protocol_session: String,
    config_revision: u32,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct RunStatus {
    pub state: String,
    pub experiment_id: Option<String>,
    save_target: Option<SaveTarget>,
    pub phase: Option<String>,
    pub candidate: Option<String>,
    pub compared: usize,
    pub total: usize,
    pub best: Vec<String>,
    pub reason: Option<String>,
    pub rollback: Option<String>,
    pub artifact_dir: Option<String>,
    pub trials: Vec<Trial>,
    pub saved: bool,
}
struct RunData {
    status: RunStatus,
    manifest: Manifest,
}
#[derive(Default)]
pub struct CalibrationRuns {
    run: Mutex<Option<RunData>>,
    cancel: AtomicBool,
    exit: AtomicBool,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}
impl CalibrationRuns {
    fn status(&self) -> RunStatus {
        self.run
            .lock()
            .unwrap()
            .as_ref()
            .map(|run| run.status.clone())
            .unwrap_or_else(|| RunStatus {
                state: "idle".into(),
                ..RunStatus::default()
            })
    }
    fn update(&self, edit: impl FnOnce(&mut RunStatus)) {
        if let Some(run) = self.run.lock().unwrap().as_mut() {
            edit(&mut run.status);
        }
    }
    pub(crate) fn request_shutdown(&self) {
        self.exit.store(true, Ordering::SeqCst);
        self.cancel.store(true, Ordering::SeqCst);
    }
    pub(crate) fn shutdown(&self) {
        self.request_shutdown();
        if let Some(worker) = self.worker.lock().unwrap().take() {
            let _ = worker.join();
        }
    }
    fn check_cancel(&self) -> Result<(), String> {
        if self.exit.load(Ordering::SeqCst) {
            return Err("application_exit".into());
        }
        if self.cancel.load(Ordering::SeqCst) {
            return Err("manual_stop".into());
        }
        Ok(())
    }
}

fn number(value: &Value, path: &str) -> Result<f64, String> {
    value
        .as_f64()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("calibration_reading_missing:{path}"))
}
fn check_session(state: &Value) -> Result<(), String> {
    if state["generation"] != "v2" || state["session_open"] != true {
        return Err("no_read_only_session".into());
    }
    if state["write_enabled"] != true {
        return Err("write_not_authorized".into());
    }
    if state["telemetry_age_ms"]
        .as_u64()
        .is_none_or(|age| age > 500)
    {
        return Err("fresh_telemetry_required".into());
    }
    Ok(())
}
fn check_measurements(state: &Value, mode: u8) -> Result<(), String> {
    let t = &state["telemetry"];
    if t["output_state"] != 1 || t["mode"] != mode {
        return Err("calibration_expected_mode_running_required".into());
    }
    let flags = t["flags"].as_u64().ok_or("protection_status_missing")?;
    if flags != 1 {
        return Err("calibration_protection_active".into());
    }
    let elapsed = state["telemetry_age_ms"].as_u64().unwrap_or(500);
    if t["current_quality"] != 1
        || t["current_age_ms"]
            .as_u64()
            .is_none_or(|age| age.saturating_add(elapsed) > 1000)
    {
        return Err("calibration_current_untrustworthy".into());
    }
    let flow_window = state["tuning"]["effective"]["flow_stop_ms"]
        .as_u64()
        .filter(|value| *value != 0)
        .unwrap_or(2000);
    if sample(&t["flow"], flow_window.saturating_sub(elapsed))? <= 0.0 {
        return Err("calibration_flow_not_circulating".into());
    }
    let water = t["temperature"]
        .as_array()
        .ok_or("water_readings_missing")?;
    if water.len() != 5 {
        return Err("water_readings_missing".into());
    }
    sample(&water[0], 2500 - elapsed)?;
    sample(&water[1], 2500 - elapsed)?;
    let ambient = match t["ambient_active"].as_u64() {
        Some(1) => 4,
        Some(2) => 2,
        _ => return Err("ambient_reading_missing".into()),
    };
    sample(&water[ambient], 2500 - elapsed)?;
    if t["rpm_valid"].as_u64().is_none_or(|bits| bits & 4 == 0) {
        return Err("calibration_fan_rpm_untrustworthy".into());
    }
    if state["tuning_unsupported"] == true || state["tuning"].is_null() {
        return Err("calibration_tuning_capability_required".into());
    }
    if state["tuning_age_ms"].as_u64().is_none_or(|age| age > 1500) {
        return Err("calibration_tuning_readback_stale".into());
    }
    Ok(())
}
fn sample(reading: &Value, maximum_age: u64) -> Result<f64, String> {
    if reading["quality"] != 1
        || reading["seq"].as_u64().is_none_or(|seq| seq == 0)
        || reading["age_ms"]
            .as_u64()
            .is_none_or(|age| age > maximum_age)
    {
        return Err("calibration_sensor_untrustworthy".into());
    }
    number(&reading["value"], "board_sample")
}
fn heat(state: &Value, id: &str, unit: &str, adapter: Option<&str>) -> Result<f64, String> {
    if state["heat"]["age_ms"]
        .as_u64()
        .is_none_or(|age| age > 2500)
    {
        return Err("calibration_heat_source_stale".into());
    }
    let channel = state["heat"]["channels"]
        .as_array()
        .and_then(|channels| {
            channels
                .iter()
                .find(|channel| channel["id"].as_str() == Some(id))
        })
        .ok_or("calibration_heat_source_missing")?;
    if id.starts_with("heat/gpu_")
        && (adapter.is_none() || channel["physical_device_id"].as_str() != adapter)
    {
        return Err("gpu_adapter_physical_identity_unverified".into());
    }
    if channel["validity"] != "measured" || channel["unit"] != unit {
        return Err("calibration_heat_source_invalid".into());
    }
    number(&channel["value"], id)
}
fn cpu_identity(id: &str, role: &str) -> Option<String> {
    let rest = id.strip_prefix(role)?;
    let (identity, sensor) = rest.rsplit_once('/')?;
    (!identity.is_empty() && sensor.parse::<u32>().is_ok()).then(|| identity.to_owned())
}
fn check_calibration_ready(state: &Value) -> Result<(), String> {
    let firmware = &state["firmware"];
    firmware["variant"]
        .as_u64()
        .and_then(|id| u8::try_from(id).ok())
        .and_then(FirmwareVariant::from_wire)
        .ok_or("automatic_calibration_requires_registered_new_board")?;
    if firmware["outputs_confirmed"] != true {
        return Err("automatic_calibration_requires_confirmed_outputs".into());
    }
    if state["control_profile"] != PROFILE_2 {
        return Err("automatic_calibration_requires_profile_2".into());
    }
    check_session(state)?;
    check_measurements(state, 0)
}

fn prepare(request: RunRequest, state: &Value) -> Result<Manifest, String> {
    check_calibration_ready(state)?;
    let cpu_enabled = request.trajectory.iter().any(|phase| phase.cpu_percent > 0);
    let gpu_enabled = request.trajectory.iter().any(|phase| phase.gpu_percent > 0);
    for (enabled, power, temperature, role) in [
        (
            cpu_enabled,
            &request.cpu_power_channel,
            &request.cpu_temperature_channel,
            "cpu",
        ),
        (
            gpu_enabled,
            &request.gpu_power_channel,
            &request.gpu_temperature_channel,
            "gpu",
        ),
    ] {
        if !enabled {
            continue;
        }
        let power = power.as_deref().ok_or("load_power_binding_required")?;
        let temperature = temperature
            .as_deref()
            .ok_or("load_temperature_binding_required")?;
        let identity = cpu_identity(power, &format!("heat/{role}_power/"))
            .ok_or("load_power_binding_required")?;
        if cpu_identity(temperature, &format!("heat/{role}_temperature/")).as_ref()
            != Some(&identity)
        {
            return Err("load_channels_target_different_devices".into());
        }
        heat(state, power, "w", request.gpu_adapter_id.as_deref())?;
        heat(state, temperature, "c", request.gpu_adapter_id.as_deref())?;
        if role == "cpu" {
            let devices = state["heat"]["channels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|channel| {
                    channel["id"]
                        .as_str()
                        .and_then(|id| cpu_identity(id, "heat/cpu_power/"))
                })
                .collect::<BTreeSet<_>>();
            if devices.len() != 1 {
                return Err("cpu_adapter_requires_single_physical_cpu".into());
            }
        } else {
            let adapter = request
                .gpu_adapter_id
                .as_deref()
                .ok_or("gpu_adapter_binding_required")?;
            if !crate::calibration_gpu::enumerate()?
                .iter()
                .any(|value| value.id == adapter)
            {
                return Err("gpu_adapter_physical_identity_unverified".into());
            }
        }
    }
    if !cpu_enabled && !gpu_enabled {
        return Err("load_trajectory_required".into());
    }
    if request.trajectory.len() < 5
        || request.trajectory.len() > 16
        || request.trajectory.iter().any(|phase| {
            phase.name.is_empty()
                || (phase.cpu_percent > 100 || phase.gpu_percent > 100)
                || !(3000..=3_600_000).contains(&phase.duration_ms)
        })
        || request
            .trajectory
            .first()
            .is_none_or(|phase| phase.cpu_percent != 0 || phase.gpu_percent != 0)
        || request
            .trajectory
            .last()
            .is_none_or(|phase| phase.cpu_percent != 0 || phase.gpu_percent != 0)
        || !request
            .trajectory
            .iter()
            .any(|phase| phase.cpu_percent > 0 || phase.gpu_percent > 0)
    {
        return Err("trajectory_requires_idle_pulse_sustained_unload_recovery".into());
    }
    let mut names = BTreeSet::new();
    if request
        .trajectory
        .iter()
        .any(|phase| !names.insert(&phase.name))
    {
        return Err("trajectory_phase_names_must_be_unique".into());
    }
    let baseline: Tuning = serde_json::from_value(state["tuning"]["stored"].clone())
        .map_err(|_| "tuning_readback_required")?;
    if state["tuning"]["trial"] != false || state["tuning"]["fan_calibration"]["phase"] != 0 {
        return Err("existing_calibration_must_end".into());
    }
    let revision = state["telemetry"]["config_revision"]
        .as_u64()
        .filter(|revision| *revision > 0 && *revision <= u64::from(u32::MAX))
        .ok_or("config_revision_required")? as u32;
    if state["config_readback_revision"] != revision || state["tuning"]["revision"] != revision {
        return Err("matching_board_config_required".into());
    }
    let baseline_heat: Option<HeatConfig> = serde_json::from_value(state["heat_config"].clone())
        .map_err(|_| "host_heat_configuration_invalid")?;
    let mut candidates = Vec::new();
    if request.group.board() {
        if request.gain_pairs.is_empty()
            || request.gain_pairs.len() > 64
            || !request.host_candidates.is_empty()
        {
            return Err("finite_candidate_set_required".into());
        }
        let index = if matches!(request.group, Group::PumpPi) {
            0
        } else {
            2
        };
        let mut pairs = BTreeSet::new();
        for pair in &request.gain_pairs {
            if !pairs.insert(*pair) {
                continue;
            }
            let mut tuning = baseline.clone();
            tuning.gains[index..index + 2].copy_from_slice(pair);
            tuning.validate().map_err(|_| "invalid_tuning")?;
            candidates.push(Candidate {
                tuning,
                heat: baseline_heat.clone(),
            });
        }
    } else {
        if request.host_candidates.is_empty()
            || request.host_candidates.len() > 64
            || !request.gain_pairs.is_empty()
        {
            return Err("finite_candidate_set_required".into());
        }
        let original = baseline_heat
            .as_ref()
            .ok_or("host_heat_configuration_required")?;
        if gpu_enabled && original.gpu_physical_device_id != request.gpu_adapter_id {
            return Err("host_load_binding_must_match_configuration".into());
        }
        let mut seen = BTreeSet::new();
        for config in &request.host_candidates {
            validate_host_candidate(
                &request.group,
                original,
                config,
                state["config_flow_target_ml_min"].as_u64().unwrap_or(0) as u32,
            )?;
            let encoded = serde_json::to_string(config).map_err(|e| e.to_string())?;
            if seen.insert(encoded) {
                candidates.push(Candidate {
                    tuning: baseline.clone(),
                    heat: Some(config.clone()),
                });
            }
        }
        for (index, enabled, power, temperature) in [
            (
                0,
                cpu_enabled,
                &request.cpu_power_channel,
                &request.cpu_temperature_channel,
            ),
            (
                1,
                gpu_enabled,
                &request.gpu_power_channel,
                &request.gpu_temperature_channel,
            ),
        ] {
            if enabled
                && (original.channels[index][0] != *power
                    || original.channels[index][1] != *temperature)
            {
                return Err("host_load_binding_must_match_configuration".into());
            }
        }
        if matches!(request.group, Group::CpuEnvelope) && !cpu_enabled
            || matches!(request.group, Group::GpuEnvelope) && !gpu_enabled
        {
            return Err("envelope_source_requires_load".into());
        }
    }
    let identity = Identity {
        device_id: state["device_id"]
            .as_str()
            .ok_or("device_identity_required")?
            .into(),
        session: state["protocol_session"]
            .as_str()
            .ok_or("session_identity_required")?
            .into(),
        revision,
        experiment_token: 0,
        stop_epoch: state["stop_epoch"].as_u64().ok_or("stop_epoch_required")?,
        intent_epoch: state["intent_epoch"]
            .as_u64()
            .ok_or("intent_epoch_required")?,
        mode: 0,
        grant_id: 0,
    };
    Ok(Manifest {
        format_version: 1,
        experiment_id: format!("{}-{}", identity.device_id, unix_ms()),
        software_version: env!("CARGO_PKG_VERSION").into(),
        identity,
        firmware: state["firmware"].clone(),
        request,
        baseline,
        fixed_configuration: state["telemetry"].clone(),
        host_heat_configuration: state["heat_config"].clone(),
        adapter_version: load::ADAPTER_VERSION.into(),
        scoring: json!({"thermal_resolution_c":0.01,"flow_resolution_ml_min":1,"ranking":["thermal_noninferiority_each_phase","maximum_normalized_integral_error","fan_rpm","componentwise_duty_total_variation"],"completion":"all_registered_candidates_validly_compared","initial_water_tolerance_c":0.1,"initial_ambient_tolerance_c":0.1,"power_tolerance_fraction":0.1}),
        candidates,
        current_heat: baseline_heat.clone(),
    })
}

fn validate_host_candidate(
    group: &Group,
    baseline: &HeatConfig,
    candidate: &HeatConfig,
    base_flow: u32,
) -> Result<(), String> {
    if !candidate.valid(base_flow) {
        return Err("invalid_heat_configuration".into());
    }
    let mut fixed = candidate.clone();
    match group {
        Group::HostFlow => {
            fixed.settings.flow_ml_min_per_w = baseline.settings.flow_ml_min_per_w;
            fixed.settings.maximum_flow_ml_min = baseline.settings.maximum_flow_ml_min;
        }
        Group::HostBoost => {
            fixed.settings.boost_pct_per_w = baseline.settings.boost_pct_per_w;
            fixed.settings.boost_max_pct = baseline.settings.boost_max_pct;
            fixed.settings.boost_decay_s = baseline.settings.boost_decay_s;
        }
        Group::HostFan => {
            fixed.settings.fan_pct_per_w = baseline.settings.fan_pct_per_w;
            fixed.settings.fan_max_pct = baseline.settings.fan_max_pct;
        }
        Group::CpuEnvelope => fixed.settings.sources[0]
            .temperature_curve
            .clone_from(&baseline.settings.sources[0].temperature_curve),
        Group::GpuEnvelope => fixed.settings.sources[1]
            .temperature_curve
            .clone_from(&baseline.settings.sources[1].temperature_curve),
        _ => return Err("host_parameter_group_required".into()),
    }
    if serde_json::to_value(fixed).ok() != serde_json::to_value(baseline).ok() {
        return Err("candidate_changes_fixed_parameters".into());
    }
    Ok(())
}

struct Records {
    directory: PathBuf,
    events: File,
}
impl Records {
    fn create(manifest: &Manifest) -> Result<Self, String> {
        let directory = crate::program_files::config_dir()
            .ok_or("artifact_root_unavailable")?
            .join("artifacts/bench/rp2040-v2")
            .join(&manifest.experiment_id);
        fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        fs::write(
            directory.join("manifest.json"),
            serde_json::to_vec_pretty(manifest).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let events = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(directory.join("events.jsonl"))
            .map_err(|e| e.to_string())?;
        Ok(Self { directory, events })
    }
    fn event(
        &mut self,
        kind: &str,
        candidate: &str,
        phase: &str,
        elapsed: u64,
        value: &impl Serialize,
    ) -> Result<(), String> {
        serde_json::to_writer(&mut self.events, &json!({"format_version":1,"kind":kind,"candidate":candidate,"phase":phase,"monotonic_ms":elapsed,"value":value})).map_err(|e| e.to_string())?;
        self.events
            .write_all(b"\n")
            .and_then(|_| self.events.flush())
            .map_err(|e| e.to_string())
    }
    fn result(&self, status: &RunStatus) -> Result<(), String> {
        fs::write(
            self.directory.join("result.json"),
            serde_json::to_vec_pretty(status).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())
    }
}

struct HeatReadings {
    powers: [Option<f64>; 2],
    temperatures: [Option<f64>; 2],
}

fn heat_readings(state: &Value, request: &RunRequest) -> Result<HeatReadings, String> {
    let source = |id: &Option<String>, unit| {
        id.as_deref()
            .map(|id| heat(state, id, unit, request.gpu_adapter_id.as_deref()))
            .transpose()
    };
    Ok(HeatReadings {
        powers: [
            source(&request.cpu_power_channel, "w")?,
            source(&request.gpu_power_channel, "w")?,
        ],
        temperatures: [
            source(&request.cpu_temperature_channel, "c")?,
            source(&request.gpu_temperature_channel, "c")?,
        ],
    })
}

fn measurement(
    state: &Value,
    request: &RunRequest,
    phase: &str,
    clock: Instant,
) -> Result<Measurement, String> {
    let t = &state["telemetry"];
    let ambient = if t["ambient_active"] == 1 { 4 } else { 2 };
    let water_c =
        sample(&t["temperature"][0], 2500)?.max(sample(&t["temperature"][1], 2500)?) / 100.0;
    let ambient_c = sample(&t["temperature"][ambient], 2500)? / 100.0;
    let HeatReadings {
        powers,
        temperatures,
    } = heat_readings(state, request)?;
    let delta_c = sample(&t["temperature"][1], 2500)? / 100.0 - ambient_c;
    Ok(Measurement {
        monotonic_ms: clock.elapsed().as_millis() as u64,
        telemetry_seq: state["telemetry_seq"]
            .as_u64()
            .ok_or("telemetry_sequence_missing")? as u32,
        phase: phase.into(),
        power_w: powers.into_iter().flatten().sum(),
        source_temperatures_c: temperatures,
        source_powers_w: powers,
        water_c,
        ambient_c,
        source_c: temperatures
            .into_iter()
            .flatten()
            .fold(f64::NEG_INFINITY, f64::max),
        flow_ml_min: number(&t["flow"]["value"], "flow")?,
        target_flow_ml_min: number(
            if state["telemetry"]["mode"] == 3 {
                &state["heat_demand"]["flow_ml_min"]
            } else {
                &state["config_flow_target_ml_min"]
            },
            "flow_target",
        )?,
        flow_seq: t["flow"]["seq"].as_u64().unwrap_or(0) as u32,
        delta_c,
        target_delta_c: number(
            &state["tuning"]["effective"]["fan_target_centi_c"],
            "fan_target",
        )? / 100.0,
        temperature_seq: [
            t["temperature"][1]["seq"].as_u64().unwrap_or(0) as u32,
            t["temperature"][ambient]["seq"].as_u64().unwrap_or(0) as u32,
        ],
        fan_rpm: number(&t["rpm"][2], "fan_rpm")?,
        duty: serde_json::from_value(t["applied_duty"].clone())
            .map_err(|_| "applied_duty_missing")?,
        raw: state.clone(),
    })
}

fn receipt_result(state: &Value, receipt: &Value) -> Option<Result<(), String>> {
    state["request_results"]
        .as_array()?
        .iter()
        .find(|result| &result["receipt"] == receipt)
        .map(|result| {
            if result["state"] == "succeeded" {
                Ok(())
            } else {
                Err(result["error"]
                    .as_str()
                    .unwrap_or("request_not_confirmed")
                    .into())
            }
        })
}

fn request_readback_ready(action: &BoardAction, state: &Value, telemetry_before: u64) -> bool {
    let Some(sequence) = state["telemetry_seq"].as_u64() else {
        return false;
    };
    let fresh = state["telemetry_age_ms"]
        .as_u64()
        .is_some_and(|age| age <= 500);
    if !fresh || sequence <= telemetry_before {
        return false;
    }
    match action {
        BoardAction::AcquireControl { mode } => {
            state["telemetry"]["mode"].as_u64() == Some(u64::from(*mode))
                && state["telemetry"]["grant_id"]
                    .as_u64()
                    .is_some_and(|grant| grant != 0)
                && state["telemetry"]["output_state"] == 1
        }
        BoardAction::ReleaseControl => {
            state["telemetry"]["mode"] == 0 && state["telemetry"]["grant_id"] == 0
        }
        _ => true,
    }
}

pub(crate) fn refreshed_cleanup_identity(identity: &Identity, state: &Value) -> Option<Identity> {
    if !identity.same_session(state) {
        return None;
    }
    let mut refreshed = identity.clone();
    refreshed.intent_epoch = state["intent_epoch"].as_u64()?;
    refreshed.mode = state["telemetry"]["mode"].as_u64()? as u8;
    refreshed.grant_id = state["telemetry"]["grant_id"].as_u64()? as u32;
    Some(refreshed)
}

#[cfg(test)]
mod request_readback_tests {
    use super::*;

    fn state(seq: u64, age: u64, mode: u64, grant: u64) -> Value {
        json!({"telemetry_seq":seq,"telemetry_age_ms":age,
            "telemetry":{"mode":mode,"grant_id":grant,"output_state":1}})
    }

    #[test]
    fn acquire_requires_fresh_incremented_telemetry() {
        let action = BoardAction::AcquireControl { mode: 3 };
        assert!(!request_readback_ready(&action, &state(10, 501, 3, 9), 9));
        assert!(!request_readback_ready(&action, &state(10, 10, 3, 9), 10));
        assert!(request_readback_ready(&action, &state(11, 10, 3, 9), 10));
    }

    #[test]
    fn release_requires_fresh_incremented_telemetry() {
        let action = BoardAction::ReleaseControl;
        assert!(!request_readback_ready(&action, &state(20, 501, 0, 0), 19));
        assert!(!request_readback_ready(&action, &state(20, 10, 3, 4), 20));
        assert!(request_readback_ready(&action, &state(21, 10, 0, 0), 20));
    }

    #[test]
    fn backport_calibration_uses_ntc_water_and_active_ambient_without_a_cold_plate() {
        let reading = |value| json!({"value":value,"seq":10,"quality":1,"age_ms":20});
        let tuning = json!({
            "gains":[2000,400,2500,500], "fan_target_centi_c":700,
            "minimum":[0,0], "maximum":[100,100], "rise_pct_s":[0,0], "fall_pct_s":[0,0],
            "flow_stop_ms":0, "water":[], "fan_start_duty":0, "fan_fault_duty":0,
            "fan_retries":0, "fan_spinup_ms":0, "fan_retry_ms":0
        });
        let mut board = json!({
            "generation":"v2", "device_id":"ABC", "protocol_session":"123", "control_profile":2,
            "session_open":true, "write_enabled":true, "intent_epoch":1, "stop_epoch":0,
            "firmware":{"variant":5,"outputs_confirmed":true,"version":[0,2,1]},
            "config_readback_revision":3, "config_flow_target_ml_min":1500,
            "telemetry_age_ms":10, "telemetry_seq":42,
            "telemetry":{"mode":0,"output_state":1,"flags":1,"config_revision":3,
                "current_quality":1,"current_age_ms":5,"flow":reading(1500),
                "temperature":[reading(3100),reading(3200),reading(2400),{"quality":3},reading(2500)],
                "ambient_active":1,"rpm_valid":7,"rpm":[1200,1200,850],"applied_duty":[40,40,20]},
            "tuning_age_ms":50, "tuning":{"revision":3,"trial":false,"fan_calibration":{"phase":0},
                "stored":tuning,"effective":tuning},
            "heat":{"age_ms":50,"channels":[
                {"id":"heat/cpu_power/cpu/0","unit":"w","validity":"measured","value":40},
                {"id":"heat/cpu_temperature/cpu/1","unit":"c","validity":"measured","value":55}
            ]}
        });
        let request: RunRequest = serde_json::from_value(json!({
            "group":"pump_pi","gain_pairs":[[2100,450]],
            "cpu_power_channel":"heat/cpu_power/cpu/0","cpu_temperature_channel":"heat/cpu_temperature/cpu/1",
            "trajectory":[
                {"name":"idle","cpu_percent":0,"duration_ms":5000},
                {"name":"pulse","cpu_percent":50,"duration_ms":5000},
                {"name":"sustained","cpu_percent":50,"duration_ms":5000},
                {"name":"unload","cpu_percent":0,"duration_ms":5000},
                {"name":"recovery","cpu_percent":0,"duration_ms":5000}
            ]
        })).unwrap();
        for (variant, ambient, expected) in [(5, 1, 25.0), (6, 2, 24.0)] {
            board["firmware"]["variant"] = json!(variant);
            board["telemetry"]["ambient_active"] = json!(ambient);
            let manifest = prepare(request.clone(), &board).unwrap();
            assert_eq!(manifest.firmware["variant"], variant);
            assert_eq!(manifest.candidates[0].tuning.gains, [2100, 450, 2500, 500]);
            let point = measurement(&board, &request, "idle", Instant::now()).unwrap();
            assert_eq!((point.water_c, point.ambient_c), (32.0, expected));
        }
        for id in [0, 7, 255, 261] {
            board["firmware"]["variant"] = json!(id);
            assert_eq!(
                check_calibration_ready(&board).unwrap_err(),
                "automatic_calibration_requires_registered_new_board"
            );
        }
        for id in 1..=6 {
            board["firmware"]["variant"] = json!(id);
            board["firmware"]["outputs_confirmed"] = json!(true);
            check_calibration_ready(&board).unwrap();
            board["firmware"]["outputs_confirmed"] = json!(false);
            assert_eq!(
                check_calibration_ready(&board).unwrap_err(),
                "automatic_calibration_requires_confirmed_outputs"
            );
        }
        board["firmware"]["outputs_confirmed"] = json!(true);
        board["control_profile"] = json!(1);
        assert_eq!(prepare(request.clone(), &board).unwrap_err(), "automatic_calibration_requires_profile_2");
        board["control_profile"] = json!(2);
        board["telemetry"]["temperature"][0]["quality"] = json!(3);
        assert_eq!(prepare(request, &board).unwrap_err(), "calibration_sensor_untrustworthy");
    }

    #[test]
    fn calibration_rechecks_gpu_identity_for_both_sensors() {
        for (id, unit) in [
            ("heat/gpu_power/gpu/0/0", "w"),
            ("heat/gpu_temperature/gpu/0/1", "c"),
        ] {
            let state = json!({"heat":{"age_ms":10,"channels":[{
                "id":id, "physical_device_id":"PCI-A", "validity":"measured", "unit":unit, "value":55
            }]}});
            assert_eq!(heat(&state, id, unit, Some("PCI-A")).unwrap(), 55.0);
            for adapter in [None, Some("PCI-B")] {
                assert_eq!(
                    heat(&state, id, unit, adapter).unwrap_err(),
                    "gpu_adapter_physical_identity_unverified"
                );
            }
        }
    }

    #[test]
    fn cleanup_survives_sensor_failure_but_requires_current_authority() {
        let identity = Identity {
            device_id: "ABC".into(),
            session: "123".into(),
            revision: 4,
            stop_epoch: 2,
            intent_epoch: 10,
            mode: 3,
            grant_id: 7,
            experiment_token: 99,
        };
        let state = json!({
            "generation":"v2", "session_open":true, "write_enabled":true,
            "device_id":"ABC", "protocol_session":"123", "intent_epoch":10, "stop_epoch":2,
            "telemetry_age_ms":20, "telemetry":{"config_revision":4, "mode":3, "grant_id":7,
                "output_state":1, "flags":1, "current_quality":1, "current_age_ms":10,
                "flow":{"quality":1,"seq":2,"age_ms":100,"value":0}}
        });
        assert_eq!(
            identity.check_running(&state).unwrap_err(),
            "calibration_flow_not_circulating"
        );
        identity.check_cleanup(&state).unwrap();
        for (path, value) in [
            ("/protocol_session", json!("456")),
            ("/device_id", json!("DEF")),
            ("/telemetry/config_revision", json!(5)),
            ("/telemetry/mode", json!(2)),
            ("/telemetry/grant_id", json!(8)),
            ("/intent_epoch", json!(11)),
            ("/stop_epoch", json!(3)),
            ("/write_enabled", json!(false)),
            ("/session_open", json!(false)),
            ("/telemetry_age_ms", json!(501)),
        ] {
            let mut changed = state.clone();
            *changed.pointer_mut(path).unwrap() = value;
            assert!(identity.check_cleanup(&changed).is_err(), "{path}");
        }
    }

    #[test]
    fn cleanup_identity_refresh_requires_same_device_and_session() {
        let identity = Identity {
            device_id: "ABCDEF0123456789".into(),
            session: "1234567890ABCDEF".into(),
            revision: 4,
            stop_epoch: 2,
            intent_epoch: 10,
            mode: 3,
            grant_id: 7,
            experiment_token: 99,
        };
        let mut state = json!({
            "device_id": identity.device_id,
            "protocol_session": identity.session,
            "intent_epoch": 11,
            "telemetry": {"mode": 3, "grant_id": 7}
        });
        let refreshed = refreshed_cleanup_identity(&identity, &state).unwrap();
        assert_eq!(refreshed.intent_epoch, 11);
        assert_eq!(refreshed.experiment_token, identity.experiment_token);

        state["protocol_session"] = json!("FEDCBA0987654321");
        assert!(refreshed_cleanup_identity(&identity, &state).is_none());
    }
}

fn wait_request(
    io: &SerialIo,
    identity: &Identity,
    action: BoardAction,
    runs: Option<&CalibrationRuns>,
) -> Result<Value, String> {
    let started = Instant::now();
    let (receipt, telemetry_before) = loop {
        if let Some(runs) = runs {
            runs.check_cancel()?;
        }
        let before = io.board_status()["telemetry_seq"]
            .as_u64()
            .ok_or("telemetry_sequence_missing")?;
        match io.calibration_request(identity, clone_action(&action)) {
            Ok(Some(receipt)) => {
                break (
                    serde_json::to_value(receipt).map_err(|e| e.to_string())?,
                    before,
                );
            }
            Ok(None) => return Err("request_receipt_missing".into()),
            Err(error)
                if error == "board_request_in_progress"
                    && started.elapsed() < Duration::from_secs(2) =>
            {
                std::thread::sleep(Duration::from_millis(50))
            }
            Err(error) => return Err(error),
        }
    };
    loop {
        if let Some(runs) = runs {
            runs.check_cancel()?;
        }
        let status = io.board_status();
        identity.check_identity(&status)?;
        if let Some(result) = receipt_result(&status, &receipt) {
            result?;
            if request_readback_ready(&action, &status, telemetry_before) {
                return Ok(status);
            }
        }
        if started.elapsed() > Duration::from_secs(4) {
            return Err("calibration_request_timeout".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
fn wait_receipt(
    io: &SerialIo,
    identity: &Identity,
    receipt: crate::board::BoardRequestReceipt,
) -> Result<Value, String> {
    let receipt = serde_json::to_value(receipt).map_err(|error| error.to_string())?;
    let started = Instant::now();
    loop {
        let state = io.board_status();
        if let Some(result) = receipt_result(&state, &receipt) {
            result?;
            return Ok(state);
        }
        identity.check_identity(&state)?;
        if started.elapsed() > Duration::from_secs(5) {
            return Err("calibration_request_timeout".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn clone_action(action: &BoardAction) -> BoardAction {
    match action {
        BoardAction::SetTuning {
            operation,
            revision,
            settings,
        } => BoardAction::SetTuning {
            operation: *operation,
            revision: *revision,
            settings: settings.clone(),
        },
        BoardAction::AcquireControl { mode } => BoardAction::AcquireControl { mode: *mode },
        BoardAction::ReleaseControl => BoardAction::ReleaseControl,
        _ => unreachable!("unsupported calibration action"),
    }
}

fn run_trial(
    io: &SerialIo,
    runs: &CalibrationRuns,
    manifest: &mut Manifest,
    id: &str,
    settings: &Candidate,
    records: &mut Records,
    clock: Instant,
) -> Result<Trial, String> {
    runs.check_cancel()?;
    manifest
        .identity
        .check_running(&io.calibration_snapshot()?)?;
    runs.update(|status| {
        status.candidate = Some(id.into());
        status.phase = Some("parameter_readback".into());
    });
    if manifest.request.group.board() {
        let response = wait_request(
            io,
            &manifest.identity,
            BoardAction::SetTuning {
                operation: TuneAction::Try,
                revision: manifest.identity.revision,
                settings: Some(settings.tuning.clone()),
            },
            Some(runs),
        )?;
        if response["tuning"]["effective"]
            != serde_json::to_value(&settings.tuning).map_err(|e| e.to_string())?
            || response["tuning"]["trial"] != true
        {
            return Err("candidate_readback_mismatch".into());
        }
        records.event(
            "parameter_readback",
            id,
            "",
            clock.elapsed().as_millis() as u64,
            &response["tuning"],
        )?;
    } else {
        let expected_heat = manifest.current_heat.clone();
        let (state, epoch) = io.calibration_heat(
            &manifest.identity,
            &expected_heat,
            settings.heat.clone(),
            manifest.identity.intent_epoch,
        )?;
        if state["heat_config"]
            != serde_json::to_value(&settings.heat).map_err(|e| e.to_string())?
        {
            return Err("candidate_readback_mismatch".into());
        }
        manifest.identity.intent_epoch = epoch;
        manifest.current_heat = settings.heat.clone();
        records.event(
            "parameter_readback",
            id,
            "",
            clock.elapsed().as_millis() as u64,
            &state["heat_config"],
        )?;
    }
    let plan = load::LoadPlan {
        cpu_enabled: manifest
            .request
            .trajectory
            .iter()
            .any(|phase| phase.cpu_percent > 0),
        gpu_adapter_id: manifest.request.gpu_adapter_id.clone(),
    };
    let mut process = load::LoadProcess::start(&plan)?;
    let mut samples = Vec::new();
    let mut previous_seq = None;
    for phase in &manifest.request.trajectory {
        runs.update(|status| status.phase = Some(phase.name.clone()));
        records.event(
            "phase_start",
            id,
            &phase.name,
            clock.elapsed().as_millis() as u64,
            phase,
        )?;
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(phase.duration_ms) {
            runs.check_cancel()?;
            let state = io.calibration_snapshot()?;
            manifest.identity.check_running(&state)?;
            if manifest.request.group.board() {
                if state["tuning"]["trial"] != true
                    || state["tuning"]["effective"]
                        != serde_json::to_value(&settings.tuning).map_err(|e| e.to_string())?
                {
                    return Err("candidate_trial_lost".into());
                }
            } else if state["heat_config"]
                != serde_json::to_value(&settings.heat).map_err(|e| e.to_string())?
            {
                return Err("candidate_trial_lost".into());
            }
            // A path can be reassigned between two stages. Validate before
            // renewing the workload as well as when accepting its measurement.
            heat_readings(&state, &manifest.request)?;
            let acknowledgements =
                process.pulse(phase.cpu_percent, phase.gpu_percent, &phase.name)?;
            records.event(
                "load_ack",
                id,
                &phase.name,
                clock.elapsed().as_millis() as u64,
                &acknowledgements,
            )?;
            runs.check_cancel()?;
            let state = io.calibration_snapshot()?;
            manifest.identity.check_running(&state)?;
            let point = measurement(&state, &manifest.request, &phase.name, clock)?;
            if previous_seq != Some(point.telemetry_seq) {
                previous_seq = Some(point.telemetry_seq);
                records.event("measurement", id, &phase.name, point.monotonic_ms, &point)?;
                samples.push(point);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    process.stop();
    let phases = manifest
        .request
        .trajectory
        .iter()
        .map(|phase| phase.name.clone())
        .collect::<Vec<_>>();
    let score = scoring::score(&samples, &phases)?;
    Ok(Trial {
        id: id.into(),
        pair: None,
        settings: settings.tuning.clone(),
        heat_settings: settings.heat.clone(),
        valid: true,
        reason: None,
        eligible: false,
        score: Some(score),
        samples,
    })
}

fn aligned(candidate: &Trial, baseline: &Trial, request: &RunRequest) -> Result<(), String> {
    let first = candidate
        .samples
        .first()
        .ok_or("candidate_samples_missing")?;
    let base = baseline.samples.first().ok_or("baseline_samples_missing")?;
    if (first.water_c - base.water_c).abs() > 0.1 || (first.ambient_c - base.ambient_c).abs() > 0.1
    {
        return Err("thermal_start_not_aligned_retest_required".into());
    }
    for phase in &request.trajectory {
        let mean = |trial: &Trial| {
            let points = trial
                .samples
                .iter()
                .filter(|point| point.phase == phase.name)
                .collect::<Vec<_>>();
            points.iter().map(|point| point.power_w).sum::<f64>() / points.len().max(1) as f64
        };
        let base_power = mean(baseline);
        if (mean(candidate) - base_power).abs() > base_power.abs().max(10.0) * 0.1 {
            return Err("power_trajectory_not_aligned_retest_required".into());
        }
    }
    for (channel, enabled, label) in [
        (
            0,
            request.trajectory.iter().any(|phase| phase.cpu_percent > 0),
            "cpu",
        ),
        (
            1,
            request.trajectory.iter().any(|phase| phase.gpu_percent > 0),
            "gpu",
        ),
    ] {
        if !enabled {
            continue;
        }
        let power = |trial: &Trial, phase: &str| {
            trial
                .samples
                .iter()
                .filter(|point| point.phase == phase)
                .filter_map(|point| point.source_powers_w[channel])
                .sum::<f64>()
                / trial
                    .samples
                    .iter()
                    .filter(|point| {
                        point.phase == phase && point.source_powers_w[channel].is_some()
                    })
                    .count()
                    .max(1) as f64
        };
        let idle = request.trajectory.first().unwrap();
        for phase in request
            .trajectory
            .iter()
            .filter(|phase| [phase.cpu_percent, phase.gpu_percent][channel] > 0)
        {
            if [baseline, candidate]
                .into_iter()
                .any(|trial| power(trial, &phase.name) <= power(trial, &idle.name) + 1.0)
            {
                return Err(format!(
                    "load_power_response_missing:{label}:{}",
                    phase.name
                ));
            }
        }
    }
    let idle = request.trajectory.first().unwrap();
    let idle_power = baseline
        .samples
        .iter()
        .filter(|point| point.phase == idle.name)
        .map(|point| point.power_w)
        .sum::<f64>()
        / baseline
            .samples
            .iter()
            .filter(|point| point.phase == idle.name)
            .count()
            .max(1) as f64;
    if baseline
        .samples
        .iter()
        .filter(|point| {
            request.trajectory.iter().any(|phase| {
                phase.name == point.phase && (phase.cpu_percent > 0 || phase.gpu_percent > 0)
            })
        })
        .all(|point| point.power_w <= idle_power + 1.0)
    {
        return Err("load_power_response_missing".into());
    }
    Ok(())
}

fn wait_thermal_alignment(
    runs: &CalibrationRuns,
    initial: &Measurement,
    mut read: impl FnMut() -> Result<Measurement, String>,
) -> Result<bool, String> {
    let started = Instant::now();
    runs.update(|status| status.phase = Some("thermal_alignment".into()));
    loop {
        runs.check_cancel()?;
        let point = read()?;
        runs.check_cancel()?;
        if (point.water_c - initial.water_c).abs() <= 0.1
            && (point.ambient_c - initial.ambient_c).abs() <= 0.1
        {
            return Ok(true);
        }
        if started.elapsed() > Duration::from_secs(120) {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn curve_coverage(manifest: &Manifest, trial: &Trial) -> Result<(), String> {
    let index = match manifest.request.group {
        Group::CpuEnvelope => 0,
        Group::GpuEnvelope => 1,
        _ => return Ok(()),
    };
    let original: HeatConfig = serde_json::from_value(manifest.host_heat_configuration.clone())
        .map_err(|_| "host_heat_configuration_required")?;
    let candidate = trial
        .heat_settings
        .as_ref()
        .ok_or("host_heat_configuration_required")?;
    let temperatures = trial
        .samples
        .iter()
        .filter_map(|point| point.source_temperatures_c[index])
        .collect::<Vec<_>>();
    let minimum = temperatures.iter().copied().fold(f64::INFINITY, f64::min);
    let maximum = temperatures
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    let original = &original.settings.sources[index].temperature_curve;
    let candidate = &candidate.settings.sources[index].temperature_curve;
    let encoded = |points: &[bypass_auto::demand::TemperaturePoint]| {
        points
            .iter()
            .filter(|point| {
                f64::from(point.temperature_c) < minimum || f64::from(point.temperature_c) > maximum
            })
            .map(|point| (point.temperature_c.to_bits(), point.duty.to_bits()))
            .collect::<Vec<_>>()
    };
    if encoded(original) != encoded(candidate) {
        return Err("uncovered_temperature_range_must_keep_original_curve".into());
    }
    Ok(())
}

fn apply_thermal_decision(trials: &mut [Trial], candidate_id: &str, decision: ThermalDecision) {
    // A rejected or uncertain candidate must not be saved through a prior round.
    for raw in trials {
        if raw.valid
            && raw
                .pair
                .as_ref()
                .is_some_and(|pair| pair.candidate_id == candidate_id)
        {
            raw.eligible = decision == ThermalDecision::Eligible;
            raw.reason = match decision {
                ThermalDecision::Eligible => None,
                ThermalDecision::Rejected => Some("thermal_worse_than_paired_baseline".into()),
                ThermalDecision::Retest => Some("thermal_fluctuation_requires_retest".into()),
            };
        }
    }
}

fn update_best(status: &mut RunStatus) {
    let mut eligible = status
        .trials
        .iter()
        .filter(|trial| trial.valid && trial.eligible && trial.pair.is_none())
        .collect::<Vec<_>>();
    eligible.sort_by(|left, right| {
        scoring::ranking(left.score.as_ref().unwrap(), right.score.as_ref().unwrap())
    });
    status.best = if let Some(best) = eligible.first() {
        let reference = best.score.as_ref().unwrap();
        eligible
            .iter()
            .filter(|trial| {
                let score = trial.score.as_ref().unwrap();
                let tracking = (score.worst_tracking - reference.worst_tracking).abs()
                    <= score.tracking_spread.max(reference.tracking_spread);
                tracking
                    && ((score.fan_rpm_mean - reference.fan_rpm_mean).abs()
                        <= score.fan_spread.max(reference.fan_spread))
                    && ((score.duty_variation - reference.duty_variation).abs()
                        <= score.duty_spread.max(reference.duty_spread))
            })
            .map(|trial| trial.id.clone())
            .collect()
    } else {
        Vec::new()
    };
}

fn worker(
    io: Arc<SerialIo>,
    runs: Arc<CalibrationRuns>,
    mut manifest: Manifest,
    mut records: Records,
) {
    let clock = Instant::now();
    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(), String> {
            manifest
                .identity
                .check_running(&io.calibration_snapshot()?)?;
            if !manifest.request.group.board() {
                let acquired = wait_request(
                    &io,
                    &manifest.identity,
                    BoardAction::AcquireControl { mode: 3 },
                    Some(&runs),
                )?;
                let grant = acquired["telemetry"]["grant_id"]
                    .as_u64()
                    .filter(|value| *value != 0);
                if acquired["telemetry"]["mode"] != 3 || grant.is_none() {
                    return Err("host_auto_grant_readback_required".into());
                }
                manifest.identity.mode = 3;
                manifest.identity.grant_id = grant.unwrap() as u32;
                manifest.identity.intent_epoch = acquired["intent_epoch"]
                    .as_u64()
                    .ok_or("intent_epoch_required")?;
                manifest
                    .identity
                    .check_running(&io.calibration_snapshot()?)?;
            }
            for (index, settings) in manifest.candidates.clone().iter().enumerate() {
                let id = format!("candidate-{index}");
                let baseline_settings = Candidate {
                    tuning: manifest.baseline.clone(),
                    heat: serde_json::from_value(manifest.host_heat_configuration.clone())
                        .map_err(|_| "host_heat_configuration_invalid")?,
                };
                let mut baseline_scores = Vec::new();
                let mut candidate_scores = Vec::new();
                let mut representative = None;
                let mut decision = ThermalDecision::Retest;
                for repetition in 0..4 {
                    let baseline_id = format!("baseline-{index}-{repetition}");
                    let mut baseline = run_trial(
                        &io,
                        &runs,
                        &mut manifest,
                        &baseline_id,
                        &baseline_settings,
                        &mut records,
                        clock,
                    )?;
                    let base = baseline.score.as_mut().ok_or("baseline_score_missing")?;
                    scoring::compare_to_baseline(base, &base.clone())?;
                    records.event(
                        "round_complete",
                        &baseline_id,
                        "",
                        clock.elapsed().as_millis() as u64,
                        &baseline,
                    )?;
                    runs.update(|status| status.trials.push(baseline.clone()));
                    let initial = baseline.samples.first().ok_or("baseline_samples_missing")?;
                    let aligned_start = wait_thermal_alignment(&runs, initial, || {
                        let state = io.calibration_snapshot()?;
                        manifest.identity.check_running(&state)?;
                        measurement(&state, &manifest.request, "thermal_alignment", clock)
                    })?;
                    if !aligned_start {
                        records.event(
                            "retest_required",
                            &id,
                            "thermal_alignment",
                            clock.elapsed().as_millis() as u64,
                            &"thermal_start_not_aligned_retest_required",
                        )?;
                        continue;
                    }
                    let round_id = format!("{id}-repeat-{repetition}");
                    let mut trial = run_trial(
                        &io,
                        &runs,
                        &mut manifest,
                        &round_id,
                        settings,
                        &mut records,
                        clock,
                    )?;
                    trial.pair = Some(TrialPair {
                        candidate_id: id.clone(),
                        baseline_id: baseline_id.clone(),
                    });
                    let validation = aligned(&trial, &baseline, &manifest.request)
                        .and_then(|_| curve_coverage(&manifest, &trial));
                    if let Err(reason) = validation {
                        trial.valid = false;
                        trial.reason = Some(reason.clone());
                        records.event(
                            "round_invalid",
                            &round_id,
                            "",
                            clock.elapsed().as_millis() as u64,
                            &trial,
                        )?;
                        runs.update(|status| status.trials.push(trial));
                        continue;
                    }
                    let base = baseline.score.as_ref().ok_or("baseline_score_missing")?;
                    trial.eligible = scoring::compare_to_baseline(
                        trial.score.as_mut().ok_or("candidate_score_missing")?,
                        base,
                    )?;
                    if !trial.eligible {
                        trial.reason = Some("thermal_worse_than_paired_baseline".into());
                    }
                    baseline_scores.push(base.clone());
                    if baseline_scores.len() >= 2 {
                        let (baseline_score, baseline_eligible) =
                            scoring::repeated_comparison(&baseline_scores, &baseline_scores)?;
                        let mut baseline_trial = baseline.clone();
                        baseline_trial.id = "baseline".into();
                        baseline_trial.score = Some(baseline_score);
                        baseline_trial.eligible = baseline_eligible == ThermalDecision::Eligible;
                        if !baseline_trial.eligible {
                            baseline_trial.reason = Some("baseline_retest_uncertain".into());
                        }
                        runs.update(|status| {
                            status.trials.retain(|trial| trial.id != "baseline");
                            status.trials.push(baseline_trial);
                            update_best(status);
                        });
                    }
                    candidate_scores.push(trial.score.clone().ok_or("candidate_score_missing")?);
                    records.event(
                        "round_complete",
                        &round_id,
                        "",
                        clock.elapsed().as_millis() as u64,
                        &trial,
                    )?;
                    runs.update(|status| status.trials.push(trial.clone()));
                    if candidate_scores.len() >= 2 {
                        let (score, eligibility) =
                            scoring::repeated_comparison(&candidate_scores, &baseline_scores)?;
                        trial.id = id.clone();
                        trial.pair = None;
                        trial.reason = None;
                        trial.score = Some(score);
                        representative = Some(trial);
                        decision = eligibility;
                        runs.update(|status| {
                            apply_thermal_decision(&mut status.trials, &id, decision)
                        });
                        if decision != ThermalDecision::Retest {
                            break;
                        }
                    }
                }
                if let Some(mut trial) = representative.take() {
                    if decision != ThermalDecision::Retest {
                        trial.eligible = decision == ThermalDecision::Eligible;
                        if !trial.eligible {
                            trial.reason = Some("thermal_worse_than_paired_baseline".into());
                        }
                        records.event(
                            "candidate_comparison",
                            &id,
                            "",
                            clock.elapsed().as_millis() as u64,
                            &trial,
                        )?;
                        runs.update(|status| {
                            status.trials.push(trial);
                            status.compared += 1;
                            update_best(status);
                        });
                    } else {
                        trial.valid = false;
                        trial.reason = Some("thermal_fluctuation_requires_retest".into());
                        records.event(
                            "retest_required",
                            &id,
                            "thermal_comparison",
                            clock.elapsed().as_millis() as u64,
                            &trial,
                        )?;
                        runs.update(|status| status.trials.push(trial));
                    }
                } else {
                    records.event(
                        "candidate_invalid",
                        &id,
                        "",
                        clock.elapsed().as_millis() as u64,
                        &"no_valid_paired_trial",
                    )?;
                }
            }
            Ok(())
        }))
        .unwrap_or_else(|_| Err("calibration_worker_panicked".into()));
    let cleanup_identity = io.abort_calibration(&manifest.identity);
    let rollback = cleanup_identity.and_then(|mut cleanup_identity| {
        rollback_experiment(&io, &manifest, &mut cleanup_identity)
    });
    let _ = io.end_calibration(manifest.identity.experiment_token);
    let rollback = rollback
        .or_else(|error| verified_rollback(&manifest, &io.calibration_snapshot()?).ok_or(error));
    runs.update(|status| {
        status.rollback = Some(
            rollback.unwrap_or_else(|error| format!("pending_reconnect_verification:{error}")),
        );
        match result {
            Ok(()) if status.compared == status.total => {
                status.state = "completed".into();
                status.reason = Some("registered_candidate_set_fully_compared".into());
            }
            Ok(()) => {
                status.state = "interrupted".into();
                status.reason = Some("finite_candidate_coverage_incomplete".into());
            }
            Err(ref error) if error == "manual_stop" => {
                status.state = "stopped".into();
                status.reason = Some(error.clone());
            }
            Err(error) => {
                status.state = "interrupted".into();
                status.reason = Some(error);
            }
        }
        status.phase = None;
    });
    let status = runs.status();
    let _ = records.event(
        "experiment_end",
        "",
        "",
        clock.elapsed().as_millis() as u64,
        &status,
    );
    if let Err(error) = records.result(&status) {
        runs.update(|status| status.reason = Some(format!("result_write_failed:{error}")));
    }
}

fn rollback_experiment(
    io: &SerialIo,
    manifest: &Manifest,
    cleanup_identity: &mut Identity,
) -> Result<String, String> {
    if manifest.request.group.board() {
        wait_request(
            io,
            cleanup_identity,
            BoardAction::SetTuning {
                operation: TuneAction::Cancel,
                revision: manifest.identity.revision,
                settings: None,
            },
            None,
        )?;
        let restored = io.calibration_snapshot()?;
        cleanup_identity.check_cleanup(&restored)?;
        if restored["tuning"]["trial"] != false
            || restored["tuning"]["effective"]
                != serde_json::to_value(&manifest.baseline).map_err(|error| error.to_string())?
        {
            return Err("rollback_readback_mismatch".into());
        }
        return Ok("confirmed_original_tuning_restored".into());
    }

    let original: Option<HeatConfig> =
        serde_json::from_value(manifest.host_heat_configuration.clone())
            .map_err(|_| "host_heat_configuration_invalid")?;
    let state = io.calibration_snapshot()?;
    cleanup_identity.check_cleanup(&state)?;
    let current: Option<HeatConfig> = serde_json::from_value(state["heat_config"].clone())
        .map_err(|_| "host_heat_configuration_invalid")?;
    if current != manifest.current_heat {
        return Err("calibration_configuration_ownership_lost".into());
    }
    let epoch = io.restore_calibration_heat(cleanup_identity, &current, original)?;
    cleanup_identity.intent_epoch = epoch;
    let released = wait_request(io, cleanup_identity, BoardAction::ReleaseControl, None)?;
    if released["heat_config"] != manifest.host_heat_configuration
        || released["telemetry"]["mode"] != 0
    {
        return Err("rollback_readback_mismatch".into());
    }
    Ok("confirmed_original_host_configuration_restored".into())
}

fn verified_rollback(manifest: &Manifest, board: &Value) -> Option<String> {
    if board["device_id"].as_str() != Some(&manifest.identity.device_id)
        || board["session_open"] != true
        || board["telemetry"]["config_revision"] != manifest.identity.revision
        || board["telemetry_age_ms"]
            .as_u64()
            .is_none_or(|age| age > 500)
    {
        return None;
    }
    if manifest.request.group.board() {
        let tuning = &board["tuning"];
        let baseline = serde_json::to_value(&manifest.baseline).ok()?;
        return (board["tuning_age_ms"]
            .as_u64()
            .is_some_and(|age| age <= 1500)
            && tuning["revision"] == manifest.identity.revision
            && tuning["trial"] == false
            && tuning["effective"] == baseline)
            .then(|| "confirmed_original_tuning_restored".into());
    }
    if board["telemetry"]["mode"] != 0 || board["telemetry"]["grant_id"] != 0 {
        return None;
    }
    if board["heat_config"] == manifest.host_heat_configuration {
        return Some("confirmed_original_host_configuration_restored".into());
    }
    (board["protocol_session"].as_str() != Some(&manifest.identity.session)
        && board["heat_config"].is_null())
    .then(|| "temporary_host_configuration_discarded".into())
}

#[tauri::command]
pub fn calibration_status(
    runs: State<'_, Arc<CalibrationRuns>>,
    app: State<'_, Arc<AppState>>,
) -> Value {
    let board = app
        .serial_io
        .as_ref()
        .ok_or_else(|| "serial_engine_required".to_string())
        .and_then(|io| io.calibration_snapshot());
    let gpu_adapters = crate::calibration_gpu::enumerate().unwrap_or_default();
    match board {
        Ok(board) => {
            if let Some(run) = runs.run.lock().unwrap().as_mut() {
                if run
                    .status
                    .rollback
                    .as_deref()
                    .is_some_and(|rollback| rollback.starts_with("pending_reconnect_verification:"))
                {
                    if let Some(confirmed) = verified_rollback(&run.manifest, &board) {
                        run.status.rollback = Some(confirmed);
                    }
                }
            }
            let status = runs.status();
            let mut authorized = board.clone();
            authorized["write_enabled"] = json!(true);
            let availability = check_calibration_ready(&authorized);
            json!({"run":status,"available":availability.is_ok(),"reason":availability.err(),"board":board,"gpu_adapters":gpu_adapters})
        }
        Err(reason) => {
            let status = runs.status();
            json!({"run":status,"available":false,"reason":reason,"board":null,"gpu_adapters":gpu_adapters})
        }
    }
}

#[tauri::command]
pub fn start_calibration(
    runs: State<'_, Arc<CalibrationRuns>>,
    app: State<'_, Arc<AppState>>,
    request: RunRequest,
    context: crate::board::BoardRequestContext,
) -> Result<RunStatus, String> {
    let mut worker_slot = runs.worker.lock().map_err(|_| "calibration_worker_lock")?;
    if worker_slot
        .as_ref()
        .is_some_and(|worker| !worker.is_finished())
    {
        return Err("calibration_already_running".into());
    }
    if let Some(worker) = worker_slot.take() {
        let _ = worker.join();
    }
    let io = Arc::clone(app.serial_io.as_ref().ok_or("serial_engine_required")?);
    let mut manifest = prepare(request, &io.calibration_confirmed_snapshot(&context)?)?;
    let mut slot = runs.run.lock().map_err(|_| "calibration_lock")?;
    if slot
        .as_ref()
        .is_some_and(|run| run.status.state == "running")
    {
        return Err("calibration_already_running".into());
    }
    let begun = io.begin_calibration(&context, &manifest.identity)?;
    manifest.identity.experiment_token = begun["experiment_token"]
        .as_u64()
        .ok_or("experiment_token_required")?;
    manifest.identity.intent_epoch = begun["intent_epoch"]
        .as_u64()
        .ok_or("intent_epoch_required")?;
    let records = match Records::create(&manifest) {
        Ok(records) => records,
        Err(error) => {
            let _ = io.end_calibration(manifest.identity.experiment_token);
            return Err(error);
        }
    };
    let status = RunStatus {
        state: "running".into(),
        experiment_id: Some(manifest.experiment_id.clone()),
        save_target: Some(SaveTarget {
            device_id: manifest.identity.device_id.clone(),
            protocol_session: manifest.identity.session.clone(),
            config_revision: manifest.identity.revision,
        }),
        total: manifest.candidates.len(),
        artifact_dir: Some(records.directory.to_string_lossy().into()),
        ..RunStatus::default()
    };
    *slot = Some(RunData {
        status: status.clone(),
        manifest: manifest.clone(),
    });
    runs.cancel.store(false, Ordering::SeqCst);
    let worker_runs = Arc::clone(&runs);
    *worker_slot = Some(std::thread::spawn(move || {
        worker(io, worker_runs, manifest, records)
    }));
    Ok(status)
}

#[tauri::command]
pub fn stop_calibration(
    runs: State<'_, Arc<CalibrationRuns>>,
    app: State<'_, Arc<AppState>>,
) -> RunStatus {
    runs.cancel.store(true, Ordering::SeqCst);
    let _ = app;
    runs.status()
}

fn trial_has_full_trajectory(trial: &Trial, phases: &[String]) -> bool {
    trial.valid
        && trial.score.is_some()
        && phases.iter().all(|phase| {
            let points = trial
                .samples
                .iter()
                .filter(|sample| &sample.phase == phase)
                .collect::<Vec<_>>();
            points.len() >= 2
                && points
                    .windows(2)
                    .all(|pair| pair[1].monotonic_ms > pair[0].monotonic_ms)
        })
}

fn saveable_trial(status: &RunStatus, trial_id: &str, phases: &[String]) -> bool {
    let Some(trial) = status.trials.iter().find(|trial| trial.id == trial_id) else {
        return false;
    };
    if !trial.eligible || !trial_has_full_trajectory(trial, phases) {
        return false;
    }
    if status.state == "completed" {
        return trial.pair.is_none() && trial_id.starts_with("candidate-");
    }
    if !matches!(status.state.as_str(), "stopped" | "interrupted") {
        return false;
    }
    let Some(pair) = &trial.pair else {
        return false;
    };
    status
        .trials
        .iter()
        .find(|baseline| baseline.id == pair.baseline_id)
        .is_some_and(|baseline| trial_has_full_trajectory(baseline, phases))
}

fn mark_saved(status: &mut RunStatus) -> RunStatus {
    status.saved = true;
    status.clone()
}

#[cfg(test)]
mod save_result_tests {
    use super::*;
    use scoring::tests::measured;

    #[test]
    fn alignment_propagates_stop_and_sensor_failures_instead_of_retrying() {
        let runs = CalibrationRuns::default();
        let initial = measured(0, 100.0, [20; 3]);
        let result = wait_thermal_alignment(&runs, &initial, || Err("heat_source_stale".into()));
        assert_eq!(result.unwrap_err(), "heat_source_stale");
        let result = wait_thermal_alignment(&runs, &initial, || {
            runs.cancel.store(true, Ordering::SeqCst);
            Ok(initial.clone())
        });
        assert_eq!(result.unwrap_err(), "manual_stop");
    }

    #[test]
    fn interrupted_round_inherits_the_temperature_decision() {
        let phases = ["load".to_owned()];
        let samples = vec![measured(0, 100.0, [20; 3]), measured(1000, 100.0, [20; 3])];
        let baseline = Trial {
            id: "baseline-0-0".into(), pair: None,
            settings: serde_json::from_value(json!({
                "gains":[1,2,3,4],"fan_target_centi_c":700,"minimum":[0,0],"maximum":[100,100],
                "rise_pct_s":[0,0],"fall_pct_s":[0,0],"flow_stop_ms":0,"water":[],
                "fan_start_duty":0,"fan_fault_duty":0,"fan_retries":0,"fan_spinup_ms":0,"fan_retry_ms":0
            })).unwrap(),
            heat_settings: None, valid: true, eligible: false, reason: None,
            score: Some(scoring::score(&samples, &phases).unwrap()), samples,
        };
        let raw = Trial {
            id: "candidate-0-repeat-0".into(),
            eligible: true,
            pair: Some(TrialPair {
                candidate_id: "candidate-0".into(),
                baseline_id: baseline.id.clone(),
            }),
            ..baseline.clone()
        };
        let mut status = RunStatus {
            state: "interrupted".into(),
            trials: vec![baseline, raw],
            ..RunStatus::default()
        };
        for decision in [
            ThermalDecision::Retest,
            ThermalDecision::Eligible,
            ThermalDecision::Rejected,
        ] {
            apply_thermal_decision(&mut status.trials, "candidate-0", decision);
            assert_eq!(
                saveable_trial(&status, "candidate-0-repeat-0", &phases),
                decision == ThermalDecision::Eligible
            );
            assert!(status.trials[1].valid);
        }
    }

    #[test]
    fn cloned_saved_status_can_be_returned_without_relocking_the_run_mutex() {
        let status = Mutex::new(RunStatus {
            state: "completed".into(),
            ..RunStatus::default()
        });
        let returned = {
            let mut status = status.lock().unwrap();
            mark_saved(&mut status)
        };
        assert!(returned.saved);
        assert!(status.try_lock().unwrap().saved);
    }
}

#[tauri::command]
pub fn save_calibration(
    runs: State<'_, Arc<CalibrationRuns>>,
    app: State<'_, Arc<AppState>>,
    experiment_id: String,
    candidate_id: String,
    context: crate::board::BoardRequestContext,
) -> Result<RunStatus, String> {
    let mut slot = runs.run.lock().map_err(|_| "calibration_lock")?;
    let run = slot.as_mut().ok_or("calibration_result_missing")?;
    if run.status.experiment_id.as_deref() != Some(experiment_id.as_str())
        || run.status.state == "running"
        || run.status.saved
    {
        return Err("calibration_result_not_ready".into());
    }
    if candidate_id == "baseline" {
        return Err("baseline_already_stored".into());
    }
    let phases = run
        .manifest
        .request
        .trajectory
        .iter()
        .map(|phase| phase.name.clone())
        .collect::<Vec<_>>();
    if !saveable_trial(&run.status, &candidate_id, &phases) {
        return Err("complete_evidence_candidate_required".into());
    }
    let candidate = run
        .status
        .trials
        .iter()
        .find(|trial| trial.id == candidate_id)
        .ok_or("complete_evidence_candidate_required")?;
    let identity = run.manifest.identity.clone();
    let settings = candidate.settings.clone();
    let heat_settings = candidate.heat_settings.clone();
    let board_group = run.manifest.request.group.board();
    let io = app.serial_io.as_ref().ok_or("serial_engine_required")?;
    io.validate_calibration_context(&identity, &context)?;
    let state = io.calibration_snapshot()?;
    identity.check_identity(&state)?;
    check_save_state(&state)?;
    if board_group {
        let receipt = io.submit_calibration_save(&context, &identity, settings.clone())?;
        let state = wait_receipt(io, &identity, receipt)?;
        if state["tuning"]["stored"] != serde_json::to_value(settings).map_err(|e| e.to_string())? {
            return Err("saved_tuning_readback_mismatch".into());
        }
    } else {
        io.save_calibration_heat_preset(
            &context,
            &identity,
            heat_settings.ok_or("host_heat_configuration_required")?,
        )?;
    }
    Ok(mark_saved(&mut run.status))
}

pub(crate) fn check_save_state(state: &Value) -> Result<(), String> {
    let t = &state["telemetry"];
    if state["write_enabled"] != true {
        return Err("write_not_authorized".into());
    }
    if state["telemetry_age_ms"]
        .as_u64()
        .is_none_or(|age| age > 500)
        || t["output_state"] != 2
        || t["switch_drives"] != 0
        || t["applied_duty"] != json!([0, 0, 0])
    {
        return Err("explicit_all_stop_required".into());
    }
    Ok(())
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
