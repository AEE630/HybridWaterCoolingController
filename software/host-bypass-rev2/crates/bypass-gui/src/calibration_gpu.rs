//! Product GPU load worker. Adapter selection uses the PCI instance shared with LHM.

use serde::Serialize;
use std::time::{Duration, Instant};
use windows::core::s;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, DISPLAYCONFIG_ADAPTER_NAME,
    DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, DXGI_ADAPTER_DESC1,
    DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND,
};

#[derive(Clone, Debug, Serialize)]
pub struct Adapter {
    pub id: String,
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub subsystem_id: u32,
    pub revision: u32,
    pub luid: String,
}

fn normalize_device_path(path: &str) -> Option<String> {
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    let path = path
        .rsplit_once("#{")
        .map_or(path, |(instance, _)| instance);
    let instance = path.replace('#', "\\").to_ascii_uppercase();
    (instance.starts_with(r"PCI\") && instance.split('\\').count() == 3).then_some(instance)
}

fn identity(desc: DXGI_ADAPTER_DESC1) -> Result<Adapter, String> {
    let mut query = DISPLAYCONFIG_ADAPTER_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
            size: std::mem::size_of::<DISPLAYCONFIG_ADAPTER_NAME>() as u32,
            adapterId: desc.AdapterLuid,
            id: 0,
        },
        ..Default::default()
    };
    let result = unsafe { DisplayConfigGetDeviceInfo(&mut query.header) };
    if result != 0 {
        return Err(format!("gpu_adapter_identity:{result}"));
    }
    let end = query
        .adapterDevicePath
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(query.adapterDevicePath.len());
    let id = normalize_device_path(&String::from_utf16_lossy(&query.adapterDevicePath[..end]))
        .ok_or("gpu_pci_identity_unavailable")?;
    let end = desc
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(desc.Description.len());
    Ok(Adapter {
        id,
        name: String::from_utf16_lossy(&desc.Description[..end]),
        vendor_id: desc.VendorId,
        device_id: desc.DeviceId,
        subsystem_id: desc.SubSysId,
        revision: desc.Revision,
        luid: format!(
            "{:08X}{:08X}",
            desc.AdapterLuid.HighPart as u32, desc.AdapterLuid.LowPart
        ),
    })
}

fn hardware_adapters() -> Result<Vec<(Adapter, IDXGIAdapter1)>, String> {
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(|e| format!("gpu_factory:{e}"))?;
    let mut adapters = Vec::new();
    for index in 0..64 {
        let adapter = match unsafe { factory.EnumAdapters1(index) } {
            Ok(adapter) => adapter,
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(error) => return Err(format!("gpu_enumerate:{error}")),
        };
        let desc = unsafe { adapter.GetDesc1() }.map_err(|e| format!("gpu_description:{e}"))?;
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            continue;
        }
        // A physical identity is required. Display-only names never authorize load selection.
        if let Ok(id) = identity(desc) {
            adapters.push((id, adapter));
        }
    }
    Ok(adapters)
}

pub fn enumerate() -> Result<Vec<Adapter>, String> {
    Ok(hardware_adapters()?
        .into_iter()
        .map(|(identity, _)| identity)
        .collect())
}

const SHADER: &[u8] = br#"
RWStructuredBuffer<float4> result : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 tid : SV_DispatchThreadID) {
    float4 x = float4(tid.x + 1, tid.x + 2, tid.x + 3, tid.x + 4) * 0.000001;
    [loop] for (uint i = 0; i < 256; ++i) {
        x = frac(mad(x, float4(1.000013, 1.000017, 1.000019, 1.000023), 0.000007));
        x = sqrt(x + 0.00001);
    }
    result[tid.x] = x;
}
"#;

pub struct GpuLoad {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    shader: ID3D11ComputeShader,
    output: ID3D11UnorderedAccessView,
    completion: ID3D11Query,
}

