//! The service-mode byte operations: `dissect`, `replay`, `inject_bad_ctrl`.
//!
//! Ported from the debug station's `bypass-gui/src/link.rs` (the dissect field table, the six
//! ordered replay gates and the three reason templates) and `bypass-gui/src/serial_link.rs`'s
//! three engine methods. 67 §5.1 puts them in M2's byte surface; this module is the policy half —
//! it owns no port, no clock and no session, so every rule below is a function of data and can be
//! pinned without a board.
//!
//! ## What is read-only and what writes
//!
//! `dissect` is the read half: it decodes ONE recorded byte unit and never sends, actuates or
//! reaches [`crate::command::validate`] / `apply` / `latch_clear`. `replay` and `inject_bad_ctrl`
//! are the two write calls this surface adds beside `apply`'s, and both are host-shaped: no
//! argument anywhere in this crate can carry frame bytes, duties, a `switches` byte or a seq into
//! them. `replay` re-sends one TX unit this host already recorded, through the SAME
//! `command::validate` the apply path runs; `inject_bad_ctrl` calls the library primitive that
//! builds the frame itself (duties 0/0/0, switches 0x00, byte 7 corrupted), so even a board that
//! wrongly accepted it would be told all-stop.
//!
//! ## One decoder, one length table
//!
//! Nothing here frames, resynchronises or sums an XOR of its own: the two fixed frames go through
//! the library's `ControlPacket::decode` / `TelemetryPacket::decode`, the variable-length debug
//! frame through the library's existing [`TelemetryFramer`], and the unit's two-byte label through
//! [`crate::snapshot::wire_tag`] (moved there in M2-1a because the wire projection needed it). The
//! single length rule — short / one frame plus a tail / more than one frame — is
//! [`ctrl_wholeness_why`] for the downlink and the two arms inside [`dissect_telem`] for the
//! uplink, so `dissect` and `replay` cannot disagree about what "one whole frame" means.
//!
//! ## Refusals are answers, not errors
//!
//! All three ops answer `Result<Value, String>` on the Tauri side (the frozen signatures). A
//! refusal of the engine is `{"error": "..."}` inside `Ok`, exactly as the debug station's
//! `json::err_json` rendered it, because the page distinguishes `ok:false`-style refusals from an
//! IPC rejection. The `Err` arm is reserved for the gate's own precondition — a fixture with no
//! port at all ([`crate::control::NO_SERIAL_IO_REFUSAL`]).

use serde::Serialize;
use serde_json::{json, Value};

use bypass_core::{
    ControlPacket, FramerItem, ProtocolError, TelemetryFramer, TelemetryPacket, CTRL_FRAME_LEN,
    DBG_MAXLINE, DBG_SYNC1, TELEM_FRAME_LEN, TELEM_SYNC0, WIRE_RING_CAPACITY,
};

use crate::command;
use crate::dto::CommandDto;
use crate::snapshot::wire_tag;

/// How this engine names its own transport inside a shared closed-link refusal. The debug station
/// carried a second noun (`mock 链接`) for its mock engine; rev2 has no second engine with a ring
/// (the fixture has no `SerialIo` at all), so the noun is a constant here — but it stays a
/// parameter of the templates so a text cannot silently drop the transport.
pub const SERIAL_TRANSPORT: &str = "串口";

// ---------------------------------------------------------------------------
// The read half: dissecting one recorded unit.
// ---------------------------------------------------------------------------

/// Why a recorded unit decoded to no fields. Each string names exactly one failure the spec
/// enumerates and never guesses at the value: the table only reports what the library decoder
/// actually distinguished. Kept as constants so the reason is written once and the strings are
/// auditable in one place. (Chinese, with no protocol-banned substring.)
///
/// None of these sentences quotes a byte count, and that is deliberate: the telemetry arms compare
/// against `TELEM_FRAME_LEN` as taken from the library (24 for this build), so a unit one byte over
/// the current frame is `WHY_LONGER`, a unit of at least two current frames is `WHY_MULTI`, and a
/// unit of the PREVIOUS generation's 21 bytes is `WHY_SHORTER` - reported, never truncated to fit.
/// The three boundaries are pinned by `telemetry_anatomy_tests`, not by prose.
pub const WHY_NO_SYNC: &str = "起始两字节既不是 A5 5A、也不是 5A A5 或 5A A6，无法认定帧类型";
pub const WHY_SHORTER: &str = "单元短于该帧类型的一帧，帧不完整";
pub const WHY_LONGER: &str = "单元长于一帧但不足两帧：一个整帧外加一段残字节";
pub const WHY_MULTI: &str = "单元内含不止一个完整帧，无法按单帧解剖";
pub const WHY_CHECKSUM: &str = "长度与帧类型相符，但异或校验不匹配";
pub const WHY_DBG_REJECTED: &str = "调试帧被拒：声明长度为 0 或超过上限，或异或校验不匹配";

/// One dissected field: the payload `dissect` returns per row. `gate` is `null` for a field the
/// protocol gives no validity bit — that asymmetry is emitted, never papered over with an invented
/// gate (the one renderer, serde, is what `an_ungated_dissect_field_renders_gate_as_null` pins).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldValue {
    pub k: String,
    pub v: String,
    pub gate: Option<String>,
}

/// The result of one read-only `dissect` request against a recorded wire unit. The engine fills
/// the byte-level view (`dir`/`tag`/`len`/`hex`) from the unit it fetched and calls
/// [`dissect_fields`] for the decoded view, so the table below is the only decoding path.
// The `Unsupported` arm is the honest word for an engine that has no unit store. Nothing in the
// shipped binary constructs it (rev2's fixture is refused at the gate with
// `NO_SERIAL_IO_REFUSAL`, because it has no `SerialIo` at all); it is kept so the reply mapping is
// total and a future engine cannot answer a ring question with an empty success. `dead_code` here
// masks nothing else: every other variant is built by `SerialIo`.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum DissectOutcome {
    /// The requested index is not in the retained ring: never recorded, overwritten, or there is
    /// no open session. A reason string, not an empty field list.
    Unknown(String),
    /// An engine that cannot dissect a byte unit because nothing bound a unit store. Renders
    /// `{"error": ..}` like [`DissectOutcome::Unknown`]. In rev2 the fixture answers the gate's
    /// `NO_SERIAL_IO_REFUSAL` instead of reaching this variant; it is kept so an engine with a
    /// belief of "no ring" has a word for it rather than an empty answer.
    Unsupported(String),
    /// The unit exists and its bytes are reported. `why` is `Some` exactly when `fields` is empty
    /// and `None` when it is not — the invariant the response shape requires.
    Known {
        index: u64,
        ms: u64,
        dir: &'static str,
        tag: &'static str,
        len: usize,
        hex: String,
        fields: Vec<FieldValue>,
        why: Option<String>,
    },
}

/// One field with no validity gate (a control/debug field, or a telemetry reading the protocol
/// gives no validity bit for).
fn ungated(k: &str, v: String) -> FieldValue {
    FieldValue {
        k: k.to_string(),
        v,
        gate: None,
    }
}

/// One field that IS subject to a validity bit; `gate` names the bit, never invents one.
fn gated(k: &str, v: String, gate: &'static str) -> FieldValue {
    FieldValue {
        k: k.to_string(),
        v,
        gate: Some(gate.to_string()),
    }
}

/// Decode one recorded unit into protocol fields, classifying it by its leading two bytes
/// ([`wire_tag`]) — never by re-deriving the sync. Returns `(fields, why)` with the invariant that
/// `why` is present exactly when `fields` is empty. A unit that is not exactly one whole frame is
/// reported as such rather than partially decoded; that is the "do not guess" contract.
pub fn dissect_fields(bytes: &[u8]) -> (Vec<FieldValue>, Option<String>) {
    match wire_tag(bytes) {
        "ctrl" => dissect_ctrl(bytes),
        "telem" => dissect_telem(bytes),
        "dbg" => dissect_dbg(bytes),
        _ => (Vec::new(), Some(WHY_NO_SYNC.to_string())),
    }
}

/// Is this unit exactly one whole 8-byte control frame? `None` means yes; `Some` is the shared
/// reason the unit is not (short / one frame plus a tail / more than one frame).
///
/// Lifted out of [`dissect_ctrl`] so `replay` can gate on it and answer with the *identical*
/// sentence the dissect panel prints — one length table for the two ops that address a unit by
/// ordinal, so a refusal cannot drift between them.
fn ctrl_wholeness_why(len: usize) -> Option<&'static str> {
    if len < CTRL_FRAME_LEN {
        return Some(WHY_SHORTER);
    }
    if len > CTRL_FRAME_LEN {
        return Some(if len >= 2 * CTRL_FRAME_LEN {
            WHY_MULTI
        } else {
            WHY_LONGER
        });
    }
    None
}

