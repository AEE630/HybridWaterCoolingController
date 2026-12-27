//! R9 CSP gate: the shipped window must carry a strict Content-Security-Policy
//! that still lets the local asset graph and the Tauri IPC bridge work.
//!
//! `main.rs` used to carry `TODO(R9, 67 §6.4)` next to `csp = null`; R9 now ships
//! a policy in `tauri.conf.json`. This test reads the real file (the same way
//! `window_gate.rs` reads the window floor) so the policy cannot silently drift
//! back to `null`, gain an `'unsafe-inline'` / `'unsafe-eval'` shortcut, or start
//! naming an external origin. The other half of the gate — the header actually
//! arriving in WebView2, zero CSP violations, `engine_mode` still answering — needs
//! a real webview and is recorded in
//! `analysis/next-wave-2026-10-30/07-csp.md`; a Rust test cannot start one.
//!
//! Why these sources and nothing broader:
//! - `script-src 'self'`: `index.html` has one external module script (`app.js`);
//!   Tauri's own bootstrap (`window.__TAURI__`, IPC) arrives as a WebView2
//!   initialization script outside the document, so it needs no nonce or hash.
//! - `style-src 'self'`: one stylesheet (`styles.css`); the only dynamic sizing
//!   (`service.js`'s progress bar) is a CSSOM property write, not inline CSS.
//! - `img-src 'self' data:`: the shell's inline `data:,` favicon plus any
//!   same-origin image; `data:` is not granted to scripts or styles.
//! - `connect-src ipc: http://ipc.localhost`: Tauri v2's IPC fetch target (`ipc:`
//!   on Linux/macOS, `http://ipc.localhost` on Windows). No other network origin.

use serde_json::Value;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::PathBuf;

fn gui_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn tauri_conf() -> Value {
    let path = gui_dir().join("tauri.conf.json");
    let text = std::fs::read_to_string(&path).expect("tauri.conf.json must stay readable");
    serde_json::from_str(&text).expect("tauri.conf.json must stay valid JSON")
}

fn csp_string(conf: &Value) -> String {
    conf["app"]["security"]["csp"]
        .as_str()
        .unwrap_or_else(|| {
            panic!(
                "app.security.csp must be a policy string; `null` (or a missing key) disables \
                 every directive and reopens R9: {conf}"
            )
        })
        .to_owned()
}

/// `name -> sources`, with duplicates rejected: a browser ignores the second
/// occurrence of a directive, so a duplicate could hide a weakening.
fn directives(csp: &str) -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    for part in csp.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let mut tokens = part.split_whitespace();
        let name = tokens.next().expect("a directive has a name").to_ascii_lowercase();
        let values: Vec<String> = tokens.map(|token| token.to_owned()).collect();
        assert!(
            map.insert(name.clone(), values).is_none(),
            "`{name}` appears twice in the policy; the browser would ignore one of them"
        );
    }
    map
}

fn sources<'a>(map: &'a BTreeMap<String, Vec<String>>, name: &str) -> &'a [String] {
    map.get(name)
        .unwrap_or_else(|| panic!("the policy needs a `{name}` directive"))
        .as_slice()
}

fn assert_sources(map: &BTreeMap<String, Vec<String>>, name: &str, expected: &[&str]) {
    let got: Vec<&str> = sources(map, name).iter().map(String::as_str).collect();
    assert_eq!(
        got.as_slice(),
        expected,
        "`{name}` must stay exactly {expected:?}; widening it is an R9 decision, not a fix"
    );
}

#[test]
fn the_window_ships_a_strict_content_security_policy() {
    let conf = tauri_conf();
    let security = &conf["app"]["security"];
    let csp = csp_string(&conf);
    assert!(!csp.trim().is_empty(), "an empty policy is the same as `null`");
    assert!(
        security.get("devCsp").is_none(),
        "debug serves `frontendDist` too, so a separate `devCsp` would let the debug build \
         quietly run a weaker policy than release"
    );
    assert_eq!(
        conf["app"]["withGlobalTauri"].as_bool(),
        Some(true),
        "the frontend has no bundler (C1) and `frontend/bridge.js` reads `window.__TAURI__`; \
         dropping the global API is a packaging decision (owner), not part of R9's CSP"
    );

    let map = directives(&csp);
    assert_sources(&map, "default-src", &["'self'"]);
    assert_sources(&map, "script-src", &["'self'"]);
    assert_sources(&map, "style-src", &["'self'"]);
    assert_sources(&map, "img-src", &["'self'", "data:"]);
    assert_sources(&map, "connect-src", &["ipc:", "http://ipc.localhost"]);
    for name in ["object-src", "base-uri", "form-action", "frame-ancestors"] {
        assert_sources(&map, name, &["'none'"]);
    }

    // Any extra directive (or a dropped one) is a policy change that must be
    // reviewed here first; this list is the whole contract.
    let documented: Vec<&str> = vec![
        "base-uri",
        "connect-src",
        "default-src",
        "form-action",
        "frame-ancestors",
        "img-src",
        "object-src",
        "script-src",
        "style-src",
    ];
    let parsed: Vec<&str> = map.keys().map(String::as_str).collect();
    assert_eq!(
        parsed, documented,
        "the policy grew or lost a directive; record the reason in 07-csp.md before widening it"
    );
}

