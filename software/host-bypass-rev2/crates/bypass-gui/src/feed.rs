//! The feed-forward ladder and the clock it is stepped on (M3-S1).
//!
//! This module is the GUI-side shape only. Every number comes out of `bypass-feed`
//! (`FilterState::step` → low-pass, normalize, gain, cap); this file owns no τ, no gain and
//! no denominator default of its own. It turns one tick's `Option<f32>` power input plus the
//! operator's `Option<f32>` denominator into the three shapes the rest of the crate consumes:
//! the five computed slots, the seven-key [`FeedforwardDto`], and the optional
//! [`FeedMix`] that synthesis may fold into a frame.
//!
//! Two disciplines are inherited verbatim from the frozen rulings, and P0-A adds one exact
//! decay rule on top of them:
//!
//! * **absence stays absence.** `None` never becomes `0.0`; a genuine `Some(0.0)` is a
//!   measurement. On an absent tick (`SourceState::feed_input_w` refused: transport, any other
//!   non-`live` word, an aged `live` read, or a `live` round with no number) the ladder applies
//!   one τ = 2.0 s low-pass step **toward 0 W** to its filter state and publishes nothing: the
//!   seven-key object is the inert shape (`active=false`, six `null`s), so no current input, no
//!   held output and no retained wattage reaches a panel or a byte. The decay reuses the same
//!   `low_pass_step` law with a constant 0 W input, so each dead step is `previous + α·(0 −
//!   previous)` — non-increasing by construction (α ∈ [0, 1]) and asymptotic to 0; it can never
//!   rise first the way a held-then-released value could. A dead run is therefore monotone, and
//!   a later live sample resumes from the decayed state instead of a stale one.
//! * **no denominator fallback.** `None`, `0`, a negative or a non-finite denominator makes
//!   the ratio uncomputable and the trio unset — 700 W is a persisted *default*, never a
//!   compute-time substitute (ruling ⑥). The operator's stored denominator is not projected on
//!   an inert tick either (the documented inert object has six `null`s); it stays stored and
//!   reappears on the first tick that carries a fresh input.
//!
//! [`FeedClock`] is where elapsed time becomes data. The shipping engine measures it from
//! `Instant` (`Measured`); the debug fixture states its simulated beat (`Fixed`). The ladder
//! never reads a clock itself, so "τ = 2.0 s" is a promise about the time actually passed.
//!
//! The first step of a `Measured` clock is credited 0.0 s, an untrustworthy gap (a stamp from
//! the future, NaN/infinite fixed beat) is credited 0.0 s, and every step is clamped to
//! [`FEED_DT_MAX_S`]. A session boundary calls [`FeedClock::invalidate`] and costs exactly one
//! held step; the ladder and the operator's two parameters survive it.
//!
//! **D5 persistence (S3).** The operator's denominator is the one feed value ruling D5 persists;
//! the switch (`active`), like `armed`/`released`, never is. The production engine is seeded from
//! [`PersistedFeed::load`], which applies **only** a stored value that parsed and passed
//! `bypass-feed`'s sanity check (`used_default == false`); a missing, corrupt or insane file maps to
//! `None` — the frozen 700 default never becomes a compute-time denominator (ruling ⑥). FF-03 adds
//! one recovery step inside `bypass-feed`'s loader: a current file that fails the rule falls back
//! to the `.bak` of the previous commit, which is the same one-field shape, so a power loss costs
//! at most the newest value, never the setting and never 缺省. An accepted `set_feedforward` writes
//! through [`save_denominator`] **before** the in-memory pair moves, and a save failure is returned
//! verbatim, so a setting that did not reach the disk is not reported as accepted. Test-built
//! engines are memory-only: they must never touch the operator's file.
//!
//! TODO(D5): D5 says the denominator is persisted but does not say what an operator **clearing** it
//! (`max_power_w = null`) should leave on disk. The implemented shape removes `feed-params.json`
//! **and** its `.bak`, so the next boot renders `null` instead of resurrecting a denominator the
//! operator cleared, and never writes 700. Open question: if the owner wants an explicit "cleared"
//! record instead of absence, that needs a second persisted field and a migration; until then
//! removal is the only shape that cannot invent a denominator.

use std::path::{Path, PathBuf};
use std::time::Instant;

use bypass_feed::compute::{FilterState, TickOutputs};

use crate::command::FeedMix;
use crate::dto::FeedforwardDto;

/// The largest elapsed interval one ladder step is credited, in seconds.
///
/// Five 50 ms GUI beats. A whole suspended-laptop gap would make α ≈ 1 and the filter
/// *become* the newest sample, deleting the τ = 2.0 s promise; at the bound
/// α = 1 − e^(−0.25/2) ≈ 0.1175, still a step of the documented shape. There is no lower
/// bound: a real 8 ms gap is a real 8 ms of filter.
pub const FEED_DT_MAX_S: f64 = 0.25;