/// Downlink: fixed 8-byte `ControlPacket`. Decoded only through the library's
/// [`ControlPacket::decode`], which also validates the XOR — so `xor_ok` is reported when the
/// frame reached us whole and correct, and a bad-checksum unit yields the checksum reason instead
/// of duties read off a byte table.
fn dissect_ctrl(bytes: &[u8]) -> (Vec<FieldValue>, Option<String>) {
    if let Some(why) = ctrl_wholeness_why(bytes.len()) {
        return (Vec::new(), Some(why.to_string()));
    }
    match ControlPacket::decode(bytes) {
        Ok(pkt) => (
            vec![
                ungated("pump_a", pkt.pump_a_duty.to_string()),
                ungated("pump_b", pkt.pump_b_duty.to_string()),
                ungated("fan", pkt.fan_duty.to_string()),
                ungated("switches", pkt.switches.to_string()),
                ungated("seq", pkt.seq.to_string()),
                ungated("xor_ok", "true".to_string()),
            ],
            None,
        ),
        Err(err) => (Vec::new(), Some(why_for_decode_error(&err))),
    }
}

/// Uplink: a fixed `TELEM_FRAME_LEN`-byte `TelemetryPacket`, the constant taken from the library and
/// never restated as a number here (`bypass_proto.h`'s `BYPASS_TELEM_FRAME_LEN` is what it mirrors).
/// Decoded only through the library's [`TelemetryPacket::decode`], which also validates the XOR over
/// the derived span, so a unit whose length is not exactly one frame is refused BEFORE any byte
/// table is read: `WHY_LONGER` and `WHY_MULTI` below are the two over-long arms and neither one
/// truncates.
fn dissect_telem(bytes: &[u8]) -> (Vec<FieldValue>, Option<String>) {
    if bytes.len() < TELEM_FRAME_LEN {
        return (Vec::new(), Some(WHY_SHORTER.to_string()));
    }
    if bytes.len() > TELEM_FRAME_LEN {
        let why = if bytes.len() >= 2 * TELEM_FRAME_LEN {
            WHY_MULTI
        } else {
            WHY_LONGER
        };
        return (Vec::new(), Some(why.to_string()));
    }
    match TelemetryPacket::decode(bytes) {
        Ok(pkt) => (telemetry_fields(&pkt), None),
        Err(err) => (Vec::new(), Some(why_for_decode_error(&err))),
    }
}

/// The telemetry field set in the tick payload's own order, minus `delta_t_c` and minus
/// `owner_name` (both derived, neither on the wire). `status_flags` and the `*_c`/`current_ma`
/// readings sit behind the gate the protocol names for them; the four speed/flow readings, `owner`
/// and the three `applied_*` readback bytes sit behind none — byte 19 is a fact about the board, and
/// bytes 20/21/22 are the board's own account of its driver, not measurements needing a sensor
/// validity bit, so no gate is invented for any of them.
///
/// The three `applied_*` entries are the point of the distinction an operator has to make from this
/// table: `switches`/`status_flags` bit3..5 and the downlink duty bytes are what the host ASKED FOR,
/// while `applied_pump_a_duty` / `applied_pump_b_duty` / `applied_fan_duty` are what the driver
/// actually RUNS. They can and do disagree — host-loss fallback 20/20/10 and the overcurrent trip
/// 0/0/0 are written by the board on paths no command triggers.
fn telemetry_fields(pkt: &TelemetryPacket) -> Vec<FieldValue> {
    vec![
        gated("t_water_in_c", pkt.water_in_c().to_string(), "adc_ok"),
        gated("t_water_out_c", pkt.water_out_c().to_string(), "adc_ok"),
        gated("t_ambient_c", pkt.ambient_c().to_string(), "aht_ok"),
        ungated("rpm_pump_a", pkt.rpm_pump_a.to_string()),
        ungated("rpm_pump_b", pkt.rpm_pump_b.to_string()),
        ungated("rpm_fan", pkt.rpm_fan.to_string()),
        ungated("flow_lpm", pkt.flow_rate_lpm().to_string()),
        gated("current_ma", pkt.current_ma.to_string(), "ina_ok"),
        ungated("status_flags", pkt.status_flags.to_string()),
        // Byte 19 as the raw number. An owner this host cannot name still dissects to the value
        // the board sent: nothing here maps 3 onto 0/1/2, and `owner_name()`'s `"?"` is
        // deliberately NOT on this list because it is not a wire field.
        ungated("owner", pkt.owner.to_string()),
        // Bytes 20/21/22, raw percent, in wire order, under the firmware's own names. Ungated on
        // purpose: there is no validity bit for them, and inventing one would read as a guarantee
        // the wire does not give. The percent domain is checked, not enforced — see
        // `TelemetryPacket::applied_duties_outside_domain`.
        ungated("applied_pump_a_duty", pkt.applied_pump_a_duty.to_string()),
        ungated("applied_pump_b_duty", pkt.applied_pump_b_duty.to_string()),
        ungated("applied_fan_duty", pkt.applied_fan_duty.to_string()),
    ]
}

/// Map the library's `ProtocolError` onto the matching reason string, so which failure happened is
/// reported exactly and never inferred from a byte offset.
fn why_for_decode_error(err: &ProtocolError) -> String {
    match err {
        ProtocolError::ChecksumMismatch { .. } => WHY_CHECKSUM.to_string(),
        ProtocolError::IncompleteFrame => WHY_SHORTER.to_string(),
        // Sync can never disagree with the `ctrl`/`telem` tag this path was reached under, but a
        // unit that opened on a sync pair and failed `decode`'s sync check is not this frame type:
        // say so rather than invent a frame boundary.
        ProtocolError::BadSync(..) => WHY_NO_SYNC.to_string(),
    }
}

/// Debug frame: `5A A6 | len | len ASCII | xor`, variable length, so there is no fixed-size
/// `decode` to call. This reuses the LIBRARY's single [`TelemetryFramer`] rather than adding a
/// third: the framer validates the XOR before yielding a `Debug` item, so reaching one means
/// `xor_ok`; a `Dropped` item is the reject reason; needing more bytes is the "shorter than a
/// frame" case. Whether the unit holds a second frame is decided by the frame's own exact length
/// (`3` header bytes + `dlen` + `1` XOR byte), never by `next_item().is_some()`: a trailing half
/// frame makes the framer answer `None`, which is not the same fact as "the unit was one frame".
/// Only a second WHOLE frame behind the first is `WHY_MULTI`; every other non-empty tail is
/// `WHY_LONGER`, the same one-frame-plus-tail verdict the fixed frames give. The text is carried
/// verbatim (`frame.text()` is untrimmed), so a trailing newline survives into the payload instead
/// of being silently stripped.
fn dissect_dbg(bytes: &[u8]) -> (Vec<FieldValue>, Option<String>) {
    let mut framer = TelemetryFramer::new();
    framer.push(bytes);
    match framer.next_item() {
        None => (Vec::new(), Some(WHY_SHORTER.to_string())),
        Some(FramerItem::Dropped) => (Vec::new(), Some(WHY_DBG_REJECTED.to_string())),
        Some(FramerItem::Debug(frame)) => {
            let total = dbg_frame_total(frame.len);
            let rest = &bytes[total..];
            if rest.is_empty() {
                (
                    vec![
                        ungated("declared_len", frame.len.to_string()),
                        ungated("xor_ok", "true".to_string()),
                        ungated("text", frame.text().to_string()),
                    ],
                    None,
                )
            } else if begins_whole_frame(rest) {
                // A second whole, checksum-valid frame follows: this unit is not one frame.
                (Vec::new(), Some(WHY_MULTI.to_string()))
            } else {
                // Trailing bytes, but not a second whole frame (a half frame included).
                (Vec::new(), Some(WHY_LONGER.to_string()))
            }
        }
        // A `5A A6` opener can only demux to a debug frame or a drop; a telemetry item here would
        // mean the framer's own sync handling regressed, so it is reported, not decoded as board
        // truth.
        Some(FramerItem::Telemetry(_)) => (Vec::new(), Some(WHY_DBG_REJECTED.to_string())),
    }
}