#[test]
fn the_policy_grants_no_inline_or_eval_shortcut() {
    let csp = csp_string(&tauri_conf());
    for (name, values) in directives(&csp) {
        for value in values {
            let lowered = value.to_ascii_lowercase();
            assert!(
                !lowered.starts_with("'unsafe-"),
                "`{name}` carries `{value}`; inlining is exactly what R9 closes and this shell \
                 has no inline script or style that would need it"
            );
            assert!(
                !lowered.starts_with("'strict-dynamic'"),
                "`{name}` carries `'strict-dynamic'`; it would hand script loading back to \
                 whatever runs first"
            );
            assert_ne!(
                lowered, "*",
                "`{name}` is a wildcard; every source in this shell is reviewable"
            );
        }
    }
}

fn index_html() -> String {
    std::fs::read_to_string(gui_dir().join("frontend").join("index.html"))
        .expect("frontend/index.html must stay readable")
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

/// Tags of the (lowercased) document, comments excluded. Enough for a static
/// shell whose markup is checked in; not an HTML parser.
fn tags(lower: &str) -> Vec<&str> {
    lower
        .split('<')
        .skip(1)
        .filter_map(|chunk| chunk.split('>').next())
        .filter(|tag| !tag.starts_with('!') && !tag.starts_with('/'))
        .collect()
}

#[test]
fn the_shell_asset_graph_loads_without_inline_code() {
    let html = index_html();
    let lower = html.to_ascii_lowercase();
    assert!(
        !lower.contains("<style"),
        "`style-src 'self'` blocks <style> blocks; the shell must stay on styles.css"
    );

    let mut referenced: Vec<String> = Vec::new();
    for tag in tags(&lower) {
        for token in tag.split_whitespace() {
            assert!(
                !token.starts_with("style="),
                "`style-src 'self'` blocks a literal `style` attribute: <{tag}>"
            );
            let name = token.split('=').next().unwrap_or("");
            assert!(
                !(name.len() > 2 && name.starts_with("on") && token.contains('=')),
                "`script-src 'self'` blocks inline event handlers: <{tag}>"
            );
        }
        if tag.starts_with("script") {
            let src = attribute(tag, "src").unwrap_or_else(|| {
                panic!(
                    "every <script> needs a `src`; under `script-src 'self'` an inline body \
                     would be dead code: <{tag}>"
                )
            });
            referenced.push(src);
        }
        if tag.starts_with("link") || tag.starts_with("img") {
            if let Some(url) = attribute(tag, "href").or_else(|| attribute(tag, "src")) {
                referenced.push(url);
            }
        }
    }

    assert!(
        referenced.iter().any(|url| url == "app.js"),
        "the shell's only module script disappeared: {referenced:?}"
    );
    assert!(
        referenced.iter().any(|url| url == "styles.css"),
        "the shell's only stylesheet disappeared: {referenced:?}"
    );
    for url in &referenced {
        if url.starts_with("data:") {
            continue;
        }
        assert!(
            !url.contains("://"),
            "`default-src 'self'` allows no external origin, but index.html asks for `{url}`"
        );
        let path = gui_dir().join("frontend").join(url);
        assert!(
            path.is_file(),
            "index.html references `{url}`, which is not in frontend/: {}",
            path.display()
        );
    }
}

/// The module graph is local by construction: `script-src 'self'` means a bare
/// or remote specifier could never load, so pin the whole graph now instead of
/// discovering it as a blank window.
#[test]
fn every_frontend_module_is_a_local_file() {
    let root = gui_dir().join("frontend");
    let mut stack = vec![root.join("app.js")];
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    while let Some(path) = stack.pop() {
        if !seen.insert(path.clone()) {
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read module {}: {error}", path.display()));
        for (index, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            let specifier = if let Some(rest) = trimmed.strip_prefix("import '") {
                rest.split('\'').next()
            } else if (trimmed.starts_with("import")
                || trimmed.starts_with("export")
                || trimmed.starts_with('}'))
                && line.contains("from '")
            {
                let start = line.find("from '").expect("checked above") + "from '".len();
                line[start..].split('\'').next()
            } else {
                None
            };
            let Some(specifier) = specifier else {
                continue;
            };
            assert!(
                specifier.starts_with('.'),
                "{}:{} imports `{specifier}`; only relative modules can load under \
                 `script-src 'self'`",
                path.display(),
                index + 1
            );
            let next = path
                .parent()
                .expect("modules live in a directory")
                .join(specifier);
            assert!(
                next.is_file(),
                "{}:{} imports `{specifier}`, which does not exist: {}",
                path.display(),
                index + 1,
                next.display()
            );
            stack.push(next);
        }
    }
    assert!(
        seen.len() >= 6,
        "the walk should reach the shell and its views, found {} files",
        seen.len()
    );
}
