//! The four steps, in mainline's order, with mainline's shapes and the bypass rulings' values.
//!
//! Mainline (`Software.host/host-control/src/lib.rs`) runs
//! `update_feed_forward` → `normalize_power` → `feed_forward_channel` → (merge with the PI term)
//! → `clamp_output`. The merge and the output clamp live downstream of the *combination* — on the
//! bypass side there is no PI term to hold against (no integrator, nothing to anti-saturate, see
//! design §4.1 "相加与定型" row), and turning a duty fraction into a frame byte is synthesis, which
//! is seat P4-B's. So this module implements the first four steps and stops:
//!
//! 1. first-order low-pass of the power input ([`low_pass_step`], α from [`exp_alpha`]);
//! 2. normalize against the operator denominator ([`normalize`]);
//! 3. per-branch gain ([`apply_gain`]);
//! 4. branch cap ([`cap_branch`]).
//!
//! Two rulings shape the null logic around them, and they are the difference between this module
//! and mainline's text — the *shapes* above are mainline's, the *values and the absence semantics*
//! are the bypass rulings':
//!
//! * ruling ⑤: an absent power lane stays absent. Mainline calls `unwrap_or(0.0)` on missing CPU/GPU
//!   power; here `None` is never folded into 0.0 — the filter holds its previous value and the
//!   derived trio comes back `None` (payload side renders `null`). A genuine `Some(0.0)` **is** a
//!   measurement and drags the filter toward zero like any other number; the two cases must not be
//!   conflated, and the tests below pin both halves of that line.
//! * ruling ⑥: an invalid denominator does not resurrect mainline's 700 W. Mainline's
//!   `normalize_power` substitutes the frozen `MAX_POWER_W` when the configured base is nonsense;
//!   here a non-finite, ≤ 0 or outright absent denominator makes `normalized` uncomputable, and
//!   because `ff_fan`/`ff_pump` are derived from `normalized`, the whole trio unsets **together**
//!   — there is no code path in this module that can emit one branch while another is `None`.

use crate::constants::{
    FEED_FORWARD_BRANCH_MAX, FEED_FORWARD_TAU_S, FAN_FF_GAIN, PUMP_FF_GAIN,
};