/// What a previous run stored, plus whether this engine owns the file at all (D5).
///
/// Direct engine constructors use memory-only storage. The production engine persists the
/// denominator beside the executable and leaves its on/off switch session-scoped.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PersistedFeed {
    pub(crate) storage: Option<FeedStorage>,
    /// The denominator a real file stated. A default/failed load maps to `None`, never 700.
    pub(crate) denominator: Option<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FeedStorage {
    Program(Option<PathBuf>),
    #[cfg(test)]
    Legacy(PathBuf),
}

impl FeedStorage {
    pub(crate) fn save(&self, value: Option<f32>) -> Result<(), String> {
        match self {
            Self::Program(dir) => crate::program_files::write_section(
                dir.as_deref(), "max_power_w", serde_json::json!(value),
            ),
            #[cfg(test)]
            Self::Legacy(dir) => save_denominator(Some(dir), value),
        }
    }
}

impl PersistedFeed {
    /// The legacy denominator is used only until a portable value or reset exists.
    pub(crate) fn load() -> Self {
        let dir = crate::program_files::config_dir();
        let denominator = match crate::program_files::read_section(dir.as_deref(), "max_power_w") {
            Ok(Some(value)) => value.as_f64().map(|value| value as f32).filter(|v| v.is_finite() && *v > 0.0),
            Ok(None) => {
                let legacy = denominator_of(&bypass_feed::persist::load_params());
                if let Some(value) = legacy {
                    let _ = crate::program_files::import_section(dir.as_deref(), "max_power_w", serde_json::json!(value));
                }
                legacy
            }
            Err(_) => None,
        };
        Self {
            storage: Some(FeedStorage::Program(dir)),
            denominator,
        }
    }
}

/// `used_default == true` is "缺省", and ruling ⑥ forbids substituting the 700 W default at
/// compute time — so a defaulted load is an **absence**, not a number.
fn denominator_of(loaded: &bypass_feed::persist::LoadedParams) -> Option<f32> {
    if loaded.used_default {
        None
    } else {
        let value = loaded.params.max_power_w as f32;
        (value.is_finite() && value > 0.0).then_some(value)
    }
}

/// The same rule over an explicit file, so the round-trip case can drive the real loader without
/// mutating process environment.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn load_denominator_at(path: &Path) -> Option<f32> {
    denominator_of(&bypass_feed::persist::load_params_from_path(path))
}

/// D5's write half: persist the stated denominator, or clear the stored one.
///
/// `Some(w)` saves `bypass-feed`'s one-field shape through the durable temp → backup → atomic
/// replace path; the error text is returned untouched (the loader's companion rule is "a failed
/// save is never a silent fallback"). `None` removes the current file **and** its `.bak` — see the
/// module TODO(D5) for the open question — because writing 700 would make a cleared denominator
/// reappear as a stated one on the next boot, and a surviving backup would be the same lie through
/// the FF-03 fallback.
#[cfg(test)]
pub(crate) fn save_denominator(
    config_dir: Option<&Path>,
    max_power_w: Option<f32>,
) -> Result<(), String> {
    match max_power_w {
        Some(value) => {
            let params = bypass_feed::persist::FeedParams {
                max_power_w: f64::from(value),
            };
            let result = match config_dir {
                Some(dir) => bypass_feed::persist::save_params_to_dir(dir, &params),
                // No directory resolved: this is the production arm that must report the
                // library's "no config directory" failure rather than invent a location.
                None => bypass_feed::persist::save_params(&params),
            };
            result.map_err(|error| error.to_string())
        }
        None => match config_dir {
            Some(dir) => bypass_feed::persist::clear_params_from_dir(dir)
                .map_err(|error| error.to_string()),
            None => Ok(()),
        },
    }
}

/// How an engine knows the length of one ladder step.
///
/// `Measured` reads the monotonic clock between two steps of this clock; `Fixed` states its
/// beat (the debug fixture's simulated tick, or a deterministic test). The first `Measured`
/// step has no observed interval and is credited 0.0 s — an interval nobody measured is not
/// evidence of movement.
#[derive(Debug, Clone)]
pub enum FeedClock {
    /// Elapsed time read from this process's monotonic clock between two ladder steps.
    Measured { last: Option<Instant> },
    /// Every step is handed this stated dt [s], clamped like a measured one.
    Fixed { dt_s: f64 },
}

impl FeedClock {
    /// A clock that has not yet observed a step — the shipping engine's default.
    #[must_use]
    pub const fn measured() -> Self {
        FeedClock::Measured { last: None }
    }

    /// A clock that states its beat: the fixture's simulated tick and every deterministic test.
    #[must_use]
    pub const fn fixed(dt_s: f64) -> Self {
        FeedClock::Fixed { dt_s }
    }

    /// The dt credited for the step happening at `now`, after moving the stamp to `now`.
    pub fn dt_at(&mut self, now: Instant) -> f64 {
        let raw = match self {
            FeedClock::Measured { last } => {
                let elapsed = match last {
                    // First step of a session: nothing was observed, so nothing is credited.
                    None => 0.0,
                    Some(previous) => now
                        .checked_duration_since(*previous)
                        .map(|gap| gap.as_secs_f64())
                        // A stamp from the future is a clock nobody may trust: credit 0 rather
                        // than a jump.
                        .unwrap_or(0.0),
                };
                *last = Some(now);
                elapsed
            }
            FeedClock::Fixed { dt_s } => *dt_s,
        };
        if raw.is_finite() {
            raw.clamp(0.0, FEED_DT_MAX_S)
        } else {
            0.0
        }
    }

