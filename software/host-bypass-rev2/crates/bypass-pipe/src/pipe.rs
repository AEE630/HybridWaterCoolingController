//! The named-pipe connection layer, and the two things `std` cannot do for it.
//!
//! What `std` does here: builds and validates the `\\.\pipe\<name>` path, owns the handle as a
//! `std::fs::File` (so closing is not a manual `CloseHandle`), gives the raw win32 code back through
//! the return value of that same call (measured in `scratch/p3_r1_std_probe.txt`: 2, 5 and 231 all
//! arrive verbatim through `Error::raw_os_error()`), reads lines, and turns a dead peer into `Ok(0)`
//! rather than an error code.
//!
//! What `std` cannot do, measured in the same log:
//! * **ask for an individual access mask.** `OpenOptions` emits `GENERIC_READ` / `GENERIC_WRITE`, and
//!   the sidecar's shipped client-facing grant is `0x00100183` (P3-S-4c §3), which does not contain the
//!   `READ_CONTROL` / `FILE_READ_EA` bits a generic read expands to. Measured: std's open of that pipe
//!   is `raw=5`, while the same pipe opened with `0x00100183` answers the handshake (arms M3/M3b vs M4).
//!   The one `CreateFileW` declaration below is what closes that gap without adding a crate.
//! * **time a read out.** A `File` read blocks; `std::time::Instant` cannot interrupt it. So the read
//!   lives in its own thread ([`LinePump`]) and the deadline is `Receiver::recv_timeout` — which is
//!   also the shape that keeps a blocking jump out of the caller's lock (seat document §9).
//!
//! Budget numbers are **not** measured on a bench (seat document §8). What was measured is that a
//! failing open returns immediately (`waited_ms=0.0` for 5 and 231; 81 attempts in 12.0 s at a 150 ms
//! pause), so a budget is a choice about *pausing*, not about syscall cost. The only relation mainline's
//! two timeout constants can support is 探活预算 > 取数预算, and that relation is the build gate here.

use std::ffi::c_void;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::os::windows::io::FromRawHandle;
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::codec::{self, Refusal};
use crate::frames::{Frame, Hello, SourceDetail, SourceStatus};
use crate::winerror::{self, CallSite, PipeFault};
use crate::words;

const INVALID_HANDLE: *mut c_void = -1_isize as *mut c_void;
const OPEN_EXISTING: u32 = 3;

/// The client-facing mask P3-S-4c measured as the shipped grant: `SYNCHRONIZE(0x00100000)` +
/// `WRITE_ATTRIBUTES(0x100)` + `READ_ATTRIBUTES(0x80)` + `WRITE_DATA(0x2)` + `READ_DATA(0x1)`.
/// Deliberately **not** generic rights (measured: generics get 5 against it), and deliberately without
/// `FILE_APPEND_DATA(0x4)`, whose value is also `FILE_CREATE_PIPE_INSTANCE` — a client must not be able
/// to create instances, which is the discipline P3-S-4c §3 keeps that bit out of every client-facing
/// mask.
pub const DESIRED_ACCESS: u32 = 0x0010_0183;

/// How long the client keeps probing for a listening instance. **待台架**: the value is this seat's
/// placeholder, not a measurement. The only thing pinned is its relation to [`RECV_BUDGET`], the one
/// fact mainline's two timeout constants actually support.
pub const PROBE_BUDGET: Duration = Duration::from_millis(1_200);
/// How long a consumer waits for the next message before calling the round silent. **待台架** as an
/// absolute number, same reason.
pub const RECV_BUDGET: Duration = Duration::from_millis(400);
/// Pause between open attempts. Measured basis: a failing `CreateFileW` returns immediately, so this
/// sleep is effectively the whole cost of an attempt (81 attempts in 12.0 s at 150 ms).
pub const RETRY_PAUSE: Duration = Duration::from_millis(50);

// The relation, as a build gate rather than a comment: 探活预算 > 取数预算.
const _: () = assert!(
    PROBE_BUDGET.as_millis() > RECV_BUDGET.as_millis(),
    "a probe budget no larger than the fetch budget would make waiting for an instance pointless"
);

