//! Calibration persistence and the one API the host-auto backend reads (M4-S3).
//!
//! **What this owns.** The operator's parameter calibration ([`AutoParams`]) and sensor
//! calibration ([`SensorCalibration`]) are product settings, not display preferences: they are
//! stored in the `calibration` section of `config.json` beside the host executable. A missing
//! section can import the previous `auto-params.json`. Calibration is **not** in
//! the WebView's localStorage and the lifecycle state (`auto.active` / `armed` / `released`)
//! is never written here (D5).
//!
//! **The file.** `version` is required and must be `1`; `params` and `sensors` carry every
//! field with `deny_unknown_fields`. A missing, unreadable, unparseable, wrong-version,
//! unknown-field or out-of-range file falls back to the **whole** factory calibration and
//! reports a visible [`LoadNotice`]; the good half of a bad file is never applied. A save is
//! temp-file + rename (observable failure returned verbatim, never a silent fallback). Saving
//! the factory calibration, or [`CalibrationStore::reset_factory`], **removes** the file — the
//! plan's "reset = delete the file + factory defaults", and the same shape M3 used for the
//! feed denominator. A restart then sees the clean identity calibration, not a file that
//! claims someone saved the defaults.
//!
//! **The API.** [`CalibrationStore::host_auto`] answers one [`HostAutoCalibration`]: the parameters, the
//! sensor calibration, the revision and whether the loaded file was valid. The auto backend
//! (S4) calls [`HostAutoCalibration::controller`] and then `step(raw_inputs, dt)`. Calibration is
//! applied inside that controller to the PI errors only; its 55 °C hot guard, the pump's raw
//! 1.0 °C delta guard and the sensor-validity override keep the raw inputs. There is **no**
//! calibration tick key: the frozen `bypass://tick` payload stays at sixteen top-level keys, and
//! the snapshot is exposed through `engine_mode.calibration` and the `set_host_auto` reply.
//! There is no separate `get_calibration` command either.
//!
//! The module is compiled by the GUI binary (S4 added `mod calibration;`); the standalone
//! `tests/calibration_store.rs` harness keeps driving the exact file via `#[path]`, so the
//! production source is the one under test rather than a copy. The `dead_code` allowance covers
//! the store's public API that only the command surface and auto backend consume.

#![allow(dead_code)]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use bypass_auto::{
    AutoController, AutoParams, AutoSettings, SensorCalibration, ValidationErrors,
};
use serde::{Deserialize, Serialize};

/// File name inside the app-data directory. The feed denominator uses its own
/// `feed-params.json` in the same directory; the two files never share a name.
pub const CONFIG_FILE: &str = "auto-params.json";

/// The one schema this build reads and writes. A bump needs a migration; an unknown version is
/// a whole-file rejection, not a best-effort parse.
pub const SCHEMA_VERSION: u32 = 1;

/// Environment override for the auto-params directory. Taken **as** the directory (no
/// identifier appended), matching `BYPASS_FEED_CONFIG_DIR`; tests and portable runs point it at
/// a scratch directory. When unset, the feed-resolution order is reused so both files land in
/// `%APPDATA%\com.bypass.host.production`.
pub const CONFIG_DIR_ENV: &str = "BYPASS_AUTO_CONFIG_DIR";

/// The tunable parameters as they appear on disk and in the `set_host_auto` arguments.
///
/// `deny_unknown_fields` is load-bearing: a file with a key this build does not know is a file
/// this build must not half-understand.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoParamsDto {
    /// Fan proportional gain [% per °C].
    pub fan_kp: f32,
    /// Fan integral gain [% per °C per second].
    pub fan_ki_per_s: f32,
    /// Pump proportional gain [% per °C].
    pub pump_kp: f32,
    /// Pump integral gain [% per °C per second].
    pub pump_ki_per_s: f32,
    /// Fan setpoint `t_out - t_amb` [°C].
    pub approach_target_c: f32,
    /// Pump setpoint `t_in - t_out` [°C].
    pub delta_rad_target_c: f32,
    /// Fan dead band [°C].
    pub fan_deadband_c: f32,
    /// Pump dead band [°C].
    pub pump_deadband_c: f32,
    /// Pump output floor [%].
    pub pump_min_pct: f32,
}

impl From<AutoParams> for AutoParamsDto {
    fn from(params: AutoParams) -> Self {
        Self {
            fan_kp: params.fan_kp,
            fan_ki_per_s: params.fan_ki_per_s,
            pump_kp: params.pump_kp,
            pump_ki_per_s: params.pump_ki_per_s,
            approach_target_c: params.approach_target_c,
            delta_rad_target_c: params.delta_rad_target_c,
            fan_deadband_c: params.fan_deadband_c,
            pump_deadband_c: params.pump_deadband_c,
            pump_min_pct: params.pump_min_pct,
        }
    }
}