    /// Forget the observed interval — the honest handling of a boundary after which the next
    /// tick's gap is not attributable to the ladder being alive. `Fixed` has nothing to forget.
    pub fn invalidate(&mut self) {
        if let FeedClock::Measured { last } = self {
            *last = None;
        }
    }

    /// Which shape this clock is. Test-only: an engine case can refuse to settle on a stated
    /// beat instead of the measured clock it claims to use.
    #[cfg(test)]
    #[must_use]
    pub const fn is_measured(&self) -> bool {
        matches!(self, FeedClock::Measured { .. })
    }
}

/// The feed ladder — **one** implementation of "step the four steps, then project what the
/// payload shows and what the wire may absorb". Both engines stand on this one type, which is
/// what makes "两具引擎同形" a fact about the code rather than a hope.
///
/// `step` is pure arithmetic over an `Option<f32>` somebody already read; the fetch runs on
/// `source_state`'s pump thread outside the engine lock. `mix` is the only path from the
/// ladder to a byte, and it refuses a component unless the operator's switch is on **and**
/// both branches exist (never partial application).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FeedLadder {
    filter: FilterState,
    outputs: TickOutputs,
}

impl FeedLadder {
    /// A ladder that has never seen a measurement: every derived slot is absent (rendered
    /// `null`) and no component can be merged into a byte.
    #[must_use]
    pub const fn fresh() -> Self {
        Self {
            filter: FilterState::fresh(),
            outputs: TickOutputs {
                input_power_w: None,
                filtered_power_w: None,
                normalized: None,
                ff_fan: None,
                ff_pump: None,
            },
        }
    }

    /// One tick of the four steps. `live_power_w` is the source plane's answer **already gated
    /// on `live` and on its own age** (`SourceState::feed_input_w`); `max_power_w` is the
    /// operator's denominator, `None` meaning "never set" and not "700"; `dt_s` is how much
    /// time this step covers [s], handed in by a [`FeedClock`].
    ///
    /// A present input is the unchanged `bypass-feed` step. An absent one is P0-A's decay rule:
    /// the filter walks toward 0 W with the same τ and the same elapsed time, and the tick's
    /// outputs report **no** input, no ratio and no branch — only the decaying filter state,
    /// which [`FeedLadder::dto`] then refuses to publish. A zero or untrustworthy `dt_s` holds
    /// the decay for that step (α = 0), exactly like the live step.
    pub fn step(&mut self, live_power_w: Option<f32>, max_power_w: Option<f32>, dt_s: f64) {
        // A non-finite "reading" is not a measurement (bypass-feed already refuses it); route it
        // down the same absence arm so a converged ladder decays instead of holding a stale high
        // value behind a NaN.
        match live_power_w.filter(|value| value.is_finite()) {
            Some(value) => {
                self.outputs = self.filter.step(
                    Some(value as f64),
                    max_power_w.map(|value| value as f64),
                    dt_s,
                );
            }
            None => {
                // P0-A: a dead input decays, it never holds. `low_pass_step` is the one filtered
                // law this crate already uses; feeding it a constant 0 W makes the step
                // `previous + α·(0 − previous)`, i.e. α ∈ [0, 1] of the way down, never up.
                if let Some(previous) = self.filter.filtered_power_w() {
                    self.filter.preload(bypass_feed::compute::low_pass_step(previous, 0.0, dt_s));
                }
                self.outputs = TickOutputs {
                    // No measurement this tick: the input slot is an absence, not the decayed
                    // filter value and certainly not 0 W.
                    input_power_w: None,
                    // The decaying state is a real number the tests can watch; `dto` below is
                    // what decides it is not this tick's published output.
                    filtered_power_w: self.filter.filtered_power_w(),
                    // Ruling ⑭: no input this tick means no ratio and no branch, together.
                    normalized: None,
                    ff_fan: None,
                    ff_pump: None,
                };
            }
        }
    }

    /// `feedforward`'s five computed slots, from the newest tick: total, filtered, normalized,
    /// pump, fan — in that order. `max_power_w` and `active` are the engine's own operator
    /// slots and are passed through at the projection site, because this type holds neither.
    #[must_use]
    pub fn slots(&self) -> (Option<f32>, Option<f32>, Option<f32>, Option<f32>, Option<f32>) {
        let shrink = |value: Option<f64>| value.map(|v| v as f32);
        (
            shrink(self.outputs.input_power_w),
            shrink(self.outputs.filtered_power_w),
            shrink(self.outputs.normalized),
            shrink(self.outputs.ff_pump),
            shrink(self.outputs.ff_fan),
        )
    }