// The entire non-`std` surface of this crate. It exists because `std::fs::OpenOptions` cannot name an
// individual access mask (measured, §3 of the seat document). kernel32 is loaded in every Windows
// process, so there is no build script and no import-library path.
unsafe extern "system" {
    #[link_name = "CreateFileW"]
    fn create_file_w(
        name: *const u16,
        desired_access: u32,
        share_mode: u32,
        security_attributes: *mut c_void,
        creation_disposition: u32,
        flags_and_attributes: u32,
        template_file: *mut c_void,
    ) -> *mut c_void;
    #[link_name = "GetLastError"]
    fn get_last_error() -> u32;
}

/// Builds the object-namespace path for a pipe **name**. A name is not a path: anything that could turn
/// into a filesystem path, a device path or a line break is refused instead of concatenated, so a name
/// handed in from configuration cannot make this client open something that is not a pipe.
pub fn pipe_path(name: &str) -> Option<String> {
    if name.is_empty() || name.len() > 255 {
        return None;
    }
    if name.contains('\\') || name.contains('/') || name.contains(':') {
        return None;
    }
    if name.chars().any(|ch| (ch as u32) < 0x20 || ch == '\u{7f}') {
        return None;
    }
    Some(format!("\\\\.\\pipe\\{name}"))
}

/// What a connect attempt ended as. Four distinguishable outcomes, because "the server never existed",
/// "the server refused this token", "every instance is busy" and "we ran out of patience" are four
/// sentences (§8.1 item 2).
///
/// **This type picks no sentence.** That is the shape to keep straight after the 2026-10-18
/// main-session ruling: the four arms are a transport-plane report, and the word an operator reads for
/// [`ConnectAttempt::BudgetExhausted`] is `connect_timed_out` — the same cell win32 code 121 at a wait
/// already had — judged on the consumer side at [`winerror::classify_budget_exhausted`], which is the
/// only place that can still see *which* budget ended. [`ConnectAttempt::fault`] and
/// [`ConnectAttempt::detail_word`] keep answering from the **last observed code**, because those
/// methods report a code fact; a caller that uses them as the payload's availability word is reading
/// the wrong question, and `bypass-gui`'s `source_state::PipeSourceProbe::open_session` is the one
/// caller that asks the right one. `attempts` never reaches a word on either route: whose budget,
/// which last code and how many tries belong to a one-shot diagnostic, not to a tick field.
#[derive(Debug)]
pub enum ConnectAttempt {
    Connected(Pipe),
    /// A win32 code with a cell in the mapping table, from a call that returned once and stopped.
    Fault(PipeFault),
    /// A win32 code with no cell. The number travels; no word is invented for it. `code == 0` is
    /// reserved for "never called the kernel", i.e. the name was not a pipe name at all.
    Unclassed { code: u32, attempts: u32 },
    /// The probe budget ran out while the last observed code was transient (`2` or `231`). This is the
    /// honest shape of "the server has not created an instance *yet*" versus "never": the two are the
    /// same code, and only the budget separates them — which is why the arm carries the code and the
    /// attempt count instead of collapsing into one of the code's own words. What an operator ends up
    /// reading for this arm is `connect_timed_out`; see this enum's header for who judges that and for
    /// why [`fault`](Self::fault) answering `peer_absent` / `peer_busy` here is a code report, not the
    /// payload's sentence.
    BudgetExhausted { last_code: u32, attempts: u32 },
}

impl ConnectAttempt {
    /// Maps whatever this attempt observed onto the local fault plane. `Connected` and a name that was
    /// never a pipe name answer `None`: the first has no failure, and the second is not a kernel fact.
    pub fn fault(&self) -> Option<PipeFault> {
        match self {
            ConnectAttempt::Fault(fault) => Some(*fault),
            ConnectAttempt::BudgetExhausted { last_code, .. } => winerror::classify(*last_code, CallSite::ClientOpen),
            ConnectAttempt::Unclassed { code, .. } if *code != 0 => winerror::classify(*code, CallSite::ClientOpen),
            _ => None,
        }
    }

    /// The detail word an operator sees for this attempt, or `None` when nothing may be claimed.
    pub fn detail_word(&self) -> Option<&'static str> {
        self.fault().map(|fault| fault.detail_word())
    }
}

