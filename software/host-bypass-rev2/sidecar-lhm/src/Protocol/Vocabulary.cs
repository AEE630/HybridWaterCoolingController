using System;
using System.Collections.Generic;
using System.Linq;

namespace SidecarLhm.Protocol;

/// <summary>
/// The closed <c>source.status</c> word set, spelled byte-for-byte as the Rust side already spells
/// it (anchor: <c>bypass-gui/src/dto.rs::SourceStatus::as_str</c>, read in this session at HEAD
/// <c>834a33a</c>). Nothing here is invented: adding, dropping or re-spelling a word is a contract
/// change that belongs to the payload owner, not to this scaffold. Since 2026-10-18 the copy below is
/// also checked against the live Rust declarations by self-test C07, so this transcription cannot rot
/// into a second spelling of the same set. This table is **seven and stays seven**: the 2026-10-18
/// ruling widened <c>source.detail</c>, not the status set (<see cref="DetailWords"/>).
/// </summary>
public static class StatusWords
{
    public const string Live = "live";
    public const string Transport = "transport";
    public const string HardwareAbsent = "hardware_absent";
    public const string Ring0ChannelMissing = "ring0_channel_missing";
    public const string DriverMissing = "driver_missing";
    public const string NotPermitted = "not_permitted";
    public const string NeverTried = "never_tried";

