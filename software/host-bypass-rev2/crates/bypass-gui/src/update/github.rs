use std::collections::BTreeMap;

use base64::{engine::general_purpose::STANDARD, Engine};
use minisign_verify::{PublicKey, Signature};
use reqwest::{redirect, Url};
use semver::Version;
use serde::Deserialize;
use tauri::AppHandle;

use super::{https_client, read_limited};

const RELEASES: &str = "https://github.com/AEE630/HybridWaterCoolingController/releases/";
const INVALID: &str = "update_invalid_index";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    payload: String,
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    schema: u8,
    release: String,
    channels: BTreeMap<String, Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    tag: String,
    pub version: Version,
    pub sha256: String,
}

impl Entry {
    pub fn asset(&self, filename: &str) -> Result<Url, String> {
        // Only callers in this module's parent supply filenames. No URLs from the index.
        Url::parse(&format!("{RELEASES}download/{}/{filename}", self.tag))
            .map_err(|_| INVALID.into())
    }
}

fn valid_tag(tag: &str) -> bool {
    let Some(date) = tag.strip_prefix("release-") else {
        return false;
    };
    let parts: Vec<_> = date.split('.').collect();
    parts.len() == 4
        && parts[0].len() == 4
        && parts[1].len() == 2
        && parts[2].len() == 2
        && !parts[3].starts_with('0')
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn allowed_redirect(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && (url.as_str().starts_with(RELEASES)
            || matches!(
                url.host_str(),
                Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
            ))
}

pub(super) fn redirects() -> redirect::Policy {
    redirect::Policy::custom(|attempt| {
        if attempt.previous().len() > 5 || !allowed_redirect(attempt.url()) {
            attempt.error("Unexpected GitHub Releases redirect")
        } else {
            attempt.follow()
        }
    })
}

pub(super) fn public_key(app: &AppHandle) -> Result<&str, String> {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|plugin| plugin.get("pubkey"))
        .and_then(|key| key.as_str())
        .filter(|key| !key.is_empty())
        .ok_or_else(|| "update_not_configured".into())
}

pub(super) fn verify(data: &[u8], signature: &[u8], key: &str) -> Result<(), String> {
    verified_comment(data, signature, key).map(|_| ())
}

pub(super) fn verified_comment(data: &[u8], signature: &[u8], key: &str) -> Result<String, String> {
    let decode = |bytes: &[u8]| -> Result<String, String> {
        let encoded = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
        String::from_utf8(STANDARD.decode(encoded.trim()).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())
    };
    let public_key = PublicKey::decode(&decode(key.as_bytes())?).map_err(|e| e.to_string())?;
    let signature = Signature::decode(&decode(signature)?).map_err(|e| e.to_string())?;
    public_key
        .verify(data, &signature, false)
        .map_err(|e| e.to_string())?;
    Ok(signature.trusted_comment().to_owned())
}

fn parse(data: &[u8], key: &str) -> Result<Index, String> {
    let envelope: Envelope = serde_json::from_slice(data).map_err(|_| INVALID)?;
    let bytes = envelope.payload.as_bytes();
    verify(bytes, envelope.signature.as_bytes(), key).map_err(|_| INVALID)?;
    let index: Index = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    if index.schema != 1 || !valid_tag(&index.release) || index.channels.is_empty() {
        return Err(INVALID.into());
    }
    for entry in index.channels.values() {
        if !valid_tag(&entry.tag)
            || !entry.version.pre.is_empty()
            || !entry.version.build.is_empty()
            || entry.sha256.len() != 64
            || !entry
                .sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(INVALID.into());
        }
    }
    Ok(index)
}

pub(super) async fn lookup(app: &AppHandle, channel: &str) -> Result<Entry, String> {
    let key = public_key(app)?;
    let response = https_client()?
        .get(format!("{RELEASES}latest/download/ota.json"))
        .send()
        .await
        .map_err(|_| "update_github_unavailable")?;
    if !response.status().is_success() {
        return Err("update_github_unavailable".into());
    }
    let bytes = read_limited(response, 32768, INVALID, |_, _| {}).await?;
    select(&bytes, key, channel)
}

