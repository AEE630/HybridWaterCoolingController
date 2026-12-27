//! Explicit operator launch. The source pump independently authenticates the server and
//! supplies connection and hardware status. The launcher only owns the process handle it
//! receives from Windows. Dropping it leaves the sidecar running.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::{Arc, Mutex};

use bypass_pipe::pipe::pipe_path;
use serde::Serialize;
use tauri::State;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_SEM_TIMEOUT,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
use windows_sys::Win32::System::Threading::WaitForSingleObject;
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::engine::AppState;
use crate::source_state::{PipeSourceProbe, local_image_path, sidecar_executable};

#[derive(Default)]
pub struct Launcher(Mutex<Option<OwnedHandle>>);

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", content = "code", rename_all = "snake_case")]
pub enum LaunchResult {
    Started,
    AlreadyRunning,
    PipeInUse,
    Busy,
    Unavailable,
    InvalidPath,
    NotInstalled,
    InvalidPipe,
    Cancelled,
    Exited,
    Failed(Option<i32>),
}

#[tauri::command]
pub async fn start_sidecar(
    launcher: State<'_, Arc<Launcher>>,
    app: State<'_, Arc<AppState>>,
) -> Result<LaunchResult, &'static str> {
    if app.engine_is_mock {
        return Ok(LaunchResult::Unavailable);
    }
    let launcher = Arc::clone(launcher.inner());
    tauri::async_runtime::spawn_blocking(move || launcher.start_configured())
    .await
    .map_err(|_| "sidecar_launch_worker_failed")
}

impl Launcher {
    // Hold the same lock as explicit launch and login startup during a directory swap.
    // Also account for a server started manually, or by an earlier host instance.
    pub(crate) fn while_stopped(&self, install: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        const BUSY: &str = "sidecar_running";
        let child = self.0.try_lock().map_err(|_| BUSY)?;
        if let Some(process) = child.as_ref() {
            if !exited(process, 0).map_err(|_| BUSY)? {
                return Err(BUSY.into());
            }
        }
        let path = pipe_path(&PipeSourceProbe::configured_pipe_name()).ok_or(BUSY)?;
        if pipe_exists(&path).map_err(|_| BUSY)? {
            return Err(BUSY.into());
        }
        install()
    }

    pub(crate) fn start_configured(&self) -> LaunchResult {
        let pipe_name = PipeSourceProbe::configured_pipe_name();
        let exe = sidecar_executable();
        self.start(&pipe_name, exe.as_deref())
    }

    fn start(&self, pipe_name: &str, configured_exe: Option<&Path>) -> LaunchResult {
        use LaunchResult::*;

        let Ok(mut child) = self.0.try_lock() else {
            return Busy;
        };
        if let Some(process) = child.as_ref() {
            match exited(process, 0) {
                Ok(false) => return AlreadyRunning,
                Ok(true) => *child = None,
                Err(error) => return failed(&error),
            }
        }

        let Some(pipe_path) = pipe_path(pipe_name) else {
            return InvalidPipe;
        };
        match pipe_exists(&pipe_path) {
            Ok(true) => return PipeInUse,
            Ok(false) => {}
            Err(error) => return failed(&error),
        }

        let Some(configured_exe) = configured_exe else {
            return InvalidPath;
        };
        let exe = match local_image_path(configured_exe) {
            Ok(Some(path)) => path,
            Ok(None) => return InvalidPath,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return NotInstalled,
            Err(error) => return failed(&error),
        };
        if !exe
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("sidecar-lhm.exe"))
            || !exe.is_file()
        {
            return InvalidPath;
        }

        let process = match launch_elevated(&exe, &serve_arguments(pipe_name)) {
            Ok(process) => process,
            Err(error) if error.raw_os_error() == Some(ERROR_CANCELLED as i32) => return Cancelled,
            Err(error) => return failed(&error),
        };
        // Catch boot-time exits (missing dependencies or a first-instance race) without
        // turning process creation into a claim about readings or waiting on the GUI.
        let result = match exited(&process, 1_500) {
            Ok(true) => {
                return if matches!(pipe_exists(&pipe_path), Ok(true)) {
                    PipeInUse
                } else {
                    Exited
                };
            }
            Ok(false) => Started,
            Err(error) => failed(&error),
        };
        *child = Some(process);
        result
    }
}

fn failed(error: &io::Error) -> LaunchResult {
    LaunchResult::Failed(error.raw_os_error())
}

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain([0]).collect()
}

