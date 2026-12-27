//! Win32 error codes to the closed word set — and the boundary that keeps this a *judgement* rather
//! than a guess.
//!
//! Every row below cites either the research document
//! (`scratch/plan/research-named-pipe-elevation-2026-10-17.md`, cited by section) or a measurement in
//! this seat's own harness (`scratch/p3_r1_std_probe.txt`, see seat document §3). No row says what a
//! code "usually" means. The one word this module can never produce is `not_permitted`: it is absent
//! from [`LocallyDerivableDetail`] by construction, because win32 code 5 is tri-ambiguous (access
//! check failed / pipe instance attributes differ / `FILE_FLAG_FIRST_PIPE_INSTANCE` conflict all yield
//! 5 — V-1 §2-B class 6) **and** because P3-S-4c measured a case where a 5 on this very machine came
//! out of our own DACL missing one `SYNCHRONIZE` bit. An ambiguous code cannot be evidence about a
//! token.
//!
//! ## The site is half the key, and the 2026-10-18 site ruling is what makes that load-bearing
//!
//! Two of the nine detail words are statements about a refusal of win32 code `5`, and the ruling this
//! seat was dispatched to apply owns them by **(site, code)**, never by the code alone:
//!
//! * `open_refused` — legal only where the observation point **is an open or a first use of an object**:
//!   `create_file_client`, and the read / write / disconnect calls on the handle that open returned. In
//!   this crate that is [`classify`]'s open-plane arm, and on the peer's side
//!   `PipeFacts.Classify` at `create_named_pipe` / `client_open`.
//! * `elevation_refused` — legal only where the observation point **is the elevation request itself**.
//!   One process on this machine makes such a request, the sidecar, and its single construction point is
//!   `ElevationGate.ElevationDetailWord` at the site `shell_execute`. This crate never calls
//!   `ShellExecuteExW`, so it has no cell for that pair (see [`classify`]'s comment on the row this
//!   ruling removed) and no local case for the word (see [`LocallyDerivableDetail`]).
//!
//! Before this ruling the second half was violated *here*: the open-refusal arm listed
//! `CallSite::ShellExecuteCall` among its sites, so this end spelled an elevation request as an open of
//! an object while the peer spelled the same pair as `elevation_refused` — two ends, one site, two
//! sentences. Any arm that reads "code is 5, therefore a permission/refusal word" is the same defect in
//! a new place, and [`classify`]'s `None` is what this module does with a pair it has no standing to
//! judge: the number travels, no word is invented.

use crate::frames::{SourceDetail, SourceStatus};

/// `ERROR_FILE_NOT_FOUND`. Measured through `std` in this seat: M1 `raw=2 kind=NotFound`.
pub const ERROR_FILE_NOT_FOUND: u32 = 2;
/// `ERROR_ACCESS_DENIED`. Tri-ambiguous; V-1 §2-B, §3-A-2; P3-S-4c §2.
pub const ERROR_ACCESS_DENIED: u32 = 5;
/// `ERROR_BROKEN_PIPE`. V-1 §2-A-2.
pub const ERROR_BROKEN_PIPE: u32 = 109;
/// `ERROR_SEM_TIMEOUT` — a wait timed out. Since the 2026-10-18 main-session ruling this module has a
/// word for it: [`LocallyDerivableDetail::ConnectTimedOut`]. Before that ruling it was carried as a
/// bare number because the then-seven-word detail set had no cell for it.
pub const ERROR_SEM_TIMEOUT: u32 = 121;
/// `ERROR_PIPE_BUSY` — at least one instance exists and none is listening. Measured: M5 `raw=231`.
pub const ERROR_PIPE_BUSY: u32 = 231;
/// `ERROR_NO_DATA` — "the pipe is being closed". V-1 §2-A-2, §2-B case 3.
pub const ERROR_NO_DATA: u32 = 232;
/// `ERROR_PIPE_NOT_CONNECTED` — no process on the other end. V-1 §2-A-2.
pub const ERROR_PIPE_NOT_CONNECTED: u32 = 233;
/// `ERROR_ELEVATION_REQUIRED`. V-1 §3-A: a policy statement, not a dismissal. Since the 2026-10-18
/// main-session ruling it maps to [`LocallyDerivableDetail::ElevationRequired`] — actionable for the
/// operator ("start the sidecar elevated"), which a bare `740` on the panel is not.
pub const ERROR_ELEVATION_REQUIRED: u32 = 740;
/// `ERROR_CANCELLED` — "the operation was canceled by the user". V-1 §3-A-1 (ShellExecute path).
pub const ERROR_CANCELLED: u32 = 1223;

/// Which call a code came out of. Codes are not self-describing; the call site is the only thing that
/// keeps one number from meaning three sentences. Mirrors `Vocabulary.cs::CallSiteWords`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallSite {
    CreateNamedPipe,
    ConnectNamedPipe,
    WaitNamedPipe,
    /// `CreateFile` on `\\.\pipe\<name>` from this process — the client-side open.
    ClientOpen,
    ReadSide,
    WriteSide,
    DisconnectSide,
    /// The peer's device open (`Vocabulary.cs::Ring0ProbeWords`); the only site allowed to say
    /// `ring0_open_failed`.
    DeviceOpen,
    /// `ShellExecuteExW` — the elevation request itself. Named in this table because the peer makes the
    /// request and a payload must be able to say which call a number came out of; **this crate never
    /// calls it**, which is why the pair (5, here) has no cell while (1223, here) and (740, here) do.
    ShellExecuteCall,
    RegistryRead,
    NothingSeen,
}

