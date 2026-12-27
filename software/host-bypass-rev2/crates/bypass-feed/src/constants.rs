//! The single host of every number the feed-forward shape uses.
//!
//! The **shape** of the computation comes from mainline
//! `Software.host/host-control/src/lib.rs` (`update_feed_forward` → `normalize_power` →
//! `feed_forward_channel` → `clamp_output`); the **values** are hosted here — this bypass tree has
//! no `host-frozen` of its own, and ruling ③ of the wave placed the feed-forward on the PC side,
//! so *some* crate has to own them. To keep "host them here" from quietly becoming "hand-copy
//! mainline's numbers a second time", the test
//! [`hosted_constants_equal_the_mainline_frozen_values_read_from_disk`] reads the vendored,
//! verbatim snapshot `tests/fixtures/host_frozen_lib.rs` (provenance in
//! `tests/fixtures/README.md`) and compares, one by one. If mainline re-freezes a value and this
//! host was not moved with it, the test goes red once the snapshot is refreshed — which is the
//! whole point of reading from disk instead of trusting a comment. The snapshot is rev2-local:
//! `cargo test` must not depend on any sibling checkout.
//!
//! [`NOMINAL_DT_S`] is the one value here that is deliberately **not** mainline's: mainline ticks at
//! `host_frozen::CONTROL_PERIOD_MS` = 100 ms, rev2's GUI ticks at
//! `bypass-gui/src/tick.rs::TICK_PERIOD_MS` = 50 ms. The 50↔100 difference lands in exactly one
//! step — the α of the low-pass, computed live by [`crate::compute::exp_alpha`] from τ and the elapsed
//! time the caller hands in — and nowhere else; τ itself keeps its seconds meaning unchanged, so nothing
//! here is numerically comparable to a mainline per-tick α unless the period matches too. The
//! companion test [`nominal_dt_is_the_bypass_tick_period_read_from_disk`] pins the 50 against that
//! real source file read from disk, so a future beat change cannot leave a stale 0.05 behind.
//!
//! What that elapsed time *is* is not this crate's business, and it is no longer a constant:
//! `bypass-gui/src/link.rs::FeedClock` measures the gap between two ladder steps on the shipping
//! engine and states a beat on the mock, then hands the number to
//! [`crate::compute::FilterState::step`] as data. A step told a nominal 50 ms while the real interval
//! was 8.3 ms (the GUI's own tick task plus `quality_run.rs::POLL_MS` ticking the same engine on top
//! of it) buys ≈6× its share of the clock, and the τ=2.0 s the operator was told collapses to ≈0.33 s
//! — which is the failure this crate can only help prevent by keeping `dt_s` a parameter and owning no
//! clock of its own.

/// First-order low-pass time constant of the power feed-forward [s]. Host mainline's
/// `host_frozen::FEED_FORWARD_TAU_S`; verified against it from disk, not from memory.
pub const FEED_FORWARD_TAU_S: f64 = 2.0;

/// Fan branch share: the normalized workload is multiplied by this to form `ff_fan` (a duty
/// fraction, not a percent). Host mainline's `host_frozen::FAN_FEED_FORWARD_SHARE` — the concrete
/// value behind the `FAN_FF_GAIN` alias `host-control` imports.
pub const FAN_FF_GAIN: f64 = 0.40;

/// Pump branch share, same domain as [`FAN_FF_GAIN`]. Host mainline's
/// `host_frozen::PUMP_FEED_FORWARD_SHARE` (`PUMP_FF_GAIN` alias). One component serves both pump
/// bytes — pump A and pump B do **not** get separate gains (ruling ⑦); this crate cannot express a
/// per-pump split even if asked for one.
pub const PUMP_FF_GAIN: f64 = 0.15;

/// Hard cap of one feed-forward branch (duty fraction). A branch at its gain ceiling must never be
/// able to fill its channel by itself. Host mainline's `host_frozen::FEED_FORWARD_BRANCH_MAX`.
pub const FEED_FORWARD_BRANCH_MAX: f64 = 0.50;

/// The frozen default of the operator's denominator `max_power_w` [W] (mainline's reading: CPU 250
/// + GPU 450, "以实测为准"). **This is the persisted-configuration default, nothing else** — an
/// *invalid* denominator does not fall back to this value at compute time; it unsets the derived
/// trio entirely (ruling ⑥; see [`crate::compute::normalize`]). Host mainline's
/// `host_frozen::FEED_FORWARD_MAX_POWER_W`.
pub const DEFAULT_MAX_POWER_W: f64 = 700.0;