/// First-order low-pass coefficient for one step of length `dt_s` with time constant `tau_s`.
/// Same shape as mainline's `exp_alpha`: an invalid or zero-or-negative step yields α = 0, i.e.
/// the filter *holds* instead of jumping; a non-positive or non-finite τ yields α = 1, i.e. no
/// filtering at all. The result is clamped to 0..1 so a NaN `exp()` can never leak onward.
#[must_use]
pub fn exp_alpha(tau_s: f64, dt_s: f64) -> f64 {
    if dt_s <= 0.0 || !dt_s.is_finite() {
        0.0
    } else if tau_s.is_finite() && tau_s > 0.0 {
        (1.0 - (-dt_s / tau_s).exp()).clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// Step 1, one increment: `previous + α·(input − previous)` — mainline's `update_feed_forward`
/// arithmetic, factored out so the known-input→known-output test can name the numbers. A
/// non-finite result falls back to the input itself, exactly mainline's `if next.is_finite()` arm.
#[must_use]
pub fn low_pass_step(previous: f64, input_w: f64, dt_s: f64) -> f64 {
    let previous = sanitize_power(previous);
    let input_w = sanitize_power(input_w);
    let alpha = exp_alpha(FEED_FORWARD_TAU_S, dt_s);
    let next = previous + alpha * (input_w - previous);
    if next.is_finite() {
        next
    } else {
        input_w
    }
}

/// A power reading that exists but is nonsense (NaN/±∞) or negative is sanitized the way mainline
/// sanitizes its inputs (`total_power_w` folds non-finite to 0 and floors negatives at 0). This is
/// about *present-but-bogus* samples; *absent* samples never reach here — see
/// [`FilterState::step`], which routes `None` (and non-finite `Some`) to the hold branch instead
/// of the 0 branch. That asymmetry is ruling ⑤ and it is deliberate.
#[must_use]
pub fn sanitize_power(power_w: f64) -> f64 {
    if power_w.is_finite() {
        power_w.max(0.0)
    } else {
        0.0
    }
}

/// Step 2: normalize the filtered power against the operator denominator, clamped to 0..1.
/// Mainline's `normalize_power` shape **minus its fallback**: a denominator that is absent,
/// non-finite or ≤ 0 makes this return `None` ("分母未设定"), not a division by 700.
/// (700 stays where ruling ⑥ left it — [`crate::persist`]'s configuration default, a *different*
/// thing from a *substitute*. The constant is referenced, not hidden: it is what `None` means here.)
#[must_use]
pub fn normalize(filtered_power_w: f64, max_power_w: Option<f64>) -> Option<f64> {
    let denominator_ok = matches!(max_power_w, Some(base) if base.is_finite() && base > 0.0);
    if !denominator_ok {
        return None;
    }
    let base = max_power_w.expect("checked above immediately");
    Some((sanitize_power(filtered_power_w) / base).clamp(0.0, 1.0))
}

/// Step 3: one branch's share of the normalized workload — mainline's
/// `feed_forward_channel(normalized, share)` multiplication half, split from the cap half so each
/// gets its own known-value test. `normalized` is re-clamped defensively to 0..1 like mainline.
#[must_use]
pub fn apply_gain(normalized: f64, gain: f64) -> f64 {
    normalized.clamp(0.0, 1.0) * gain
}

/// Step 4: the branch cap — mainline's `feed_forward_channel` clamp half. One feed-forward branch
/// can never fill its channel by itself, whatever its gain says.
#[must_use]
pub fn cap_branch(branch: f64) -> f64 {
    if branch.is_finite() {
        branch.clamp(0.0, FEED_FORWARD_BRANCH_MAX)
    } else {
        0.0
    }
}

/// The complete two-branch production of steps 3–4 from a `normalized` value. Returns `None` for
/// **both** branches together whenever `normalized` is `None` — the "绝不部分应用" property is
/// structural: there is no signature here that takes one branch's denominator state and leaves the
/// other's out.
#[must_use]
pub fn branches(normalized: Option<f64>) -> (Option<f64>, Option<f64>) {
    match normalized {
        Some(value) => (
            Some(cap_branch(apply_gain(value, FAN_FF_GAIN))),
            Some(cap_branch(apply_gain(value, PUMP_FF_GAIN))),
        ),
        None => (None, None),
    }
}

/// Filter state carried between ticks. `filtered_power_w` is mainline's `ControlRuntime` field of
/// the same name; `has_measurement` is the bypass addition that lets "never measured" stay
/// distinct from "measured 0" through the whole chain (ruling ⑤).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FilterState {
    filtered_power_w: f64,
    has_measurement: bool,
}

/// One tick's derived outputs, in the naming of design §2.2 cluster B. `Option` fields render as
/// `null` on the payload side (a P4-B concern); inside this crate they simply stay `Option`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TickOutputs {
    /// The sanitized power input of this tick; `None` when this tick had no measurement.
    pub input_power_w: Option<f64>,
    /// Step 1 result; `None` until the first measurement ever (a held old value is still `Some`).
    pub filtered_power_w: Option<f64>,
    /// Step 2 result for this tick.
    pub normalized: Option<f64>,
    /// Step 3+4 result, fan branch.
    pub ff_fan: Option<f64>,
    /// Step 3+4 result, pump branch — the same number drives both pump bytes (ruling ⑦).
    pub ff_pump: Option<f64>,
}

impl Default for FilterState {
    fn default() -> Self {
        Self::fresh()
    }
}