impl CallSite {
    pub const fn as_str(self) -> &'static str {
        match self {
            CallSite::CreateNamedPipe => "create_named_pipe",
            CallSite::ConnectNamedPipe => "connect_named_pipe",
            CallSite::WaitNamedPipe => "wait_named_pipe",
            CallSite::ClientOpen => "create_file_client",
            CallSite::ReadSide => "read_pipe",
            CallSite::WriteSide => "write_pipe",
            CallSite::DisconnectSide => "disconnect_pipe",
            CallSite::DeviceOpen => "device_open",
            CallSite::ShellExecuteCall => "shell_execute",
            CallSite::RegistryRead => "registry_read",
            CallSite::NothingSeen => "nothing_seen",
        }
    }

    /// Every site, for the reverse-enumeration tests. Ordered as `CALL_SITE_WORDS` is.
    pub const ALL: [CallSite; 11] = [
        CallSite::CreateNamedPipe,
        CallSite::ConnectNamedPipe,
        CallSite::WaitNamedPipe,
        CallSite::ClientOpen,
        CallSite::ReadSide,
        CallSite::WriteSide,
        CallSite::DisconnectSide,
        CallSite::DeviceOpen,
        CallSite::ShellExecuteCall,
        CallSite::RegistryRead,
        CallSite::NothingSeen,
    ];
}

/// The details a **local** win32 observation can produce. `ElevationRefused` is deliberately not a
/// case, and since the 2026-10-18 site ruling the reason is stated as a site, not as a code: the word's
/// only legal producer is win32 `5` **at an elevation request**, and this process never makes one — the
/// sidecar does, and its sentence reaches this end as a peer claim on an `error` frame
/// (`frames::SourceDetail::ElevationRefused`, projected by `bypass-gui/src/source_state.rs`), never out
/// of this enum. `dto.rs::SourceDetail`'s own comment, which the payload owner froze for this wave, says
/// the same thing from the other side: no local win32 code may state a verdict about a token.
/// `NotPermitted` cannot be reached from here either — that word is not even a detail, it is
/// a status, and [`PipeFault::status`] answers exactly one status.
///
/// Eight cases since the 2026-10-18 main-session ruling, which refused to leave the two measured
/// codes 121 and 740 as bare numbers on the panel: [`LocallyDerivableDetail::ConnectTimedOut`] and
/// [`LocallyDerivableDetail::ElevationRequired`]. Neither is a permission *claim*, which is exactly
/// why the ruling kept them away from `not_permitted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocallyDerivableDetail {
    PeerAbsent,
    PeerBusy,
    PeerDied,
    OpenRefused,
    Ring0OpenFailed,
    PromptDismissed,
    /// A wait ran past its budget and nothing was learned. Two producers, one word, since the
    /// 2026-10-18 main-session ruling over this seat's twice-reported 待裁:
    /// 1. win32 `121` (`ERROR_SEM_TIMEOUT`) at a connect-side wait — the kernel's own patience;
    /// 2. [`crate::pipe::ConnectAttempt::BudgetExhausted`] — **this client's** patience expiring while
    ///    the last observed code was still transient (`2` / `231`), via
    ///    [`classify_budget_exhausted`].
    ///
    /// The operator reading either one sees the same sentence ("waited past the budget, the peer did
    /// not answer"), so they share the cell. What separates them — whose budget, which last code, how
    /// many attempts — is diagnostic-slot material (`PipeFault::code` travels, the attempt count does
    /// not reach a wire word), never a new detail word and never a payload key.
    ConnectTimedOut,
    /// Win32 `740` (`ERROR_ELEVATION_REQUIRED`): this machine answered that the operation needs
    /// elevation. An objective receipt and actionable information, **not** the peer's own permission
    /// statement (`SourceStatus::NotPermitted`, ruling ⑫) and **not** the operator dismissing a
    /// prompt ([`LocallyDerivableDetail::PromptDismissed`]).
    ElevationRequired,
}

impl LocallyDerivableDetail {
    /// Every case this enum has, in `as_str` order. The reverse-enumeration tests walk this instead of
    /// re-typing the eight, because "no local cell spells `elevation_refused`" is a claim about the
    /// **whole** enum and a hand-written list quietly stops being the whole enum the day a case is added.
    pub const ALL: [LocallyDerivableDetail; 8] = [
        LocallyDerivableDetail::PeerAbsent,
        LocallyDerivableDetail::PeerBusy,
        LocallyDerivableDetail::PeerDied,
        LocallyDerivableDetail::OpenRefused,
        LocallyDerivableDetail::Ring0OpenFailed,
        LocallyDerivableDetail::PromptDismissed,
        LocallyDerivableDetail::ConnectTimedOut,
        LocallyDerivableDetail::ElevationRequired,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            LocallyDerivableDetail::PeerAbsent => "peer_absent",
            LocallyDerivableDetail::PeerBusy => "peer_busy",
            LocallyDerivableDetail::PeerDied => "peer_died",
            LocallyDerivableDetail::OpenRefused => "open_refused",
            LocallyDerivableDetail::Ring0OpenFailed => "ring0_open_failed",
            LocallyDerivableDetail::PromptDismissed => "prompt_dismissed",
            LocallyDerivableDetail::ConnectTimedOut => "connect_timed_out",
            LocallyDerivableDetail::ElevationRequired => "elevation_required",
        }
    }

    pub const fn into_source_detail(self) -> SourceDetail {
        match self {
            LocallyDerivableDetail::PeerAbsent => SourceDetail::PeerAbsent,
            LocallyDerivableDetail::PeerBusy => SourceDetail::PeerBusy,
            LocallyDerivableDetail::PeerDied => SourceDetail::PeerDied,
            LocallyDerivableDetail::OpenRefused => SourceDetail::OpenRefused,
            LocallyDerivableDetail::Ring0OpenFailed => SourceDetail::Ring0OpenFailed,
            LocallyDerivableDetail::PromptDismissed => SourceDetail::PromptDismissed,
            LocallyDerivableDetail::ConnectTimedOut => SourceDetail::ConnectTimedOut,
            LocallyDerivableDetail::ElevationRequired => SourceDetail::ElevationRequired,
        }
    }
}

