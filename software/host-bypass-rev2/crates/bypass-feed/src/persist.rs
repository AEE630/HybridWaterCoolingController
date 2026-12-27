//! Persistence of the one operator-supplied denominator, `max_power_w`.
//!
//! Load shape: mainline's `Software.host/src-tauri/src/surface/config.rs::load_config` — a
//! missing, unreadable, unparseable or implausible file falls back to the frozen defaults **as a
//! whole**, never to a partially applied set; that is structural here because the input model
//! carries exactly one field and uses `deny_unknown_fields`, so serde cannot hand back "the good
//! keys plus a junk one". Unlike mainline, which falls back silently, the bypass GUI has to be
//! able to say "来自缺省" on screen (design §2.2 `feedforward.max_power_w` row), so [`LoadedParams`]
//! reports which branch was taken.
//!
//! Location, first to last:
//! 1. `BYPASS_FEED_CONFIG_DIR` (an operator/developer override — taken *as* the directory, no
//!    identifier subfolder appended, so a test or a portable run can point anywhere);
//! 2. `%APPDATA%\com.bypass.host.production` — the directory the Tauri shell resolves from the
//!    production `identifier` in rev2's own `crates/bypass-gui/tauri.conf.json` (67 §4.9/R17
//!    require it to differ from the debug station's); the identifier is checked against that file
//!    by a test, so no second invented application name exists. This adds no Tauri plugin and
//!    touches neither `capabilities/default.json` nor `tauri.conf.json`.
//!
//! Save shape: mainline's `write_atomically`, made durable and recoverable (FF-03). The new body
//! goes to `feed-params.tmp` and is flushed with `sync_all` **before** anything touches the current
//! file; the previous file, when it passes the same whole-file rules, is copied to
//! `feed-params.bak` by durable atomic replace before the temp is renamed onto the current name.
//! Save and clear hold the same per-file OS lock across every stage. The rename is
//! an atomic replace, so the current name is always either the old complete file or the new
//! complete file — never a half-written one — and a power loss leaves the loader one of the two.
//! Copy rather than move keeps the current name populated at every instant, and a corrupt current
//! never overwrites the last good backup. The loader therefore tries the current file first and the
//! backup second, each under the same rule, and only then falls back to the frozen default; the
//! backup carries the same one-field format, never a second shape.
//!
//! The other half is unchanged: errors are still **returned** — the bypass GUI has never written a
//! config file in its life (46 号席: "未见文件落盘通路"), so a silent fallback on write failure
//! would be inventing behaviour nothing asked for. What the caller (P4-B, then round 6's UI)
//! displays for an error is deliberately not decided here: the error comes out verbatim.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::constants::DEFAULT_MAX_POWER_W;

/// Environment variable that overrides the config directory entirely. Spelled once, here.
pub const CONFIG_DIR_ENV: &str = "BYPASS_FEED_CONFIG_DIR";

/// The production Tauri `identifier` of rev2's `crates/bypass-gui/tauri.conf.json`; the fallback
/// config directory derives from it, so no second application name is invented (mainline does the
/// same with its own `config_dir()` in `surface/config.rs`). 67 §4.9 forbids sharing the debug
/// station's identifier (`com.bypass.host`), and R17 lists a shared identifier as a
/// configuration-mixing risk; hence the explicit `.production` segment. The test
/// [`identifier_matches_the_tauri_conf_on_disk`] re-reads that file's `identifier` and compares.
pub const APPLICATION_IDENTIFIER: &str = "com.bypass.host.production";

/// File name inside the config directory. Deliberately *not* mainline's `control-params.json`:
/// the bypass GUI does not own the six PID knobs, only the one denominator, and the name should
/// not invite anyone to hand-edit the mainline file's shape into this one.
pub const CONFIG_FILE: &str = "feed-params.json";

/// Where the backup for `config_path` lives (FF-03): `feed-params.bak` beside the current file,
/// the same one-field JSON shape, so the loader runs one rule over both — never a second format
/// and never a second version. Derived from the current path and spelled only here, so the
/// writer, the loader and the D5 clear all name the same file.
#[must_use]
pub fn backup_path_for(config_path: &Path) -> PathBuf {
    config_path.with_extension("bak")
}

