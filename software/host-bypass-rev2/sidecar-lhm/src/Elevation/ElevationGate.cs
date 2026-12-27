using System;
using SidecarLhm.Protocol;
using SidecarLhm.Runtime;

namespace SidecarLhm.Elevation;

/// <summary>
/// The elevation decision, as a pure function of facts this process can read. The real call to
/// <c>ShellExecuteExW</c> lives in <see cref="SelfRestart"/>; this file is what makes the decision
/// testable and what gives the non-interactive case a **deterministic failure exit** instead of a
/// prompt that nobody can answer.
///
/// Two rules are load-bearing and are asserted by the gate:
/// * the loop guard. A process that was already brought up by a self-restart and is still looking at a
///   filtered token does **not** restart again. Nothing in this file or in the launcher claims how
///   many prompts an operator sees — bench item 10 and bench item 8 are both open, and "only once" is
///   not a fact this seat has.
/// * the permission word. <c>not_permitted</c> is produced here and only here, and only from
///   <see cref="TokenElevationWords.Limited"/>. No access-check code can produce it, so the function
///   that turns a decision into a frame returns **null** for every other token view.
/// * the site is part of the word. Since the 2026-10-18 site ruling every producer in this file carries
///   the site it observed at: <see cref="AssertPermissionWordSource"/> admits one site,
///   <see cref="ElevationDetailWord"/> demands one, and <see cref="FromShellExecuteCode"/> is only ever
///   called with the number <c>ShellExecuteExW</c> wrote. A "5 therefore a permission word" reading is
///   the defect class the ruling names, and it is not expressible in this file any more.
/// </summary>
public static class ElevationGate
{
    /// Presence of this argument means "somebody already ran the self-restart for this process".
    public const string RelaunchMarkerArgument = "--relaunched";

    public const int ExitOk = 0;
    public const int ExitYieldsToRestart = 65;
    public const int ExitPromptDismissed = 66;

    /// The process leaves with this number when **the elevation request it made came back refused**.
    /// Its only two producers are win32 `5` and win32 `740` at <see cref="FromShellExecuteCode"/>, and
    /// the only shipped route into that function is the four-step sequence
    /// `Program.Main("serve", …)` &rarr; `Program.Serve` &rarr; `SelfRestart.TryRestart` &rarr;
    /// `ShellExecuteExW`, which `Serve` reaches only when the operator passed `--on-elevation restart`
    /// and the gate had already decided `self_restart_issued`. So the number is reachable by
    /// construction and **unobserved on this machine**: no elevation call has been run here (no consent
    /// dialog was raised, and the brief of this wave forbids raising one), and nothing in the repository
    /// passes that flag — the research document's §3-A-2 records that the deny-by-policy setting is
    /// *documented* to answer `Access denied` (5) while cancelling the prompt answers 1223, and whether a
    /// real refusal returns 5 or 1223 on this machine is registered as 未核实 in its §3-D item 1.
    /// P3-86 kept the number rather than deleting the path for exactly that reason: the route is one
    /// documented answer away from being seen, not a branch no call can reach. `C57` pins its shape —
    /// which codes carry it, that no non-elevation decision can produce it, and that the guard in
    /// <see cref="Program"/> is what stands between it and an accidental prompt.
    ///
    /// **P3-86R re-walked the route hop by hop and the verdict is 留, not 删.** The re-audit is a path
    /// analysis, not a count: `Program.Main` dispatches `case "serve": return Serve(args)` (so the face
    /// is reachable from the shipped entry point with one word), `Serve` asks `ElevationGate.Decide`
    /// before anything else and only enters the branch on `self_restart_issued`, the flag guard is
    /// `ValueFor(args, "--on-elevation") != "restart"` and sits *in front of* the only
    /// `SelfRestart.TryRestart(` call in the project, `TryRestart` has exactly one shipped caller,
    /// `FromShellExecuteCode` has exactly one shipped caller (inside `TryRestart`, fed by
    /// `Marshal.GetLastWin32Error()`), and the value `Serve` returns there is
    /// `ElevationGate.ExitCodeFor(attempt)`, which `Main` returns as the process exit code. No hop is
    /// constant-false: `Environment.ProcessPath` is non-empty for a launched executable, so the
    /// `ExitNoSelfPath` arm does not pre-empt, and `Decide`'s `TokenNotRead` / `NonInteractive` /
    /// `RestartIneffective` arms all return before it but all require facts this machine does not have
    /// when `--tree-walk` / `--require-admin` is passed. Three of the four hops are not merely
    /// constructed but **executed on this machine**: `scratch/p3_s4a_serve_refusal.txt` records
    /// `serve --require-admin --on-elevation report` printing `action=self_restart_issued` and leaving
    /// through the guard with 64 — the run stops one branch short of `ShellExecuteExW` because this wave
    /// forbids raising a consent dialog. What is missing is therefore one P/Invoke answer, not a caller;
    /// deleting the number would remove the documented failure exit of a route that is already proven to
    /// run up to its last edge.
    public const int ExitElevationRefused = 67;