/// A connected pipe: one handle, one buffered reader over it.
#[derive(Debug)]
pub struct Pipe {
    reader: BufReader<File>,
    pub name: String,
    pub path: String,
    /// When this client's `CreateFileW` returned, for the one-shot diagnostic channel only. There is no
    /// shared clock with the peer, so this must never become a difference against a peer timestamp
    /// (p3-s1 §7 item 5).
    pub connected_at: Instant,
}

impl Pipe {
    /// Opens the client end, retrying while the code is transient. `5` stops immediately: a refusal of
    /// this process's token against a DACL that does not change mid-session will not become a success by
    /// waiting (measured: M3/M3b returned at once), and retrying it would hide a permission fact behind
    /// latency.
    pub fn connect(name: &str, budget: Duration, pause: Duration) -> ConnectAttempt {
        let Some(path) = pipe_path(name) else {
            return ConnectAttempt::Unclassed { code: 0, attempts: 0 };
        };
        let started = Instant::now();
        let mut attempts = 0u32;
        loop {
            attempts += 1;
            match open_once(&path) {
                Ok(file) => {
                    return ConnectAttempt::Connected(Pipe {
                        reader: BufReader::new(file),
                        name: name.to_string(),
                        path,
                        connected_at: started,
                    })
                }
                Err(code) => {
                    let transient =
                        code == winerror::ERROR_FILE_NOT_FOUND || code == winerror::ERROR_PIPE_BUSY;
                    if !transient {
                        return match winerror::classify(code, CallSite::ClientOpen) {
                            Some(fault) => ConnectAttempt::Fault(fault),
                            None => ConnectAttempt::Unclassed { code, attempts },
                        };
                    }
                    if started.elapsed() >= budget {
                        return ConnectAttempt::BudgetExhausted { last_code: code, attempts };
                    }
                    std::thread::sleep(pause);
                }
            }
        }
    }

    /// Reads until the next LF and decodes it. Blocking: call it from [`Pipe::spawn_reader`]'s thread or
    /// from a thread of the caller's own — never under a shared lock.
    ///
    /// The line is read through [`read_line_bounded`]: a peer that never writes an LF can make the
    /// client buffer at most `MAX_LINE_BYTES + 1` bytes, after which the rest of that line is drained
    /// and discarded and the line is reported as [`Message::Overlong`]. The next call therefore starts
    /// on a fresh line instead of inheriting the tail of the refused one.
    pub fn next_message(&mut self) -> Message {
        next_message_from(&mut self.reader)
    }

    /// Hands the handle to a thread that turns it into a message stream, so the consumer waits on a
    /// channel with a deadline instead of on the pipe. `None` when the OS refused the thread — which is a
    /// local fact, not a peer fact, and the caller must say so with the number from `io::Error`.
    pub fn spawn_reader(self) -> Option<LinePump> {
        let (sender, receiver) = mpsc::channel::<Message>();
        let name = self.name.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("bypass-pipe-reader-{name}"))
            .spawn(move || {
                let mut pipe = self;
                loop {
                    let message = pipe.next_message();
                    let terminal = matches!(message, Message::Ended | Message::IoFault { .. });
                    if sender.send(message).is_err() || terminal {
                        break;
                    }
                }
            });
        match spawned {
            Ok(handle) => Some(LinePump { receiver: Some(receiver), handle: Some(handle), name }),
            Err(_) => None,
        }
    }
}

