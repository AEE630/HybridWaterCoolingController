//! The D4 explicit Exit guard's only backend dependency: the window capability.
//!
//! Native X now hides to tray in Rust. The explicit tray Exit request is
//! confirmed in `frontend/close.js` (`tools/ui-preview/tests/close.test.mjs`).
//! What this test owns is the permission that lets the page finish that exit:
//! WebView2 ignores `window.close()` for a host-created window, so the guard
//! calls the Tauri handle's `destroy()`, which the ACL grants as
//! `core:window:allow-destroy`.
//!
//! This test pins that grant. If it disappears, the confirmation still appears
//! and the confirm button silently stops closing — the same "first click does
//! nothing" shape this fix removes. It also pins that nothing broader was
//! granted while fixing it: no `allow-close`, no fs, shell or http.

mod tests {
    use serde_json::Value;

    const CAPABILITY: &str = include_str!("../capabilities/default.json");

    fn capability() -> Value {
        serde_json::from_str(CAPABILITY).expect("capabilities/default.json must stay valid JSON")
    }

    fn permissions() -> Vec<String> {
        capability()["permissions"]
            .as_array()
            .expect("permissions must be an array")
            .iter()
            .map(|value| value.as_str().expect("permissions must be strings").to_string())
            .collect()
    }

    #[test]
    fn the_close_guard_keeps_the_one_window_permission_it_needs() {
        let value = capability();
        assert_eq!(value["identifier"].as_str(), Some("default"));
        assert_eq!(
            value["windows"].as_array().map(|windows| windows.len()),
            Some(1),
            "the grant belongs to the one main window"
        );
        assert_eq!(value["windows"][0].as_str(), Some("main"));

        let granted = permissions();
        assert!(
            granted.iter().any(|permission| permission == "core:window:allow-destroy"),
            "without allow-destroy the confirmed close cannot close the window: {granted:?}"
        );
        assert_eq!(
            granted.iter().filter(|permission| *permission == "core:default").count(),
            1,
            "core:default stays the base grant"
        );
    }

    #[test]
    fn the_close_fix_grants_nothing_beyond_the_handle_destroy() {
        let granted = permissions();
        let mut unexpected: Vec<&String> = granted
            .iter()
            .filter(|permission| {
                let permission = permission.as_str();
                permission != "core:default" && permission != "core:window:allow-destroy"
            })
            .collect();
        unexpected.sort();
        assert!(
            unexpected.is_empty(),
            "the close fix must not widen the capability; unexpected grants: {unexpected:?}"
        );

        for forbidden in ["allow-close", "core:fs", "core:shell", "core:http"] {
            assert!(
                !granted.iter().any(|permission| permission.contains(forbidden)),
                "{forbidden} is not part of the close path"
            );
        }
    }
}
