//! Optional Windows monitor. Never elevate, launch, stop or update an external override here.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Cursor, Read};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use super::{github, https_client, percentage, read_limited, Check, Kind, Updates};
use crate::{control::Control, program_files, sidecar::Launcher};

const INVALID: &str = "sidecar_invalid_package";
const MANUAL: &str = "sidecar_manual_install";
const IO_ERROR: &str = "sidecar_install_failed";
const MAX_ZIP: usize = 32 * 1024 * 1024;
const MAX_FILES: usize = 96;
const MAX_CONTENT: u64 = 64 * 1024 * 1024;
const DIRECTORY: &str = "sidecar-lhm";
const MARKER: &str = "sidecar.json";

pub(super) struct Offer {
    entry: github::Entry,
    current: Option<Version>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u8,
    platform: String,
    version: Version,
    files: BTreeMap<String, String>,
}

fn root() -> Result<PathBuf, String> {
    if std::env::var_os("BYPASS_SIDECAR_EXE").is_some() || !cfg!(target_arch = "x86_64") {
        return Err(MANUAL.into());
    }
    program_files::program_dir().ok_or_else(|| MANUAL.into())
}

fn regular(path: &Path, directory: bool) -> bool {
    fs::symlink_metadata(path).is_ok_and(|info| {
        info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && if directory {
                info.is_dir()
            } else {
                info.is_file()
            }
    })
}

fn manifest(dir: &Path) -> Result<Manifest, String> {
    let marker = dir.join(MARKER);
    if !regular(dir, true)
        || !regular(&marker, false)
        || !regular(&dir.join("sidecar-lhm.exe"), false)
        || fs::metadata(&marker).map_err(|_| MANUAL)?.len() > 32768
    {
        return Err(MANUAL.into());
    }
    let info: Manifest =
        serde_json::from_slice(&fs::read(marker).map_err(|_| MANUAL)?).map_err(|_| MANUAL)?;
    if info.schema != 1
        || info.platform != "win-x64"
        || !info.version.pre.is_empty()
        || !info.version.build.is_empty()
    {
        return Err(MANUAL.into());
    }
    Ok(info)
}

fn installed(root: &Path) -> Result<Option<Version>, String> {
    let dir = root.join(DIRECTORY);
    match fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(MANUAL.into()),
        Ok(_) => Ok(Some(manifest(&dir)?.version)),
    }
}

// Exactly one root and at most one subdirectory. No alternate streams, aliases,
// reserved device names, or implicit paths based on untrusted archive components.
fn valid_name(name: &str) -> bool {
    let base = name.strip_prefix("licenses/").unwrap_or(name);
    if base.len() > 128
        || !base.starts_with(|c: char| c.is_ascii_alphanumeric())
        || base.ends_with('.')
        || !base
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return false;
    }
    let stem = base
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

fn unpack(data: &[u8], dir: &Path, version: &Version) -> Result<(), String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(data)).map_err(|_| INVALID)?;
    if zip.len() > MAX_FILES {
        return Err(INVALID.into());
    }
    fs::create_dir(dir).map_err(|_| IO_ERROR)?;
    fs::create_dir(dir.join("licenses")).map_err(|_| IO_ERROR)?;
    let mut remaining = MAX_CONTENT;
    let mut names = BTreeSet::new();
    let mut hashes = BTreeMap::new();
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|_| INVALID)?;
        let name = entry
            .name()
            .strip_prefix("sidecar-lhm/")
            .ok_or(INVALID)?
            .to_owned();
        let size = entry.size();
        if !entry.is_file()
            || entry.is_symlink()
            || size == 0
            || size > remaining
            || !valid_name(&name)
            || !names.insert(name.to_ascii_lowercase())
        {
            return Err(INVALID.into());
        }
        let mut content = Vec::new();
        entry
            .take(size + 1)
            .read_to_end(&mut content)
            .map_err(|_| INVALID)?;
        if content.len() as u64 != size {
            return Err(INVALID.into());
        }
        remaining -= size;
        fs::write(dir.join(&name), &content).map_err(|_| IO_ERROR)?;
        if name != MARKER {
            hashes.insert(name, format!("{:x}", Sha256::digest(&content)));
        }
    }
    let info = manifest(dir).map_err(|_| INVALID)?;
    let required = [
        "sidecar-lhm.exe",
        "sidecar-lhm.dll",
        "sidecar-lhm.deps.json",
        "sidecar-lhm.runtimeconfig.json",
        "LibreHardwareMonitorLib.dll",
        "LICENSE",
        "THIRD-PARTY-NOTICES.txt",
        "licenses/manifest.json",
    ];
    if &info.version != version
        || info.files != hashes
        || required.iter().any(|n| !hashes.contains_key(*n))
    {
        return Err(INVALID.into());
    }
    Ok(())
}