    public static IReadOnlyList<string> All { get; } = new[]
    {
        Live, Transport, HardwareAbsent, Ring0ChannelMissing, DriverMissing, NotPermitted, NeverTried,
    };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>
/// The closed <c>source.detail</c> word set, spelled byte-for-byte as the Rust side spells it. The
/// spelling has two owners and the gate now reads **both** off disk instead of trusting a copy made in
/// a document: <c>bypass-gui/src/dto.rs::SourceDetail::as_str</c> (the payload contract, the owner) and
/// <c>bypass-pipe/src/words.rs::DETAIL_WORDS</c> (the pipe client's transcription of it). Self-test C08
/// parses the two declarations and compares symmetric differences in both directions against
/// <see cref="All"/>, so "one side widened a word and the other did not" cannot stay green any more —
/// that is the gap P3-S-4b measured on 2026-10-18 and P3-CLOSE-A closed the same day.
/// Ruling 8.1 item 3 is what keeps <c>prompt_dismissed</c> and <c>elevation_refused</c> two words:
/// dismissal is the operator's intent, refusal is a verdict about the request. The 2026-10-18 ownership
/// ruling adds the third of the mutually irreducible three, <c>elevation_required</c> — a receipt that
/// the operation needs elevation says neither of the other two. No pair of them may be merged; merging
/// would make one sentence out of two different events.
///
/// **Nine since 2026-10-18.** The last two rows were appended, never inserted, by P3-CLOSE-A so the set
/// matches `dto.rs`'s declaration order exactly:
/// * <see cref="ConnectTimedOut"/> — a connect-side wait ran past its budget (win32 `121` measured at a
///   wait on the Rust client's side, plus that client's own expired `Pipe::connect` budget).
/// * <see cref="ElevationRequired"/> — this machine answered that the operation requires elevation
///   (win32 `740` at the elevation call — the number that call is documented to return for this case;
///   P3-CLOSE-D records that it has **not** been observed here, because no elevation call has been made).
///
/// Producer accounting, stated per row because the table alone cannot say it and a seat that only
/// widens a table cannot tell which words its own machine can reach. **Two of those rows are refusals of
/// the same number, win32 `5`, and the 2026-10-18 site ruling owns them by the observation point, not by
/// the code**: the only legal producers are (5 at an elevation request) for
/// <see cref="ElevationRefused"/> and (5 at an open or a create-instance of an object) for
/// <see cref="OpenRefused"/>, and a producer that reads the number without its site is a defect, not a
/// shorter table. The whole ownership table — word, site, code, whether this machine can reach it, and
/// the case that pins it — is in `scratch/plan/p3-86-elevation-site-2026-10-18.md` §2, and `C56`/`C57`
/// re-read it off the shipped code every run.
///
/// * <see cref="ElevationRequired"/> — **has its owner now, and it is the same cell on both ends.**
///   The construction point is <c>ElevationGate.ElevationDetailWord</c>, reached from the win32 number
///   the elevation call returns: `740` means "this machine answered that the operation requires
///   elevation", and the Rust client already spells that pair
///   (`bypass-pipe/src/winerror.rs::classify`, <c>(740, shell_execute) =&gt; elevation_required</c>).
///   Until P3-CLOSE-D this side rendered the same 740 as <see cref="ElevationRefused"/> — one code
///   spelled as two different words on the two ends — and the ownership ruling made it one word again.
///   What is **not** claimed: the elevation call has never been executed on this machine (no UAC prompt
///   was raised, and <c>SelfRestart</c>'s own header registers that branch as unexercised), so the word
///   has a code-level cell and no live sample. That gap is a bench item, not a vocabulary fix.
/// * <see cref="ElevationRefused"/> — **produced at exactly one site, and that site is on this machine.**
///   The row used to be annotated "no live producer on either end", which was half true and therefore
///   misleading: what is true is that the word has a producer **at the elevation-request site** —
///   `ElevationGate.ElevationDetailWord(shell_execute, 5)`, reached from `SelfRestart.TryRestart`'s
///   `ShellExecuteExW`, which `Program.Serve` runs when the operator passes `--on-elevation restart` —
///   and **no producer at any other site**, on either end. `winerror::classify` no longer gives
///   `shell_execute` a code-5 cell at all (its module header states why: this crate never makes the
///   request whose refusal the word reports, and `dto.rs::SourceDetail` freezes that no local win32 code
///   states a verdict about a token), so the word reaches the Rust panel only as a **peer** claim on an
///   `error` frame. What is still not claimed is an *observation*: `ShellExecuteExW` has never been
///   called on this machine in this project, so the cell is live in code and unmeasured in fact, which is
///   the bench item §3-A-2 / §3-D item 1 of the research document already registers (deny-by-policy is
///   documented to answer `5`, cancelling answers `1223`, and which of the two a real refusal returns
///   here has not been run).
/// * <see cref="OpenRefused"/> — the refusal word **of an open**: win32 `5` seen while opening an object
///   or creating an instance of one. `PipeFacts.Classify` words it at exactly `create_file_client` and
///   `create_named_pipe` (measured by `C56` half 2), and the Rust client's `winerror::classify` at those
///   plus the read / write / disconnect calls on the handle such an open returned (`C56` half 4 reads its
///   arm from disk). `5` at the device open is <see cref="Ring0OpenFailed"/>, and `5` at an elevation
///   request is <see cref="ElevationRefused"/>: three sites, three sentences, one number — which is the
///   same reason the 5 alone can never produce <see cref="StatusWords.NotPermitted"/> (ruling 12, `C30`,
///   and `winerror::audit_peer_fault`'s `denied_code_cannot_prove_not_permitted`).
/// * <see cref="PromptDismissed"/> — 1223 at the elevation call, the operator's own click. Kept apart
///   from the two above by §8.1 item 3: **the three words are mutually irreducible** — a receipt that
///   elevation is required, a refusal of a request, and a cancellation are three different events, and
///   merging any pair would make one sentence out of two.
/// * <see cref="ConnectTimedOut"/> — the 2026-10-18 ruling says this word's observation is "waited past
///   the budget, nothing answered", and it names two producers: kernel `121` at a connect-side wait and
///   the Rust client's own expired <c>Pipe::connect</c> budget. Both landed on the Rust side
///   (<c>winerror.rs::classify</c> and <c>classify_budget_exhausted</c>). **This side is still on the
///   older cell:** the only `121` this project names is <c>PipeFacts</c>'s
///   <c>(wait_named_pipe, 121) =&gt; no_pending_listener + peer_busy</c>, which the transport seat ruled
///   and <c>C55</c> re-reads each run. So `121` is the remaining case of one code spelled two ways on
///   two ends. Moving a ruled mapping is the transport seat's and the main session's call, not this
///   seat's, so the disagreement is registered rather than quietly resolved — and the reason the cell
///   is not simply re-pointed here is that the sidecar is the pipe **server**: it has no retry-budget
///   arm to fold into the word, and a wait it observes is "no pending listener", which its own life
///   table says with its own word.
/// * The seven rows this table had before the ruling are unchanged in spelling, in count and in
///   construction point; so are the seven <c>source.status</c> words in <see cref="StatusWords"/>.
///   Widening a table changes what this side may say and what its decoder accepts; it does not, on its
///   own, put a word on the wire. **The 2026-10-18 site ruling widened nothing**: it moved producers onto
///   their own sites, deleted one unattributed fallback, and left all nine rows and all seven status
///   rows exactly as spelled.
/// </summary>
public static class DetailWords
{
    public const string PeerAbsent = "peer_absent";
    public const string PeerBusy = "peer_busy";
    public const string PeerDied = "peer_died";