    public const int ExitNonInteractive = 68;
    public const int ExitRestartIneffective = 69;
    public const int ExitTokenNotRead = 70;
    public const int ExitLaunchTargetMissing = 71;
    public const int ExitRestartFailedOther = 72;

    /// The self-restart could not name its own executable. It is **not** <see
    /// cref="ExitTokenNotRead"/>: the token was read well enough to reach this branch, and one number
    /// carrying two events is the shape §8 item 7 registered.
    public const int ExitNoSelfPath = 77;

    /// The command line this process was started with, as the loop guard reads it.
    public static bool HasRelaunchMarker(string[] args)
    {
        foreach (var arg in args)
            if (string.Equals(arg, RelaunchMarkerArgument, StringComparison.Ordinal))
                return true;

        return false;
    }

    /// Is the process sitting in a context where a consent prompt could be shown and answered at all?
    /// Measured from <c>Environment.UserInteractive</c> and the session id of this process: a service
    /// context (session 0, no window station) reports false. Whether a given remote-desktop or
    /// fast-user-switched session behaves the same way is not claimed.
    public static bool IsInteractiveContext()
    {
        if (!OperatingSystem.IsWindows())
            return false;

        var sessionId = System.Diagnostics.Process.GetCurrentProcess().SessionId;
        return Environment.UserInteractive && sessionId != 0;
    }

    public static ElevationDecision Decide(ElevationInput input)
    {
        if (!input.ElevationRequired)
            return new ElevationDecision(ElevationActionWords.NotRequired, ExitOk, false, null);

        if (input.IsElevated == true || input.TokenView == TokenElevationWords.Elevated)
            return new ElevationDecision(ElevationActionWords.NotRequired, ExitOk, false, null);

        // Nothing was judged about this token, so nothing may be attempted and nothing may be claimed.
        if (input.TokenView == TokenElevationWords.TokenNotRead || input.IsElevated is null)
            return new ElevationDecision(
                ElevationActionWords.NotAttempted, ExitTokenNotRead, false, TokenElevationWords.TokenNotRead);

        // No desktop to answer a prompt: report and leave. This is the deterministic failure exit.
        if (!input.IsInteractive)
            return new ElevationDecision(ElevationActionWords.NonInteractive, ExitNonInteractive, false, null);

        // Already restarted once and still filtered: the restart did not produce an elevated token.
        if (input.RelaunchedMarkerPresent)
            return new ElevationDecision(ElevationActionWords.RestartIneffective, ExitRestartIneffective, false, null);

        return new ElevationDecision(ElevationActionWords.RestartIssued, ExitYieldsToRestart, true, null);
    }

    /// Which word a win32 code from **the elevation call itself** becomes. The code is never re-used
    /// for anything else: 5 at a device open is <c>ring0_open_failed</c> (see
    /// <see cref="Ring0DeviceProbe.Classify"/>), 5 at an open or a create-instance of an object is
    /// <c>open_refused</c> (see <see cref="PipeFacts.Classify"/>), and 5 *here* is the refusal of the
    /// elevation request this process made — the only pair in the project that may say
    /// <c>elevation_refused</c>, and the site rule is enforced by <see cref="ElevationDetailWord"/>,
    /// which takes the site as an argument and refuses to speak a word for any other. 1223 is the
    /// operator's own decision, which §8.1 item 3 keeps as its own word.
    /// The number travels beside the word: a decision worded from 740 keeps 740, so the frame built
    /// from it cannot report somebody else's number (§8 item 3).
    ///
    /// **The action word is not the detail word, and only the detail word follows the observation.**
    /// 740 and 5 share an action here (the restart was not issued, the process leaves) and share
    /// <see cref="ExitElevationRefused"/>, and P3-S-2's gate pins that on purpose; what they must not
    /// share is the sentence the frame puts on the wire. See <see cref="ElevationDetailWord"/>.
    public static ElevationDecision FromShellExecuteCode(int code) => (code switch
    {
        Win32Codes.Cancelled => new ElevationDecision(
            ElevationActionWords.PromptDismissed, ExitPromptDismissed, false, null),
        Win32Codes.AccessDenied => new ElevationDecision(
            ElevationActionWords.RefusedByPolicy, ExitElevationRefused, false, null),
        Win32Codes.ElevationRequired => new ElevationDecision(
            ElevationActionWords.RefusedByPolicy, ExitElevationRefused, false, null),
        Win32Codes.FileNotFound => new ElevationDecision(
            ElevationActionWords.LaunchTargetMissing, ExitLaunchTargetMissing, false, null),
        0 => new ElevationDecision(ElevationActionWords.RestartIssued, ExitYieldsToRestart, true, null),
        _ => new ElevationDecision(ElevationActionWords.RestartFailedOther, ExitRestartFailedOther, false, null),
    }).WithCode(code);