impl FilterState {
    /// A state that has never seen a measurement. Mirrors mainline's `ControlRuntime::default`
    /// (`filtered_power_w: 0.0`) except that the *derived* outputs report absent, not 0 — the 0 is
    /// internal scaffolding until the first tick with real input.
    #[must_use]
    pub const fn fresh() -> Self {
        Self {
            filtered_power_w: 0.0,
            has_measurement: false,
        }
    }

    #[must_use]
    pub const fn filtered_power_w(&self) -> Option<f64> {
        if self.has_measurement {
            Some(self.filtered_power_w)
        } else {
            None
        }
    }

    #[must_use]
    pub const fn has_measurement(&self) -> bool {
        self.has_measurement
    }

    /// Mainline's `preload_feed_forward` shape: on authority handover the filter is set to the
    /// incoming total directly, so the ramp is not pulled out of shape by a stale state. Owned here
    /// so P4-B's handover arm has a tested primitive instead of hand-written arithmetic.
    pub fn preload(&mut self, power_w: f64) {
        self.filtered_power_w = sanitize_power(power_w);
        self.has_measurement = true;
    }

    /// Mainline resets `filtered_power_w = 0.0` when the runtime is re-initialized (the
    /// `update()` early-return arm); same effect, and "never measured" comes back too.
    pub fn reset(&mut self) {
        *self = Self::fresh();
    }