    /// The whole `feedforward` object, built here so neither engine can spell it differently.
    ///
    /// **P0-A: inert is the projection of an absent input.** When this tick had no gated input
    /// (`input_power_w` is `None` — transport, any non-`live` word, an aged read, a non-finite
    /// sample or a `live` round with no channel), this answers the documented inert object:
    /// `active=false` and **all six** `Option` keys `null`, including the operator's stored
    /// denominator. The stored pair is not cleared — the first fresh tick projects it again —
    /// but an inert tick may not show a number a byte could be computed from. This is the one
    /// place that decides it, so both engines and both death paths agree.
    #[must_use]
    pub fn dto(&self, active: bool, max_power_w: Option<f32>) -> FeedforwardDto {
        if self.outputs.input_power_w.is_none() {
            return FeedforwardDto::default();
        }
        let (total_power_w, filtered_power_w, normalized, ff_pump, ff_fan) = self.slots();
        FeedforwardDto {
            active,
            total_power_w,
            filtered_power_w,
            normalized,
            ff_pump,
            ff_fan,
            max_power_w,
        }
    }

    /// What this tick may add to a duty byte — and `None` when it may not.
    ///
    /// `active` is the operator's switch and it is load-bearing here: off means the
    /// components are still computed and still shown, but **nothing reaches the wire**. Both
    /// branches must exist for a merge to be possible at all, which is `bypass-feed`'s
    /// "绝不部分应用" carried down to the byte. On an absent tick the branches are already
    /// `None` (P0-A), so an on switch offers nothing either — the previous component is never
    /// retained across a dead source.
    #[must_use]
    pub fn mix(&self, active: bool) -> Option<FeedMix> {
        if !active {
            return None;
        }
        let (pump, fan) = (self.outputs.ff_pump?, self.outputs.ff_fan?);
        Some(FeedMix {
            pump: pump as f32,
            fan: fan as f32,
        })
    }
}

#[cfg(test)]
mod feed_ladder_tests {
    use super::FeedLadder;
    use crate::command::{self, FeedMix};
    use crate::dto::{CommandDto, FeedforwardDto};
    use crate::source_state::SourceState;

    fn cmd(pump_a: u8, pump_b: u8, fan: u8, switches: u8) -> CommandDto {
        CommandDto {
            pump_a,
            pump_b,
            fan,
            switches,
            seq: 3,
            self_test: false,
        }
    }

    /// τ = 2 s at the GUI's 50 ms beat needs ~300 steps to settle to 1e-4 of a constant
    /// input; 600 is what every case below runs. The dt is handed in as data — the same 0.05 s
    /// `bypass-feed` pins against this crate's tick — so no expectation depends on how fast
    /// the machine ran.
    const SETTLED: usize = 600;
    const BEAT_S: f64 = bypass_feed::constants::NOMINAL_DT_S;

    fn converged(power_w: f32, max_power_w: Option<f32>) -> FeedLadder {
        let mut ladder = FeedLadder::fresh();
        for _ in 0..SETTLED {
            ladder.step(Some(power_w), max_power_w, BEAT_S);
        }
        ladder
    }

    /// Full scale, converged: `normalized` ≈ 1, so the pump branch sits at `PUMP_FF_GAIN`
    /// (0.15) and the fan branch at `FAN_FF_GAIN` (0.40) — 15 duty points on each pump byte
    /// (one shared component) and 40 on the fan. The clamp is the wire's own.
    #[test]
    fn a_converged_full_scale_input_adds_fifteen_points_to_each_pump_and_forty_to_the_fan() {
        let ladder = converged(700.0, Some(700.0));
        let (total, _filtered, _normalized, _pump, _fan) = ladder.slots();
        assert_eq!(
            total,
            Some(700.0),
            "this tick's input is reported as read, not as the filter state"
        );
        let mix = ladder
            .mix(true)
            .expect("a converged live input offers a component");
        assert!(
            (mix.pump - 0.15).abs() < 1e-3 && (mix.fan - 0.40).abs() < 1e-3,
            "the branches are not the two gains: {mix:?}"
        );
        let sent = command::synthesize(&cmd(50, 0, 50, 0x03), Some(mix));
        assert_eq!(
            (sent.pump_a, sent.pump_b, sent.fan, sent.switches),
            (65, 15, 90, 0x03)
        );
        // The clamp is the wire's own, and it bites: 90 + 15 never becomes 105 here.
        let clamped = command::synthesize(&cmd(90, 100, 95, 0x00), Some(mix));
        assert_eq!((clamped.pump_a, clamped.pump_b, clamped.fan), (100, 100, 100));
    }

    /// No measurement this tick ⇒ the three derived slots unset **together**, the component is
    /// refused, and — P0-A — the seven-key object is the inert shape: the decaying filter state
    /// is not published as this tick's output. The state itself moves *down* (one τ step toward
    /// 0 W), which is what keeps a later live sample from resuming at a stale high value. This
    /// is the shape ruling ⑭ takes when `source` stops being `live`, because `feed_input_w`
    /// answers `None` for every other word.
    #[test]
    fn an_absent_input_unsets_the_three_derived_slots_together_and_refuses_the_component() {
        let mut ladder = converged(700.0, Some(700.0));
        let before = ladder.slots().1.expect("a converged live input has a state");
        ladder.step(None, Some(700.0), BEAT_S);
        let (total, filtered, normalized, pump, fan) = ladder.slots();
        assert_eq!(total, None, "an absent tick does not report a reading");
        let expected =
            f64::from(before) + (0.0 - f64::from(before)) * (1.0 - (-BEAT_S / 2.0).exp());
        assert!(
            (f64::from(filtered.unwrap()) - expected).abs() < 1e-2,
            "the low-pass must take one decay step, not hold and not jump to 0: {filtered:?} vs {expected}"
        );
        assert!(filtered.unwrap() < before, "a dead input raised the low-pass");
        assert_eq!((normalized, pump, fan), (None, None, None), "partial application");
        assert_eq!(ladder.mix(true), None, "a refused tick may not add anything to a byte");
        assert_eq!(ladder.mix(false), None);
        assert_eq!(
            ladder.dto(true, Some(700.0)),
            FeedforwardDto::default(),
            "an absent tick must project the inert object (active=false, six nulls), not a held reading"
        );
    }