/// Exact on-wire length of one debug frame whose payload is `dlen` bytes: the three header bytes
/// (`5A A6` + `dlen`), the payload, and the one XOR byte. The only arithmetic site for the debug
/// frame shape, shared by the dissection and the trailing-frame test below.
fn dbg_frame_total(dlen: usize) -> usize {
    3 + dlen + 1
}

/// Does `rest` begin with exactly one whole, checksum-valid frame of any wire type?
///
/// Used only to separate "a second frame" ([`WHY_MULTI`]) from "bytes after the first frame"
/// ([`WHY_LONGER`]). The type comes from the leading two bytes ([`wire_tag`]), and wholeness comes
/// from that type's own length and its library decoder — so a complete header with a truncated
/// payload stays `WHY_LONGER`, and a frame whose XOR fails was not *decoded*, so it is a tail too.
fn begins_whole_frame(rest: &[u8]) -> bool {
    match wire_tag(rest) {
        "ctrl" => ControlPacket::decode(rest).is_ok(),
        "telem" => TelemetryPacket::decode(rest).is_ok(),
        "dbg" => begins_whole_debug_frame(rest),
        _ => false,
    }
}

/// Debug half of [`begins_whole_frame`]: `3` header bytes + `dlen` payload + one XOR, checked
/// against the same `dlen` domain the library framer enforces.
fn begins_whole_debug_frame(rest: &[u8]) -> bool {
    if rest.len() < 3 || rest[0] != TELEM_SYNC0 || rest[1] != DBG_SYNC1 {
        return false;
    }
    let dlen = rest[2] as usize;
    if dlen == 0 || dlen > DBG_MAXLINE {
        return false;
    }
    let total = dbg_frame_total(dlen);
    if rest.len() < total {
        return false;
    }
    let expected = rest[..total - 1].iter().fold(0u8, |acc, &byte| acc ^ byte);
    expected == rest[total - 1]
}

// ---------------------------------------------------------------------------
// The reply shapes (frozen key sets, ported from the debug station's `json.rs`).
// ---------------------------------------------------------------------------

/// The `dissect` reply: `{"ok":true,"op":"dissect","n","t","dir","tag","len","hex","fields":[..],
/// "why"}` on a hit, `{"error": ..}` on a miss. `fields[]` rows are `{"k","v","gate"}` with `gate`
/// `null` for a field the protocol gives no validity bit.
pub fn dissect_reply(outcome: &DissectOutcome) -> Value {
    match outcome {
        DissectOutcome::Unknown(reason) | DissectOutcome::Unsupported(reason) => {
            json!({ "error": reason })
        }
        DissectOutcome::Known {
            index,
            ms,
            dir,
            tag,
            len,
            hex,
            fields,
            why,
        } => json!({
            "ok": true,
            "op": "dissect",
            "n": index,
            "t": ms,
            "dir": dir,
            "tag": tag,
            "len": len,
            "hex": hex,
            "fields": fields,
            "why": why,
        }),
    }
}

/// The result of one `replay`: re-send ONE TX unit this host already recorded, or refuse.
///
/// [`ReplayOutcome::Refused`] is the gate path — it is produced before anything is written, so the
/// wire is unchanged. [`ReplayOutcome::Failed`] is the transport path — a write was attempted and
/// errored, and its text says so plainly rather than pretending nothing happened.
#[allow(dead_code)] // `Unsupported`: see `DissectOutcome`'s note.
#[derive(Debug, Clone)]
pub enum ReplayOutcome {
    /// [`replay_gates`] refused, **nothing written**. The reason string is that gate's own
    /// sentence; the gate list, its order and its wording all live in [`replay_gates`], not here.
    Refused(String),
    /// An engine that cannot replay a byte unit because it has no unit store. Renders
    /// `{"error": ..}` like [`ReplayOutcome::Refused`].
    Unsupported(String),
    /// The gate passed but the write failed; the bytes may or may not have reached the port, and
    /// the text says which of the two the operator has to check.
    Failed(String),
    /// Written through `send_control_flushed`, the same call `apply` makes, with a seq the engine
    /// allocated rather than the recorded one. `seq_then` is what the recorded unit carried,
    /// `seq_now` what went out — reporting both is the point of the op.
    Sent {
        index: u64,
        from_hex: String,
        sent_hex: String,
        seq_then: u8,
        seq_now: u8,
        detail: String,
    },
}

/// The `replay` reply: `{"ok":true,"op":"replay","n","from_hex","sent_hex","seq_then","seq_now",
/// "detail"}` only when a frame actually went out, `{"error": ..}` for every refusal.
///
/// `from_hex` is the recorded unit's bytes and `sent_hex` the bytes this host wrote: they differ
/// **by design**, because the engine stamps a fresh seq rather than reusing the recorded one, so
/// both are reported and neither is derived from the other.
pub fn replay_reply(outcome: &ReplayOutcome) -> Value {
    match outcome {
        ReplayOutcome::Refused(reason)
        | ReplayOutcome::Unsupported(reason)
        | ReplayOutcome::Failed(reason) => json!({ "error": reason }),
        ReplayOutcome::Sent {
            index,
            from_hex,
            sent_hex,
            seq_then,
            seq_now,
            detail,
        } => json!({
            "ok": true,
            "op": "replay",
            "n": index,
            "from_hex": from_hex,
            "sent_hex": sent_hex,
            "seq_then": seq_then,
            "seq_now": seq_now,
            "detail": detail,
        }),
    }
}

/// The result of one `inject_bad_ctrl`: the library's rejection probe went out, or it did not.
#[allow(dead_code)] // `Unsupported`: see `DissectOutcome`'s note.
#[derive(Debug, Clone)]
pub enum InjectOutcome {
    /// Nothing was written — the link is closed.
    Refused(String),
    /// An engine that cannot inject (no port at all). Renders `{"error": ..}` like
    /// [`InjectOutcome::Refused`].
    Unsupported(String),
    /// The probe reached the port but the library decoder did **not** classify it as a
    /// checksum-failed frame. That means the premise is false and the board may have accepted a
    /// real all-stop frame, so it is surfaced as an error, never as `{"ok":true}`.
    Failed(String),
    /// Written, and [`probe_checksum_report`] — the library's own decoder — confirms the only
    /// reason it fails is byte 7: `xor_correct` is what a valid frame would have carried (and must
    /// equal the `expected` the decoder derives), `xor_sent` what actually went out.
    Sent {
        sent_hex: String,
        seq: u8,
        xor_correct: u8,
        xor_sent: u8,
        detail: String,
    },
}

/// The `inject_bad_ctrl` reply: `{"ok":true,"op":"inject_bad_ctrl","sent_hex","seq","xor_correct",
/// "xor_sent","detail"}`, or `{"error": ..}`. `{"ok":true}` here also means the library decoder
/// confirmed the checksum reading (see [`probe_checksum_report`]), so any other verdict from the
/// decoder is an error object, never a success with a caveat.
pub fn inject_reply(outcome: &InjectOutcome) -> Value {
    match outcome {
        InjectOutcome::Refused(reason)
        | InjectOutcome::Unsupported(reason)
        | InjectOutcome::Failed(reason) => json!({ "error": reason }),
        InjectOutcome::Sent {
            sent_hex,
            seq,
            xor_correct,
            xor_sent,
            detail,
        } => json!({
            "ok": true,
            "op": "inject_bad_ctrl",
            "sent_hex": sent_hex,
            "seq": seq,
            "xor_correct": xor_correct,
            "xor_sent": xor_sent,
            "detail": detail,
        }),
    }
}

// ---------------------------------------------------------------------------
// The outbound half: the shared refusals and the six ordered replay gates.
//
// These two ops are the ONLY additions to the send surface, and both are host-shaped rather than
// caller-shaped: no argument anywhere in this crate can carry frame bytes, duties, a `switches`
// byte or a seq into either of them. Every refusal below is returned BEFORE any write, so a
// refused op leaves the wire exactly as it found it; the outcome types above carry a distinct
// variant for the case where a write was attempted and did not do what the op promised.
//
// `replay`'s refusals are one function: [`replay_gates`] takes the recorded unit, the link state
// and the latch as data and names the gate that refused, so the shipping engine runs the list in
// order with the sentences below, and [`replay_gate_tests`] can pin all six without a port. The
// closed-link sentences of both ops are shared the same way.
// ---------------------------------------------------------------------------