/// Frame one line from any buffered reader, with the line bound applied **here** as the
/// call site's cap.
///
/// [`read_line_bounded`] is the only cap enforcement: a `Line` it returns has at most
/// `MAX_LINE_BYTES` body bytes, including a tail at EOF. This used to repeat the length
/// check on the stripped buffer, which made a mutated call-site cap (e.g. passing
/// `MAX_LINE_BYTES * 2`) unobservable — the repeated check refused the same line with the
/// same `Overlong` count. One judge means a test through this function can see the cap.
fn next_message_from<R: BufRead>(reader: &mut R) -> Message {
    match read_line_bounded(reader, words::MAX_LINE_BYTES) {
        Ok(BoundedLine::Line(buffer)) if buffer.is_empty() => {
            // `std` folds `ERROR_BROKEN_PIPE` (109) into `Ok(0)`; measured in §3's last row, where
            // the raw path reported `Err(109)` for the same condition. A peer that is gone is not
            // "a round with nothing in it".
            Message::Ended
        }
        Ok(BoundedLine::Line(mut buffer)) => {
            // A tail at EOF may have no LF; popping a data byte would corrupt it.
            let had_lf = buffer.last() == Some(&b'\n');
            if had_lf {
                buffer.pop();
            }
            let raw_len = buffer.len() + usize::from(had_lf);
            if buffer.iter().any(|byte| *byte == b'\r' || *byte == b'\n') {
                return Message::ControlByteInLine { bytes: raw_len };
            }
            match std::str::from_utf8(&buffer) {
                Ok(text) => Message::of(text),
                Err(_) => Message::Refused(Refusal::new(words::CODE_BAD_VALUE, "bad_value", "line")),
            }
        }
        Ok(BoundedLine::Overlong { bytes }) => Message::Overlong { bytes },
        // `None` is honest: an `io::Error` with no OS code is not win32 code 0.
        Err(error) => Message::IoFault { code: error.raw_os_error().and_then(|code| u32::try_from(code).ok()) },
    }
}

/// The one place a raw handle becomes a `File`.
fn open_once(path: &str) -> Result<File, u32> {
    let mut wide: Vec<u16> = path.encode_utf16().collect();
    wide.push(0);
    let handle = unsafe {
        create_file_w(
            wide.as_ptr(),
            DESIRED_ACCESS,
            0,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE {
        let code = unsafe { get_last_error() };
        return Err(code);
    }
    // SAFETY: `handle` is a freshly created, valid kernel handle (the invalid case returned above), it
    // is not duplicated anywhere else, and so exactly one `File` will ever close it.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// One line read through a fixed-size window.
///
/// `Line` carries the bytes up to and including the LF, or the tail at EOF (which may have no
/// LF). `Overlong` means the body exceeded the cap: the rest of that line has been drained and
/// discarded, so the stream is left at the start of the next line.
#[derive(Debug, PartialEq, Eq)]
enum BoundedLine {
    Line(Vec<u8>),
    Overlong { bytes: usize },
}

/// Read one LF-terminated line without giving the peer control of the allocation.
///
/// At most `cap + 1` bytes are kept (the body plus its LF); once the accumulated body passes
/// `cap`, the rest of the line is consumed in fixed-size chunks and thrown away, and the line
/// comes back as [`BoundedLine::Overlong`] carrying the number of bytes seen. The cap is on the
/// **body**, matching `codec::decode_line`: a body of exactly `cap` bytes is a legal line, and a
/// partial tail at EOF is refused by the same cap.
fn read_line_bounded<R: BufRead>(reader: &mut R, cap: usize) -> std::io::Result<BoundedLine> {
    let limit = cap.saturating_add(1);
    let mut line = Vec::with_capacity(256.min(limit));
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            // EOF: an empty buffer is "nothing left", a partial tail is still a line — but a
            // tail longer than the body cap is refused here too, so every `Line` this function
            // returns is inside the cap even without an LF.
            if line.len() > cap {
                return Ok(BoundedLine::Overlong { bytes: line.len() });
            }
            return Ok(BoundedLine::Line(line));
        }
        if let Some(end) = available.iter().position(|byte| *byte == b'\n') {
            let take = end + 1;
            total = total.saturating_add(take);
            if total > limit {
                // The LF is in this chunk, so the line ends here; nothing is left to drain.
                reader.consume(take);
                return Ok(BoundedLine::Overlong { bytes: total });
            }
            line.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(BoundedLine::Line(line));
        }
        total = total.saturating_add(available.len());
        if total > limit {
            let take = available.len();
            reader.consume(take);
            let total = drain_line(reader, total)?;
            return Ok(BoundedLine::Overlong { bytes: total });
        }
        line.extend_from_slice(available);
        let take = available.len();
        reader.consume(take);
    }
}

/// Consume bytes up to and including the next LF, counting them, without retaining any of
/// them. A refused line must not leave its tail in the stream for the next `next_message`.
fn drain_line<R: BufRead>(reader: &mut R, mut total: usize) -> std::io::Result<usize> {
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(total);
        }
        match available.iter().position(|byte| *byte == b'\n') {
            Some(end) => {
                total = total.saturating_add(end + 1);
                reader.consume(end + 1);
                return Ok(total);
            }
            None => {
                total = total.saturating_add(available.len());
                let take = available.len();
                reader.consume(take);
            }
        }
    }
}

