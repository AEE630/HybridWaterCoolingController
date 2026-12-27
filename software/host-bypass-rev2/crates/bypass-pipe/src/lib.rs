//! `bypass-pipe` — the Rust-side client of the LHM sidecar's NDJSON named pipe (round 3, seat
//! P3-R-1).
//!
//! Three jobs, and nothing else:
//! 1. **connect** through `std`, with the one kernel32 call `std` cannot express ([`pipe`]);
//! 2. **read the protocol** the peer actually writes, strictly, with refusals named by
//!    `(code, class, field)` ([`codec`], [`json`], [`words`], [`frames`]);
//! 3. **map win32 codes onto the closed status words** without inventing a judgement — in particular
//!    without ever deriving `not_permitted` or `driver_missing` from a code ([`winerror`]).
//!
//! Wiring this into the GUI is **not** this crate's job and not this seat's: `bypass-gui` does not
//! depend on it yet, and that dependency edge plus the `Hub::engine` lock discipline belong to
//! P3-R-2 (seat document §9).
//!
//! Two boundaries that are load-bearing for whoever wires it:
//! * **A connection is not an identity.** [`frames::IdentityClaim`] has one case. The handshake proves
//!   that something on the other end writes this protocol; the identity question is a kernel-side one
//!   (`GetNamedPipeServerProcessId`) that `std` does not expose and this crate does not fake
//!   (§8.1 item 1).
//! * **An absence is not a zero.** [`frames::Reading`] has no number to reach in its two silent states,
//!   [`frames::Sample::absent`] is where a whole missing node goes, JSON `null` in a reading slot is a
//!   refusal (`null_in_reading_slot`), and [`frames::Reading::value`] answers `None` instead of a
//!   default.
//!
//! Zero external dependencies, by measurement rather than by preference — see
//! `scratch/plan/p3-r-1-pipe-client-2026-10-18.md` §3 for the std probe that decided it.

pub mod codec;
pub mod frames;
pub mod json;
pub mod pipe;
pub mod winerror;
pub mod words;

#[cfg(test)]
mod roundtrip;

/// The end-to-end arm: connect to a live server, read frames, decode them.
///
/// `#[ignore]`d, so it is **not** part of the deterministic workspace gate. It is the shape the bench
/// runs are expected to use, and the seat document's §3 evidence came from running it against the
/// scratch harness (`scratch/p3_r1_pipe_server.ps1`), which publishes the same three pipe shapes the
/// std probe measured. Run one explicitly with:
/// `cargo test -p bypass-pipe --offline -- --ignored --nocapture live_session_over_a_real_pipe`
/// after starting a server whose name is in `BYPASS_PIPE_NAME`.
#[cfg(test)]
mod live_session {
    use crate::frames::Frame;
    use crate::pipe::{ConnectAttempt, Message, Pipe, DESIRED_ACCESS, PROBE_BUDGET, RECV_BUDGET, RETRY_PAUSE};

    #[test]
    #[ignore = "needs a live server on a name this process did not create; see the module doc"]
    fn live_session_over_a_real_pipe() {
        let name = std::env::var("BYPASS_PIPE_NAME")
            .expect("set BYPASS_PIPE_NAME to a pipe a server has created");
        let attempt = Pipe::connect(&name, PROBE_BUDGET, RETRY_PAUSE);
        let mut pipe = match attempt {
            ConnectAttempt::Connected(pipe) => pipe,
            other => panic!("connect failed: {other:?} (desired mask = 0x{DESIRED_ACCESS:08X})"),
        };
        println!("connected name={name} path={}", pipe.path);
        let mut frames = 0usize;
        loop {
            let message = pipe.next_message();
            match &message {
                Message::Frame(Frame::Hello(hello)) => {
                    frames += 1;
                    println!(
                        "hello gen={} lib={} basis={} identity={} installed({})={} loaded({})={} self_report={}",
                        hello.proto_gen,
                        hello.lib_version,
                        hello.lib_version_basis,
                        hello.identity.as_str(),
                        hello.driver_installed.provenance.reported_by,
                        hello.driver_installed.state,
                        hello.driver_loaded.provenance.reported_by,
                        hello.driver_loaded.state,
                        hello.driver_installed.provenance.self_report,
                    );
                }
                Message::Frame(frame) => {
                    frames += 1;
                    println!("frame tag={}", frame.tag());
                }
                Message::Ended => {
                    println!("peer ended the conversation after {frames} frame(s)");
                    break;
                }
                other => println!("non-frame message: {other:?}"),
            }
        }
        assert!(frames >= 1, "a live server that sent nothing is not evidence of anything");
        // The pump shape P3-R-2 is expected to use: connect on a worker thread, wait on a channel with
        // a deadline, never block the caller. One instance per server means a second connect here is
        // expected to answer 231, which is the point of printing rather than unwrapping it.
        match Pipe::connect(&name, std::time::Duration::ZERO, RETRY_PAUSE) {
            ConnectAttempt::Connected(second) => {
                if let Some(mut pump) = second.spawn_reader() {
                    println!("pump first event: {:?}", pump.recv(RECV_BUDGET));
                }
            }
            other => println!("second connect on the same instance: {other:?}"),
        }
    }
}