/// One local transport-plane failure. Its status is not a field: the pipe plane can only ever say
/// `transport`, which is what makes "this host could not talk to the peer" structurally separate from
/// "the peer says it is not permitted".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PipeFault {
    pub code: u32,
    pub site: CallSite,
    detail: LocallyDerivableDetail,
}

impl PipeFault {
    pub const fn status(&self) -> SourceStatus {
        SourceStatus::Transport
    }

    pub const fn detail(&self) -> SourceDetail {
        self.detail.into_source_detail()
    }

    pub const fn detail_word(&self) -> &'static str {
        self.detail.as_str()
    }

    pub const fn code_space(&self) -> crate::frames::CodeSpace {
        crate::frames::CodeSpace::Win32
    }
}

/// The mapping. `None` means "this module has no cell for that pair", which the caller must render as
/// a number-plus-site fact rather than as any word: `Vocabulary.cs::Ring0ProbeWords` has
/// `ring0_code_not_classified` for exactly that, and inventing a plausible word is the failure mode
/// the last three seats hit. Since the 2026-10-18 site ruling one more pair lives in that category,
/// and it is the one a reader would most expect a word for: `(5, shell_execute)`, whose sentence belongs
/// to the process that made the elevation request and not to this plane.
pub fn classify(code: u32, site: CallSite) -> Option<PipeFault> {
    let detail = match (code, site) {
        // 2 = the server never created an instance. V-1 §1-A-1 quotes `CreateFileW`: "If the
        // CreateNamedPipe function was not successfully called on the server prior to this operation,
        // a pipe will not exist and CreateFile will fail with ERROR_FILE_NOT_FOUND". Measured: M1.
        (ERROR_FILE_NOT_FOUND, CallSite::ClientOpen | CallSite::WaitNamedPipe) => {
            LocallyDerivableDetail::PeerAbsent
        }
        // 231 = instances exist, none is listening: server alive, nobody home to answer. Measured: M5
        // (and M5b, which shows the code does not depend on the requested mask).
        (ERROR_PIPE_BUSY, CallSite::ClientOpen | CallSite::WaitNamedPipe) => LocallyDerivableDetail::PeerBusy,
        // 5 at an open, or at a read / write / disconnect on the handle that open returned: "打开被拒",
        // nothing more. These four sites are the **whole** ownership of `open_refused` in this crate —
        // the word names an open or a first use of an object, and P3-S-4c §2 is the reason it cannot be
        // promoted to a statement about permissions or policy: that seat's 5 turned out to be our own
        // DACL missing `SYNCHRONIZE`.
        (ERROR_ACCESS_DENIED, CallSite::ClientOpen | CallSite::ReadSide | CallSite::WriteSide | CallSite::DisconnectSide) => {
            LocallyDerivableDetail::OpenRefused
        }
        // 5 on a device open keeps its own pinned word, and that site is the peer's, not ours.
        (ERROR_ACCESS_DENIED, CallSite::DeviceOpen) => LocallyDerivableDetail::Ring0OpenFailed,
        // **5 at the elevation request is not this plane's to judge**, and this row is the P3-86
        // correction. The arm above used to carry `CallSite::ShellExecuteCall`, which made this crate
        // answer an elevation request with the word of an open while the peer answered the same
        // (5, shell_execute) pair with `elevation_refused` — one site, two sentences, and the second
        // half of the pair's ownership in the wrong place. The site is not unjudged in general (1223 and
        // 740 at `shell_execute` have their rows below, and both are receipts about an operation or an
        // operator's click rather than a claim about a token); what has no cell here is the **refusal**,
        // because `dto.rs::SourceDetail` freezes that no local win32 code may state a verdict about a
        // token, and the process that made the request is the only one allowed to say it was refused.
        // This module's answer for a pair it has no standing to judge is `None`: the number travels in
        // the diagnostic slot and no word is invented for it.
        // 109 / 232 / 233 on the IO sides = the conversation ended. V-1 §2-A-2 lists exactly these for
        // "a pipe with nothing on the other end". Which of them a *crash* produces on which call is
        // V-1 §2-C item 1 and is NOT measured here, so the number travels with the word.
        (
            ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED,
            CallSite::ReadSide | CallSite::WriteSide | CallSite::DisconnectSide,
        ) => LocallyDerivableDetail::PeerDied,
        // 1223 on the elevation call is the operator's own act. §8.1 item 3: dismissal is intent,
        // refusal is a verdict about a token; the two must never share a cell.
        (ERROR_CANCELLED, CallSite::ShellExecuteCall) => LocallyDerivableDetail::PromptDismissed,
        // 121 at a wait site is exactly what the call documents: the wait budget ran out. It is not
        // `peer_busy` (no instance-occupancy evidence) and not `peer_absent` (the code is not 2).
        // Added by the 2026-10-18 main-session ruling, which refused to render a measured code as a
        // bare number on the panel. The `create_file_client` site stays **unclassed** for 121: this
        // seat measured 121 out of a wait, never out of an open, and inventing a construction point is
        // the failure mode the last three seats hit.
        (ERROR_SEM_TIMEOUT, CallSite::WaitNamedPipe) => LocallyDerivableDetail::ConnectTimedOut,
        // 740 on the elevation call: this machine answered "this operation requires elevation". That
        // is an objective receipt about the operation, not a verdict about a token, so it takes its
        // own word and **never** `elevation_refused` (the peer's token view) nor the
        // `not_permitted` **status** (ruling ⑫: self-report only).
        (ERROR_ELEVATION_REQUIRED, CallSite::ShellExecuteCall) => LocallyDerivableDetail::ElevationRequired,
        // Everything else — including 121 at an open, 740 away from the elevation call, 109 at an
        // open, and the refusal number 5 at the elevation call — is **not classed**. The raw code stays
        // visible to an operator, and the one-shot diagnostic slot carries it; it does not become a word.
        _ => return None,
    };
    Some(PipeFault { code, site, detail })
}