    /// The refusal of **an open**: win32 `5` seen while opening an object or creating an instance of one
    /// (and on the read / write / disconnect calls on the handle such an open returned). Owned by that
    /// site since the 2026-10-18 site ruling, which is the reason <c>SelfRestart.DescribeAttempt</c>
    /// stopped using this word as its default and <c>winerror::classify</c> stopped listing
    /// <c>shell_execute</c> among its sites: an elevation request is not an open.
    public const string OpenRefused = "open_refused";

    /// The word for "an elevation request was made and came back refused" — win32 `5` **at the elevation
    /// request itself**, read by the process that made it. One construction point in the project
    /// (<c>ElevationGate.ElevationDetailWord</c>, and `C56` enumerates every site on both ends to prove
    /// no second one exists). The row stays whether or not this machine has been able to run the call
    /// yet: the payload contract is owned by <c>dto.rs</c>, and this side must keep *accepting* the word
    /// a peer may send. Keeping it costs nothing; deleting it would be a contract change.
    public const string ElevationRefused = "elevation_refused";

    /// The operator's own cancellation (win32 1223 at the elevation call). Neither of the two elevation
    /// verdicts above; §8.1 item 3.
    public const string PromptDismissed = "prompt_dismissed";
    public const string Ring0OpenFailed = "ring0_open_failed";

    /// Win32 `121` at a connect-side wait, and the Rust client's own expired connect budget. This side
    /// has no cell that spells it yet — see the class comment's registered divergence.
    public const string ConnectTimedOut = "connect_timed_out";

    /// Win32 `740` at the elevation call: the machine answered that the operation requires elevation.
    /// Since P3-CLOSE-D this word has the same owner on both ends
    /// (<c>ElevationGate.ElevationDetailWord</c> ⇔ <c>winerror.rs::classify</c>), and it is **not**
    /// reachable from a token view or from an operator's click.
    public const string ElevationRequired = "elevation_required";

    public static IReadOnlyList<string> All { get; } = new[]
    {
        PeerAbsent, PeerBusy, PeerDied, OpenRefused, ElevationRefused, PromptDismissed, Ring0OpenFailed,
        ConnectTimedOut, ElevationRequired,
    };

    /// The two rows P3-CLOSE-A appended on 2026-10-18 to match `dto.rs`. Named as a set so a gate can
    /// talk about *these two* words without hard-coding spellings a later seat could re-use.
    public static IReadOnlyList<string> RowsAddedByThe2026_10_18Ruling { get; } = new[] { ConnectTimedOut, ElevationRequired };

    /// The seven words this project had before the 2026-10-18 ruling, in their original order. This is a
    /// **history** set, not a producer set: whether a row can be spelled today, and *from which site*, is
    /// what self-test C55 enumerates (it distinguishes "has a code-level cell a call this project makes
    /// can reach" from "has a cell at a call this machine has never run" from "no cell at all"), and the
    /// 2026-10-18 site ruling re-cut the middle of those three for <see cref="ElevationRefused"/>: it now
    /// has exactly one producer, at one named site, on this machine.
    public static IReadOnlyList<string> OriginalSeven { get; } = new[]
    {
        PeerAbsent, PeerBusy, PeerDied, OpenRefused, ElevationRefused, PromptDismissed, Ring0OpenFailed,
    };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>
/// Per-channel four-state word. This table is NEW in round 3 and is NOT one of the two pinned sets
/// above; it is registered for P3-R-PIPE in the seat's delivery document. Three words are the whole
/// table on purpose: "node exists and the library gave nothing", "the sidecar cannot tell", and
/// "a value came out of a successful update". A fourth word would be a claim.
/// </summary>
public static class ValidityWords
{
    public const string Measured = "measured";
    public const string NodeNoValue = "node_no_value";
    public const string UnknownState = "unknown_state";

    public static IReadOnlyList<string> All { get; } = new[] { Measured, NodeNoValue, UnknownState };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>
/// Handshake self-report state. <c>no_producer</c> is the honest cell for a library build that does
/// not export the fact at all — measured: <c>LibreHardwareMonitorLib 0.9.4</c> has no
/// <c>LibreHardwareMonitor.PawnIo</c> namespace (CS0234), so on that build both driver values are
/// <c>no_producer</c> and must never be rendered as <c>false</c>.
/// </summary>
public static class SelfReportStateWords
{
    public const string SelfReported = "self_reported";
    public const string NoProducer = "no_producer";

