//! Test-only re-encoder and the round-trip guards.
//!
//! The protocol has no client-to-peer message, so production code never writes a line. That does not
//! mean the decoder cannot be checked against the wire: these helpers re-emit a decoded frame in the
//! peer's own key order (`FrameCodec.cs`'s writer order) and the tests assert **byte equality** with the
//! line that was fed in. A field the decoder dropped, or a `self_report` flag it swallowed, breaks byte
//! equality instead of quietly surviving a structural assertion.

use crate::codec::{self, Decoded};
use crate::frames::{CodeSpace, Frame, Reading};
use crate::words;

pub fn render(frame: &Frame) -> String {
    match frame {
        Frame::Hello(hello) => {
            let mut out = String::new();
            out.push_str("{\"msg\":\"hello\"");
            out.push_str(&format!(",\"proto_gen\":{}", hello.proto_gen));
            out.push_str(&format!(",\"lib_version\":\"{}\"", hello.lib_version));
            out.push_str(&format!(",\"lib_version_basis\":\"{}\"", hello.lib_version_basis));
            out.push_str(&format!(",\"driver_installed\":{}", render_self_report(&hello.driver_installed)));
            out.push_str(&format!(",\"driver_loaded\":{}", render_self_report(&hello.driver_loaded)));
            out.push_str(&format!(",\"identity\":\"{}\"", hello.identity.as_str()));
            out.push_str(&format!(",\"transport_connected\":{}", hello.transport_connected));
            if let Some(probe) = &hello.probe {
                out.push_str(&format!(
                    ",\"ring0_probe\":{{\"outcome\":\"{}\"",
                    probe.outcome
                ));
                if let Some(code) = probe.code {
                    out.push_str(&format!(",\"code\":{code},\"code_space\":\"{}\"", probe.code_space.map(CodeSpace::as_str).unwrap_or("win32")));
                }
                out.push_str(&format!(
                    ",\"basis\":\"{}\",\"reported_by\":\"{}\",\"self_report\":true}}",
                    probe.provenance.basis, probe.provenance.reported_by
                ));
            }
            if let Some(presence) = &hello.presence {
                out.push_str(&format!(
                    ",\"driver_presence\":{{\"service\":\"{}\",\"store\":\"{}\",\"basis\":\"{}\",\"reported_by\":\"{}\",\"self_report\":true}}",
                    presence.service, presence.store, presence.provenance.basis, presence.provenance.reported_by
                ));
            }
            // Third on the library plane and **last on the line**, exactly where `FrameCodec.cs::WriteHello`
            // appends it. The arm was missing until P3-CLOSE-D: `codec::read_driver_version` decoded the
            // key into `Hello::driver_version` and `render` then dropped it, so the byte-equality guard
            // silently covered nine keys of this frame and not the tenth (the red is
            // `scratch/p3_cd_red_before_arm.txt`: three tests, each left side missing the whole object).
            // An absent cell writes nothing at all — "the peer never spoke it" is not `no_producer` and
            // not `""`, so no placeholder may appear here either.
            if let Some(version) = &hello.driver_version {
                out.push_str(",\"driver_version\":");
                out.push_str(&render_driver_version(version));
            }
            out.push('}');
            out
        }
        Frame::Sample(sample) => {
            let mut out = String::new();
            out.push_str(&format!(
                "{{\"msg\":\"sample\",\"seq\":{},\"update_seq\":{}",
                sample.seq, sample.update_seq
            ));
            if let Some(tick) = sample.tick_ms {
                out.push_str(&format!(",\"tick_ms\":{tick}"));
            }
            out.push_str(&format!(",\"planned_tick_ms\":{}", sample.planned_tick_ms));
            out.push_str(&format!(",\"status\":\"{}\"", sample.status.as_str()));
            if let Some(detail) = sample.detail {
                out.push_str(&format!(",\"detail\":\"{}\"", detail.as_str()));
            }
            out.push_str(",\"channels\":[");
            for (index, channel) in sample.channels.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&format!("{{\"id\":\"{}\",\"validity\":\"{}\"", channel.id, channel.reading.validity_word()));
                if let Reading::Measured { value, unit, from_update_seq } = &channel.reading {
                    out.push_str(&format!(",\"value\":{},\"unit\":\"{unit}\",\"from_update_seq\":{from_update_seq}", render_number(*value)));
                }
                out.push('}');
            }
            out.push_str("],\"absent_channels\":[");
            for (index, id) in sample.absent.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&format!("\"{id}\""));
            }
            out.push_str("]}");
            out
        }
        Frame::Bye(bye) => format!(
            "{{\"msg\":\"bye\",\"seq\":{},\"reason\":\"{}\"}}",
            bye.seq, bye.reason
        ),
        Frame::Error(error) => {
            let mut out = format!(
                "{{\"msg\":\"error\",\"seq\":{},\"status\":\"{}\",\"detail\":\"{}\",\"code\":{},\"code_space\":\"{}\"",
                error.seq,
                error.status.as_str(),
                error.detail.as_str(),
                error.code,
                error.code_space.as_str()
            );
            if let Some(diag_id) = &error.diag_id {
                out.push_str(&format!(",\"diag_id\":\"{diag_id}\""));
            }
            out.push('}');
            out
        }
        Frame::Diag(diag) => format!(
            "{{\"msg\":\"diag\",\"diag_id\":\"{}\",\"code\":{},\"code_space\":\"{}\",\"text\":\"{}\",\"emitted_once\":true}}",
            diag.diag_id, diag.code, diag.code_space.as_str(), diag.text
        ),
    }
}