impl TryFrom<AutoParamsDto> for AutoParams {
    type Error = String;

    fn try_from(dto: AutoParamsDto) -> Result<Self, Self::Error> {
        let params = AutoParams {
            fan_kp: dto.fan_kp,
            fan_ki_per_s: dto.fan_ki_per_s,
            pump_kp: dto.pump_kp,
            pump_ki_per_s: dto.pump_ki_per_s,
            approach_target_c: dto.approach_target_c,
            delta_rad_target_c: dto.delta_rad_target_c,
            fan_deadband_c: dto.fan_deadband_c,
            pump_deadband_c: dto.pump_deadband_c,
            pump_min_pct: dto.pump_min_pct,
        };
        params.validate().map_err(|errors| errors.to_string())?;
        Ok(params)
    }
}

/// The sensor calibration as it appears on disk and in the `set_host_auto` arguments.
///
/// There is deliberately no current or RPM field: the firmware's 5 A trip reads the raw INA219
/// register and a host offset could hide it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SensorCalibrationDto {
    /// Water-inlet offset [°C], -5.0..=5.0 in 0.1 steps.
    pub t_in_offset_c: f32,
    /// Water-outlet offset [°C].
    pub t_out_offset_c: f32,
    /// Ambient offset [°C].
    pub t_amb_offset_c: f32,
    /// Flow pulse constant [pulses per litre], 100..=2000 in 10 p/L steps.
    pub flow_k_ppl: u16,
}

impl From<SensorCalibration> for SensorCalibrationDto {
    fn from(sensors: SensorCalibration) -> Self {
        Self {
            t_in_offset_c: sensors.t_in_offset_c,
            t_out_offset_c: sensors.t_out_offset_c,
            t_amb_offset_c: sensors.t_amb_offset_c,
            flow_k_ppl: sensors.flow_k_ppl,
        }
    }
}

impl TryFrom<SensorCalibrationDto> for SensorCalibration {
    type Error = String;

    fn try_from(dto: SensorCalibrationDto) -> Result<Self, Self::Error> {
        let sensors = SensorCalibration {
            t_in_offset_c: dto.t_in_offset_c,
            t_out_offset_c: dto.t_out_offset_c,
            t_amb_offset_c: dto.t_amb_offset_c,
            flow_k_ppl: dto.flow_k_ppl,
        };
        sensors.validate().map_err(|errors| errors.to_string())?;
        Ok(sensors)
    }
}

/// The on-disk shape. Every field is required; `deny_unknown_fields` makes "a file that
/// half-parses is a file that did not parse" structural.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileV1 {
    version: u32,
    params: AutoParamsDto,
    sensors: SensorCalibrationDto,
}

impl From<&AutoSettings> for FileV1 {
    fn from(settings: &AutoSettings) -> Self {
        Self {
            version: SCHEMA_VERSION,
            params: settings.params.into(),
            sensors: settings.sensors.into(),
        }
    }
}

/// Why the last load did not answer a real, valid file. `Missing` is the clean first run;
/// `Invalid` is the visible fallback the plan requires; `FactoryReset` is the state right after
/// an explicit reset or a save of the factory values (the file is deleted).
#[derive(Clone, Debug, PartialEq)]
pub enum LoadNotice {
    /// No file exists yet: identity calibration, nothing to recover.
    Missing,
    /// The file existed but could not be used; the whole factory calibration replaced it.
    Invalid(String),
    /// The operator (or a factory-valued save) removed the file.
    FactoryReset,
    PortableMissing,
    PortableInvalid(String),
    PortableReset,
}

impl LoadNotice {
    /// The sentence the settings page shows. Kept here so Rust tests pin the exact wording.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Missing => format!("未找到 {CONFIG_FILE}，使用出厂标定（恒等校准）。"),
            Self::Invalid(reason) => format!(
                "{CONFIG_FILE} 无法使用（{reason}）；已整体退回出厂标定，未部分应用。"
            ),
            Self::FactoryReset => format!("已恢复出厂标定并删除 {CONFIG_FILE}。"),
            Self::PortableMissing => "config.json 尚无校准设置，使用出厂标定。".into(),
            Self::PortableInvalid(reason) => format!("无法使用已保存的校准（{reason}），使用出厂标定。"),
            Self::PortableReset => "已在 config.json 中恢复出厂标定。".into(),
        }
    }

    /// A load that lost data is a problem; a first run and a completed reset are not.
    #[must_use]
    pub const fn is_problem(&self) -> bool {
        matches!(self, Self::Invalid(_) | Self::PortableInvalid(_))
    }
}

#[derive(Clone, Debug)]
enum Health {
    Loaded,
    Missing,
    Invalid(String),
    FactoryReset,
}

