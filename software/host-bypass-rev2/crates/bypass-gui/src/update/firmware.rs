use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[cfg(test)]
use base64::{engine::general_purpose::STANDARD, Engine};
use bypass_core::protocol::v2::message::{FirmwareInfo, FirmwareVariant};
use reqwest::Url;
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};

use super::{
    github, https_client, percentage, read_limited, uf2,
    windows_usb::{self, UsbLocation},
};
use crate::control::Control;
use crate::serial_link::{FirmwareTarget, SerialIo, SessionProbe};

const POLL: Duration = Duration::from_millis(200);
const REENUMERATION_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Release {
    schema: u8,
    board: String,
    outputs_confirmed: bool,
    variant: String,
    pub(super) version: Version,
    sha256: String,
    size: usize,
}

#[derive(Clone)]
pub(super) struct Offer {
    target: FirmwareTarget,
    pub(super) release: Release,
    image: Url,
}

pub(super) fn version(info: FirmwareInfo) -> Version {
    let [major, minor, patch] = info.version.map(u64::from);
    Version::new(major, minor, patch)
}

pub(super) async fn wait_for_target(io: &SerialIo) -> Result<FirmwareTarget, String> {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match io.firmware_target() {
            Ok(Some(target)) => return Ok(target),
            Ok(None) if Instant::now() < deadline => tokio::time::sleep(POLL).await,
            Ok(None) => return Err("firmware_info_timeout".into()),
            Err(error) => return Err(error),
        }
    }
}

fn channel(info: FirmwareInfo) -> Result<(String, FirmwareVariant), String> {
    let variant = info.variant.ok_or("firmware_variant_unknown")?;
    if variant.is_backport() && !info.outputs_confirmed {
        return Err("firmware_variant_unknown".into());
    }
    let profile = if info.outputs_confirmed {
        "confirmed"
    } else {
        "provisional"
    };
    Ok((format!("{profile}-{}", variant.release_name()), variant))
}

pub(super) async fn check(
    app: &AppHandle,
    target: FirmwareTarget,
) -> Result<Option<Offer>, String> {
    let (channel, variant) = channel(target.info)?;
    let entry = github::lookup(app, &channel).await?;
    let manifest = format!("firmware-rp2040-v2-{channel}.json");
    let client = https_client()?;
    let response = client
        .get(entry.asset(&manifest)?)
        .send()
        .await
        .map_err(|_| "update_github_unavailable")?;
    let data = read_limited(response, 8192, "firmware_invalid_size", |_, _| {}).await?;
    let url = entry.asset(&format!("{manifest}.sig"))?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|_| "update_github_unavailable")?;
    let signature = read_limited(response, 8192, "firmware_invalid_size", |_, _| {}).await?;
    let key = github::public_key(app)?;
    let release = verify_release(
        &data,
        &signature,
        key,
        target.info.outputs_confirmed,
        variant,
    )?;
    if release.version != entry.version || release.sha256 != entry.sha256 {
        return Err("update_invalid_index".into());
    }
    if release.version <= version(target.info) {
        return Ok(None);
    }
    let image = entry.asset(&format!("rp2040-v2-{channel}-{}.uf2", release.version))?;
    Ok(Some(Offer {
        target,
        release,
        image,
    }))
}

fn verify_release(
    data: &[u8],
    signature: &[u8],
    key: &str,
    outputs_confirmed: bool,
    variant: FirmwareVariant,
) -> Result<Release, String> {
    github::verify(data, signature, key).map_err(|_| "firmware_bad_signature")?;
    let release: Release = serde_json::from_slice(data).map_err(|_| "firmware_invalid_manifest")?;
    if release.schema != 2
        || release.board != "rp2040_v2"
        || release.outputs_confirmed != outputs_confirmed
        || release.variant != variant.release_name()
        || !release.version.build.is_empty()
        || !release.version.pre.is_empty()
        || [
            release.version.major,
            release.version.minor,
            release.version.patch,
        ]
        .into_iter()
        .any(|part| part > u64::from(u16::MAX))
        || release.sha256.len() != 64
        || !release
            .sha256
            .bytes()
            .all(|digit| digit.is_ascii_hexdigit())
        || release.size == 0
        || release.size > uf2::MAX_UF2_BYTES
    {
        return Err("firmware_invalid_manifest".into());
    }
    Ok(release)
}