/// One framed message.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Frame(Frame),
    UnknownGeneration { hello: Hello },
    Refused(Refusal),
    /// The peer is gone, as `std` reports it.
    Ended,
    /// A line that passed `MaxLineBytes` before its terminator. A framing violation, and it gets no
    /// word from the status table.
    Overlong { bytes: usize },
    /// A line whose body carried a raw CR or LF, which the peer's own writer also refuses.
    ControlByteInLine { bytes: usize },
    /// A read error `std` did not fold into EOF, with its win32 code when there is one.
    IoFault { code: Option<u32> },
}

impl Message {
    fn of(text: &str) -> Self {
        match codec::decode_line(text) {
            // Two rows for one channel id: the frame does not say which row is the
            // channel's, so it is refused at this boundary instead of letting
            // `Sample::reading`'s first match pick a value.
            codec::Decoded::Frame(Frame::Sample(sample)) if sample.duplicate_channel_id().is_some() => {
                Message::Refused(Refusal::new(
                    words::CODE_DUPLICATE_KEY,
                    "duplicate_key",
                    format!("channels.{}", sample.duplicate_channel_id().expect("the guard found one")),
                ))
            }
            codec::Decoded::Frame(frame) => Message::Frame(frame),
            codec::Decoded::Refused(refusal) => Message::Refused(refusal),
            codec::Decoded::UnknownGeneration { hello } => Message::UnknownGeneration { hello },
        }
    }

    /// The local-plane fault this message implies, if it implies one. A decoded frame is not a
    /// transport failure, and a refused line is not a peer death either: both answer `None`, so neither
    /// can be read as availability.
    pub fn local_fault(&self) -> Option<PipeFault> {
        match self {
            Message::Ended => winerror::classify(winerror::ERROR_BROKEN_PIPE, CallSite::ReadSide),
            Message::IoFault { code } => code.and_then(|code| winerror::classify(code, CallSite::ReadSide)),
            _ => None,
        }
    }

    /// The status/detail pair the local plane may state for this message. Only ever `transport`, and
    /// only for the two arms above.
    pub fn local_status(&self) -> Option<(SourceStatus, Option<SourceDetail>)> {
        self.local_fault().map(|fault| (fault.status(), Some(fault.detail())))
    }
}

/// The reader thread's queue.
pub struct LinePump {
    receiver: Option<Receiver<Message>>,
    handle: Option<JoinHandle<()>>,
    pub name: String,
}

/// What a bounded wait on the pump came back as. Three arms, kept apart on purpose: a timeout is not a
/// peer death, and "the pump finished" is not "the peer said bye".
#[derive(Debug, Clone, PartialEq)]
pub enum PumpEvent {
    Message(Message),
    /// No message within the budget: connected and silent. The peer's own `Undetermined` shape also
    /// refuses to frame this (p3-s1 §3), so a caller must not fold it into `transport`.
    Silent,
    /// The reader thread ended (peer gone, or the queue dropped).
    Stopped,
}

impl LinePump {
    pub fn recv(&mut self, timeout: Duration) -> PumpEvent {
        let Some(receiver) = self.receiver.as_ref() else { return PumpEvent::Stopped };
        match receiver.recv_timeout(timeout) {
            Ok(message) => PumpEvent::Message(message),
            Err(mpsc::RecvTimeoutError::Timeout) => PumpEvent::Silent,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.receiver = None;
                PumpEvent::Stopped
            }
        }
    }

    /// Drops the queue and joins the reader thread. A `LinePump` dropped without this leaves its thread
    /// parked on a blocking read until the peer closes, which is a constraint for the shutdown path
    /// rather than a bug here (seat document §9).
    pub fn shutdown(mut self) -> Option<std::thread::Result<()>> {
        self.receiver = None;
        self.handle.take().map(|handle| handle.join())
    }
}

