//! `authority` — the control-authority belief and its effect verdict, projected.
//!
//! Ported from the debug station's `bypass-gui/src/link.rs` (the `authority` block plus
//! `applied_duties_of`) in M2-1a. M2-1c2 appends the object as the fifteenth `bypass://tick` key:
//! `SerialLink` projects it from the belief `SerialIo` stores, and since M2-1d the debug control
//! fixture projects its simulated session through the same [`projected_authority`] fan-in. The
//! projection is the only place the verdict is computed; no second copy of the ladder exists.
//!
//! What it owns, and what it refuses to own:
//!
//! 1. [`ControlIntent`] — the belief compressed into one word. `released` is the only input and it
//!    wins; `armed == false` contributes nothing, because "not asserted" is a different belief from
//!    "handed back". There is no third word: the bypass board has no `auto` algorithm.
//! 2. [`owner_says_host_holds`] / [`state_owner_says_host_holds`] — the two ownership channels
//!    classified into `Some(true)` / `Some(false)` / **`None` = this reading says nothing**. The
//!    `None` arm is not a clamp: byte 19 outside `0/1/2` is carried verbatim by
//!    `telemetry.owner` for the panel and refused as *evidence* here.
//! 3. [`authority_effect_verdict`] — the eight-rule ladder, in order: an unasserted belief is
//!    `unknown`; any usable contradiction outranks everything; no usable observation is `unknown`
//!    (silence is never consent); agreement with no readback, or no command ever written, is
//!    `matching`; an unanswered write is `unknown`; exact per-channel equality is `matching`; a
//!    difference the board's own state explains (failsafe level under `own=fs`, `0/0/0` under an
//!    observed latch) is `matching`; anything else is `contradicted`.
//! 4. [`DutyEvidence`] + [`frame_is_newer_than_write`] — the readback leg and its alignment rule.
//!    The 24-byte uplink carries no seq and no timestamp, so "has the board answered this command"
//!    is this host's own received-frame counter against a watermark taken at the command write.
//!    The comparison is strictly greater: `<=` would read the command's own preceding frame as
//!    its answer. A sequence-only heartbeat keeps the watermark for the command it renews.
//!
//! Lock discipline (67 §4.1/§4.2): every function here is arithmetic over data the caller already
//! holds. There is no lock, no I/O, no allocation on a hot path and no clock read beyond the
//! `Instant` a caller stamps — so nothing here can stretch `Hub::engine` past a 50 ms tick or a
//! 500 ms heartbeat.

use std::time::Instant;

use serde::{Deserialize, Serialize};

use bypass_core::{TelemetryPacket, OWNER_FAILSAFE, OWNER_HOST, OWNER_IDLE};

use crate::dto::{CommandDto, StateDto, TelemetryDto};

/// `authority.intent` from the two beliefs, never from the wire.
///
/// `released` is the action that moves the belief off the status quo, so it is the only input to
/// the word, and it wins: `released = true` reads `handed_over` whatever `armed` says, because the
/// hand-back is the later act. `armed == false` contributes nothing, because "not asserted" is a
/// different belief from "handed back". A third value does not exist.
///
/// `armed = true` together with `released = true` is a contradiction no shipping engine registers,
/// so it never becomes held state; the rule below stays total because the ladder cases hand it
/// pairs directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlIntent {
    /// The host holds the outputs and keeps renewing the lease.
    #[default]
    HostDirect,
    /// The operator handed the outputs back to the board.
    HandedOver,
}

/// `authority.effect_verdict` — the belief weighed against the board's evidence, in two legs and in
/// a fixed order.
///
/// The ownership leg is the two channels the protocol has always offered: uplink byte 19
/// (`telemetry.owner`) and the 1 Hz `st own=` token (`state.owner`). The readback leg is uplink
/// bytes 20/21/22 against the duty triple of the current command. It uses a received frame newer
/// than the command's write watermark, which is preserved across sequence-only heartbeats. There
/// is still no ACK and no mode echo: the readback is the driver's own account of what it is running,
/// not a confirmation.
///
/// The word set is closed at three: "written, not yet answered" is rendered as `unknown` with its
/// cause stated rather than as a new token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectVerdict {
    /// Nothing that can be judged has arrived: no frame and no `st` line, or no operator change to
    /// check against, or both ownership channels refusing to speak, or a command this host wrote
    /// that no received frame is newer than. An undefined owner byte produces it too, because a
    /// byte the host cannot explain is not evidence for either side.
    #[default]
    Unknown,
    /// Every usable observation agrees with the intent — and when the readback leg has an answer
    /// to weigh, the applied triple equals the commanded triple per channel, or differs from it
    /// only in a level the board is running on its own initiative.
    Matching,
    /// At least one usable observation disagrees. It outranks `Matching` whenever both would
    /// apply, because a contradiction is the fact an operator must not have to look for.
    Contradicted,
}

/// The `authority` object an engine with a belief projects for one tick.
///
/// The two booleans are held by the engine, one copy per engine, projected every tick and never
/// cached here. `change_at` is an [`Instant`] on every engine, never a board timestamp: "when did
/// this machine last change a belief" is not a question about the board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AuthorityDto {
    /// True while the operator has authorised this GUI to keep putting commands on the link.
    /// Stays `false` until the operator says otherwise — `false` is "not asserted", which is not
    /// "refused" and is why it is not folded into `released`.
    pub armed: bool,
    /// True once the operator has performed the hand-back action. Orthogonal to `armed` rather
    /// than its negation, exactly because both are things a person did, not one fact read twice.
    pub released: bool,
    /// The two booleans projected into one word, derived in Rust so no second copy of the rule
    /// can exist. There is no third state: see [`ControlIntent`].
    pub intent: ControlIntent,
    /// ms since the operator last changed that belief, host-side, `None` (rendered `null`) while
    /// no belief has ever been changed — never `0`, which would read as "changed this instant".
    pub last_change_age_ms: Option<u64>,
    /// Recomputed every tick, never cached: see [`authority_effect_verdict`].
    pub effect_verdict: EffectVerdict,
}