/// Hold the sibling lock file open for the entire settings mutation. Keep its name stable
/// across calls so every process locks the same file. Closing the handle releases the lock.
pub fn lock_config_file(config_path: &Path) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(config_path.with_extension("lock"))?;
    file.lock()?;
    Ok(file)
}

/// Remove a settings file idempotently while the caller holds its mutation lock.
pub fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// The three checks design §9 gives the denominator. Checks 1 and 2 are this predicate; check 3
/// ("缺省可回退") is satisfied by [`load_params`] always yielding some usable value plus the
/// `used_default` flag — and per ruling ⑥ the compute side treats a violation as "未设定"
/// (nulls), never as a substitution of [`DEFAULT_MAX_POWER_W`].
#[must_use]
pub fn denominator_is_sane(max_power_w: f64) -> bool {
    max_power_w.is_finite() && max_power_w > 0.0
}

/// The stored shape: one denominator, today. `deny_unknown_fields` on [`FeedParamsInput`] is what
/// makes "绝不部分应用" structural rather than a promise.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FeedParams {
    pub max_power_w: f64,
}

impl Default for FeedParams {
    fn default() -> Self {
        Self {
            max_power_w: DEFAULT_MAX_POWER_W,
        }
    }
}

/// The file shape (the persisted JSON keys). Unknown or missing keys fail the whole parse — there
/// is deliberately no `#[serde(default)]` anywhere in this struct: a file that half-parses is a
/// file that did not parse, and the fallback happens one level up, wholly.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedParamsInput {
    pub max_power_w: f64,
}

/// What a load produced, plus *where it came from* — the flag that lets the UI say "来自缺省"
/// instead of pretending a fallback read was a stored value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoadedParams {
    pub params: FeedParams,
    pub used_default: bool,
}

impl LoadedParams {
    #[must_use]
    pub fn defaulted() -> Self {
        Self {
            params: FeedParams::default(),
            used_default: true,
        }
    }
}

/// Resolve the config directory from the two inputs the platform can offer, in precedence order.
/// Split out from the env read so the precedence is testable without mutating process state.
#[must_use]
pub fn resolve_config_dir(env_dir: Option<PathBuf>, appdata: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(dir) = env_dir {
        return Some(dir);
    }
    appdata.map(|base| base.join(APPLICATION_IDENTIFIER))
}

/// The live resolution: `BYPASS_FEED_CONFIG_DIR`, else `%APPDATA%\com.bypass.host.production`,
/// else `None` (a machine with neither set is a failure for save and a "whole default" for load).
#[must_use]
pub fn config_dir() -> Option<PathBuf> {
    resolve_config_dir(
        std::env::var_os(CONFIG_DIR_ENV).map(PathBuf::from),
        std::env::var_os("APPDATA").map(PathBuf::from),
    )
}

#[must_use]
pub fn config_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join(CONFIG_FILE))
}

/// Read the persisted denominator from the default location. Never panics, never partially
/// applies; the fallback is the whole frozen default with `used_default = true`.
#[must_use]
pub fn load_params() -> LoadedParams {
    load_params_at(config_path())
}

/// The real "no location" arm, split for the same reason as [`save_params_at`]: a test must
/// drive the function the product calls, not a copy of it.
#[must_use]
fn load_params_at(path: Option<PathBuf>) -> LoadedParams {
    match path {
        Some(path) => load_params_from_path(&path),
        None => LoadedParams::defaulted(),
    }
}

/// The load rules, spelled one branch each (mainline's `load_config` arms, same order):
/// unreadable ⇒ default · unparseable ⇒ default · sane-check fails ⇒ default · only a fully valid
/// file is applied, wholly. Since FF-03 the same rule runs over the backup when the current name
/// fails it: a power loss can leave the current name empty or corrupt (the old shape renamed bytes
/// the device never flushed), and the last committed value is then a real stored value, not 缺省.
#[must_use]
pub fn load_params_from_path(path: &Path) -> LoadedParams {
    if let Some(loaded) = read_stored_params(path) {
        return loaded;
    }
    if let Some(loaded) = read_stored_params(&backup_path_for(path)) {
        return loaded;
    }
    LoadedParams::defaulted()
}