fn render_self_report(report: &crate::frames::SelfReport) -> String {
    let mut out = format!("{{\"state\":\"{}\"", report.state);
    if let Some(value) = report.value {
        out.push_str(&format!(",\"value\":{value}"));
    }
    out.push_str(&format!(
        ",\"basis\":\"{}\",\"reported_by\":\"{}\",\"self_report\":{}}}",
        report.provenance.basis, report.provenance.reported_by, report.provenance.self_report
    ));
    out
}

/// The third library-plane cell, `driver_version`. Key order is `FrameCodec.cs::WriteDriverVersion`:
/// `state`, then the text **only when the peer gave one**, then `basis`, `reported_by`, `self_report`.
/// The `value` key is emitted from `asserted()`, so a `no_producer` cell writes no value at all and the
/// round trip cannot turn an absence into `""` — the fold every other seat has refused.
fn render_driver_version(version: &crate::frames::DriverVersionReport) -> String {
    let mut out = format!("{{\"state\":\"{}\"", version.state);
    if let Some(text) = version.asserted() {
        out.push_str(&format!(",\"value\":\"{text}\""));
    }
    out.push_str(&format!(
        ",\"basis\":\"{}\",\"reported_by\":\"{}\",\"self_report\":{}}}",
        version.provenance.basis, version.provenance.reported_by, version.provenance.self_report
    ));
    out
}

/// Integral readings print without a fractional part, which is what the peer's
/// `Utf8JsonWriter::WriteNumberValue(double)` does for a whole number (`0`, `25`), and the reason
/// `dto.rs` has its own `serialize_f32_like_json_rs`.
fn render_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// The measured `hello` of P3-S-1 §2.1, byte for byte, as the decoder's input.
pub const MEASURED_HELLO: &str = r#"{"msg":"hello","proto_gen":1,"lib_version":"0.9.4.0","lib_version_basis":"loaded_assembly_file_version","driver_installed":{"state":"no_producer","basis":"registry","reported_by":"PawnIo.IsInstalled","self_report":true},"driver_loaded":{"state":"no_producer","basis":"process_handle","reported_by":"PawnIo.IsLoaded","self_report":true},"identity":"unverified","transport_connected":true}"#;

/// The `hello` the **shipped** sidecar face writes on this machine today, byte for byte, captured by
/// `dotnet run --no-build -- hello` into `scratch/p3_cd_real_hello_facts.txt` (P3-CLOSE-D, 2026-10-18).
/// It is the frame P3-S-4b measured: LibreHardwareMonitorLib 0.9.6 answers two of the three library
/// cells, and this line carries **all three optional objects** in the peer's writer order —
/// `ring0_probe`, `driver_presence`, then `driver_version` last (`FrameCodec.cs::WriteHello`).
/// Nothing here is typed by hand: the line is what came off the peer, which is why it is the input that
/// can show a decoder-side gap the older fixture cannot (that fixture predates the third cell).
pub const MEASURED_HELLO_WITH_ALL_THREE_OPTIONALS: &str = r#"{"msg":"hello","proto_gen":1,"lib_version":"0.9.6.0","lib_version_basis":"loaded_assembly_file_version","driver_installed":{"state":"self_reported","value":true,"basis":"registry","reported_by":"PawnIo.IsInstalled","self_report":true},"driver_loaded":{"state":"no_producer","basis":"process_handle","reported_by":"PawnIo.IsLoaded","self_report":true},"identity":"unverified","transport_connected":true,"ring0_probe":{"outcome":"ring0_open_failed","code":5,"code_space":"win32","basis":"create_file_globalroot","reported_by":"sidecar.create_file","self_report":true},"driver_presence":{"service":"driver_service_present","store":"driver_store_present","basis":"service_key_and_driver_file","reported_by":"sidecar.registry_read","self_report":true},"driver_version":{"state":"self_reported","value":"2.1.0.0","basis":"installed_driver_image","reported_by":"PawnIo.Version","self_report":true}}"#;

/// The same face with `--no-facts`: the third library cell present, the two probe objects absent.
/// Captured into `scratch/p3_cd_real_hello_nofacts.txt` by the same run. This is the shape that keeps
/// "the peer never spoke this cell" separate from "the peer spoke it and had nothing".
pub const MEASURED_HELLO_DRIVER_VERSION_WITHOUT_PROBES: &str = r#"{"msg":"hello","proto_gen":1,"lib_version":"0.9.6.0","lib_version_basis":"loaded_assembly_file_version","driver_installed":{"state":"self_reported","value":true,"basis":"registry","reported_by":"PawnIo.IsInstalled","self_report":true},"driver_loaded":{"state":"no_producer","basis":"process_handle","reported_by":"PawnIo.IsLoaded","self_report":true},"identity":"unverified","transport_connected":true,"driver_version":{"state":"self_reported","value":"2.1.0.0","basis":"installed_driver_image","reported_by":"PawnIo.Version","self_report":true}}"#;

