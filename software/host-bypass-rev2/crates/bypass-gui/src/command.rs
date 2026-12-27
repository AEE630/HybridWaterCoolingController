//! Downlink policy: what this GUI will and will not put on the wire.
//!
//! Ported from the debug station's `bypass-gui/src/command.rs`: the frame gate ([`validate`],
//! [`to_packet`]), the whole-byte all-stop predicate ([`is_all_stop`]), the two frame builders
//! ([`self_test`], [`latch_clear`]) and the feedforward synthesis ([`FeedMix`], [`duty_with_feed`],
//! [`synthesize`]). M2-1b ported only the gate the serial engine needs to re-validate a heartbeat
//! frame; M2-1c1 completes the policy module because the command surface now calls it.
//!
//! What is here is policy, not a command: [`self_test`] builds the dedicated bit3 frame for the
//! local policy check, while M4-S6's read-only `self_test` command deliberately never sends it;
//! [`latch_clear`] is the builder behind the registered `clear_latch` command (M2-1c2).
//! [`synthesize`] is called with the session ladder's
//! current component on the apply arm (M3-S3) and with `None` for the clearance. [`from_decoded`]
//! is the raw-op half (M2-3): it is what `replay` maps a recorded frame through before the same
//! [`validate`] judges it, so a replay cannot reach the wire with a bit the apply path refuses.
//!
//! The reserved-bit refusal delegates to `bypass_core::undefined_switch_bits`, so the GUI refuses
//! exactly what the library refuses, and the bit3 rule is the one policy layered on top: bit3 is
//! legal as the one-shot self-test frame and nowhere else.
//!
//! Encoding goes through `bypass_core::ControlPacket::new`; this module adds no framer, no
//! checksum and no second byte layout.

use bypass_core::{
    undefined_switch_bits, ControlPacket, SWITCH_FAN, SWITCH_HOST_MASK, SWITCH_OC_SELFTEST,
    SWITCH_PUMP_A, SWITCH_PUMP_B,
};

use crate::dto::CommandDto;

/// Downlink bit3: one-shot overcurrent-protection self-test injection. Legal, but never
/// incidental — it only exists as the service-mode self-test. Named after the library's
/// constant so this crate cannot drift from it.
pub const SWITCH_SELFTEST: u8 = SWITCH_OC_SELFTEST;

/// The three bits the firmware actuates. Library-owned (`SWITCH_HOST_MASK`).
pub const SWITCH_DEFINED: u8 = SWITCH_HOST_MASK;

/// Validate a frame before the wire. Ok only for:
/// * `switches` in `0x00..=0x07`, i.e. any combination of the three defined bits;
/// * the exact self-test frame `0/0/0 + 0x08`, and only when `self_test` is set.
///
/// Everything else is refused, including `0x08` smuggled in through a normal apply and
/// any bit in `0xF0`.
pub fn validate(cmd: &CommandDto) -> Result<(), String> {
    if undefined_switch_bits(cmd.switches) {
        return Err(format!(
            "switches=0x{:02X} 的 bit4..7 未定义（固件保留），拒绝下发；合法定义位只有 bit0/bit1/bit2",
            cmd.switches
        ));
    }
    if cmd.self_test {
        if cmd.switches != SWITCH_SELFTEST {
            return Err(format!(
                "自检帧的 switches 必须正好是 0x08（收到 0x{:02X}）：bit3 是一次性过流自检注入，不与任何开关位混用",
                cmd.switches
            ));
        }
        if (cmd.pump_a | cmd.pump_b | cmd.fan) != 0 {
            return Err(
                "自检帧的占空比必须是 0/0/0：带负载注入自检会把一次测试变成真实过流".to_string(),
            );
        }
        return Ok(());
    }
    if cmd.switches & SWITCH_SELFTEST != 0 {
        return Err(
            "switches 含 bit3（0x08，一次性过流自检），普通 apply 不接受；请用 selftest 操作显式下发"
                .to_string(),
        );
    }
    // Only the three defined bits can remain at this point: 0xF0 was refused by the
    // library's mask and 0x08 just above. Pinned so a future edit that loosens either
    // check trips here instead of shipping an undefined bit to the board.
    debug_assert_eq!(cmd.switches & !SWITCH_DEFINED, 0);
    Ok(())
}