    /// **P0-A decay rule.** After the last real sample, every dead tick applies the same τ = 2 s
    /// low-pass step with a constant 0 W input. The published `filtered_power_w` of those ticks
    /// is `null` (`dto` is inert), but the internal state is a number a test can watch: it must
    /// never increase — in particular it must not rise when the last live point leaves any
    /// window — and it must converge to 0 W. The old hold behaviour reddens every half of this:
    /// the sequence stayed at 700 W forever.
    #[test]
    fn a_dead_input_decays_monotonically_to_zero_and_never_rises() {
        let mut ladder = converged(700.0, Some(700.0));
        let mut previous = ladder.slots().1.expect("converged state");
        let mut samples = Vec::new();
        for tick in 0..600 {
            ladder.step(None, Some(700.0), BEAT_S);
            let (total, filtered, normalized, pump, fan) = ladder.slots();
            assert_eq!(total, None, "dead tick {tick} published a current input");
            assert_eq!(
                (normalized, pump, fan),
                (None, None, None),
                "dead tick {tick} published a component"
            );
            let now = filtered.expect("the decaying state remains a number");
            assert!(
                now <= previous,
                "dead tick {tick} rose: {now} > {previous} (non-monotone decay)"
            );
            previous = now;
            samples.push(now);
        }
        // 600 × 50 ms = 30 s = 15 τ: 700·e⁻¹⁵ ≈ 2.1e-4 W. Anything that merely held would still
        // be at 700 W here.
        assert!(
            previous < 1e-3,
            "after 15 τ the decayed state is {previous} W, not ~0"
        );
        assert!(
            samples.windows(2).all(|pair| pair[1] <= pair[0]),
            "the decay sequence increased somewhere"
        );
        assert_eq!(ladder.mix(true), None, "a decayed dead ladder offered a component");
        assert_eq!(ladder.dto(true, Some(700.0)), FeedforwardDto::default());
    }

    /// A live input after a long dead run resumes from the decayed state: the first step moves by
    /// one α toward the new reading instead of starting from the stale pre-death value. This is
    /// the arithmetic the old "hold" shape could not produce.
    #[test]
    fn a_recovered_input_starts_from_the_decayed_state_not_the_stale_one() {
        let mut ladder = converged(700.0, Some(700.0));
        for _ in 0..200 {
            ladder.step(None, Some(700.0), BEAT_S);
        }
        let decayed = ladder.slots().1.expect("decayed state");
        assert!(decayed < 10.0, "ten τ did not decay the state: {decayed}");
        ladder.step(Some(700.0), Some(700.0), BEAT_S);
        let resumed = f64::from(ladder.slots().1.expect("live state"));
        let expected = f64::from(decayed) + (700.0 - f64::from(decayed)) * (1.0 - (-BEAT_S / 2.0).exp());
        assert!(
            (resumed - expected).abs() < 1e-4,
            "the recovered step is not one α from the decayed state: {resumed} vs {expected}"
        );
        assert!(resumed > f64::from(decayed), "a real live reading must be able to move up");
    }

    /// An unset or illegal denominator unsets the same trio, and **never** picks 700 W up off
    /// the floor (ruling ⑥). The `max_power_w` slot keeps whatever the operator stated — the
    /// payload reports what was said, `bypass-feed` decides what it means.
    #[test]
    fn an_unset_or_illegal_denominator_unsets_the_trio_and_never_becomes_the_frozen_default() {
        for max in [None, Some(0.0), Some(-700.0)] {
            let ladder = converged(700.0, max);
            let (total, _filtered, normalized, pump, fan) = ladder.slots();
            assert_eq!(total, Some(700.0), "the input was read; only the ratio is uncomputable");
            assert_eq!(
                (normalized, pump, fan),
                (None, None, None),
                "denominator {max:?} was answered with a number"
            );
            assert_eq!(ladder.mix(true), None, "denominator {max:?} produced a component");
            assert_eq!(ladder.dto(true, max).max_power_w, max);
        }
    }