/// The refusal an addressed wire unit gets when it cannot be reached at all: never recorded, or
/// already overwritten in the transceiver's `WIRE_RING_CAPACITY`-deep ring.
///
/// `verb` only names the action the operator asked for (`"解剖"` / `"重放"`); the substance — not in
/// the retained window, and what that implies — is written once here and shared by `dissect` and
/// `replay`, so the two ops that address the same ring by ordinal cannot drift apart on the one
/// refusal they have in common.
pub fn wire_index_unavailable(verb: &str, index: u64) -> String {
    format!(
        "无法{verb}字节单元 #{index}：它不在保留窗口内（该序号尚未产生，或已被 {WIRE_RING_CAPACITY} 单元环覆盖）"
    )
}

/// Decode one recorded unit as exactly one whole control frame, through the LIBRARY's
/// [`ControlPacket::decode`] — the only decoder in this tree, which is also the one that checks the
/// XOR. `Err` is the same reason string `dissect` shows for the same unit (length / sync / XOR),
/// because both go through [`ctrl_wholeness_why`] and [`why_for_decode_error`]: `replay` therefore
/// cannot accept a unit the panel would call undecodable, and no second byte-offset table exists to
/// disagree with the first.
pub fn decode_whole_ctrl(bytes: &[u8]) -> Result<ControlPacket, String> {
    if let Some(why) = ctrl_wholeness_why(bytes.len()) {
        return Err(why.to_string());
    }
    ControlPacket::decode(bytes).map_err(|err| why_for_decode_error(&err))
}

/// The closed-link refusal of `replay` — gate 1 of [`replay_gates`], and the answer the engine gives
/// again if its handle disappears between the gates and the write.
///
/// `transport` names what the calling engine actually holds: `"串口"` for the serial link, which is
/// the only engine with a port in this crate. Everything else in the sentence — that there is no
/// handle to write through, and that nothing was buffered for later — is the same on any engine, so
/// it is written once here.
pub fn replay_link_closed_reason(transport: &str, index: u64) -> String {
    format!("无法重放字节单元 #{index}：{transport}未连接，本机没有可写出的句柄")
}

/// The closed-link refusal of `dissect` — the read-only twin of [`replay_link_closed_reason`]: same
/// shape, same engine-owned `transport` noun, and the honest reason (a session that never opened has
/// no units to look up, rather than no handle to write through).
pub fn dissect_link_closed_reason(transport: &str, index: u64) -> String {
    format!("无法解剖字节单元 #{index}：{transport}未连接，本次会话没有任何可查的字节单元")
}

/// The closed-link refusal of `inject_bad_ctrl` — that op's only gate, and the same
/// engine-noun-over-shared-sentence shape as [`replay_link_closed_reason`].
pub fn inject_link_closed_reason(transport: &str) -> String {
    format!("注入未执行：{transport}未连接，本机没有可写出的句柄。先 connect。")
}

/// The refusal a replay gets when the encode boundary itself rejected a frame the gates had already
/// let through: the allocated seq is spent either way, and saying so is the only thing that keeps the
/// next replay from looking like it inherited the number.
pub fn seq_spent_reason(reason: &str, seq_now: u8) -> String {
    format!("{reason}（序号 {seq_now} 已消耗，下一次重放会拿到更新的序号）")
}

/// What `inject_bad_ctrl` says when the frame it wrote was **not** classified as checksum-failed by
/// the library decoder — i.e. when the probe did not do what it promises, so the board may have
/// accepted a real all-stop frame.
pub fn probe_premise_false_reason(sent_hex: &str) -> String {
    format!(
        "异常：写出的帧没有被库解码器判成\"仅校验和不匹配\"（bytes={sent_hex})）\
         。这条注入没有必然制造出一次拒绝：如果板子接受了它，效果是一次 0/0/0 + switches=0x00 \
         的全停（也正好是唯一能清过流锁存的帧形）。请核对 wire 面板与 state.ocp，不要把这次操作当成一次成功的拒绝证明。"
    )
}

/// Which of the ordered `replay` refusals answered — one variant per gate, listed **in gate
/// order**, which is the property [`replay_gates`] exists to hold. A caller reacts to the variant
/// instead of re-reading the prose (the engine uses it to decide whether the refusal also belongs in
/// `link.error`), and a test can name the whole list without restating it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayGate {
    /// 1. No handle. Nothing is written, and nothing is buffered to send later.
    LinkClosed,
    /// 2. The addressed unit is not in the retained ring: never recorded, or already overwritten.
    UnitUnavailable,
    /// 3. The unit is not one this host wrote.
    NotTx,
    /// 4. The unit is not exactly one whole, checksum-valid control frame.
    NotWholeCtrlFrame,
    /// 5. [`crate::command::validate`] — the Apply gate — refused the decoded frame.
    Validate,
    /// 6. The board reports `oc_latched` and the frame is not all-stop.
    Latched,
}

impl ReplayGate {
    /// Does this refusal also belong in `link.error`, or only in the reply?
    ///
    /// Gates 5 and 6 are the two that name a frame the operator could otherwise believe was sent:
    /// the Apply gate refused it, or the board would throw it away. The four before them say "there
    /// was nothing here to replay", which the reply already states, so the engine must not raise a
    /// link error for them either.
    pub fn reports_link_error(self) -> bool {
        matches!(self, Self::Validate | Self::Latched)
    }
}

/// One recorded unit, as data: its direction flag and a borrow of its bytes. No client, no port, no
/// ring — the engine that owns the store reads the unit out of it and hands it over, which is what
/// lets the same gate list run against a transceiver's ring without a port in a test.
#[derive(Debug, Clone, Copy)]
pub struct ReplayUnit<'a> {
    /// `true` = this host wrote these bytes; `false` = they came back from the port.
    pub tx: bool,
    pub bytes: &'a [u8],
}

/// Verdict of [`replay_gates`].
#[derive(Debug, Clone)]
pub enum ReplayGateOutcome {
    /// Every gate passed. `recorded` is the frame the LIBRARY decoder read out of the unit, mapped by
    /// [`command::from_decoded`] and already accepted by `command::validate` — which is precisely
    /// what the caller re-encodes (with a seq of its own) and hands to its one write call. This
    /// variant is a value, never an effect: nothing has been sent when it arrives.
    Passed { recorded: CommandDto },
    /// Gate `gate` refused, `reason` being the operator-facing sentence for that gate alone.
    Refused { gate: ReplayGate, reason: String },
}