/// Validate then encode. `ControlPacket::new` clamps duties to 0..=100, which is the
/// firmware's own clamp, so an out-of-range slider value cannot disagree with the board.
pub fn to_packet(cmd: &CommandDto) -> Result<ControlPacket, String> {
    validate(cmd)?;
    Ok(ControlPacket::new(
        cmd.pump_a,
        cmd.pump_b,
        cmd.fan,
        cmd.switches,
        cmd.seq,
    ))
}

/// True for duties `0/0/0` **and** the whole `switches` byte `== 0x00` — the all-stop frame.
///
/// The test is whole-byte equality, never `sw & 0x07 == 0`: the self-test frame
/// `0/0/0 + 0x08` satisfies a masked test while the board does not treat it as all-stop,
/// and the firmware compares the whole byte for both its all-stop and its latch-clear
/// decision.
pub fn is_all_stop(cmd: &CommandDto) -> bool {
    (cmd.pump_a | cmd.pump_b | cmd.fan) == 0 && cmd.switches == 0
}

/// The DTO the LIBRARY decoder read out of a recorded frame, verbatim: duties, the whole
/// `switches` byte and the recorded seq. `self_test` is derived from bit3, never remembered.
///
/// This is the one bridge from bytes to the frame policy, and it exists so `replay` feeds a recorded
/// unit through **the same** [`validate`] the apply path runs: a recording is a history of what was
/// written, not a proof it was allowed.
pub fn from_decoded(pkt: &ControlPacket) -> CommandDto {
    CommandDto {
        pump_a: pkt.pump_a_duty,
        pump_b: pkt.pump_b_duty,
        fan: pkt.fan_duty,
        switches: pkt.switches,
        seq: pkt.seq,
        self_test: pkt.switches & SWITCH_SELFTEST != 0,
    }
}

/// The dedicated OCP self-test frame: `0/0/0` duties with `switches == 0x08`.
///
/// The service `self_test` command is **read-only** since M4-S6 and deliberately does
/// not send this frame; it uses the builder for a local policy check. The frame stays
/// here because the policy module is where a bit3 frame may be built at all, and
/// [`synthesize`]'s never-fed rule is stated against it.
pub fn self_test(seq: u8) -> CommandDto {
    CommandDto {
        pump_a: 0,
        pump_b: 0,
        fan: 0,
        switches: SWITCH_SELFTEST,
        seq,
        self_test: true,
    }
}

/// Latch clear, built here rather than trusted from the caller.
///
/// The board only accepts a clear when the duties are `0/0/0` **and the whole `switches` byte is
/// `0x00`** — not `sw & 0x07 == 0`. A masked test would let the self-test frame
/// (`0/0/0 + 0x08`) dismiss a real latched fault on its way past, so `requested` must already be
/// all zeros in every field.
///
/// The `clear_latch` command (M2-1c2) is the caller; this function is the one home of the
/// whole-byte rule, and [`synthesize`]'s all-stop arm is stated against the frame it produces.
pub fn latch_clear(seq: u8, requested: &CommandDto) -> Result<CommandDto, String> {
    // bit3 has one producer (`self_test`), and a clearance is not it. The flag is refused with
    // the same sentence the apply gate uses rather than silently dropped: the rebuilt frame
    // below always carries `self_test: false`, so inheriting it or ignoring it would both let a
    // caller believe a bit3 frame had been cleared through this door.
    if requested.self_test {
        return Err(crate::control::APPLY_SELFTEST_REFUSAL.to_string());
    }
    if !is_all_stop(requested) {
        return Err(format!(
            "清除过流锁存要求三个占空比全为 0，且整个 switches 字节 == 0x00（当前 pump_a={} pump_b={} fan={} switches=0x{:02X}）。 \
             判定用的是整字节相等，不是 sw & 0x07 == 0：自检帧就是 0/0/0 + 0x08，\
             按位掩码会让自检按钮顺手消掉一次真实故障。先把所有控件归零。",
            requested.pump_a, requested.pump_b, requested.fan, requested.switches
        ));
    }
    let cmd = CommandDto {
        pump_a: 0,
        pump_b: 0,
        fan: 0,
        switches: 0,
        seq,
        self_test: false,
    };
    validate(&cmd)?;
    Ok(cmd)
}