impl Drop for LinePump {
    fn drop(&mut self) {
        // Deliberately neither a blocking join nor a detach-and-panic: a pump that leaves scope
        // mid-session must not stall the thread that dropped it. The reader thread ends when the peer
        // closes the instance.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pipe_name_is_never_a_path() {
        assert_eq!(pipe_path("lhm-sidecar-1").as_deref(), Some("\\\\.\\pipe\\lhm-sidecar-1"));
        for bad in [
            "", "with\\backslash", "with/slash", "C:\\windows\\temp", "..\\evil", "a\nb", "tab\there",
        ] {
            assert_eq!(pipe_path(bad), None, "{bad:?} must not be concatenated into a path");
        }
        assert_eq!(pipe_path(&"x".repeat(256)), None, "the peer's own name limit is 255");
    }

    #[test]
    fn the_probe_budget_is_larger_than_the_fetch_budget() {
        // The relation mainline supports; the absolute numbers stay 待台架.
        assert!(PROBE_BUDGET > RECV_BUDGET);
    }

    #[test]
    fn a_name_that_was_never_created_reports_code_two_and_maps_to_peer_absent() {
        // Zero budget ⇒ the attempt reports the code the kernel actually returned, which is the measured
        // shape M1 (`raw=2 kind=NotFound`). This assertion touches the OS but needs no server and no
        // timing: a name nobody created cannot become a flaky test.
        let attempt = Pipe::connect("qoder-p3r1-never-created-zz", Duration::ZERO, RETRY_PAUSE);
        assert_eq!(attempt.detail_word(), Some("peer_absent"));
        match &attempt {
            ConnectAttempt::BudgetExhausted { last_code, attempts } => {
                assert_eq!(*last_code, 2, "the measured shape of an absent pipe");
                assert_eq!(*attempts, 1, "a zero budget must not pause at all");
            }
            other => panic!("expected the transient-code arm, got {other:?}"),
        }
        assert_eq!(
            attempt.fault().map(|fault| fault.status()),
            Some(SourceStatus::Transport),
            "an absent peer is a transport fact, never a permission one"
        );
    }

    #[test]
    fn a_zero_budget_never_sleeps_and_a_real_budget_retries() {
        let quick = Pipe::connect("qoder-p3r1-never-created-zz", Duration::ZERO, RETRY_PAUSE);
        let patient = Pipe::connect("qoder-p3r1-never-created-zz", Duration::from_millis(120), RETRY_PAUSE);
        match (&quick, &patient) {
            (
                ConnectAttempt::BudgetExhausted { attempts: one, .. },
                ConnectAttempt::BudgetExhausted { attempts: many, last_code, .. },
            ) => {
                assert_eq!(*one, 1);
                assert!(*many >= 2, "a 50 ms pause inside a 120 ms budget gives at least two attempts");
                assert_eq!(*last_code, 2);
            }
            (quick, patient) => panic!("both arms should exhaust the budget on the same name: {quick:?} {patient:?}"),
        }
    }

    #[test]
    fn a_name_that_is_not_a_name_is_not_disguised_as_a_win32_code() {
        let attempt = Pipe::connect("nope\\nope", RECV_BUDGET, RETRY_PAUSE);
        assert!(matches!(attempt, ConnectAttempt::Unclassed { code: 0, attempts: 0 }));
        assert_eq!(attempt.fault(), None, "the kernel was never asked, so no word may be claimed");
    }

    #[test]
    fn eof_is_the_dead_peer_and_only_the_local_plane_calls_it_that() {
        let message = Message::Ended;
        let fault = message.local_fault().expect("a closed peer is a local fact");
        assert_eq!(fault.code, winerror::ERROR_BROKEN_PIPE);
        assert_eq!(fault.detail(), SourceDetail::PeerDied);
        assert_eq!(fault.status(), SourceStatus::Transport);
        // A refused line never becomes that.
        let refused = Message::Refused(Refusal::new(words::CODE_BAD_WORD, "bad_word", "status"));
        assert_eq!(refused.local_fault(), None);
        let bye = Message::of("{\"msg\":\"bye\",\"seq\":9,\"reason\":\"session_end\"}");
        assert!(matches!(bye, Message::Frame(Frame::Bye(_))), "{bye:?}");
        assert_eq!(bye.local_fault(), None, "a clean bye is not a death");
    }