    /// A cold ladder — nobody armed the switch, nobody read a value — is six `null`s and no
    /// component. `dto(false, None)` is exactly the contract's inert object.
    #[test]
    fn a_cold_ladder_offers_no_component_and_no_number() {
        let ladder = FeedLadder::fresh();
        assert_eq!(
            ladder.slots(),
            (None, None, None, None, None),
            "never measured is not zero measured"
        );
        assert_eq!(ladder.mix(true), None);
        assert_eq!(ladder.mix(false), None);
        let dto = ladder.dto(false, None);
        assert!(!dto.active);
        assert_eq!(
            (
                dto.total_power_w,
                dto.filtered_power_w,
                dto.normalized,
                dto.ff_pump,
                dto.ff_fan,
                dto.max_power_w
            ),
            (None, None, None, None, None, None)
        );
    }

    /// The operator's switch is a WIRE gate, not a calculator: off means the frame goes out
    /// verbatim while the five slots keep reporting what the switch would have added.
    #[test]
    fn the_switch_offs_the_wire_but_not_the_reading() {
        let ladder = converged(700.0, Some(700.0));
        assert!(ladder.mix(false).is_none(), "an off switch still moved a byte");
        let dto = ladder.dto(false, Some(700.0));
        assert!(!dto.active);
        assert!(
            dto.ff_pump.is_some() && dto.ff_fan.is_some(),
            "the reading disappeared with the switch"
        );
        assert_eq!(
            command::synthesize(&cmd(50, 50, 50, 0x00), ladder.mix(false)),
            cmd(50, 50, 50, 0x00)
        );
        assert_ne!(
            command::synthesize(&cmd(50, 50, 50, 0x00), ladder.mix(true)),
            cmd(50, 50, 50, 0x00)
        );
    }

    /// `0 W` is a reading and a non-finite input is not. A machine idling at zero power gets a
    /// computed **zero** component (which merges to nothing, visibly); `NaN`/`inf` gets the
    /// refusal arm and does not even create a filter state.
    #[test]
    fn zero_watts_is_a_measurement_and_a_non_finite_input_is_not() {
        let ladder = converged(0.0, Some(700.0));
        let mix = ladder.mix(true).expect("a zero reading still computes");
        assert_eq!(mix, FeedMix { pump: 0.0, fan: 0.0 });
        assert_eq!(
            command::synthesize(&cmd(40, 40, 40, 0x01), Some(mix)),
            cmd(40, 40, 40, 0x01),
            "a zero component must still leave the byte alone"
        );

        for bad in [f32::NAN, f32::INFINITY] {
            let mut ladder = FeedLadder::fresh();
            ladder.step(Some(bad), Some(700.0), BEAT_S);
            let (total, filtered, normalized, pump, fan) = ladder.slots();
            assert_eq!(
                (total, normalized, pump, fan),
                (None, None, None, None),
                "{bad} was treated as a reading"
            );
            assert_eq!(filtered, None, "a non-finite first input must not create a filter state");
            assert_eq!(ladder.mix(true), None);
        }
    }

    /// A non-`live` source is an absent input, not a zero-watt one. `SourceState::feed_input_w`
    /// is the one producer that draws that line (`never_tried` here); the ladder must project
    /// the **documented inert object** — `active=false` and all six `Option` keys `null` — and
    /// offer no component. The stored denominator is not cleared; it is only not projected while
    /// there is no input (P0-A).
    #[test]
    fn a_non_live_source_feeds_no_component_and_projects_no_number() {
        let source = SourceState::new();
        assert_eq!(source.feed_input_w(), None, "an untried source is not a reading");
        let mut ladder = FeedLadder::fresh();
        ladder.step(source.feed_input_w(), Some(700.0), BEAT_S);
        assert_eq!(ladder.slots(), (None, None, None, None, None));
        assert_eq!(ladder.mix(true), None);
        assert_eq!(
            ladder.dto(true, Some(700.0)),
            FeedforwardDto::default(),
            "an inert tick must not show the operator's denominator as a computed input"
        );
    }

    /// A zero-length step holds the filter (α = 0) while still reporting this tick's reading
    /// and recomputing the ratio from the held value — it must not invent movement.
    #[test]
    fn a_zero_dt_step_holds_the_filter_and_still_reports_the_reading() {
        let mut ladder = FeedLadder::fresh();
        ladder.step(Some(700.0), Some(700.0), BEAT_S);
        let before = ladder.slots();
        ladder.step(Some(700.0), Some(700.0), 0.0);
        let after = ladder.slots();
        assert_eq!(after.0, Some(700.0), "a zero-credit step still reports its input");
        assert_eq!(after.1, before.1, "α(0) must hold the filter, not move it");
        assert_eq!(after.2, before.2, "normalized is recomputed from the held value");
        assert!(ladder.mix(true).is_some());
    }

    /// The first sample is one α-sized step from the initial condition, never a teleport to
    /// the sample: at 50 ms and τ = 2 s the filter lands at `700·(1−e^(−0.025))`.
    #[test]
    fn a_first_sample_moves_by_one_alpha_step_not_by_the_whole_reading() {
        let mut ladder = FeedLadder::fresh();
        ladder.step(Some(700.0), Some(700.0), BEAT_S);
        let filtered = ladder.slots().1.expect("the first sample creates a filter state");
        let expected = 700.0 * (1.0 - (-BEAT_S / 2.0).exp());
        assert!(
            (f64::from(filtered) - expected).abs() < 1e-6,
            "first sample {filtered} != one α step {expected}"
        );
        assert!(filtered < 50.0, "a first sample must not become the filter state: {filtered}");
    }
}