/// Bytes 20/21/22 as the board reports them: what its drivers are **running**.
///
/// One projection function for both future engines, so "applied duty" cannot mean two things
/// depending on which engine is running, and the panel and the verdict cannot be looking at
/// different numbers for one frame.
pub fn applied_duties_of(pkt: &TelemetryPacket) -> (u8, u8, u8) {
    (
        pkt.applied_pump_a_duty,
        pkt.applied_pump_b_duty,
        pkt.applied_fan_duty,
    )
}

/// `authority.intent` from the two beliefs, never from the wire. See [`ControlIntent`].
pub fn control_intent(armed: bool, released: bool) -> ControlIntent {
    let _ = armed;
    if released {
        ControlIntent::HandedOver
    } else {
        ControlIntent::HostDirect
    }
}

/// Uplink byte 19 classified against the belief: `Some(true)` = the board says the host holds the
/// outputs, `Some(false)` = it says they are not the host's, `None` = **this byte says nothing**.
///
/// The `None` arm is the whole point and it is not a clamp: byte 19 outside `0`/`1`/`2` is carried
/// verbatim by `telemetry.owner` for the panel to see, and is refused as *evidence* here rather
/// than rounded toward whichever belief it fits less badly. A byte the host cannot explain is not
/// proof.
pub fn owner_says_host_holds(byte: u8) -> Option<bool> {
    match byte {
        OWNER_HOST => Some(true),
        OWNER_IDLE | OWNER_FAILSAFE => Some(false),
        _ => None,
    }
}

/// The 1 Hz `st own=` token classified the same way. `"host"`/`"idle"`/`"fs"` are the library's
/// three tokens for the three defined bytes; `"?"` is its word for a byte it cannot explain and
/// gets the same refusal as [`owner_says_host_holds`]. Anything else the grammar could not have
/// printed is likewise no evidence.
pub fn state_owner_says_host_holds(word: &str) -> Option<bool> {
    match word {
        "host" => Some(true),
        "idle" | "fs" => Some(false),
        _ => None,
    }
}

/// The level a board in host-loss failsafe puts on its own drivers: the firmware's
/// `BYPASS_FAILSAFE_DUTY_PUMP` 20u / `BYPASS_FAILSAFE_DUTY_FAN` 10u, applied from the shared
/// fallback entry point, which no command triggers.
pub const FAILSAFE_APPLIED_DUTIES: (u8, u8, u8) = (20, 20, 10);

/// The level an OCP-latched board holds: `0/0/0`, applied by the trip itself and kept there while
/// the latch refuses every non-all-stop frame.
pub const LATCHED_APPLIED_DUTIES: (u8, u8, u8) = (0, 0, 0);

/// The applied-duty leg of [`authority_effect_verdict`], assembled by each engine from THIS tick's
/// newest decoded frame. An engine with no decoded frame passes `None` and the verdict then rests
/// on the ownership channels alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DutyEvidence {
    /// Bytes 20/21/22 **verbatim**, through [`applied_duties_of`] and nothing else. No clamp into
    /// the 0..=100 percent domain is taken here or allowed here: a byte of 255 against a command
    /// of 100 is a 151-point disagreement, and narrowing it to 100 would turn that into an
    /// agreement. The domain is reported (`TelemetryPacket::applied_duties_outside_domain`), never
    /// repaired.
    pub applied: (u8, u8, u8),
    /// The duty triple of the most recent legal control frame THIS host wrote this session. `None`
    /// is "this host has never written one", which is not the same fact as `Some((0, 0, 0))`.
    ///
    /// `switches` and `seq` are deliberately absent: the `switches` readback is an echo of what the
    /// board latched, not an independently sensed level, and the uplink carries no seq at all.
    pub commanded: Option<(u8, u8, u8)>,
    /// Whether a telemetry frame was received strictly after the command's write watermark — see
    /// [`frame_is_newer_than_write`], the only place this ordering is computed.
    pub answered: bool,
    /// The board's latch observation as the `Option<bool>` the engines already feed the heartbeat
    /// ladder: `Some(true)` latched, `Some(false)` positively clear, `None` never observed. `None`
    /// is not `Some(false)` — an unread latch explains nothing.
    pub latched: Option<bool>,
}

/// The alignment rule, stated once because the uplink gives the host nothing else to order by: a
/// 24-byte frame carries **no seq and no timestamp**, so "has the board answered this command yet"
/// cannot be read off the bytes. What the host does own is its own received-frame counter
/// (`frame_index`, assigned per accepted frame by the reader thread), so both engines compare that
/// counter against a watermark taken at the write itself:
///
/// * watermark = the newest received `frame_index` at the instant the frame left this host (`None`
///   when nothing had been received yet, which behaves as 0 — every frame is then newer);
/// * answered = the frame being judged has `frame_index` strictly greater than the watermark.
///
/// A `<=` here would read the command's OWN preceding frame as the board's answer, which is the
/// exact false-`contradicted` shape this gate exists to prevent.
pub fn frame_is_newer_than_write(watermark: Option<u64>, newest_frame_index: u64) -> bool {
    newest_frame_index > watermark.unwrap_or(0)
}

