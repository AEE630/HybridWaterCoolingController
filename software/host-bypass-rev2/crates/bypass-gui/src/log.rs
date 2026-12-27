//! M4-S8 JSONL event log (D6/D7).
//!
//! **What this writes.** One JSON object per line with the blueprint's six stable fields —
//! `ts` (host epoch milliseconds), `session_id`, `level`, `event`, `code`, `data`. The events
//! are the plan's list: connection/session boundaries, command and apply outcomes, service runs,
//! telemetry **summaries at 1 Hz plus state changes only** (never a 20 Hz row), link/source word
//! changes, and logger/export errors. Command payloads are logged as the six `CommandDto` duty
//! fields and the switch byte; raw frame hex is not written to the log (D7 keeps raw frames off
//! by default), and no credential or user path is recorded.
//!
//! **Where and how big.** The `logs` directory is beside the program executable.
//! `BYPASS_AUTO_CONFIG_DIR` / `BYPASS_FEED_CONFIG_DIR` can redirect it.
//! One current file `events.jsonl` plus rotated `events.1.jsonl` …
//! `events.4.jsonl` = **5 files total**, each capped at **10 MiB (10 × 1024 × 1024 bytes)**.
//! `D7` says "10 MB × 5"; the cap is named [`LOG_FILE_LIMIT_BYTES`] and a unit test rotates at
//! an injected small size, so the boundary is pinned without writing 10 MiB.
//!
//! **One writer per directory (W-A7).** `FileSink::open` claims `events.lock` in the log
//! directory before it touches `events.*.jsonl`. The claim is `create_new`, so exactly one
//! process wins; the file records the holder's pid and claim time. The loser does not write,
//! does not rotate and does not prune another writer's files: it runs with a disabled logger
//! whose `engine_mode.logging.last_error` starts with `log_lock_held` (`LOG_LOCK_HELD_CODE`),
//! and `enabled: false` already tells the settings page that nothing is being recorded. A
//! claim left behind by a crashed run is reclaimed once the pid it names is gone; a claim
//! with no readable pid row is reclaimed only once it is older than `LOCK_UNREADABLE_GRACE`,
//! because a fresh unreadable file usually means another instance is between its `create_new`
//! and its first write. A clean shutdown removes the claim, so the next start is ordinary.
//!
//! **How it cannot hurt the control path.** [`Logger::record`] only pushes into a bounded
//! in-memory queue (drop-oldest, counted) and returns. Serialization, file append, fsync and
//! rotation all run on one named writer thread that never touches the engine/control lock.
//! A full queue or a disk error is a counted `dropped`/`write_errors` status, never a reason for
//! a command or the tick to wait or fail. [`Logger::observe_tick`] is called after the tick's
//! snapshot has been published; it takes only the logger's own short mutexes.
//!
//! **Diagnostics export.** [`Logger::export_async`] / [`Logger::export_now`] write
//! `diagnostics/<ts>/` (see `export.rs`). There is no new IPC command and no fs/shell plugin:
//! export runs from the Rust side on an explicit session end or app exit, and `engine_mode`
//! appends a read-only `logging` object so the settings page can show status. `engine_mode` is
//! an existing read command; the frozen tick stays at sixteen keys.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};

use crate::dto::{TelemetryDto, TickDto, WireEntryDto};
use crate::engine::now_ms;

/// The log subdirectory, relative to the root containing `config.json`.
pub const LOG_DIR_NAME: &str = "logs";
/// The current file's name.
pub const LOG_FILE_NAME: &str = "events.jsonl";
/// The single-writer claim inside the log directory (W-A7). Not an `events.N.jsonl` file, so
/// pruning and the file count never touch it.
pub const LOG_LOCK_FILE_NAME: &str = "events.lock";
/// Stable reason word at the head of `engine_mode.logging.last_error` when another instance
/// holds the directory: a word, not a sentence, so a script can match it without locale.
pub const LOG_LOCK_HELD_CODE: &str = "log_lock_held";
/// Size cap per file: 10 MiB. D7's "10 MB".
pub const LOG_FILE_LIMIT_BYTES: u64 = 10 * 1024 * 1024;
/// Files kept in total (current + rotated). D7's "保留 5 个".
pub const LOG_MAX_FILES: usize = 5;
/// Bounded queue; drop-oldest once full. 1024 records is several minutes of 1 Hz summaries.
pub const LOG_QUEUE_CAPACITY: usize = 1024;
/// Telemetry summaries are written at most once per second (D7/plan: 1 Hz, not 20 Hz).
pub const TELEMETRY_SUMMARY_INTERVAL_MS: u64 = 1_000;
/// Records the writer drains per lock acquisition.
const WRITER_BATCH: usize = 64;
/// Longest a shutdown/export waits for the queue to drain before reading the file.
const FLUSH_TIMEOUT: Duration = Duration::from_millis(1_500);
/// Longest text field copied into a log record (an ack/refusal, never a payload).
const MAX_TEXT: usize = 240;

/// Log severity. The stable spelling is lowercase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// One event handed to [`Logger::record`]. `session_id` is the shell's session stamp when the
/// caller has one; `0` means "not session-scoped" (the run manager has no `AppState`).
#[derive(Clone, Debug)]
pub struct LogEvent {
    pub level: LogLevel,
    pub event: &'static str,
    pub code: &'static str,
    pub session_id: u64,
    pub data: Value,
}

impl LogEvent {
    pub fn new(level: LogLevel, event: &'static str, code: &'static str, data: Value) -> Self {
        Self {
            level,
            event,
            code,
            session_id: 0,
            data,
        }
    }

    pub fn info(event: &'static str, code: &'static str, data: Value) -> Self {
        Self::new(LogLevel::Info, event, code, data)
    }

    pub fn with_session(mut self, session_id: u64) -> Self {
        self.session_id = session_id;
        self
    }
}

/// The export record `engine_mode.logging.export` carries. Path is under the app-data
/// directory (D6); no other path is ever written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExportStatusDto {
    pub path: String,
    pub generated_at_ms: u64,
    pub reason: String,
    pub ok: bool,
    pub error: Option<String>,
}

/// `engine_mode`'s appended `logging` object (append-only; no command, no tick key).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LogStatusDto {
    pub enabled: bool,
    pub dir: Option<String>,
    pub current_file: Option<String>,
    pub current_path: Option<String>,
    pub current_bytes: u64,
    pub max_file_bytes: u64,
    pub max_files: usize,
    pub retained_files: usize,
    pub rotations: u64,
    pub records: u64,
    pub dropped: u64,
    pub write_errors: u64,
    pub last_error: Option<String>,
    pub last_write_ms: Option<u64>,
    pub export: Option<ExportStatusDto>,
}

/// Limits and location. Tests inject a small `max_file_bytes`; production uses
/// [`LOG_FILE_LIMIT_BYTES`] and [`LOG_MAX_FILES`].
#[derive(Clone, Debug)]
pub struct LogSettings {
    pub dir: PathBuf,
    pub max_file_bytes: u64,
    pub max_files: usize,
    pub queue_capacity: usize,
}

impl LogSettings {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            max_file_bytes: LOG_FILE_LIMIT_BYTES,
            max_files: LOG_MAX_FILES,
            queue_capacity: LOG_QUEUE_CAPACITY,
        }
    }

    #[cfg(test)]
    pub fn with_limits(mut self, max_file_bytes: u64, max_files: usize) -> Self {
        self.max_file_bytes = max_file_bytes.max(1);
        self.max_files = max_files.max(1);
        self
    }
}

