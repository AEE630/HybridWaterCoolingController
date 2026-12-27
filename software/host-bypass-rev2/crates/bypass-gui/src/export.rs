//! M4-S8 diagnostics export (D6).
//!
//! **What a bundle is.** `diagnostics/<ts>/` under the same production app-data directory as
//! the log, containing:
//!
//! * `summary.json` — schema 1, the reason, host time, session, engine/link/counter facts and a
//!   sanitized configuration block. The serial port is deliberately omitted (D6/privacy: no
//!   paths or device details beyond the app-data directory); there is no calibration secret to
//!   leak either.
//! * `events.jsonl` — a copy of the current log with every malformed/partial line skipped
//!   (`log::read_valid_lines`).
//! * `last_frames.hex` — up to [`MAX_EXPORT_FRAMES`] recent wire units, one per line.
//!
//! **Why no new command.** D6 forbids a file dialog or arbitrary path write. The export writes
//! only into the fixed app-data directory and is produced by the Rust side on a session end or
//! app exit; the settings page reads `engine_mode.logging.export`. No IPC command is added, no
//! fs/shell plugin is enabled, and the frozen command list stays at seventeen names.
//!
//! The bundle is written into a temporary directory and renamed into place, so a failed export
//! never leaves a half-bundle under the operator's diagnostics list.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::dto::{TickDto, WireEntryDto};
use crate::log::{LogStatusDto, LOG_FILE_NAME};
use crate::tick::TICK_PERIOD_MS;

/// The diagnostics subdirectory.
pub const DIAGNOSTICS_DIR_NAME: &str = "diagnostics";
/// Bundle schema. A bump needs a documented migration.
pub const EXPORT_SCHEMA_VERSION: u32 = 1;
pub const SUMMARY_FILE: &str = "summary.json";
pub const EVENTS_FILE: &str = "events.jsonl";
pub const FRAMES_FILE: &str = "last_frames.hex";
/// The plan's `last_frames.hex` bound (the diagnostic page's 400-line ring).
pub const MAX_EXPORT_FRAMES: usize = 400;
/// Export packages kept under `diagnostics/` **including the bundle just written**. Each bundle
/// can carry the five 10 MiB log files, so an unbounded history would grow without limit across
/// sessions; after a successful export the oldest packages beyond this count are deleted. The
/// live `logs/` files are never candidates (pruning looks only inside `diagnostics/`).
pub const EXPORT_RETENTION: usize = 10;

/// Write one bundle under `app_dir/diagnostics/<ts>/`. Returns the bundle path.
///
/// `events_path` is the current JSONL file; a missing file produces an empty `events.jsonl`
/// (a fresh install exporting before the first 1 Hz row is not an error). After a successful
/// export the oldest bundles beyond [`EXPORT_RETENTION`] are pruned; pruning is best-effort and
/// never turns a written bundle into a reported failure.
pub fn write_bundle(
    app_dir: &Path,
    now_ms: u64,
    reason: &str,
    snapshot: Option<&TickDto>,
    v2_telemetry_present: bool,
    wire: &[WireEntryDto],
    events_path: &Path,
    logging: &LogStatusDto,
) -> Result<PathBuf, String> {
    let root = app_dir.join(DIAGNOSTICS_DIR_NAME);
    fs::create_dir_all(&root).map_err(|error| format!("创建诊断目录失败：{error}"))?;

    let final_dir = unique_bundle_dir(&root, now_ms);
    let temp_dir = root.join(format!(
        ".tmp-{now_ms}-{}-{}",
        std::process::id(),
        unique_suffix()
    ));
    if let Err(error) = fs::create_dir(&temp_dir) {
        return Err(format!("创建诊断临时目录失败：{error}"));
    }

    let result = fill_bundle(
        &temp_dir,
        now_ms,
        reason,
        snapshot,
        v2_telemetry_present,
        wire,
        events_path,
        logging,
    );
    if let Err(error) = result {
        let _ = fs::remove_dir_all(&temp_dir);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temp_dir, &final_dir) {
        let _ = fs::remove_dir_all(&temp_dir);
        return Err(format!("诊断包落盘失败：{error}"));
    }
    // Only a successfully renamed bundle triggers pruning; a failed export changes nothing.
    // Errors are swallowed on purpose: a locked or unreadable old bundle must not block the
    // export thread or the disconnect/exit path that requested it.
    prune_older_bundles(&root, &final_dir, EXPORT_RETENTION);
    Ok(final_dir)
}