/// Assemble the readback leg from one engine's newest telemetry view.
///
/// `None` out whenever no frame has been decoded — the absence is the fact, and it is not a triple
/// of zeros: `applied (0,0,0)` against a command of `0/0/0` would nod at a board nobody has heard
/// from. `latched` is passed in rather than read from `telem`, because the engines legitimately
/// differ on that axis: the serial engine only knows what the newest frame reported, while a
/// simulated board always knows its own latch.
pub fn duty_evidence_of(
    telem: Option<&TelemetryDto>,
    latched: Option<bool>,
    commanded: Option<CommandDto>,
    write_watermark: Option<u64>,
) -> Option<DutyEvidence> {
    let frame = telem?;
    Some(DutyEvidence {
        applied: (
            frame.applied_pump_a_duty,
            frame.applied_pump_b_duty,
            frame.applied_fan_duty,
        ),
        commanded: commanded.map(|cmd| (cmd.pump_a, cmd.pump_b, cmd.fan)),
        answered: frame_is_newer_than_write(write_watermark, frame.frame_index),
        latched,
    })
}

/// Is the applied triple exactly the commanded triple? Integer equality on all three channels, no
/// epsilon and no tolerance band: both sides are integer percents, so a 1-point difference is a
/// real disagreement and a tolerance would only hide small drift. Per channel and never
/// collapsed — the two pumps share one feed-forward component upstream, but the frame reports each
/// driver separately, so pump A agreeing says nothing about pump B.
fn applied_matches_command(applied: (u8, u8, u8), commanded: (u8, u8, u8)) -> bool {
    applied == commanded
}

/// Does a `commanded != applied` difference have a board-side explanation?
///
/// Each arm requires BOTH the board's claim about its state and the level that state actually
/// drives: a board saying `fs` while running something other than [`FAILSAFE_APPLIED_DUTIES`], or
/// reporting the latch while running something other than [`LATCHED_APPLIED_DUTIES`], is not
/// excused. Silence about the latch (`None`) excuses nothing either.
fn difference_is_explained(duty: &DutyEvidence, board_says_failsafe: bool) -> bool {
    if board_says_failsafe && duty.applied == FAILSAFE_APPLIED_DUTIES {
        return true;
    }
    duty.latched == Some(true) && duty.applied == LATCHED_APPLIED_DUTIES
}

/// `authority.effect_verdict` — the belief weighed against the two ownership channels (byte 19 and
/// the `st` line's owner token) **and**, once the board has answered the current command,
/// against that board's own applied-duty readback (bytes 20/21/22).
///
/// The ladder, in this order:
/// 1. `belief_changed == false` ⇒ [`EffectVerdict::Unknown`]. With no asserted belief there is
///    nothing to check, so agreeing and disagreeing are not questions that have an answer.
/// 2. Any usable ownership observation that disagrees ⇒ [`EffectVerdict::Contradicted`],
///    outranking everything after it, readback included: ONE contradicting channel is enough even
///    while the other agrees.
/// 3. No usable ownership observation at all ⇒ [`EffectVerdict::Unknown`] — silence is never read
///    as consent, and that is still true when the readback would have something to say.
/// 4. Ownership agrees, and either no frame has been decoded yet or this session has never written
///    a command ⇒ [`EffectVerdict::Matching`], which then means exactly what it meant before the
///    readback existed: the board's ownership readings do not contradict the belief.
/// 5. Ownership agrees with a commanded triple to judge, but the frame being judged is not newer
///    than that write ⇒ [`EffectVerdict::Unknown`]. The command has not been answered yet; no
///    fourth word is coined to say "pending".
/// 6. Applied == commanded, per channel and exactly ⇒ [`EffectVerdict::Matching`].
/// 7. Applied != commanded but the board is running a level its own state explains ⇒
///    [`EffectVerdict::Matching`]. This is the "matching while the board refuses your command" arm,
///    and it is deliberately not silenced: the latch rejection notice still says the refusal out
///    loud on the write path, and the verdict is not that notice's substitute.
/// 8. Anything else ⇒ [`EffectVerdict::Contradicted`].
pub fn authority_effect_verdict(
    intent: ControlIntent,
    belief_changed: bool,
    frame_owner: Option<u8>,
    state_owner: Option<&str>,
    duty: Option<DutyEvidence>,
) -> EffectVerdict {
    if !belief_changed {
        return EffectVerdict::Unknown;
    }
    let wants_host = intent == ControlIntent::HostDirect;
    let mut agrees = false;
    let mut contradicts = false;
    for observed in [
        frame_owner.and_then(owner_says_host_holds),
        state_owner.and_then(state_owner_says_host_holds),
    ] {
        match observed {
            Some(host_holds) => {
                if host_holds == wants_host {
                    agrees = true;
                } else {
                    contradicts = true;
                }
            }
            None => {}
        }
    }
    if contradicts {
        return EffectVerdict::Contradicted;
    }
    if !agrees {
        return EffectVerdict::Unknown;
    }
    // Ownership agrees. The readback can only sharpen that answer, and only when it exists.
    let Some(duty) = duty else {
        return EffectVerdict::Matching;
    };
    let Some(commanded) = duty.commanded else {
        return EffectVerdict::Matching;
    };
    if !duty.answered {
        return EffectVerdict::Unknown;
    }
    if applied_matches_command(duty.applied, commanded) {
        return EffectVerdict::Matching;
    }
    let board_says_failsafe = frame_owner == Some(OWNER_FAILSAFE) || state_owner == Some("fs");
    if difference_is_explained(&duty, board_says_failsafe) {
        return EffectVerdict::Matching;
    }
    EffectVerdict::Contradicted
}