    #[test]
    fn an_unclassified_io_code_names_nothing() {
        assert_eq!(Message::IoFault { code: Some(4242) }.local_fault(), None, "a code with no cell cannot borrow a word");
        assert_eq!(
            Message::IoFault { code: Some(winerror::ERROR_NO_DATA) }.local_fault().map(|fault| fault.detail_word()),
            Some("peer_died")
        );
        assert_eq!(Message::IoFault { code: None }.local_fault(), None, "no code is not code 0");
    }

    #[test]
    fn framing_violations_carry_no_status_word() {
        assert_eq!(Message::Overlong { bytes: words::MAX_LINE_BYTES + 1 }.local_fault(), None);
        assert_eq!(Message::ControlByteInLine { bytes: 12 }.local_fault(), None);
        assert_eq!(Message::local_status(&Message::ControlByteInLine { bytes: 12 }), None);
    }

    /// The reader keeps at most `cap + 1` bytes of a line and refuses the rest, no matter how
    /// many bytes the peer sends without an LF. The body limit is `cap`, the same rule
    /// `codec::decode_line` applies.
    #[test]
    fn a_line_is_read_through_a_bounded_window_and_an_overlong_one_is_drained() {
        // Exactly the cap: legal, and the LF is not counted against the body.
        let mut exact = std::io::Cursor::new(b"abcdefgh\nnext\n".to_vec());
        assert_eq!(
            read_line_bounded(&mut exact, 8).unwrap(),
            BoundedLine::Line(b"abcdefgh\n".to_vec())
        );
        assert_eq!(
            read_line_bounded(&mut exact, 8).unwrap(),
            BoundedLine::Line(b"next\n".to_vec())
        );

        // One byte past the cap: refused with the whole line counted, and the stream is left
        // at the start of the following line.
        let mut over = std::io::Cursor::new(b"abcdefghi\nnext\n".to_vec());
        assert_eq!(
            read_line_bounded(&mut over, 8).unwrap(),
            BoundedLine::Overlong { bytes: 10 }
        );
        assert_eq!(
            read_line_bounded(&mut over, 8).unwrap(),
            BoundedLine::Line(b"next\n".to_vec()),
            "the refused line's tail was left in the stream"
        );

        // A megabyte with no LF must not become a megabyte-long Vec; it is refused and the
        // following short line is still readable.
        let mut huge = vec![b'x'; 1024 * 1024];
        huge.extend_from_slice(b"\ntail\n");
        let mut huge = std::io::Cursor::new(huge);
        match read_line_bounded(&mut huge, 8).unwrap() {
            BoundedLine::Overlong { bytes } => assert_eq!(bytes, 1024 * 1024 + 1),
            other => panic!("an unbounded line was not refused: {other:?}"),
        }
        assert_eq!(
            read_line_bounded(&mut huge, 8).unwrap(),
            BoundedLine::Line(b"tail\n".to_vec())
        );

        // EOF: an empty stream is nothing left, a partial tail is a line without its LF.
        let mut empty = std::io::Cursor::new(Vec::new());
        assert_eq!(read_line_bounded(&mut empty, 8).unwrap(), BoundedLine::Line(Vec::new()));
        let mut partial = std::io::Cursor::new(b"abc".to_vec());
        assert_eq!(read_line_bounded(&mut partial, 8).unwrap(), BoundedLine::Line(b"abc".to_vec()));
    }