impl Health {
    fn notice(&self, portable: bool) -> Option<LoadNotice> {
        if portable {
            return match self {
                Self::Loaded => None,
                Self::Missing => Some(LoadNotice::PortableMissing),
                Self::Invalid(reason) => Some(LoadNotice::PortableInvalid(reason.clone())),
                Self::FactoryReset => Some(LoadNotice::PortableReset),
            };
        }
        match self {
            Self::Loaded => None,
            Self::Missing => Some(LoadNotice::Missing),
            Self::Invalid(reason) => Some(LoadNotice::Invalid(reason.clone())),
            Self::FactoryReset => Some(LoadNotice::FactoryReset),
        }
    }

    fn valid(&self) -> bool {
        !matches!(self, Self::Invalid(_))
    }
}

/// One consistent read of the calibration store: exactly what the auto backend needs, plus the
/// provenance the settings page and the tick key report.
#[derive(Clone, Debug, PartialEq)]
pub struct HostAutoCalibration {
    /// Validated parameters (factory values when the operator never saved a file).
    pub params: AutoParams,
    /// Validated sensor calibration (identity when never saved).
    pub sensors: SensorCalibration,
    /// Increments on every accepted change in this process. Log events cite this number.
    pub revision: u64,
    /// `false` only when the last load rejected a file and fell back to factory values.
    pub valid: bool,
    /// The visible fallback reason, if any.
    pub notice: Option<LoadNotice>,
}

impl HostAutoCalibration {
    /// The two halves in the form [`AutoController::with_settings`] takes.
    #[must_use]
    pub fn auto_settings(&self) -> AutoSettings {
        AutoSettings {
            params: self.params,
            sensors: self.sensors,
        }
    }

    /// **The API S4 calls.** A fresh controller at the cold-start state with the current
    /// calibration baked in; `step(raw_inputs, dt_s)` then applies the offsets to the PI errors
    /// while the hot guard and validity override read the raw inputs.
    #[must_use]
    pub fn controller(&self) -> AutoController {
        AutoController::with_settings(&self.auto_settings())
    }

    /// The settings-page projection, including the parameter values (the 18th tick key only
    /// carries the sensor half).
    #[must_use]
    pub fn snapshot(&self) -> CalibrationSnapshot {
        CalibrationSnapshot {
            revision: self.revision,
            valid: self.valid,
            notice: self.notice.as_ref().map(LoadNotice::message),
            params: self.params.into(),
            sensors: self.sensors.into(),
        }
    }

    /// The plan's sensor-only projection, kept for a future read surface. It is deliberately
    /// **not** wired into `bypass://tick`: the frozen payload has sixteen top-level keys, and the
    /// frontend reads calibration from `engine_mode` and the `set_host_auto` reply instead.
    /// `dirty` is always `false` here because this store never holds unsaved values (§F of the
    /// plan is one atomic save; the UI's form state is not backend state).
    #[must_use]
    pub fn calibration_dto(&self) -> CalibrationDto {
        CalibrationDto {
            revision: self.revision,
            t_in_offset: self.sensors.t_in_offset_c,
            t_out_offset: self.sensors.t_out_offset_c,
            t_amb_offset: self.sensors.t_amb_offset_c,
            flow_k: self.sensors.flow_k_ppl,
            valid: self.valid,
            dirty: false,
        }
    }
}

/// `engine_mode`'s appended calibration object (append-only; no key is removed).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalibrationSnapshot {
    /// Store revision.
    pub revision: u64,
    /// `false` when the file was rejected and factory values are in force.
    pub valid: bool,
    /// The load fallback sentence, or `null` when the file loaded cleanly.
    pub notice: Option<String>,
    /// The tunable auto parameters.
    pub params: AutoParamsDto,
    /// The sensor calibration.
    pub sensors: SensorCalibrationDto,
}

/// The plan's sensor-only calibration projection. **Not** a `bypass://tick` key — the frozen
/// payload has sixteen top-level keys; this shape is available only from the store.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalibrationDto {
    /// Store revision.
    pub revision: u64,
    /// Water-inlet offset [°C].
    pub t_in_offset: f32,
    /// Water-outlet offset [°C].
    pub t_out_offset: f32,
    /// Ambient offset [°C].
    pub t_amb_offset: f32,
    /// Flow pulse constant [pulses per litre].
    pub flow_k: u16,
    /// Whether the loaded calibration is valid (factory identity counts as valid).
    pub valid: bool,
    /// Always `false` in this store; the settings form reports its own unsaved state.
    pub dirty: bool,
}

struct Inner {
    settings: AutoSettings,
    revision: u64,
    health: Health,
}

/// The process-wide calibration store. One instance is shared by the command surface and the
/// auto backend; all reads clone a [`HostAutoCalibration`], so no lock is held while stepping a loop.
pub struct CalibrationStore {
    inner: RwLock<Inner>,
    persist: bool,
    dir: Option<PathBuf>,
    program_config: bool,
}