/// Human-readable switch byte, used in command-surface acknowledgements so the text the
/// operator reads matches the tile the board echoes.
pub fn describe(byte: u8) -> String {
    let mut parts = Vec::new();
    if byte & SWITCH_PUMP_A != 0 {
        parts.push("A");
    }
    if byte & SWITCH_PUMP_B != 0 {
        parts.push("B");
    }
    if byte & SWITCH_FAN != 0 {
        parts.push("Fan");
    }
    if byte & SWITCH_SELFTEST != 0 {
        parts.push("OCP自检");
    }
    if undefined_switch_bits(byte) {
        parts.push("未定义位");
    }
    if parts.is_empty() {
        parts.push("none");
    }
    parts.join("+")
}

// ---------------------------------------------------------------------------
// Feed-forward SYNTHESIS.
//
// The only place in this crate that turns a computed component into a duty byte, and it is here
// rather than in an engine because this module is already the single downlink policy both engines
// and the command surface share: putting the arithmetic in the engine would be a second ladder,
// and putting it in `CommandDto` would be the forbidden shape (a component the 500 ms lease
// re-send could replay after it went stale). The command surface calls it with the ladder's current
// component on the apply arm (M3-S3) and with `None` for `clear_latch`; the shape rules below are
// what both arms obey.
// ---------------------------------------------------------------------------

/// The two components a synthesis reads, as mainline's shares (non-negative, capped upstream in
/// `bypass-feed`), i.e. in the 0..=1 domain the feed path computes in — [`duty_with_feed`] is what
/// converts that into the 0..=100 domain a duty byte carries.
///
/// One `pump` value for BOTH pump bytes: a per-pump component would be a calibration surface
/// mainline does not have.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FeedMix {
    /// Share added to `pump_a` and, the same number, to `pump_b`.
    pub pump: f32,
    /// Share added to `fan`.
    pub fan: f32,
}

impl FeedMix {
    /// Whether this component actually moves a duty byte. `mix()` answers `Some` for a live
    /// ladder even when both branches are exactly zero (a live source at 0 W), and a frame
    /// synthesized from that component is the operator's own request. The heartbeat provenance
    /// (R-A9) uses this so a zero component is not mistaken for a frame that carries a feed
    /// share: `Composed` means "a share went into the frame", and only such a frame must stop
    /// being renewed once its component is gone.
    pub fn contributes(self) -> bool {
        self.pump > 0.0 || self.fan > 0.0
    }
}

/// A share of the span a duty byte measures, i.e. the 0..=1 domain the feed path computes in,
/// written into the 0..=100 domain the wire carries.
///
/// Clamp to `0..=100` **before** rounding, so no rounding step can produce a 101 the firmware
/// would have to clamp a second time. A non-finite component returns the reading untouched: the
/// ladder cannot produce one (`cap_branch` sanitizes), and this keeps a hand-built [`FeedMix`]
/// from turning a duty into `NaN` — a total-function guard, not a claim that the state is
/// reachable.
#[allow(dead_code)] // M3's ladder is the caller that offers a component.
pub fn duty_with_feed(reading: u8, component: f32) -> u8 {
    let summed = reading as f32 + component * 100.0;
    if !summed.is_finite() {
        return reading;
    }
    summed.clamp(0.0, 100.0).round() as u8
}

