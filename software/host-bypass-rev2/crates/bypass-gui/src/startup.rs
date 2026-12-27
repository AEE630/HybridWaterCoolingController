//! Login and confirmed Windows shutdown. No WebView timer owns a power transition.
use crate::auto_calibration::CalibrationRuns;
use crate::board::BootTicket;
use crate::control::Control;
use crate::engine::AppState;
use crate::sidecar::Launcher;
use bypass_core::client::{PortLookupError, UsbIdentity};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{App, AppHandle, Manager, State};
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, HWND, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForSingleObject, INFINITE,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_ENDSESSION, WM_QUERYENDSESSION};

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

pub struct Instance(OwnedHandle);

impl Instance {
    pub fn claim() -> std::io::Result<Option<Self>> {
        let name = if cfg!(debug_assertions) {
            r"Local\Clearflow.Debug.Show"
        } else {
            r"Local\Clearflow.Production.Show"
        };
        Self::claim_event(name, login_launch())
    }

    fn claim_event(name: &str, background: bool) -> std::io::Result<Option<Self>> {
        // An auto-reset event also retains a second launch during initial setup.
        unsafe {
            let event = CreateEventW(std::ptr::null(), 0, 0, wide(name).as_ptr());
            if event.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let existing = GetLastError() == ERROR_ALREADY_EXISTS;
            let handle = OwnedHandle::from_raw_handle(event);
            if existing {
                if !background && SetEvent(event) == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                return Ok(None);
            }
            Ok(Some(Self(handle)))
        }
    }

    fn listen(self, app: AppHandle) {
        std::thread::spawn(move || {
            while unsafe { WaitForSingleObject(self.0.as_raw_handle(), INFINITE) } == WAIT_OBJECT_0
            {
                crate::tray::restore(&app);
            }
        });
    }
}

fn login_launch() -> bool {
    std::env::args_os().skip(1).any(|s| s == "--autostart")
}

fn login_command(exe: &Path) -> Result<Vec<u16>, String> {
    let path = exe.to_str().ok_or("invalid_executable_path")?;
    let cmd = wide(format!("\"{path}\" --autostart"));
    if !exe.is_absolute() || path.contains('"') || cmd.len() > 261 {
        return Err("invalid_executable_path".into());
    }
    Ok(cmd)
}

fn registration(change: Option<bool>) -> Result<bool, String> {
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let name = wide(if cfg!(debug_assertions) {
        "ClearflowDebug"
    } else {
        "Clearflow"
    });
    let command = login_command(&std::env::current_exe().map_err(|e| e.to_string())?)?;
    let read = || -> Result<Option<Vec<u16>>, String> {
        let mut data = vec![0u16; 512];
        let mut bytes = (data.len() * 2) as u32;
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                data.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if rc == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if rc != 0 {
            return Err(format!("startup_registry_{rc}"));
        }
        data.truncate(bytes as usize / 2);
        Ok(Some(data))
    };
    let current = read()?;
    if let Some(enabled) = change {
        if !enabled && current.as_ref().is_some_and(|v| *v != command) {
            return Err("startup_entry_changed".into());
        }
        let rc = unsafe {
            if enabled {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    name.as_ptr(),
                    REG_SZ,
                    command.as_ptr().cast(),
                    (command.len() * 2) as u32,
                )
            } else {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr())
            }
        };
        if rc != 0 && (enabled || rc != ERROR_FILE_NOT_FOUND) {
            return Err(format!("startup_registry_{rc}"));
        }
        if (read()?.as_ref() == Some(&command)) != enabled {
            return Err("startup_verification_failed".into());
        }
        return Ok(enabled);
    }
    Ok(current.as_ref() == Some(&command))
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub(crate) struct Binding {
    pub usb: UsbIdentity,
    pub device: u64,
    pub profile: u16,
    pub baud: u32,
}

#[derive(Default, Serialize, Deserialize, Clone)]
struct Settings {
    #[serde(default)]
    sidecar: bool,
    binding: Option<Binding>,
    ticket: Option<BootTicket>,
    // A launch worker must never reuse a binding disabled and then re-added.
    #[serde(skip)]
    binding_changed: bool,
}

pub(crate) struct Startup {
    path: PathBuf,
    settings: Mutex<Settings>,
    state: Arc<AppState>,
    runs: Arc<CalibrationRuns>,
    closing: AtomicBool,
    sidecar: Mutex<Value>,
}