fn serve_arguments(pipe: &str) -> String {
    // The pipe-name validator excludes backslashes. Escape quotes inside the last argument
    // for the Windows command-line parser, including names with spaces or option-like text.
    debug_assert!(pipe_path(pipe).is_some());
    let pipe = pipe.replace('"', "\\\"");
    format!("serve --tree-walk --rounds 20000 --tick-ms 450 --pipe-name \"{pipe}\"")
}

fn pipe_exists(path: &str) -> io::Result<bool> {
    // WaitNamedPipe checks the name without consuming the sidecar's only connection.
    let path = wide(path);
    if unsafe { WaitNamedPipeW(path.as_ptr(), 1) } != 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_FILE_NOT_FOUND) => Ok(false),
        Some(ERROR_SEM_TIMEOUT | ERROR_PIPE_BUSY | ERROR_ACCESS_DENIED) => Ok(true),
        _ => Err(error),
    }
}

fn exited(process: &OwnedHandle, timeout_ms: u32) -> io::Result<bool> {
    match unsafe { WaitForSingleObject(process.as_raw_handle(), timeout_ms) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(io::Error::last_os_error()),
    }
}

fn launch_elevated(exe: &Path, arguments: &str) -> io::Result<OwnedHandle> {
    let verb = wide("runas");
    let file = wide(exe);
    let working_dir = wide(exe.parent().expect("a local executable has a parent"));
    let arguments = wide(arguments);
    let mut request = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: arguments.as_ptr(),
        lpDirectory: working_dir.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };

    // This runs on a blocking worker. Initialize and balance COM on that same thread.
    let com = unsafe {
        CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    if com < 0 {
        return Err(io::Error::from_raw_os_error(com));
    }
    let result = if unsafe { ShellExecuteExW(&mut request) } == 0 {
        Err(io::Error::last_os_error())
    } else if request.hProcess.is_null() {
        Err(io::Error::other(
            "ShellExecuteExW did not supply a process handle",
        ))
    } else {
        // SHELLEXECUTEINFOW transfers the returned handle to the caller.
        Ok(unsafe { OwnedHandle::from_raw_handle(request.hProcess) })
    };
    unsafe { CoUninitialize() };
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS};
    use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

    #[test]
    fn launch_preflight_reports_missing_executable_and_leaves_existing_pipe_alone() {
        let launcher = Launcher::default();
        let temp = tempfile::tempdir().unwrap();
        let pipe_name = format!(
            "clearflow-launch-test-{}",
            temp.path().file_name().unwrap().to_string_lossy()
        );
        let path = pipe_path(&pipe_name).unwrap();
        let absent_exe = temp.path().join("sidecar-lhm.exe");
        assert!(!pipe_exists(&path).unwrap());
        assert_eq!(
            launcher.start(&pipe_name, Some(&absent_exe)),
            LaunchResult::NotInstalled
        );

        let raw = unsafe {
            CreateNamedPipeW(
                wide(&path).as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_REJECT_REMOTE_CLIENTS,
                1,
                1024,
                1024,
                0,
                std::ptr::null(),
            )
        };
        assert_ne!(raw, INVALID_HANDLE_VALUE, "{}", io::Error::last_os_error());
        let server = unsafe { OwnedHandle::from_raw_handle(raw) };
        assert_eq!(
            launcher.start(&pipe_name, Some(&absent_exe)),
            LaunchResult::PipeInUse
        );
        let client = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        assert_eq!(
            launcher.start(&pipe_name, Some(&absent_exe)),
            LaunchResult::PipeInUse
        );
        drop(client);
        drop(server);
        assert!(!pipe_exists(&path).unwrap());
    }

    #[test]
    fn custom_pipe_names_cannot_change_the_fixed_launch_arguments() {
        for pipe in ["two words", "测量-\" --log-file out", "--on-elevation"] {
            let command = wide(format!("sidecar-lhm.exe {}", serve_arguments(pipe)));
            let mut count = 0;
            let parsed = unsafe { CommandLineToArgvW(command.as_ptr(), &mut count) };
            assert!(!parsed.is_null());
            let arguments: Vec<_> = unsafe {
                std::slice::from_raw_parts(parsed, count as usize)
                    .iter()
                    .map(|argument| {
                        let len = (0..).find(|index| *argument.add(*index) == 0).unwrap();
                        String::from_utf16_lossy(std::slice::from_raw_parts(*argument, len))
                    })
                    .collect()
            };
            unsafe { windows_sys::Win32::Foundation::LocalFree(parsed.cast()) };
            assert_eq!(
                arguments,
                [
                    "sidecar-lhm.exe",
                    "serve",
                    "--tree-walk",
                    "--rounds",
                    "20000",
                    "--tick-ms",
                    "450",
                    "--pipe-name",
                    pipe
                ],
            );
        }
    }
}
