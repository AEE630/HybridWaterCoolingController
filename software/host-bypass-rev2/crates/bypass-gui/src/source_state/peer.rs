use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};

pub(super) enum PeerTrust {
    Sidecar(Option<PathBuf>),
    #[cfg(test)]
    ThisTestProcess,
}

impl PeerTrust {
    pub(super) fn from_environment() -> Self {
        Self::Sidecar(sidecar_executable())
    }

    pub(super) fn verify(&self, pipe: &File) -> io::Result<ServerProcess> {
        let mut id = 0;
        if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut id) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let process = own(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id) })?;
        match self {
            Self::Sidecar(Some(expected)) => {
                let actual = image_path(&process)?;
                // Compare the path attributed to the process by the kernel. Following a
                // link at the reported image path could authenticate a replacement file.
                if !same_image_path(&actual, expected)? || !is_elevated(&process)? {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
            }
            #[cfg(test)]
            Self::ThisTestProcess if id == std::process::id() => (),
            _ => return Err(io::ErrorKind::PermissionDenied.into()),
        }
        Ok(ServerProcess {
            id,
            _handle: process,
        })
    }
}

pub(crate) fn sidecar_executable() -> Option<PathBuf> {
    resolve_sidecar(crate::program_files::program_dir(), std::env::var_os("BYPASS_SIDECAR_EXE"))
}

fn resolve_sidecar(program_dir: Option<PathBuf>, override_path: Option<OsString>) -> Option<PathBuf> {
    let path = match override_path {
        Some(path) => Some(PathBuf::from(path)),
        None => program_dir.map(|root| root.join("sidecar-lhm").join("sidecar-lhm.exe")),
    };
    path.filter(|p| {
        p.is_absolute()
            && matches!(p.components().next(), Some(Component::Prefix(c)) if matches!(c.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            && p.file_name().is_some_and(|name| name.eq_ignore_ascii_case("sidecar-lhm.exe"))
    })
}

fn same_image_path(actual: &Path, expected: &Path) -> io::Result<bool> {
    Ok(local_image_path(expected)?.is_some_and(|dos| actual == dos))
}

pub(crate) fn local_image_path(path: &Path) -> io::Result<Option<PathBuf>> {
    // canonicalize only the operator-selected file. On Windows it returns an
    // extended-length path; QueryFullProcessImageNameW reports the DOS path.
    let trusted = path.canonicalize()?;
    let mut parts = trusted.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Ok(None);
    };
    let Prefix::VerbatimDisk(drive) = prefix.kind() else {
        return Ok(None);
    };
    let mut dos = PathBuf::from(format!("{}:", char::from(drive)));
    dos.push(parts.as_path());
    Ok(Some(dos))
}

/// Keeping this query-only handle also keeps the PID from being recycled across reconnects.
pub(super) struct ServerProcess {
    pub id: u32,
    _handle: OwnedHandle,
}

fn own(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: each successful OpenProcess/OpenProcessToken transfers one handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn image_path(process: &OwnedHandle) -> io::Result<PathBuf> {
    let mut path = vec![0; 32768];
    let mut len = path.len() as u32;
    if unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut len)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(OsString::from_wide(&path[..len as usize])))
}

fn is_elevated(process: &OwnedHandle) -> io::Result<bool> {
    let mut raw = null_mut();
    if unsafe { OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut raw) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = own(raw)?;
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0;
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(elevation.TokenIsElevated != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_sidecar_path_is_beside_the_running_program() {
        let root = PathBuf::from(r"C:\Program Files\Clearflow");
        assert_eq!(resolve_sidecar(Some(root.clone()), None), Some(root.join(r"sidecar-lhm\sidecar-lhm.exe")));
        let custom = PathBuf::from(r"D:\tools\sidecar-lhm.exe");
        assert_eq!(resolve_sidecar(Some(root.clone()), Some(custom.clone().into())), Some(custom));
        assert_eq!(resolve_sidecar(Some(root), Some("sidecar-lhm.exe".into())), None);
    }

    #[test]
    fn image_verification_compares_the_full_path_and_queries_the_process_token() {
        let process =
            own(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, std::process::id()) })
                .unwrap();
        let actual = image_path(&process).unwrap();
        assert!(same_image_path(&actual, &std::env::current_exe().unwrap()).unwrap());
        let other_directory = tempfile::tempdir().unwrap();
        let namesake = other_directory.path().join(actual.file_name().unwrap());
        std::fs::write(&namesake, []).unwrap();
        assert!(!same_image_path(&actual, &namesake).unwrap());
        assert!(is_elevated(&process).is_ok());
    }
}