    /// One tick of the whole four-step chain. `power_w` is the summed CPU+GPU power as delivered by
    /// the data-source hop (`None` = this tick had no measurement); `max_power_w` is the current
    /// denominator (`None` = unset); `dt_s` is **how much elapsed time this step covers** [s] — a
    /// number the caller owns and measures. `bypass-feed` deliberately has no clock and no nominal
    /// period of its own: the only `dt_s` that keeps τ=2.0 s honest is the one that came from the
    /// monotonic clock between two steps (the bypass GUI does that in
    /// `bypass-gui/src/link.rs::FeedClock`), and every test here hands its own value explicitly so no
    /// assertion can depend on how fast the machine ran.
    pub fn step(&mut self, power_w: Option<f64>, max_power_w: Option<f64>, dt_s: f64) -> TickOutputs {
        let measurement = power_w.filter(|value| value.is_finite());
        if let Some(value) = measurement {
            self.filtered_power_w = low_pass_step(self.filtered_power_w, value, dt_s);
            self.has_measurement = true;
        }
        let filtered = self.filtered_power_w();
        let normalized = match (filtered, measurement) {
            (Some(value), Some(_)) => normalize(value, max_power_w),
            // 本拍无测量 ⇒ 分量拒绝（裁定 ⑭ 的计算侧形态）；held 旧值仍可由 filtered 呈现。
            _ => None,
        };
        let (ff_fan, ff_pump) = branches(normalized);
        TickOutputs {
            input_power_w: measurement.map(sanitize_power),
            filtered_power_w: filtered,
            normalized,
            ff_fan,
            ff_pump,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::{DEFAULT_MAX_POWER_W, NOMINAL_DT_S};

    // α at the 50 ms beat every case below hands in explicitly (the mock's stated beat, and the GUI's
    // documented tick), recomputed rather than written as a `const` because
    // `f64::exp` is not a const fn — the point of the tests is the shape, so the shape's own
    // formula is allowed to produce the expectation.
    fn alpha_50() -> f64 {
        1.0 - (-0.05f64 / 2.0).exp()
    }
    const TOL: f64 = 1e-12;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < TOL
    }

    /// Step 1 known input → known output, at the 50 ms beat this case hands in as data.
    #[test]
    fn low_pass_step_matches_the_known_first_order_answer() {
        let first = low_pass_step(0.0, 350.0, NOMINAL_DT_S);
        assert!(close(first, alpha_50() * 350.0), "one tick from 0 W toward 350 W: {first}");
        let second = low_pass_step(first, 350.0, NOMINAL_DT_S);
        let expected = 350.0 - (350.0 - first) * (1.0 - alpha_50());
        assert!(close(second, expected), "second tick: {second} != {expected}");
    }

    /// τ/α 随 dt 的形状：α = 1 − e^(−dt/τ)，α 随 dt 单调升，非法 dt 持住（α=0）。
    /// 这条用例同时钉住"50 ms 与 100 ms 的差别只发生在 α 这一步"：同一个 τ，两个 dt，两个 α，
    /// τ 的秒含义不变。
    #[test]
    fn alpha_follows_the_exponential_shape_across_periods() {
        let at_50 = exp_alpha(FEED_FORWARD_TAU_S, 0.05);
        let at_100 = exp_alpha(FEED_FORWARD_TAU_S, 0.1);
        assert!(close(at_50, alpha_50()), "alpha(τ=2, dt=0.05) = {at_50}");
        assert!(close(at_100, 1.0 - (-0.05f64).exp()), "alpha(τ=2, dt=0.1) = {at_100}");
        assert!(at_50 < at_100 && at_100 < 1.0, "monotonic in dt: {at_50} < {at_100}");
        assert!(close(exp_alpha(FEED_FORWARD_TAU_S, 0.0), 0.0), "zero step must hold");
        assert!(close(exp_alpha(FEED_FORWARD_TAU_S, -1.0), 0.0), "negative step must hold");
        assert!(
            close(exp_alpha(FEED_FORWARD_TAU_S, f64::NAN), 0.0),
            "NaN step must hold, not jump"
        );
        assert!(close(exp_alpha(0.0, 0.05), 1.0), "τ<=0 means no filtering");
        // Mainline's `exp_alpha` shape: a non-finite τ takes the same `else` arm as τ<=0, i.e.
        // α=1 (no filtering), *not* the α=0 an "infinite smoothing" reading would suggest.
        // Copying the shape means copying this arm too.
        assert!(close(exp_alpha(f64::INFINITY, 0.05), 1.0), "non-finite τ falls to the else arm");
        assert!(exp_alpha(FEED_FORWARD_TAU_S, 1e9) <= 1.0, "huge dt clamps at 1");
    }

    /// 封顶：份额超过单路上限被夹住（用假想 gain=1.0 打出主线同款"满归一化+满份额"角）。
    /// 旁路的真实 gain（0.40 / 0.15）在 normalized≤1 时够不到 0.50 顶——这条用例证明的是
    /// "顶在形状上存在"，不是"日常会被夹"。
    #[test]
    fn branch_cap_clamps_a_share_that_overshoots_the_limit() {
        // The expected ceiling is the LITERAL 0.50, deliberately not `FEED_FORWARD_BRANCH_MAX`:
        // a mutation that moves the constant must not move the expectation with it. The
        // constant's own fidelity to mainline is the disk cross-check's job, not this one's.
        assert!(close(cap_branch(apply_gain(1.0, 1.0)), 0.50));
        assert!(close(cap_branch(0.2), 0.2), "under the cap passes untouched");
        assert!(close(cap_branch(-0.2), 0.0), "negative clamps up to zero");
        assert!(close(cap_branch(f64::NAN), 0.0), "non-finite cannot escape toward a byte");
        assert!(
            close(apply_gain(1.0, FAN_FF_GAIN), 0.40) && close(apply_gain(1.0, PUMP_FF_GAIN), 0.15),
            "gains at full workload"
        );
    }

    /// "输入为 0 是测量结果"：Some(0.0) 走滤波、把 filtered 往 0 拖，分量是算出来的 Some(小)，
    /// 与 None（缺席 ⇒ 分量 None）分野清楚；拖到 0 是滤波的渐近行为，不是一拍跳 0。
    #[test]
    fn zero_is_a_measurement_and_still_produces_computed_components() {
        let mut state = FilterState::fresh();
        let warm = state.step(Some(350.0), Some(700.0), NOMINAL_DT_S);
        let out = state.step(Some(0.0), Some(700.0), NOMINAL_DT_S);
        assert_eq!(out.input_power_w, Some(0.0), "a measured 0 W is a reading, not an absence");
        assert!(
            out.filtered_power_w.unwrap() < warm.filtered_power_w.unwrap(),
            "the 0 W reading must drag the filter down"
        );
        assert!(out.ff_fan.unwrap() > 0.0 && out.ff_fan.unwrap() < warm.ff_fan.unwrap());
        assert!(out.ff_pump.unwrap() > 0.0 && out.ff_pump.unwrap() < warm.ff_pump.unwrap());
        for _ in 0..2000 {
            state.step(Some(0.0), Some(700.0), NOMINAL_DT_S);
        }
        assert!(state.filtered_power_w().unwrap() < 1e-9, "0 W asymptotically wins");
    }

    /// "输入缺席是 null"：None 不折成 0（裁定 ⑤）——滤波持住旧值，`filtered_power_w` 仍可呈现，
    /// 但 normalized/两个分量本拍一律 None（裁定 ⑭ 的计算侧形态：拒绝该分量）。
    #[test]
    fn absent_input_holds_the_filter_and_emits_no_components() {
        let mut state = FilterState::fresh();
        let warm = state.step(Some(350.0), Some(700.0), NOMINAL_DT_S);
        let held = warm.filtered_power_w.expect("measured last tick");
        let out = state.step(None, Some(700.0), NOMINAL_DT_S);
        assert_eq!(out.input_power_w, None);
        assert_eq!(out.filtered_power_w, Some(held), "the filter holds, it does not decay to 0");
        assert!(close(held, alpha_50() * 350.0));
        assert_eq!(out.normalized, None);
        assert_eq!(out.ff_fan, None);
        assert_eq!(out.ff_pump, None);
    }

    /// 从未测量过：连 filtered 都是 None——"内部 0.0 脚手架"不得伪装成一次测量。
    #[test]
    fn never_measured_state_reports_every_field_absent() {
        let mut state = FilterState::fresh();
        let out = state.step(None, Some(700.0), NOMINAL_DT_S);
        assert_eq!(out.filtered_power_w, None);
        assert_eq!(out.normalized, None);
        assert_eq!(out.ff_fan, None);
        assert_eq!(out.ff_pump, None);
    }

    /// 非有限的"读数"按缺席处理（持住 + None 分量），不进 sanitize-to-0 通道。
    #[test]
    fn non_finite_input_behaves_as_absent_not_as_zero() {
        let mut state = FilterState::fresh();
        let warm = state.step(Some(350.0), Some(700.0), NOMINAL_DT_S);
        let out = state.step(Some(f64::NAN), Some(700.0), NOMINAL_DT_S);
        assert_eq!(out.input_power_w, None);
        assert_eq!(out.filtered_power_w, warm.filtered_power_w);
        assert_eq!(out.ff_fan, None);
    }

    /// 分母校验一（非有限）：NaN 分母 ⇒ 三字段全 None，不是 0，更不是除以 700。
    #[test]
    fn non_finite_denominator_unsets_normalized_and_both_components() {
        let mut state = FilterState::fresh();
        state.step(Some(350.0), Some(700.0), NOMINAL_DT_S);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let out = state.step(Some(350.0), Some(bad), NOMINAL_DT_S);
            assert_eq!(out.normalized, None, "denominator {bad} must unset normalized");
            assert_eq!(out.ff_fan, None);
            assert_eq!(out.ff_pump, None);
        }
    }