/// One file, the whole rule: unreadable, unparseable or implausible ⇒ `None`, so the caller falls
/// back (to the backup, then to the frozen default). A file that half-parses is a file that did
/// not parse; there is deliberately no partial application anywhere on this path.
fn read_stored_params(path: &Path) -> Option<LoadedParams> {
    let text = fs::read_to_string(path).ok()?;
    let params = parse_stored_params(&text)?;
    Some(LoadedParams {
        params,
        used_default: false,
    })
}

/// Parse one stored body under the file's one shape (`deny_unknown_fields`, no defaults). Shared
/// by the loader and by the backup step, which must not copy a body the loader would reject.
fn parse_stored_params(text: &str) -> Option<FeedParams> {
    let input = serde_json::from_str::<FeedParamsInput>(text).ok()?;
    if !denominator_is_sane(input.max_power_w) {
        return None;
    }
    Some(FeedParams {
        max_power_w: input.max_power_w,
    })
}

/// Persist to the default location; a missing location is a returned error, not a silent skip.
pub fn save_params(params: &FeedParams) -> io::Result<()> {
    save_params_at(
        resolve_config_dir(
            std::env::var_os(CONFIG_DIR_ENV).map(PathBuf::from),
            std::env::var_os("APPDATA").map(PathBuf::from),
        ),
        params,
    )
}

/// The one real "no location" arm, split so the test can drive *this* function with `None`
/// instead of a test-local copy of the message (a copied arm cannot go red when the real one
/// is mutated, and a guard that cannot go red is no guard).
fn save_params_at(dir: Option<PathBuf>, params: &FeedParams) -> io::Result<()> {
    let dir = dir.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "no config directory: neither {CONFIG_DIR_ENV} nor APPDATA is set (mainline's \
                 `save_config` returns the same failure, it is never swallowed)"
            ),
        )
    })?;
    save_params_to_dir(&dir, params)
}

/// Persist to an explicit directory: validate → serialize → durable temp → backup → atomic
/// replace. The sanity check runs here too because writing NaN/≤0 into the file would only move
/// the lie to the next boot (serde_json refuses NaN outright; the predicate catches it first and
/// names it).
pub fn save_params_to_dir(dir: &Path, params: &FeedParams) -> io::Result<()> {
    if !denominator_is_sane(params.max_power_w) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to persist max_power_w = {}: it is not finite and positive, and a file \
                 that half-states the denominator is exactly the partial application the load side \
                 refuses to accept",
                params.max_power_w
            ),
        ));
    }
    fs::create_dir_all(dir)?;
    let body = serde_json::to_string_pretty(&FeedParamsInput {
        max_power_w: params.max_power_w,
    })
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let path = dir.join(CONFIG_FILE);
    let _lock = lock_config_file(&path)?;
    write_atomically(&path, &body)
}

/// Remove the backup first so a reader cannot recover the old setting after the current file
/// is gone. This uses the same lock as save and leaves an absent directory untouched.
pub fn clear_params_from_dir(dir: &Path) -> io::Result<()> {
    let path = dir.join(CONFIG_FILE);
    let _lock = match lock_config_file(&path) {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    remove_if_exists(&backup_path_for(&path))?;
    remove_if_exists(&path)?;
    sync_parent_dir(&path)
}

/// Mainline's `write_atomically`, with FF-03's durability and recovery:
///
/// 1. the new body goes to `feed-params.tmp` and is flushed with `sync_all` before the current
///    name is touched — a rename may only publish bytes the device already holds;
/// 2. the previous file, if it still passes the loader's rule, atomically replaces
///    `feed-params.bak` after a flush; corrupt current data cannot overwrite the last good backup;
/// 3. the temp is renamed onto the current name. On Windows and Unix this is an atomic replace, so
///    the current name is at every instant either the old complete body or the new one;
/// 4. the parent directory entry is flushed where the platform allows it.
///
/// Every failure is returned at the step it happened: the current file is then untouched (or, for
/// a failed final rename, still the old complete file) and the loader can recover it or its backup.
fn write_atomically(path: &Path, body: &str) -> io::Result<()> {
    let temporary = path.with_extension("tmp");
    write_durably(&temporary, body)?;
    back_up_previous(path, &backup_path_for(path))?;
    fs::rename(&temporary, path)?;
    sync_parent_dir(path)
}

/// Write and flush one complete file. `sync_all` is what turns "the bytes were handed to the OS"
/// into "the bytes reached the device"; without it a power cut after the rename can leave the new
/// name pointing at a file whose data never landed.
fn write_durably(path: &Path, body: &str) -> io::Result<()> {
    let mut file = fs::File::create(path)?;
    file.write_all(body.as_bytes())?;
    file.sync_all()
}

/// Keep the previous committed body as the backup before the rename replaces it. Copy (not move)
/// so the current name is never absent: a crash at any point still leaves a complete current file.
/// A current that the loader would reject is left alone — the existing backup is the only good
/// copy in that case and must not be filled with garbage. A missing current (first save) simply
/// has no previous value to keep.
fn back_up_previous(path: &Path, backup: &Path) -> io::Result<()> {
    let Ok(text) = fs::read_to_string(path) else {
        return Ok(());
    };
    if parse_stored_params(&text).is_none() {
        return Ok(());
    }
    let temporary = backup.with_extension("bak.tmp");
    write_durably(&temporary, &text)?;
    fs::rename(temporary, backup)?;
    sync_parent_dir(backup)
}

/// Flush the directory entry the rename changed. A directory handle can be opened and flushed on
/// Unix; `std` has no such handle on Windows, where the rename is a journaled NTFS metadata
/// update, so this is a documented no-op there rather than a durability claim that is not made.
#[cfg(unix)]
fn sync_parent_dir(path: &Path) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::File::open(parent)?.sync_all()
}

