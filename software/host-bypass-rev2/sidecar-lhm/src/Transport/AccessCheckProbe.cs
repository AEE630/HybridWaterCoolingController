using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using SidecarLhm.Protocol;

namespace SidecarLhm.Transport;

/// <summary>
/// Runs the access check **in this process, against this process's own token**, on the descriptor
/// <see cref="NativeAcl"/> builds, without a pipe object in the way.
///
/// Why this exists as a separate face: the local probe measured a descriptor that reads back exactly as
/// asked — the logon SID holding <c>0x183</c>, LocalSystem and Administrators holding
/// <c>0x1F01FF</c>, the ACL protected — and still the same process opening the pipe for those very
/// individual rights came back 5. Either the descriptor does not grant what it appears to grant, or the
/// denial happens somewhere the descriptor is not involved (the object namespace, a token attribute, an
/// integrity rule). <c>AccessCheck</c> answers the first half directly, which is the half a DACL
/// compiler is responsible for, and it answers it with a granted mask rather than with a code.
///
/// This is not a substitute for the cross-integrity measurement. It uses one token on both sides; the
/// question "does a non-elevated GUI client reach an elevated sidecar's pipe" still needs two tokens,
/// and stays a bench item.
///
/// What it has actually delivered on this machine, measured 2026-10-18. With the import P3-S-4a fixed,
/// the call runs and answers, and every row comes back a failed call: 1309
/// (<c>ERROR_BAD_IMPERSONATION_LEVEL</c>) while the argument was a primary process token; after P3-S-4c
/// duplicated that same token to <c>SecurityImpersonation</c> through <c>DuplicateTokenEx</c> — which
/// succeeds, and the row says so in its <c>token=</c> slot — every row comes back 1338
/// (<c>ERROR_IMPERSONATION_FAILED</c>) instead. The plain five-argument <c>DuplicateToken</c> does not
/// even get that far here: it fails with 998 whether or not the source handle was opened with
/// <c>TOKEN_DUPLICATE</c> (both attempts are in scratch/p3_s4c_acl_dump.txt). So the granted mask this
/// half was supposed to supply is **still not obtainable from a one-process experiment on this
/// machine**, and <see cref="Run"/> says that in its own line instead of printing a zero mask that would
/// read as "the descriptor grants nothing".
///
/// The consequence for the seat's conclusion is none, and that is worth stating: the access check this
/// project cares about is the one <c>CreateFileW</c> runs when a client opens the object, and that one is
/// directly measurable. <c>DaclExperiment</c> does exactly that, one variable per arm, and it is what
/// answered the question <see cref="AccessCheck"/> was built to answer.
/// </summary>
public static class AccessCheckProbe
{
    [StructLayout(LayoutKind.Sequential)]
    private struct GenericMapping
    {
        public uint GenericRead;
        public uint GenericWrite;
        public uint GenericExecute;
        public uint GenericAll;
    }

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool AccessCheck(
        IntPtr securityDescriptor,
        IntPtr accessToken,
        uint desiredAccess,
        ref GenericMapping genericMapping,
        IntPtr privilegeSet,
        ref uint privilegeSetLength,
        out uint grantedAccess,
        out int accessStatus);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);

    /// The reason this one is here: <c>AccessCheck</c> documents its token argument as an **impersonation**
    /// token, and a primary process token is refused with 1309
    /// (<c>ERROR_BAD_IMPERSONATION_LEVEL</c>) — which is exactly the number every row of this probe
    /// returned on its first working import. The duplication is the documented way to answer the same
    /// question about the same token; nothing is impersonated and no thread state changes.
    ///
    /// Measured on this machine 2026-10-18 (scratch/p3_s4c_acl_dump.txt): the five-argument
    /// <c>DuplicateToken</c> is exported and runs but fails with 998 here even when the token handle was
    /// opened with <c>TOKEN_DUPLICATE</c>, so the probe asks for the duplication through
    /// <c>DuplicateTokenEx</c>, which takes the access mask as its own argument.
    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool DuplicateTokenEx(
        IntPtr existingToken, uint desiredAccess, IntPtr tokenAttributes,
        int impersonationLevel, int tokenType, out IntPtr newToken);

    [DllImport("kernel32.dll")]
    private static extern IntPtr GetCurrentProcess();

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CloseHandle(IntPtr handle);

    private const uint TokenQuery = 0x0008;

    /// TOKEN_DUPLICATE. Measured reason this one has to be asked for: opening the token with
    /// <c>TOKEN_QUERY</c> alone makes <c>DuplicateToken</c> fail with 998, which is a number about this
    /// call's arguments and not about anyone's permissions.
    private const uint TokenDuplicate = 0x0002;

    /// SECURITY_IMPERSONATION_LEVEL.SecurityImpersonation and TOKEN_TYPE.TokenImpersonation, the two
    /// arguments that turn a primary token into something <c>AccessCheck</c> will read.
    private const int SecurityImpersonation = 2;
    private const int TokenImpersonation = 2;

    /// The generic mapping for a pipe object. Kept as data and printed with the result, because a
    /// granted mask is only meaningful next to the mapping that produced it.
    private static GenericMapping PipeMapping() => new()
    {
        GenericRead = 0x1200A0,
        GenericWrite = 0x120100,
        GenericExecute = 0x1200A0,
        GenericAll = 0x1201FF,
    };

    public static IReadOnlyList<string> Run(IReadOnlyList<AclGrant> grants)
    {
        var lines = new List<string>();
        var descriptor = IntPtr.Zero;
        var token = IntPtr.Zero;
        var impersonationToken = IntPtr.Zero;
        var tokenRoute = "token_not_opened";
        try
        {
            descriptor = NativeAcl.BuildDescriptor(grants);

            // The thread-token route is gone, not commented out. `GetCurrentThreadToken` is an inline in
            // the Windows SDK header, not an exported entry point: measured on this machine
            // (scratch/p3_s4a_export_check.txt), kernel32.dll, advapi32.dll, kernelbase.dll, sechost.dll
            // and ntdll.dll all fail `GetProcAddress` on it, so declaring it on any of them throws
            // EntryPointNotFoundException at the first call and the whole face died before it could
            // answer — registered as §8 item 1. `OpenProcessToken` is exported by all three of the
            // kernel modules, and this probe asks about *this process's own token* anyway, which is what
            // the class summary has always claimed.
            if (!OpenProcessToken(GetCurrentProcess(), TokenQuery | TokenDuplicate, out token))
            {
                lines.Add("access_check=token_unavailable code=" + Marshal.GetLastWin32Error());
                return lines;
            }

            // 1309 was this probe's whole answer until the token argument was fixed: the call ran,
            // validated its arguments and refused a **primary** token. The documented argument is an
            // impersonation token, so the same token is duplicated to that level and the duplication
            // route is printed, because "which token the answer came from" is half the answer.
            var checkToken = token;
            tokenRoute = "primary_duplicate_failed_";
            if (DuplicateTokenEx(token, PipeRights.MaximumAllowed, IntPtr.Zero, SecurityImpersonation, TokenImpersonation,
                    out impersonationToken) && impersonationToken != IntPtr.Zero)
            {
                checkToken = impersonationToken;
                tokenRoute = "impersonation_duplicate_of_primary";
            }
            else
            {
                tokenRoute += Marshal.GetLastWin32Error();
            }

            var mapping = PipeMapping();
            var verdicts = 0;
            var failedCodes = new List<string>();
            foreach (var (name, desired) in Requests())
            {
                var length = 0u;
                var ok = AccessCheck(descriptor, checkToken, desired, ref mapping, IntPtr.Zero, ref length,
                    out var granted, out var status);
                var firstCode = Marshal.GetLastWin32Error();
                if (!ok && length > 0)
                {
                    // The documented retry shape: ask for the privilege-set size, then run again. The
                    // size guard is not decoration — a call that fails for a reason other than a short
                    // buffer reports length 0, and AllocHGlobal(0) on the way to a diagnostic would
                    // replace the measurement with an exception.
                    var buffer = Marshal.AllocHGlobal((int)length);
                    try
                    {
                        ok = AccessCheck(descriptor, checkToken, desired, ref mapping, buffer, ref length,
                            out granted, out status);
                    }
                    finally
                    {
                        Marshal.FreeHGlobal(buffer);
                    }
                }

                if (ok)
                {
                    verdicts++;
                }
                else
                {
                    var code = Marshal.GetLastWin32Error();
                    failedCodes.Add(name + "=" + (code != 0 ? code.ToString() : "no_code_after_a_failed_call_" + firstCode));
                }

                lines.Add("access_check_" + name + "_desired_0x" + desired.ToString("X8") +
                    " granted_0x" + granted.ToString("X8") +
                    " status=" + (ok ? (status != 0 ? "granted" : "refused") : "call_failed_" + Marshal.GetLastWin32Error()));
            }

            // The face must not be readable as a discrimination result when it produced none. Every row
            // failing with the same number is a measurement about this machine, and it says so on its own
            // line so a reader cannot take `granted_0x00000000` for "the DACL grants nothing".
            lines.Add("access_check_verdict=" + (verdicts > 0 ? "answered" : "not_answered") +
                " rows=" + Requests().Count + " verdict_rows=" + verdicts +
                " token=" + tokenRoute +
                (failedCodes.Count > 0 ? " call_failed=" + string.Join(",", failedCodes) : ""));
            return lines;
        }
        catch (Exception ex)
        {
            lines.Add("access_check_threw=" + ex.GetType().Name);
            return lines;
        }
        finally
        {
            NativeAcl.Free(descriptor);
            if (impersonationToken != IntPtr.Zero)
                CloseHandle(impersonationToken);
            if (token != IntPtr.Zero)
                CloseHandle(token);
        }
    }

    /// Three requests, all as individual rights so no generic mapping step can hide anything: the mask a
    /// client of this project asks with, the read half of it, and the read half **plus** the
    /// create-instance bit this project deliberately does not grant. The third row is the one that should
    /// come back short, and it is the numeric form of the rule §8.1 item 4 is about.
    /// The first two are narrower than what the descriptor now grants by one bit
    /// (<see cref="PipeRights.ClientGrant"/>), which is the measured difference between asking and being
    /// allowed; the rows are kept at the request shapes because that is what a client puts on the wire.
    public static IReadOnlyList<(string Name, uint Desired)> Requests() => new (string, uint)[]
    {
        ("client_minimum", PipeRights.ClientMinimum),
        ("read_only", PipeRights.ReadData | PipeRights.ReadAttributes),
        ("with_instance_bit", PipeRights.ClientMinimum | PipeRights.AppendDataOrCreatePipeInstance),
    };
}