/// The two codes `Pipe::connect` waits on — the transient set, and the only ones the budget arm can
/// carry. Private to this module's own knowledge of `pipe`; restating it here is what makes
/// [`classify_budget_exhausted`] answer `None` for anything the retry loop could never have left the
/// budget on.
pub const TRANSIENT_CONNECT_CODES: [u32; 2] = [ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY];

/// Judges **this client's own** retry-budget expiry, `pipe::ConnectAttempt::BudgetExhausted`, whose
/// `last_code` is one of [`TRANSIENT_CONNECT_CODES`]. The 2026-10-18 main-session ruling over this
/// seat's twice-reported 待裁 put it in the same cell as kernel `121` at a wait
/// ([`LocallyDerivableDetail::ConnectTimedOut`]): what an operator sees is "waited past the budget, the
/// peer did not answer" either way.
///
/// It is a separate entry point rather than a row in [`classify`] because the fact being judged is not
/// in the code: `(2, create_file_client)` on its own is the kernel saying "no instance exists", and the
/// *same* code carried by an arm that only exists after the budget ran out is this client saying "I
/// stopped waiting". `classify` cannot see that difference — only the arm can — so the caller passes it
/// explicitly instead of reading a word back out of a number.
///
/// The raw `last_code` still travels on the returned [`PipeFault::code`], which is how the panel's
/// one-shot diagnostic slot can show `2` versus `231` without a payload key for it: `2` under an
/// expired budget and `231` under one are still two different bench situations, and the ruling moved
/// that distinction into the diagnostic, not onto the wire.
///
/// `None` for any other code, so a caller cannot launder, say, a `5` into a timeout word through this
/// door: `Pipe::connect` stops immediately on a non-transient code and never calls it a budget.
pub const fn classify_budget_exhausted(last_code: u32) -> Option<PipeFault> {
    match last_code {
        ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY => Some(PipeFault {
            code: last_code,
            site: CallSite::ClientOpen,
            detail: LocallyDerivableDetail::ConnectTimedOut,
        }),
        _ => None,
    }
}

/// What an inbound peer statement contradicts. These words are **local diagnostics**, not wire words:
/// no `status`/`detail`/`code` here is ever written into the periodic payload, and the peer's own words
/// are still carried verbatim alongside. The point is to notice a self-inconsistent claim, not to
/// rewrite it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditNote {
    /// A peer framed win32 code 5 as `not_permitted`. That status has a producer (the token view) but
    /// code 5 cannot be its evidence; see this module's header.
    DeniedCodeCannotProveNotPermitted,
    /// A peer framed `ERROR_CANCELLED` as a permission refusal rather than a dismissal.
    CancelledIsNotARefusal,
    /// A peer framed "the server never existed" as "every instance is busy" or as a death.
    AbsentIsNotBusyOrDied,
}

impl AuditNote {
    pub const fn as_str(self) -> &'static str {
        match self {
            AuditNote::DeniedCodeCannotProveNotPermitted => "denied_code_cannot_prove_not_permitted",
            AuditNote::CancelledIsNotARefusal => "cancelled_is_not_a_refusal",
            AuditNote::AbsentIsNotBusyOrDied => "absent_is_not_busy_or_died",
        }
    }
}