#[cfg(not(unix))]
fn sync_parent_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Barrier;
    use std::thread;

    /// Scratch lives under the workspace `target/` (git-ignored, and away from every banned temp
    /// location), one subdirectory per test so parallel runs cannot collide.
    fn scratch_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/bypass-feed-tests")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn missing_file_yields_the_whole_default_and_says_so() {
        let loaded = load_params_from_path(&scratch_dir("missing").join(CONFIG_FILE));
        assert_eq!(loaded.params, FeedParams::default());
        assert!(loaded.used_default, "a never-written config must be visible as 缺省");
        assert!(denominator_is_sane(loaded.params.max_power_w));
    }

    #[test]
    fn round_trip_save_then_load_reports_the_file() {
        let dir = scratch_dir("roundtrip");
        let params = FeedParams { max_power_w: 650.0 };
        save_params_to_dir(&dir, &params).expect("save into a scratch dir must work");
        let loaded = load_params_from_path(&dir.join(CONFIG_FILE));
        assert_eq!(loaded.params, params);
        assert!(!loaded.used_default, "a real read must not claim to be the default");
        let _ = fs::remove_dir_all(&dir);
    }

    /// FF-03: a second save keeps the previous committed body as the backup, in the same
    /// one-field shape, while the current name holds the newest value. A committed save leaves no
    /// temp behind.
    #[test]
    fn the_previous_file_is_kept_as_a_loadable_backup() {
        let dir = scratch_dir("backup");
        let current = dir.join(CONFIG_FILE);
        let backup = backup_path_for(&current);
        save_params_to_dir(&dir, &FeedParams { max_power_w: 650.0 }).expect("first save");
        assert!(!backup.exists(), "the first save had no previous file to keep");
        save_params_to_dir(&dir, &FeedParams { max_power_w: 700.0 }).expect("second save");
        assert_eq!(
            load_params_from_path(&current).params,
            FeedParams { max_power_w: 700.0 },
            "the current name must carry the newest committed value"
        );
        let restored = load_params_from_path(&backup);
        assert_eq!(restored.params, FeedParams { max_power_w: 650.0 });
        assert!(!restored.used_default, "the backup is a stored value, not 缺省");
        assert!(
            !dir.join("feed-params.tmp").exists(),
            "a committed save left its temp file behind"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_saves_keep_two_distinct_committed_values() {
        let dir = scratch_dir("concurrent-save");
        let values = [500.0, 550.0, 600.0, 650.0, 700.0, 750.0, 800.0, 850.0];
        let ready = Barrier::new(values.len());
        thread::scope(|scope| {
            for max_power_w in values {
                let dir = &dir;
                let ready = &ready;
                scope.spawn(move || {
                    ready.wait();
                    save_params_to_dir(dir, &FeedParams { max_power_w }).expect("concurrent save");
                });
            }
        });

        let current = dir.join(CONFIG_FILE);
        let newest = read_stored_params(&current).expect("current is complete");
        let previous = read_stored_params(&backup_path_for(&current)).expect("backup is complete");
        assert!(values.contains(&newest.params.max_power_w));
        assert!(values.contains(&previous.params.max_power_w));
        assert_ne!(newest.params, previous.params);
        assert!(!current.with_extension("tmp").exists());
        assert!(!current.with_extension("bak.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_and_save_on_the_same_directory_have_one_serial_outcome() {
        let dir = scratch_dir("concurrent-clear");
        let current = dir.join(CONFIG_FILE);
        let newer = FeedParams { max_power_w: 950.0 };
        for _ in 0..8 {
            save_params_to_dir(&dir, &FeedParams { max_power_w: 600.0 }).unwrap();
            save_params_to_dir(&dir, &FeedParams { max_power_w: 650.0 }).unwrap();
            let ready = Barrier::new(2);
            thread::scope(|scope| {
                scope.spawn(|| {
                    ready.wait();
                    save_params_to_dir(&dir, &newer).unwrap();
                });
                scope.spawn(|| {
                    ready.wait();
                    clear_params_from_dir(&dir).unwrap();
                });
            });
            assert!(!backup_path_for(&current).exists());
            if current.exists() {
                assert_eq!(read_stored_params(&current).unwrap().params, newer);
            } else {
                assert_eq!(load_params_from_path(&current), LoadedParams::defaulted());
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// FF-03: a corrupt or missing current file must not lose the setting while the backup is
    /// intact — every invalid body falls back to the backup as a **stored** value (still wholly,
    /// never a mix), not to the frozen default.
    #[test]
    fn a_corrupt_current_file_loads_the_valid_backup() {
        let dir = scratch_dir("backup-corrupt");
        let current = dir.join(CONFIG_FILE);
        save_params_to_dir(&dir, &FeedParams { max_power_w: 650.0 }).expect("first save");
        save_params_to_dir(&dir, &FeedParams { max_power_w: 700.0 }).expect("second save");
        for body in ["", "not json at all", "{\"max_power_w\":0}", "{\"max_power_w\":650"] {
            fs::write(&current, body).unwrap();
            let loaded = load_params_from_path(&current);
            assert_eq!(loaded.params, FeedParams { max_power_w: 650.0 }, "body {body:?}");
            assert!(!loaded.used_default, "body {body:?} must not be reported as 缺省");
        }
        fs::remove_file(&current).unwrap();
        let restored = load_params_from_path(&current);
        assert_eq!(restored.params, FeedParams { max_power_w: 650.0 });
        assert!(!restored.used_default, "a recovered value is not the default");
        let _ = fs::remove_dir_all(&dir);
    }

    /// FF-03: a temp name that cannot be written aborts the save before the current file is
    /// touched; the OS error is returned and the previously committed value still loads.
    #[test]
    fn a_blocked_temp_write_leaves_the_previous_file_loadable() {
        let dir = scratch_dir("blocked-temp");
        save_params_to_dir(&dir, &FeedParams { max_power_w: 650.0 }).expect("first save");
        fs::create_dir_all(dir.join("feed-params.tmp")).expect("block the temp name with a directory");
        let err = save_params_to_dir(&dir, &FeedParams { max_power_w: 700.0 })
            .expect_err("a temp name occupied by a directory must fail");
        assert!(
            err.raw_os_error().is_some(),
            "the win32 error code must survive to the caller, got {:?}",
            err.kind()
        );
        let loaded = load_params_from_path(&dir.join(CONFIG_FILE));
        assert_eq!(loaded.params, FeedParams { max_power_w: 650.0 });
        assert!(!loaded.used_default);
        let _ = fs::remove_dir_all(&dir);
    }

    /// FF-03: a backup name that cannot be written aborts the commit **before** the rename: the
    /// current file is the only good copy left at that moment, and it must stay untouched. (The
    /// failure is returned, not downgraded to a save without a backup.)
    #[test]
    fn a_blocked_backup_leaves_the_current_file_untouched() {
        let dir = scratch_dir("blocked-backup");
        let current = dir.join(CONFIG_FILE);
        save_params_to_dir(&dir, &FeedParams { max_power_w: 650.0 }).expect("first save");
        fs::create_dir_all(backup_path_for(&current)).expect("block the backup name with a directory");
        let err = save_params_to_dir(&dir, &FeedParams { max_power_w: 700.0 })
            .expect_err("a backup name occupied by a directory must fail, not be skipped");
        assert!(
            err.raw_os_error().is_some(),
            "the win32 error code must survive to the caller, got {:?}",
            err.kind()
        );
        let loaded = load_params_from_path(&dir.join(CONFIG_FILE));
        assert_eq!(
            loaded.params,
            FeedParams { max_power_w: 650.0 },
            "a failed save replaced the current file"
        );
        assert!(!loaded.used_default);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_backup_stage_keeps_both_previously_committed_files() {
        let dir = scratch_dir("blocked-backup-stage");
        let current = dir.join(CONFIG_FILE);
        let backup = backup_path_for(&current);
        let older = FeedParams { max_power_w: 650.0 };
        let newer = FeedParams { max_power_w: 750.0 };
        save_params_to_dir(&dir, &older).unwrap();
        save_params_to_dir(&dir, &newer).unwrap();
        fs::create_dir(backup.with_extension("bak.tmp")).unwrap();

        let error = save_params_to_dir(&dir, &FeedParams { max_power_w: 850.0 }).unwrap_err();
        assert!(error.raw_os_error().is_some());
        assert_eq!(read_stored_params(&current).unwrap().params, newer);
        assert_eq!(read_stored_params(&backup).unwrap().params, older);
        let _ = fs::remove_dir_all(&dir);
    }

    /// FF-03: the uncommitted temp is never a load source. With the current name gone (the crash
    /// window the old two-rename shape could leave) and a newer body sitting in `.tmp`, the
    /// loader recovers the last **committed** value from the backup.
    #[test]
    fn a_leftover_temp_is_never_loaded_as_the_current_value() {
        let dir = scratch_dir("temp-leftover");
        let current = dir.join(CONFIG_FILE);
        save_params_to_dir(&dir, &FeedParams { max_power_w: 650.0 }).expect("first save");
        save_params_to_dir(&dir, &FeedParams { max_power_w: 700.0 }).expect("second save");
        fs::write(dir.join("feed-params.tmp"), "{\"max_power_w\":999}").unwrap();
        fs::remove_file(&current).unwrap();
        assert_eq!(
            load_params_from_path(&current).params,
            FeedParams { max_power_w: 650.0 },
            "the loader took the uncommitted temp instead of the backup"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// 半残配置（JSON 完好、数值非法）整体退回缺省——load 不允许"其它键留着、这一键折中"。
    #[test]
    fn implausible_value_falls_back_wholly_and_says_so() {
        let dir = scratch_dir("implausible");
        fs::create_dir_all(&dir).unwrap();
        for body in ["{\"max_power_w\":-1}", "{\"max_power_w\":0}", "{\"max_power_w\":null}"] {
            fs::write(dir.join(CONFIG_FILE), body).unwrap();
            let loaded = load_params_from_path(&dir.join(CONFIG_FILE));
            assert_eq!(loaded.params, FeedParams::default(), "body {body}");
            assert!(loaded.used_default, "body {body} must be reported as 缺省");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// 键面比"非法数值"更狠：未知键与缺键都拒绝整体解析，缺省是唯一去处。
    /// 这条是"绝不部分应用"的结构守卫（`deny_unknown_fields` 若被摘掉，这里立刻红）。
    #[test]
    fn half_known_files_are_not_partially_applied() {
        let dir = scratch_dir("halfknown");
        fs::create_dir_all(&dir).unwrap();
        for body in [
            "{}",
            "{\"max_power_w\":650,\"pid_kp\":1.0}",
            "{\"max_power_w\":\"650\"}",
            "not json at all",
            "{\"max_power_w\":650",
        ] {
            fs::write(dir.join(CONFIG_FILE), body).unwrap();
            let loaded = load_params_from_path(&dir.join(CONFIG_FILE));
            assert_eq!(loaded.params, FeedParams::default(), "body {body}");
            assert!(loaded.used_default, "body {body}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// NaN 存不进文件：写侧同一条 sanity 判据（serde_json 也会拒 NaN，但判据先行、错名可辨）。
    #[test]
    fn save_refuses_to_persist_an_insane_denominator() {
        let dir = scratch_dir("nan-write");
        let err = save_params_to_dir(&dir, &FeedParams { max_power_w: f64::NAN })
            .expect_err("NaN must not reach the file");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!dir.join(CONFIG_FILE).exists(), "a refused save writes nothing at all");
    }

    /// 写失败原样返回，不静默回落——两条臂各打一次：
    /// (a) `create_dir_all` 臂：落点的父级是一个已存在的同名普通文件；
    /// (b) `write_atomically` 的 rename 臂：临时文件写得出去，但目标名已被一个目录占着。
    /// 只测 (a) 的套件对 (b) 臂上的"吞错报好"变异是瞎的——这里补上，两条都必须是 Err。
    #[test]
    fn write_failure_is_returned_verbatim_not_swallowed() {
        let dir = scratch_dir("blocked");
        fs::create_dir_all(&dir).unwrap();
        let blocker = dir.join("blocked-parent");
        fs::write(&blocker, "i am a file where a directory must be").unwrap();
        let err = save_params_to_dir(&blocker.join("nested"), &FeedParams::default())
            .expect_err("(a) a regular file cannot host a config directory");
        // The OS-level failure must come through *as an OS-level failure* — the seat's rule is
        // "return the error, do not invent a fallback". Message text is locale-dependent on
        // Windows, so the stable half of the assertion is: an errno-bearing io::Error was raised
        // and no file was written.
        assert!(
            err.raw_os_error().is_some(),
            "(a) the win32 error code must survive to the caller, got {:?}",
            err.kind()
        );
        assert!(fs::read_dir(&blocker).is_err(), "(a) the blocker stayed a plain file");

        let rename_trap = dir.join("rename-trap");
        fs::create_dir_all(rename_trap.join(CONFIG_FILE)).expect("(b) pre-create the target name as a directory");
        let err = save_params_to_dir(&rename_trap, &FeedParams::default())
            .expect_err("(b) rename onto a directory must fail, and say so");
        assert!(
            err.raw_os_error().is_some(),
            "(b) the win32 rename error code must survive to the caller, got {:?}",
            err.kind()
        );
        assert!(
            rename_trap.join("feed-params.tmp").exists(),
            "(b) the temp file must have been written before the rename failed — if it is \
             missing, this scenario exercised the create arm again and the mutation coverage \
             claimed for the write arm is false"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// 没有任何落点时 save 是错误、load 是缺省——两侧形状都要钉住（save 不静默、load 不 panic）。
    /// 两个断言都走产品真正调用的那一对手函数。
    #[test]
    fn no_location_at_all_is_an_error_for_save_a_default_for_load() {
        assert!(resolve_config_dir(None, None).is_none());
        let err = save_params_at(None, &FeedParams::default()).expect_err("no dir ⇒ failure, not silence");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(load_params_at(None), LoadedParams::defaulted());
    }

    /// The precedence, spelled as a pure function of its two inputs (process env is not mutated
    /// by tests): env override wins over APPDATA; APPDATA yields the identifier-derived dir.
    #[test]
    fn env_dir_wins_and_appdata_gets_the_identifier_dir() {
        let env_dir = PathBuf::from("E:/override/place");
        let appdata = PathBuf::from("C:/Users/tester/AppData/Roaming");
        assert_eq!(resolve_config_dir(Some(env_dir.clone()), Some(appdata.clone())), Some(env_dir));
        assert_eq!(
            resolve_config_dir(None, Some(appdata.clone())),
            Some(appdata.join(APPLICATION_IDENTIFIER))
        );
        assert_eq!(resolve_config_dir(None, None), None);
    }

    /// 应用名不得有第二份手抄：rev2 自有 `crates/bypass-gui/tauri.conf.json` 的
    /// `identifier` 从盘上读回来比对（`CARGO_MANIFEST_DIR` 锚定，任意 cwd 均可运行）。
    #[test]
    fn identifier_matches_the_tauri_conf_on_disk() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../bypass-gui/tauri.conf.json");
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{} unreadable ({error}); guard cannot pass by skipping", path.display()));
        let value: serde_json::Value = serde_json::from_str(&text).expect("tauri.conf.json must stay valid JSON");
        assert_eq!(
            value["identifier"].as_str(),
            Some(APPLICATION_IDENTIFIER),
            "the config dir would be invented under a second application name"
        );
    }
}
