//! M5-U window gate: the shipped window must be able to reach the documented
//! product minimum of 1024×640.
//!
//! `docs/M1-CONTRACT.md:21` records the gap: the M1 shell shipped
//! `minWidth/minHeight = 1200/760`, so a 1024×640 acceptance run could not even
//! open the window at that size ("M1-B/M5 做 1024×640 验收时需把
//! `minWidth/minHeight` 调回 1024×640 再验，否则该验收无法执行（TODO）").
//! The floor now lives in the config; this test reads the real file so the
//! number cannot drift back above the documented target without turning red.
//!
//! The layout side of the same gate (no horizontal scroll, the top-bar all-stop
//! staying reachable) is measured against the preview harness in
//! `analysis/next-wave-2026-10-30/01-window-gate.md`; the CSS invariants that
//! make it hold are pinned by
//! `tools/ui-preview/tests/window-gate.test.mjs`.

use serde_json::Value;

fn tauri_conf() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json");
    let text = std::fs::read_to_string(&path).expect("tauri.conf.json must stay readable");
    serde_json::from_str(&text).expect("tauri.conf.json must stay valid JSON")
}

fn number(window: &Value, key: &str) -> f64 {
    window
        .get(key)
        .and_then(Value::as_f64)
        .unwrap_or_else(|| panic!("`{key}` must be a number in {window}"))
}

#[test]
fn the_main_window_can_shrink_to_the_documented_1024x640_minimum() {
    let conf = tauri_conf();
    let windows = conf["app"]["windows"]
        .as_array()
        .expect("app.windows must be an array");
    assert_eq!(windows.len(), 1, "the production shell has exactly one window");
    let window = &windows[0];
    assert_eq!(
        window["label"].as_str(),
        Some("main"),
        "the close (D4) and capability wiring is bound to `main`"
    );

    assert_eq!(
        number(window, "minWidth"),
        1024.0,
        "minWidth must be the 1024 px product minimum (docs/M1-CONTRACT.md:21), \
         otherwise the 1024-wide acceptance run cannot be performed at all"
    );
    assert_eq!(
        number(window, "minHeight"),
        640.0,
        "minHeight must be the 640 px product minimum, otherwise the 640-high \
         acceptance run cannot be performed at all"
    );

    // The default size must itself be a legal size: never below the floor, or
    // the first frame would be clamped (and the acceptance shot mislabeled).
    assert!(
        number(window, "width") >= number(window, "minWidth"),
        "the default width must not be smaller than minWidth"
    );
    assert!(
        number(window, "height") >= number(window, "minHeight"),
        "the default height must not be smaller than minHeight"
    );
    assert_eq!(
        window["resizable"].as_bool(),
        Some(true),
        "the operator must be able to reach the minimum by dragging the frame"
    );
}