/// Checks a peer's own `(code, status, detail)` triple against this table **without changing it**.
/// Only the `win32` code space is auditable — `protocol` codes (1001..1006) are the peer's codec
/// verdicts and carry no transport meaning at all.
pub fn audit_peer_fault(
    code: u32,
    space: crate::frames::CodeSpace,
    status: SourceStatus,
    detail: SourceDetail,
) -> Option<AuditNote> {
    if space != crate::frames::CodeSpace::Win32 {
        return None;
    }
    match code {
        ERROR_ACCESS_DENIED if status == SourceStatus::NotPermitted => {
            Some(AuditNote::DeniedCodeCannotProveNotPermitted)
        }
        ERROR_CANCELLED if detail == SourceDetail::ElevationRefused => Some(AuditNote::CancelledIsNotARefusal),
        ERROR_FILE_NOT_FOUND
            if matches!(detail, SourceDetail::PeerBusy | SourceDetail::PeerDied) =>
        {
            Some(AuditNote::AbsentIsNotBusyOrDied)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frames::CodeSpace;

    /// Every code this module knows, so a "no construction produces X" claim enumerates rather than
    /// asserts once.
    const KNOWN_CODES: [u32; 9] = [
        ERROR_FILE_NOT_FOUND,
        ERROR_ACCESS_DENIED,
        ERROR_BROKEN_PIPE,
        ERROR_SEM_TIMEOUT,
        ERROR_PIPE_BUSY,
        ERROR_NO_DATA,
        ERROR_PIPE_NOT_CONNECTED,
        ERROR_ELEVATION_REQUIRED,
        ERROR_CANCELLED,
    ];

    #[test]
    fn code_2_at_the_client_open_is_peer_absent_and_nothing_else() {
        let fault = classify(ERROR_FILE_NOT_FOUND, CallSite::ClientOpen).expect("has a cell");
        assert_eq!(fault.detail(), SourceDetail::PeerAbsent);
        assert_eq!(fault.detail_word(), "peer_absent");
        assert_eq!(fault.status(), SourceStatus::Transport);
        assert_eq!(fault.code, 2);
        assert_eq!(fault.site.as_str(), "create_file_client");
        // And it is not `peer_busy`: the two are different sentences (V-1 §1-A-1 vs §2-B case 1).
        assert_ne!(classify(2, CallSite::ClientOpen).map(|f| f.detail_word()), Some("peer_busy"));
    }

    #[test]
    fn code_231_is_peer_busy_and_measured_that_way() {
        let fault = classify(ERROR_PIPE_BUSY, CallSite::ClientOpen).expect("has a cell");
        assert_eq!(fault.detail(), SourceDetail::PeerBusy);
        assert_eq!(fault.status(), SourceStatus::Transport, "a busy peer is alive, not absent");
    }

    #[test]
    fn a_broken_or_closing_or_unconnected_pipe_is_peer_died_on_the_io_sides() {
        for code in [ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED] {
            for site in [CallSite::ReadSide, CallSite::WriteSide, CallSite::DisconnectSide] {
                let fault = classify(code, site).expect("has a cell");
                assert_eq!(fault.detail(), SourceDetail::PeerDied, "code {code} at {site:?}");
                assert_eq!(fault.status(), SourceStatus::Transport);
            }
        }
        // 109 at an open is **not** classed: no document in V-1 puts it there, and a peer-death word
        // at connect time would be an invented construction point.
        assert_eq!(classify(ERROR_BROKEN_PIPE, CallSite::ClientOpen), None);
    }

    #[test]
    fn code_1223_is_prompt_dismissed_and_can_never_become_a_permission_shortfall() {
        // §8.1 item 3, enforced over every call site this module knows.
        for site in CallSite::ALL {
            match classify(ERROR_CANCELLED, site) {
                Some(fault) => {
                    assert_eq!(fault.detail(), SourceDetail::PromptDismissed, "site {site:?}");
                    assert_eq!(fault.detail_word(), "prompt_dismissed");
                    assert_ne!(fault.detail(), SourceDetail::ElevationRefused, "site {site:?}");
                    assert_ne!(fault.status(), SourceStatus::NotPermitted, "site {site:?}");
                    assert_ne!(fault.status(), SourceStatus::DriverMissing, "site {site:?}");
                }
                None => {}
            }
        }
        // The one site that does have a cell, and the sites that must not borrow it.
        assert_eq!(
            classify(ERROR_CANCELLED, CallSite::ShellExecuteCall).map(|f| f.detail()),
            Some(SourceDetail::PromptDismissed)
        );
        assert_eq!(classify(ERROR_CANCELLED, CallSite::ReadSide), None);
        assert_eq!(classify(ERROR_CANCELLED, CallSite::ClientOpen), None);
    }

    #[test]
    fn code_5_at_every_construction_point_produces_only_an_open_refusal_never_not_permitted() {
        // Reverse enumeration: all eleven sites, not the three that happen to be in the table.
        let mut classed = 0usize;
        for site in CallSite::ALL {
            match classify(ERROR_ACCESS_DENIED, site) {
                Some(fault) => {
                    classed += 1;
                    assert!(
                        matches!(
                            fault.detail(),
                            SourceDetail::OpenRefused | SourceDetail::Ring0OpenFailed
                        ),
                        "site {site:?} produced {:?}",
                        fault.detail()
                    );
                    assert_ne!(fault.status(), SourceStatus::NotPermitted, "site {site:?}");
                    assert_ne!(fault.status(), SourceStatus::DriverMissing, "site {site:?}");
                    assert_ne!(fault.status(), SourceStatus::HardwareAbsent, "site {site:?}");
                    assert_ne!(fault.status(), SourceStatus::Ring0ChannelMissing, "site {site:?}");
                    assert_ne!(fault.detail(), SourceDetail::ElevationRefused, "site {site:?}");
                    assert_ne!(fault.detail(), SourceDetail::PromptDismissed, "site {site:?}");
                    // Only the device-open site may say the ring0 sentence.
                    if site == CallSite::DeviceOpen {
                        assert_eq!(fault.detail(), SourceDetail::Ring0OpenFailed);
                    } else {
                        assert_eq!(fault.detail(), SourceDetail::OpenRefused);
                        // …and every site that may say it **is** an open or a first use of the handle one
                        // returned. The 2026-10-18 site ruling owns `open_refused` by site, so a fifth
                        // site sneaking into this arm is a producer of a permission-class word that never
                        // asked to open anything — `shell_execute` is exactly such a site, and the row
                        // that used to list it is what this assertion now keeps out.
                        assert!(
                            matches!(
                                site,
                                CallSite::ClientOpen
                                    | CallSite::ReadSide
                                    | CallSite::WriteSide
                                    | CallSite::DisconnectSide
                            ),
                            "open_refused was produced at {site:?}, which is not an open"
                        );
                    }
                }
                None => {}
            }
        }
        assert_eq!(classed, 5, "5 is classed at exactly five sites; a different number means the table moved");
        // The server-side sites are not this crate's plane at all, so 5 there is not judged — and neither
        // is the elevation request, whose refusal word the requesting process speaks (see the arm's row).
        for site in [
            CallSite::CreateNamedPipe,
            CallSite::ConnectNamedPipe,
            CallSite::WaitNamedPipe,
            CallSite::ShellExecuteCall,
            CallSite::RegistryRead,
            CallSite::NothingSeen,
        ] {
            assert_eq!(classify(ERROR_ACCESS_DENIED, site), None, "site {site:?}");
        }
    }

    #[test]
    fn the_two_code_5_refusal_words_are_owned_by_their_sites_not_by_the_number() {
        // The 2026-10-18 site ruling, stated as a table this crate can be held to: every one of the
        // eleven call sites gets exactly one answer for code 5, and the answer is a **word of its site**
        // or no word at all. Read as a plain map, this is the assertion that goes red if a seat puts
        // `shell_execute` back into the open-refusal arm, or lifts the refusal out of the peer's plane
        // and invents a local cell for it.
        let expectation = [
            (CallSite::CreateNamedPipe, None),
            (CallSite::ConnectNamedPipe, None),
            (CallSite::WaitNamedPipe, None),
            (CallSite::ClientOpen, Some("open_refused")),
            (CallSite::ReadSide, Some("open_refused")),
            (CallSite::WriteSide, Some("open_refused")),
            (CallSite::DisconnectSide, Some("open_refused")),
            (CallSite::DeviceOpen, Some("ring0_open_failed")),
            (CallSite::ShellExecuteCall, None),
            (CallSite::RegistryRead, None),
            (CallSite::NothingSeen, None),
        ];
        assert_eq!(expectation.len(), CallSite::ALL.len(), "the table covers every site");
        let mut words = 0usize;
        for (site, expected) in expectation {
            let seen = classify(ERROR_ACCESS_DENIED, site).map(|fault| fault.detail_word());
            assert_eq!(seen, expected, "code 5 at {site:?}");
            if seen.is_some() {
                words += 1;
                let fault = classify(ERROR_ACCESS_DENIED, site).expect("the same answer twice");
                assert_eq!(fault.code, 5, "the number still travels beside the word, {site:?}");
                assert_eq!(fault.status(), SourceStatus::Transport, "{site:?}");
                assert_ne!(fault.status(), SourceStatus::NotPermitted, "{site:?}: 5 alone is no verdict about a token");
            }
        }
        assert_eq!(words, 5, "five of the eleven sites have a code-5 word, six have none");

        // The site that lost its row is not unjudged in general: the same `shell_execute` site keeps the
        // two cells that name a receipt and an operator's click, which is what makes the removal above a
        // **site-ownership** cut and not a claim that this crate ignores the elevation call.
        assert_eq!(
            classify(ERROR_CANCELLED, CallSite::ShellExecuteCall).map(|f| f.detail_word()),
            Some("prompt_dismissed")
        );
        assert_eq!(
            classify(ERROR_ELEVATION_REQUIRED, CallSite::ShellExecuteCall).map(|f| f.detail_word()),
            Some("elevation_required")
        );

        // And the word the peer speaks at that site is decodable and projectable on this side, so the
        // ruling moves the sentence to its owner without losing it: `elevation_refused` is a wire word
        // (`frames.rs` / `words.rs::DETAIL_WORDS`, row five of nine), it is simply **not** in
        // `LocallyDerivableDetail`. That is the structural half of the ownership claim.
        assert!(crate::words::DETAIL_WORDS.contains(&"elevation_refused"));
        assert_eq!(
            crate::frames::SourceDetail::from_word("elevation_refused"),
            Some(crate::frames::SourceDetail::ElevationRefused),
            "a peer may send the word and this end reads it"
        );
        let local_words: Vec<&str> = LocallyDerivableDetail::ALL.iter().map(|d| d.as_str()).collect();
        assert!(!local_words.contains(&"elevation_refused"), "and no local cell spells it");
        assert_eq!(local_words.len(), 8, "eight local details, none of them a token verdict");
    }

    #[test]
    fn elevation_refused_has_no_local_producer_at_all() {
        // Structural: the local detail type cannot name the word, so no code/site pair can produce it.
        // Enumerated off `LocallyDerivableDetail::ALL`, which is the whole enum and not a list someone
        // keeps in sync — the two words the 2026-10-18 ruling added are in it, because "elevation is
        // required" is the spelling a reader could most plausibly fold into "elevation refused".
        for detail in LocallyDerivableDetail::ALL {
            assert_ne!(detail.into_source_detail(), SourceDetail::ElevationRefused);
            assert_ne!(detail.as_str(), "elevation_refused");
        }
        for code in KNOWN_CODES {
            for site in CallSite::ALL {
                if let Some(fault) = classify(code, site) {
                    assert_ne!(fault.detail(), SourceDetail::ElevationRefused, "{code} at {site:?}");
                    assert_ne!(fault.status(), SourceStatus::NotPermitted, "{code} at {site:?}");
                    assert_ne!(fault.status(), SourceStatus::DriverMissing, "{code} at {site:?}");
                }
            }
        }
        // …and the site-scoped half of the same claim, which is what the 2026-10-18 ruling turned this
        // from "a word nobody can reach" into "a word this plane is not the owner of". The pair
        // (5, the elevation request) is the word's only legal producer **anywhere in this project**, and
        // the process that makes the request is the sidecar: `ElevationGate.ElevationDetailWord`,
        // reached from `FromShellExecuteCode(5)`. This crate has no elevation call, so `None` here is
        // not a missing cell — it is the ownership statement. The word still arrives from the peer.
        assert_eq!(
            classify(ERROR_ACCESS_DENIED, CallSite::ShellExecuteCall),
            None,
            "the elevation request's 5 is the peer's sentence, never an open_refused from this end"
        );
        assert!(
            crate::frames::SourceDetail::from_word("elevation_refused").is_some(),
            "and the decode side still knows the word, so the peer can say it to this process"
        );
    }

    #[test]
    fn code_121_is_connect_timed_out_and_borrows_no_other_connect_word() {
        let fault = classify(ERROR_SEM_TIMEOUT, CallSite::WaitNamedPipe).expect("has a cell");
        assert_eq!(fault.detail(), SourceDetail::ConnectTimedOut);
        assert_eq!(fault.detail_word(), "connect_timed_out");
        assert_eq!(fault.status(), SourceStatus::Transport, "a waited-out budget is a transport fact");
        assert_eq!(fault.code, 121, "the raw code still travels with the word");
        // Reverse enumeration over every site: 121 never becomes a busy/absent/death sentence, and
        // never a permission one.
        for site in CallSite::ALL {
            match classify(ERROR_SEM_TIMEOUT, site) {
                Some(f) => {
                    assert_eq!(f.detail(), SourceDetail::ConnectTimedOut, "site {site:?}");
                    assert_ne!(f.detail(), SourceDetail::PeerBusy, "site {site:?}");
                    assert_ne!(f.detail(), SourceDetail::PeerAbsent, "site {site:?}");
                    assert_ne!(f.detail(), SourceDetail::PeerDied, "site {site:?}");
                    assert_ne!(f.status(), SourceStatus::NotPermitted, "site {site:?}");
                }
                None => {}
            }
        }
        assert_eq!(classify(ERROR_SEM_TIMEOUT, CallSite::ClientOpen), None, "no open-site measurement");
    }

    #[test]
    fn the_budget_that_our_client_runs_out_shares_the_timeout_word_and_steals_no_other() {
        // Forward, over the whole transient set `Pipe::connect` can be waiting on when the budget ends:
        // one judgement, one word, and the raw code kept.
        for code in TRANSIENT_CONNECT_CODES {
            let fault = classify_budget_exhausted(code).expect("a budget-ended transient code is judged");
            assert_eq!(fault.detail(), SourceDetail::ConnectTimedOut, "code {code}");
            assert_eq!(fault.detail_word(), "connect_timed_out", "code {code}");
            assert_eq!(fault.status(), SourceStatus::Transport, "code {code}");
            assert_eq!(fault.code, code, "the last code still travels, so 2 and 231 stay separable in the diagnostic slot");
            assert_eq!(fault.site.as_str(), "create_file_client", "the site is the open we were retrying");
        }
        // The deliberate divergence from the bare code: `(2, create_file_client)` on its own is the
        // kernel's "no instance exists"; the same code under an arm that only exists once the budget
        // ended is this client's "I stopped waiting". Ruled 2026-10-18, so the two must NOT agree.
        assert_eq!(classify(ERROR_FILE_NOT_FOUND, CallSite::ClientOpen).map(|f| f.detail()), Some(SourceDetail::PeerAbsent));
        assert_eq!(classify(ERROR_PIPE_BUSY, CallSite::ClientOpen).map(|f| f.detail()), Some(SourceDetail::PeerBusy));
        assert_eq!(classify_budget_exhausted(ERROR_FILE_NOT_FOUND).map(|f| f.detail()), Some(SourceDetail::ConnectTimedOut));
        assert_eq!(classify_budget_exhausted(ERROR_PIPE_BUSY).map(|f| f.detail()), Some(SourceDetail::ConnectTimedOut));

        // Reverse enumeration ①: every code this module knows, judged as if a budget had ended on it.
        // A non-transient code answers `None` — no budget can end on it — and a transient one answers
        // only the timeout word. The four forbidden spellings are the four foldings a reader could
        // reach for: 没起 (peer_absent), 起了但不答 (peer_busy), 权限不足 (not_permitted), 没试过
        // (never_tried). The last is the loudest lie: this client tried, repeatedly.
        for code in KNOWN_CODES {
            let judged = classify_budget_exhausted(code);
            if TRANSIENT_CONNECT_CODES.contains(&code) {
                let fault = judged.expect("transient codes are judged");
                assert_ne!(fault.detail(), SourceDetail::PeerAbsent, "code {code}: 没起 and 起了不答 are two cells (§8.1 item 2)");
                assert_ne!(fault.detail(), SourceDetail::PeerBusy, "code {code}");
                assert_ne!(fault.detail(), SourceDetail::PeerDied, "code {code}: the budget ending is not a death");
                assert_ne!(fault.status(), SourceStatus::NotPermitted, "code {code}: no token was judged here");
                assert_ne!(fault.status(), SourceStatus::NeverTried, "code {code}: this client did try");
                assert_eq!(fault.status(), SourceStatus::Transport, "code {code}");
            } else {
                assert!(judged.is_none(), "code {code} never keeps a budget waiting, so nothing is judged here");
            }
        }
        // Reverse enumeration ②: `never_tried` and `not_permitted` are **status** words, and a
        // `PipeFault` answers exactly one status — so neither is even spellable from a budget judgement.
        // Enumerating all eight local details makes that a table property rather than a sentence.
        for detail in [
            LocallyDerivableDetail::PeerAbsent,
            LocallyDerivableDetail::PeerBusy,
            LocallyDerivableDetail::PeerDied,
            LocallyDerivableDetail::OpenRefused,
            LocallyDerivableDetail::Ring0OpenFailed,
            LocallyDerivableDetail::PromptDismissed,
            LocallyDerivableDetail::ConnectTimedOut,
            LocallyDerivableDetail::ElevationRequired,
        ] {
            assert_ne!(detail.as_str(), "never_tried");
            assert_ne!(detail.as_str(), "not_permitted");
            assert!(crate::words::DETAIL_WORDS.contains(&detail.as_str()), "{detail:?} spells a word the table does not have");
        }
        // And no new word came in: the ruling reused an existing cell, so both cross-end tables keep
        // their frozen lengths.
        assert!(crate::words::DETAIL_WORDS.contains(&"connect_timed_out"));
        assert_eq!(crate::words::DETAIL_WORDS.len(), 9, "the ruling added no detail word");
        assert_eq!(crate::words::STATUS_WORDS.len(), 7, "the ruling added no status word");
    }

    #[test]
    fn code_740_is_elevation_required_and_never_a_permission_claim_or_a_dismissal() {
        let fault = classify(ERROR_ELEVATION_REQUIRED, CallSite::ShellExecuteCall).expect("has a cell");
        assert_eq!(fault.detail(), SourceDetail::ElevationRequired);
        assert_eq!(fault.detail_word(), "elevation_required");
        // The two foldings the main-session ruling named and forbade, plus the third most plausible:
        // 740 is "this machine requires elevation for this operation", not the peer's token verdict,
        // not the operator's click, and not a refusal of a token.
        assert_ne!(fault.detail(), SourceDetail::PromptDismissed);
        assert_ne!(fault.detail(), SourceDetail::ElevationRefused);
        assert_ne!(fault.detail(), SourceDetail::OpenRefused);
        assert_ne!(fault.status(), SourceStatus::NotPermitted, "self-report only (ruling 12)");
        assert_eq!(fault.status(), SourceStatus::Transport);
        // Reverse enumeration: at no other site may 740 borrow `prompt_dismissed` or `open_refused`.
        let mut classed = 0usize;
        for site in CallSite::ALL {
            match classify(ERROR_ELEVATION_REQUIRED, site) {
                Some(f) => {
                    classed += 1;
                    assert_eq!(f.detail(), SourceDetail::ElevationRequired, "site {site:?}");
                    assert_ne!(f.detail(), SourceDetail::PromptDismissed, "site {site:?}");
                    assert_ne!(f.status(), SourceStatus::NotPermitted, "site {site:?}");
                }
                None => {}
            }
        }
        assert_eq!(classed, 1, "740 is classed at exactly one site; a different number means the table moved");
    }

    #[test]
    fn the_local_plane_only_ever_answers_transport() {
        for code in KNOWN_CODES {
            for site in CallSite::ALL {
                if let Some(fault) = classify(code, site) {
                    assert_eq!(fault.status(), SourceStatus::Transport, "{code} at {site:?}");
                    assert_eq!(fault.code_space(), CodeSpace::Win32);
                }
            }
        }
    }

    #[test]
    fn codes_without_a_cell_stay_uncoded_instead_of_borrowing_a_word() {
        // 121 is a waited-out budget, not a permission fact and not a busy peer. It has **one** cell
        // since the 2026-10-18 ruling (`wait_named_pipe`); the other sites must not borrow it, and the
        // open site in particular has no measurement behind it.
        assert_eq!(classify(ERROR_SEM_TIMEOUT, CallSite::WaitNamedPipe).map(|f| f.detail_word()), Some("connect_timed_out"));
        assert_eq!(classify(ERROR_SEM_TIMEOUT, CallSite::ClientOpen), None, "no 121 measured at an open");
        assert_eq!(classify(ERROR_SEM_TIMEOUT, CallSite::DeviceOpen), None);
        // 740 likewise has exactly one cell (the elevation call) and no other site may read it.
        assert_eq!(classify(ERROR_ELEVATION_REQUIRED, CallSite::ShellExecuteCall).map(|f| f.detail_word()), Some("elevation_required"));
        assert_eq!(classify(ERROR_ELEVATION_REQUIRED, CallSite::ClientOpen), None);
        assert_eq!(classify(ERROR_ELEVATION_REQUIRED, CallSite::DeviceOpen), None);
        // An unknown code is not "peer died", not "connect timed out" and not "elevation required".
        for site in CallSite::ALL {
            assert_eq!(classify(4242, site), None, "site {site:?}");
        }
    }

    #[test]
    fn a_peer_framing_code_5_as_not_permitted_is_noticed_not_rewritten() {
        let note = audit_peer_fault(
            ERROR_ACCESS_DENIED,
            CodeSpace::Win32,
            SourceStatus::NotPermitted,
            SourceDetail::OpenRefused,
        )
        .expect("the inconsistency is reported");
        assert_eq!(note, AuditNote::DeniedCodeCannotProveNotPermitted);
        assert_eq!(note.as_str(), "denied_code_cannot_prove_not_permitted");
        // The honest peer shape: 5 with the open-refusal word and a transport status passes.
        assert_eq!(
            audit_peer_fault(5, CodeSpace::Win32, SourceStatus::Transport, SourceDetail::OpenRefused),
            None
        );
        // A protocol-space code is the peer's codec verdict, never audited as transport.
        assert_eq!(
            audit_peer_fault(5, CodeSpace::Protocol, SourceStatus::NotPermitted, SourceDetail::OpenRefused),
            None,
            "1001..1006 do not live in this integer space"
        );
        assert_eq!(
            audit_peer_fault(ERROR_CANCELLED, CodeSpace::Win32, SourceStatus::Transport, SourceDetail::ElevationRefused),
            Some(AuditNote::CancelledIsNotARefusal)
        );
        assert_eq!(
            audit_peer_fault(ERROR_FILE_NOT_FOUND, CodeSpace::Win32, SourceStatus::Transport, SourceDetail::PeerBusy),
            Some(AuditNote::AbsentIsNotBusyOrDied)
        );
        // And the audit never *changes* a word: the caller still carries what the peer said.
        let carried = SourceStatus::NotPermitted;
        assert_eq!(carried, SourceStatus::NotPermitted);
    }

    #[test]
    fn the_call_site_table_matches_the_peer_word_list() {
        let words: Vec<&str> = CallSite::ALL.iter().map(|site| site.as_str()).collect();
        assert_eq!(words, crate::words::CALL_SITE_WORDS.to_vec());
    }
}