/// Delete the oldest `diagnostics/<ts>/` packages beyond `keep`, always preserving the bundle
/// just written. Only direct children whose names parse as bundle names (`<ms>` or
/// `<ms>-<n>`) are candidates: partial `.tmp-*` directories, foreign files/directories and
/// older layouts are left alone, and nothing outside `diagnostics/` (in particular the live
/// `logs/` files) is ever read or removed. Best-effort; every failure is ignored.
fn prune_older_bundles(root: &Path, current: &Path, keep: usize) {
    let keep = keep.max(1);
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let current_name = current.file_name();
    let mut bundles: Vec<(u64, u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        if current_name.as_deref() == Some(entry.file_name().as_os_str()) {
            continue;
        }
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let Some((ts, ordinal)) = parse_bundle_name(name) else {
            continue;
        };
        bundles.push((ts, ordinal, entry.path()));
    }
    let keep_others = keep - 1;
    if bundles.len() <= keep_others {
        return;
    }
    bundles.sort_unstable_by_key(|(ts, ordinal, _)| (*ts, *ordinal));
    let remove = bundles.len() - keep_others;
    for (_, _, path) in bundles.drain(..remove) {
        let _ = fs::remove_dir_all(path);
    }
}

/// Parse a bundle directory name: `<epoch-ms>` or `<epoch-ms>-<ordinal>`, the two shapes
/// [`unique_bundle_dir`] produces. Anything else (including the `.tmp-*` prefix) is not an
/// export package and must never be pruned.
fn parse_bundle_name(name: &str) -> Option<(u64, u64)> {
    let (ts, ordinal) = match name.split_once('-') {
        Some((ts, ordinal)) => (ts, ordinal),
        None => (name, "0"),
    };
    Some((ts.parse::<u64>().ok()?, ordinal.parse::<u64>().ok()?))
}

fn fill_bundle(
    dir: &Path,
    now_ms: u64,
    reason: &str,
    snapshot: Option<&TickDto>,
    v2_telemetry_present: bool,
    wire: &[WireEntryDto],
    events_path: &Path,
    logging: &LogStatusDto,
) -> Result<(), String> {
    let summary = summary_value(now_ms, reason, snapshot, v2_telemetry_present, wire, logging);
    let text = serde_json::to_string_pretty(&summary)
        .map_err(|error| format!("诊断摘要序列化失败：{error}"))?;
    fs::write(dir.join(SUMMARY_FILE), text)
        .map_err(|error| format!("写入 {SUMMARY_FILE} 失败：{error}"))?;

    let events = read_retained_events(events_path, logging.max_files)?;
    let mut events_text = events.join("\n");
    if !events_text.is_empty() {
        events_text.push('\n');
    }
    fs::write(dir.join(EVENTS_FILE), events_text)
        .map_err(|error| format!("写入 {EVENTS_FILE} 失败：{error}"))?;

    let frames = frames_text(wire);
    fs::write(dir.join(FRAMES_FILE), frames)
        .map_err(|error| format!("写入 {FRAMES_FILE} 失败：{error}"))?;
    Ok(())
}

/// Read every retained log file, oldest first: `events.<max-1>.jsonl` … `events.1.jsonl`,
/// then the current `events.jsonl`. Malformed/partial lines are skipped by
/// [`crate::log::read_valid_lines`], so a crash mid-write cannot poison the export.
fn read_retained_events(events_path: &Path, max_files: usize) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    if let Some(dir) = events_path.parent() {
        for index in (1..max_files.max(1)).rev() {
            let path = dir.join(format!("events.{index}.jsonl"));
            let (mut valid, _skipped) = crate::log::read_valid_lines(&path)
                .map_err(|error| format!("读取 {path:?} 失败：{error}"))?;
            lines.append(&mut valid);
        }
    }
    let (mut current, _skipped) = crate::log::read_valid_lines(events_path)
        .map_err(|error| format!("读取 {LOG_FILE_NAME} 失败：{error}"))?;
    lines.append(&mut current);
    Ok(lines)
}