impl std::fmt::Debug for CalibrationStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        formatter
            .debug_struct("CalibrationStore")
            .field("settings", &inner.settings)
            .field("revision", &inner.revision)
            .field("health", &inner.health)
            .field("persist", &self.persist)
            .field("dir", &self.dir)
            .finish()
    }
}

impl CalibrationStore {
    /// Load the portable configuration, falling back to the old file for unmigrated settings.
    #[must_use]
    pub fn production() -> Self {
        let dir = crate::program_files::config_dir();
        let (settings, health) = match crate::program_files::read_section(dir.as_deref(), "calibration") {
            Ok(Some(serde_json::Value::Null)) => (AutoSettings::factory(), Health::FactoryReset),
            Ok(Some(value)) => calibration_result(parse_file(&value.to_string())),
            Ok(None) => {
                let (settings, health) = load_settings(legacy_config_dir().as_deref());
                if matches!(health, Health::Loaded) {
                    if let Ok(value) = serde_json::to_value(FileV1::from(&settings)) {
                        let _ = crate::program_files::import_section(dir.as_deref(), "calibration", value);
                    }
                }
                (settings, health)
            }
            Err(error) => (AutoSettings::factory(), Health::Invalid(error)),
        };
        Self {
            inner: RwLock::new(Inner { settings, revision: 0, health }),
            persist: true,
            dir,
            program_config: true,
        }
    }

    /// Load from an explicit directory and persist there. Used by tests and by a portable
    /// run whose directory is stated instead of resolved.
    #[must_use]
    pub fn in_dir(dir: PathBuf) -> Self {
        Self::from_dir(Some(dir), true)
    }

    /// A memory-only store: no read, no write, no filesystem. Test-built engines and direct
    /// constructors get this shape so a unit test never touches the operator's file.
    #[must_use]
    pub fn memory() -> Self {
        Self::from_dir(None, false)
    }

    fn from_dir(dir: Option<PathBuf>, persist: bool) -> Self {
        let (settings, health) = load_settings(dir.as_deref());
        Self {
            inner: RwLock::new(Inner {
                settings,
                revision: 0,
                health,
            }),
            persist,
            dir,
            program_config: false,
        }
    }

    /// The one read S4 uses. Cheap clone; no lock outlives the call.
    #[must_use]
    pub fn host_auto(&self) -> HostAutoCalibration {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        host_auto_of(&inner, self.program_config)
    }

    /// The current revision without cloning the settings.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .revision
    }

    /// Whether this store owns a file at all.
    #[must_use]
    pub const fn is_persistent(&self) -> bool {
        self.persist
    }

    /// The directory the store writes to, when it has one.
    #[must_use]
    pub fn directory(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Validate, persist, then swap — in that order. An invalid request or a failed save leaves
    /// the in-memory calibration and the revision untouched and returns the reason verbatim.
    ///
    /// Saving the factory calibration deletes `auto-params.json` (reset-to-factory); it never
    /// writes a file that says "the defaults".
    pub fn update(
        &self,
        params: AutoParams,
        sensors: SensorCalibration,
    ) -> Result<HostAutoCalibration, String> {
        let settings = AutoSettings { params, sensors };
        settings.validate().map_err(display_errors)?;
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        self.persist_locked(&settings)?;
        inner.settings = settings;
        inner.revision = inner.revision.saturating_add(1);
        inner.health = if settings.is_factory() {
            Health::FactoryReset
        } else {
            Health::Loaded
        };
        Ok(host_auto_of(&inner, self.program_config))
    }

    /// Delete the file and restore the factory calibration. A save failure leaves both the file
    /// and the in-memory state untouched.
    pub fn reset_factory(&self) -> Result<HostAutoCalibration, String> {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let factory = AutoSettings::factory();
        self.persist_locked(&factory)?;
        inner.settings = factory;
        inner.revision = inner.revision.saturating_add(1);
        inner.health = Health::FactoryReset;
        Ok(host_auto_of(&inner, self.program_config))
    }

    /// The save half. `is_factory` means "remove the file"; everything else is validated and
    /// written atomically. A memory-only store accepts without touching the disk.
    fn persist_locked(&self, settings: &AutoSettings) -> Result<(), String> {
        if !self.persist {
            return Ok(());
        }
        if self.program_config {
            let value = if settings.is_factory() {
                serde_json::Value::Null
            } else {
                serde_json::to_value(FileV1::from(settings)).map_err(|error| error.to_string())?
            };
            return crate::program_files::write_section(self.dir.as_deref(), "calibration", value);
        }
        let dir = self.dir.as_ref().ok_or_else(|| {
            format!(
                "没有标定目录：{CONFIG_DIR_ENV} 与 APPDATA 都未设置；拒绝静默跳过保存（{CONFIG_FILE}）"
            )
        })?;
        let path = dir.join(CONFIG_FILE);
        if settings.is_factory() {
            let _lock = match bypass_feed::persist::lock_config_file(&path) {
                Ok(lock) => lock,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error.to_string()),
            };
            return bypass_feed::persist::remove_if_exists(&path).map_err(|error| error.to_string());
        }
        fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        let body = serde_json::to_string_pretty(&FileV1::from(settings))
            .map_err(|error| error.to_string())?;
        let _lock = bypass_feed::persist::lock_config_file(&path)
            .map_err(|error| error.to_string())?;
        write_atomically(&path, &body).map_err(|error| error.to_string())
    }
}