#[cfg(test)]
mod feed_clock_tests {
    use super::{FeedClock, FeedLadder, FEED_DT_MAX_S};
    use std::time::{Duration, Instant};

    /// One ladder driven for `beats` steps whose stamps sit `per_beat` apart on a test-owned
    /// clock, under a constant live 700 W over the operator's 700 W denominator. Returns the
    /// reported `filtered_power_w`. The priming step is the documented first step of a
    /// `Measured` clock — credited 0.0 s — so what follows is `beats` intervals of exactly
    /// `per_beat`.
    fn walk(beats: usize, per_beat: Duration) -> Option<f32> {
        let mut clock = FeedClock::measured();
        let mut ladder = FeedLadder::fresh();
        let t0 = Instant::now();
        assert_eq!(
            clock.dt_at(t0),
            0.0,
            "the first step of a session must be credited no time at all"
        );
        ladder.step(Some(700.0), Some(700.0), 0.0);
        for beat in 1..=beats {
            let dt = clock.dt_at(t0 + per_beat * beat as u32);
            ladder.step(Some(700.0), Some(700.0), dt);
        }
        ladder.slots().1
    }

    /// **The τ = 2 s identity.** Two seconds of elapsed time buy the same step response —
    /// 700·(1−e⁻¹) = 442.484 W — whether it arrived as 20×100 ms, 40×50 ms, 100×20 ms or
    /// 400×5 ms. This is the case a nominal-dt ladder failed.
    #[test]
    fn two_seconds_of_elapsed_time_buy_the_same_filter_at_any_tick_cadence() {
        let expected = 700.0 * (1.0 - (-1.0f64).exp());
        for (label, beats, per_beat) in [
            ("20 beats of 100 ms", 20usize, Duration::from_millis(100)),
            ("40 beats of 50 ms", 40, Duration::from_millis(50)),
            ("100 beats of 20 ms", 100, Duration::from_millis(20)),
            ("400 beats of 5 ms", 400, Duration::from_millis(5)),
        ] {
            let filtered = walk(beats, per_beat).expect("a live input has a filter state");
            assert!(
                (filtered as f64 - expected).abs() < 1e-2,
                "{label}: the filter is not at the τ=2 s step response after 2.0 s of elapsed \
                 time ({filtered} != {expected})"
            );
        }
    }

    /// The clamp, as a number: after a 120 s stall one step is credited [`FEED_DT_MAX_S`] =
    /// 0.25 s, so from 0 W toward 700 W it moves 700·(1−e^(−0.125)) ≈ 82.25 W. Uncapped, the
    /// same step would make the filter *become* the sample (≈700 W).
    #[test]
    fn a_stalled_host_is_credited_the_bound_and_not_the_whole_gap() {
        let mut clock = FeedClock::measured();
        let mut ladder = FeedLadder::fresh();
        let t0 = Instant::now();
        assert_eq!(clock.dt_at(t0), 0.0, "priming step");
        ladder.step(Some(700.0), Some(700.0), 0.0);
        let dt = clock.dt_at(t0 + Duration::from_secs(120));
        assert!(
            (dt - FEED_DT_MAX_S).abs() < 1e-12,
            "a 120 s gap was credited {dt} s; the bound exists so this cannot happen"
        );
        ladder.step(Some(700.0), Some(700.0), dt);
        let filtered = ladder.slots().1.expect("a live input has a filter state");
        let expected = 700.0 * (1.0 - (-FEED_DT_MAX_S / 2.0).exp());
        assert!(
            (filtered as f64 - expected).abs() < 0.5,
            "the clamped step is not the α(0.25) movement the bound documents: {filtered} vs {expected}"
        );
        assert!(
            filtered < 200.0,
            "the filter jumped toward the sample instead of walking to it: {filtered}"
        );
    }

    /// A stamp from the future and a clock that says something non-numeric are both credited
    /// **0**, never a jump.
    #[test]
    fn an_untrustworthy_gap_is_credited_as_no_time() {
        let mut clock = FeedClock::measured();
        let t0 = Instant::now();
        clock.dt_at(t0 + Duration::from_secs(10));
        assert_eq!(
            clock.dt_at(t0),
            0.0,
            "a stamp in the future was credited real movement"
        );
        let mut nan = FeedClock::fixed(f64::NAN);
        assert_eq!(nan.dt_at(t0), 0.0, "a NaN beat must hold, not jump");
        let mut huge = FeedClock::fixed(f64::INFINITY);
        assert_eq!(huge.dt_at(t0), 0.0, "an infinite beat is not evidence of elapsed time");
    }

