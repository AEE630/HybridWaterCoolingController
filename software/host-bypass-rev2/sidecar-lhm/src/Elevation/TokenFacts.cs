using System;
using System.Runtime.InteropServices;
using SidecarLhm.Protocol;

namespace SidecarLhm.Elevation;

/// <summary>
/// Everything this seat reads out of **its own access token**. The token view matters for one reason
/// above all others: it is the only producer of <c>not_permitted</c> in this project. A win32 access
/// check gives no such verdict — code 5 is returned by a failed access check, by mismatched named-pipe
/// instance attributes and by a <c>FILE_FLAG_FIRST_PIPE_INSTANCE</c> conflict alike (V-1 §2-B class 6,
/// §3-A-2), so "the number was 5" is not evidence about a token, and this file is where the statement
/// about a token actually comes from.
///
/// Every query that fails yields a <c>*_not_read</c> / null value rather than a default: an unreadable
/// token is not an unprivileged token.
/// </summary>
public static class TokenFacts
{
    public const string Basis = "token_information";
    public const string ReportedBy = "sidecar.get_token_information";

    /// The built-in Administrators group. Read here because V-1 §1-B item 1 asks whether a filtered
    /// token carries it **deny-only**, which decides whether a DACL entry naming it can ever allow a
    /// non-elevated client. Measured value for this machine is in the seat's delivery document; whether
    /// it holds for the GUI's token on another build of Windows is a bench question.
    public const string AdministratorsSid = "S-1-5-32-544";

    private const int TokenElevationType = 18;
    private const int TokenLinkedToken = 19;
    private const int TokenElevation = 20;
    private const int TokenLogonSid = 28;
    private const int TokenGroups = 2;
    private const int TokenSessionId = 12;
    private const int TokenUser = 1;

    /// TOKEN_QUERY, the access the token handle itself needs. (PROCESS_QUERY_LIMITED_INFORMATION is the
    /// mask for a *process* handle; asking for it here makes OpenProcessToken fail, which is the
    /// measured reason this project reads the token through a token handle and not through the process.)
    private const uint TokenQuery = 0x0008;

    private const int MaxBufferBytes = 16 * 1024;

    /// SE_GROUP_ENABLED / SE_GROUP_USE_FOR_DENY_ONLY, quoted from the TOKEN_GROUPS table V-1 §1-A-4
    /// item 2 relies on. They are read here, not assumed.
    private const uint GroupEnabled = 0x00000004;
    private const uint GroupUseForDenyOnly = 0x00000010;

    [StructLayout(LayoutKind.Sequential)]
    private struct TOKEN_ELEVATION
    {
        public int TokenIsElevated;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr GetCurrentProcess();

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetTokenInformation(
        IntPtr token, int infoClass, IntPtr buffer, int length, out int returnLength);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool ConvertSidToStringSidW(IntPtr sid, out IntPtr sidString);

    [DllImport("kernel32.dll")]
    private static extern IntPtr LocalFree(IntPtr handle);

    [DllImport("kernel32.dll")]
    private static extern bool CloseHandle(IntPtr handle);

    public static TokenView Read()
    {
        if (!OperatingSystem.IsWindows())
            return TokenView.Unreadable();

        var elevation = Query<TOKEN_ELEVATION>(TokenElevation);
        var elevationType = Query<int>(TokenElevationType);
        var sessionId = Query<int>(TokenSessionId);
        var logonSid = ReadLogonSid();
        var administratorAttributes = ReadGroupAttributes(AdministratorsSid);

        var view = elevationType switch
        {
            1 => TokenElevationWords.DefaultToken,
            2 => TokenElevationWords.Elevated,
            3 => TokenElevationWords.Limited,
            _ => TokenElevationWords.TokenNotRead,
        };

        // TokenElevation is the one-way fact: a token that says it is elevated is elevated. When the
        // two queries disagree this process reports both numbers and lets the word come from the
        // elevation-type read, because that is the one that distinguishes default from limited.
        var isElevated = elevation.HasValue ? elevation.Value.TokenIsElevated != 0 : (bool?)null;

        return new TokenView(view, isElevated, logonSid, sessionId, administratorAttributes);
    }

    private static T? Query<T>(int infoClass) where T : struct
    {
        try
        {
            if (!TryOpenToken(out var token))
                return null;

            try
            {
                GetTokenInformation(token, infoClass, IntPtr.Zero, 0, out var needed);
                if (needed <= 0 || needed > MaxBufferBytes)
                    return null;

                var buffer = Marshal.AllocHGlobal(needed);
                try
                {
                    if (!GetTokenInformation(token, infoClass, buffer, needed, out _))
                        return null;

                    return Marshal.PtrToStructure<T>(buffer);
                }
                finally
                {
                    Marshal.FreeHGlobal(buffer);
                }
            }
            finally
            {
                CloseHandle(token);
            }
        }
        catch (Exception)
        {
            return null;
        }
    }

    private static int? QueryInt(int infoClass)
    {
        var value = Query<Int32Holder>(infoClass);
        return value.HasValue ? value.Value.Value : (int?)null;
    }

    /// The first group SID is the logon SID by the shape of the TOKEN_GROUPS structure returned for
    /// <c>TokenLogonSid</c> (a structure with one group). Null means the read did not succeed, which
    /// the ACL compiler treats as "no authority to bind anyone", not as "bind Everyone".
    private static string? ReadLogonSid() => LogonSidText(LogonSid());

    private static FirstGroupHolder? LogonSid() => Query<FirstGroupHolder>(TokenLogonSid);

    private static string? LogonSidText(FirstGroupHolder? holder) =>
        holder is null ? null : SidToString(holder.Value.Sid);