    /// The cap the production call site passes is the line cap itself. A body of exactly
    /// `MAX_LINE_BYTES` is framed (whatever the decoder then refuses is not `Overlong`), one
    /// byte more is `Overlong`, and the following line is still readable. If the call site
    /// amplified the cap, the one-byte-over line would come back as a `Line` and be refused
    /// by `decode_line` as `bad_value` — so this case turns red instead of silently growing
    /// the allocation window.
    #[test]
    fn the_message_reader_passes_the_line_cap_at_its_call_site_not_a_larger_one() {
        use std::io::Cursor;

        let mut at_limit = vec![b'x'; words::MAX_LINE_BYTES];
        at_limit.push(b'\n');
        let mut at_limit = Cursor::new(at_limit);
        assert!(
            !matches!(next_message_from(&mut at_limit), Message::Overlong { .. }),
            "a body of exactly MAX_LINE_BYTES was refused as overlong"
        );

        let mut over = vec![b'x'; words::MAX_LINE_BYTES + 1];
        over.extend_from_slice(b"\n{\"msg\":\"bye\",\"seq\":1,\"reason\":\"session_end\"}\n");
        let mut over = Cursor::new(over);
        match next_message_from(&mut over) {
            Message::Overlong { bytes } => assert_eq!(bytes, words::MAX_LINE_BYTES + 2),
            other => panic!("one byte over the body cap was not overlong: {other:?}"),
        }
        assert!(
            matches!(next_message_from(&mut over), Message::Frame(Frame::Bye(_))),
            "the refused line's tail was left in the stream"
        );

        // An EOF tail (no LF) is capped by the same call-site argument.
        let mut tail = Cursor::new(vec![b'x'; words::MAX_LINE_BYTES + 1]);
        assert_eq!(
            next_message_from(&mut tail),
            Message::Overlong { bytes: words::MAX_LINE_BYTES + 1 }
        );
        let mut short_tail = Cursor::new(vec![b'x'; words::MAX_LINE_BYTES]);
        assert!(
            !matches!(next_message_from(&mut short_tail), Message::Overlong { .. }),
            "a legal EOF tail was refused as overlong"
        );
    }

    /// A sample naming one channel twice is refused at the message boundary with the codec's
    /// own `duplicate_key` code. `Sample::reading`'s first match must never be the arbiter.
    #[test]
    fn a_sample_with_a_repeated_channel_id_is_refused_not_first_wins() {
        let line = "{\"msg\":\"sample\",\"seq\":1,\"update_seq\":1,\"planned_tick_ms\":1000,\"status\":\"live\",\"channels\":[\
                    {\"id\":\"cpu/power/0/0\",\"validity\":\"node_no_value\"},\
                    {\"id\":\"cpu/power/0/0\",\"validity\":\"node_no_value\"}],\"absent_channels\":[]}";
        match Message::of(line) {
            Message::Refused(refusal) => {
                assert_eq!(refusal.code, words::CODE_DUPLICATE_KEY);
                assert_eq!(refusal.class, "duplicate_key");
                assert_eq!(refusal.field, "channels.cpu/power/0/0");
            }
            other => panic!("a repeated channel id decoded as {other:?}"),
        }
        // And a unique sample is still a sample.
        let unique = line.replacen("{\"id\":\"cpu/power/0/0\",\"validity\":\"node_no_value\"}", "{\"id\":\"cpu/power/0/1\",\"validity\":\"node_no_value\"}", 1);
        assert!(matches!(Message::of(&unique), Message::Frame(Frame::Sample(_))));
    }

    #[test]
    fn a_pump_with_no_thread_reports_stopped_not_silent() {
        let (sender, receiver) = mpsc::channel::<Message>();
        drop(sender);
        let mut pump = LinePump { receiver: Some(receiver), handle: None, name: "t".to_string() };
        assert_eq!(pump.recv(Duration::from_millis(5)), PumpEvent::Stopped);
    }

    #[test]
    fn a_pump_can_time_out_without_consuming_the_next_message() {
        let (sender, receiver) = mpsc::channel::<Message>();
        let mut pump = LinePump { receiver: Some(receiver), handle: None, name: "t".to_string() };
        assert_eq!(pump.recv(Duration::from_millis(5)), PumpEvent::Silent, "nothing sent yet");
        sender.send(Message::Ended).expect("the receiver is alive");
        assert_eq!(pump.recv(Duration::from_millis(50)), PumpEvent::Message(Message::Ended));
    }

    #[test]
    fn the_pipe_type_moves_to_the_reader_thread() {
        // Compile-time shape check for the §9 threading constraint: `spawn_reader` takes the pipe by
        // value into `std::thread::spawn`, so `Pipe` has to be `Send`. Nothing is opened here.
        fn assert_send<T: Send>() {}
        assert_send::<Pipe>();
        assert_send::<LinePump>();
    }
}
