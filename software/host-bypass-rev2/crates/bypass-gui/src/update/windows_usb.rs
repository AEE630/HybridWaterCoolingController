//! Match the serial device and the ROM disk by their physical USB location.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::mem::{offset_of, size_of};
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use windows_sys::core::GUID;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Devices::Properties::{
    DEVPKEY_Device_FriendlyName, DEVPKEY_Device_LocationPaths, DEVPROP_TYPE_STRING_LIST,
};
use windows_sys::Win32::Foundation::{DEVPROPKEY, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::Ioctl::{
    GUID_DEVINTERFACE_COMPORT, GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_GET_DEVICE_NUMBER,
    STORAGE_DEVICE_NUMBER,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

const APPLICATION_USB_ID: &str = "VID_2E8A&PID_000A";
const BOOTSEL_USB_ID: &str = "VID_2E8A&PID_0003";

pub(super) struct UsbLocation(Vec<String>);

impl UsbLocation {
    pub(super) fn of_port(port: &str) -> Result<Self, String> {
        unique(
            serial_ports()
                .into_iter()
                .filter_map(|(name, location)| name.eq_ignore_ascii_case(port).then_some(location)),
        )?
        .ok_or_else(|| "firmware_usb_location_unavailable".into())
    }

    pub(super) fn port(&self) -> Result<Option<String>, String> {
        unique(
            serial_ports()
                .into_iter()
                .filter_map(|(name, location)| self.matches(&location).then_some(name)),
        )
    }

    pub(super) fn boot_volume(&self) -> Result<Option<PathBuf>, String> {
        let boot_disk = unique(interfaces(&GUID_DEVINTERFACE_DISK).into_iter().filter_map(
            |(node, path)| {
                let location = usb_location(node, BOOTSEL_USB_ID)?;
                if !self.matches(&location) {
                    return None;
                }
                storage_number(&path)
            },
        ))?;
        let Some(boot_disk) = boot_disk else {
            return Ok(None);
        };
        unique(volumes().into_iter().filter_map(|root| {
            let disk = storage_number(root.trim_end_matches('\\'))?;
            let volume = PathBuf::from(root);
            (disk == boot_disk && volume.join("INFO_UF2.TXT").is_file()).then_some(volume)
        }))
    }

    fn matches(&self, other: &Self) -> bool {
        self.0
            .iter()
            .any(|a| other.0.iter().any(|b| a.eq_ignore_ascii_case(b)))
    }
}

pub(super) fn copy_uf2(volume: PathBuf, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(volume.join("CLEARFLW.UF2"))?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn unique<T>(values: impl IntoIterator<Item = T>) -> Result<Option<T>, String> {
    let mut values = values.into_iter();
    let first = values.next();
    if values.next().is_some() {
        return Err("firmware_usb_target_ambiguous".into());
    }
    Ok(first)
}

fn serial_ports() -> Vec<(String, UsbLocation)> {
    interfaces(&GUID_DEVINTERFACE_COMPORT)
        .into_iter()
        .filter_map(|(node, _)| {
            let location = usb_location(node, APPLICATION_USB_ID)?;
            let names = property(node, &DEVPKEY_Device_FriendlyName)?.1;
            let name = names.first()?.rsplit_once(" (")?.1.strip_suffix(')')?;
            let digits = name.strip_prefix("COM")?;
            (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| (name.to_owned(), location))
        })
        .collect()
}

fn usb_location(mut node: u32, usb_id: &str) -> Option<UsbLocation> {
    for _ in 0..16 {
        let mut id = [0u16; 200];
        // Windows fills this fixed-size buffer with a terminated device instance ID.
        if unsafe { CM_Get_Device_IDW(node, id.as_mut_ptr(), id.len() as u32, 0) } != CR_SUCCESS {
            return None;
        }
        let id = wide_string(&id).to_ascii_uppercase();
        if let Some((hardware, _)) = id.strip_prefix("USB\\").and_then(|id| id.split_once('\\')) {
            if !hardware.contains("&MI_") {
                if hardware != usb_id {
                    return None;
                }
                let (kind, paths) = property(node, &DEVPKEY_Device_LocationPaths)?;
                return (kind == DEVPROP_TYPE_STRING_LIST && !paths.is_empty())
                    .then_some(UsbLocation(paths));
            }
        }
        let mut parent = 0;
        if unsafe { CM_Get_Parent(&mut parent, node, 0) } != CR_SUCCESS {
            return None;
        }
        node = parent;
    }
    None
}

fn property(node: u32, key: &DEVPROPKEY) -> Option<(u32, Vec<String>)> {
    let mut kind = 0;
    let mut value = [0u16; 1024];
    let mut size = size_of::<[u16; 1024]>() as u32;
    if unsafe {
        CM_Get_DevNode_PropertyW(
            node,
            key,
            &mut kind,
            value.as_mut_ptr().cast(),
            &mut size,
            0,
        )
    } != CR_SUCCESS
    {
        return None;
    }
    let strings = value
        .get(..size as usize / 2)?
        .split(|&unit| unit == 0)
        .take_while(|entry| !entry.is_empty())
        .map(String::from_utf16_lossy)
        .collect();
    Some((kind, strings))
}

struct DeviceSet(HDEVINFO);

impl Drop for DeviceSet {
    fn drop(&mut self) {
        unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

fn interfaces(class: &GUID) -> Vec<(u32, String)> {
    let set = unsafe {
        SetupDiGetClassDevsW(
            class,
            null(),
            null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if set == INVALID_HANDLE_VALUE as HDEVINFO {
        return Vec::new();
    }
    let set = DeviceSet(set);
    let mut matches = Vec::new();
    for index in 0.. {
        let mut interface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        if unsafe { SetupDiEnumDeviceInterfaces(set.0, null(), class, index, &mut interface) } == 0
        {
            break;
        }
        let mut size = 0;
        unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                set.0,
                &interface,
                null_mut(),
                0,
                &mut size,
                null_mut(),
            );
        }
        let header_size = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        if size as usize <= header_size {
            continue;
        }
        let mut words = vec![0u32; (size as usize).div_ceil(size_of::<u32>())];
        let detail = words
            .as_mut_ptr()
            .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        let mut device = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // The flexible structure's path follows cbSize at its ABI-defined offset.
        unsafe {
            (*detail).cbSize = header_size as u32;
            if SetupDiGetDeviceInterfaceDetailW(
                set.0,
                &interface,
                detail,
                size,
                null_mut(),
                &mut device,
            ) != 0
            {
                let offset = offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
                let path = std::slice::from_raw_parts(
                    words.as_ptr().cast::<u8>().add(offset).cast::<u16>(),
                    (size as usize - offset) / 2,
                );
                matches.push((device.DevInst, wide_string(path)));
            }
        }
    }
    matches
}

fn storage_number(path: &str) -> Option<(u32, u32)> {
    let handle: File = OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)
        .ok()?;
    let mut number = STORAGE_DEVICE_NUMBER::default();
    let mut returned = 0;
    let ok = unsafe {
        DeviceIoControl(
            handle.as_raw_handle(),
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            null(),
            0,
            (&mut number as *mut STORAGE_DEVICE_NUMBER).cast(),
            size_of::<STORAGE_DEVICE_NUMBER>() as u32,
            &mut returned,
            null_mut(),
        )
    };
    (ok != 0 && returned as usize == size_of::<STORAGE_DEVICE_NUMBER>())
        .then_some((number.DeviceType, number.DeviceNumber))
}

struct VolumeSearch(HANDLE);

impl Drop for VolumeSearch {
    fn drop(&mut self) {
        unsafe { FindVolumeClose(self.0) };
    }
}

fn volumes() -> Vec<String> {
    let mut name = [0u16; 256];
    let search = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if search == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let search = VolumeSearch(search);
    let mut roots = vec![wide_string(&name)];
    while unsafe { FindNextVolumeW(search.0, name.as_mut_ptr(), name.len() as u32) } != 0 {
        roots.push(wide_string(&name));
    }
    roots
}

fn wide_string(value: &[u16]) -> String {
    let end = value
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(value.len());
    String::from_utf16_lossy(&value[..end])
}