/// The `authority` object an engine with a belief projects for one tick: the two booleans as held,
/// the word derived from them, the wall-clock age of the last change, and the verdict over the
/// ownership observations plus the applied-duty readback that this tick's snapshot supplies.
///
/// `change_at` is an [`Instant`] on every engine, never a board timestamp, and
/// `last_change_age_ms` is `None` (rendered `null`) while no belief has ever been changed — it
/// must never fold to `0`, which would read as "changed this instant".
///
/// `frame_owner` is `Some(byte 19)` only once a telemetry frame has been decoded, `state_owner` the
/// newest `st` line's token only once one has arrived; both `None` on a link that has heard
/// nothing. `duty` is that same frame's readback leg, assembled by [`duty_evidence_of`], and `None`
/// until a frame exists — the readback then says nothing at all, and the verdict falls back to the
/// ownership answer rather than to a zero-filled triple.
pub fn authority_dto(
    armed: bool,
    released: bool,
    change_at: Option<Instant>,
    frame_owner: Option<u8>,
    state_owner: Option<&str>,
    duty: Option<DutyEvidence>,
) -> AuthorityDto {
    let intent = control_intent(armed, released);
    AuthorityDto {
        armed,
        released,
        intent,
        last_change_age_ms: change_at.map(|at| at.elapsed().as_millis() as u64),
        effect_verdict: authority_effect_verdict(
            intent,
            change_at.is_some(),
            frame_owner,
            state_owner,
            duty,
        ),
    }
}