    /// Forgetting the stamp at a session boundary costs exactly one held step and nothing more:
    /// the step right after `invalidate` is credited 0.0 s (α = 0, the filter holds, no history
    /// invented), and the step after that is credited its real gap again.
    #[test]
    fn invalidating_the_clock_costs_one_held_step_and_no_more() {
        let mut clock = FeedClock::measured();
        let t0 = Instant::now();
        assert_eq!(clock.dt_at(t0), 0.0, "first step of the session");
        assert!((clock.dt_at(t0 + Duration::from_millis(50)) - 0.05).abs() < 1e-12);
        clock.invalidate();
        assert_eq!(
            clock.dt_at(t0 + Duration::from_millis(55)),
            0.0,
            "the step after a boundary must be credited no time"
        );
        let mut ladder = FeedLadder::fresh();
        ladder.step(Some(700.0), Some(700.0), 0.0);
        let (total, filtered, _normalized, _pump, _fan) = ladder.slots();
        assert_eq!(total, Some(700.0), "the reading itself is still this tick's reading");
        assert_eq!(
            filtered,
            Some(0.0),
            "a 0-credit step holds the filter at its initial condition — it does not create history"
        );
        assert!(
            (clock.dt_at(t0 + Duration::from_millis(105)) - 0.05).abs() < 1e-12,
            "the step after the held one measures normally again"
        );
    }

    /// The stated-beat shape: the same dt every step, regardless of the instant handed in, and
    /// a session boundary cannot starve it — `invalidate` has no stamp to forget. A stated beat
    /// is clamped like a measured one.
    #[test]
    fn a_stated_beat_is_the_same_beat_every_step_and_survives_a_boundary() {
        let mut clock = FeedClock::fixed(0.05);
        let t0 = Instant::now();
        assert_eq!(clock.dt_at(t0), 0.05);
        clock.invalidate();
        assert_eq!(
            clock.dt_at(t0 + Duration::from_millis(900)),
            0.05,
            "a stated beat is not a measurement, so a boundary must not change it"
        );
        assert_eq!(
            clock.dt_at(t0 + Duration::from_secs(36_000)),
            0.05,
            "the instant a stated beat is asked about must not move it"
        );
        assert_eq!(
            FeedClock::fixed(9.0).dt_at(t0),
            FEED_DT_MAX_S,
            "a stated beat above the bound must be clamped like a measured gap"
        );
    }
}

#[cfg(test)]
mod feed_persistence_tests {
    use super::{load_denominator_at, save_denominator};
    use std::fs;
    use std::path::{Path, PathBuf};

    /// Scratch lives under the workspace `target/` (git-ignored, away from every banned temp
    /// location), one subdirectory per test so parallel runs cannot collide. Same rule as
    /// `bypass-feed::persist`'s own cases.
    fn scratch_dir(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/bypass-gui-tests")
            .join("m3s3")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// **D5 round-trip, load half.** A stated denominator survives save → load; a never-written
    /// file and every invalid body map to `None` (not 700, ruling ⑥).
    #[test]
    fn a_stated_denominator_round_trips_and_an_absent_file_is_not_the_frozen_default() {
        let dir = scratch_dir("load");
        let file = dir.join(bypass_feed::persist::CONFIG_FILE);
        assert_eq!(load_denominator_at(&file), None, "a never-written file invented a denominator");

        save_denominator(Some(&dir), Some(640.0)).expect("a sane denominator saves");
        assert_eq!(load_denominator_at(&file), Some(640.0));

        for body in [
            "not json at all",
            "{}",
            "{\"max_power_w\":0}",
            "{\"max_power_w\":-1}",
            "{\"max_power_w\":650,\"pid_kp\":1.0}",
        ] {
            fs::write(&file, body).expect("the scratch file is writable");
            assert_eq!(
                load_denominator_at(&file),
                None,
                "body {body} was applied instead of falling back to absence"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// **D5 write half.** A failed save is an `Err` (never a silent fallback), and clearing the
    /// denominator removes the file instead of writing 700.
    #[test]
    fn a_failed_save_is_returned_verbatim_and_a_clear_leaves_no_file() {
        let dir = scratch_dir("save");
        fs::create_dir_all(&dir).expect("scratch dir");
        let blocker = dir.join("blocked-parent");
        fs::write(&blocker, "a plain file where a directory must be").expect("blocker");
        let error = save_denominator(Some(&blocker.join("nested")), Some(640.0))
            .expect_err("an unwritable location must be reported, not swallowed");
        assert!(!error.is_empty(), "the save failure came back without its reason");
        assert!(!blocker.join("nested").exists(), "a refused save created its directory");

        save_denominator(Some(&dir), Some(640.0)).expect("save");
        save_denominator(Some(&dir), Some(650.0)).expect("second save keeps a backup");
        let file = dir.join(bypass_feed::persist::CONFIG_FILE);
        let backup = bypass_feed::persist::backup_path_for(&file);
        assert!(file.exists(), "the save wrote no file");
        assert!(backup.exists(), "the second save left no backup to recover from");
        save_denominator(Some(&dir), None).expect("clearing an existing denominator succeeds");
        assert!(!file.exists(), "a cleared denominator left a file a restart would resurrect");
        assert!(
            !backup.exists(),
            "a cleared denominator left a backup the loader would resurrect it from"
        );
        assert_eq!(load_denominator_at(&file), None);
        save_denominator(Some(&dir), None).expect("clearing an absent denominator is not an error");
        let _ = fs::remove_dir_all(&dir);
    }
}