/// The six ordered refusals that stand between "replay this recorded control frame" and writing bytes
/// that can drive pumps and a fan — **one list, one implementation, no I/O**.
///
/// This is the gate list of the shipping path: `serial_link.rs::SerialIo::replay` calls it with data
/// read from its `BypassClient`, so reordering, dropping or weakening a gate is a change the
/// shipping engine makes and one test sees. Split out of the engine because the method it replaces
/// read the client inside gates 2 and 6 and was therefore unreachable from anywhere but a live port.
///
/// The order is the contract, and each gate answers with its own reason:
/// * 1 [`ReplayGate::LinkClosed`] — no handle, no write; answered before the ring is consulted at
///   all, so an index that is *also* unavailable reports the missing link (the operator has to
///   connect before there is a ring to address). `transport` words this for the engine.
/// * 2 [`ReplayGate::UnitUnavailable`] — the unit is gone. Shared message with `dissect`
///   ([`wire_index_unavailable`]), so the two ops that address one ring cannot tell this story
///   differently.
/// * 3 [`ReplayGate::NotTx`] — only bytes this host wrote are this host's instructions. An Rx unit
///   may be a telemetry frame the board sent; re-emitting it would put a fabricated downlink on the
///   wire. Direction decides, never content.
/// * 4 [`ReplayGate::NotWholeCtrlFrame`] — whole-frame control decode through [`decode_whole_ctrl`],
///   i.e. the library's one decoder, answering with the same length/sync/XOR reason the dissect panel
///   shows for this unit.
/// * 5 [`ReplayGate::Validate`] — THE APPLY GATE, not a reimplementation: reserved switch bits (the
///   library's `undefined_switch_bits`, mask `0xF0`) and the bit3 self-test rule are refused here
///   exactly as `apply` refuses them, including "bit3 smuggled in beside an actuator bit" and "a
///   self-test frame that is not all-stop". A recording is a history of what was written, not a proof
///   it was allowed, which is why this gate exists at all.
/// * 6 [`ReplayGate::Latched`] — a latched board rejects every frame that is not all-stop, so
///   replaying one would look like a write that did nothing. The all-stop test is
///   [`command::is_all_stop`], the same whole-byte predicate `latch_clear` uses — never
///   `sw & 0x07`, which would let the self-test frame `0/0/0 + 0x08` dismiss a real fault.
///
/// `latched` is an input rather than a read: the engine takes it from `get_telemetry()`'s
/// `is_oc_latched()`. That is a pure read that cannot move the port, and the caller may only write
/// after this returns [`ReplayGateOutcome::Passed`].
pub fn replay_gates(
    index: u64,
    link_open: bool,
    transport: &str,
    unit: Option<ReplayUnit<'_>>,
    latched: bool,
) -> ReplayGateOutcome {
    let refused = |gate, reason: String| ReplayGateOutcome::Refused { gate, reason };

    // 1. No handle, no write. Nothing is buffered to send later.
    if !link_open {
        return refused(
            ReplayGate::LinkClosed,
            replay_link_closed_reason(transport, index),
        );
    }

    // 2. The unit has to still be in the ring.
    let Some(unit) = unit else {
        return refused(ReplayGate::UnitUnavailable, wire_index_unavailable("重放", index));
    };

    // 3. Only bytes this host wrote are this host's instructions.
    if !unit.tx {
        return refused(
            ReplayGate::NotTx,
            "只能重放本机写出的帧；收到的字节不是本机指令".to_string(),
        );
    }

    // 4. Whole-frame control decode, through the library's one decoder.
    let packet = match decode_whole_ctrl(unit.bytes) {
        Ok(packet) => packet,
        Err(why) => return refused(ReplayGate::NotWholeCtrlFrame, why),
    };

    // 5. The APPLY GATE, not a reimplementation.
    let recorded = command::from_decoded(&packet);
    if let Err(reason) = command::validate(&recorded) {
        return refused(ReplayGate::Validate, reason);
    }

    // 6. A latched board rejects every frame that is not all-stop.
    if latched && !command::is_all_stop(&recorded) {
        return refused(
            ReplayGate::Latched,
            format!(
                "板子在过流锁存期间会拒绝非全停帧，重放不产生效果：该帧 switches=0x{:02X} 占空比 {}/{}/{}，\
                 不是整字节 0x00 的全停帧。先用 clear_latch 下发一次 0/0/0 + switches=0x00。",
                recorded.switches, recorded.pump_a, recorded.pump_b, recorded.fan
            ),
        );
    }

    ReplayGateOutcome::Passed { recorded }
}

/// Cross-check a frame the library's rejection probe just wrote, using the SAME
/// [`ControlPacket::decode`] the dissect panel runs — i.e. the one checksum implementation in the
/// tree, which is the host-side twin of the board's XOR test.
///
/// `Some((expected, actual))` means the decoder took the frame whole, with the right sync pair, and
/// refused it on the checksum alone: `expected` is the derived **"what byte 7 should have been"**,
/// computed by the library from bytes 0..6, and `actual` is the byte that went out. That is the proof
/// the operator needs — the corruption sits in exactly one byte, because bytes 0..6 hash to the
/// correct checksum. `None` means the decoder found some *other* fault (or none at all), so the
/// premise of the probe is false and the caller must say so instead of reporting a clean injection.
/// Nothing here computes an XOR: two numbers already produced by the library are compared.
pub fn probe_checksum_report(bytes: &[u8]) -> Option<(u8, u8)> {
    match ControlPacket::decode(bytes) {
        Err(ProtocolError::ChecksumMismatch { expected, actual }) => Some((expected, actual)),
        _ => None,
    }
}

/// The replay acknowledgement, built from the DTO the gates already validated so it can only restate
/// what was checked: which unit was read, what it carried, and that the seq was replaced.
pub fn replay_detail(index: u64, recorded: &CommandDto, seq_then: u8, seq_now: u8) -> String {
    let mut note = format!(
        "重放已写出（本机已把该帧写出串口，不代表板子已生效）：内容取自本机写出的单元 #{index}，\
         pump_a={} pump_b={} fan={} switches=0x{:02X} ({})，seq 由录制时的 {seq_then} 换成新分配的 {seq_now}\
         （不复用录制 seq）。\
         执行器有没有真动，只看 rpm_* 与 current_ma，以及 state 的 pa/pb/fn。",
        recorded.pump_a,
        recorded.pump_b,
        recorded.fan,
        recorded.switches,
        command::describe(recorded.switches),
    );
    if recorded.pump_a > 100 || recorded.pump_b > 100 || recorded.fan > 100 {
        // The same honest note `applied_detail` makes: the outbound bytes are NOT the recorded ones,
        // because `ControlPacket::new` applies the firmware's `min(100)` clamp.
        note.push_str(" · 录制帧里有占空比 >100，已由固件同款钳位压到 100：写出字节与 from_hex 在第 2..4 字节上不同");
    }
    if recorded.self_test {
        note.push_str(" · 这是一条自检帧（0/0/0 + 0x08）：它会让板子注入一次过流自检并锁存，解除锁存仍需整字节 0x00 的全停帧");
    }
    note
}

/// The `inject_bad_ctrl` acknowledgement: the derived comparison, stated as the two numbers the
/// library produced, so the operator can confirm the corruption is confined to the one checksum byte.
pub fn inject_detail(seq: u8, expected: u8, actual: u8) -> String {
    let flip = actual ^ expected;
    format!(
        "已写出一次必然被拒的控制帧：内容固定是占空比 0/0/0 + 整个 switches 字节 0x00，\
         seq={seq}（与其它发送同样消耗一个序号）。第 7 字节应为 0x{expected:02X}\
         （库解码器按字节 0..6 重算所得，与库回报的 xor_correct 相同），实际写出 0x{actual:02X}，\
         两者相差 0x{flip:02X}：被破坏的恰好只有这最后一个校验字节，前 7 个字节与合法全停帧逐字节相同。\
         板子应记一次 ctrl-XOR-fail 且不改变任何执行器；确认只看 rx_checksum_errors/固件打印与 state，\
         不要相信这条确认。"
    )
}

/// Lowercase, single-space separated hex with no `0x`, exactly `bytes.len()` values. One
/// implementation for the wire projection, the dissect reply and the two raw ops, so the same bytes
/// cannot be spelled two ways in one panel.
pub(crate) fn hex_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for (index, byte) in bytes.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[cfg(test)]
mod reply_shape_tests {
    use super::*;
    use serde_json::json;

    /// Every refusal is the one-key error object the page reads, and no success ever carries an
    /// `error` key. This is the half of "the error path is real" that can be stated without a port:
    /// an outcome that refuses cannot render as `ok`.
    #[test]
    fn a_refusal_is_the_one_key_error_object_and_never_an_ok_success() {
        let dissect = dissect_reply(&DissectOutcome::Unknown("gone".to_string()));
        assert_eq!(dissect, json!({ "error": "gone" }));
        assert!(
            dissect_reply(&DissectOutcome::Unsupported("no ring".to_string())).get("ok").is_none()
        );

        let replay = replay_reply(&ReplayOutcome::Failed("write died".to_string()));
        assert_eq!(replay, json!({ "error": "write died" }));
        assert!(replay_reply(&ReplayOutcome::Refused("closed".to_string())).get("ok").is_none());
        assert!(replay_reply(&ReplayOutcome::Unsupported("none".to_string())).get("ok").is_none());

        let inject = inject_reply(&InjectOutcome::Failed("premise false".to_string()));
        assert_eq!(inject, json!({ "error": "premise false" }));
        assert!(inject_reply(&InjectOutcome::Refused("closed".to_string())).get("ok").is_none());

        // And a success carries the frozen key set, not just `ok`.
        let sent = dissect_reply(&DissectOutcome::Known {
            index: 3,
            ms: 15,
            dir: "rx",
            tag: "telem",
            len: 24,
            hex: "5a a5".to_string(),
            fields: vec![ungated("owner", "1".to_string())],
            why: None,
        });
        let keys: Vec<&str> = sent
            .as_object()
            .expect("a dissect success is an object")
            .keys()
            .map(String::as_str)
            .collect();
        for key in ["ok", "op", "n", "t", "dir", "tag", "len", "hex", "fields", "why"] {
            assert!(keys.contains(&key), "the dissect reply lost `{key}`: {keys:?}");
        }
        assert_eq!(sent["why"], Value::Null, "a decoded unit has no `why`");
    }
}