    public static IReadOnlyList<string> All { get; } = new[] { SelfReported, NoProducer };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>Frame discriminators of the line protocol. One word per line, closed set.</summary>
public static class MsgTagWords
{
    public const string Hello = "hello";
    public const string Sample = "sample";
    public const string Bye = "bye";
    public const string Error = "error";
    public const string Diag = "diag";

    public static IReadOnlyList<string> All { get; } = new[] { Hello, Sample, Bye, Error, Diag };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);

    /// The frames that recur on a cadence. Ruling 2 ("verbatim error text does not enter the
    /// periodic payload") is enforced against exactly this set; <c>diag</c> is the one-shot slot.
    public static bool IsPeriodic(string tag) =>
        tag == Hello || tag == Sample || tag == Bye || tag == Error;
}

/// <summary>
/// `bye` reasons. New in round 3, registered for P3-R-PIPE: the pinned detail set describes failures,
/// and a clean shutdown is not a failure, so borrowing a word from it would be a false claim.
/// </summary>
public static class ByeReasonWords
{
    public const string OperatorRequested = "operator_requested";
    public const string SessionEnd = "session_end";

    public static IReadOnlyList<string> All { get; } = new[] { OperatorRequested, SessionEnd };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>
/// Protocol-level error classes for frames this side could not build or read. Distinct from
/// <see cref="DetailWords"/> because those describe transport/permission events, not a malformed
/// line. Every class has its own integer code in <see cref="ProtocolCodes"/> so a peer never has to
/// read prose to know which check fired.
/// </summary>
public static class ProtocolErrorClassWords
{
    public const string UnknownMsg = "unknown_msg";
    public const string MissingField = "missing_field";
    public const string DuplicateKey = "duplicate_key";
    public const string BadWord = "bad_word";
    public const string BadValue = "bad_value";
    public const string NullInReadingSlot = "null_in_reading_slot";

    public static IReadOnlyList<string> All { get; } = new[]
    {
        UnknownMsg, MissingField, DuplicateKey, BadWord, BadValue, NullInReadingSlot,
    };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>
/// Numeric error codes. Win32 codes travel as themselves (measured table in
/// <c>scratch/plan/research-named-pipe-elevation-2026-10-17.md</c> §2-A-2/§3-A: 2, 5, 121, 231, 232,
/// 233, 740, 1223 — with the documented limit that 5 cannot tell "policy refused elevation" from
/// "device open refused", so the two must stay separated by <c>detail</c>, never by <c>code</c>).
/// Protocol codes are this table, in a separate code space, because 1..999 is not ours to reinterpret.
/// </summary>
public static class ProtocolCodes
{
    public const int UnknownMsg = 1001;
    public const int MissingField = 1002;
    public const int DuplicateKey = 1003;
    public const int BadWord = 1004;
    public const int BadValue = 1005;
    public const int NullInReadingSlot = 1006;

    public static IReadOnlyList<int> All { get; } = new[]
    {
        UnknownMsg, MissingField, DuplicateKey, BadWord, BadValue, NullInReadingSlot,
    };
}

/// <summary>Which integer space a frame's `code` came from.</summary>
public static class CodeSpaceWords
{
    public const string Win32 = "win32";
    public const string Protocol = "protocol";

    public static IReadOnlyList<string> All { get; } = new[] { Win32, Protocol };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>The handshake carries no identity proof; this word says so inside the payload.</summary>
public static class IdentityWords
{
    public const string Unverified = "unverified";

    public static IReadOnlyList<string> All { get; } = new[] { Unverified };

    /// Added by P3-S-4a for registered §8 item 8: this was the one vocabulary table with no pin-check
    /// on either side of the codec, so an inbound <c>"identity":"verified"</c> decoded. The check is the
    /// gap; **no word was added, removed or re-spelled** — the table is still the one word above.
    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>Units the reading slots may name. A unit is data, not prose.</summary>
public static class UnitWords
{
    public const string Watt = "w";
    public const string Celsius = "c";
    public const string RevolutionsPerMinute = "rpm";
    public const string Percent = "percent";
    public const string Millivolt = "mv";
    public const string Volt = "v";
    public const string Megahertz = "mhz";
    public const string Gigabyte = "gb";
    public const string Decibel = "db";
    public const string Millisecond = "ms";

    /// The reading exists but this table has no word for its unit yet. A value with a guessed unit
    /// would be the worse lie, so the absence gets its own word instead of a dropped node.
    public const string NoUnitWord = "no_unit_word";