    /// The attributes the system itself reports for this token's logon SID, as a number. It matters
    /// because an allow ACE naming a SID that is marked deny-only in the token is **ignored** by the
    /// access check, and that is the one mechanism that can explain a descriptor granting a mask and
    /// the same process still being refused. Nothing in this seat interprets the number; it is
    /// measured and printed.
    public static uint? ReadLogonSidAttributes()
    {
        var holder = LogonSid();
        return holder?.Attributes;
    }

    /// The user the token **is**, as text — <c>TOKEN_USER.User.Sid</c>, the one entry the default
    /// descriptor for a named pipe also names (measured on this machine: the OS descriptor of a pipe
    /// created with no descriptor at all carries <c>Full</c> for LocalSystem, for Administrators and for
    /// this same user SID, and read-only for world and anonymous). It is read here because the question
    /// "is the client-facing entry naming the right subject?" cannot be answered without both candidate
    /// subjects on the table, and until P3-S-4c this file produced only the logon one.
    /// Null means the read did not succeed, which is not the same as "this token has no user".
    public static string? ReadUserSid()
    {
        var holder = Query<SidHolder>(TokenUser);
        return holder.HasValue ? SidToString(holder.Value.Sid) : null;
    }

    /// Is this SID text one of the token's groups, and with what attributes? The attributes are the
    /// number that decides whether an allow ACE naming it is **counted** by the access check: a
    /// deny-only entry is skipped, and an entry that is neither enabled nor deny-only decides nothing.
    /// Used by the experiment face to state, per subject, whether the subject is even in the token.
    public static uint? ReadSidAttributes(string sidText) => ReadGroupAttributes(sidText);

    private static uint? ReadGroupAttributes(string sidText)
    {
        var groups = Query<GroupCountHolder>(TokenGroups);
        if (groups is null)
            return null;

        var count = groups.Value.Count;
        if (count <= 0 || count > 4096)
            return null;

        // Re-reading with an explicit walk: the group array follows the count, and each entry is a
        // pointer-sized SID plus a DWORD of attributes.
        if (!TryOpenToken(out var token))
            return null;

        var buffer = IntPtr.Zero;
        try
        {
            GetTokenInformation(token, TokenGroups, IntPtr.Zero, 0, out var needed);
            if (needed <= 0 || needed > MaxBufferBytes)
                return null;

            buffer = Marshal.AllocHGlobal(needed);
            if (!GetTokenInformation(token, TokenGroups, buffer, needed, out _))
                return null;

            // SID_AND_ATTRIBUTES is a pointer-sized SID followed by a DWORD, and on a 64-bit run the
            // pointer forces 8-byte alignment, so one entry is two pointer words wide and the array
            // starts one pointer word after the count. The 32-bit case collapses to 4 + 4.
            var stride = 2 * IntPtr.Size;
            var baseOffset = IntPtr.Size;
            for (var i = 0; i < count; i++)
            {
                var entry = IntPtr.Add(buffer, baseOffset + i * stride);
                var sid = Marshal.ReadIntPtr(entry);
                var attributes = (uint)Marshal.ReadInt32(entry, IntPtr.Size);
                if (string.Equals(SidToString(sid), sidText, StringComparison.Ordinal))
                    return attributes;
            }

            return null;
        }
        catch (Exception)
        {
            return null;
        }
        finally
        {
            if (buffer != IntPtr.Zero)
                Marshal.FreeHGlobal(buffer);
            CloseHandle(token);
        }
    }

    private static bool TryOpenToken(out IntPtr token)
    {
        token = IntPtr.Zero;
        return OpenProcessToken(GetCurrentProcess(), TokenQuery, out token);
    }

    private static string? SidToString(IntPtr sid)
    {
        if (sid == IntPtr.Zero)
            return null;

        try
        {
            if (!ConvertSidToStringSidW(sid, out var text) || text == IntPtr.Zero)
                return null;

            try
            {
                return Marshal.PtrToStringUni(text);
            }
            finally
            {
                LocalFree(text);
            }
        }
        catch (Exception)
        {
            return null;
        }
    }

    /// Is the Administrators SID present in this token **as deny-only**? That is the shape a filtered
    /// token has, per TOKEN_GROUPS: a deny-only SID is ignored by allow ACEs during an access check.
    /// Null means the attributes could not be read, which is not the same as "not deny-only".
    public static bool? IsAdministratorsDenyOnly(uint? attributes)
    {
        if (attributes is null)
            return null;

        var value = attributes.Value;
        if ((value & GroupUseForDenyOnly) != 0)
            return true;
        return (value & GroupEnabled) != 0 ? false : (bool?)null;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct Int32Holder
    {
        public int Value;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct FirstGroupHolder
    {
        public int Count;
        public IntPtr Sid;
        public uint Attributes;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct GroupCountHolder
    {
        public int Count;
    }

    /// <c>TOKEN_USER</c> is one <c>SID_AND_ATTRIBUTES</c>, whose first field is the SID pointer — so the
    /// whole structure is that pointer and nothing has to be skipped.
    [StructLayout(LayoutKind.Sequential)]
    private struct SidHolder
    {
        public IntPtr Sid;
    }
}

/// <summary>
/// The token view as data. <see cref="View"/> is always a pinned word; an unreadable token is
/// <see cref="TokenElevationWords.TokenNotRead"/> and produces no permission verdict anywhere in this
/// project.
/// </summary>
public sealed record TokenView(
    string View,
    bool? IsElevated,
    string? LogonSid,
    int? SessionId,
    uint? AdministratorsAttributes)
{
    public static TokenView Unreadable() =>
        new(TokenElevationWords.TokenNotRead, null, null, null, null);

    public bool IsLimited => View == TokenElevationWords.Limited;
}