struct QueuedRecord {
    ts: u64,
    session_id: u64,
    level: LogLevel,
    event: &'static str,
    code: &'static str,
    data: Value,
}

#[derive(Serialize)]
struct RecordRef<'a> {
    ts: u64,
    session_id: u64,
    level: &'a str,
    event: &'a str,
    code: &'a str,
    data: &'a Value,
}

struct Queue {
    pending: VecDeque<QueuedRecord>,
    in_flight: usize,
    closed: bool,
    dropped: u64,
    written: u64,
    write_errors: u64,
    last_error: Option<String>,
    last_write_ms: Option<u64>,
    current_bytes: u64,
    retained_files: usize,
    rotations: u64,
    export: Option<ExportStatusDto>,
}

impl Queue {
    fn new() -> Self {
        Self {
            pending: VecDeque::new(),
            in_flight: 0,
            closed: false,
            dropped: 0,
            written: 0,
            write_errors: 0,
            last_error: None,
            last_write_ms: None,
            current_bytes: 0,
            retained_files: 0,
            rotations: 0,
            export: None,
        }
    }
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
}

impl Shared {
    fn new() -> Self {
        Self {
            queue: Mutex::new(Queue::new()),
            wake: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The telemetry state-change fingerprint: a change in any of these is a state change worth a
/// row. Applied duties are deliberately absent (auto would turn that into 20 Hz writing); the
/// 1 Hz summary carries them.
#[derive(Clone, PartialEq, Eq)]
struct TelemetryFingerprint {
    owner: u8,
    oc_latched: bool,
    adc_ok: bool,
    aht_ok: bool,
    ina_ok: bool,
    status_flags: u8,
}

#[derive(Clone, PartialEq, Eq)]
struct LinkFingerprint {
    open: bool,
    alive: bool,
    stale: bool,
    error: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
struct SourceFingerprint {
    status: &'static str,
    detail: Option<&'static str>,
}

#[derive(Default)]
struct Observer {
    seen: bool,
    session_id: u64,
    link: Option<LinkFingerprint>,
    telemetry: Option<TelemetryFingerprint>,
    source: Option<SourceFingerprint>,
    last_summary_ms: u64,
}

/// The process-wide writer handle. Cloning is not needed; hold it in an `Arc`.
pub struct Logger {
    enabled: bool,
    settings: LogSettings,
    shared: Arc<Shared>,
    writer: Mutex<Option<JoinHandle<()>>>,
    observer: Mutex<Observer>,
}

impl Logger {
    /// The production logger uses `logs/` beside the executable or under the config override.
    pub fn production() -> Arc<Self> {
        let Some(base) = crate::program_files::config_dir() else {
            return Arc::new(Self::disabled_with_error(
                LogSettings::new(""),
                Some(
                    "无法定位程序目录，日志未启用。"
                        .to_string(),
                ),
            ));
        };
        Self::for_dir(base.join(LOG_DIR_NAME))
    }

    /// A logger for an explicit directory (tests and portable runs).
    pub fn for_dir(dir: impl Into<PathBuf>) -> Arc<Self> {
        Self::with_settings(LogSettings::new(dir))
    }

    pub fn with_settings(settings: LogSettings) -> Arc<Self> {
        match FileSink::open(&settings) {
            Ok(sink) => Self::start(settings, Box::new(sink)),
            // W-A7: a second instance on the same `logs/` keeps running, writes nothing and
            // says why in `engine_mode.logging.last_error`. `enabled: false` is the status the
            // settings page already renders as "未启用"; the word is the machine-readable half.
            Err(OpenFailure::Locked { pid }) => Arc::new(Self::disabled_with_error(
                settings,
                Some(format!(
                    "{LOG_LOCK_HELD_CODE}：另一个实例（pid {pid}）正在写这个日志目录；本实例\
                     不写 events.*.jsonl，也不轮转。"
                )),
            )),
            Err(OpenFailure::Io(error)) => Arc::new(Self::disabled_with_error(
                settings,
                Some(format!("日志目录不可写：{error}")),
            )),
        }
    }

    /// No thread, no file. Every command path can keep a logger without a test touching disk.
    pub fn disabled() -> Arc<Self> {
        Arc::new(Self::disabled_with_error(
            LogSettings::new(LOG_DIR_NAME),
            None,
        ))
    }

    fn disabled_with_error(settings: LogSettings, error: Option<String>) -> Self {
        let shared = Shared::new();
        {
            let mut queue = shared.lock();
            queue.last_error = error;
        }
        Self {
            enabled: false,
            settings,
            shared: Arc::new(shared),
            writer: Mutex::new(None),
            observer: Mutex::new(Observer::default()),
        }
    }

    fn start(settings: LogSettings, sink: Box<dyn LineSink>) -> Arc<Self> {
        let shared = Arc::new(Shared::new());
        {
            let stats = sink.stats();
            let mut queue = shared.lock();
            queue.current_bytes = stats.current_bytes;
            queue.retained_files = stats.retained_files;
            queue.rotations = stats.rotations;
        }
        let worker_shared = Arc::clone(&shared);
        let spawned = thread::Builder::new()
            .name("bypass-jsonl".to_string())
            .spawn(move || writer_loop(worker_shared, sink));
        let writer = match spawned {
            Ok(handle) => Some(handle),
            Err(error) => {
                let mut queue = shared.lock();
                queue.last_error = Some(format!("日志线程启动失败：{error}"));
                None
            }
        };
        let enabled = writer.is_some();
        Arc::new(Self {
            enabled,
            settings,
            shared,
            writer: Mutex::new(writer),
            observer: Mutex::new(Observer::default()),
        })
    }

    #[cfg(test)]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Enqueue one record. This is the only call a command/tick path makes; it never formats,
    /// opens a file or waits for the writer.
    pub fn record(&self, event: LogEvent) {
        if !self.enabled {
            return;
        }
        let mut queue = self.shared.lock();
        if queue.pending.len() >= self.settings.queue_capacity.max(1) {
            queue.pending.pop_front();
            queue.dropped = queue.dropped.saturating_add(1);
        }
        queue.pending.push_back(QueuedRecord {
            ts: now_ms(),
            session_id: event.session_id,
            level: event.level,
            event: event.event,
            code: event.code,
            data: event.data,
        });
        self.shared.wake.notify_one();
    }

    /// Observe one published tick: emit state-change rows and at most one summary per second.
    /// Called after `AppState::publish`, outside the engine lock.
    pub fn observe_tick(&self, tick: &TickDto) {
        if !self.enabled {
            return;
        }
        let mut events: Vec<LogEvent> = Vec::new();
        {
            let mut observer = self
                .observer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            let link = LinkFingerprint {
                open: tick.link.open,
                alive: tick.link.alive,
                stale: tick.link.stale,
                error: tick.link.error.clone(),
            };
            let source = SourceFingerprint {
                status: tick.source.status.as_str(),
                detail: tick.source.detail.map(|detail| detail.as_str()),
            };
            let telemetry = tick.telemetry.as_ref().map(telemetry_fingerprint);

            if !observer.seen {
                observer.seen = true;
                observer.session_id = tick.session_id;
                observer.link = Some(link);
                observer.telemetry = telemetry;
                observer.source = Some(source);
                observer.last_summary_ms = tick.produced_at_ms;
                return;
            }

            if observer.session_id != tick.session_id {
                observer.session_id = tick.session_id;
                events.push(
                    LogEvent::info(
                        "session",
                        "observed",
                        json!({ "session_id": tick.session_id }),
                    )
                    .with_session(tick.session_id),
                );
            }
            if observer.link.as_ref() != Some(&link) {
                let healthy = link.open && link.alive && !link.stale;
                events.push(
                    LogEvent::new(
                        if healthy { LogLevel::Info } else { LogLevel::Warn },
                        "link",
                        "state_change",
                        json!({
                            "open": link.open,
                            "alive": link.alive,
                            "stale": link.stale,
                            "error": link.error,
                        }),
                    )
                    .with_session(tick.session_id),
                );
                observer.link = Some(link);
            }
            if observer.source.as_ref() != Some(&source) {
                events.push(
                    LogEvent::new(
                        if source.status == "live" {
                            LogLevel::Info
                        } else {
                            LogLevel::Warn
                        },
                        "source",
                        "state_change",
                        json!({
                            "status": source.status,
                            "detail": source.detail,
                            "power_w": tick.source.power_w,
                            "age_ms": tick.source.age_ms,
                        }),
                    )
                    .with_session(tick.session_id),
                );
                observer.source = Some(source);
            }
            if observer.telemetry != telemetry {
                if let Some(data) = tick.telemetry.as_ref().map(telemetry_state_json) {
                    let abnormal = tick.telemetry.as_ref().is_some_and(|telemetry| {
                        telemetry.oc_latched
                            || !telemetry.adc_ok
                            || !telemetry.aht_ok
                            || !telemetry.ina_ok
                            || telemetry.owner == 2
                    });
                    events.push(
                        LogEvent::new(
                            if abnormal { LogLevel::Warn } else { LogLevel::Info },
                            "telemetry",
                            "state_change",
                            data,
                        )
                        .with_session(tick.session_id),
                    );
                }
                observer.telemetry = telemetry;
            }

            let due = tick
                .produced_at_ms
                .saturating_sub(observer.last_summary_ms)
                >= TELEMETRY_SUMMARY_INTERVAL_MS;
            if due {
                observer.last_summary_ms = tick.produced_at_ms;
                if let Some(telemetry) = tick.telemetry.as_ref() {
                    events.push(
                        LogEvent::info("telemetry", "summary", summary_json(tick, telemetry))
                            .with_session(tick.session_id),
                    );
                }
            }
        }
        for event in events {
            self.record(event);
        }
    }

    /// Current status for `engine_mode.logging`.
    pub fn status(&self) -> LogStatusDto {
        let queue = self.shared.lock();
        LogStatusDto {
            enabled: self.enabled,
            dir: Some(self.settings.dir.to_string_lossy().into_owned()),
            current_file: if self.enabled {
                Some(LOG_FILE_NAME.to_string())
            } else {
                None
            },
            current_path: if self.enabled {
                Some(
                    self.settings
                        .dir
                        .join(LOG_FILE_NAME)
                        .to_string_lossy()
                        .into_owned(),
                )
            } else {
                None
            },
            current_bytes: queue.current_bytes,
            max_file_bytes: self.settings.max_file_bytes,
            max_files: self.settings.max_files,
            retained_files: queue.retained_files,
            rotations: queue.rotations,
            records: queue.written,
            dropped: queue.dropped,
            write_errors: queue.write_errors,
            last_error: queue.last_error.clone(),
            last_write_ms: queue.last_write_ms,
            export: queue.export.clone(),
        }
    }

    /// Wait until the writer has drained the queue (bounded). Used before export and at exit.
    pub fn flush(&self, timeout: Duration) -> bool {
        if !self.enabled {
            return true;
        }
        let deadline = Instant::now() + timeout;
        let mut queue = self.shared.lock();
        while !queue.pending.is_empty() || queue.in_flight > 0 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (guard, _) = self
                .shared
                .wake
                .wait_timeout(queue, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue = guard;
        }
        true
    }

    /// Write one diagnostics bundle now. Runs on the caller's thread; command paths use
    /// [`Logger::export_async`] instead so a slow disk never delays a disconnect ack.
    pub fn export_now(
        &self,
        snapshot: Option<Arc<TickDto>>,
        wire: Vec<WireEntryDto>,
        reason: &'static str,
        v2_telemetry_present: bool,
    ) {
        if !self.enabled {
            return;
        }
        self.flush(FLUSH_TIMEOUT);
        let now = now_ms();
        let status = self.status();
        let events_path = self.settings.dir.join(LOG_FILE_NAME);
        let result = crate::export::write_bundle(
            &self.settings.dir,
            now,
            reason,
            snapshot.as_deref(),
            v2_telemetry_present,
            &wire,
            &events_path,
            &status,
        );
        let (ok, path, error) = match result {
            Ok(path) => (true, path.to_string_lossy().into_owned(), None),
            Err(error) => (false, String::new(), Some(error)),
        };
        let export = ExportStatusDto {
            path: path.clone(),
            generated_at_ms: now,
            reason: reason.to_string(),
            ok,
            error: error.clone(),
        };
        {
            let mut queue = self.shared.lock();
            queue.export = Some(export);
        }
        self.record(if ok {
            LogEvent::info(
                "export",
                "completed",
                json!({ "reason": reason, "path": path, "ok": true }),
            )
        } else {
            LogEvent::new(
                LogLevel::Error,
                "export",
                "failed",
                json!({ "reason": reason, "error": error, "ok": false }),
            )
        });
    }

    /// Export on a short-lived thread; the caller (a Tauri command) returns immediately.
    pub fn export_async(
        self: &Arc<Self>,
        snapshot: Option<Arc<TickDto>>,
        wire: Vec<WireEntryDto>,
        reason: &'static str,
        v2_telemetry_present: bool,
    ) {
        if !self.enabled {
            return;
        }
        let logger = Arc::clone(self);
        let _ = thread::Builder::new()
            .name(format!("bypass-export-{reason}"))
            .spawn(move || logger.export_now(snapshot, wire, reason, v2_telemetry_present));
    }

    /// Stop the writer after draining. Idempotent. Called explicitly on app exit and by `Drop`.
    pub fn shutdown(&self) {
        let handle = {
            let mut writer = self
                .writer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            {
                let mut queue = self.shared.lock();
                queue.closed = true;
                self.shared.wake.notify_all();
            }
            writer.take()
        };
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

impl Drop for Logger {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn writer_loop(shared: Arc<Shared>, mut sink: Box<dyn LineSink>) {
    loop {
        let batch = {
            let mut queue = shared.lock();
            while queue.pending.is_empty() && !queue.closed {
                queue = shared
                    .wake
                    .wait(queue)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            if queue.pending.is_empty() && queue.closed {
                break;
            }
            let take = queue.pending.len().min(WRITER_BATCH);
            queue.in_flight = queue.in_flight.saturating_add(take);
            queue.pending.drain(..take).collect::<Vec<_>>()
        };

        let mut written = 0u64;
        let mut batch_error: Option<String> = None;
        for record in &batch {
            let refs = RecordRef {
                ts: record.ts,
                session_id: record.session_id,
                level: record.level.as_str(),
                event: record.event,
                code: record.code,
                data: &record.data,
            };
            match serde_json::to_string(&refs) {
                Ok(line) => match sink.append(&line) {
                    Ok(()) => written = written.saturating_add(1),
                    Err(error) => {
                        batch_error = Some(error.to_string());
                        break;
                    }
                },
                Err(error) => {
                    batch_error = Some(format!("记录序列化失败：{error}"));
                }
            }
        }
        if let Err(error) = sink.flush() {
            if batch_error.is_none() {
                batch_error = Some(error.to_string());
            }
        }
        // An append (or serialization) failure abandons the rest of the batch. Those rows are
        // lost, so they are terminal exactly like a queue overflow and must show up in
        // `dropped`; otherwise `in_flight` would drain without the loss ever being counted.
        let unwritten = (batch.len() as u64).saturating_sub(written);
        let stats = sink.stats();
        {
            let mut queue = shared.lock();
            // Every dequeued row is now terminal — written or explicitly counted as dropped —
            // so `flush()` only observes zero `in_flight` once the loss is reflected in status.
            queue.in_flight = queue.in_flight.saturating_sub(batch.len());
            queue.written = queue.written.saturating_add(written);
            queue.dropped = queue.dropped.saturating_add(unwritten);
            queue.current_bytes = stats.current_bytes;
            queue.retained_files = stats.retained_files;
            queue.rotations = stats.rotations;
            if written > 0 {
                queue.last_write_ms = Some(now_ms());
            }
            if let Some(error) = batch_error {
                queue.write_errors = queue.write_errors.saturating_add(1);
                queue.last_error = Some(error);
            }
        }
        shared.wake.notify_all();
    }
}

/// The writer's file operations. Injectable so the non-blocking test can hold the writer on a
/// gate while records keep returning.
trait LineSink: Send {
    fn append(&mut self, line: &str) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()>;
    fn stats(&self) -> SinkStats;
}

#[derive(Clone, Copy, Default)]
struct SinkStats {
    current_bytes: u64,
    retained_files: usize,
    rotations: u64,
}

/// Why [`FileSink::open`] could not start writing.
#[derive(Debug)]
enum OpenFailure {
    /// Another live process holds `events.lock`; this process logs nothing and says so.
    Locked { pid: u32 },
    /// The directory or one of its files refused the open (permissions, missing disk).
    Io(io::Error),
}

/// How often [`SinkLock::acquire`] retries after removing a claim it judged stale.
const LOCK_ATTEMPTS: usize = 3;
/// A claim whose pid row cannot be read is reclaimed only once it is older than this: a fresh
/// unreadable file usually means another instance is between its `create_new` and its write.
const LOCK_UNREADABLE_GRACE: Duration = Duration::from_secs(2);

/// The directory's single-writer claim. Owning this value is what makes a [`FileSink`] the
/// writer for that directory; dropping it (the writer thread ends) removes the claim, so a
/// later start is ordinary. A process killed without dropping leaves the file behind and the
/// next start reclaims it through [`claim_is_stale`].
struct SinkLock {
    path: PathBuf,
}

impl SinkLock {
    /// Claim `dir/events.lock` for this process, reclaiming a stale one.
    fn acquire(dir: &Path) -> Result<Self, OpenFailure> {
        let path = dir.join(LOG_LOCK_FILE_NAME);
        for _ in 0..LOCK_ATTEMPTS {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    // pid first, then claim time. Diagnostics only: the pid row is what a
                    // later start reads to decide whether this claim is still alive.
                    let claim = format!("{}\n{}\n", std::process::id(), now_ms());
                    let _ = file.write_all(claim.as_bytes());
                    let _ = file.sync_all();
                    return Ok(Self { path });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    let Some(bytes) = fs::read(&path).ok() else {
                        // The claim vanished between the two calls; try to win it ourselves.
                        continue;
                    };
                    if !claim_is_stale(&path, &bytes) {
                        return Err(OpenFailure::Locked {
                            pid: parse_lock_pid(&bytes).unwrap_or(0),
                        });
                    }
                    // Remove exactly the claim that was judged stale. A file that changed hands
                    // in between is left alone and re-evaluated from scratch.
                    if fs::read(&path).ok().as_deref() != Some(bytes.as_slice()) {
                        continue;
                    }
                    match fs::remove_file(&path) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(OpenFailure::Io(error)),
                    }
                }
                Err(error) => return Err(OpenFailure::Io(error)),
            }
        }
        // Lost every race: report the directory as held rather than writing beside an owner
        // this process could not name.
        Err(OpenFailure::Locked { pid: 0 })
    }
}

impl Drop for SinkLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// The holder's pid row, when the claim has a readable one.
fn parse_lock_pid(bytes: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(bytes).ok()?;
    text.lines().next()?.trim().parse::<u32>().ok()
}

/// A claim is stale when the pid it names is gone. A claim with no readable pid row is stale
/// only once it is old enough that no live instance could still be writing it.
fn claim_is_stale(path: &Path, bytes: &[u8]) -> bool {
    match parse_lock_pid(bytes) {
        Some(pid) => !pid_alive(pid),
        None => fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .map(|age| age >= LOCK_UNREADABLE_GRACE)
            .unwrap_or(false),
    }
}

/// Is `pid` still running? The answer only decides whether a lock file is stale, so an
/// unanswerable pid counts as alive: never steal a claim this process cannot prove dead.
#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use std::ffi::c_void;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const ERROR_INVALID_PARAMETER: u32 = 87;
    unsafe extern "system" {
        #[link_name = "OpenProcess"]
        fn open_process(desired_access: u32, inherit_handle: i32, process_id: u32) -> *mut c_void;
        #[link_name = "GetLastError"]
        fn get_last_error() -> u32;
        #[link_name = "CloseHandle"]
        fn close_handle(handle: *mut c_void) -> i32;
    }
    if pid == 0 {
        return false;
    }
    if pid == std::process::id() {
        // The common double-open: this very process already holds a claim on the directory.
        return true;
    }
    unsafe {
        let handle = open_process(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            // "No such process" is the only proof of death; access denied means it exists.
            return get_last_error() != ERROR_INVALID_PARAMETER;
        }
        close_handle(handle);
        true
    }
}

#[cfg(not(windows))]
fn pid_alive(pid: u32) -> bool {
    pid != 0 && Path::new(&format!("/proc/{pid}")).exists()
}

/// The on-disk JSONL writer: one current file plus bounded rotated files. Rotation is
/// best-effort: a failed rename is counted but never stops appends to the current file.
struct FileSink {
    dir: PathBuf,
    max_bytes: u64,
    max_files: usize,
    /// The directory's single-writer claim, held for the sink's whole life. Never read: owning
    /// it is the point, and dropping it releases the directory for the next start.
    _lock: SinkLock,
    file: Option<File>,
    current_bytes: u64,
    retained_files: usize,
    rotations: u64,
    last_open_error: Option<String>,
}

impl FileSink {
    fn open(settings: &LogSettings) -> Result<Self, OpenFailure> {
        fs::create_dir_all(&settings.dir).map_err(OpenFailure::Io)?;
        // W-A7: claim the directory before anything else touches `events.*.jsonl`. A second
        // instance must not prune, rotate or append beside a live writer.
        let lock = SinkLock::acquire(&settings.dir)?;
        let mut sink = Self {
            dir: settings.dir.clone(),
            max_bytes: settings.max_file_bytes.max(1),
            max_files: settings.max_files.max(1),
            _lock: lock,
            file: None,
            current_bytes: 0,
            retained_files: 0,
            rotations: 0,
            last_open_error: None,
        };
        // A config with fewer files must not leave older rotations behind.
        sink.remove_beyond_cap();
        let path = sink.current_path();
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(OpenFailure::Io)?;
        sink.current_bytes = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        sink.file = Some(file);
        sink.retained_files = sink.count_files();
        if sink.current_bytes >= sink.max_bytes && sink.current_bytes > 0 {
            sink.rotate().map_err(OpenFailure::Io)?;
        }
        Ok(sink)
    }

    fn current_path(&self) -> PathBuf {
        self.dir.join(LOG_FILE_NAME)
    }

    fn rotated_path(&self, index: usize) -> PathBuf {
        self.dir.join(format!("events.{index}.jsonl"))
    }

    /// Remove every `events.N.jsonl` with `N >= max_files`. A previous configuration with a
    /// larger cap must not leave files behind that the current status says are not there.
    fn remove_beyond_cap(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(index) = name
                .strip_prefix("events.")
                .and_then(|rest| rest.strip_suffix(".jsonl"))
                .and_then(|digits| digits.parse::<usize>().ok())
            else {
                continue;
            };
            if index >= self.max_files {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    fn count_files(&self) -> usize {
        let mut count = usize::from(self.current_path().exists());
        for index in 1..self.max_files {
            if self.rotated_path(index).exists() {
                count += 1;
            }
        }
        count
    }

    /// Rotate now. The destination is removed first because Windows `rename` fails when the
    /// target exists; a failure leaves the current file open for append.
    fn rotate(&mut self) -> io::Result<()> {
        self.file = None;
        let current = self.current_path();
        if self.max_files <= 1 {
            match fs::remove_file(&current) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        } else {
            let last = self.max_files - 1;
            for index in (1..last).rev() {
                let from = self.rotated_path(index);
                let to = self.rotated_path(index + 1);
                if from.exists() {
                    if to.exists() {
                        let _ = fs::remove_file(&to);
                    }
                    if let Err(error) = fs::rename(&from, &to) {
                        return Err(error);
                    }
                }
            }
            if current.exists() {
                let to = self.rotated_path(1);
                if to.exists() {
                    let _ = fs::remove_file(&to);
                }
                if let Err(error) = fs::rename(&current, &to) {
                    return Err(error);
                }
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&current)?;
        self.file = Some(file);
        self.current_bytes = 0;
        self.rotations = self.rotations.saturating_add(1);
        self.retained_files = self.count_files();
        Ok(())
    }

    fn reopen(&mut self) -> io::Result<()> {
        if self.file.is_some() {
            return Ok(());
        }
        let path = self.current_path();
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        self.current_bytes = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        self.file = Some(file);
        self.retained_files = self.count_files();
        Ok(())
    }
}

impl LineSink for FileSink {
    fn append(&mut self, line: &str) -> io::Result<()> {
        let bytes = line.len() as u64 + 1;
        if self.current_bytes > 0 && self.current_bytes.saturating_add(bytes) > self.max_bytes {
            if let Err(error) = self.rotate() {
                self.last_open_error = Some(format!("轮转失败：{error}"));
                // Keep appending to the old file if it is still open; reopen otherwise.
                self.reopen()?;
            }
        } else {
            self.reopen()?;
        }
        let write = match self.file.as_mut() {
            Some(file) => file
                .write_all(line.as_bytes())
                .and_then(|_| file.write_all(b"\n")),
            None => Err(io::Error::new(
                io::ErrorKind::Other,
                self.last_open_error
                    .clone()
                    .unwrap_or_else(|| "日志文件未打开".to_string()),
            )),
        };
        if let Err(error) = write {
            self.file = None;
            return Err(error);
        }
        self.current_bytes = self.current_bytes.saturating_add(bytes);
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.file.as_mut() {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }

    fn stats(&self) -> SinkStats {
        SinkStats {
            current_bytes: self.current_bytes,
            retained_files: self.retained_files,
            rotations: self.rotations,
        }
    }
}

/// A reader that yields only well-formed JSON-object lines. A partial final line (a crash in the
/// middle of a write) and any malformed line are skipped and counted, never returned. Readers
/// (export and diagnostics) use this; the writer itself never reads.
pub fn read_valid_lines(path: &Path) -> io::Result<(Vec<String>, usize)> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
        Err(error) => return Err(error),
    };
    let mut reader = BufReader::new(file);
    let mut valid = Vec::new();
    let mut skipped = 0usize;
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        let read = reader.read_until(b'\n', &mut buffer)?;
        if read == 0 {
            break;
        }
        while matches!(buffer.last(), Some(b'\n') | Some(b'\r')) {
            buffer.pop();
        }
        if buffer.is_empty() {
            skipped = skipped.saturating_add(1);
            continue;
        }
        match serde_json::from_slice::<Value>(&buffer) {
            Ok(Value::Object(_)) => {
                valid.push(String::from_utf8_lossy(&buffer).into_owned());
            }
            _ => skipped = skipped.saturating_add(1),
        }
    }
    Ok((valid, skipped))
}

fn telemetry_fingerprint(telemetry: &TelemetryDto) -> TelemetryFingerprint {
    TelemetryFingerprint {
        owner: telemetry.owner,
        oc_latched: telemetry.oc_latched,
        adc_ok: telemetry.adc_ok,
        aht_ok: telemetry.aht_ok,
        ina_ok: telemetry.ina_ok,
        status_flags: telemetry.status_flags,
    }
}

fn telemetry_state_json(telemetry: &TelemetryDto) -> Value {
    json!({
        "owner": telemetry.owner,
        "owner_name": telemetry.owner_name,
        "oc_latched": telemetry.oc_latched,
        "adc_ok": telemetry.adc_ok,
        "aht_ok": telemetry.aht_ok,
        "ina_ok": telemetry.ina_ok,
        "status_flags": telemetry.status_flags,
        "applied_pump_a_duty": telemetry.applied_pump_a_duty,
        "applied_pump_b_duty": telemetry.applied_pump_b_duty,
        "applied_fan_duty": telemetry.applied_fan_duty,
    })
}

fn summary_json(tick: &TickDto, telemetry: &TelemetryDto) -> Value {
    json!({
        "link_open": tick.link.open,
        "link_alive": tick.link.alive,
        "link_stale": tick.link.stale,
        "frame_index": telemetry.frame_index,
        "age_ms": telemetry.age_ms,
        "t_water_in_c": telemetry.t_water_in_c,
        "t_water_out_c": telemetry.t_water_out_c,
        "t_ambient_c": telemetry.t_ambient_c,
        "delta_t_c": telemetry.delta_t_c,
        "rpm_pump_a": telemetry.rpm_pump_a,
        "rpm_pump_b": telemetry.rpm_pump_b,
        "rpm_fan": telemetry.rpm_fan,
        "flow_lpm": telemetry.flow_lpm,
        "current_ma": telemetry.current_ma,
        "adc_ok": telemetry.adc_ok,
        "aht_ok": telemetry.aht_ok,
        "ina_ok": telemetry.ina_ok,
        "oc_latched": telemetry.oc_latched,
        "status_flags": telemetry.status_flags,
        "owner": telemetry.owner,
        "owner_name": telemetry.owner_name,
        "applied_pump_a_duty": telemetry.applied_pump_a_duty,
        "applied_pump_b_duty": telemetry.applied_pump_b_duty,
        "applied_fan_duty": telemetry.applied_fan_duty,
        "source_status": tick.source.status.as_str(),
        "source_age_ms": tick.source.age_ms,
        "source_power_w": tick.source.power_w,
    })
}

/// Truncate an ack/refusal for a log record. Never applied to a payload.
pub fn bounded(text: &str) -> String {
    if text.chars().count() <= MAX_TEXT {
        return text.to_string();
    }
    let mut out: String = text.chars().take(MAX_TEXT).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dto::{CountersDto, Engine, LinkDto, NoteDto};
    use crate::source_state::{SourceDto, SourceStatus};
    use serde_json::Value;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Condvar;

    static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

    fn test_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join(format!(
                "{name}-{}-{nanos}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed)
            ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn wait_until(mut check: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if check() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        check()
    }

    fn sample_telemetry() -> TelemetryDto {
        TelemetryDto {
            frame_index: 7,
            age_ms: 40,
            t_water_in_c: 24.5,
            t_water_out_c: 31.0,
            t_ambient_c: 22.0,
            delta_t_c: 6.5,
            rpm_pump_a: 2100,
            rpm_pump_b: 2050,
            rpm_fan: 900,
            flow_lpm: 1.25,
            current_ma: 420,
            adc_ok: true,
            aht_ok: true,
            ina_ok: true,
            oc_latched: false,
            sw_pump_a: true,
            sw_pump_b: true,
            sw_fan: true,
            status_flags: 0x07,
            owner: 1,
            owner_name: "host",
            applied_pump_a_duty: 42,
            applied_pump_b_duty: 42,
            applied_fan_duty: 55,
        }
    }

    fn sample_tick(seq: u64, produced_at_ms: u64) -> TickDto {
        let mut tick = TickDto::idle(Engine::Serial);
        tick.seq = seq;
        tick.produced_at_ms = produced_at_ms;
        tick.session_id = 99;
        tick.link = LinkDto {
            open: true,
            port: "COM6".to_string(),
            baud: 115_200,
            alive: true,
            stale: false,
            error: None,
            heartbeat: Default::default(),
        };
        tick.telemetry = Some(sample_telemetry());
        tick.source = SourceDto {
            status: SourceStatus::Live,
            age_ms: Some(400),
            ..SourceDto::default()
        };
        tick.counters = CountersDto::default();
        tick.note = NoteDto::default();
        tick
    }

    #[test]
    fn record_schema_is_six_stable_fields_one_object_per_line() {
        let dir = test_dir("schema");
        let logger = Logger::for_dir(&dir);
        assert!(logger.is_enabled(), "{}", logger.status().last_error.unwrap_or_default());
        logger.record(
            LogEvent::info(
                "command",
                "apply_ok",
                json!({ "pump_a": 42, "switches": 7, "seq": 3 }),
            )
            .with_session(1234),
        );
        logger.flush(FLUSH_TIMEOUT);
        let path = dir.join(LOG_FILE_NAME);
        assert!(wait_until(|| fs::metadata(&path).map(|m| m.len() > 0).unwrap_or(false)));
        let text = fs::read_to_string(&path).expect("the log line is written");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1);
        let value: Value = serde_json::from_str(lines[0]).expect("one JSON object per line");
        let mut keys: Vec<&str> = value
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["code", "data", "event", "level", "session_id", "ts"]);
        assert!(
            lines[0].starts_with("{\"ts\":") && lines[0].contains("\"session_id\":"),
            "the writer keeps the blueprint field order: {}",
            lines[0]
        );
        assert!(value["ts"].as_u64().is_some(), "ts is host epoch milliseconds");
        assert_eq!(value["session_id"], 1234);
        assert_eq!(value["level"], "info");
        assert_eq!(value["event"], "command");
        assert_eq!(value["code"], "apply_ok");
        assert_eq!(value["data"]["pump_a"], 42);
        assert!(value.get("hex").is_none(), "no raw frame field exists");
        logger.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotation_happens_at_the_injected_boundary_and_keeps_the_file_cap() {
        let dir = test_dir("rotation");
        fs::create_dir_all(&dir).expect("creates the test dir");
        fs::write(dir.join("events.9.jsonl"), b"stale
").expect("stale rotation");
        let settings = LogSettings::new(&dir).with_limits(160, 3);
        let logger = Logger::with_settings(settings);
        assert!(logger.is_enabled());
        for index in 0..12 {
            logger.record(LogEvent::info(
                "test",
                "row",
                json!({ "index": index, "padding": "x".repeat(24) }),
            ));
        }
        logger.flush(FLUSH_TIMEOUT);
        logger.shutdown();

        assert!(dir.join(LOG_FILE_NAME).exists());
        assert!(dir.join("events.1.jsonl").exists());
        assert!(dir.join("events.2.jsonl").exists());
        assert!(!dir.join("events.3.jsonl").exists(), "max_files=3 caps the set");
        assert!(!dir.join("events.9.jsonl").exists(), "a stale larger-cap rotation is removed");
        let mut files = 0usize;
        for entry in fs::read_dir(&dir).expect("the log directory is readable") {
            let entry = entry.expect("an entry");
            if entry.file_name().to_string_lossy().starts_with("events.") {
                files += 1;
                let len = entry.metadata().expect("metadata").len();
                assert!(
                    len <= 160,
                    "{} exceeded the injected 160-byte cap: {len}",
                    entry.file_name().to_string_lossy()
                );
            }
        }
        assert_eq!(files, 3, "current + 2 rotated files");
    }

    #[test]
    fn a_line_exactly_at_the_cap_does_not_rotate_and_one_byte_more_does() {
        let dir = test_dir("boundary");
        // A record line is deterministic enough to compute its length: serialize once.
        let record = RecordRef {
            ts: 1,
            session_id: 0,
            level: "info",
            event: "test",
            code: "row",
            data: &json!({}),
        };
        let line = serde_json::to_string(&record).expect("serializes");
        let exact = line.len() as u64 + 1;
        let mut sink = FileSink::open(&LogSettings::new(&dir).with_limits(exact, 3)).expect("opens");
        sink.append(&line).expect("first line");
        assert_eq!(sink.stats().rotations, 0, "exactly at the cap is still one file");
        sink.append(&line).expect("second line overflows");
        assert_eq!(sink.stats().rotations, 1, "one byte over rotates");
        assert_eq!(sink.stats().current_bytes, exact);
        drop(sink);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_partial_or_corrupt_last_line_is_skipped_by_readers() {
        let dir = test_dir("corrupt");
        fs::create_dir_all(&dir).expect("creates the test dir");
        let path = dir.join(LOG_FILE_NAME);
        let mut text = String::new();
        text.push_str("{\"ts\":1,\"session_id\":0,\"level\":\"info\",\"event\":\"a\",\"code\":\"b\",\"data\":{}}\n");
        text.push_str("not json\n");
        text.push_str("{\"ts\":2,\"session_id\":0,\"level\":\"info\",\"event\":\"a\",\"code\":\"b\",\"data\":{\"half\":\n");
        text.push_str("{\"ts\":3,\"session_id\":0,\"level\":\"info\",\"event\":\"a\",\"code\":\"b\",\"data\":{}}");
        fs::write(&path, text).expect("writes the fixture");
        let (valid, skipped) = read_valid_lines(&path).expect("reads");
        assert_eq!(valid.len(), 2, "the first and the complete final object survive");
        assert_eq!(skipped, 2, "the malformed line and the partial line are counted");
        assert!(serde_json::from_str::<Value>(&valid[1]).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn telemetry_is_summarized_at_one_hertz_not_at_the_tick_rate() {
        let dir = test_dir("rate");
        let logger = Logger::for_dir(&dir);
        for step in 0..=100u64 {
            logger.observe_tick(&sample_tick(step + 1, step * 10));
        }
        logger.flush(FLUSH_TIMEOUT);
        logger.shutdown();
        let (lines, skipped) = read_valid_lines(&dir.join(LOG_FILE_NAME)).expect("reads");
        assert_eq!(skipped, 0);
        let values: Vec<Value> = lines
            .iter()
            .map(|line| serde_json::from_str(line).expect("valid"))
            .collect();
        let summaries = values
            .iter()
            .filter(|value| value["event"] == "telemetry" && value["code"] == "summary")
            .count();
        assert_eq!(summaries, 1, "101 ticks over 1000 ms produce one 1 Hz summary");
        assert!(values.len() < 6, "no 20 Hz rows: {} rows", values.len());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 03 §4.2 B: the 1 Hz summary was the one flow consumer no test pinned. It must carry
    /// the DTO's raw `flow_lpm` (wire word / 100), never the `raw × 450 / K` display value,
    /// so a later K change can still recompute history. The words cover a stop-flow tail
    /// (0.05) and the 20.00 L/min top of the operator vector (05 §3.3.2).
    #[test]
    fn the_one_hertz_summary_keeps_raw_flow_not_the_calibrated_display() {
        let dir = test_dir("flow-raw");
        let logger = Logger::for_dir(&dir);
        let mut tick = sample_tick(1, 0);
        tick.telemetry.as_mut().expect("telemetry").flow_lpm = 5.0;
        logger.observe_tick(&tick);
        tick.seq = 2;
        tick.produced_at_ms = 1_000;
        tick.telemetry.as_mut().expect("telemetry").flow_lpm = 0.05;
        logger.observe_tick(&tick);
        tick.seq = 3;
        tick.produced_at_ms = 2_000;
        tick.telemetry.as_mut().expect("telemetry").flow_lpm = 20.0;
        logger.observe_tick(&tick);
        logger.flush(FLUSH_TIMEOUT);
        logger.shutdown();

        let (lines, skipped) = read_valid_lines(&dir.join(LOG_FILE_NAME)).expect("reads");
        assert_eq!(skipped, 0);
        let flows: Vec<f64> = lines
            .iter()
            .filter_map(|line| {
                let value: Value = serde_json::from_str(line).expect("valid");
                (value["event"] == "telemetry" && value["code"] == "summary")
                    .then(|| value["data"]["flow_lpm"].as_f64().expect("flow_lpm is numeric"))
            })
            .collect();
        assert_eq!(flows.len(), 2, "one summary per second after the baseline tick");
        assert!((flows[0] - 0.05).abs() < 1e-6, "raw 0.05, got {}", flows[0]);
        assert!((flows[1] - 20.0).abs() < 1e-6, "raw 20.00, got {}", flows[1]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn telemetry_state_changes_are_logged_immediately_and_once_per_change() {
        let dir = test_dir("state");
        let logger = Logger::for_dir(&dir);
        let mut tick = sample_tick(1, 0);
        logger.observe_tick(&tick);
        tick.seq = 2;
        tick.produced_at_ms = 50;
        if let Some(telemetry) = tick.telemetry.as_mut() {
            telemetry.owner = 2;
            telemetry.oc_latched = true;
        }
        logger.observe_tick(&tick);
        tick.seq = 3;
        tick.produced_at_ms = 100;
        logger.observe_tick(&tick);
        logger.flush(FLUSH_TIMEOUT);
        logger.shutdown();
        let (lines, _) = read_valid_lines(&dir.join(LOG_FILE_NAME)).expect("reads");
        let changes = lines
            .iter()
            .filter(|line| line.contains("\"code\":\"state_change\""))
            .count();
        assert_eq!(changes, 1, "the changed telemetry state is one row, repeats are not rows");
        let _ = fs::remove_dir_all(&dir);
    }

    struct BlockingSink {
        open: Arc<(Mutex<bool>, Condvar)>,
        seen: Arc<AtomicU64>,
    }

    impl LineSink for BlockingSink {
        fn append(&mut self, _line: &str) -> io::Result<()> {
            let (lock, wake) = &*self.open;
            let mut open = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            while !*open {
                open = wake.wait(open).unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            self.seen.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn stats(&self) -> SinkStats {
            SinkStats::default()
        }
    }

    #[test]
    fn a_stalled_writer_never_blocks_record_and_the_queue_drops_oldest() {
        let open = Arc::new((Mutex::new(false), Condvar::new()));
        let seen = Arc::new(AtomicU64::new(0));
        let sink = BlockingSink {
            open: Arc::clone(&open),
            seen: Arc::clone(&seen),
        };
        let settings = LogSettings {
            dir: PathBuf::from("unused"),
            max_file_bytes: LOG_FILE_LIMIT_BYTES,
            max_files: LOG_MAX_FILES,
            queue_capacity: 16,
        };
        let logger = Logger::start(settings, Box::new(sink));
        // Let the writer take the first record and block inside the sink.
        logger.record(LogEvent::info("test", "row", json!({ "n": 0 })));
        assert!(wait_until(|| seen.load(Ordering::Relaxed) == 0));
        thread::sleep(Duration::from_millis(20));

        let started = Instant::now();
        for index in 0..1_000u64 {
            logger.record(LogEvent::info("test", "row", json!({ "n": index })));
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(1),
            "record() waited for the writer: {elapsed:?}"
        );
        let status = logger.status();
        assert_eq!(status.records, 0, "the stalled writer has not completed a batch");
        assert!(status.dropped >= 900, "drop-oldest counts the overflow: {}", status.dropped);

        // Release the writer and drain so shutdown cannot hang.
        {
            let (lock, wake) = &*open;
            *lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
            wake.notify_all();
        }
        logger.shutdown();
        assert!(seen.load(Ordering::Relaxed) > 0, "the writer drained after release");
    }

    struct FailingSink;

    impl LineSink for FailingSink {
        fn append(&mut self, _line: &str) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::Other, "disk full"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::Other, "disk full"))
        }

        fn stats(&self) -> SinkStats {
            SinkStats::default()
        }
    }

    /// Fails the third append, so a seven-row batch has two written rows and five unwritten.
    struct ThirdAppendFailsSink {
        appends: u64,
    }

    impl LineSink for ThirdAppendFailsSink {
        fn append(&mut self, _line: &str) -> io::Result<()> {
            self.appends = self.appends.saturating_add(1);
            if self.appends == 3 {
                Err(io::Error::new(io::ErrorKind::Other, "disk full"))
            } else {
                Ok(())
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn stats(&self) -> SinkStats {
            SinkStats::default()
        }
    }

    #[test]
    fn an_append_failure_counts_the_unwritten_tail_and_flush_drains() {
        let settings = LogSettings {
            dir: PathBuf::from("unused"),
            max_file_bytes: LOG_FILE_LIMIT_BYTES,
            max_files: LOG_MAX_FILES,
            queue_capacity: 64,
        };
        let logger = Logger::start(settings, Box::new(ThirdAppendFailsSink { appends: 0 }));
        {
            // Queue all seven rows under the queue lock, so the writer takes exactly one batch.
            let mut queue = logger.shared.lock();
            for index in 0..7u64 {
                queue.pending.push_back(QueuedRecord {
                    ts: index,
                    session_id: 0,
                    level: LogLevel::Info,
                    event: "test",
                    code: "row",
                    data: json!({ "n": index }),
                });
            }
            logger.shared.wake.notify_all();
        }
        // The tail is dropped, counted and terminal: flush must not wait for rows that no
        // longer exist, and it must observe the true written/dropped split in status.
        assert!(logger.flush(FLUSH_TIMEOUT), "flush completes after the tail is accounted");
        let status = logger.status();
        assert_eq!(status.records, 2, "the rows before the failure stay written");
        assert_eq!(
            status.dropped, 5,
            "the failed row plus the rest of the batch are counted as dropped"
        );
        assert_eq!(status.write_errors, 1);
        assert!(status.last_error.as_deref().unwrap_or("").contains("disk full"));
        assert!(logger.shared.lock().pending.is_empty(), "the lost tail is not requeued");
        logger.shutdown();
    }

    #[test]
    fn a_disk_error_is_counted_and_record_keeps_returning() {
        let settings = LogSettings {
            dir: PathBuf::from("unused"),
            max_file_bytes: LOG_FILE_LIMIT_BYTES,
            max_files: LOG_MAX_FILES,
            queue_capacity: 8,
        };
        let logger = Logger::start(settings, Box::new(FailingSink));
        for index in 0..64u64 {
            logger.record(LogEvent::info("test", "row", json!({ "n": index })));
        }
        logger.flush(FLUSH_TIMEOUT);
        let status = logger.status();
        assert!(status.write_errors > 0, "the disk error is counted");
        assert!(status.last_error.as_deref().unwrap_or("").contains("disk full"));
        // The control-path contract: record still accepts after the error and never panics.
        logger.record(LogEvent::info("test", "after_error", json!({})));
        logger.flush(FLUSH_TIMEOUT);
        logger.shutdown();
    }

    #[test]
    fn a_failed_export_is_reported_without_touching_the_control_path() {
        let dir = test_dir("export-fail");
        fs::create_dir_all(&dir).expect("creates the dir");
        // Make the diagnostics path a file so bundle creation must fail.
        fs::write(dir.join("diagnostics"), b"not a directory").expect("writes the blocker");
        let logger = Logger::for_dir(&dir);
        logger.export_now(None, Vec::new(), "test", false);
        let status = logger.status();
        let export = status.export.expect("the failure is recorded");
        assert!(!export.ok);
        assert!(export.error.is_some());
        // The logger still accepts and writes records.
        logger.record(LogEvent::info("test", "after_failure", json!({})));
        logger.flush(FLUSH_TIMEOUT);
        logger.shutdown();
        let (lines, _) = read_valid_lines(&dir.join(LOG_FILE_NAME)).expect("reads");
        assert!(lines.iter().any(|line| line.contains("after_failure")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_is_append_only_and_carries_the_documented_limits() {
        let logger = Logger::disabled();
        let status = logger.status();
        assert!(!status.enabled);
        assert_eq!(status.max_file_bytes, LOG_FILE_LIMIT_BYTES);
        assert_eq!(status.max_files, LOG_MAX_FILES);
        assert_eq!(LOG_FILE_LIMIT_BYTES, 10 * 1024 * 1024);
        assert_eq!(LOG_MAX_FILES, 5);
        logger.record(LogEvent::info("test", "ignored", json!({})));
        assert_eq!(logger.status().records, 0);
    }

    /// W-A7: one writer per `logs/`. The second instance keeps running, writes nothing, rotates
    /// nothing and reports the stable reason word; the claim belongs to the holder, so only its
    /// shutdown releases the directory for the next start.
    #[test]
    fn a_second_instance_on_the_same_directory_writes_nothing_and_says_why() {
        let dir = test_dir("single-instance");
        let first = Logger::for_dir(&dir);
        assert!(first.is_enabled(), "{:?}", first.status().last_error);
        first.record(LogEvent::info("test", "first", json!({ "n": 1 })));
        assert!(first.flush(FLUSH_TIMEOUT));

        let second = Logger::for_dir(&dir);
        assert!(!second.is_enabled(), "the second instance must not open a writer");
        let status = second.status();
        assert_eq!(status.records, 0);
        assert_eq!(status.rotations, 0);
        assert!(
            status
                .last_error
                .as_deref()
                .unwrap_or_default()
                .starts_with(LOG_LOCK_HELD_CODE),
            "the status carries the stable reason word, got {:?}",
            status.last_error
        );
        // Even when asked, the second instance appends nothing and exports nothing.
        second.record(LogEvent::info("test", "second", json!({ "n": 2 })));
        assert!(second.flush(FLUSH_TIMEOUT));
        second.export_now(None, Vec::new(), "test", false);
        assert!(second.status().export.is_none(), "the second instance writes no bundle");
        let (lines, _) = read_valid_lines(&dir.join(LOG_FILE_NAME)).expect("reads");
        assert!(lines.iter().any(|line| line.contains("\"first\"")), "the holder writes");
        assert!(
            !lines.iter().any(|line| line.contains("\"second\"")),
            "the second instance appended to the holder's file"
        );
        assert_eq!(
            fs::read_dir(&dir).expect("the log directory is readable").count(),
            2,
            "events.jsonl plus events.lock, and no second writer's file or diagnostics"
        );

        first.shutdown();
        assert!(
            !dir.join(LOG_LOCK_FILE_NAME).exists(),
            "a clean shutdown releases the claim"
        );
        let third = Logger::for_dir(&dir);
        assert!(third.is_enabled(), "{:?}", third.status().last_error);
        third.shutdown();
        drop(second);
        let _ = fs::remove_dir_all(&dir);
    }

    /// W-A7: a claim left by a crashed run names a dead pid, so the next start reclaims it and
    /// records its own pid. An unreadable claim that is still young is not stolen — that shape
    /// is a live instance between its `create_new` and its first write.
    #[test]
    fn a_stale_lock_from_a_dead_pid_is_reclaimed() {
        let dir = test_dir("stale-lock");
        fs::create_dir_all(&dir).expect("creates the test dir");
        let lock = dir.join(LOG_LOCK_FILE_NAME);
        // 4294967294 = 0xFFFF_FFFE: no such process on either target.
        fs::write(&lock, b"4294967294\n1\n").expect("the dead pid's claim");
        let logger = Logger::for_dir(&dir);
        assert!(logger.is_enabled(), "{:?}", logger.status().last_error);
        let claim = fs::read_to_string(&lock).expect("the claim is rewritten");
        assert!(
            claim.starts_with(&format!("{}\n", std::process::id())),
            "the reclaiming instance records its own pid: {claim:?}"
        );
        logger.record(LogEvent::info("test", "after_reclaim", json!({})));
        assert!(logger.flush(FLUSH_TIMEOUT));
        logger.shutdown();
        assert!(!lock.exists(), "a clean shutdown releases the claim");

        fs::write(&lock, b"").expect("a half-written claim");
        let blocked = Logger::for_dir(&dir);
        assert!(!blocked.is_enabled(), "a fresh unreadable claim is not reclaimed");
        assert!(
            blocked
                .status()
                .last_error
                .as_deref()
                .unwrap_or_default()
                .starts_with(LOG_LOCK_HELD_CODE)
        );
        let _ = fs::remove_file(&lock);
        let _ = fs::remove_dir_all(&dir);
    }
}