    public static IReadOnlyList<string> All { get; } = new[]
    {
        Watt, Celsius, RevolutionsPerMinute, Percent, Millivolt, Volt, Megahertz, Gigabyte, Decibel, Millisecond, NoUnitWord,
    };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>Where a version string came from. Never a literal written into this source file.</summary>
public static class VersionBasisWords
{
    public const string LoadedAssemblyFileVersion = "loaded_assembly_file_version";
    public const string LoadedAssemblyNameVersion = "loaded_assembly_name_version";

    /// Neither read produced a string. Spelled as its own word because "unavailable" contains the
    /// banned token `ble` — that is one of the spellings this wave has already proved unusable.
    public const string NoVersionFact = "no_version_fact";

    public static IReadOnlyList<string> All { get; } = new[] { LoadedAssemblyFileVersion, LoadedAssemblyNameVersion, NoVersionFact };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>
/// Fact A of the main-session ruling: **this process** tried to open the ring0 device object and what
/// came back. The two failure words are the **already pinned spellings** (<c>ring0_channel_missing</c>
/// from the status table, <c>ring0_open_failed</c> from the detail table) because the ruling says the
/// return code must land in the existing machine words, and a third spelling for the same fact would
/// be the same statement made twice.
///
/// The boundary that makes this table necessary: win32 code 5 is tri-ambiguous (access check failed /
/// pipe instance attributes differ / <c>FILE_FLAG_FIRST_PIPE_INSTANCE</c> conflict all yield 5), so 5
/// produces <c>ring0_open_failed</c> and **nothing else** — in particular never <c>not_permitted</c>,
/// whose only producer is the token view (<see cref="TokenElevationWords"/>).
/// </summary>
public static class Ring0ProbeWords
{
    public const string ChannelOpen = "ring0_channel_open";
    public const string ChannelMissing = StatusWords.Ring0ChannelMissing;
    public const string OpenRefused = DetailWords.Ring0OpenFailed;
    public const string ProbeNotRun = "ring0_probe_not_run";

    /// A code came back and the classification table above has no cell for it. This is a **not-judged**
    /// word, not a failure word: the number still travels with it, and nothing may read it as false.
    public const string CodeNotClassified = "ring0_code_not_classified";

    public static IReadOnlyList<string> All { get; } = new[]
    {
        ChannelOpen, ChannelMissing, OpenRefused, ProbeNotRun, CodeNotClassified,
    };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>
/// Fact B of the same ruling: was the driver ever installed, read as an existence question about the
/// service key and the driver-store path. It is a **separate plane** from fact A and from a pipe
/// disconnect, and the three must never collapse into one another (ruling 12 / §8.1 item 2).
/// </summary>
public static class PresenceFactWords
{
    public const string ServicePresent = "driver_service_present";
    public const string ServiceAbsent = "driver_service_absent";
    public const string ServiceNotRead = "driver_service_not_read";
    public const string StorePresent = "driver_store_present";
    public const string StoreAbsent = "driver_store_absent";
    public const string StoreNotRead = "driver_store_not_read";

    public static IReadOnlyList<string> All { get; } = new[]
    {
        ServicePresent, ServiceAbsent, ServiceNotRead, StorePresent, StoreAbsent, StoreNotRead,
    };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>
/// The token view: what *this process's access token* says about its own elevation state. This is the
/// only plane allowed to produce <see cref="StatusWords.NotPermitted"/>, and it does so without a
/// win32 code, because it is read from <c>GetTokenInformation</c>, not from a failed access check.
/// </summary>
public static class TokenElevationWords
{
    public const string Elevated = "elevated";
    public const string Limited = "limited";
    public const string DefaultToken = "default_token";
    public const string TokenNotRead = "token_not_read";