fn save(path: &Path, settings: &Settings) -> Result<(), String> {
    let dir = path.parent().ok_or("startup_directory_missing")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut staged = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(&mut staged, settings).map_err(|e| e.to_string())?;
    staged.as_file().sync_all().map_err(|e| e.to_string())?;
    staged.persist(path).map_err(|e| e.error.to_string())?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "key", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Login { enabled: bool },
    Sidecar { enabled: bool },
    Power { enabled: bool, device: String },
}

#[tauri::command]
pub fn startup_settings(
    startup: State<'_, Arc<Startup>>,
    change: Option<Change>,
) -> Result<Value, String> {
    let io = startup
        .state
        .serial_io
        .as_ref()
        .ok_or("serial_engine_required")?;
    let mut stored = startup.settings.lock().map_err(|_| "startup_busy")?;
    if startup.closing.load(Ordering::Acquire) {
        return Err("shutdown_pending".into());
    }
    let mut next = stored.clone();
    if let Some(action) = change {
        let login_only = matches!(action, Change::Login { .. });
        match action {
            Change::Login { enabled } => {
                registration(Some(enabled))?;
            }
            Change::Sidecar { enabled } => next.sidecar = enabled,
            Change::Power { enabled, device } => {
                next.binding = if enabled {
                    let binding = io.power_binding().ok_or("vbus_not_ready")?;
                    if format!("{:016X}", binding.device) != device {
                        return Err("board_session_changed".into());
                    }
                    Some(binding)
                } else {
                    None
                };
                if !enabled {
                    io.cancel_boot();
                }
                next.binding_changed = true;
                next.ticket = None;
            }
        }
        if !login_only {
            save(&startup.path, &next)?;
            *stored = next;
        }
    }
    let login = registration(None);
    Ok(
        json!({"login": login.as_ref().copied().unwrap_or(false), "login_error":login.err(),
        "sidecar":stored.sidecar,
        "device":stored.binding.as_ref().map(|b|format!("{:016X}",b.device)),
        "launch":*startup.sidecar.lock().map_err(|_|"startup_busy")?}),
    )
}