#[cfg(test)]
mod replay_gate_tests {
    use super::{
        command, replay_gates, wire_tag, CommandDto, ControlPacket, ReplayGate, ReplayGateOutcome,
        ReplayUnit, CTRL_FRAME_LEN, WHY_SHORTER,
    };

    /// The noun the serial engine passes; only gate 1 varies with it.
    const TRANSPORT: &str = "串口";

    fn frame(pump_a: u8, pump_b: u8, fan: u8, switches: u8, seq: u8) -> [u8; CTRL_FRAME_LEN] {
        ControlPacket::new(pump_a, pump_b, fan, switches, seq).encode()
    }

    fn tx(bytes: &[u8]) -> Option<ReplayUnit<'_>> {
        Some(ReplayUnit { tx: true, bytes })
    }

    fn rx(bytes: &[u8]) -> Option<ReplayUnit<'_>> {
        Some(ReplayUnit { tx: false, bytes })
    }

    fn gate_of(outcome: &ReplayGateOutcome) -> ReplayGate {
        match outcome {
            ReplayGateOutcome::Refused { gate, .. } => *gate,
            ReplayGateOutcome::Passed { recorded } => {
                panic!("this case is built to be refused, but it passed: {recorded:?}")
            }
        }
    }

    fn reason_of(outcome: &ReplayGateOutcome) -> String {
        match outcome {
            ReplayGateOutcome::Refused { reason, .. } => reason.clone(),
            ReplayGateOutcome::Passed { recorded } => {
                panic!("this case is built to be refused, but it passed: {recorded:?}")
            }
        }
    }

    /// The one phrase each gate owns. Later gates' markers must be absent from an earlier refusal,
    /// which is what turns "six reasons" into "six reasons in this order".
    const MARKERS: [&str; 6] = [
        "未连接",
        "保留窗口",
        "只能重放本机写出的帧",
        WHY_SHORTER,
        "bit4..7 未定义",
        "过流锁存期间会拒绝非全停帧",
    ];

    /// The six cases, each carrying the faults of every gate after it.
    fn cases() -> Vec<(&'static str, ReplayGate)> {
        vec![
            ("link closed", ReplayGate::LinkClosed),
            ("unit evicted", ReplayGate::UnitUnavailable),
            ("unit is rx", ReplayGate::NotTx),
            ("unit is not one frame", ReplayGate::NotWholeCtrlFrame),
            ("apply gate", ReplayGate::Validate),
            ("board latched", ReplayGate::Latched),
        ]
    }

    fn run_case(n: usize) -> ReplayGateOutcome {
        // A frame with the reserved bit4 set (gate 5's fault) and a live duty (gate 6's fault), so
        // only the earlier gates can be the reason it is refused.
        let faulty = frame(60, 0, 45, 0x13, 5);
        let truncated: Vec<u8> = faulty[..CTRL_FRAME_LEN - 3].to_vec();
        let live = frame(60, 0, 45, 0x07, 6);
        match n {
            0 => replay_gates(11, false, TRANSPORT, rx(&faulty), true),
            1 => replay_gates(12, true, TRANSPORT, None, true),
            2 => replay_gates(13, true, TRANSPORT, rx(&faulty), true),
            3 => replay_gates(14, true, TRANSPORT, tx(&truncated), true),
            4 => replay_gates(15, true, TRANSPORT, tx(&faulty), true),
            5 => replay_gates(16, true, TRANSPORT, tx(&live), true),
            other => panic!("no case {other}"),
        }
    }

    #[test]
    fn the_six_replay_gates_refuse_in_order_each_with_its_own_reason() {
        let expected = [
            ReplayGate::LinkClosed,
            ReplayGate::UnitUnavailable,
            ReplayGate::NotTx,
            ReplayGate::NotWholeCtrlFrame,
            ReplayGate::Validate,
            ReplayGate::Latched,
        ];
        let outcomes: Vec<ReplayGateOutcome> = (0..6).map(run_case).collect();
        let got: Vec<ReplayGate> = outcomes.iter().map(gate_of).collect();
        let listed: Vec<ReplayGate> = cases().into_iter().map(|(_, gate)| gate).collect();

        // The list, in order, and identical to the variant order of `ReplayGate` itself.
        assert_eq!(got, expected.to_vec(), "a gate moved or disappeared");
        assert_eq!(got, listed, "the case table and the enum disagree about the gate order");

        let reasons: Vec<String> = outcomes.iter().map(reason_of).collect();
        let unique: std::collections::HashSet<&String> = reasons.iter().collect();
        assert_eq!(
            unique.len(),
            reasons.len(),
            "two gates share one reason, so the operator cannot tell them apart: {reasons:?}"
        );
        for (n, reason) in reasons.iter().enumerate() {
            assert!(
                reason.contains(MARKERS[n]),
                "gate {} must say what it counted on ({:?}): {reason}",
                n + 1,
                MARKERS[n]
            );
            // Ordering, stated as prose: an earlier gate must not borrow a later gate's sentence,
            // because the later one has not been reached yet.
            for (later, marker) in MARKERS[n + 1..].iter().enumerate() {
                assert!(
                    !reason.contains(marker),
                    "gate {} spoke gate {}'s reason, so the order is not the one the operator reads: {reason}",
                    n + 1,
                    later + n + 2
                );
            }
        }

        // The two refusals that need an action from the operator name it.
        assert!(reasons[5].contains("clear_latch"), "the latch gate must point the way out: {}", reasons[5]);
        // Gate 2 is the message `dissect` gives for the same ring miss — one sentence, two ops.
        assert_eq!(reasons[1], super::wire_index_unavailable("重放", 12));
        // Gates 5 and 6 are the two that raise `link.error`; the four before them do not.
        for (n, gate) in got.iter().enumerate() {
            assert_eq!(
                gate.reports_link_error(),
                n >= 4,
                "gate {} changed its error policy",
                n + 1
            );
        }
    }

    #[test]
    fn replay_gates_are_a_verdict_over_data_and_change_nothing() {
        // No `&mut`, no handle, no counter: every call below takes the same borrowed unit and the
        // same flags, so the only thing a verdict can depend on is the data it was handed.
        let unit = frame(35, 25, 15, 0x05, 77);
        let before = unit;

        let first = replay_gates(1, true, TRANSPORT, tx(&unit), false);
        let second = replay_gates(1, true, TRANSPORT, tx(&unit), false);
        match (&first, &second) {
            (
                ReplayGateOutcome::Passed { recorded: a },
                ReplayGateOutcome::Passed { recorded: b },
            ) => assert_eq!(format!("{a:?}"), format!("{b:?}"), "the same data gave two verdicts"),
            other => panic!("a legal frame on an unlatched board must pass: {other:?}"),
        }

        // Verdicts walked backwards match the same walk forwards: there is no session state, no
        // seq tally and no call counter behind this function.
        let mut forwards: Vec<ReplayGate> = Vec::new();
        for n in 0..6 {
            forwards.push(gate_of(&run_case(n)));
        }
        let mut backwards: Vec<ReplayGate> = Vec::new();
        for n in (0..6).rev() {
            let outcome = run_case(n);
            backwards.push(gate_of(&outcome));
        }
        backwards.reverse();
        assert_eq!(
            forwards, backwards,
            "the verdict depended on the order of the calls, i.e. on hidden state"
        );

        // The unit is input, not a buffer the gate list may rewrite.
        assert_eq!(before, unit, "replay_gates modified the bytes it was handed");
        // And a refusal never reaches the send: no gate below can be reported as passed.
        for n in 0..5 {
            assert!(matches!(run_case(n), ReplayGateOutcome::Refused { .. }));
        }
        assert!(unit[..2] == [0xA5, 0x5A], "the fixture is a downlink frame");
        assert_eq!(wire_tag(&unit), "ctrl");
    }

    #[test]
    fn a_frame_that_clears_every_gate_is_what_the_send_will_carry() {
        let recorded_unit = frame(35, 25, 15, 0x05, 77);
        let outcome = replay_gates(21, true, TRANSPORT, tx(&recorded_unit), false);
        let recorded = match outcome {
            ReplayGateOutcome::Passed { recorded } => recorded,
            other => panic!("a defined-bits frame on an unlatched board must pass: {other:?}"),
        };

        // The gate list's output is the decoder's reading of the unit — nothing added, nothing
        // renamed: duties, the whole switches byte and the recorded seq.
        assert_eq!(
            (
                recorded.pump_a,
                recorded.pump_b,
                recorded.fan,
                recorded.switches,
                recorded.seq,
                recorded.self_test
            ),
            (35, 25, 15, 0x05, 77, false)
        );

        // Exactly the two steps the engine takes after this returns: replace the seq, re-encode
        // through `command::to_packet`, write. Nothing else about the frame may change.
        let seq_now = 99;
        let outbound = CommandDto { seq: seq_now, ..recorded };
        let packet = command::to_packet(&outbound).expect("the gate already ran validate");
        let sent = packet.encode();
        assert_eq!(
            &sent[..6],
            &recorded_unit[..6],
            "a send must carry the gated frame, byte for byte, through the switches byte"
        );
        assert_eq!(sent[6], seq_now, "only the seq byte is replaced");
        assert_eq!(sent.len(), CTRL_FRAME_LEN);
        assert_eq!(wire_tag(&sent), "ctrl");
        // The acknowledgement is built from that same DTO, so a report cannot describe a frame other
        // than the one that left the port.
        let detail = super::replay_detail(21, &recorded, recorded_unit[6], seq_now);
        assert!(
            detail.contains("pump_a=35") && detail.contains("switches=0x05"),
            "{detail}"
        );
    }

    #[test]
    fn the_latch_gate_judges_the_whole_switches_byte_not_a_mask() {
        // `0/0/0 + 0x08` satisfies `switches & 0x07 == 0` and clears `command::validate` (it IS the
        // self-test frame), so only the whole-byte all-stop predicate can keep it off a latched
        // board. This is the same predicate `latch_clear` uses, reached through the same gate.
        let self_test = frame(0, 0, 0, 0x08, 9);
        let outcome = replay_gates(31, true, TRANSPORT, tx(&self_test), true);
        assert_eq!(gate_of(&outcome), ReplayGate::Latched);
        let reason = reason_of(&outcome);
        assert!(reason.contains("不是整字节 0x00 的全停帧"), "{reason}");
        assert!(reason.contains("switches=0x08"), "{reason}");

        // The one frame shape a latched board accepts does pass, and passes for that reason only:
        // with the latch off it was never gate 6's business.
        let all_stop = frame(0, 0, 0, 0x00, 10);
        match replay_gates(32, true, TRANSPORT, tx(&all_stop), true) {
            ReplayGateOutcome::Passed { recorded } => {
                assert!(command::is_all_stop(&recorded), "the passed frame is the latch-clear shape")
            }
            other => panic!("an all-stop frame is the only frame a latched board accepts: {other:?}"),
        }
        assert!(matches!(
            replay_gates(33, true, TRANSPORT, tx(&all_stop), false),
            ReplayGateOutcome::Passed { .. }
        ));
        // A loaded frame is refused while latched and passes the moment the board is not — so gate 6
        // is the latch talking, and nothing else moved.
        let loaded = frame(0, 0, 45, 0x04, 11);
        assert_eq!(
            gate_of(&replay_gates(34, true, TRANSPORT, tx(&loaded), true)),
            ReplayGate::Latched
        );
        assert!(matches!(
            replay_gates(35, true, TRANSPORT, tx(&loaded), false),
            ReplayGateOutcome::Passed { .. }
        ));
    }

    /// The `CommandDto` the gate hands back is the one `command::to_packet` re-encodes, so the two
    /// modules must agree about the six keys. Kept here because the gate is where a recorded frame
    /// stops being bytes.
    #[test]
    fn the_gate_hands_back_the_decoders_reading_verbatim() {
        let unit = frame(10, 20, 30, 0x03, 4);
        let packet = ControlPacket::decode(&unit).expect("a fixture frame decodes");
        let recorded: CommandDto = command::from_decoded(&packet);
        assert_eq!(
            recorded,
            CommandDto { pump_a: 10, pump_b: 20, fan: 30, switches: 0x03, seq: 4, self_test: false }
        );
    }
}