impl GpuLoad {
    pub fn new(adapter_id: &str) -> Result<Self, String> {
        let (_, adapter) = hardware_adapters()?
            .into_iter()
            .find(|(identity, _)| identity.id == adapter_id)
            .ok_or("gpu_adapter_identity_changed")?;
        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_SINGLETHREADED,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(|e| format!("gpu_device:{e}"))?;
        let device = device.ok_or("gpu_device_missing")?;
        let context = context.ok_or("gpu_context_missing")?;
        let mut code = None;
        let mut errors = None;
        unsafe {
            D3DCompile(
                SHADER.as_ptr() as _,
                SHADER.len(),
                s!("clearflow-calibration"),
                None,
                None,
                s!("main"),
                s!("cs_5_0"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        }
        .map_err(|e| format!("gpu_shader_compile:{e}"))?;
        let code = code.ok_or("gpu_shader_missing")?;
        let bytes = unsafe {
            std::slice::from_raw_parts(code.GetBufferPointer() as *const u8, code.GetBufferSize())
        };
        let mut shader = None;
        unsafe { device.CreateComputeShader(bytes, None, Some(&mut shader)) }
            .map_err(|e| format!("gpu_shader:{e}"))?;
        let mut buffer = None;
        let description = D3D11_BUFFER_DESC {
            ByteWidth: 64 * 64 * 16,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
            MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
            StructureByteStride: 16,
            ..Default::default()
        };
        unsafe { device.CreateBuffer(&description, None, Some(&mut buffer)) }
            .map_err(|e| format!("gpu_buffer:{e}"))?;
        let buffer = buffer.ok_or("gpu_buffer_missing")?;
        let mut output = None;
        unsafe { device.CreateUnorderedAccessView(&buffer, None, Some(&mut output)) }
            .map_err(|e| format!("gpu_output:{e}"))?;
        let mut completion = None;
        unsafe {
            device.CreateQuery(
                &D3D11_QUERY_DESC {
                    Query: D3D11_QUERY_EVENT,
                    MiscFlags: 0,
                },
                Some(&mut completion),
            )
        }
        .map_err(|e| format!("gpu_query:{e}"))?;
        Ok(Self {
            device,
            context,
            shader: shader.ok_or("gpu_shader_missing")?,
            output: output.ok_or("gpu_output_missing")?,
            completion: completion.ok_or("gpu_query_missing")?,
        })
    }

    pub fn step(&mut self, percent: u8) -> Result<(), String> {
        if percent > 100 {
            return Err("gpu_load_percent".into());
        }
        let cycle = Instant::now();
        let busy = Duration::from_millis(u64::from(percent));
        while cycle.elapsed() < busy {
            unsafe {
                self.context.CSSetShader(&self.shader, None);
                self.context.CSSetUnorderedAccessViews(
                    0,
                    1,
                    Some([Some(self.output.clone())].as_ptr()),
                    None,
                );
                self.context.Dispatch(64, 1, 1);
                self.context.End(&self.completion);
                self.context.Flush();
            }
            // Bound queued work to one dispatch, including while the GPU is busy elsewhere.
            let deadline = Instant::now() + Duration::from_millis(500);
            loop {
                let mut done = 0u32;
                unsafe {
                    self.context
                        .GetData(&self.completion, Some(&mut done as *mut _ as _), 4, 0)
                }
                .map_err(|e| format!("gpu_completion:{e}"))?;
                if done != 0 {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err("gpu_completion_timeout".into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            unsafe { self.device.GetDeviceRemovedReason() }
                .map_err(|e| format!("gpu_device_removed:{e}"))?;
        }
        std::thread::sleep(Duration::from_millis(100).saturating_sub(cycle.elapsed()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pci_instance_identity_matches_lhm_and_preserves_identical_card_instances() {
        let first = r"\\?\PCI#VEN_10DE&DEV_28A0&SUBSYS_12341028&REV_A1#4&111&0&0008#{1ca05180-a699-450a-9a0c-de4fbe3ddd89}";
        let second = first.replace("4&111", "4&222");
        assert_eq!(
            normalize_device_path(first).as_deref(),
            Some(r"PCI\VEN_10DE&DEV_28A0&SUBSYS_12341028&REV_A1\4&111&0&0008")
        );
        assert_ne!(normalize_device_path(first), normalize_device_path(&second));
        assert_eq!(
            normalize_device_path(r"\\?\ROOT#BasicRender#0000#{test}"),
            None
        );
    }
}