/// Nominal tick period [s] — and the name is now the *only* thing left of the old idea, so read this
/// carefully: it is **not** the `dt_s` the shipping engine steps the ladder with.
/// [`crate::compute::FilterState::step`] takes elapsed time as data, and
/// `bypass-gui/src/link.rs::FeedClock::Measured` hands it the gap its monotonic clock observed; the
/// shipping engine therefore never reads this constant (`serial_link.rs`'s
/// `the_shipping_engine_hands_the_ladder_a_measured_dt_and_clears_the_stamp_at_a_boundary` counts zero
/// occurrences of its name in that engine's production half).
///
/// Its **one** remaining production use is `mock.rs::MockEngine::new`, which states this beat to its
/// ladder: the mock is a simulator whose other clocks (`wire_ms`, `board_ms`) are virtual too, its
/// browser-side twin `bypass-gui/frontend-tauri/lib/mock.js` hands its ladder the same stated value,
/// and the GUI does in fact call that engine every `TICK_PERIOD_MS`, so a stated 50 ms is the real
/// interval there rather than an assumption about it. Its second use is the test bench: every Rust
/// case that settles the τ=2.0 s filter hands this number as its explicit `dt_s` instead of depending
/// on wall-clock time.
///
/// Mainline's counterpart is `host_frozen::CONTROL_PERIOD_MS` = 100 ms, which mainline itself feeds to
/// its own step; the 50↔100 difference lands in exactly one place — the α inside
/// [`crate::compute::low_pass_step`] — and the test
/// [`nominal_dt_is_the_bypass_tick_period_read_from_disk`] pins the 50 against rev2's
/// `crates/bypass-gui/src/tick.rs::TICK_PERIOD_MS` read from disk, so a future beat change cannot
/// leave a stale 0.05 behind as the mock's beat.
pub const NOMINAL_DT_S: f64 = 0.05;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// Manifest dir of this crate → a path relative to it (a fixture here, or a sibling crate's
    /// source). Anchored on `CARGO_MANIFEST_DIR`, so the reads resolve identically no matter which
    /// directory `cargo test` was started from.
    fn repo_file(rel: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
    }

    /// Read a rev2-local fixture or fail the test loudly. A missing *or* unreadable cross-check
    /// corpus is a red, never a silently skipped guard.
    fn read_repo_file(rel: &str) -> String {
        let path = repo_file(rel);
        std::fs::read_to_string(&path).unwrap_or_else(|error| {
            panic!(
                "constant cross-check corpus {} is unreadable ({error}); the guard cannot be \
                 satisfied by skipping",
                path.display()
            )
        })
    }

    /// Pull the first `pub const NAME: f64 = <literal>;` out of a Rust source text. Anything that
    /// is not exactly one numeric literal RHS (an alias line, a re-formatted line, no line at all)
    /// panics — the parser is allowed to be this strict because it has exactly one input file.
    fn f64_const(text: &str, name: &str) -> f64 {
        let prefix = format!("pub const {name}: f64 = ");
        let hits: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with(prefix.as_str()))
            .collect();
        let [only] = hits.as_slice() else {
            panic!("expected exactly one `{prefix}<literal>;` line for {name}, found {}", hits.len());
        };
        let rhs = only[prefix.len()..].trim_end_matches(';').trim();
        rhs.parse::<f64>()
            .unwrap_or_else(|error| panic!("{name}: RHS {rhs:?} is not a numeric literal ({error})"))
    }

    fn u64_const(text: &str, name: &str) -> u64 {
        let prefix = format!("pub const {name}: u64 = ");
        let hits: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with(prefix.as_str()))
            .collect();
        let [only] = hits.as_slice() else {
            panic!("expected exactly one `{prefix}<literal>;` line for {name}, found {}", hits.len());
        };
        let rhs = only[prefix.len()..].trim_end_matches(';').trim();
        rhs.parse::<u64>()
            .unwrap_or_else(|error| panic!("{name}: RHS {rhs:?} is not an integer literal ({error})"))
    }

    /// The read-from-snapshot comparison. Five values, each compared against the mainline frozen
    /// constant *parsed out of the vendored `tests/fixtures/host_frozen_lib.rs` — a verbatim copy
    /// of `host-frozen/src/lib.rs`*. Move any number in this module (or the snapshot away) and this
    /// goes red; that red is the guard working.
    #[test]
    fn hosted_constants_equal_the_mainline_frozen_values_read_from_disk() {
        let frozen = read_repo_file("tests/fixtures/host_frozen_lib.rs");
        let checks: [(&str, f64, f64); 5] = [
            ("FEED_FORWARD_TAU_S", FEED_FORWARD_TAU_S, f64_const(&frozen, "FEED_FORWARD_TAU_S")),
            ("FAN_FEED_FORWARD_SHARE", FAN_FF_GAIN, f64_const(&frozen, "FAN_FEED_FORWARD_SHARE")),
            (
                "PUMP_FEED_FORWARD_SHARE",
                PUMP_FF_GAIN,
                f64_const(&frozen, "PUMP_FEED_FORWARD_SHARE"),
            ),
            (
                "FEED_FORWARD_BRANCH_MAX",
                FEED_FORWARD_BRANCH_MAX,
                f64_const(&frozen, "FEED_FORWARD_BRANCH_MAX"),
            ),
            (
                "FEED_FORWARD_MAX_POWER_W",
                DEFAULT_MAX_POWER_W,
                f64_const(&frozen, "FEED_FORWARD_MAX_POWER_W"),
            ),
        ];
        let mut mismatches: Vec<String> = Vec::new();
        for (mainline_name, hosted, read) in checks {
            if (hosted - read).abs() > f64::EPSILON {
                mismatches.push(format!(
                    "hosted {hosted} != host-frozen {mainline_name} = {read} (read from disk)"
                ));
            }
        }
        assert!(
            mismatches.is_empty(),
            "the bypass-feed constant host diverged from mainline's frozen table: {mismatches:?}"
        );
    }

    /// `NOMINAL_DT_S` must be exactly the bypass GUI's own tick, not mainline's, and the tick is
    /// re-read from rev2's own `crates/bypass-gui/src/tick.rs` rather than remembered. This is where
    /// the 50 ms vs 100 ms difference is pinned; it is not a mismatch against host-frozen's 100 on
    /// purpose. What the value is *used for* narrowed when the ladder started taking measured
    /// elapsed time: it is now the beat `mock.rs` states (see the constant's doc), and this test is
    /// what keeps a stated beat from drifting away from the beat the GUI actually runs.
    #[test]
    fn nominal_dt_is_the_bypass_tick_period_read_from_disk() {
        let tick_source = read_repo_file("../bypass-gui/src/tick.rs");
        let tick_ms = u64_const(&tick_source, "TICK_PERIOD_MS");
        let nominal_ms = NOMINAL_DT_S * 1000.0;
        assert!(
            (nominal_ms - tick_ms as f64).abs() < f64::EPSILON,
            "NOMINAL_DT_S = {NOMINAL_DT_S} s is not the bypass tick: \
             crates/bypass-gui/src/tick.rs::TICK_PERIOD_MS reads {tick_ms} ms from disk"
        );
        let frozen = read_repo_file("tests/fixtures/host_frozen_lib.rs");
        let mainline_ms = u64_const(&frozen, "CONTROL_PERIOD_MS");
        assert!(
            tick_ms != mainline_ms,
            "documented premise broken: bypass tick and mainline control period are both \
             {tick_ms} ms, so the 50-vs-100 warning prose in the delivery docs would be stale"
        );
    }

    /// The alias forms `host-control` actually imports (`FAN_FF_GAIN = FAN_FEED_FORWARD_SHARE`, …)
    /// exist in the frozen file; asserting they are alias *lines* keeps the parser honest about
    /// which name was compared (the literal one), so a future refactor that inlines the aliases
    /// cannot quietly retarget this cross-check at a non-number.
    #[test]
    fn cross_check_targets_the_concrete_lines_not_the_alias_lines() {
        let frozen = read_repo_file("tests/fixtures/host_frozen_lib.rs");
        for alias in ["FAN_FF_GAIN", "PUMP_FF_GAIN", "MAX_POWER_W"] {
            let line = frozen
                .lines()
                .map(str::trim)
                .find(|l| l.starts_with(format!("pub const {alias}: f64 = ").as_str()))
                .unwrap_or_else(|| panic!("alias line for {alias} vanished from host-frozen"));
            let rhs = line.trim_start_matches(format!("pub const {alias}: f64 = ").as_str()).trim_end_matches(';').trim();
            assert!(
                rhs.parse::<f64>().is_err(),
                "{alias} became a literal ({rhs}); the wave's assumption that the concrete \
                 *_SHARE/*_MAX/_TAU lines are the single source is now false — move the \
                 cross-check deliberately, not by accident"
            );
        }
    }
}