fn swap(
    root: &Path,
    staged: &Path,
    previous: &Option<Version>,
    version: &Version,
) -> Result<(), String> {
    if &installed(root)? != previous || previous.as_ref().is_some_and(|v| v >= version) {
        return Err("update_check_required".into());
    }
    let dest = root.join(DIRECTORY);
    // Backups live outside the disposable staging area, even if rollback itself fails.
    let backup = if previous.is_some() {
        let backup = tempfile::Builder::new()
            .prefix("sidecar-backup-")
            .tempdir_in(root)
            .map_err(|_| IO_ERROR)?;
        fs::rename(&dest, backup.path().join(DIRECTORY)).map_err(|_| IO_ERROR)?;
        Some(backup.keep())
    } else {
        None
    };
    let moved = fs::rename(staged, &dest).is_ok();
    if moved && installed(root).ok().flatten().as_ref() == Some(version) {
        return Ok(());
    }
    if moved && fs::rename(&dest, staged).is_err() {
        return Err("sidecar_restore_required".into());
    }
    if let Some(dir) = backup {
        fs::rename(dir.join(DIRECTORY), &dest).map_err(|_| "sidecar_restore_required")?;
        let _ = fs::remove_dir(dir);
    }
    Err(IO_ERROR.into())
}

fn authenticate(
    data: &[u8],
    signature: &[u8],
    key: &str,
    entry: &github::Entry,
) -> Result<(), String> {
    if format!("{:x}", Sha256::digest(data)) != entry.sha256 {
        return Err("update_invalid_index".into());
    }
    let comment = github::verified_comment(data, signature, key).map_err(|_| INVALID)?;
    let mut versions = comment
        .split('\t')
        .filter_map(|s| s.strip_prefix("version:"));
    if versions.next() != Some(entry.version.to_string().as_str()) || versions.next().is_some() {
        return Err(INVALID.into());
    }
    Ok(())
}

impl Updates {
    pub(super) async fn check_sidecar(&self, app: &AppHandle) -> Result<Check, String> {
        *self.sidecar.lock().unwrap() = None;
        let current = installed(&root()?)?;
        let entry = github::lookup(app, "sidecar").await?;
        let mut result = Check {
            current: current
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
            available: None,
            firmware_variant: None,
        };
        if current.as_ref().is_none_or(|v| v < &entry.version) {
            result.available = Some(entry.version.to_string());
            *self.sidecar.lock().unwrap() = Some(Offer { entry, current });
        }
        Ok(result)
    }

    pub(super) async fn install_sidecar(
        &self,
        app: &AppHandle,
        control: &Arc<Control>,
        version: &str,
    ) -> Result<(), String> {
        let offer = self
            .sidecar
            .lock()
            .unwrap()
            .take()
            .filter(|o| o.entry.version.to_string() == version)
            .ok_or("update_check_required")?;
        let launcher = Arc::clone(app.state::<Arc<Launcher>>().inner());
        let control = Arc::clone(control);
        control.install_with_link_closed(|| launcher.while_stopped(|| Ok(())))?;
        let root = root()?;
        let file = format!("Clearflow-LHM_{version}_win-x64.zip");
        let client = https_client()?;
        self.report(Kind::Sidecar, "downloading", None);
        let get = async |name: &str| {
            client
                .get(offer.entry.asset(name)?)
                .send()
                .await
                .map_err(|_| "update_github_unavailable".to_string())
        };
        let signature =
            read_limited(get(&format!("{file}.sig")).await?, 8192, INVALID, |_, _| {}).await?;
        let data = read_limited(get(&file).await?, MAX_ZIP, INVALID, |received, total| {
            self.report(Kind::Sidecar, "downloading", percentage(received, total))
        })
        .await?;
        self.report(Kind::Sidecar, "verifying", None);
        let key = github::public_key(app)?.to_owned();
        tauri::async_runtime::spawn_blocking(move || {
            authenticate(&data, &signature, &key, &offer.entry)?;
            let stage = tempfile::Builder::new()
                .prefix(".sidecar-stage-")
                .tempdir_in(&root)
                .map_err(|_| IO_ERROR)?;
            let dir = stage.path().join(DIRECTORY);
            unpack(&data, &dir, &offer.entry.version)?;
            control.install_with_link_closed(|| {
                launcher.while_stopped(|| swap(&root, &dir, &offer.current, &offer.entry.version))
            })
        })
        .await
        .map_err(|_| IO_ERROR)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(path: &Path, version: &str) {
        fs::create_dir(path).unwrap();
        fs::write(path.join("sidecar-lhm.exe"), b"original").unwrap();
        let info =
            serde_json::json!({"schema":1,"platform":"win-x64","version":version,"files":{}});
        fs::write(path.join(MARKER), info.to_string()).unwrap();
    }

    #[test]
    fn refuses_custom_directories_and_stale_or_downgrade_offers() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let local = root.join(DIRECTORY);
        let v = Version::new(1, 0, 0);
        fixture(&local, "1.0.0");
        for (old, next) in [
            (None, v.clone()),
            (Some(v.clone()), v.clone()),
            (Some(v), Version::new(0, 9, 9)),
        ] {
            assert_eq!(
                swap(root, &root.join("absent"), &old, &next).unwrap_err(),
                "update_check_required"
            );
        }
        fs::remove_file(local.join(MARKER)).unwrap();
        assert_eq!(installed(root).unwrap_err(), MANUAL);
        assert!(local.join("sidecar-lhm.exe").is_file());
    }

