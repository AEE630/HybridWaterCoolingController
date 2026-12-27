use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::AppHandle;

#[cfg(windows)]
mod firmware;
#[cfg(windows)]
mod github;
#[cfg(windows)]
mod sidecar;
#[cfg(windows)]
mod uf2;
#[cfg(windows)]
mod windows_usb;

use crate::{control::Control, engine::AppState};

#[cfg(windows)]
const MAX_INSTALLER_BYTES: usize = 128 * 1024 * 1024;

#[cfg(windows)]
fn https_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .https_only(true)
        .redirect(github::redirects())
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())
}

#[cfg(windows)]
async fn read_limited(
    response: reqwest::Response,
    limit: usize,
    size_error: &str,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<Vec<u8>, String> {
    let mut response = response.error_for_status().map_err(|e| e.to_string())?;
    let total = response.content_length();
    if total.is_some_and(|length| length > limit as u64) {
        return Err(size_error.into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if chunk.len() > limit - bytes.len() {
            return Err(size_error.into());
        }
        bytes.extend_from_slice(&chunk);
        progress(bytes.len() as u64, total);
    }
    Ok(bytes)
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Software,
    Sidecar,
    Firmware,
}

#[derive(Clone, Serialize)]
struct Progress {
    kind: Kind,
    stage: &'static str,
    percent: Option<u8>,
}

#[derive(Serialize)]
pub struct Status {
    software_version: String,
    configured: bool,
    software_installable: bool,
    progress: Option<Progress>,
}

#[derive(Serialize)]
pub struct Check {
    current: String,
    available: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    firmware_variant: Option<u8>,
}

#[derive(Serialize)]
pub struct Installed {
    version: String,
}

#[derive(Default)]
pub struct Updates {
    progress: Mutex<Option<Progress>>,
    #[cfg(windows)]
    operation: tokio::sync::Mutex<()>,
    #[cfg(windows)]
    software: Mutex<Option<(tauri_plugin_updater::Update, String)>>,
    #[cfg(windows)]
    sidecar: Mutex<Option<sidecar::Offer>>,
    #[cfg(windows)]
    firmware: Mutex<Option<firmware::Offer>>,
}

#[tauri::command]
pub fn update_status(app: AppHandle, updates: tauri::State<'_, Updates>) -> Status {
    Status {
        software_version: app.package_info().version.to_string(),
        configured: cfg!(windows)
            && app
                .config()
                .plugins
                .0
                .get("updater")
                .and_then(|plugin| plugin.get("pubkey"))
                .and_then(|key| key.as_str())
                .is_some_and(|key| !key.is_empty()),
        software_installable: matches!(
            tauri::utils::platform::bundle_type(),
            Some(tauri::utils::config::BundleType::Nsis)
        ),
        progress: updates.progress.lock().unwrap().clone(),
    }
}

#[tauri::command]
pub async fn check_update(
    app: AppHandle,
    updates: tauri::State<'_, Updates>,
    engine: tauri::State<'_, std::sync::Arc<AppState>>,
    kind: Kind,
) -> Result<Check, String> {
    #[cfg(windows)]
    {
        let _operation = updates.operation.try_lock().map_err(|_| "update_busy")?;
        updates.report(kind, "checking", None);
        let result = updates.check(&app, &engine, kind).await;
        updates.clear_progress();
        result
    }
    #[cfg(not(windows))]
    {
        let _ = (app, updates, engine, kind);
        Err("update_platform_unsupported".into())
    }
}

#[tauri::command]
pub async fn install_update(
    app: AppHandle,
    updates: tauri::State<'_, Updates>,
    engine: tauri::State<'_, std::sync::Arc<AppState>>,
    control: tauri::State<'_, std::sync::Arc<Control>>,
    kind: Kind,
    version: String,
    context: Option<crate::board::BoardRequestContext>,
) -> Result<Installed, String> {
    #[cfg(windows)]
    {
        let _operation = updates.operation.try_lock().map_err(|_| "update_busy")?;
        let result = match kind {
            Kind::Software => updates.install_software(&app, &control, &version).await,
            Kind::Sidecar => updates.install_sidecar(&app, &control, &version).await,
            Kind::Firmware => {
                updates
                    .install_firmware(
                        &app,
                        &engine,
                        &control,
                        &version,
                        context.ok_or("stale_intent")?,
                    )
                    .await
            }
        };
        updates.clear_progress();
        result.map(|()| Installed { version })
    }
    #[cfg(not(windows))]
    {
        let _ = (app, updates, engine, control, kind, version, context);
        Err("update_platform_unsupported".into())
    }
}

#[cfg(windows)]
impl Updates {
    fn report(&self, kind: Kind, stage: &'static str, percent: Option<u8>) {
        *self.progress.lock().unwrap() = Some(Progress {
            kind,
            stage,
            percent,
        });
    }

    fn clear_progress(&self) {
        *self.progress.lock().unwrap() = None;
    }

    async fn check(&self, app: &AppHandle, engine: &AppState, kind: Kind) -> Result<Check, String> {
        use tauri_plugin_updater::UpdaterExt;
        match kind {
            Kind::Sidecar => self.check_sidecar(app).await,
            Kind::Software => {
                *self.software.lock().unwrap() = None;
                let entry = github::lookup(app, "software").await?;
                let endpoint = entry.asset("latest.json")?;
                let update = app
                    .updater_builder()
                    .endpoints(vec![endpoint])
                    .map_err(|e| e.to_string())?
                    .timeout(std::time::Duration::from_secs(60))
                    .configure_client(|client| {
                        client.https_only(true).redirect(github::redirects())
                    })
                    .build()
                    .map_err(|e| e.to_string())?
                    .check()
                    .await
                    .map_err(|e| e.to_string())?;
                let expected = entry.version.to_string();
                let installer = entry.asset(&format!("Clearflow_{expected}_x64-setup.exe"))?;
                if let Some(candidate) = &update {
                    if candidate.version != expected || candidate.download_url != installer {
                        return Err("update_invalid_index".into());
                    }
                } else if entry.version > app.package_info().version {
                    return Err("update_invalid_index".into());
                }
                let available = update.as_ref().map(|update| update.version.clone());
                *self.software.lock().unwrap() = update.map(|item| (item, entry.sha256));
                Ok(Check {
                    current: app.package_info().version.to_string(),
                    firmware_variant: None,
                    available,
                })
            }
            Kind::Firmware => {
                *self.firmware.lock().unwrap() = None;
                let io = engine.serial_io.as_ref().ok_or("firmware_connect_v2")?;
                let target = firmware::wait_for_target(io).await?;
                let current = firmware::version(target.info).to_string();
                let firmware_variant = target.info.variant.map(|variant| variant as u8);
                let offer = firmware::check(app, target).await?;
                let available = offer
                    .as_ref()
                    .map(|offer| offer.release.version.to_string());
                *self.firmware.lock().unwrap() = offer;
                Ok(Check {
                    current,
                    available,
                    firmware_variant,
                })
            }
        }
    }

    async fn install_software(
        &self,
        app: &AppHandle,
        control: &std::sync::Arc<Control>,
        version: &str,
    ) -> Result<(), String> {
        if tauri::utils::platform::bundle_type() != Some(tauri::utils::config::BundleType::Nsis) {
            return Err("software_installer_required".into());
        }
        let (update, digest) = self
            .software
            .lock()
            .unwrap()
            .clone()
            .filter(|(update, _)| update.version == version)
            .ok_or("update_check_required")?;
        control.install_with_link_closed(|| Ok(()))?;
        self.report(Kind::Software, "downloading", None);
        let response = https_client()?
            .get(update.download_url.clone())
            .headers(update.headers.clone())
            .header(reqwest::header::ACCEPT, "application/octet-stream")
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let data = read_limited(
            response,
            MAX_INSTALLER_BYTES,
            "software_invalid_size",
            |received, total| {
                self.report(Kind::Software, "downloading", percentage(received, total));
            },
        )
        .await?;
        self.report(Kind::Software, "verifying", None);
        use sha2::{Digest, Sha256};
        if format!("{:x}", Sha256::digest(&data)) != digest {
            return Err("update_invalid_index".into());
        }
        update.verify(&data).map_err(|e| e.to_string())?;

        self.report(Kind::Software, "installing", None);
        let control = control.clone();
        let (send, receive) = tokio::sync::oneshot::channel();
        app.run_on_main_thread(move || {
            let result = control.install_with_link_closed(|| {
                control.flush_update_log();
                update.install(data).map_err(|e| e.to_string())
            });
            let _ = send.send(result);
        })
        .map_err(|e| e.to_string())?;
        receive.await.map_err(|e| e.to_string())?
    }

    async fn install_firmware(
        &self,
        app: &AppHandle,
        engine: &AppState,
        control: &Control,
        version: &str,
        context: crate::board::BoardRequestContext,
    ) -> Result<(), String> {
        let offer = self
            .firmware
            .lock()
            .unwrap()
            .clone()
            .filter(|offer| offer.release.version.to_string() == version)
            .ok_or("update_check_required")?;
        let io = engine.serial_io.as_ref().ok_or("firmware_connect_v2")?;
        firmware::install(app, io, control, offer, context, |stage, percent| {
            self.report(Kind::Firmware, stage, percent);
        })
        .await
    }
}

#[cfg(windows)]
fn percentage(received: u64, total: Option<u64>) -> Option<u8> {
    total
        .filter(|total| *total > 0)
        .map(|total| (received.saturating_mul(100) / total).min(100) as u8)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[tokio::test]
    async fn download_limit_applies_with_and_without_content_length() {
        for (headers_and_body, limit, expected) in [
            ("Content-Length: 4\r\n\r\ndata", 4, Ok(b"data".to_vec())),
            ("Content-Length: 4\r\n\r\ndata", 3, Err("size".to_string())),
            (
                "Transfer-Encoding: chunked\r\n\r\n2\r\nda\r\n2\r\nta\r\n0\r\n\r\n",
                3,
                Err("size".to_string()),
            ),
        ] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let address = listener.local_addr().unwrap();
            let writer = std::thread::spawn(move || {
                let (mut connection, _) = listener.accept().unwrap();
                for line in BufReader::new(&connection).lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                write!(
                    connection,
                    "HTTP/1.1 200 OK\r\nConnection: close\r\n{headers_and_body}"
                )
                .unwrap();
            });
            let response = reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .get(format!("http://{address}"))
                .send()
                .await
                .unwrap();
            assert_eq!(
                read_limited(response, limit, "size", |_, _| {}).await,
                expected
            );
            writer.join().unwrap();
        }
    }
}