    public static IReadOnlyList<string> All { get; } = new[] { Elevated, Limited, DefaultToken, TokenNotRead };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>
/// What the elevation path decided and did — a **different plane** from the detail word a frame
/// carries, and P3-CLOSE-D says so explicitly because the two used to be read as one.
/// <c>prompt_dismissed</c> is the operator's intent; §8.1 item 3 keeps it apart from
/// <c>elevation_refused</c>, and the 2026-10-18 ownership ruling keeps both apart from
/// <c>elevation_required</c>. What the action plane answers is "what does this process do next", so
/// win32 <c>5</c> and <c>740</c> legitimately share <see cref="RefusedByPolicy"/> (neither got the
/// token elevated, both leave with <c>ElevationGate.ExitElevationRefused</c> = 67) — and equally
/// legitimately *split* on the detail plane, because the machine said two different things about them.
/// The mapping from **(the site and the number)** to the detail word lives in one place,
/// <c>ElevationGate.ElevationDetailWord</c>, and it takes the site as an argument since the 2026-10-18
/// site ruling.
/// Note the alias below: this plane's word for a refusal borrows the detail table's spelling. The
/// ruling closed the question that borrowing used to register as 待裁 — is the alias legitimate? — in
/// the affirmative and with a reason: the action word and the detail word now have the **same** owner
/// site, the elevation request, so <c>elevation_refused</c> on this plane is not a detail word nobody can
/// reach but the same sentence at the one site that may speak it. The alias would go wrong the day some
/// other plane reached for <see cref="RefusedByPolicy"/>, and that is what <c>C57</c> pins: 67 has two
/// producing numbers, one site, one shipped route (<c>Serve</c> behind <c>--on-elevation restart</c>),
/// and no <c>ElevationGate.Decide</c> branch can leave with it.
/// <c>non_interactive</c> is the deterministic failure exit
/// for a context with no desktop: the process reports and leaves instead of prompting indefinitely.
/// Nothing here claims anything about how many prompts an operator sees.
/// </summary>
public static class ElevationActionWords
{
    public const string NotRequired = "not_required";
    public const string NotAttempted = "not_attempted";
    public const string RestartIssued = "self_restart_issued";
    public const string PromptDismissed = DetailWords.PromptDismissed;
    public const string RefusedByPolicy = DetailWords.ElevationRefused;
    public const string LaunchTargetMissing = "launch_target_missing";
    public const string NonInteractive = "non_interactive";
    public const string RestartIneffective = "self_restart_ineffective";
    public const string RestartFailedOther = "self_restart_failed_other";

    public static IReadOnlyList<string> All { get; } = new[]
    {
        NotRequired, NotAttempted, RestartIssued, PromptDismissed, RefusedByPolicy,
        LaunchTargetMissing, NonInteractive, RestartIneffective, RestartFailedOther,
    };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>Which call a win32 code came out of. Codes are not self-describing, so the call site is
/// the only thing that keeps code 5 from meaning three different sentences in one payload. This table
/// names calls, not planes: the elevation call and the device open live in it for the same reason the
/// pipe calls do.
///
/// Since the 2026-10-18 site ruling the site is not merely explanatory, it is **half of the key**: a
/// producer carries its own site and the word is read off the pair. `shell_execute`'s 5 is
/// <see cref="DetailWords.ElevationRefused"/>, and only the process that made the request may say it
/// (<c>ElevationGate.AssertPermissionWordSource</c> admits that one site and nothing else, not even
/// "no site at all"); the open / create-instance / handle-use sites' 5 is
/// <see cref="DetailWords.OpenRefused"/>; <c>device_open</c>'s is
/// <see cref="DetailWords.Ring0OpenFailed"/>; and a 5 whose site is not stated produces **no**
/// refusal-class word anywhere in this project — which is the input <c>C56</c> feeds both ends to
/// prove it.</summary>
public static class CallSiteWords
{
    public const string CreateNamedPipe = "create_named_pipe";
    public const string ConnectNamedPipe = "connect_named_pipe";
    public const string WaitNamedPipe = "wait_named_pipe";
    public const string ClientOpen = "create_file_client";
    public const string ReadSide = "read_pipe";
    public const string WriteSide = "write_pipe";
    public const string DisconnectSide = "disconnect_pipe";
    public const string DeviceOpen = "device_open";

    /// `ShellExecuteExW` — the elevation request itself, and therefore **the only site at which a win32
    /// `5` may be read as <see cref="DetailWords.ElevationRefused"/>**. This project makes exactly one
    /// such request (<c>SelfRestart.TryRestart</c>), behind <c>Program.Serve</c>'s
    /// <c>--on-elevation restart</c> guard; the Rust client names the site in its own table but has no
    /// code-5 cell for it, because it never calls the API.
    public const string ShellExecuteCall = "shell_execute";
    public const string RegistryRead = "registry_read";
    public const string NothingSeen = "nothing_seen";

    public static IReadOnlyList<string> All { get; } = new[]
    {
        CreateNamedPipe, ConnectNamedPipe, WaitNamedPipe, ClientOpen, ReadSide, WriteSide,
        DisconnectSide, DeviceOpen, ShellExecuteCall, RegistryRead, NothingSeen,
    };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>
/// One word per misjudgment class listed in V-1 §2-B (seven of them), plus the states that are not
/// misjudgments but must still be distinguishable. The whole point of the table is that "the server is
/// up and no one can reach it" and "the server is not up" are different words: a peer may never read
/// one of these as the other, and none of them may be used for a ring0 fact or the reverse.
/// </summary>
public static class PipeLifeWords
{
    /// Class 1: instance cap reached, every instance connected. Server alive.
    public const string InstancesAllBusy = "instances_all_busy";

