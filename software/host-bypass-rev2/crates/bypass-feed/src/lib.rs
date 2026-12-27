//! `bypass-feed` — the bypass GUI's PC-side feed-forward **shape**, as one Tauri-free workspace
//! member (round 4, seat P4-A; ruling 11 of `impl-split-bypass-gui-auto-ff-2026-10-17.md` §8).
//!
//! Three modules, three owned things, and one boundary that this crate never crosses:
//!
//! * [`constants`] — every numeric the shape needs (τ, the two branch gains, the branch cap, the
//!   denominator default, the nominal tick). One host, no second hand-copied number: a test reads
//!   the rev2-local, verbatim snapshot `tests/fixtures/host_frozen_lib.rs` from disk and compares
//!   them one by one, the same way the node suites read the Rust key tables and the sidecar
//!   self-tests read `words.rs`.
//! * [`compute`] — the four steps in mainline's order: first-order low-pass, normalize against the
//!   operator's denominator, per-branch gain, branch cap. Missing input is missing (`None` ⇒
//!   rendered `null` downstream), never a folded 0.0 (ruling 5); an illegal denominator unsets the
//!   whole `normalized`/`ff_fan`/`ff_pump` trio together (ruling 6), it does not pick 700 W up off
//!   the floor.
//! * [`persist`] — the denominator's `std::fs` persistence in mainline `surface/config.rs`'s load
//!   shape: a missing, unreadable or implausible file falls back to the frozen defaults *as a
//!   whole* and says so, never to a partially applied set; save failures come back as failures.
//!
//! The boundary: this crate emits zero bytes. It does not know the control frame exists. Merging
//! `ff_fan`/`ff_pump` into bytes 2/3/4 behind an explicit Apply is seat P4-B's synthesis (ruling 8:
//! the components do not enter `CommandDto` at all), and the bypass firmware keeps the zero
//! declaration at the head of its `main.c` — no PI, no slew, no curve, no lookup on the board.

pub mod compute;
pub mod constants;
pub mod persist;