fn host_auto_of(inner: &Inner, portable: bool) -> HostAutoCalibration {
    HostAutoCalibration {
        params: inner.settings.params,
        sensors: inner.settings.sensors,
        revision: inner.revision,
        valid: inner.health.valid(),
        notice: inner.health.notice(portable),
    }
}

fn display_errors(errors: ValidationErrors) -> String {
    errors.to_string()
}

/// Read + validate. Every failing branch answers the **whole** factory calibration, with the
/// reason kept for the notice.
fn load_settings(dir: Option<&Path>) -> (AutoSettings, Health) {
    let Some(dir) = dir else {
        return (AutoSettings::factory(), Health::Missing);
    };
    let path = dir.join(CONFIG_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return (AutoSettings::factory(), Health::Missing);
        }
        Err(error) => {
            return (
                AutoSettings::factory(),
                Health::Invalid(format!("读取失败：{error}")),
            );
        }
    };
    calibration_result(parse_file(&text))
}

fn calibration_result(result: Result<AutoSettings, String>) -> (AutoSettings, Health) {
    match result {
        Ok(settings) => (settings, Health::Loaded),
        Err(reason) => (AutoSettings::factory(), Health::Invalid(reason)),
    }
}

fn parse_file(text: &str) -> Result<AutoSettings, String> {
    let file: FileV1 = serde_json::from_str(text).map_err(|error| format!("JSON：{error}"))?;
    if file.version != SCHEMA_VERSION {
        return Err(format!(
            "未知版本 {}（本机只读 {SCHEMA_VERSION}）",
            file.version
        ));
    }
    let params: AutoParams = file
        .params
        .try_into()
        .map_err(|reason: String| format!("参数：{reason}"))?;
    let sensors: SensorCalibration = file
        .sensors
        .try_into()
        .map_err(|reason: String| format!("传感器：{reason}"))?;
    Ok(AutoSettings { params, sensors })
}

/// The caller holds the config lock while staging and renaming the complete calibration.
/// A failed rename removes the temporary file.
fn write_atomically(path: &Path, body: &str) -> io::Result<()> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, body)?;
    match fs::rename(&temporary, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            Err(error)
        }
    }
}

/// Directory resolution, split out so precedence is testable without mutating the process
/// environment: `BYPASS_AUTO_CONFIG_DIR`, else the feed order (`BYPASS_FEED_CONFIG_DIR`, then
/// `%APPDATA%\com.bypass.host.production`).
#[must_use]
pub fn resolve_config_dir(
    auto_env: Option<PathBuf>,
    feed_env: Option<PathBuf>,
    appdata: Option<PathBuf>,
) -> Option<PathBuf> {
    auto_env.or_else(|| bypass_feed::persist::resolve_config_dir(feed_env, appdata))
}