    /// Class 2: a server process exists but no instance has a pending ConnectNamedPipe.
    public const string NoPendingListener = "no_pending_listener";

    /// Class 3: the connect-before-ConnectNamedPipe window; a good connection despite a failed call.
    public const string ClientConnectedEarly = "client_connected_early";

    /// Class 3: nobody has connected yet and the instance is waiting.
    public const string InstanceListening = "instance_listening";

    /// A client is attached to the instance right now. Kept apart from <c>client_connected_early</c>,
    /// which is the window case, and from <c>connection_ended</c>, which is the other direction.
    public const string InstanceConnected = "instance_connected";

    /// The connection ended: the peer's read or write came back with one of the codes V-1 §2-A-2 lists
    /// for a pipe with nothing on the other end. Which of those codes a crash produces on which call is
    /// 2-C item 1 and stays unmeasured, so the number rides along with this word.
    public const string ConnectionEnded = "connection_ended";

    /// Class 3/7: the previous client closed its handle, the server has not disconnected yet.
    public const string ClosedNotDisconnected = "closed_not_disconnected";

    /// Class 4: a write is blocked on the pipe write quota. Looks like a dead peer, is backpressure.
    public const string WriteBlockedByQuota = "write_blocked_by_quota";

    /// Class 5: refused across a logon-session boundary. Refused, not absent.
    public const string DeniedOtherLogonSession = "denied_other_logon_session";

    /// Class 6: instance attributes differ from the existing pipe, which is also code 5. Produced only
    /// by a self-comparison against what this process itself asked for, never as an inference about a
    /// pipe somebody else created.
    public const string AttributesDiffer = "attributes_differ";

    /// Class 6: the create call returned 5 and this process's own requested attributes match what it
    /// asked for, so the observation is "the name is in question" — V-1 §2-B class 6 lists the
    /// first-instance conflict and a plain access denial under the same number, and this word does not
    /// pretend to pick between them.
    public const string SameNameConflict = "same_name_conflict";

    /// Class 6: the name was already claimed by another creator, which is also code 5.
    public const string NameHeldByFirstCreator = "name_held_by_first_creator";

    /// Class 7: the disconnect window; the instance is neither usable nor gone.
    public const string DisconnectInProgress = "disconnect_in_progress";

    /// The instance survived a client leaving and accepted another one.
    public const string InstanceReused = "instance_reused";

    /// No pipe-plane fact was observed at all.
    public const string NoLifeFact = "no_life_fact";

    public static IReadOnlyList<string> All { get; } = new[]
    {
        InstancesAllBusy, NoPendingListener, ClientConnectedEarly, InstanceListening, InstanceConnected,
        ConnectionEnded, ClosedNotDisconnected, WriteBlockedByQuota, DeniedOtherLogonSession,
        AttributesDiffer, SameNameConflict, NameHeldByFirstCreator, DisconnectInProgress,
        InstanceReused, NoLifeFact,
    };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>
/// Refusals of the DACL compiler. Each is a machine word so a rejected configuration is reportable
/// without prose; <c>acl_effect_not_verified</c> is the standing note that compiling an ACL is not the
/// same as having measured what the access check does with it.
/// </summary>
public static class PipeAclRejectWords
{
    public const string EveryoneWriteRefused = "everyone_write_refused";
    public const string GenericWriteRefused = "generic_write_refused";
    public const string CreateInstanceBitRefused = "create_instance_bit_refused";
    public const string LogonSidMissing = "logon_sid_missing";
    public const string IdentityMissing = "identity_missing";
    public const string InheritedAclRefused = "inherited_acl_refused";
    public const string AclEffectNotVerified = "acl_effect_not_verified";

    public static IReadOnlyList<string> All { get; } = new[]
    {
        EveryoneWriteRefused, GenericWriteRefused, CreateInstanceBitRefused,
        LogonSidMissing, IdentityMissing, InheritedAclRefused, AclEffectNotVerified,
    };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>
/// The identities a DACL entry may name. <c>world</c> is in the table because the gate has to be able
/// to **ask for** the forbidden configuration and refuse it; its presence is not an option to use, and
/// §8.1 item 4 is what keeps write out of it.
/// </summary>
public static class AclIdentityWords
{
    public const string World = "world";
    public const string LogonSid = "logon_sid";
    public const string UserSid = "user_sid";
    public const string SystemSid = "system_sid";
    public const string AdministratorsSid = "administrators_sid";