// ---------------------------------------------------------------------------
// The uplink anatomy (bytes 20/21/22 of the current 24-byte frame) — read-only pins for
// `dissect_telem` / `telemetry_fields`. These are WIRE-LAYER pins: the operator-facing payload keys
// for the same three values are the `dto.rs` seat's job and are deliberately not created here; the
// `k` strings below are the dissect table's names for the frame bytes, pinned to the firmware's
// spelling because that is the only reason a reader can tell `applied_pump_a_duty` apart from the
// command that asked for 90 %.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod telemetry_anatomy_tests {
    use super::*;
    use bypass_core::protocol::{TELEM_CHECKSUM_INDEX, TELEM_DUTY_MAX_PERCENT};
    use bypass_core::{STATUS_AHT_OK, STATUS_INA_OK, SWITCH_HOST_MASK, OWNER_HOST};

    /// A frame whose three readback bytes are the host-loss fallback set (20/20/10) while the owner
    /// byte says the host is in charge. The disagreement is the point: no field here can be read off
    /// a command, and a table that could only show agreement would be an echo.
    fn readback_frame() -> TelemetryPacket {
        TelemetryPacket {
            t_water_in: 255,
            t_water_out: 285,
            t_ambient: 210,
            rpm_pump_a: 2400,
            rpm_pump_b: 2390,
            rpm_fan: 1200,
            flow_lpm: 190,
            current_ma: 900,
            status_flags: STATUS_AHT_OK | STATUS_INA_OK,
            owner: OWNER_HOST,
            applied_pump_a_duty: 20,
            applied_pump_b_duty: 20,
            applied_fan_duty: 10,
        }
    }

    /// The whole dissect key list, in byte order. A reordered field, a renamed field or a field
    /// dropped from `telemetry_fields` reddens here, which is what makes this table safe to read
    /// side by side with `bypass_proto.h`'s byte list.
    const DISSECT_KEY_ORDER: [&str; 13] = [
        "t_water_in_c",
        "t_water_out_c",
        "t_ambient_c",
        "rpm_pump_a",
        "rpm_pump_b",
        "rpm_fan",
        "flow_lpm",
        "current_ma",
        "status_flags",
        "owner",
        "applied_pump_a_duty",
        "applied_pump_b_duty",
        "applied_fan_duty",
    ];

    #[test]
    fn a_whole_frame_dissects_with_the_readback_bytes_last_and_ungated() {
        let pkt = readback_frame();
        let bytes = pkt.encode();
        assert_eq!(bytes.len(), TELEM_FRAME_LEN);

        let (fields, why) = dissect_fields(&bytes);
        assert!(why.is_none(), "a current-length frame must dissect: {why:?}");
        let keys: Vec<&str> = fields.iter().map(|f| f.k.as_str()).collect();
        assert_eq!(keys, DISSECT_KEY_ORDER.to_vec(), "the table IS the byte table");

        // The last three entries carry the frame's own bytes 20/21/22: a reader lining the hex row
        // up against the field row gets the same integers, in the same order.
        let tail = &fields[10..13];
        assert_eq!(tail[0].k, "applied_pump_a_duty");
        assert_eq!(tail[0].v, bytes[20].to_string());
        assert_eq!(tail[0].v, "20");
        assert_eq!(tail[1].k, "applied_pump_b_duty");
        assert_eq!(tail[1].v, bytes[21].to_string());
        assert_eq!(tail[2].k, "applied_fan_duty");
        assert_eq!(tail[2].v, bytes[22].to_string());
        assert_eq!(tail[2].v, "10");

        // No validity gate is invented for a readback: the protocol gives it none.
        for f in tail {
            assert!(f.gate.is_none(), "{} carries no validity bit", f.k);
        }

        // Applied is not commanded. The host that owns this board (owner = 1) asked for 90 %:
        // the two numbers must be able to disagree on this table or the table is lying.
        let commanded = ControlPacket::new(90, 90, 90, SWITCH_HOST_MASK, 3);
        assert_eq!(commanded.pump_a_duty, 90);
        assert_ne!(
            tail[0].v.parse::<u8>().unwrap(),
            commanded.pump_a_duty,
            "a dissect table that cannot show applied != commanded is an echo, not a readback"
        );
    }

    #[test]
    fn a_readback_above_the_wire_percent_domain_still_dissects_verbatim() {
        // The splice case `protocol.rs` pins: 165 is outside `TELEM_DUTY_MAX_PERCENT`, and the
        // anatomy surface shows the number rather than a tidy 100. Clamping here is exactly what
        // would turn a generation mismatch back into a plausible healthy board.
        let pkt = TelemetryPacket {
            applied_pump_a_duty: TELEM_DUTY_MAX_PERCENT + 1,
            applied_fan_duty: 165,
            ..readback_frame()
        };
        let (fields, why) = dissect_fields(&pkt.encode());
        assert!(why.is_none());
        assert_eq!(fields[10].v, "101");
        assert_eq!(fields[12].v, "165");
        assert_eq!(
            pkt.applied_duties_outside_domain().len(),
            2,
            "the out-of-domain judgement lives in the library reporter, not in this table"
        );
    }

    #[test]
    fn an_over_long_unit_is_reported_by_its_real_bound_and_never_truncated() {
        let bytes = readback_frame().encode();

        // One byte over the frame: a whole frame plus a stray byte, refused rather than sliced
        // down to one. `dissect_telem` checks `len > TELEM_FRAME_LEN` BEFORE it decodes.
        let mut over = bytes.to_vec();
        over.push(0x00);
        assert_eq!(over.len(), TELEM_FRAME_LEN + 1);
        let (fields, why) = dissect_fields(&over);
        assert!(fields.is_empty(), "an over-long unit yields no fields");
        assert_eq!(why.as_deref(), Some(WHY_LONGER));

        // The last unit that is still "one frame plus a tail" is two frames minus one byte.
        let mut almost = bytes.to_vec();
        almost.extend_from_slice(&bytes[..TELEM_FRAME_LEN - 1]);
        assert_eq!(almost.len(), 2 * TELEM_FRAME_LEN - 1);
        let (fields, why) = dissect_fields(&almost);
        assert!(fields.is_empty());
        assert_eq!(
            why.as_deref(),
            Some(WHY_LONGER),
            "the LONGER/MULTI boundary is 2 * TELEM_FRAME_LEN, derived, not a remembered number"
        );

        // Exactly two frames: MULTI. Still no fields, still no silent first-frame answer.
        let mut two = bytes.to_vec();
        two.extend_from_slice(&bytes);
        assert_eq!(two.len(), 2 * TELEM_FRAME_LEN);
        let (fields, why) = dissect_fields(&two);
        assert!(fields.is_empty());
        assert_eq!(why.as_deref(), Some(WHY_MULTI));

        // Shorter than one current frame — including the PREVIOUS generation's length: SHORTER.
        let (fields, why) = dissect_fields(&bytes[..TELEM_FRAME_LEN - 1]);
        assert!(fields.is_empty());
        assert_eq!(why.as_deref(), Some(WHY_SHORTER));
        let (fields, why) = dissect_fields(&bytes[..21]);
        assert!(fields.is_empty(), "a 21-byte unit is not a frame of this build");
        assert_eq!(why.as_deref(), Some(WHY_SHORTER));
    }

    #[test]
    fn the_anatomy_addresses_the_frame_by_derived_constants_only() {
        // Two guards against the round-6 class of bug: the checksum slot is by definition the last
        // byte, and the readback bytes are the three immediately before it. If the frame grows
        // again, `TELEM_CHECKSUM_INDEX` moves on its own and these assertions still hold; if anyone
        // writes a literal back into `protocol.rs`, the pins there redden first.
        assert_eq!(TELEM_CHECKSUM_INDEX, TELEM_FRAME_LEN - 1);
        assert_eq!(TELEM_CHECKSUM_INDEX, 23, "bypass_proto.h pins chksum at byte 23");
        let pkt = readback_frame();
        let bytes = pkt.encode();
        assert_eq!(
            bytes[TELEM_CHECKSUM_INDEX],
            bytes[0..TELEM_CHECKSUM_INDEX]
                .iter()
                .fold(0u8, |acc, &b| acc ^ b),
            "the checksum covers every byte before it, the three readback bytes included"
        );
        assert_eq!(bytes[TELEM_CHECKSUM_INDEX - 3], 20, "byte 20");
        assert_eq!(bytes[TELEM_CHECKSUM_INDEX - 2], 20, "byte 21");
        assert_eq!(bytes[TELEM_CHECKSUM_INDEX - 1], 10, "byte 22");
    }
}