pub(super) fn select(bytes: &[u8], key: &str, channel: &str) -> Result<Entry, String> {
    parse(bytes, key)?.channels.remove(channel).ok_or_else(|| {
        match channel {
            "software" => "software_channel_unavailable".into(),
            "sidecar" => "sidecar_channel_unavailable".into(),
            _ => "firmware_channel_unavailable".into(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tauri_signed_index_selects_a_pinned_asset_and_rejects_tampering() {
        // Generated with a disposable Tauri CLI test key, never used for publication.
        const KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEMyQzk0MEIyRUI0MTNEOUEKUldTYVBVSHJza0RKd2pEQnFlb2ErSGdFN05QMjl2ek9nS2JqU2hkS1N4RFJiZFRoUTlSYmttY2YK";
        const INDEX: &str = r#"{"payload":"{\"schema\":1,\"release\":\"release-2026.12.26.1\",\"channels\":{\"software\":{\"version\":\"0.1.0\",\"tag\":\"release-2026.12.26.1\",\"sha256\":\"7058739ed4c1852ca8e1c0f48d79db8859c1cc820d327208452e62d1e91a10ea\"},\"provisional-panel\":{\"version\":\"0.2.1\",\"tag\":\"release-2026.12.26.1\",\"sha256\":\"d982ac1046cf47aa387dc313ce46ca0efe9984f76760a0e08548249fdd93c5ba\"},\"confirmed-v1backport\":{\"version\":\"0.2.1\",\"tag\":\"release-2026.12.26.1\",\"sha256\":\"40d70fe3fe48946c8228f2358a883a0fc05de79176d7219f3555643fa4a1dd78\"}}}","signature":"dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVTYVBVSHJza0RKd3JHaVpEeENaTS9zY0JoT0NJQ25jaktlRUxIaGZlU1Z4RVRNbzVwL0Q1cSt1dzhmS0E2Y2FZRGtRSzRpOGtuZURhSkxUUHlReFZZNDZMUXBPRGZLTkE0PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4Mjk1MTQxCWZpbGU6aW5kZXgucGF5bG9hZAl2ZXJzaW9uOjEuMC4wCmkraHUvMkhHQTR1L2pPZjBOb3dxWnl5S1dRbmxvRkJoS3ZvQXdGaHJZQ2FDTFEzdWpnSERwRFNhaFBXVCtrSnJFT3A0QUd4NGZ3aG5Xbm9oS0VGOURRPT0K"}"#;
        let index = parse(INDEX.as_bytes(), KEY).unwrap();
        let entry = &index.channels["provisional-panel"];
        assert_eq!(entry.version, Version::new(0, 2, 1));
        assert_eq!(
            entry.asset("firmware.json").unwrap().as_str(),
            format!("{RELEASES}download/release-2026.12.26.1/firmware.json")
        );
        assert!(parse(INDEX.replace("0.2.1", "9.9.9").as_bytes(), KEY).is_err());
    }

    #[test]
    fn restrict_tags_and_redirects() {
        assert!(valid_tag("release-2026.12.26.1"));
        for tag in [
            "../main",
            "release-2026.12.26.1/../",
            "release-2026.12.26.1?",
            "latest",
        ] {
            assert!(!valid_tag(tag));
        }
        for url in [
            "https://github.com/other/repo/releases/download/file",
            "http://release-assets.githubusercontent.com/file",
            "https://release-assets.githubusercontent.com.evil.example/file",
        ] {
            assert!(!allowed_redirect(&Url::parse(url).unwrap()));
        }
        assert!(allowed_redirect(
            &Url::parse("https://release-assets.githubusercontent.com/file?token=test").unwrap()
        ));
    }
}