fn verify_image(image: &[u8], release: &Release) -> Result<(), String> {
    if image.len() != release.size
        || !format!("{:x}", Sha256::digest(image)).eq_ignore_ascii_case(&release.sha256)
    {
        return Err("firmware_image_mismatch".into());
    }
    let info = uf2::validate(image)?;
    if !release.matches(info) {
        return Err("firmware_image_mismatch".into());
    }
    Ok(())
}

impl Release {
    fn matches(&self, info: FirmwareInfo) -> bool {
        info.variant.map(FirmwareVariant::release_name) == Some(self.variant.as_str())
            && info.outputs_confirmed == self.outputs_confirmed
            && version(info) == self.version
    }
}

pub(super) async fn install(
    app: &AppHandle,
    io: &SerialIo,
    control: &Control,
    offer: Offer,
    context: crate::board::BoardRequestContext,
    report: impl Fn(&'static str, Option<u8>),
) -> Result<(), String> {
    io.check_firmware_stop(&offer.target)?;
    io.check_firmware_intent(&offer.target, &context)?;
    let location = UsbLocation::of_port(&offer.target.port)?;
    report("downloading", None);
    let response = https_client()?
        .get(offer.image.clone())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let image = read_limited(
        response,
        offer.release.size,
        "firmware_invalid_size",
        |received, _| {
            report(
                "downloading",
                percentage(received, Some(offer.release.size as u64)),
            );
        },
    )
    .await?;
    report("verifying", None);
    verify_image(&image, &offer.release)?;

    let recovery = save_recovery_image(app, &offer, &image)?;
    let result = flash(io, control, &offer, &location, image, &context, report).await;
    result.map_err(|error| format!("{error}\n{}", recovery.display()))
}

fn save_recovery_image(app: &AppHandle, offer: &Offer, image: &[u8]) -> Result<PathBuf, String> {
    let name = offer
        .image
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .ok_or("firmware_invalid_manifest")?;
    let directory = app
        .path()
        .app_local_data_dir()
        .map_err(|e| e.to_string())?
        .join("firmware");
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let file = directory.join(name);
    let mut temporary = tempfile::NamedTempFile::new_in(&directory).map_err(|e| e.to_string())?;
    temporary.write_all(image).map_err(|e| e.to_string())?;
    temporary.as_file().sync_all().map_err(|e| e.to_string())?;
    temporary.persist(&file).map_err(|e| e.to_string())?;
    Ok(file)
}

async fn flash(
    io: &SerialIo,
    control: &Control,
    offer: &Offer,
    location: &UsbLocation,
    image: Vec<u8>,
    context: &crate::board::BoardRequestContext,
    report: impl Fn(&'static str, Option<u8>),
) -> Result<(), String> {
    if location.port()?.as_deref() != Some(offer.target.port.as_str())
        || location.boot_volume()?.is_some()
    {
        return Err("firmware_device_changed".into());
    }
    report("waiting_bootsel", None);
    io.enter_firmware_bootsel(&offer.target, context)?;
    let deadline = Instant::now() + REENUMERATION_TIMEOUT;
    let volume = loop {
        if let Some(volume) = location.boot_volume()? {
            break volume;
        }
        if Instant::now() >= deadline {
            return Err("firmware_bootsel_timeout".into());
        }
        tokio::time::sleep(POLL).await;
    };
    report("writing", None);
    let write = tauri::async_runtime::spawn_blocking(move || windows_usb::copy_uf2(volume, &image))
        .await
        .map_err(|e| e.to_string())?;
    // The ROM can reboot before Windows completes the write or flush call. The returning
    // device and its reported version decide whether programming succeeded.
    report("reconnecting", None);
    let mut readback_matches = false;
    let deadline = Instant::now() + REENUMERATION_TIMEOUT;
    loop {
        if let Some(port) = location.port()? {
            match io.connected_port() {
                SessionProbe::Closed => {
                    let _ = control.connect(&port, None);
                }
                SessionProbe::Open(open) if open.eq_ignore_ascii_case(&port) => {
                    if let Ok(Some(target)) = io.firmware_target() {
                        if target.hello.nonce != offer.target.hello.nonce {
                            if target.hello.device_id != offer.target.hello.device_id
                                || !offer.release.matches(target.info)
                            {
                                return Err("firmware_readback_mismatch".into());
                            }
                            readback_matches = true;
                            if io.check_firmware_stop(&target).is_ok() {
                                return Ok(());
                            }
                        }
                    }
                }
                SessionProbe::Open(_) => return Err("firmware_device_changed".into()),
                SessionProbe::Unknown => {}
            }
        }
        if Instant::now() >= deadline {
            if readback_matches {
                return Err("firmware_stop_unconfirmed".into());
            }
            return Err(write.err().map_or_else(
                || "firmware_reconnect_timeout".into(),
                |error| format!("firmware_write_failed: {error}"),
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Public verification material from a disposable release key.
    const KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXkgMDlCMzZDQUVCNjhDMzdGOQ0KUldUNU40eTJybXl6Q1IzOUpERldOb1dtemNDejMrVlM4Tklaa0dYTUlXbVI0Vit6QkZvWkY0MmsNCg==";
    const MANIFEST: &str = "eyJzY2hlbWEiOjIsImJvYXJkIjoicnAyMDQwX3YyIiwib3V0cHV0c19jb25maXJtZWQiOmZhbHNlLCJ2YXJpYW50IjoiaGVhZGxlc3MiLCJ2ZXJzaW9uIjoiMC4yLjEiLCJzaXplIjoxMDI0LCJzaGEyNTYiOiIwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwIn0=";
    const SIGNATURE: &[u8] = b"dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIG1pbmlzaWduIHNlY3JldCBrZXkNClJVVDVONHkycm15ekNlSDA4SDZqWHJoZCs3dmo5KzhMOW9GM3JRdVBHREtoV3pyY0RqZXdUeVMxbTZISGE4aXFRMmVIVmFkRVJpazgweUlIWktuSUxWVHd4djVEMTV0Nk1BMD0NCnRydXN0ZWQgY29tbWVudDogdmVyc2lvbjowLjIuMQ0KSVU1RjdsV0pnOHZyazZ3Ym9QNnFQVW8ya2EzK01IcTJCbVpHcUJyc1Baa0tjWFJScTN5ZFB2NWtvNFNpZU9HSVJJUXNTcUZibU1nRG9PdERmK0VMQUE9PQ0K";

    #[test]
    fn backports_use_separate_confirmed_channels_and_reject_cross_flashing() {
        use FirmwareVariant::{Headless, V1Backport, V1BackportUsbRecovery};
        for (variant, expected) in [
            (V1Backport, "confirmed-v1backport"),
            (V1BackportUsbRecovery, "confirmed-v1backport-usb-recovery"),
        ] {
            let info = FirmwareInfo {
                version: [0, 2, 1],
                outputs_confirmed: true,
                variant: Some(variant),
            };
            assert_eq!(channel(info).unwrap().0, expected);
            assert!(channel(FirmwareInfo {
                outputs_confirmed: false,
                ..info
            })
            .is_err());
            let release = Release {
                schema: 2,
                board: "rp2040_v2".into(),
                outputs_confirmed: true,
                variant: variant.release_name().into(),
                version: version(info),
                sha256: "0".repeat(64),
                size: 1024,
            };
            for other in [Headless, V1Backport, V1BackportUsbRecovery] {
                assert_eq!(
                    release.matches(FirmwareInfo {
                        variant: Some(other),
                        ..info
                    }),
                    other == variant
                );
            }
        }
    }

    #[test]
    fn signed_release_and_readback_require_the_same_variant_and_output_profile() {
        use FirmwareVariant::{Headless, Panel};
        let mut manifest = STANDARD.decode(MANIFEST).unwrap();
        let release = verify_release(&manifest, SIGNATURE, KEY, false, Headless).unwrap();
        let info = FirmwareInfo {
            version: [0, 2, 1],
            outputs_confirmed: false,
            variant: Some(Headless),
        };
        assert_eq!(channel(info).unwrap().0, "provisional-headless");
        assert_eq!(
            channel(FirmwareInfo {
                variant: None,
                ..info
            })
            .unwrap_err(),
            "firmware_variant_unknown"
        );
        assert!(release.matches(info));
        for variant in [None, Some(Panel)] {
            assert!(!release.matches(FirmwareInfo { variant, ..info }));
        }
        assert!(!release.matches(FirmwareInfo {
            outputs_confirmed: true,
            ..info
        }));
        assert!(!release.matches(FirmwareInfo {
            version: [0, 2, 0],
            ..info
        }));
        for (outputs, variant) in [(true, Headless), (false, Panel)] {
            assert_eq!(
                verify_release(&manifest, SIGNATURE, KEY, outputs, variant)
                    .err()
                    .as_deref(),
                Some("firmware_invalid_manifest")
            );
        }
        manifest[0] = b'[';
        assert_eq!(
            verify_release(&manifest, SIGNATURE, KEY, false, Headless)
                .err()
                .as_deref(),
            Some("firmware_bad_signature")
        );
    }
}