fn summary_value(
    now_ms: u64,
    reason: &str,
    snapshot: Option<&TickDto>,
    v2_telemetry_present: bool,
    wire: &[WireEntryDto],
    logging: &LogStatusDto,
) -> Value {
    let (session_id, engine, link, counters, telemetry_present, wire_total, wire_returned) =
        match snapshot {
            Some(tick) => (
                tick.session_id,
                tick.engine.as_str(),
                json!({
                    "open": tick.link.open,
                    "baud": tick.link.baud,
                    "alive": tick.link.alive,
                    "stale": tick.link.stale,
                    "error": tick.link.error,
                    "port_omitted": true,
                }),
                serde_json::to_value(&tick.counters).unwrap_or(Value::Null),
                tick.telemetry.is_some(),
                tick.wire.total,
                tick.wire.entries.len(),
            ),
            None => (
                0,
                "unknown",
                json!({
                    "open": false,
                    "baud": serde_json::Value::Null,
                    "alive": false,
                    "stale": false,
                    "error": null,
                    "port_omitted": true,
                }),
                Value::Null,
                false,
                0,
                0,
            ),
        };

    json!({
        "schema_version": EXPORT_SCHEMA_VERSION,
        "generated_at_ms": now_ms,
        "reason": reason,
        "session_id": session_id,
        "engine": engine,
        "config": {
            "tick_period_ms": TICK_PERIOD_MS,
            "serial_port_omitted": true,
            "log": {
                "file": LOG_FILE_NAME,
                "max_file_bytes": logging.max_file_bytes,
                "max_files": logging.max_files,
            },
        },
        "link": link,
        "counters": counters,
        "telemetry_present": telemetry_present || v2_telemetry_present,
        "logging": {
            "enabled": logging.enabled,
            "current_file": logging.current_file,
            "current_bytes": logging.current_bytes,
            "retained_files": logging.retained_files,
            "rotations": logging.rotations,
            "records": logging.records,
            "dropped": logging.dropped,
            "write_errors": logging.write_errors,
            "last_error": logging.last_error,
        },
        "wire": {
            "total": wire_total,
            "returned_in_snapshot": wire_returned,
            "exported": exported_frames(wire).len(),
            "max": MAX_EXPORT_FRAMES,
        },
    })
}

fn exported_frames(wire: &[WireEntryDto]) -> &[WireEntryDto] {
    if wire.len() <= MAX_EXPORT_FRAMES {
        return wire;
    }
    &wire[wire.len() - MAX_EXPORT_FRAMES..]
}

fn frames_text(wire: &[WireEntryDto]) -> String {
    let mut text = String::new();
    for entry in exported_frames(wire) {
        // `hex` is already the library's uppercase hex; the line stays one unit per line.
        text.push_str(&format!(
            "{:016x} {} {} {} {} {}\n",
            entry.n, entry.t, entry.dir, entry.tag, entry.len, entry.hex
        ));
    }
    text
}