    /// 分母校验二（≤ 0）：0 与负数同样整体 unset。
    #[test]
    fn non_positive_denominator_unsets_normalized_and_both_components() {
        let mut state = FilterState::fresh();
        state.step(Some(350.0), Some(700.0), NOMINAL_DT_S);
        for bad in [0.0, -700.0] {
            let out = state.step(Some(350.0), Some(bad), NOMINAL_DT_S);
            assert_eq!(out.normalized, None, "denominator {bad} must unset normalized");
            assert_eq!(out.ff_fan, None);
            assert_eq!(out.ff_pump, None);
        }
    }

    /// 分母校验三（缺失）：None 分母 ⇒ 整体 unset；`normalize` 直接调用同样返回 None。
    #[test]
    fn absent_denominator_unsets_normalized_and_both_components() {
        assert_eq!(normalize(300.0, None), None);
        let mut state = FilterState::fresh();
        let out = state.step(Some(350.0), None, NOMINAL_DT_S);
        assert_eq!(out.normalized, None);
        assert_eq!(out.ff_fan, None);
        assert_eq!(out.ff_pump, None);
    }

    /// 非法分母的回退语义是"退回未设定"，不是主线那一下 `MAX_POWER_W` 顶替（裁定 ⑥）。
    /// 700 只在一个合法配置缺省时出现（persist 侧），这里把它当替代值用就是假话——本用例专门
    /// 防"顺手抄主线回退"。
    #[test]
    fn invalid_denominator_never_falls_back_to_the_frozen_default_number() {
        let mut state = FilterState::fresh();
        state.step(Some(350.0), Some(700.0), NOMINAL_DT_S);
        let out = state.step(Some(350.0), Some(-1.0), NOMINAL_DT_S);
        let frozen_substitute = normalize(state.filtered_power_w().unwrap(), Some(DEFAULT_MAX_POWER_W));
        assert!(
            out.normalized.is_none() && frozen_substitute.is_some(),
            "if the two ever agree on an invalid denominator, someone re-added the 700 fallback"
        );
        assert_ne!(out.normalized, frozen_substitute);
    }