// ---------------------------------------------------------------------------
// The debug-frame wholeness pins: one frame, one frame plus a half frame, two frames.
// `dissect_dbg` used to ask `next_item().is_some()`, which answers false for a trailing half
// frame and therefore called "one frame + tail" clean. These three cases are the audit finding.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod dbg_anatomy_tests {
    use super::*;

    /// One whole debug frame: `5A A6 | dlen | dlen bytes | xor`, with the XOR over everything
    /// before it — the same arithmetic the library framer validates.
    fn dbg_frame(text: &str) -> Vec<u8> {
        let payload = text.as_bytes();
        assert!(payload.len() <= DBG_MAXLINE, "the fixture text must fit one frame");
        let mut bytes = vec![TELEM_SYNC0, DBG_SYNC1, payload.len() as u8];
        bytes.extend_from_slice(payload);
        let xor = bytes.iter().fold(0u8, |acc, &byte| acc ^ byte);
        bytes.push(xor);
        bytes
    }

    /// Case 1: exactly one whole frame dissects to its three fields with no `why`. The exact
    /// length is `3 + dlen + 1`, so this also pins the arithmetic against the framer's own total.
    #[test]
    fn one_whole_debug_frame_dissects_without_a_why() {
        let bytes = dbg_frame("st own=host");
        assert_eq!(bytes.len(), dbg_frame_total(bytes[2] as usize));

        let (fields, why) = dissect_fields(&bytes);
        assert!(why.is_none(), "a whole frame must dissect: {why:?}");
        let keys: Vec<&str> = fields.iter().map(|field| field.k.as_str()).collect();
        assert_eq!(keys, ["declared_len", "xor_ok", "text"]);
        assert_eq!(fields[0].v, bytes[2].to_string());
        assert_eq!(fields[1].v, "true");
        assert_eq!(fields[2].v, "st own=host");
    }

    /// Case 2: one whole frame plus trailing bytes that are NOT a second whole frame. The framer's
    /// second `next_item()` answers `None` for a half frame, which is exactly what the old code
    /// mistook for "clean"; every tail here must be `WHY_LONGER`.
    #[test]
    fn a_whole_debug_frame_with_a_trailing_half_frame_is_longer_not_clean() {
        let whole = dbg_frame("one");
        let mut bad_xor = dbg_frame("two");
        *bad_xor.last_mut().expect("a debug frame has an XOR byte") ^= 0xFF;
        let tails: Vec<Vec<u8>> = vec![
            vec![TELEM_SYNC0],                                          // half a sync
            vec![TELEM_SYNC0, DBG_SYNC1],                               // header without dlen
            vec![TELEM_SYNC0, DBG_SYNC1, 9],                            // dlen with no payload
            vec![TELEM_SYNC0, DBG_SYNC1, 4, b'a', b'b'],                // payload shorter than dlen
            bad_xor,                                                    // full length, bad XOR
            vec![0xFF, 0x00],                                           // not a frame start at all
        ];
        for tail in tails {
            let mut unit = whole.clone();
            unit.extend_from_slice(&tail);
            let (fields, why) = dissect_fields(&unit);
            assert!(
                fields.is_empty(),
                "a one-frame-plus-tail unit yielded fields for tail {tail:02X?}"
            );
            assert_eq!(
                why.as_deref(),
                Some(WHY_LONGER),
                "tail {tail:02X?} must be one frame plus a tail, not clean and not MULTI"
            );
        }
    }

    /// Case 3: exactly two whole debug frames is `WHY_MULTI` — the one tail shape that is a second
    /// frame, decided by its own `dlen` and XOR, not by "the framer produced some item".
    #[test]
    fn two_whole_debug_frames_are_multi() {
        let mut unit = dbg_frame("one");
        unit.extend_from_slice(&dbg_frame("two"));
        let (fields, why) = dissect_fields(&unit);
        assert!(fields.is_empty(), "a multi-frame unit yielded fields");
        assert_eq!(why.as_deref(), Some(WHY_MULTI));

        // The boundary is wholeness, not the presence of a header: a second frame with one payload
        // byte missing is a tail, not a frame.
        let second = dbg_frame("three");
        let mut truncated = dbg_frame("one");
        truncated.extend_from_slice(&second[..second.len() - 1]);
        let (fields, why) = dissect_fields(&truncated);
        assert!(fields.is_empty());
        assert_eq!(why.as_deref(), Some(WHY_LONGER));
    }
}