/// Location of the previous calibration file, consulted only during migration.
#[must_use]
fn legacy_config_dir() -> Option<PathBuf> {
    resolve_config_dir(
        std::env::var_os(CONFIG_DIR_ENV).map(PathBuf::from),
        std::env::var_os(bypass_feed::persist::CONFIG_DIR_ENV).map(PathBuf::from),
        std::env::var_os("APPDATA").map(PathBuf::from),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bypass_auto::{AutoInputs, Duties};
    use std::sync::Barrier;
    use std::thread;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/bypass-gui-tests")
            .join("m4s3")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn tuned() -> (AutoParams, SensorCalibration) {
        (
            AutoParams {
                fan_kp: 7.5,
                fan_ki_per_s: 0.8,
                pump_kp: 12.0,
                pump_ki_per_s: 1.2,
                approach_target_c: 7.0,
                delta_rad_target_c: 4.0,
                fan_deadband_c: 0.4,
                pump_deadband_c: 0.6,
                pump_min_pct: 35.0,
            },
            SensorCalibration {
                t_in_offset_c: 0.5,
                t_out_offset_c: -0.5,
                t_amb_offset_c: 0.1,
                flow_k_ppl: 460,
            },
        )
    }

    fn file_text(dir: &Path) -> String {
        fs::read_to_string(dir.join(CONFIG_FILE)).expect("the store wrote no file")
    }

    #[test]
    fn a_missing_file_answers_the_identity_calibration_and_says_it_is_missing() {
        let dir = scratch_dir("missing");
        let store = CalibrationStore::in_dir(dir.clone());
        let host = store.host_auto();
        assert_eq!(host.params, AutoParams::factory());
        assert_eq!(host.sensors, SensorCalibration::identity());
        assert_eq!(host.revision, 0);
        assert!(host.valid, "the identity calibration is valid");
        let notice = host.notice.expect("a first run is stated");
        assert_eq!(notice, LoadNotice::Missing);
        assert!(notice.message().contains(CONFIG_FILE));
        assert!(!notice.is_problem(), "a first run is not a corrupt file");
        assert!(!dir.join(CONFIG_FILE).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tuned_calibration_round_trips_through_the_versioned_file() {
        let dir = scratch_dir("roundtrip");
        let (params, sensors) = tuned();
        let store = CalibrationStore::in_dir(dir.clone());
        let applied = store.update(params, sensors).expect("a valid update saves");
        assert_eq!((applied.params, applied.sensors), (params, sensors));
        assert_eq!(applied.revision, 1);
        assert!(applied.valid);
        assert_eq!(applied.notice, None);

        let raw: serde_json::Value =
            serde_json::from_str(&file_text(&dir)).expect("the file is JSON");
        assert_eq!(raw["version"], SCHEMA_VERSION);
        assert_eq!(raw["params"]["fan_kp"], 7.5);
        assert_eq!(raw["params"]["fan_ki_per_s"], 0.8);
        assert_eq!(raw["sensors"]["flow_k_ppl"], 460);
        assert!(raw.get("active").is_none(), "lifecycle state must never be written");
        assert!(raw.get("armed").is_none());
        assert!(raw.get("released").is_none());
        assert!(
            !dir.join("auto-params.tmp").exists(),
            "a temp file survived the rename"
        );

        let reloaded = CalibrationStore::in_dir(dir.clone()).host_auto();
        assert_eq!((reloaded.params, reloaded.sensors), (params, sensors));
        assert_eq!(reloaded.notice, None, "a real file is not a fallback");
        assert!(reloaded.valid);
        assert_eq!(reloaded.revision, 0, "revision is per process, not persisted");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn separate_stores_can_save_to_one_directory_concurrently() {
        let dir = scratch_dir("parallel-save");
        let (params, sensors) = tuned();
        let flow_constants = [450, 460, 470, 480, 490, 500, 510, 520];
        let ready = Barrier::new(flow_constants.len());
        thread::scope(|scope| {
            for flow_k_ppl in flow_constants {
                let dir = &dir;
                let ready = &ready;
                scope.spawn(move || {
                    let store = CalibrationStore::in_dir(dir.clone());
                    let sensors = SensorCalibration { flow_k_ppl, ..sensors };
                    ready.wait();
                    let applied = store.update(params, sensors).unwrap();
                    assert_eq!((applied.params, applied.sensors), (params, sensors));
                });
            }
        });
        let loaded = CalibrationStore::in_dir(dir.clone()).host_auto();
        assert_eq!(loaded.params, params);
        assert!(loaded.valid);
        assert_eq!(loaded.notice, None);
        assert!(flow_constants.contains(&loaded.sensors.flow_k_ppl));
        assert!(!dir.join("auto-params.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn factory_reset_and_save_serialize_across_separate_stores() {
        let dir = scratch_dir("parallel-reset");
        let (params, sensors) = tuned();
        let save = CalibrationStore::in_dir(dir.clone());
        let reset = CalibrationStore::in_dir(dir.clone());
        for _ in 0..8 {
            save.update(params, sensors).unwrap();
            let newer = SensorCalibration { flow_k_ppl: 500, ..sensors };
            let ready = Barrier::new(2);
            thread::scope(|scope| {
                scope.spawn(|| {
                    ready.wait();
                    save.update(params, newer).unwrap();
                });
                scope.spawn(|| {
                    ready.wait();
                    reset.reset_factory().unwrap();
                });
            });
            let loaded = CalibrationStore::in_dir(dir.clone()).host_auto();
            if dir.join(CONFIG_FILE).exists() {
                assert_eq!((loaded.params, loaded.sensors), (params, newer));
            } else {
                assert_eq!(loaded.params, AutoParams::factory());
                assert_eq!(loaded.sensors, SensorCalibration::identity());
            }
            assert!(loaded.valid);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_or_incomplete_file_falls_back_wholly_with_a_visible_notice() {
        let dir = scratch_dir("corrupt");
        fs::create_dir_all(&dir).expect("scratch dir");
        let (params, sensors) = tuned();
        let good = serde_json::to_string(&FileV1 {
            version: SCHEMA_VERSION,
            params: params.into(),
            sensors: sensors.into(),
        })
        .expect("serialize");
        // A whole valid file, then mutations that each must reject the whole file.
        let mut with_unknown: serde_json::Value = serde_json::from_str(&good).unwrap();
        with_unknown["params"]["hot_guard_c"] = serde_json::json!(55.0);
        let mut missing_key: serde_json::Value = serde_json::from_str(&good).unwrap();
        missing_key["sensors"]
            .as_object_mut()
            .unwrap()
            .remove("flow_k_ppl");
        let mut wrong_version: serde_json::Value = serde_json::from_str(&good).unwrap();
        wrong_version["version"] = serde_json::json!(2);
        let mut out_of_range: serde_json::Value = serde_json::from_str(&good).unwrap();
        out_of_range["params"]["fan_kp"] = serde_json::json!(99.0);
        let mut off_step: serde_json::Value = serde_json::from_str(&good).unwrap();
        off_step["sensors"]["t_in_offset_c"] = serde_json::json!(0.15);

        for (label, body) in [
            ("not json", "not json at all".to_string()),
            ("empty object", "{}".to_string()),
            ("unknown field", with_unknown.to_string()),
            ("missing field", missing_key.to_string()),
            ("wrong version", wrong_version.to_string()),
            ("out of range", out_of_range.to_string()),
            ("off step", off_step.to_string()),
            ("array", "[]".to_string()),
        ] {
            fs::write(dir.join(CONFIG_FILE), body).expect("write scratch file");
            let host = CalibrationStore::in_dir(dir.clone()).host_auto();
            assert_eq!(
                host.params,
                AutoParams::factory(),
                "{label}: a bad file leaked a field"
            );
            assert_eq!(
                host.sensors,
                SensorCalibration::identity(),
                "{label}: a bad file leaked a sensor field"
            );
            assert!(!host.valid, "{label}: a rejected file was reported valid");
            let notice = host.notice.expect("a corrupted file must be noticed");
            assert!(notice.is_problem(), "{label}: not reported as a problem");
            assert!(notice.message().contains(CONFIG_FILE), "{label}");
            assert!(
                notice.message().contains("未部分应用"),
                "{label}: the whole-file rule is not stated"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_invalid_update_is_refused_without_touching_disk_or_memory() {
        let dir = scratch_dir("invalid-update");
        let (params, sensors) = tuned();
        let store = CalibrationStore::in_dir(dir.clone());
        store.update(params, sensors).expect("baseline save");
        let before = store.host_auto();
        let text_before = file_text(&dir);

        let bad_params = AutoParams {
            fan_kp: 0.5,
            ..AutoParams::factory()
        };
        let error = store
            .update(bad_params, sensors)
            .expect_err("below-min fan_kp must be refused");
        assert!(error.contains("fan_kp"), "the refusal did not name the field: {error}");
        assert_eq!(store.host_auto(), before, "a refused update moved memory");
        assert_eq!(file_text(&dir), text_before, "a refused update moved the file");

        let bad_sensors = SensorCalibration {
            t_in_offset_c: f32::NAN,
            ..sensors
        };
        let error = store
            .update(params, bad_sensors)
            .expect_err("NaN offset must be refused");
        assert!(error.contains("t_in_offset_c"), "{error}");
        assert_eq!(store.host_auto(), before);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_save_is_returned_and_does_not_swap_the_in_memory_state() {
        let root = scratch_dir("save-failure");
        fs::create_dir_all(&root).expect("scratch dir");
        let blocker = root.join("not-a-directory");
        fs::write(&blocker, "plain file").expect("blocker");
        let store = CalibrationStore::in_dir(blocker.join("nested"));
        let (params, sensors) = tuned();
        let error = store
            .update(params, sensors)
            .expect_err("an unwritable directory must be reported");
        assert!(!error.is_empty());
        assert_eq!(store.host_auto().params, AutoParams::factory());
        assert_eq!(store.revision(), 0);
        assert!(!blocker.join("nested").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reset_deletes_the_file_and_restores_factory_values() {
        let dir = scratch_dir("reset");
        let (params, sensors) = tuned();
        let store = CalibrationStore::in_dir(dir.clone());
        store.update(params, sensors).expect("tuned save");
        let reset = store.reset_factory().expect("reset");
        assert_eq!(reset.params, AutoParams::factory());
        assert_eq!(reset.sensors, SensorCalibration::identity());
        assert_eq!(reset.notice, Some(LoadNotice::FactoryReset));
        assert!(reset.valid);
        assert_eq!(reset.revision, 2);
        assert!(!dir.join(CONFIG_FILE).exists(), "reset must delete the file");
        store.reset_factory().expect("reset with no file is not an error");
        assert_eq!(store.revision(), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_the_factory_values_removes_the_file_instead_of_writing_defaults() {
        let dir = scratch_dir("factory-save");
        let (params, sensors) = tuned();
        let store = CalibrationStore::in_dir(dir.clone());
        store.update(params, sensors).expect("tuned save");
        assert!(dir.join(CONFIG_FILE).exists());
        let applied = store
            .update(AutoParams::factory(), SensorCalibration::identity())
            .expect("factory save");
        assert_eq!(applied.notice, Some(LoadNotice::FactoryReset));
        assert!(!dir.join(CONFIG_FILE).exists(), "defaults were written as a file");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_memory_store_never_touches_the_disk() {
        let (params, sensors) = tuned();
        let store = CalibrationStore::memory();
        assert!(!store.is_persistent());
        assert_eq!(store.directory(), None);
        let applied = store.update(params, sensors).expect("memory update");
        assert_eq!((applied.params, applied.sensors), (params, sensors));
        assert_eq!(store.revision(), 1);
        store.reset_factory().expect("memory reset");
        assert_eq!(store.host_auto().params, AutoParams::factory());
    }

    #[test]
    fn host_auto_feeds_the_controller_and_keeps_the_safety_guards_raw() {
        let dir = scratch_dir("controller");
        let store = CalibrationStore::in_dir(dir.clone());
        // A -5 °C pair makes the calibrated water 50 °C at raw 55 °C; the hot guard must still
        // fire on the raw 55 and hold the preloaded 40/40/40.
        store
            .update(
                AutoParams::factory(),
                SensorCalibration {
                    t_in_offset_c: -5.0,
                    t_out_offset_c: -5.0,
                    ..SensorCalibration::identity()
                },
            )
            .expect("offset save");
        let host = store.host_auto();
        let applied = Duties::new(4_000, 4_000, 4_000);
        let mut controller = host.controller();
        controller.preload(applied);
        let out = controller.step(
            AutoInputs::new(5_500, 5_500, 5_500).with_applied(applied),
            0.02,
        );
        assert_eq!(out, applied, "calibration moved the hot guard");
        assert_eq!(host.calibration_dto().t_in_offset, -5.0);
        assert_eq!(host.calibration_dto().flow_k, 450);
        assert!(!host.calibration_dto().dirty);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_parameter_half_reaches_the_controller_too() {
        let dir = scratch_dir("params-controller");
        let store = CalibrationStore::in_dir(dir.clone());
        store
            .update(
                AutoParams {
                    pump_min_pct: 50.0,
                    ..AutoParams::factory()
                },
                SensorCalibration::identity(),
            )
            .expect("parameter save");
        let applied = Duties::new(5_000, 5_000, 0);
        let mut controller = store.host_auto().controller();
        let out = controller.step(
            AutoInputs::new(3_500, 3_500, 2_500).with_applied(applied),
            0.02,
        );
        assert_eq!(out.pump_a_x100, 5_000, "the 50 % floor was ignored");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn engine_mode_snapshot_carries_the_parameters_the_tick_key_does_not() {
        let dir = scratch_dir("snapshot");
        let (params, sensors) = tuned();
        let store = CalibrationStore::in_dir(dir.clone());
        let applied = store.update(params, sensors).expect("save");
        let snapshot = applied.snapshot();
        assert_eq!(snapshot.revision, 1);
        assert!(snapshot.valid);
        assert_eq!(snapshot.notice, None);
        assert_eq!(snapshot.params.fan_kp, 7.5);
        assert_eq!(snapshot.sensors.flow_k_ppl, 460);
        let json = serde_json::to_value(snapshot).expect("serialize");
        assert_eq!(json["params"]["pump_min_pct"], 35.0);
        assert_eq!(json["sensors"]["t_out_offset_c"], -0.5);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_auto_directory_follows_the_feed_directory_unless_overridden() {
        let appdata = PathBuf::from(r"C:\Users\operator\AppData\Roaming");
        assert_eq!(
            resolve_config_dir(None, None, Some(appdata.clone())),
            Some(appdata.join(bypass_feed::persist::APPLICATION_IDENTIFIER)),
            "the default directory must be the feed-params.json directory"
        );
        assert_eq!(
            resolve_config_dir(Some(PathBuf::from(r"D:\portable\auto")), None, Some(appdata.clone())),
            Some(PathBuf::from(r"D:\portable\auto")),
            "the auto override is taken as the directory, no identifier appended"
        );
        assert_eq!(
            resolve_config_dir(None, Some(PathBuf::from(r"D:\feed")), Some(appdata)),
            Some(PathBuf::from(r"D:\feed")),
            "the feed override keeps both files together"
        );
        // The filename itself is part of the contract.
        assert_eq!(CONFIG_FILE, "auto-params.json");
        assert_eq!(SCHEMA_VERSION, 1);
    }
}
