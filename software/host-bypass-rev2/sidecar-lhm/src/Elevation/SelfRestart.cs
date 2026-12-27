using System;
using System.Runtime.InteropServices;
using System.Text;
using SidecarLhm.Protocol;
using SidecarLhm.Runtime;

namespace SidecarLhm.Elevation;

/// <summary>
/// The self-restart half of duty 1: bring **this same executable** up again through the consent path
/// and let the current process leave. It is a new process by construction — V-1 §3-B-1 is the fact
/// that a child inherits its parent's token and that both must carry the same integrity level, so an
/// in-place "become elevated" does not exist and this seat does not pretend otherwise.
///
/// What this file does **not** claim:
/// * that an operator sees one prompt. Bench item 8 ("only elevate once", by any mechanism) and bench
///   item 10 (how many prompts each bring-up costs) are both open, and the loop guard in
///   <see cref="ElevationGate.Decide"/> only stops *this process* from restarting itself again; it is
///   not evidence about prompt counts.
/// * that the restart was ever performed. The measured half of this seat is the decision and the code
///   mapping; the branch that calls <c>ShellExecuteExW</c> is reachable only through the explicit
///   <c>elevate</c> verb and is registered as not exercised on this machine.
/// </summary>
public static class SelfRestart
{
    public const string RunAsVerb = "runas";

    private const int SEEMaskIDList = 0x00000020;   // no parent folder: parameters are not parsed as a path
    private const int SwShow = 5;

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct SHELLEXECUTEINFOW
    {
        public int CbSize;
        public uint FMask;
        public IntPtr Hwnd;
        public string? Verb;
        public string? File;
        public string? Parameters;
        public string? Directory;
        public int Show;
        public IntPtr InstApp;
        public IntPtr List;
        public IntPtr Result;
        public string? Class;
        public string? ClassKey;
        public string? Name;
        public string? Icon;
    }

    [DllImport("shell32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool ShellExecuteExW(ref SHELLEXECUTEINFOW info);

    /// Builds the parameter string: whatever this process was asked to do, plus the marker that tells
    /// the next one it is already a restarted process. Kept pure so the gate can check the marker
    /// survives without anybody having to run an elevation prompt.
    public static string BuildParameters(string[] args)
    {
        var sb = new StringBuilder();
        foreach (var arg in args)
        {
            if (string.Equals(arg, ElevationGate.RelaunchMarkerArgument, StringComparison.Ordinal))
                continue;

            if (sb.Length > 0)
                sb.Append(' ');
            sb.Append(QuoteIfNeeded(arg));
        }

        if (sb.Length > 0)
            sb.Append(' ');
        sb.Append(ElevationGate.RelaunchMarkerArgument);
        return sb.ToString();
    }

    private static string QuoteIfNeeded(string arg) =>
        arg.Contains(' ', StringComparison.Ordinal) || arg.Contains('"', StringComparison.Ordinal)
            ? "\"" + arg.Replace("\"", "\\\"", StringComparison.Ordinal) + "\""
            : arg;

    /// The attempt itself. Returns the decision the caller must exit with, carrying the raw win32 code
    /// beside the word. A null target path means this process cannot name its own executable, which is
    /// reported as "not attempted" rather than guessed at.
    public static ElevationDecision TryRestart(string? targetPath, string[] args)
    {
        if (string.IsNullOrEmpty(targetPath))
            return new ElevationDecision(
                ElevationActionWords.NotAttempted, ElevationGate.ExitNoSelfPath, false, "no_self_path");

        var info = new SHELLEXECUTEINFOW
        {
            CbSize = Marshal.SizeOf<SHELLEXECUTEINFOW>(),
            FMask = SEEMaskIDList,
            Hwnd = IntPtr.Zero,
            Verb = RunAsVerb,
            File = targetPath,
            Parameters = BuildParameters(args),
            Directory = null,
            Show = SwShow,
        };

        try
        {
            // A successful call writes 0: GetLastError after a success is a stale number, and
            // FromShellExecuteCode maps 0 to "the restart was issued" and leaves with ParentMustExit.
            var ok = ShellExecuteExW(ref info);
            var code = Marshal.GetLastWin32Error();
            return ElevationGate.FromShellExecuteCode(ok ? 0 : code).WithCode(ok ? 0 : code);
        }
        catch (Exception)
        {
            return new ElevationDecision(
                ElevationActionWords.RestartFailedOther, ElevationGate.ExitRestartFailedOther, false, null)
                .WithCode(null);
        }
    }

    /// Which win32 code the elevation call produced, as a code-space-tagged pair so a peer never has
    /// to guess whether 5 came from here or from a device open. The detail word is **not** re-derived
    /// here: <see cref="ElevationGate.ElevationDetailWord"/> is the only owner of the "elevation call
    /// number &rarr; detail word" mapping, and since the 2026-10-18 site ruling it is handed the site as
    /// well as the number, so the console face and the error frame cannot spell the same receipt two
    /// ways (P3-CLOSE-D: 740 says `elevation_required` on both ends now).
    ///
    /// **The last arm states no word, and that is the ruling's own cut.** It used to answer
    /// <c>open_refused</c> for every action the elevation plane cannot name — which put a word owned by
    /// an *open or a create-instance of an object* onto a site that is neither: this file's own default
    /// was a second, unattributed producer of a refusal word. A `null` here is not a missing case; the
    /// caller reads the **action** word (`launch_target_missing`, `non_interactive`,
    /// `self_restart_failed_other`, …) and the raw number beside it, which is what this plane actually
    /// knows. `2` keeps the transport word it has always been rendered with; whether that row is itself
    /// a code-follows-not-site borrowing is registered for the transport seat, not decided here.
    public static (string? Detail, int? Code, string CodeSource) DescribeAttempt(ElevationDecision decision) =>
        decision.Action switch
        {
            ElevationActionWords.PromptDismissed => (DetailWords.PromptDismissed, decision.Code, CallSiteWords.ShellExecuteCall),
            ElevationActionWords.RefusedByPolicy => (
                ElevationGate.ElevationDetailWord(CallSiteWords.ShellExecuteCall, decision.Code),
                decision.Code, CallSiteWords.ShellExecuteCall),
            ElevationActionWords.LaunchTargetMissing => (DetailWords.PeerAbsent, decision.Code, CallSiteWords.ShellExecuteCall),
            _ => (null, decision.Code, CallSiteWords.ShellExecuteCall),
        };
}