    /// "绝不部分应用"的计算侧形状：fan 存活而 pump 为 None（或反之）在这一模块里构造不出来；
    /// 半边 unset 只能意味着代码被打弯了。
    #[test]
    fn the_two_branches_unset_and_set_never_in_isolation() {
        for denominator in [Some(700.0), Some(0.0), Some(f64::NAN), None] {
            let mut state = FilterState::fresh();
            state.step(Some(350.0), Some(700.0), NOMINAL_DT_S);
            let out = state.step(Some(350.0), denominator, NOMINAL_DT_S);
            assert_eq!(
                out.ff_fan.is_some(),
                out.ff_pump.is_some(),
                "one branch alive while the other is not (denominator {denominator:?})"
            );
            assert_eq!(out.ff_fan.is_some(), denominator.is_some() && out.normalized.is_some());
        }
    }

    /// 全链路已知输入 → 已知输出（350 W、分母 700、两拍后 half-scale 附近）：
    /// normalized=0.5 时 ff_fan=0.20、ff_pump=0.075，够得到的手工锚点。
    #[test]
    fn full_chain_known_values_at_half_scale() {
        let mut state = FilterState::fresh();
        state.preload(350.0);
        assert_eq!(state.filtered_power_w(), Some(350.0));
        let out = state.step(Some(350.0), Some(700.0), NOMINAL_DT_S);
        assert!(close(out.normalized.unwrap(), 0.5), "half scale: {:?}", out.normalized);
        assert!(close(out.ff_fan.unwrap(), 0.20), "fan component: {:?}", out.ff_fan);
        assert!(close(out.ff_pump.unwrap(), 0.075), "pump component: {:?}", out.ff_pump);
    }

    /// preload/reset 两条主线形状：交接预载直接把 filtered 置为读数；reset 让"从未测量"回来。
    #[test]
    fn preload_and_reset_keep_the_mainline_shapes() {
        let mut state = FilterState::fresh();
        state.preload(-25.0);
        assert!(close(state.filtered_power_w().unwrap(), 0.0), "preload floors at 0");
        state.preload(250.0);
        state.reset();
        assert!(!state.has_measurement());
        assert_eq!(state.filtered_power_w(), None);
    }
}