/// Fold the live feed components into the frame that is about to go on the wire.
///
/// **The safety rule this function exists to state: an operator's all-stop frame is never fed.**
/// `None`, [`is_all_stop`], or a frame carrying bit3 each return the caller's frame byte for byte,
/// and everything else gets the component merged into bytes 2/3/4. Why the all-stop arm is a rule
/// and not an accident of arithmetic: every all-stop judgement on both ends of this link compares
/// the WHOLE bytes to zero — [`is_all_stop`] here, `serial_link::heartbeat_latch_suspends` which
/// reads its verdict off it, the frontend's clear-latch guard, and the board's own
/// `frame_is_all_stop()`. `0 + ff != 0`, so a merge on an all-stop request would mean "the operator
/// pulled all three boxes to zero" could no longer produce the shape the emergency stop and the
/// latch clearance are *defined* as. That is a capability loss, not a rounding question, so the
/// arithmetic is switched off for that shape instead of the criteria being loosened.
///
/// The bit3 arm is the same class of hazard seen from the other side: [`validate`] requires a
/// self-test frame to carry duties `0/0/0`, so merging into it would make the operator's own
/// self-test button fail its gate (or, with a loosened gate, inject an OCP trip into a live load).
/// The frame [`self_test`] builds is therefore returned untouched, always.
///
/// Synthesis happens **before** the gates judge anything: the command surface synthesizes first and
/// then hands the merged frame to `SerialIo::apply`, which runs [`validate`]/[`to_packet`], so what
/// [`is_all_stop`] is asked about on the way out is the frame that goes out, never the number in
/// the box.
pub fn synthesize(cmd: &CommandDto, feed: Option<FeedMix>) -> CommandDto {
    let Some(mix) = feed else {
        return *cmd;
    };
    if is_all_stop(cmd) || cmd.self_test || (cmd.switches & SWITCH_SELFTEST) != 0 {
        return *cmd;
    }
    CommandDto {
        pump_a: duty_with_feed(cmd.pump_a, mix.pump),
        pump_b: duty_with_feed(cmd.pump_b, mix.pump),
        fan: duty_with_feed(cmd.fan, mix.fan),
        ..*cmd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(pump_a: u8, pump_b: u8, fan: u8, switches: u8, self_test: bool) -> CommandDto {
        CommandDto {
            pump_a,
            pump_b,
            fan,
            switches,
            seq: 0,
            self_test,
        }
    }

    #[test]
    fn the_gate_accepts_the_defined_switch_bits_and_refuses_every_reserved_one() {
        for switches in 0x00..=0x07 {
            assert!(validate(&cmd(50, 50, 50, switches, false)).is_ok(), "{switches:#04x}");
        }
        for switches in [0x08, 0x09, 0x10, 0x80, 0xF0, 0xFF] {
            let reason = validate(&cmd(50, 50, 50, switches, false)).unwrap_err();
            assert!(!reason.is_empty(), "{switches:#04x} was refused without a reason");
        }
        assert!(validate(&cmd(0, 0, 0, 0x08, true)).is_ok(), "the one-shot self-test frame is legal");
        assert!(validate(&cmd(0, 0, 0, 0x08, false)).is_err(), "bit3 through a normal apply is refused");
        assert!(validate(&cmd(10, 0, 0, 0x08, true)).is_err(), "a loaded self-test is refused");
        assert!(validate(&cmd(0, 0, 0, 0x00, true)).is_err(), "a self-test without bit3 is refused");
    }

    #[test]
    fn all_stop_is_whole_byte_zero_and_the_self_test_shape_is_not_it() {
        assert!(is_all_stop(&cmd(0, 0, 0, 0x00, false)));
        assert!(is_all_stop(&cmd(0, 0, 0, 0x00, true)));
        for shape in [
            cmd(0, 0, 0, 0x08, true),
            cmd(0, 0, 1, 0x00, false),
            cmd(1, 0, 0, 0x00, false),
            cmd(0, 1, 0, 0x00, false),
        ] {
            assert!(!is_all_stop(&shape), "{shape:?} was read as all-stop");
        }
        // A masked test would call the self-test shape all-stop; this line is the reason
        // the predicate is whole-byte.
        assert_eq!(0x08 & 0x07, 0, "the masked reading is exactly the trap this avoids");
    }

    /// `clear_latch` rebuilds its frame with `self_test: false`; a request carrying the flag must
    /// be refused in the same words `apply` uses, not silently dropped (the frame's shape alone
    /// cannot carry the caller's intent — `0/0/0 + 0x08` is the legal self-test shape).
    #[test]
    fn latch_clear_refuses_the_self_test_flag_with_the_apply_refusal() {
        let mut flagged = requested(0, 0, 0, 0x00);
        flagged.self_test = true;
        assert_eq!(
            latch_clear(11, &flagged).unwrap_err(),
            crate::control::APPLY_SELFTEST_REFUSAL,
            "a flagged clearance was silently accepted"
        );
        let mut self_test_shape = requested(0, 0, 0, 0x08);
        self_test_shape.self_test = true;
        assert_eq!(
            latch_clear(11, &self_test_shape).unwrap_err(),
            crate::control::APPLY_SELFTEST_REFUSAL,
            "the self-test shape is not a clearance, and the flag must be named as the reason"
        );
        // The plain all-stop request still clears, and the built frame never carries the flag.
        let cleared = latch_clear(11, &requested(0, 0, 0, 0x00)).expect("a plain stop clears");
        assert!(!cleared.self_test);
    }

    /// The non-finite guard on the synthesis ladder: `inf`/`-inf`/`NaN` in a hand-built `FeedMix`
    /// leave the reading untouched, exactly as the doc comment states. The ladder cannot produce
    /// these; this pins the total-function fallback rather than a reachable state.
    #[test]
    fn a_non_finite_component_returns_the_reading_untouched() {
        for component in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            for reading in [0u8, 1, 37, 100] {
                assert_eq!(
                    duty_with_feed(reading, component),
                    reading,
                    "reading={reading} component={component}"
                );
            }
        }
        // The guard is not a blanket no-op: a finite component still lands.
        assert_eq!(duty_with_feed(37, 0.1), 47);
    }

    #[test]
    fn to_packet_validates_before_encoding_and_the_library_owns_the_bytes() {
        let good = cmd(35, 25, 15, 0x05, false);
        let packet = to_packet(&good).expect("a defined frame encodes");
        assert_eq!(
            packet,
            ControlPacket::new(35, 25, 15, 0x05, 0),
            "the encoder is the library's, unchanged"
        );
        let encoded = packet.encode();
        assert_eq!(encoded.len(), bypass_core::CTRL_FRAME_LEN);
        assert!(to_packet(&cmd(50, 50, 50, 0x10, false)).is_err());
    }

    // ---------------------------------------------------------------------------------------
    // The seven cases ported from the debug station's `command.rs` (M2-1c1). They pin the
    // synthesis policy and the two frame builders; none of them needs a port, an engine or a
    // command registration.
    // ---------------------------------------------------------------------------------------

    /// The debug station's four-argument fixture: `seq = 7`, never a self-test frame.
    fn requested(pump_a: u8, pump_b: u8, fan: u8, switches: u8) -> CommandDto {
        CommandDto {
            pump_a,
            pump_b,
            fan,
            switches,
            seq: 7,
            self_test: false,
        }
    }

    /// The positive half of the safety rule: a nonzero component against an all-stop request still
    /// puts `0/0/0 + 0x00` on the wire, so the emergency stop and the latch clearance stay reachable.
    #[test]
    fn an_all_stop_request_never_receives_a_feed_component() {
        for (pump, fan) in [(0.5f32, 0.5), (0.15, 0.4), (0.001, 0.001), (0.0, 0.5)] {
            let stop = requested(0, 0, 0, 0x00);
            let sent = synthesize(&stop, Some(FeedMix { pump, fan }));
            assert_eq!(sent, stop, "an all-stop request was modified at pump={pump} fan={fan}");
            assert!(
                is_all_stop(&sent),
                "the synthesized frame is no longer the all-stop shape the board's \
                 frame_is_all_stop() looks for: {sent:?}"
            );
        }
    }

    /// The negative half: the rule is about the all-stop SHAPE, not about "feed is small". One nonzero
    /// duty byte, or one set switch bit, and the component does land — otherwise synthesis would be a
    /// no-op dressed as a safety feature.
    #[test]
    fn a_frame_that_is_not_the_all_stop_shape_does_receives_the_component() {
        let pump_only = synthesize(&requested(1, 0, 0, 0x00), Some(FeedMix { pump: 0.1, fan: 0.2 }));
        assert_eq!((pump_only.pump_a, pump_only.pump_b, pump_only.fan), (11, 10, 20));
        // switches = 0x01 with zero duties is NOT all-stop (the criteria compare the whole byte),
        // so it is synthesized like any other command.
        let switched = synthesize(&requested(0, 0, 0, 0x01), Some(FeedMix { pump: 0.1, fan: 0.1 }));
        assert_eq!((switched.pump_a, switched.pump_b, switched.fan), (10, 10, 10));
        assert_eq!(switched.switches, 0x01, "synthesis never touches the switch byte");
    }

    /// The pump-share ruling, in the byte domain: both pump bytes get the SAME number, and the fan
    /// gets its own.
    #[test]
    fn the_two_pump_bytes_share_one_component_and_the_fan_keeps_its_own() {
        let sent = synthesize(
            &requested(20, 40, 30, 0x07),
            Some(FeedMix { pump: 0.075, fan: 0.2 }),
        );
        assert_eq!((sent.pump_a, sent.pump_b, sent.fan), (28, 48, 50));
        assert_eq!(sent.seq, 7);
        assert_eq!(sent.switches, 0x07);
    }

    /// The wire's own domain: the sum can never leave `0..=100`, and the expected bytes are literals
    /// so a moved bound trips here rather than on the firmware's clamp.
    #[test]
    fn a_synthesized_duty_is_clamped_inside_the_wire_domain() {
        assert_eq!(duty_with_feed(90, 0.5), 100);
        assert_eq!(duty_with_feed(100, 0.5), 100);
        assert_eq!(duty_with_feed(0, 0.0), 0);
        // 0.125 × 100 = 12.5 → 13: the rounding step is 0.5 upward, stated as a number.
        assert_eq!(duty_with_feed(0, 0.125), 13);
        assert_eq!(duty_with_feed(1, -0.5), 0, "a negative component is clamped, never wrapped");
        assert_eq!(duty_with_feed(50, f32::NAN), 50, "a non-finite component leaves the reading alone");
        // A frame the library would have to clamp is a frame this policy produced wrong.
        for reading in [0u8, 1, 50, 99, 100] {
            let sent = synthesize(
                &requested(reading, reading, reading, 0x00),
                Some(FeedMix { pump: 0.5, fan: 0.5 }),
            );
            assert!(sent.pump_a <= 100 && sent.pump_b <= 100 && sent.fan <= 100, "{sent:?}");
            if reading != 0 {
                assert!(!is_all_stop(&sent));
            }
            assert!(validate(&sent).is_ok(), "{sent:?} must survive the gate it is about to meet");
        }
    }

    /// The self-test frame is never synthesized: `validate` requires duties `0/0/0` on a bit3 frame,
    /// so merging into it would either refuse the operator's own self-test or inject a trip under
    /// load.
    #[test]
    fn a_bit3_frame_is_never_synthesized() {
        let test = self_test(9);
        let sent = synthesize(&test, Some(FeedMix { pump: 0.5, fan: 0.5 }));
        assert_eq!(sent, test);
        assert_eq!((sent.pump_a, sent.pump_b, sent.fan, sent.switches), (0, 0, 0, 0x08));
        assert!(validate(&sent).is_ok());
        // Same answer for a bit3 frame that arrived without the DTO flag set (the replay shape).
        let smuggled = requested(0, 0, 0, 0x08);
        assert_eq!(synthesize(&smuggled, Some(FeedMix { pump: 0.3, fan: 0.3 })), smuggled);
    }

    /// No component is not "component zero": `None` means the feed path refused, and the operator's
    /// own bytes must go out exactly as stated.
    #[test]
    fn no_component_leaves_the_frame_verbatim() {
        let live = requested(37, 12, 88, 0x03);
        assert_eq!(synthesize(&live, None), live);
        assert_eq!(synthesize(&live, Some(FeedMix { pump: 0.0, fan: 0.0 })), live);
    }

    /// Cross-criterion self-consistency, stated as behaviour: for ANY component and ANY request that
    /// [`latch_clear`] accepts, the frame that goes out is the whole-byte-zero shape the four
    /// criteria (host and board) agree on. Synthesis is not a way around the clear-latch guard.
    #[test]
    fn every_frame_latch_clear_builds_is_still_all_stop_after_synthesis() {
        for (pump, fan) in [(0.0f32, 0.0), (0.5, 0.5), (0.15, 0.4)] {
            let zero = requested(0, 0, 0, 0x00);
            let cleared = latch_clear(11, &zero).expect("an all-stop request clears");
            let sent = synthesize(&cleared, Some(FeedMix { pump, fan }));
            assert!(is_all_stop(&sent), "the latch clearance lost its shape at pump={pump}");
            assert_eq!(sent.switches, 0, "a clearance must not arrive carrying a bit");
            // And a request the guard refuses stays refused — synthesis is not a way around it.
            let dirty = requested(0, 0, 0, 0x01);
            assert!(latch_clear(11, &dirty).is_err());
        }
    }
}