/// Assemble the object both engines project from the evidence they already hold.
///
/// This is the one fan-in from "the newest telemetry frame, the newest `st` line, the last frame
/// this host wrote and the command's write watermark" into [`authority_dto`]. `SerialLink` and
/// the debug control fixture call it with their own session fields, so the verdict cannot be fed
/// differently by the two engines — the ladder itself is [`authority_effect_verdict`] and has no
/// second copy here.
///
/// `latched` for the readback leg is the newest frame's own `oc_latched`, exactly the axis the
/// heartbeat ladder reads. A frame that has not arrived leaves `telemetry`/`state` `None` and the
/// verdict then rests on the channels that did speak, never on a zero-filled invented triple.
///
/// **Before this session has written its first command the ownership channels are withheld**
/// (`commanded == None`): byte 19 and `st own=` then describe the state before the host took
/// over, and calling that a contradiction would stick until a write that may never come. The
/// projection answers `unknown` — "not taken over yet" is not a disagreement.
pub(crate) fn projected_authority(
    armed: bool,
    released: bool,
    change_at: Option<Instant>,
    telemetry: Option<&TelemetryDto>,
    state: Option<&StateDto>,
    commanded: Option<CommandDto>,
    write_watermark: Option<u64>,
) -> AuthorityDto {
    // Before this session has written its first frame, byte 19 / `st own=` describe the state
    // BEFORE the host took over. Judging them against the operator's newly asserted belief would
    // call "has not taken over yet" a contradiction, and no frame is available to heal it. Until
    // a command exists, the ownership channels are therefore not evidence: the verdict is
    // `unknown` (silence is never consent) rather than `contradicted`.
    let (frame_owner, state_owner) = if commanded.is_some() {
        (
            telemetry.map(|frame| frame.owner),
            state.map(|line| line.owner.as_str()),
        )
    } else {
        (None, None)
    };
    authority_dto(
        armed,
        released,
        change_at,
        frame_owner,
        state_owner,
        duty_evidence_of(
            telemetry,
            telemetry.map(|frame| frame.oc_latched),
            commanded,
            write_watermark,
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        applied_duties_of, authority_dto, authority_effect_verdict, control_intent,
        frame_is_newer_than_write, owner_says_host_holds, projected_authority,
        state_owner_says_host_holds, AuthorityDto, ControlIntent, DutyEvidence, EffectVerdict,
        FAILSAFE_APPLIED_DUTIES, LATCHED_APPLIED_DUTIES,
    };
    use crate::dto::{CommandDto, TelemetryDto};
    use bypass_core::{TelemetryPacket, OWNER_FAILSAFE, OWNER_HOST, OWNER_IDLE};
    use std::time::{Duration, Instant};

    /// The four belief pairs, and the word each projects. `released` is the only input and it wins,
    /// so `armed` never changes the word — including the (false, false) desk nobody has touched,
    /// which reads `host_direct` because that is the link's status quo, not a claim an operator
    /// made.
    #[test]
    fn the_intent_word_is_released_talking_and_never_a_third_state() {
        for (armed, released, want) in [
            (false, false, ControlIntent::HostDirect),
            (true, false, ControlIntent::HostDirect),
            (false, true, ControlIntent::HandedOver),
            (true, true, ControlIntent::HandedOver),
        ] {
            assert_eq!(
                control_intent(armed, released),
                want,
                "intent for armed={armed} released={released}"
            );
        }
    }

    /// Byte 19 and the `st` token are each classified into "the host holds" / "it does not" / "I say
    /// nothing". The third arm is the one this test exists for: `3` and `255` are carried verbatim
    /// by `telemetry.owner` for the panel, and are refused as evidence here rather than rounded
    /// toward whichever belief an undefined byte would fit less badly.
    #[test]
    fn an_undefined_owner_is_refused_as_evidence_rather_than_rounded() {
        assert_eq!(owner_says_host_holds(1), Some(true), "OWNER_HOST");
        assert_eq!(owner_says_host_holds(0), Some(false), "OWNER_IDLE");
        assert_eq!(owner_says_host_holds(2), Some(false), "OWNER_FAILSAFE");
        for undefined in [3u8, 4, 7, 128, 255] {
            assert_eq!(
                owner_says_host_holds(undefined),
                None,
                "byte {undefined} is not a defined owner and is not evidence either way"
            );
        }
        assert_eq!(state_owner_says_host_holds("host"), Some(true));
        assert_eq!(state_owner_says_host_holds("idle"), Some(false));
        assert_eq!(state_owner_says_host_holds("fs"), Some(false));
        // `"?"` is the library's own word for a byte it cannot explain; anything else is text this
        // firmware's grammar cannot print. Neither may speak for the belief.
        for no_word in ["?", "", "host_", "HOST", "auto", "unknown"] {
            assert_eq!(
                state_owner_says_host_holds(no_word),
                None,
                "{no_word:?} is not one of the three state tokens"
            );
        }
    }

    /// Rule 1 of the verdict: no asserted belief, nothing to check. Fed the byte that contradicts
    /// the status quo most sharply, the answer is still `unknown` — because the question has not
    /// been asked, not because it was answered.
    #[test]
    fn a_verdict_needs_a_belief_before_it_needs_evidence() {
        for intent in [ControlIntent::HostDirect, ControlIntent::HandedOver] {
            assert_eq!(
                authority_effect_verdict(intent, false, Some(2), Some("fs"), None),
                EffectVerdict::Unknown,
                "an un-asserted belief was judged against the board anyway: {intent:?}"
            );
        }
    }

    /// The OWNERSHIP leg, per arm — and it is only that leg, because every call here passes
    /// `duty: None`, i.e. an engine that has decoded no frame yet. What this pins is the
    /// precedence: a contradiction outranks an agreement; agreement needs at least one USABLE
    /// observation; two observations that both refuse to speak (an undefined byte beside a `"?"`
    /// token) are silence, not consent; and a readback cannot rescue any of those three answers.
    #[test]
    fn the_verdict_weighs_the_two_ownership_channels_before_the_readback_at_all() {
        // Belief: the host holds. Byte 19 says host, `st` says host ⇒ both agree.
        assert_eq!(
            authority_effect_verdict(ControlIntent::HostDirect, true, Some(1), Some("host"), None),
            EffectVerdict::Matching
        );
        // One agrees, one contradicts ⇒ contradicted wins: an operator must not have to look for it.
        assert_eq!(
            authority_effect_verdict(ControlIntent::HostDirect, true, Some(1), Some("fs"), None),
            EffectVerdict::Contradicted
        );
        assert_eq!(
            authority_effect_verdict(ControlIntent::HostDirect, true, Some(2), Some("host"), None),
            EffectVerdict::Contradicted
        );
        // One channel missing, the other agreeing, is still an agreement over what arrived.
        assert_eq!(
            authority_effect_verdict(ControlIntent::HostDirect, true, Some(1), None, None),
            EffectVerdict::Matching
        );
        assert_eq!(
            authority_effect_verdict(ControlIntent::HostDirect, true, None, Some("host"), None),
            EffectVerdict::Matching
        );
        // Nothing arrived, and what arrived was undefined ⇒ unknown, in both belief directions.
        assert_eq!(
            authority_effect_verdict(ControlIntent::HostDirect, true, None, None, None),
            EffectVerdict::Unknown
        );
        assert_eq!(
            authority_effect_verdict(ControlIntent::HostDirect, true, Some(9), Some("?"), None),
            EffectVerdict::Unknown
        );
        // The hand-back direction, same three shapes.
        assert_eq!(
            authority_effect_verdict(ControlIntent::HandedOver, true, Some(2), Some("idle"), None),
            EffectVerdict::Matching
        );
        assert_eq!(
            authority_effect_verdict(ControlIntent::HandedOver, true, Some(1), Some("idle"), None),
            EffectVerdict::Contradicted
        );
        assert_eq!(
            authority_effect_verdict(ControlIntent::HandedOver, true, Some(9), None, None),
            EffectVerdict::Unknown
        );
    }

    /// A readback leg with the numbers a `host_direct` belief would meet: the host holds
    /// (`own=host`, byte 19 = 1), nothing is latched, and the frame IS newer than the write.
    fn duty(
        applied: (u8, u8, u8),
        commanded: Option<(u8, u8, u8)>,
        answered: bool,
    ) -> DutyEvidence {
        DutyEvidence {
            applied,
            commanded,
            answered,
            latched: Some(false),
        }
    }

    /// The alignment gate is the whole of rule 5, and it is strict: a frame whose number equals the
    /// watermark is the frame that was already the newest when the bytes left, so it cannot be the
    /// board's answer. `<=` here is the false-`contradicted` mutation, and this is the case that
    /// reddens if the strictness is loosened.
    #[test]
    fn a_frame_counts_as_an_answer_only_when_its_number_is_strictly_above_the_write_watermark() {
        assert!(
            !frame_is_newer_than_write(Some(100), 100),
            "the frame that preceded the write must not be read as the answer to it"
        );
        assert!(frame_is_newer_than_write(Some(100), 101));
        assert!(
            !frame_is_newer_than_write(Some(100), 99),
            "a counter that went backwards is not an answer either"
        );
        // `None` watermark = nothing had been received at the write, so every frame is newer.
        assert!(frame_is_newer_than_write(None, 1));
        assert!(
            !frame_is_newer_than_write(None, 0),
            "frame 0 is the library's `never received` value, not a frame"
        );
        // And through the verdict: the same applied triple that would be a clean match is `unknown`
        // while the frame predates the command — with the OWNER byte readable as `host`, so the
        // silence is provably the alignment arm and not an unread owner.
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HostDirect,
                true,
                Some(OWNER_HOST),
                Some("host"),
                Some(duty((50, 50, 25), Some((70, 50, 25)), false)),
            ),
            EffectVerdict::Unknown,
            "a command no received frame answers yet is neither a nod nor a contradiction"
        );
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HostDirect,
                true,
                Some(OWNER_HOST),
                Some("host"),
                Some(duty((50, 50, 25), Some((70, 50, 25)), true)),
            ),
            EffectVerdict::Contradicted,
            "the same bytes, now answered, are the disagreement this gate was holding back"
        );
    }

    /// Rule 6: exact integer equality per channel, and nothing coarser. Both sides are integer
    /// percents, so a 1-point gap is a real disagreement; a tolerance band would only hide drift.
    /// And the pumps are NOT collapsed into one verdict even though they share one feed-forward
    /// component upstream — the frame reports each driver, so each driver is judged.
    #[test]
    fn the_readback_is_compared_exactly_and_per_channel_never_collapsed() {
        let host = Some(OWNER_HOST);
        // Agreement on all three.
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HostDirect,
                true,
                host,
                Some("host"),
                Some(duty((50, 40, 30), Some((50, 40, 30)), true)),
            ),
            EffectVerdict::Matching
        );
        // One point on pump B only — A and the fan both agree, which is exactly the collapse a
        // shared feed-forward term would be tempted to paper over.
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HostDirect,
                true,
                host,
                Some("host"),
                Some(duty((50, 41, 30), Some((50, 40, 30)), true)),
            ),
            EffectVerdict::Contradicted,
            "a 1-point gap between two integers is a disagreement, not noise"
        );
        // Pump A agrees while pump B is wrong: the verdict is still contradicted.
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HostDirect,
                true,
                host,
                Some("host"),
                Some(duty((50, 0, 30), Some((50, 90, 30)), true)),
            ),
            EffectVerdict::Contradicted
        );
        // `0/0/0` commanded against `0/0/0` applied is agreement, and is NOT the same fact as "no
        // frame at all" (`duty: None`), which falls back to the ownership answer.
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HostDirect,
                true,
                host,
                Some("host"),
                Some(duty((0, 0, 0), Some((0, 0, 0)), true)),
            ),
            EffectVerdict::Matching
        );
    }

    /// Rule 7's two exemptions, in the shapes the board can actually be in, and the near-misses that
    /// must NOT be excused. Both arms reuse the distinction the crate already draws — the ownership
    /// channels for failsafe, the `Option<bool>` latch axis for the trip — and each demands the
    /// LEVEL as well as the claim.
    #[test]
    fn a_board_running_its_own_level_is_explained_rather_than_called_a_contradiction() {
        // Failsafe: a handed-over intent (ownership agrees with `own=fs`) whose board is driving the
        // fallback set while the echo still says 100/0/100.
        let fs = DutyEvidence {
            applied: FAILSAFE_APPLIED_DUTIES,
            commanded: Some((100, 0, 100)),
            answered: true,
            latched: Some(false),
        };
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HandedOver,
                true,
                Some(OWNER_FAILSAFE),
                Some("fs"),
                Some(fs)
            ),
            EffectVerdict::Matching,
            "the fallback level is the board's own doing, so the difference from the last command is \
             explained, not contradicted"
        );
        // Same ownership, same command, but the `fs` board is NOT at the fallback level: the claim
        // alone excuses nothing.
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HandedOver,
                true,
                Some(OWNER_FAILSAFE),
                Some("fs"),
                Some(DutyEvidence {
                    applied: (100, 0, 100),
                    commanded: Some((100, 0, 100)),
                    answered: true,
                    latched: Some(false),
                }),
            ),
            EffectVerdict::Matching,
            "applied == commanded needs no exemption at all; this arm is here to keep the next one \
             honest"
        );
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HandedOver,
                true,
                Some(OWNER_FAILSAFE),
                Some("fs"),
                Some(DutyEvidence {
                    applied: (60, 60, 60),
                    commanded: Some((100, 0, 100)),
                    answered: true,
                    latched: Some(false),
                }),
            ),
            EffectVerdict::Contradicted,
            "a board claiming `fs` while driving 60/60/60 is not running the level the fallback \
             explains"
        );
        // OCP-latched: the host still holds (`own=host`, so ownership agrees with a host-direct
        // belief), the latch is OBSERVED, and the drivers are at the trip's 0/0/0.
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HostDirect,
                true,
                Some(OWNER_HOST),
                Some("host"),
                Some(DutyEvidence {
                    applied: LATCHED_APPLIED_DUTIES,
                    commanded: Some((50, 50, 25)),
                    answered: true,
                    latched: Some(true),
                }),
            ),
            EffectVerdict::Matching,
            "a latched board IS refusing this host's duty command — and the latch rejection notice \
             is what says so, not this cell"
        );
        // An UNREAD latch (`None`) is not `Some(false)`: it explains nothing.
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HostDirect,
                true,
                Some(OWNER_HOST),
                Some("host"),
                Some(DutyEvidence {
                    applied: (0, 0, 0),
                    commanded: Some((50, 50, 25)),
                    answered: true,
                    latched: None,
                }),
            ),
            EffectVerdict::Contradicted
        );
        // A board reporting the latch while NOT at 0/0/0 is not excused either.
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HostDirect,
                true,
                Some(OWNER_HOST),
                Some("host"),
                Some(DutyEvidence {
                    applied: (50, 50, 25),
                    commanded: Some((0, 0, 0)),
                    answered: true,
                    latched: Some(true),
                }),
            ),
            EffectVerdict::Contradicted
        );
    }

    /// Rule 2 outranks the readback: an ownership contradiction is answered before bytes 20/21/22
    /// are consulted, so a `host_direct` belief beside an `fs` board stays `contradicted` for the
    /// SAME reason it was before the readback existed — the board holds the outputs — and the
    /// failsafe exemption never reaches it. This is the pin that the meaning of rule 2 did not
    /// move.
    #[test]
    fn an_ownership_contradiction_is_answered_before_the_readback_is_read() {
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HostDirect,
                true,
                Some(OWNER_FAILSAFE),
                Some("fs"),
                Some(DutyEvidence {
                    applied: FAILSAFE_APPLIED_DUTIES,
                    commanded: Some((50, 50, 25)),
                    answered: true,
                    latched: Some(false),
                }),
            ),
            EffectVerdict::Contradicted
        );
        // And silence about ownership outranks anything the readback could say: an undefined byte
        // and a `"?"` token, with a perfectly aligned agreeing frame beside them, are still
        // `unknown`.
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HostDirect,
                true,
                Some(9),
                Some("?"),
                Some(duty((50, 50, 25), Some((50, 50, 25)), true)),
            ),
            EffectVerdict::Unknown,
            "the readback is not a substitute for ownership evidence"
        );
    }

    /// Rule 4's two fallbacks, stated as causes rather than as gaps: no decoded frame (so no
    /// readback exists) and no command ever written (so no effect is owed) both leave the ownership
    /// answer standing, and neither is allowed to read the ABSENCE as zeros — `(0, 0, 0)` against an
    /// all-stop would nod at a board nobody has heard from. Each belief is fed the ownership
    /// evidence that AGREES with it, because rule 2 answers a disagreement before any of this is
    /// reached.
    #[test]
    fn an_absent_readback_leaves_the_ownership_answer_standing_rather_than_nodding_at_zeros() {
        for (intent, byte, token) in [
            (ControlIntent::HostDirect, OWNER_HOST, "host"),
            (ControlIntent::HandedOver, OWNER_FAILSAFE, "fs"),
        ] {
            // No frame: `duty: None`.
            assert_eq!(
                authority_effect_verdict(intent, true, Some(byte), Some(token), None),
                EffectVerdict::Matching,
                "{intent:?} with a readable agreeing owner and no frame is the pre-readback shape"
            );
            // A frame, but this session never wrote a command: nothing to align, nothing owed.
            assert_eq!(
                authority_effect_verdict(
                    intent,
                    true,
                    Some(byte),
                    Some(token),
                    Some(duty((20, 20, 10), None, false)),
                ),
                EffectVerdict::Matching,
                "{intent:?} with no command in the session cannot be contradicted by its own absence"
            );
        }
    }

    /// An out-of-domain applied byte is REPORTED, never clamped, so the comparison sees 255 as 255.
    /// Clamping here to the stated 0..=100 domain would turn a 151-point disagreement into an
    /// agreement, which is the false-`matching` direction.
    #[test]
    fn an_out_of_domain_applied_byte_reaches_the_verdict_verbatim() {
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HostDirect,
                true,
                Some(OWNER_HOST),
                Some("host"),
                Some(duty((255, 40, 30), Some((100, 40, 30)), true)),
            ),
            EffectVerdict::Contradicted,
            "255 against 100 is a disagreement; clamping it to 100 would nod instead"
        );
        // And the exemption arms do not swallow it either: 255 is not the fallback level and not the
        // latch level, so a `fs` or latched board carrying it is still contradicted.
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HandedOver,
                true,
                Some(OWNER_FAILSAFE),
                Some("fs"),
                Some(DutyEvidence {
                    applied: (255, 255, 255),
                    commanded: Some((100, 0, 100)),
                    answered: true,
                    latched: Some(true),
                }),
            ),
            EffectVerdict::Contradicted
        );
        // The triple the verdict reads is the same triple `applied_duties_of` publishes, so the panel
        // and the cell cannot be looking at different numbers for one frame.
        let pkt = TelemetryPacket {
            owner: OWNER_HOST,
            applied_pump_a_duty: 255,
            applied_pump_b_duty: 40,
            applied_fan_duty: 30,
            ..TelemetryPacket::default()
        };
        let decoded = TelemetryPacket::decode(&pkt.encode()).expect("a current-length frame");
        assert_eq!(
            applied_duties_of(&decoded),
            (255, 40, 30),
            "the projection the verdict consumes is the published one"
        );
        assert_eq!(decoded.applied_duties_outside_domain().len(), 1);
    }

    /// The object as a whole: the booleans as held, the derived word, and the age — which is `null`
    /// while nobody has changed anything and a wall-clock count after the change. Never `0` for
    /// "never": a zero would read as "changed this instant".
    #[test]
    fn the_projected_object_carries_the_belief_the_age_and_the_verdict() {
        let untouched = authority_dto(false, false, None, Some(1), Some("host"), None);
        assert_eq!(
            untouched,
            AuthorityDto {
                armed: false,
                released: false,
                intent: ControlIntent::HostDirect,
                last_change_age_ms: None,
                // Byte 19 agrees with the status quo, and agreeing is still not a judgement about a
                // belief nobody asserted.
                effect_verdict: EffectVerdict::Unknown,
            }
        );

        let at = Instant::now();
        std::thread::sleep(Duration::from_millis(5));
        let held = authority_dto(true, false, Some(at), Some(1), Some("host"), None);
        assert!(held.armed);
        assert_eq!(held.intent, ControlIntent::HostDirect);
        // `None` would be the lie; `Some(0)` would be a claim about an instant nobody stamped.
        let age = held
            .last_change_age_ms
            .expect("a belief that was changed reports an age");
        assert!(
            age >= 4,
            "the age is this machine's wall clock, not the board's: {age} ms"
        );
        assert_eq!(held.effect_verdict, EffectVerdict::Matching);

        // The hand-back through the same object: the word moves, and the verdict now reads the board
        // against the hand-back instead of against the status quo.
        let back = authority_dto(true, true, Some(at), Some(1), Some("host"), None);
        assert_eq!(back.intent, ControlIntent::HandedOver);
        assert_eq!(back.effect_verdict, EffectVerdict::Contradicted);
    }

    /// The **mixed arm**, pinned as the window's existing behaviour and explicitly **not** as the
    /// correct answer: the 50 Hz byte 19 says the host holds the outputs, the applied readback is
    /// the commanded triple channel for channel, and the 1 Hz `st` token still carries the
    /// pre-takeover word (`idle`, or `fs` as the mock's criterion-1 window actually delivers it)
    /// until the next state line lands. Rule 2 reads that token as one contradicting ownership
    /// channel and answers `contradicted`.
    ///
    /// This is the owner's ruling: the verdict's meaning is **not** changed — this test pins the
    /// status quo, so that a later seat that does change the meaning has to come here and edit a
    /// named pin instead of silently moving the word. The window is bounded and self-healing: the
    /// token refreshes on its 1 Hz boundary, so the belated arm lasts at most one emission period
    /// plus one 50 ms poll and the verdict returns to `matching` on its own.
    #[test]
    fn the_belated_state_token_keeps_the_verdict_contradicted_until_the_next_state_period() {
        let duty = |applied: (u8, u8, u8), answered: bool| DutyEvidence {
            applied,
            commanded: Some((50, 50, 25)),
            answered,
            latched: Some(false),
        };
        // (a) The window's shape: byte 19 says host, the readback is exactly the command and it is
        // answered, and the stale token contradicts.
        for stale in ["idle", "fs"] {
            assert_eq!(
                authority_effect_verdict(
                    ControlIntent::HostDirect,
                    true,
                    Some(OWNER_HOST),
                    Some(stale),
                    Some(duty((50, 50, 25), true)),
                ),
                EffectVerdict::Contradicted,
                "the belated `st` token ({stale}) must keep the verdict contradicted; this is the \
                 status quo pinned, not a claim that it is the right word"
            );
        }
        // (b) The other side of the same boundary, so the pin cannot pass by refusing every token: an
        // undefined word and an absent token are no evidence, and the agreeing readback then answers
        // `matching`.
        for silent in [Some("?"), None] {
            assert_eq!(
                authority_effect_verdict(
                    ControlIntent::HostDirect,
                    true,
                    Some(OWNER_HOST),
                    silent,
                    Some(duty((50, 50, 25), true)),
                ),
                EffectVerdict::Matching,
                "a token that speaks no evidence ({silent:?}) must leave the verdict to the agreeing \
                 ownership channel and the matching readback"
            );
        }
        // (c) The same word is reachable through the readback leg alone, so this pin does not rest on
        // the token being the only cause of `contradicted`.
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HostDirect,
                true,
                Some(OWNER_HOST),
                Some("host"),
                Some(duty((40, 50, 25), true)),
            ),
            EffectVerdict::Contradicted,
            "a differing readback must contradict on its own — the token is not the pin's only leg"
        );
        // And rule 2 outranks the alignment gate: the stale token answers before "has the board
        // answered yet" is even consulted, so an unanswered write changes nothing here.
        assert_eq!(
            authority_effect_verdict(
                ControlIntent::HostDirect,
                true,
                Some(OWNER_HOST),
                Some("idle"),
                Some(duty((50, 50, 25), false)),
            ),
            EffectVerdict::Contradicted,
            "an unanswered write may not soften an ownership contradiction"
        );
    }

    /// A frame as this tick received it, with only the fields the verdict reads carrying meaning.
    fn telemetry(owner: u8, applied: (u8, u8, u8), frame_index: u64) -> TelemetryDto {
        TelemetryDto {
            frame_index,
            age_ms: 5,
            t_water_in_c: 25.0,
            t_water_out_c: 30.0,
            t_ambient_c: 22.0,
            delta_t_c: 5.0,
            rpm_pump_a: 0,
            rpm_pump_b: 0,
            rpm_fan: 0,
            flow_lpm: 0.0,
            current_ma: 0,
            adc_ok: true,
            aht_ok: true,
            ina_ok: true,
            oc_latched: false,
            sw_pump_a: true,
            sw_pump_b: false,
            sw_fan: false,
            status_flags: 0,
            owner,
            owner_name: "?",
            applied_pump_a_duty: applied.0,
            applied_pump_b_duty: applied.1,
            applied_fan_duty: applied.2,
        }
    }

    /// Before the first write of a session the board's owner bytes describe the state the host
    /// has not taken over yet. They must not be read as a contradiction: with no frame to heal
    /// it, `contradicted` would stick from the moment the operator asserts a belief. After one
    /// written command the same bytes ARE evidence, and agreement heals the verdict on its own.
    #[test]
    fn before_the_first_write_ownership_is_not_evidence_so_contradicted_cannot_stick() {
        let at = Instant::now();
        let idle = telemetry(OWNER_IDLE, (0, 0, 0), 5);
        let before = projected_authority(true, false, Some(at), Some(&idle), None, None, None);
        assert_eq!(
            before.effect_verdict,
            EffectVerdict::Unknown,
            "a board that has not been taken over yet was called a contradiction"
        );
        assert_eq!(before.intent, ControlIntent::HostDirect);

        let cmd = CommandDto {
            pump_a: 50,
            pump_b: 50,
            fan: 25,
            switches: 0x07,
            seq: 1,
            self_test: false,
        };
        let after = projected_authority(true, false, Some(at), Some(&idle), None, Some(cmd), Some(4));
        assert_eq!(
            after.effect_verdict,
            EffectVerdict::Contradicted,
            "once a command is written the idle owner is a real contradiction"
        );

        let host = telemetry(OWNER_HOST, (50, 50, 25), 6);
        let healed =
            projected_authority(true, false, Some(at), Some(&host), None, Some(cmd), Some(4));
        assert_eq!(
            healed.effect_verdict,
            EffectVerdict::Matching,
            "the verdict must heal on its own once the board agrees"
        );
    }
}