/// Decodes and re-encodes, requiring the bytes to come back identical.
pub fn round_trip(line: &str) -> Frame {
    let decoded = codec::decode_line(line);
    let frame = match decoded {
        Decoded::Frame(frame) => frame,
        Decoded::Refused(refusal) => panic!("refused {line}\nas {refusal:?}"),
        Decoded::UnknownGeneration { hello } => panic!("unknown generation {} for {line}", hello.proto_gen),
    };
    let re_encoded = render(&frame);
    assert_eq!(re_encoded, line, "re-encoding is not byte-identical");
    frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frames::{AvailabilityEvidence, SourceDetail, SourceStatus};
    use crate::winerror::{self, CallSite};

    // ---------------------------------------------------------------- the four states, round-tripped

    #[test]
    fn state_one_a_real_value_round_trips_with_its_update_bit() {
        let line = r#"{"msg":"sample","seq":7,"update_seq":7,"tick_ms":1002,"planned_tick_ms":1000,"status":"live","channels":[{"id":"cpu/power/0/0","validity":"measured","value":37.5,"unit":"w","from_update_seq":7}],"absent_channels":[]}"#;
        let frame = round_trip(line);
        let sample = match &frame { Frame::Sample(sample) => sample, other => panic!("{other:?}") };
        let reading = sample.reading("cpu/power/0/0").expect("the channel is here");
        assert_eq!(reading.value(), Some(37.5));
        assert_eq!(reading.unit(), Some("w"));
        assert_eq!(reading.from_update_seq(), Some(7), "the 'came out of a successful update' bit");
        assert_eq!(sample.tick_ms, Some(1002));
    }

    #[test]
    fn state_two_zero_is_a_measurement_and_never_reads_as_absence() {
        let line = r#"{"msg":"sample","seq":3,"update_seq":3,"planned_tick_ms":1000,"status":"live","channels":[{"id":"cpu/power/0/0","validity":"measured","value":0,"unit":"w","from_update_seq":3}],"absent_channels":[]}"#;
        let frame = round_trip(line);
        let sample = match &frame { Frame::Sample(sample) => sample, other => panic!("{other:?}") };
        let reading = sample.reading("cpu/power/0/0").expect("the channel is here");
        assert_eq!(reading.value(), Some(0.0), "0 survives as a value");
        assert_eq!(reading.validity_word(), "measured", "a zero does not recolour the state");
        assert!(matches!(reading, Reading::Measured { .. }));
        assert_eq!(sample.tick_ms, None, "the first reply of a session omits the interval entirely");
    }

    #[test]
    fn state_three_node_absent_is_a_different_node_from_a_silent_one() {
        // Whole node missing: the line has no `value` key anywhere, and the id is in `absent_channels`.
        let absent_line = r#"{"msg":"sample","seq":2,"update_seq":2,"planned_tick_ms":1000,"status":"live","channels":[],"absent_channels":["cpu/power/0/2"]}"#;
        let frame = round_trip(absent_line);
        let sample = match &frame { Frame::Sample(sample) => sample, other => panic!("{other:?}") };
        assert!(sample.is_node_absent("cpu/power/0/2"));
        assert_eq!(sample.reading("cpu/power/0/2"), None, "and there is no reading slot to reach");
        assert!(!absent_line.contains("\"value\""), "absence must not even name the key");
        assert!(!absent_line.contains("null"), "nor use null for it");

        // Node present and silent: a different sentence, with its own word.
        let silent_line = r#"{"msg":"sample","seq":4,"update_seq":4,"planned_tick_ms":1000,"status":"live","channels":[{"id":"cpu/temperature/0/1","validity":"node_no_value"}],"absent_channels":[]}"#;
        let frame = round_trip(silent_line);
        let sample = match &frame { Frame::Sample(sample) => sample, other => panic!("{other:?}") };
        let reading = sample.reading("cpu/temperature/0/1").expect("the node exists");
        assert_eq!(reading.value(), None, "no number is reachable, so none can be defaulted to 0");
        assert_eq!(reading.validity_word(), "node_no_value");
        assert!(!sample.is_node_absent("cpu/temperature/0/1"), "present-but-silent is not absent");
    }

    #[test]
    fn state_three_prime_unknown_state_is_not_merged_with_node_no_value() {
        let line = r#"{"msg":"sample","seq":5,"update_seq":5,"planned_tick_ms":1000,"status":"live","channels":[{"id":"cpu/core/0/0","validity":"unknown_state"}],"absent_channels":[]}"#;
        let frame = round_trip(line);
        let sample = match &frame { Frame::Sample(sample) => sample, other => panic!("{other:?}") };
        assert_eq!(sample.reading("cpu/core/0/0").expect("node").validity_word(), "unknown_state");
        assert_eq!(sample.reading("cpu/core/0/0").and_then(Reading::value), None);
    }

    #[test]
    fn state_four_unreachable_or_refused_round_trips_as_an_error_frame() {
        let line = r#"{"msg":"error","seq":9,"status":"transport","detail":"open_refused","code":5,"code_space":"win32","diag_id":"9-5"}"#;
        let frame = round_trip(line);
        let error = match &frame { Frame::Error(error) => error, other => panic!("{other:?}") };
        assert_eq!(error.status, SourceStatus::Transport);
        assert_eq!(error.detail, SourceDetail::OpenRefused);
        assert_eq!(error.code, 5);
        assert_eq!(error.code_space, CodeSpace::Win32);
        assert_eq!(error.diag_id.as_deref(), Some("9-5"));
        // And the same code from this process's own open lands in the local plane with the same word.
        let local = winerror::classify(5, CallSite::ClientOpen).expect("has a cell");
        assert_eq!(local.detail(), error.detail);
    }

    // ---------------------------------------------------------------- hello and the self-report plane

    #[test]
    fn the_measured_hello_line_decodes_and_re_encodes_byte_identically() {
        let frame = round_trip(MEASURED_HELLO);
        let hello = match &frame { Frame::Hello(hello) => hello, other => panic!("{other:?}") };
        assert_eq!(hello.proto_gen, 1);
        assert_eq!(hello.lib_version, "0.9.4.0");
        assert_eq!(hello.lib_version_basis, "loaded_assembly_file_version");
        assert!(hello.generation_is_known());
        assert_eq!(hello.identity, crate::frames::IdentityClaim::Unverified);
        assert!(hello.transport_connected);
        assert!(hello.probe.is_none(), "an untried probe writes no object at all");
        assert!(hello.presence.is_none());
    }

    #[test]
    fn no_producer_is_not_false_and_the_self_report_layer_survives_decoding() {
        let frame = round_trip(MEASURED_HELLO);
        let hello = match frame { Frame::Hello(hello) => hello, other => panic!("{other:?}") };
        for report in [&hello.driver_installed, &hello.driver_loaded] {
            assert_eq!(report.state, "no_producer");
            assert!(report.is_no_producer());
            assert_eq!(report.asserted(), None, "the absent value must not become Some(false)");
            // The "this is what the other end said" layer is still here after decoding.
            assert!(report.provenance.self_report, "the flag must not be swallowed by the decode");
            assert!(!report.provenance.basis.is_empty());
            assert!(!report.provenance.reported_by.is_empty());
        }
        assert_eq!(hello.driver_installed.provenance.reported_by, "PawnIo.IsInstalled");
        assert_eq!(hello.driver_loaded.provenance.basis, "process_handle");
    }

    #[test]
    fn a_self_report_claim_that_did_not_mark_itself_is_refused_not_admitted() {
        // Same line, one flag flipped to false. It must not decode, so `driver_missing` /
        // `not_permitted` cannot be reached from an unmarked assertion (ruling 12).
        let sneaky = MEASURED_HELLO.replace(
            "\"reported_by\":\"PawnIo.IsInstalled\",\"self_report\":true",
            "\"reported_by\":\"PawnIo.IsInstalled\",\"self_report\":false",
        );
        match codec::decode_line(&sneaky) {
            Decoded::Refused(refusal) => {
                assert_eq!(refusal.code, words::CODE_BAD_VALUE);
                assert_eq!(refusal.class, "bad_value");
                assert_eq!(refusal.field, "driver_installed.self_report");
            }
            other => panic!("an unmarked self-report must be refused, got {other:?}"),
        }
    }

    #[test]
    fn a_peer_that_says_driver_missing_says_it_as_a_peer_claim_only() {
        let line = r#"{"msg":"hello","proto_gen":1,"lib_version":"0.9.6.0","lib_version_basis":"loaded_assembly_file_version","driver_installed":{"state":"self_reported","value":false,"basis":"registry","reported_by":"PawnIo.IsInstalled","self_report":true},"driver_loaded":{"state":"self_reported","value":false,"basis":"process_handle","reported_by":"PawnIo.IsLoaded","self_report":true},"identity":"unverified","transport_connected":true}"#;
        let frame = round_trip(line);
        let hello = match frame { Frame::Hello(hello) => hello, other => panic!("{other:?}") };
        // `IsInstalled == false` is the one cell ruling 12 allows the word `driver_missing` to come
        // from, and it comes from the peer's assertion, never from a local code.
        let evidence = AvailabilityEvidence::PeerSelfReport {
            status: SourceStatus::DriverMissing,
            provenance: hello.driver_installed.provenance.clone(),
            reported_by_member: hello.driver_installed.provenance.reported_by.clone(),
        };
        assert_eq!(evidence.status(), SourceStatus::DriverMissing);
        assert!(!evidence.is_local_verdict());
        assert_eq!(
            evidence.peer_provenance(),
            Some(("registry", "PawnIo.IsInstalled", true)),
            "the claim still carries basis / reported_by / self_report after the round trip"
        );
        assert_eq!(hello.driver_installed.asserted(), Some(false), "a real false is a real reading");
    }

    #[test]
    fn not_permitted_needs_the_token_plane_and_a_local_code_cannot_supply_it() {
        // The only local producer of a permission-ish sentence is `open_refused`, and the peer's token
        // view is the only producer of `not_permitted`. This asserts the two paths do not meet.
        for site in CallSite::ALL {
            if let Some(fault) = winerror::classify(5, site) {
                let evidence = AvailabilityEvidence::LocallyObserved(fault);
                assert_ne!(evidence.status(), SourceStatus::NotPermitted, "{site:?}");
                assert!(evidence.is_local_verdict());
                assert_eq!(evidence.peer_provenance(), None, "a local verdict has no peer provenance");
            }
        }
        let peer = AvailabilityEvidence::PeerSelfReport {
            status: SourceStatus::NotPermitted,
            provenance: crate::frames::Provenance::from_wire(
                "token_view".to_string(),
                "TokenElevationWords".to_string(),
                true,
            )
            .expect("a marked self-report"),
            reported_by_member: "TokenElevationWords".to_string(),
        };
        assert_eq!(peer.status(), SourceStatus::NotPermitted);
        assert!(!peer.is_local_verdict());
    }

    // ---------------------------------------------------------------- the generation gate

    #[test]
    fn an_unknown_generation_is_named_and_the_triple_is_carried_out_unparsed() {
        let line = MEASURED_HELLO.replace("\"proto_gen\":1", "\"proto_gen\":7");
        match codec::decode_line(&line) {
            Decoded::UnknownGeneration { hello } => {
                assert_eq!(hello.proto_gen, 7, "the number the peer announced, unchanged");
                assert_eq!(hello.lib_version, "0.9.4.0");
                assert_eq!(hello.lib_version_basis, "loaded_assembly_file_version");
                assert!(!hello.generation_is_known());
                let evidence = AvailabilityEvidence::UnknownGeneration {
                    proto_gen: hello.proto_gen,
                    lib_version: hello.lib_version.clone(),
                    lib_version_basis: hello.lib_version_basis.clone(),
                };
                assert_eq!(evidence.status(), SourceStatus::Transport);
                assert_eq!(evidence.detail(), None, "no detail word claims a cause");
                assert!(!evidence.is_local_verdict(), "the peer spoke; we just could not read it");
            }
            other => panic!("generation 7 must not decode as a usable hello: {other:?}"),
        }
        // And it is not silently accepted as a frame either.
        assert!(!matches!(codec::decode_line(&line), Decoded::Frame(_)));
    }

    #[test]
    fn a_connection_that_worked_still_does_not_prove_identity() {
        // §8.1 item 1. The pinned identity table has one word, so `verified` is refused as an unpinned
        // word, and nothing in the decoded type can state an identity this client confirmed.
        let line = MEASURED_HELLO.replace("\"identity\":\"unverified\"", "\"identity\":\"verified\"");
        match codec::decode_line(&line) {
            Decoded::Refused(refusal) => {
                assert_eq!(refusal.code, words::CODE_BAD_WORD);
                assert_eq!(refusal.field, "identity");
            }
            other => panic!("a claimed identity has no producer and must be refused: {other:?}"),
        }
    }

    // ---------------------------------------------------------------- bye, diag, and the prose boundary

    #[test]
    fn bye_and_diag_round_trip_and_a_clean_close_borrows_no_failure_word() {
        round_trip(r#"{"msg":"bye","seq":12,"reason":"session_end"}"#);
        round_trip(r#"{"msg":"bye","seq":13,"reason":"operator_requested"}"#);
        round_trip(r#"{"msg":"diag","diag_id":"pipe-5","code":5,"code_space":"win32","text":"CreateFileW: Access is denied","emitted_once":true}"#);
        match codec::decode_line(r#"{"msg":"bye","seq":12,"reason":"session_end"}"#) {
            Decoded::Frame(Frame::Bye(bye)) => {
                assert!(words::is_pinned(&words::BYE_REASON_WORDS, Some(bye.reason.as_str())))
            }
            other => panic!("{other:?}"),
        }
        assert!(!matches!(
            codec::decode_line(r#"{"msg":"bye","seq":1,"reason":"peer_died"}"#),
            Decoded::Frame(_)
        ), "a failure word cannot be laundered into a bye reason");
    }

    #[test]
    fn verbatim_text_reaches_only_the_one_shot_frame_and_the_periodic_set_stays_clean() {
        // Ruling 2, on the client side: `diag` may carry text, and a periodic line carrying a banned
        // token is refused rather than scrubbed.
        let diag = r#"{"msg":"diag","diag_id":"d1","code":5,"code_space":"win32","text":"timestamp tauri pid","emitted_once":true}"#;
        round_trip(diag);
        let smuggled = r#"{"msg":"error","seq":1,"status":"transport","detail":"peer_absent","code":2,"code_space":"win32","diag_id":"timestamp"}"#;
        match codec::decode_line(smuggled) {
            Decoded::Refused(refusal) => {
                assert_eq!(refusal.code, words::CODE_BAD_WORD);
                assert_eq!(refusal.class, "bad_word");
                assert_eq!(refusal.field, "timestamp", "the hit itself names the offending token");
            }
            other => panic!("a banned token in a periodic line must be refused, got {other:?}"),
        }
    }

    #[test]
    fn an_inbound_periodic_line_is_rescanned_and_rejected_by_field() {
        // The peer re-scans inbound periodic lines (`FrameCodec.Decode`); this client does the same, so
        // the two ends refuse the same bytes.
        let smuggled = r#"{"msg":"sample","seq":1,"update_seq":1,"planned_tick_ms":1000,"status":"live","channels":[{"id":"cpu/mode/0/0","validity":"node_no_value"}],"absent_channels":[]}"#;
        match codec::decode_line(smuggled) {
            Decoded::Refused(refusal) => {
                assert_eq!(refusal.field, "mode", "the id text carried the banned token, not the frame");
                assert_eq!(refusal.code, words::CODE_BAD_WORD);
            }
            other => panic!("{other:?}"),
        }
    }

    // ---------------------------------------------------------------- the refusals, field by field

    #[test]
    fn missing_duplicate_and_unknown_refusals_match_the_peer_codes() {
        let cases: Vec<(&str, i64, &str, &str)> = vec![
            (r#"{"msg":"what"}"#, words::CODE_UNKNOWN_MSG, "unknown_msg", "msg"),
            (r#"{"proto_gen":1}"#, words::CODE_MISSING_FIELD, "missing_field", "msg"),
            (r#"{"msg":"bye","seq":1,"seq":2,"reason":"session_end"}"#, words::CODE_DUPLICATE_KEY, "duplicate_key", "seq"),
            (r#"{"msg":"bye","reason":"session_end"}"#, words::CODE_MISSING_FIELD, "missing_field", "seq"),
            (r#"{"msg":"bye","seq":1,"reason":"no_such_reason"}"#, words::CODE_BAD_WORD, "bad_word", "reason"),
            (r#"not json at all"#, words::CODE_BAD_VALUE, "bad_value", "line"),
            (r#"[]"#, words::CODE_BAD_VALUE, "bad_value", "root"),
            (r#"{"msg":"hello","proto_gen":1.5,"lib_version":"1","lib_version_basis":"no_version_fact","driver_installed":{"state":"no_producer","basis":"b","reported_by":"r","self_report":true},"driver_loaded":{"state":"no_producer","basis":"b","reported_by":"r","self_report":true},"identity":"unverified","transport_connected":true}"#,
                words::CODE_BAD_VALUE, "bad_value", "proto_gen"),
        ];
        for (line, code, class, field) in cases {
            match codec::decode_line(line) {
                Decoded::Refused(refusal) => assert_eq!(
                    (refusal.code, refusal.class, refusal.field.as_str()),
                    (code, class, field),
                    "for line {line}"
                ),
                other => panic!("line {line} should refuse as ({code},{class},{field}), got {other:?}"),
            }
        }
    }

    #[test]
    fn a_null_in_a_reading_slot_is_its_own_refusal_not_an_absence() {
        // The peer never sends null in these slots (p3-s1 §3: 全文件 JSON null 0 次), so "key present,
        // value null" is a protocol violation with its own code, never a way to spell absence.
        let line = r#"{"msg":"sample","seq":1,"update_seq":1,"planned_tick_ms":1000,"status":"live","channels":[{"id":"cpu/power/0/0","validity":"measured","value":null,"unit":"w","from_update_seq":1}],"absent_channels":[]}"#;
        match codec::decode_line(line) {
            Decoded::Refused(refusal) => {
                assert_eq!(refusal.code, words::CODE_NULL_IN_READING_SLOT);
                assert_eq!(refusal.class, "null_in_reading_slot");
                assert_eq!(refusal.field, "value");
            }
            other => panic!("a null reading slot must be refused by its own code, got {other:?}"),
        }
    }

    #[test]
    fn the_update_bit_and_the_silent_states_are_enforced_on_decode() {
        // `measured` requires from_update_seq to equal the frame's update_seq.
        let stale = r#"{"msg":"sample","seq":8,"update_seq":8,"planned_tick_ms":1000,"status":"live","channels":[{"id":"cpu/power/0/0","validity":"measured","value":1,"unit":"w","from_update_seq":7}],"absent_channels":[]}"#;
        match codec::decode_line(stale) {
            Decoded::Refused(refusal) => {
                assert_eq!(refusal.field, "from_update_seq");
                assert_eq!(refusal.code, words::CODE_BAD_VALUE);
            }
            other => panic!("{other:?}"),
        }
        // A silent state may not carry a value.
        let lying = r#"{"msg":"sample","seq":8,"update_seq":8,"planned_tick_ms":1000,"status":"live","channels":[{"id":"cpu/power/0/0","validity":"node_no_value","value":0,"unit":"w","from_update_seq":8}],"absent_channels":[]}"#;
        assert!(matches!(codec::decode_line(lying), Decoded::Refused(_)));
        // A non-live sample may not carry readings, and a live one may not come back empty-handed.
        for line in [
            r#"{"msg":"sample","seq":1,"update_seq":1,"planned_tick_ms":1000,"status":"transport","detail":"peer_busy","channels":[{"id":"a","validity":"node_no_value"}],"absent_channels":[]}"#,
            r#"{"msg":"sample","seq":1,"update_seq":1,"planned_tick_ms":1000,"status":"live","channels":[],"absent_channels":[]}"#,
        ] {
            assert!(
                matches!(codec::decode_line(line), Decoded::Refused(_)),
                "the four states are not free to mix: {line}"
            );
        }
    }

    #[test]
    fn an_unpinned_status_or_detail_word_is_refused_rather_than_defaulted() {
        let line = r#"{"msg":"sample","seq":1,"update_seq":1,"planned_tick_ms":1000,"status":"no_data","channels":[],"absent_channels":["a"]}"#;
        match codec::decode_line(line) {
            Decoded::Refused(refusal) => {
                assert_eq!(refusal.code, words::CODE_BAD_WORD);
                assert_eq!(refusal.field, "status");
            }
            other => panic!("the retired word `no_data` must not decode, got {other:?}"),
        }
        assert_eq!(SourceStatus::from_word("no_data"), None);
        assert_eq!(SourceStatus::from_word("cancelled"), None, "a prose-shaped token is not a status");
    }

    #[test]
    fn a_peer_status_word_is_carried_and_audited_without_being_rewritten() {
        // The sidecar's own §3 example frames code 5 with `not_permitted`. This client carries what the
        // peer said, and separately notices the framing cannot be supported by that code.
        let line = r#"{"msg":"error","seq":4,"status":"not_permitted","detail":"open_refused","code":5,"code_space":"win32"}"#;
        let frame = round_trip(line);
        let error = match frame { Frame::Error(error) => error, other => panic!("{other:?}") };
        let carried = AvailabilityEvidence::PeerSaidSo {
            status: error.status,
            detail: Some(error.detail),
            code: Some(error.code),
            code_space: Some(error.code_space),
        };
        assert_eq!(carried.status(), SourceStatus::NotPermitted, "carried, not corrected");
        assert!(!carried.is_local_verdict());
        assert_eq!(carried.detail(), Some(SourceDetail::OpenRefused));
        assert_eq!(
            winerror::audit_peer_fault(error.code, error.code_space, error.status, error.detail),
            Some(winerror::AuditNote::DeniedCodeCannotProveNotPermitted),
            "and the inconsistency is stated next to the carried words"
        );
    }

    #[test]
    fn sample_key_order_matches_the_registered_peer_order() {
        let line = r#"{"msg":"sample","seq":1,"update_seq":1,"planned_tick_ms":1000,"status":"live","channels":[],"absent_channels":["cpu/power/0/9"]}"#;
        let frame = round_trip(line);
        assert_eq!(render(&frame), line);
        // p3-s1 §7 item 2's key list, in order, as the decoder saw it.
        let parsed = crate::json::parse_one(line).expect("parses");
        let names: Vec<&str> = parsed.key_names();
        assert_eq!(names, vec!["msg", "seq", "update_seq", "planned_tick_ms", "status", "channels", "absent_channels"]);
    }

    #[test]
    fn hello_key_order_matches_the_registered_peer_order() {
        let frame = round_trip(MEASURED_HELLO);
        let parsed = crate::json::parse_one(MEASURED_HELLO).expect("parses");
        let names: Vec<&str> = parsed.key_names();
        assert_eq!(
            names,
            vec!["msg", "proto_gen", "lib_version", "lib_version_basis", "driver_installed", "driver_loaded", "identity", "transport_connected"]
        );
        // And with the two optional probe objects appended after it, the order the peer writes.
        let with_probe = format!(
            "{}",
            MEASURED_HELLO[..MEASURED_HELLO.len() - 1].to_string()
                + ",\"ring0_probe\":{\"outcome\":\"ring0_open_failed\",\"code\":5,\"code_space\":\"win32\",\"basis\":\"device_open\",\"reported_by\":\"CreateFileW\",\"self_report\":true}"
                + "}"
        );
        let round = round_trip(&with_probe);
        assert_eq!(render(&round), with_probe);
        let hello = match round { Frame::Hello(hello) => hello, other => panic!("{other:?}") };
        assert_eq!(hello.probe.expect("probe").code, Some(5));
        assert_eq!(frame.tag(), "hello");
    }

    // ------------------------------------------- P3-CLOSE-D: the third library cell on the real line

    #[test]
    fn the_real_hello_carrying_driver_version_round_trips_byte_identically() {
        // The guard this seat was dispatched for: the shipped peer writes `driver_version`, and
        // "decode then re-encode is byte-identical" is only a guard for a key `render` emits.
        let frame = round_trip(MEASURED_HELLO_WITH_ALL_THREE_OPTIONALS);
        let hello = match frame { Frame::Hello(hello) => hello, other => panic!("{other:?}") };
        assert_eq!(hello.lib_version, "0.9.6.0");
        assert_eq!(hello.driver_installed.asserted(), Some(true), "a real true is a real reading");
        assert_eq!(hello.driver_loaded.state, "no_producer");
        assert_eq!(hello.driver_loaded.asserted(), None, "and its absence is not a false");
        assert!(hello.probe.is_some() && hello.presence.is_some(), "the two probe objects are here");
        let version = hello.driver_version.expect("the peer spoke the third cell");
        assert_eq!(version.state, "self_reported");
        assert_eq!(version.asserted(), Some("2.1.0.0"), "the text survived, unreplaced");
        assert!(!version.is_no_producer());
        assert_eq!(
            (version.provenance.basis.as_str(), version.provenance.reported_by.as_str(), version.provenance.self_report),
            ("installed_driver_image", "PawnIo.Version", true),
            "the self-report layer survives the round trip, as ruling 12 requires"
        );
    }

    #[test]
    fn the_real_hello_key_order_is_the_peer_writer_order_with_driver_version_last() {
        let parsed = crate::json::parse_one(MEASURED_HELLO_WITH_ALL_THREE_OPTIONALS).expect("parses");
        let names: Vec<&str> = parsed.key_names();
        assert_eq!(
            names,
            vec![
                "msg", "proto_gen", "lib_version", "lib_version_basis", "driver_installed",
                "driver_loaded", "identity", "transport_connected", "ring0_probe", "driver_presence",
                "driver_version",
            ],
            "`FrameCodec.cs::WriteHello` appends the new cell last; a render that put it anywhere else \
             would break byte equality with every line the peer really writes"
        );
        let inner = crate::json::parse_one(r#"{"state":"self_reported","value":"2.1.0.0","basis":"installed_driver_image","reported_by":"PawnIo.Version","self_report":true}"#).expect("parses");
        let inner_names: Vec<&str> = inner.key_names();
        assert_eq!(
            inner_names,
            vec!["state", "value", "basis", "reported_by", "self_report"],
            "and the object's own key order is `WriteDriverVersion`'s"
        );
    }

    #[test]
    fn driver_version_present_while_both_probe_objects_are_absent_round_trips() {
        let frame = round_trip(MEASURED_HELLO_DRIVER_VERSION_WITHOUT_PROBES);
        let hello = match frame { Frame::Hello(hello) => hello, other => panic!("{other:?}") };
        assert!(hello.probe.is_none(), "an untried probe writes no object at all");
        assert!(hello.presence.is_none());
        assert_eq!(hello.driver_version.expect("cell").asserted(), Some("2.1.0.0"));
    }

    #[test]
    fn an_absent_driver_version_key_stays_absent_and_is_neither_no_producer_nor_empty_text() {
        // The P3-S-1 line has no such key. Three sentences must not collapse: absent, `no_producer`,
        // and `self_reported:""`. The last one the codec refuses outright (see the case below).
        assert!(!MEASURED_HELLO.contains("driver_version"), "the older fixture really predates the cell");
        let frame = round_trip(MEASURED_HELLO);
        let hello = match &frame { Frame::Hello(hello) => hello, other => panic!("{other:?}") };
        assert!(hello.driver_version.is_none(), "absent decodes to None, not to a report of any kind");
        assert_eq!(render(&frame), MEASURED_HELLO, "and a re-render does not invent the key");
    }

    #[test]
    fn a_no_producer_driver_version_round_trips_with_no_text_at_all() {
        let line = MEASURED_HELLO_DRIVER_VERSION_WITHOUT_PROBES.replace(
            "\"driver_version\":{\"state\":\"self_reported\",\"value\":\"2.1.0.0\",\"basis\":\"installed_driver_image\",\"reported_by\":\"PawnIo.Version\",\"self_report\":true}",
            "\"driver_version\":{\"state\":\"no_producer\",\"basis\":\"installed_driver_image\",\"reported_by\":\"PawnIo.Version\",\"self_report\":true}",
        );
        assert!(!line.contains("2.1.0.0"), "the substituted line names no version");
        let frame = round_trip(&line);
        let hello = match frame { Frame::Hello(hello) => hello, other => panic!("{other:?}") };
        let version = hello.driver_version.expect("the cell was spoken");
        assert!(version.is_no_producer());
        assert_eq!(version.asserted(), None, "`no_producer` is not \"\" and not a version this host guessed");
    }

    #[test]
    fn the_three_isomorphic_refusals_of_the_new_key_match_the_peer_writer_rules() {
        // `FrameCodec.cs::WriteDriverVersion` refuses to build three shapes, and `Provenance::from_wire`
        // refuses the unmarked fourth. The decoder must refuse exactly those, by name, so an inbound
        // line cannot assert more than an outbound one is allowed to.
        let cases: Vec<(DriverVersionShape, i64, &str, &str)> = vec![
            (DriverVersionShape::NoProducerWithText, words::CODE_BAD_VALUE, "bad_value", "driver_version.value"),
            (DriverVersionShape::SelfReportedWithoutText, words::CODE_MISSING_FIELD, "missing_field", "driver_version.value"),
            (DriverVersionShape::SelfReportedBlankText, words::CODE_MISSING_FIELD, "missing_field", "driver_version.value"),
            (DriverVersionShape::UnmarkedSelfReport, words::CODE_BAD_VALUE, "bad_value", "driver_version.self_report"),
            (DriverVersionShape::UnpinnedState, words::CODE_BAD_WORD, "bad_word", "driver_version.state"),
            (DriverVersionShape::NullText, words::CODE_NULL_IN_READING_SLOT, "null_in_reading_slot", "driver_version.value"),
        ];
        for (shape, code, class, field) in cases {
            let line = shape.build();
            match codec::decode_line(&line) {
                Decoded::Refused(refusal) => assert_eq!(
                    (refusal.code, refusal.class, refusal.field.as_str()),
                    (code, class, field),
                    "for line {line}"
                ),
                other => panic!("line {line} must refuse as ({code},{class},{field}), got {other:?}"),
            }
        }
    }

    /// The six refused shapes of the `driver_version` object, written as substitutions of the real
    /// measured line so only the one cell differs from a frame the peer actually sends.
    enum DriverVersionShape {
        NoProducerWithText,
        SelfReportedWithoutText,
        SelfReportedBlankText,
        UnmarkedSelfReport,
        UnpinnedState,
        NullText,
    }

    impl DriverVersionShape {
        fn build(&self) -> String {
            let real = "\"driver_version\":{\"state\":\"self_reported\",\"value\":\"2.1.0.0\",\"basis\":\"installed_driver_image\",\"reported_by\":\"PawnIo.Version\",\"self_report\":true}";
            let substituted = match self {
                DriverVersionShape::NoProducerWithText => "\"driver_version\":{\"state\":\"no_producer\",\"value\":\"2.1.0.0\",\"basis\":\"installed_driver_image\",\"reported_by\":\"PawnIo.Version\",\"self_report\":true}",
                DriverVersionShape::SelfReportedWithoutText => "\"driver_version\":{\"state\":\"self_reported\",\"basis\":\"installed_driver_image\",\"reported_by\":\"PawnIo.Version\",\"self_report\":true}",
                DriverVersionShape::SelfReportedBlankText => "\"driver_version\":{\"state\":\"self_reported\",\"value\":\"\",\"basis\":\"installed_driver_image\",\"reported_by\":\"PawnIo.Version\",\"self_report\":true}",
                DriverVersionShape::UnmarkedSelfReport => "\"driver_version\":{\"state\":\"self_reported\",\"value\":\"2.1.0.0\",\"basis\":\"installed_driver_image\",\"reported_by\":\"PawnIo.Version\",\"self_report\":false}",
                DriverVersionShape::UnpinnedState => "\"driver_version\":{\"state\":\"self-reported\",\"value\":\"2.1.0.0\",\"basis\":\"installed_driver_image\",\"reported_by\":\"PawnIo.Version\",\"self_report\":true}",
                DriverVersionShape::NullText => "\"driver_version\":{\"state\":\"self_reported\",\"value\":null,\"basis\":\"installed_driver_image\",\"reported_by\":\"PawnIo.Version\",\"self_report\":true}",
            };
            assert!(MEASURED_HELLO_DRIVER_VERSION_WITHOUT_PROBES.contains(real), "the fixture still holds the real cell");
            MEASURED_HELLO_DRIVER_VERSION_WITHOUT_PROBES.replace(real, substituted)
        }
    }
}