fn unique_bundle_dir(root: &Path, now_ms: u64) -> PathBuf {
    let first = root.join(now_ms.to_string());
    if !first.exists() {
        return first;
    }
    for suffix in 2..1000u32 {
        let candidate = root.join(format!("{now_ms}-{suffix}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    root.join(format!("{now_ms}-overflow"))
}

fn unique_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The bundle's file list, pinned by tests and by the operator instructions.
#[cfg(test)]
pub const BUNDLE_FILES: [&str; 3] = [SUMMARY_FILE, EVENTS_FILE, FRAMES_FILE];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::{CountersDto, Engine, LinkDto, WireDto};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

    fn test_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-export")
            .join(format!(
                "{name}-{}-{nanos}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed)
            ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("test directory");
        dir
    }

    fn sample_tick() -> TickDto {
        let mut tick = TickDto::idle(Engine::Serial);
        tick.session_id = 4242;
        tick.counters = CountersDto {
            tx_frames: 9,
            rx_frames: 100,
            ..CountersDto::default()
        };
        tick.link = LinkDto {
            open: true,
            port: "COM6".to_string(),
            baud: 115_200,
            alive: true,
            stale: false,
            error: None,
            heartbeat: Default::default(),
        };
        tick.wire = WireDto {
            capacity: 64,
            total: 2,
            missed: 0,
            entries: vec![
                WireEntryDto {
                    n: 1,
                    t: 10,
                    dir: "rx",
                    tag: "telem",
                    len: 24,
                    hex: "5AA50001".to_string(),
                },
                WireEntryDto {
                    n: 2,
                    t: 20,
                    dir: "tx",
                    tag: "ctrl",
                    len: 8,
                    hex: "A55A0001".to_string(),
                },
            ],
        };
        tick
    }

    fn logging_status() -> LogStatusDto {
        LogStatusDto {
            enabled: true,
            dir: Some(r"C:\Users\operator\AppData\Roaming\com.bypass.host.production\logs".to_string()),
            current_file: Some(LOG_FILE_NAME.to_string()),
            current_path: None,
            current_bytes: 2048,
            max_file_bytes: crate::log::LOG_FILE_LIMIT_BYTES,
            max_files: crate::log::LOG_MAX_FILES,
            retained_files: 2,
            rotations: 1,
            records: 12,
            dropped: 0,
            write_errors: 0,
            last_error: None,
            last_write_ms: Some(99),
            export: None,
        }
    }

    #[test]
    fn a_bundle_carries_the_plan_files_and_a_sanitized_summary() {
        let dir = test_dir("bundle");
        let log_path = dir.join(LOG_FILE_NAME);
        fs::write(
            &log_path,
            "{\"ts\":1,\"session_id\":4242,\"level\":\"info\",\"event\":\"a\",\"code\":\"b\",\"data\":{}}\n\
             {\"ts\":2,\"session_id\":4242,\"level\":\"info\",\"event\":\"a\",\"code\":\"b\"\n",
        )
        .expect("log fixture");
        fs::write(
            dir.join("events.1.jsonl"),
            "{\"ts\":0,\"session_id\":4242,\"level\":\"info\",\"event\":\"older\",\"code\":\"b\",\"data\":{}}
",
        )
        .expect("rotated log fixture");
        let tick = sample_tick();
        let bundle = write_bundle(
            &dir,
            1_000,
            "disconnect",
            Some(&tick),
            true,
            &tick.wire.entries,
            &log_path,
            &logging_status(),
        )
        .expect("the bundle is written");

        assert!(bundle.starts_with(dir.join(DIAGNOSTICS_DIR_NAME)));
        for name in BUNDLE_FILES {
            assert!(bundle.join(name).exists(), "missing {name}");
        }
        let summary: Value =
            serde_json::from_str(&fs::read_to_string(bundle.join(SUMMARY_FILE)).expect("summary"))
                .expect("valid JSON");
        assert_eq!(summary["schema_version"], EXPORT_SCHEMA_VERSION);
        assert_eq!(summary["reason"], "disconnect");
        assert_eq!(summary["session_id"], 4242);
        assert_eq!(summary["engine"], "serial");
        assert_eq!(summary["config"]["serial_port_omitted"], true);
        assert_eq!(summary["config"]["log"]["max_files"], 5);
        assert!(summary["link"].get("port").is_none(), "the port is omitted");
        assert_eq!(summary["counters"]["tx_frames"], 9);
        assert!(tick.telemetry.is_none(), "v2 telemetry is kept out of the legacy tick");
        assert_eq!(summary["telemetry_present"], true);
        assert!(summary["logging"].get("dir").is_none(), "no user path in the summary");
        assert_eq!(summary["wire"]["exported"], 2);

        let events = fs::read_to_string(bundle.join(EVENTS_FILE)).expect("events");
        assert_eq!(
            events.lines().count(),
            2,
            "the rotated valid line plus the current valid line; corrupt lines are skipped"
        );
        assert!(events.lines().next().expect("a line").contains("older"));
        let frames = fs::read_to_string(bundle.join(FRAMES_FILE)).expect("frames");
        assert_eq!(frames.lines().count(), 2);
        assert!(frames.contains("5AA50001"));

        let _ = fs::remove_dir_all(&dir);
    }

    /// 03 §4.2/§5.4: the export is evidence, not a display surface. `summary.json` must not
    /// grow a flow value (that would freeze a K-calibrated number into schema 1), and
    /// `last_frames.hex` must keep the wire word, here 20.00 L/min at bytes 14..15.
    #[test]
    fn export_keeps_the_raw_flow_word_and_never_writes_a_calibrated_value() {
        let dir = test_dir("flow-raw");
        let log_path = dir.join(LOG_FILE_NAME);
        fs::write(&log_path, "").expect("empty log");
        let mut tick = sample_tick();
        let hex = "5AA5000000000000000000000000D0070000000000000000";
        tick.wire.total = 1;
        tick.wire.entries = vec![WireEntryDto {
            n: 1,
            t: 10,
            dir: "rx",
            tag: "telem",
            len: 24,
            hex: hex.to_string(),
        }];
        let bundle = write_bundle(
            &dir,
            2_000,
            "disconnect",
            Some(&tick),
            false,
            &tick.wire.entries,
            &log_path,
            &logging_status(),
        )
        .expect("the bundle is written");

        let summary_text =
            fs::read_to_string(bundle.join(SUMMARY_FILE)).expect("summary is readable");
        assert!(
            !summary_text.contains("flow_lpm"),
            "summary.json must not freeze a flow value: {summary_text}"
        );
        let frames = fs::read_to_string(bundle.join(FRAMES_FILE)).expect("frames are readable");
        let line = frames.lines().next().expect("one exported frame");
        assert!(line.ends_with(hex), "the wire word is kept verbatim: {line}");
        assert!(line.contains(" 24 "), "the frame length stays 24 B: {line}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_exports_in_the_same_millisecond_get_distinct_directories() {
        let dir = test_dir("unique");
        let log_path = dir.join(LOG_FILE_NAME);
        fs::write(&log_path, "").expect("empty log");
        let status = logging_status();
        let first = write_bundle(&dir, 5_000, "exit", None, false, &[], &log_path, &status)
            .expect("first bundle");
        let second = write_bundle(&dir, 5_000, "exit", None, false, &[], &log_path, &status)
            .expect("second bundle");
        assert_ne!(first, second);
        assert_eq!(first.file_name().unwrap(), "5000");
        assert_eq!(second.file_name().unwrap(), "5000-2");
        let events = fs::read_to_string(second.join(EVENTS_FILE)).expect("events");
        assert!(events.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn exports_are_pruned_to_the_ten_newest_and_live_logs_survive() {
        assert_eq!(EXPORT_RETENTION, 10);
        let dir = test_dir("retention");
        let log_path = dir.join(LOG_FILE_NAME);
        fs::write(&log_path, "{\"live\":true}\n").expect("live log");
        fs::write(dir.join("events.1.jsonl"), "{\"rotated\":true}\n").expect("rotated log");
        let root = dir.join(DIAGNOSTICS_DIR_NAME);
        fs::create_dir_all(root.join(".tmp-999-1-1")).expect("partial export dir");
        fs::write(root.join(".tmp-999-1-1").join(SUMMARY_FILE), "{}").expect("partial file");
        fs::create_dir_all(root.join("manual-backup")).expect("foreign dir");
        fs::write(root.join("notes.txt"), "keep").expect("foreign file");
        let status = logging_status();

        for index in 0..12u64 {
            write_bundle(
                &dir,
                1_000 + index * 1_000,
                "disconnect",
                None,
                false,
                &[],
                &log_path,
                &status,
            )
            .expect("bundle");
        }

        let mut bundles: Vec<u64> = fs::read_dir(&root)
            .expect("diagnostics readable")
            .flatten()
            .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
            .filter_map(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.parse::<u64>().ok())
            })
            .collect();
        bundles.sort_unstable();
        assert_eq!(
            bundles.len(),
            EXPORT_RETENTION,
            "12 exports leave only {EXPORT_RETENTION} packages"
        );
        assert_eq!(bundles.first().copied(), Some(3_000), "the two oldest are removed");
        assert_eq!(bundles.last().copied(), Some(12_000), "the newest is kept");
        assert!(!root.join("1000").exists());
        assert!(!root.join("2000").exists());
        assert!(root.join("12000").join(SUMMARY_FILE).exists());
        assert!(root.join(".tmp-999-1-1").exists(), "a partial export is not a package");
        assert!(root.join("manual-backup").exists(), "older/foreign directories are left alone");
        assert!(root.join("notes.txt").exists(), "foreign files are left alone");
        assert_eq!(
            fs::read_to_string(&log_path).expect("live log readable"),
            "{\"live\":true}\n",
            "the live current log is never pruned"
        );
        assert!(dir.join("events.1.jsonl").exists(), "rotated live logs are untouched");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_log_file_is_an_empty_events_copy_not_a_failure() {
        let dir = test_dir("no-log");
        let bundle = write_bundle(
            &dir,
            7_000,
            "exit",
            None,
            false,
            &[],
            &dir.join("missing.jsonl"),
            &logging_status(),
        )
        .expect("a fresh install can export");
        assert_eq!(
            fs::read_to_string(bundle.join(EVENTS_FILE)).expect("events"),
            ""
        );
        assert_eq!(fs::read_to_string(bundle.join(FRAMES_FILE)).expect("frames"), "");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_frame_file_is_capped_at_four_hundred_lines() {
        let dir = test_dir("frames");
        let log_path = dir.join(LOG_FILE_NAME);
        fs::write(&log_path, "").expect("empty log");
        let entries: Vec<WireEntryDto> = (0..450u64)
            .map(|n| WireEntryDto {
                n,
                t: n,
                dir: "rx",
                tag: "telem",
                len: 24,
                hex: "00".to_string(),
            })
            .collect();
        let bundle = write_bundle(
            &dir,
            8_000,
            "exit",
            None,
            false,
            &entries,
            &log_path,
            &logging_status(),
        )
        .expect("bundle");
        let frames = fs::read_to_string(bundle.join(FRAMES_FILE)).expect("frames");
        assert_eq!(frames.lines().count(), MAX_EXPORT_FRAMES);
        assert!(frames.lines().next().expect("a line").starts_with(&format!("{:016x}", 50)));
        let _ = fs::remove_dir_all(&dir);
    }
}