    public static IReadOnlyList<string> All { get; } = new[] { World, LogonSid, UserSid, SystemSid, AdministratorsSid };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>
/// Who brings the process back after it leaves, stated as words rather than as a promise. The prompt
/// count per bring-up is **not measured on this machine** (bench item 10), so the only honest value in
/// that slot right now is <c>prompt_count_not_measured</c>.
/// </summary>
public static class RelaunchPolicyWords
{
    public const string StartedByOperator = "started_by_operator";
    public const string StartedByGui = "started_by_gui";
    public const string NoAutomaticRelaunch = "no_automatic_relaunch";
    public const string PromptCountNotMeasured = "prompt_count_not_measured";

    public static IReadOnlyList<string> All { get; } = new[]
    {
        StartedByOperator, StartedByGui, NoAutomaticRelaunch, PromptCountNotMeasured,
    };

    public static bool IsPinned(string? word) => word is not null && All.Contains(word);
}

/// <summary>
/// This scaffold's own banned-substring table for the strings that ride a frame.
///
/// What it is **not** any more: a transcription of a Rust table. Until 2026-10-20 this class carried two
/// arrays named `RustMockTable` and `RustWireTableAdditions`, and the only thing that made them the Rust
/// gate's tables was this comment plus a HEAD hash — nothing on either side of the comparison ever read
/// `bypass-gui/src/mock.rs` (the gate that consumed them compared a copy with a copy). The copy rotted
/// exactly that way: it kept counting 22 tokens while round 5's re-derivation had taken the Rust wide
/// table to 19 by retiring `duty_readback`, `duty_a` and `duty_b`, whose family got producers when the
/// board started publishing bytes 20/21/22.
///
/// What it is now: the set this process refuses to put on a periodic line, stated as this side's own
/// decision, with `tests/SelfTests.cs::C09` parsing the single `for banned in [ … ]` table out of
/// `crates/bypass-gui/src/serial_link.rs` from disk on every run and demanding set equality with this
/// table. A token this side bans has to be a token that Rust table names, or an entry of
/// <see cref="SidecarOnlyAdditions"/> with a reason. So a Rust retirement drops out of this table in the
/// same wave instead of turning a legal frame into a <c>FrameRejectedException</c> at runtime.
/// </summary>
public static class BannedSubstrings
{
    /// Tokens the bypass protocol has no producer for, which is the same rule the held-write gate in
    /// `crates/bypass-gui/src/serial_link.rs` enforces against its refusal text. C09 checks that this list
    /// is the same set that file really declares today; it is not a copy of that file's text and does not
    /// claim to be one. The three `duty*` words this list used to carry
    /// are gone because the duty readback has a producer now, not because anyone renamed the ban around.
    public static IReadOnlyList<string> SidecarTable { get; } = new[]
    {
        "param", "calib", "mode", "pid", "kp", "ki", "can", "ble", "s1", "s2", "lhm",
        "slip", "esp32", "tauri", "webview", "ack", "rtt", "timestamp", "rssi",
    };

    /// Tokens this side bans that the Rust wide table does not — keyed by token, with the reason this
    /// scaffold owns the producer-less claim on its own. C09 refuses an entry with a blank reason, an
    /// entry the Rust wide table already bans (that one belongs in <see cref="SidecarTable"/>, not here),
    /// and an entry that never reaches the scan. **Empty today**: every word above is also on the Rust
    /// wide table, so this side adds no judgement of its own yet.
    public static IReadOnlyDictionary<string, string> SidecarOnlyAdditions { get; } =
        new Dictionary<string, string>();

    /// The table the scan really runs: <see cref="SidecarTable"/> plus every explained sidecar-only token.
    /// Named `All` like every other word table in this file; it replaced `Union`, whose name described the
    /// hand copy rather than this side's decision.
    public static IReadOnlyList<string> All
    {
        get
        {
            var all = new List<string>(SidecarTable);
            foreach (var word in SidecarOnlyAdditions.Keys)
                if (!all.Contains(word))
                    all.Add(word);
            return all;
        }
    }

    /// Every substring of `line`, lowercased, that collides with <see cref="All"/>.
    public static IReadOnlyList<string> Scan(string line)
    {
        var lower = line.ToLowerInvariant();
        var hits = new List<string>();
        foreach (var banned in All)
            if (lower.Contains(banned, StringComparison.Ordinal))
                hits.Add(banned);
        return hits;
    }
}