    /// The **one** place that turns the elevation call's own number into a `source.detail` word, so the
    /// frame builder here and <see cref="SelfRestart.DescribeAttempt"/> cannot spell the same receipt
    /// two different ways. Since the 2026-10-18 site ruling the function takes the **site as well as the
    /// number**, because the ruling owns the two code-5 words by (site, code) and a function that reads
    /// only the number is exactly the "see a 5, say a permission word" shape it forbids. There is no
    /// fallback arm: a pair this site does not judge produces no word, and the caller hears that as a
    /// throw rather than reading a plausible sentence out of a number nobody attributed.
    ///
    /// The whole table, stated here because nothing else in the project states it in one place:
    ///
    /// * (`shell_execute`, `740`) &rarr; <see cref="DetailWords.ElevationRequired"/>. This machine
    ///   answered "this operation requires elevation" — an objective receipt about the operation. The
    ///   Rust client spells the same pair the same way (`bypass-pipe/src/winerror.rs::classify`), and the
    ///   ownership ruling of P3-CLOSE-D is what made it one word on both ends; this seat does not touch
    ///   that cell.
    /// * (`shell_execute`, `5`) &rarr; <see cref="DetailWords.ElevationRefused"/>. **This is the word's
    ///   only legal construction point in the entire project**, and it is a site-scoped one: the
    ///   observation point is the elevation request itself, made by this process about this process's own
    ///   token. Before the ruling this row was reached by an `else`, which meant any number at all —
    ///   including no number — spelled a refusal. That is gone.
    /// * (any other site, any code) &rarr; refused. `5` at an open or a create-instance is
    ///   <see cref="DetailWords.OpenRefused"/> (`PipeFacts.Classify`, and the Rust client's four open
    ///   sites); `5` at the device open is <see cref="DetailWords.Ring0OpenFailed"/>
    ///   (`Ring0DeviceProbe.Classify`). Neither word may be produced here, and the Rust module's header
    ///   states the same rule from its side — including that it has **no** cell for (`shell_execute`,
    ///   `5`), because it never makes the request whose refusal this word reports.
    /// * (`shell_execute`, `1223`) never reaches this function: dismissal is the operator's intent and
    ///   takes its own word at <see cref="ToErrorFrame"/>, the third of the three mutually irreducible
    ///   words (§8.1 item 3 — do not merge any pair of them).
    /// * (`shell_execute`, a code with no row above) is refused for the same reason the Rust table answers
    ///   `None`: a number this site cannot judge does not become a sentence.
    ///
    /// <paramref name="code"/> travels beside the word and is never replaced by it, and a decision with
    /// no number cannot reach this function on the frame path:
    /// <see cref="ObservedCodeOrRefuse"/> throws before it (§8 item 3).
    public static string ElevationDetailWord(string codeSource, int? code)
    {
        if (codeSource != CallSiteWords.ShellExecuteCall)
            throw new ArgumentException(
                "elevation_refused and elevation_required are owned by the elevation request; a number seen at "
                + codeSource + " is judged by that site's own table, not here",
                nameof(codeSource));

        return code switch
        {
            Win32Codes.ElevationRequired => DetailWords.ElevationRequired,
            Win32Codes.AccessDenied => DetailWords.ElevationRefused,
            _ => throw new ArgumentException(
                "the elevation call returned " + (code?.ToString() ?? "no code at all")
                + ", and this project has no elevation-plane word for that pair — a fallback would be a "
                + "permission sentence invented from a number",
                nameof(code)),
        };
    }

    /// The exit code a decision leaves the process with. Kept as a table so the verb and the gate
    /// cannot drift apart.
    public static int ExitCodeFor(ElevationDecision decision) => decision.ExitCode;