    #[test]
    fn failed_activation_restores_the_previous_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let old = Some(Version::new(1, 0, 0));
        fixture(&root.join(DIRECTORY), "1.0.0");
        let stage = root.join("stage");
        for moved in [false, true] {
            if moved {
                fixture(&stage, "1.0.1");
            }
            assert_eq!(
                swap(root, &stage, &old, &Version::new(2, 0, 0)).unwrap_err(),
                IO_ERROR
            );
            assert_eq!(installed(root).unwrap(), old);
            assert_eq!(
                fs::read(root.join(DIRECTORY).join("sidecar-lhm.exe")).unwrap(),
                b"original"
            );
        }
    }

    #[test]
    fn rejects_windows_aliases_and_zip_traversal() {
        for name in [
            "../evil",
            "drive:c",
            "C:\\tmp",
            "/other",
            "licenses/../evil",
            "x.",
            "LPT1.md",
            "CON",
            "aux.txt",
            "sub/other",
            "licenses/PRN",
            "x.dll:stream",
            "a/b/c",
        ] {
            assert!(!valid_name(name), "{name}");
        }
        assert!(valid_name("licenses/LGPL-2.1.txt"));
        assert!(valid_name("sidecar-lhm.runtimeconfig.json"));
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(
            "sidecar-lhm/../outside",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        std::io::Write::write_all(&mut zip, b"outside").unwrap();
        let data = zip.finish().unwrap().into_inner();
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            unpack(&data, &tmp.path().join("stage"), &Version::new(0, 1, 1)).unwrap_err(),
            INVALID
        );
        assert!(!tmp.path().join("outside").exists());
    }

    // Exercised by the signed release integration test, never against the running host.
    #[test]
    #[ignore = "requires a locally signed sidecar batch"]
    fn signed_sidecar_install() {
        let assets = PathBuf::from(std::env::var_os("HWCC_TEST_ASSETS").unwrap());
        let key = fs::read_to_string(std::env::var_os("HWCC_TEST_PUBLIC_KEY").unwrap()).unwrap();
        let index = fs::read(assets.join("ota.json")).unwrap();
        let mut entry = github::select(&index, &key, "sidecar").unwrap();
        let filename = format!("Clearflow-LHM_{}_win-x64.zip", entry.version);
        assert!(entry.asset(&filename).unwrap().path().ends_with(&filename));
        let mut data = fs::read(assets.join(&filename)).unwrap();
        let sig = fs::read(assets.join(format!("{filename}.sig"))).unwrap();
        authenticate(&data, &sig, &key, &entry).unwrap();
        assert!(authenticate(&data, b"invalid", &key, &entry).is_err());
        data[0] ^= 1;
        assert!(authenticate(&data, &sig, &key, &entry).is_err());
        data[0] ^= 1;
        for upgrade in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let stage = root.join("stage");
            if upgrade {
                fixture(&root.join(DIRECTORY), "0.0.0");
            }
            let old = installed(root).unwrap();
            unpack(&data, &stage, &entry.version).unwrap();
            swap(root, &stage, &old, &entry.version).unwrap();
            assert_eq!(installed(root).unwrap().as_ref(), Some(&entry.version));
            assert_eq!(
                fs::read_dir(root).unwrap().count(),
                if upgrade { 2 } else { 1 }
            );
        }
        entry.version.patch += 1;
        assert!(authenticate(&data, &sig, &key, &entry).is_err());
        let tmp = tempfile::tempdir().unwrap();
        assert!(unpack(&data, &tmp.path().join("stage"), &entry.version).is_err());
    }
}
