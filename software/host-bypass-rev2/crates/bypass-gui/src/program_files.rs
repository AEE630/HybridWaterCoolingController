//! Files distributed with, or written next to, the host executable.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Map, Value, json};

pub const CONFIG_NAME: &str = "config.json";
const VERSION: u64 = 1;

pub fn program_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(Path::to_path_buf)
}

pub fn config_dir() -> Option<PathBuf> {
    std::env::var_os(crate::calibration::CONFIG_DIR_ENV)
        .or_else(|| std::env::var_os(bypass_feed::persist::CONFIG_DIR_ENV))
        .map(PathBuf::from)
        .or_else(program_dir)
}

fn read_config(dir: &Path) -> Result<Map<String, Value>, String> {
    let text = match fs::read_to_string(dir.join(CONFIG_NAME)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Map::from_iter([("version".into(), json!(VERSION))]));
        }
        Err(error) => return Err(format!("{CONFIG_NAME}: {error}")),
    };
    let document: Map<String, Value> =
        serde_json::from_str(&text).map_err(|error| format!("{CONFIG_NAME}: {error}"))?;
    if document.get("version").and_then(Value::as_u64) != Some(VERSION) {
        return Err(format!("{CONFIG_NAME}: unsupported version"));
    }
    Ok(document)
}

pub fn read_section(dir: Option<&Path>, key: &str) -> Result<Option<Value>, String> {
    let dir = dir.ok_or("Cannot locate the program directory")?;
    Ok(read_config(dir)?.remove(key))
}

pub fn write_section(dir: Option<&Path>, key: &str, value: Value) -> Result<(), String> {
    save_section(dir, key, value, true)
}

pub fn import_section(dir: Option<&Path>, key: &str, value: Value) -> Result<(), String> {
    save_section(dir, key, value, false)
}

/// Update one device's heat preset while preserving other presets and config sections under
/// the same file lock used by the ordinary settings writers.
pub fn write_heat_preset(device_id: &str, value: Value) -> Result<(), String> {
    let dir = config_dir().ok_or("Cannot locate the program directory")?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(CONFIG_NAME);
    let _lock = bypass_feed::persist::lock_config_file(&path).map_err(|e| e.to_string())?;
    let mut document = read_config(&dir)?;
    let presets = document
        .entry("heat_presets")
        .or_insert_with(|| Value::Object(Map::new()));
    presets
        .as_object_mut()
        .ok_or("Invalid heat preset store")?
        .insert(device_id.into(), value);
    let mut staged = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(&mut staged, &document).map_err(|e| e.to_string())?;
    staged.as_file().sync_all().map_err(|e| e.to_string())?;
    staged.persist(&path).map_err(|e| e.error.to_string())?;
    Ok(())
}

#[tauri::command]
pub fn heat_preset(device_id: String, config: Option<Value>) -> Result<Value, String> {
    if device_id.len() != 16 || !device_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Invalid device identity".into());
    }
    if let Some(config) = config {
        write_heat_preset(&device_id, config)?;
    }
    Ok(read_section(config_dir().as_deref(), "heat_presets")?
        .and_then(|value| value.get(&device_id).cloned())
        .unwrap_or(Value::Null))
}

fn save_section(dir: Option<&Path>, key: &str, value: Value, replace: bool) -> Result<(), String> {
    let dir = dir.ok_or("Cannot locate the program directory")?;
    let path = dir.join(CONFIG_NAME);
    let io_error = |error| format!("{}: {error}", path.display());
    fs::create_dir_all(dir).map_err(io_error)?;
    let _lock = bypass_feed::persist::lock_config_file(&path).map_err(io_error)?;
    let mut document = read_config(dir)?;
    if !replace && document.contains_key(key) {
        return Ok(());
    }
    document.insert(key.into(), value);
    let mut staged = tempfile::NamedTempFile::new_in(dir).map_err(io_error)?;
    serde_json::to_writer_pretty(&mut staged, &document).map_err(|e| e.to_string())?;
    staged.as_file().sync_all().map_err(io_error)?;
    staged.persist(&path).map_err(|e| io_error(e.error))?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiSettingKey {
    Display,
    Presets,
}

#[derive(Deserialize)]
pub struct UiSettingChange {
    key: UiSettingKey,
    value: Value,
}

#[tauri::command]
pub fn ui_settings(change: Option<UiSettingChange>) -> Result<Value, String> {
    let dir = config_dir();
    if let Some(change) = change {
        let key = match change.key {
            UiSettingKey::Display => "display",
            UiSettingKey::Presets => "presets",
        };
        if !change.value.is_object() || change.value.to_string().len() > 16_384 {
            return Err("Invalid UI settings".into());
        }
        write_section(dir.as_deref(), key, change.value)?;
        return Ok(Value::Null);
    }
    let mut document = read_config(
        dir.as_deref()
            .ok_or("Cannot locate the program directory")?,
    )?;
    Ok(json!({"display": document.remove("display"), "presets": document.remove("presets")}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_writers_preserve_other_sections_and_explicit_resets() {
        let dir = tempfile::tempdir().unwrap();
        let dir = Some(dir.path());
        assert_eq!(read_section(dir, "calibration").unwrap(), None);
        write_section(dir, "display", json!({"theme": "dark"})).unwrap();
        write_section(dir, "max_power_w", json!(300)).unwrap();
        write_section(dir, "calibration", Value::Null).unwrap();
        assert_eq!(
            read_section(dir, "display").unwrap(),
            Some(json!({"theme": "dark"}))
        );
        assert_eq!(read_section(dir, "max_power_w").unwrap(), Some(json!(300)));
        assert_eq!(read_section(dir, "calibration").unwrap(), Some(Value::Null));
    }
}