    /// Turns an elevation-plane decision into a reportable frame. **Null for every token view except
    /// `limited`**, because the status word that would ride such a frame is <c>not_permitted</c> and
    /// that word's only producer is the token view. A dismissal under any other view is a real exit
    /// code and no frame, which is the same discipline the sampling plane uses for "no fact".
    /// <paramref name="codeSource"/> is the call the number in the frame came out of; the guard at
    /// <see cref="AssertPermissionWordSource"/> is asked here, at the only construction point of the
    /// permission word, so a code seen at a device open or at a pipe call cannot be dressed up as a
    /// permission verdict even by a caller that reached this method with such a decision.
    public static ErrorFrame? ToErrorFrame(
        ElevationInput input, ElevationDecision decision, long seq,
        string codeSource = CallSiteWords.ShellExecuteCall)
    {
        if (input.TokenView != TokenElevationWords.Limited)
            return null;

        AssertPermissionWordSource(codeSource);

        if (decision.Action == ElevationActionWords.PromptDismissed)
        {
            var dismissedCode = ObservedCodeOrRefuse(decision, codeSource);
            return new ErrorFrame(
                seq, StatusWords.NotPermitted, DetailWords.PromptDismissed,
                dismissedCode, CodeSpaceWords.Win32, "elev-" + dismissedCode);
        }

        if (decision.Action == ElevationActionWords.RefusedByPolicy)
        {
            var refusedCode = ObservedCodeOrRefuse(decision, codeSource);
            // The detail word comes from the **site and the number together**, through the one owner of
            // that mapping (`ElevationDetailWord`, which asks the same site this guard just asked). 740
            // says "elevation required"; 5 at this site says "the request this process made was refused",
            // and nothing else may be said from a 5 (see the method's table). The **status** word does
            // not move: this branch is reachable only under a `limited` token view, which is the single
            // producer of `not_permitted` (ruling 12), and the guard above is what enforces that the
            // number beside it came from this call.
            return new ErrorFrame(
                seq, StatusWords.NotPermitted, ElevationDetailWord(codeSource, refusedCode),
                refusedCode, CodeSpaceWords.Win32, "elev-" + refusedCode);
        }

        return null;
    }

    /// The number the elevation call returned, or a refusal. §8 item 3 registered the old shape: a
    /// decision with no number fell back to <c>5</c>, which is the number a device open writes, so the
    /// frame would have reported a code nobody observed at this call site. A refusal has no fallback.
    private static int ObservedCodeOrRefuse(ElevationDecision decision, string codeSource)
    {
        if (decision.Code is null)
            throw new ArgumentException(
                "an elevation report must carry the code the elevation call returned; "
                + "it has none, and a stand-in 5 would be somebody else's measurement at " + codeSource,
                nameof(decision));

        return decision.Code.Value;
    }

    /// Cross-check the gate depends on: no path in this file may put a win32 code observed at the
    /// device open or at a pipe call into a <c>not_permitted</c> frame. <see cref="ToErrorFrame"/> is
    /// the only place such a frame is constructed and it asks this guard first, so the rule has a
    /// caller on the shipped plane rather than being a function nobody reaches.
    ///
    /// **One site is accepted, and that is a 2026-10-18 narrowing.** Until this seat the guard also
    /// accepted <see cref="CallSiteWords.NothingSeen"/>, read as "no code at all" — and since a frame is
    /// only built for a decision that *does* carry a code, the arm's only real effect was to let a
    /// permission word be attributed to a number whose site nobody knew: exactly the "code 5 with no
    /// site" input the ruling requires to produce nothing. "No code at all" is already handled, and
    /// handled honestly, by <see cref="ObservedCodeOrRefuse"/>, which refuses the frame before this
    /// question can be asked.
    public static void AssertPermissionWordSource(string codeSource)
    {
        if (codeSource != CallSiteWords.ShellExecuteCall)
            throw new ArgumentException(
                "not_permitted has one producer, the token view at the elevation call; refused a code from "
                + codeSource, nameof(codeSource));
    }
}

/// <summary>The facts the decision is allowed to look at. No field has a default, so a caller cannot
/// forget one and get an elevation prompt by accident.</summary>
public sealed record ElevationInput(
    string TokenView,
    bool? IsElevated,
    bool IsInteractive,
    bool RelaunchedMarkerPresent,
    bool ElevationRequired);

/// <summary>What was decided, and what the process does next. <see cref="Code"/> is the raw win32
/// number from the elevation call, kept beside the word rather than replaced by it.</summary>
public sealed record ElevationDecision(
    string Action,
    int ExitCode,
    bool ParentMustExit,
    string? Detail,
    int? Code = null)
{
    public ElevationDecision WithCode(int? code) => this with { Code = code };
}