impl Startup {
    fn shutdown(&self) {
        self.runs.request_shutdown();
        let Some(io) = &self.state.serial_io else {
            return;
        };
        let Ok(mut settings) = self.settings.lock() else {
            return;
        };
        let Some(binding) = settings.binding.as_ref() else {
            return;
        };
        let Some(ticket) = io.prepare_shutdown(binding) else {
            return;
        };
        settings.ticket = Some(ticket);
        // Even if the host disk fails, the board can still cool and wake autonomously.
        if let Err(error) = save(&self.path, &settings) {
            eprintln!("shutdown ticket: {error}");
        }
        drop(settings);
        let deadline = Instant::now() + Duration::from_millis(1150);
        while Instant::now() < deadline && !io.shutdown_confirmed() {
            io.service();
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn reconnect(&self, control: &Control, plan: ConnectionPlan) {
        let Some(io) = &self.state.serial_io else {
            return;
        };
        let boundary = self.state.session_id();
        let deadline = Instant::now() + Duration::from_secs(45);
        let mut reason = "port_missing";
        while Instant::now() < deadline {
            if self.state.session_id() != boundary
                || self.closing.load(Ordering::Acquire)
                || !plan.current(&self.settings.lock().unwrap())
            {
                return;
            }
            let lookup = plan.binding.usb.resolve_port();
            if Instant::now() >= deadline {
                reason = "port_lookup_timeout";
                break;
            }
            match lookup {
                Err(PortLookupError::Missing) => reason = "port_missing",
                Err(PortLookupError::Ambiguous) => reason = "port_ambiguous",
                Err(PortLookupError::Enumeration) => reason = "port_enumeration",
                Ok(port) => {
                    // Recheck after enumeration and after waiting for the command gate.
                    let opened = control.connect_if(&port, Some(plan.binding.baud), || {
                        self.state.session_id() == boundary
                            && plan.may_open(&self.settings, &self.closing, deadline)
                    });
                    match opened {
                        Ok((_, Some(installed))) => {
                            let mut stage = "port_open_timeout";
                            loop {
                                let done = control.poll_startup(installed, || {
                                    plan.with_current_binding(&self.settings, || {
                                        if self.closing.load(Ordering::Acquire) {
                                            return true;
                                        }
                                        if Instant::now() >= deadline {
                                            io.startup_notice(stage);
                                            return true;
                                        }
                                        stage = "handshake_timeout";
                                        io.restore_boot(&plan.binding, plan.ticket.as_ref(), plan.reason)
                                    })
                                });
                                if done {
                                    return;
                                }
                                std::thread::sleep(Duration::from_millis(100));
                            }
                        }
                        Ok((_, None)) => return,
                        Err(_) => reason = "port_open",
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        if self.state.session_id() == boundary && !self.closing.load(Ordering::Acquire) {
            plan.with_current_binding(&self.settings, || io.startup_notice(reason));
        }
    }
}

struct ConnectionPlan {
    binding: Binding,
    ticket: Option<BootTicket>,
    reason: &'static str,
}

impl ConnectionPlan {
    fn take(settings: &mut Settings, path: &Path) -> Option<Self> {
        let binding = settings.binding.clone()?;
        let mut reason = "monitoring";
        let ticket = settings.ticket.take().filter(|ticket| {
            if save(path, settings).is_err() {
                reason = "ticket_save";
                return false;
            }
            if ticket.device != binding.device || ticket.profile != binding.profile {
                reason = "mismatch";
                return false;
            }
            true
        });
        Some(Self {
            binding,
            ticket,
            reason,
        })
    }

    fn current(&self, settings: &Settings) -> bool {
        !settings.binding_changed && settings.binding.as_ref() == Some(&self.binding)
    }

    fn may_open(&self, settings: &Mutex<Settings>, closing: &AtomicBool, deadline: Instant) -> bool {
        self.with_current_binding(settings, || {
            !closing.load(Ordering::Acquire) && Instant::now() < deadline
        }) == Some(true)
    }

    fn with_current_binding<T>(
        &self,
        settings: &Mutex<Settings>,
        action: impl FnOnce() -> T,
    ) -> Option<T> {
        // Same lock order as disabling linkage: settings, then serial session.
        let stored = settings.lock().ok()?;
        self.current(&stored).then(action)
    }
}

static STARTUP: OnceLock<Arc<Startup>> = OnceLock::new();

fn normal_shutdown(message: u32, confirmed: usize, flags: isize) -> bool {
    message == WM_ENDSESSION && confirmed != 0 && flags == 0
}

unsafe extern "system" fn session_message(
    hwnd: HWND,
    msg: u32,
    w: usize,
    l: isize,
    _id: usize,
    _data: usize,
) -> isize {
    if msg == WM_QUERYENDSESSION {
        return 1;
    }
    if normal_shutdown(msg, w, l) {
        if let Some(startup) = STARTUP.get() {
            if !startup.closing.swap(true, Ordering::AcqRel) {
                let service = startup.clone();
                let (done, wait) = std::sync::mpsc::channel();
                let _ = std::thread::Builder::new().spawn(move || {
                    service.shutdown();
                    let _ = done.send(());
                });
                let _ = wait.recv_timeout(Duration::from_millis(1400));
            }
        }
        return 0;
    }
    unsafe { DefSubclassProc(hwnd, msg, w, l) }
}

pub fn install(app: &App, instance: Instance) -> Result<(), Box<dyn std::error::Error>> {
    let window = app
        .get_webview_window("main")
        .ok_or("missing main window")?;
    let state = app.state::<Arc<AppState>>().inner().clone();
    if login_launch() && !state.engine_is_mock {
        window.hide()?;
    } else {
        window.show()?;
    }
    instance.listen(app.handle().clone());
    let path = app
        .path()
        .app_local_data_dir()?
        .join(if cfg!(debug_assertions) {
            "startup-debug.json"
        } else {
            "startup.json"
        });
    let mut settings: Settings = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let connection = if state.engine_is_mock {
        None
    } else {
        ConnectionPlan::take(&mut settings, &path)
    };
    let launch = settings.sidecar && !state.engine_is_mock;
    let startup = Arc::new(Startup {
        state,
        settings: Mutex::new(settings),
        path,
        runs: app.state::<Arc<CalibrationRuns>>().inner().clone(),
        closing: AtomicBool::new(false),
        sidecar: Mutex::new(if launch {
            json!({"status":"starting"})
        } else {
            Value::Null
        }),
    });
    STARTUP
        .set(startup.clone())
        .map_err(|_| "startup already installed")?;
    app.manage(startup.clone());
    let hwnd = window.hwnd()?.0;
    if unsafe { SetWindowSubclass(hwnd, Some(session_message), 1, 0) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if let Some(plan) = connection {
        let worker = startup.clone();
        let control = app.state::<Arc<Control>>().inner().clone();
        std::thread::spawn(move || worker.reconnect(&control, plan));
    }
    if launch {
        let launcher = app.state::<Arc<Launcher>>().inner().clone();
        std::thread::spawn(move || {
            let status = launcher.start_configured();
            *startup.sidecar.lock().unwrap() = json!(status);
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_manual_launch_signals_the_first_instance_only() {
        let name = format!(r"Local\Clearflow.Test.Show.{}", std::process::id());
        let first = Instance::claim_event(&name, true).unwrap().unwrap();
        assert!(Instance::claim_event(&name, true).unwrap().is_none());
        let event = first.0.as_raw_handle();
        assert_eq!(
            unsafe { WaitForSingleObject(event, 0) },
            windows_sys::Win32::Foundation::WAIT_TIMEOUT
        );
        assert!(Instance::claim_event(&name, false).unwrap().is_none());
        assert_eq!(unsafe { WaitForSingleObject(event, 0) }, WAIT_OBJECT_0);
        drop(first);
        assert!(Instance::claim_event(&name, true).unwrap().is_some());
    }

    #[test]
    fn shutdown_excludes_cancel_logoff_update_and_forced_exit() {
        assert!(normal_shutdown(WM_ENDSESSION, 1, 0));
        assert!(!normal_shutdown(WM_QUERYENDSESSION, 1, 0));
        assert!(!normal_shutdown(WM_ENDSESSION, 0, 0));
        for flags in [1, 0x40000000, 0x80000000, 0x80000001] {
            assert!(!normal_shutdown(WM_ENDSESSION, 1, flags));
        }
    }
    fn bound_settings() -> Settings {
        Settings {
            binding: Some(Binding {
                usb: serde_json::from_value(json!({"vid":1,"pid":2,"serial":"test"})).unwrap(),
                device: 33,
                profile: 2,
                baud: 115200,
            }),
            ..Settings::default()
        }
    }

    #[test]
    fn missing_mismatched_and_consumed_tickets_only_monitor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("startup.json");
        assert!(ConnectionPlan::take(&mut Settings::default(), &path).is_none());
        for device in [33, 99] {
            let mut settings = bound_settings();
            settings.ticket = Some(BootTicket {
                device,
                profile: 2,
                revision: 1,
                id: 42,
                automatic: true,
                heat: None,
            });
            let plan = ConnectionPlan::take(&mut settings, &path).unwrap();
            assert_eq!(plan.ticket.is_some(), device == 33);
            let mut saved: Settings =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            let next = ConnectionPlan::take(&mut saved, &path).unwrap();
            assert!(next.ticket.is_none());
            assert_eq!(next.reason, "monitoring");
        }
    }

    #[test]
    fn binding_check_and_registration_exclude_disabling_and_rebinding() {
        let mut stored = bound_settings();
        let plan = ConnectionPlan::take(&mut stored, Path::new("unused")).unwrap();
        let settings = Mutex::new(stored);
        assert_eq!(
            plan.with_current_binding(&settings, || settings.try_lock().is_err()),
            Some(true)
        );
        let mut guard = settings.lock().unwrap();
        guard.binding = None;
        guard.binding_changed = true;
        drop(guard);
        assert!(plan
            .with_current_binding(&settings, || panic!("disabled"))
            .is_none());
        settings.lock().unwrap().binding = Some(plan.binding.clone());
        assert!(plan
            .with_current_binding(&settings, || panic!("stale plan"))
            .is_none());
    }

    #[test]
    fn lookup_completion_rechecks_deadline_closing_and_binding_before_open() {
        let mut stored = bound_settings();
        let plan = ConnectionPlan::take(&mut stored, Path::new("unused")).unwrap();
        let settings = Mutex::new(stored);
        let closing = AtomicBool::new(false);
        let deadline = Instant::now() + Duration::from_secs(45);
        assert!(plan.may_open(&settings, &closing, deadline));
        assert!(!plan.may_open(&settings, &closing, Instant::now()));
        closing.store(true, Ordering::Release);
        assert!(!plan.may_open(&settings, &closing, deadline));
        closing.store(false, Ordering::Release);
        settings.lock().unwrap().binding_changed = true;
        assert!(!plan.may_open(&settings, &closing, deadline));
    }

    #[test]
    fn startup_defaults_and_path_quoting() {
        let initial = Settings::default();
        assert!(!initial.sidecar && initial.binding.is_none() && initial.ticket.is_none());
        let command = login_command(Path::new(r"C:\Test Files\gui.exe")).unwrap();
        assert_eq!(command, wide(r#""C:\Test Files\gui.exe" --autostart"#));
        assert!(login_command(Path::new("gui.exe")).is_err());
        let path = |units: usize| PathBuf::from(format!(r"C:\{}.exe", "x".repeat(units - 7)));
        assert!(login_command(&path(246)).is_ok());
        assert_eq!(
            login_command(&path(247)).unwrap_err(),
            "invalid_executable_path"
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("startup.json");
        save(
            &path,
            &Settings {
                sidecar: true,
                ..initial
            },
        )
        .unwrap();
        let saved: Settings = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert!(saved.sidecar);
    }
}
