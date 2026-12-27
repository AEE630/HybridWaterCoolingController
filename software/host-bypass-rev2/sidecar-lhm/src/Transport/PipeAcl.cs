using System;
using System.Collections.Generic;
using System.Globalization;
using System.Linq;
using System.Text;
using SidecarLhm.Protocol;

namespace SidecarLhm.Transport;

/// <summary>
/// The named rights a pipe DACL entry can hold, written as the numbers themselves. This table exists
/// because of one fact from V-1 §1-A-3 that the whole design turns on, quoted: <c>Because
/// FILE_APPEND_DATA and FILE_CREATE_PIPE_INSTANCE have the same definition, so FILE_GENERIC_WRITE
/// enables permission to create the pipe. To avoid this problem, use the individual rights instead of
/// using FILE_GENERIC_WRITE.</c>
///
/// So: handing a client "write" in the coarse form hands it the right to create an instance of this
/// pipe's name under its own security descriptor. The gate asserts the aliasing numerically rather
/// than trusting this comment, and the compiler refuses any client-facing mask that contains it.
/// </summary>
public static class PipeRights
{
    public const uint ReadData = 0x0001;
    public const uint WriteData = 0x0002;

    /// FILE_APPEND_DATA and FILE_CREATE_PIPE_INSTANCE. One number, two meanings — the aliasing is the
    /// reason generic write is not usable here.
    public const uint AppendDataOrCreatePipeInstance = 0x0004;

    public const uint ReadExtendedAttributes = 0x0008;
    public const uint WriteExtendedAttributes = 0x0010;
    public const uint ReadAttributes = 0x0080;
    public const uint WriteAttributes = 0x0100;
    public const uint Delete = 0x010000;
    public const uint ReadControl = 0x20000;
    public const uint WriteDacl = 0x40000;
    public const uint WriteOwner = 0x80000;
    public const uint Synchronize = 0x100000;
    public const uint MaximumAllowed = 0x02000000;
    public const uint GenericAll = 0x10000000;
    public const uint GenericExecute = 0x20000000;
    public const uint GenericWrite = 0x40000000;
    public const uint GenericRead = 0x80000000;

    /// The mask a client **asks with**: data both ways and the attributes, each as its own bit, with the
    /// create-instance bit **not** in it. A client that needs to change the pipe mode is covered by
    /// write-attributes, which is the individual right Microsoft names for that.
    public const uint ClientMinimum = ReadData | WriteData | ReadAttributes | WriteAttributes;

    /// The mask a client-facing entry has to **carry**, measured 2026-10-18 against real objects
    /// (<c>DaclExperiment</c>, printed by the <c>dacl-probe</c> face; raw rows in
    /// scratch/p3_s4c_dacl_probe_before.txt and scratch/plan/p3-s4c-sidecar-pipe-dacl-2026-10-18.md §2).
    /// The single extra bit is <see cref="Synchronize"/>:
    ///
    /// * an entry granting exactly <c>ClientMinimum</c> refused even the read-half request
    ///   <c>0x00000081</c>, which is a subset of the grant — so the refusal was not about a bit the
    ///   client asked for and did not have;
    /// * the same entry granting <c>ClientMinimum | Synchronize</c> opened that same request with 0, for
    ///   both candidate subjects (the logon SID and the token's user SID);
    /// * granting <c>ClientMinimum | ReadControl</c> instead still refused everything, which is what
    ///   rules the standard-rights bit out;
    /// * <c>GENERIC_WRITE</c> stayed refused at every shape measured, including this one.
    ///
    /// The reading the numbers support: a synchronous <c>CreateFileW</c> on a named pipe presents the
    /// rights it names **plus** <c>SYNCHRONIZE</c> to the access check, so a grant without that bit
    /// cannot cover any request at all — and code 5 is what a request wider than the grant is, whatever
    /// the reason it gets read as. This is one bit, and it is not a widening of who is granted anything.
    public const uint ClientGrant = ClientMinimum | Synchronize;

    /// Anything in this set is "write" in the sense §8.1 item 4 forbids for <c>world</c>.
    public static readonly IReadOnlyList<uint> WriteFamily = new[]
    {
        WriteData, AppendDataOrCreatePipeInstance, WriteExtendedAttributes, WriteAttributes,
        WriteDacl, WriteOwner, GenericWrite, GenericAll, MaximumAllowed,
    };

    public static bool GrantsWrite(uint mask) => WriteFamily.Any(bit => (mask & bit) != 0);
}

/// <summary>One requested entry. A deny entry is expressible because the compiler has to be able to
/// say no to a configuration, not merely fail to produce one.</summary>
public sealed record AclGrant(string Identity, string? Sid, uint AccessMask, bool IsDeny = false);

/// <summary>The whole request: entries plus whether the ACL is protected from inheritance. The
/// default SD inherits from the object namespace per Microsoft's description of
/// <c>lpSecurityAttributes = NULL</c>; this project's shape is an explicit protected DACL, and a
/// spec that leaves inheritance on is refused rather than silently widened.</summary>
public sealed record AclSpec(IReadOnlyList<AclGrant> Grants, bool InheritanceProtected = true);

/// <summary>A refused configuration, named by word. Not by prose about the offending SID.</summary>
public sealed class PipeAclRejectedException : Exception
{
    public PipeAclRejectedException(string word, string identity)
        : base("acl refused: " + word + " at " + identity) => Word = word;

    public string Word { get; }
}

/// <summary>What the compiler produced. <see cref="Sddl"/> is a **rendering for the console and the
/// refusal report only** — the descriptor that reaches the object is the binary ACL in
/// <see cref="NativeAcl"/>, because a right-letter form this project has no documented grammar for
/// (V-1 §1-B item 4) is not a form it can state exactly. The mask the object carries is the requested
/// number either way: read back as 0x00000183 for the shape this project shipped until P3-S-4c, and as
/// 0x00100183 for the client-facing entry it ships now, each of them the number the entry was asked to
/// carry (the first reading is registered as §8 item 9, the second as the arm matrix's own rows).
/// <see cref="EffectNotVerified"/> stays always set for one reason and not for the other: compiling an
/// ACL is not having measured what a check does with it **across an integrity boundary**, which is the
/// half that remains a bench question.</summary>
public sealed record CompiledAcl(IReadOnlyList<AclGrant> Grants, string Sddl, bool EffectNotVerified);

/// <summary>
/// The DACL compiler. Its job is to be the single place where "who may connect to this pipe" is
/// decided, and to refuse the shapes the rulings forbid. Six refusals, each its own machine word in
/// <see cref="PipeAclRejectWords"/>; the gate has a case per refusal, and one of them is the reverse
/// assertion this seat was asked for: a spec that grants <c>world</c> write **must not compile**.
/// </summary>
public static class PipeAclCompiler
{
    /// Identities that stand on the server side of the pipe and are therefore allowed the coarse
    /// masks. Everything else is client-facing, and the narrow rules apply to it.
    private static readonly IReadOnlySet<string> ServerSideIdentities =
        new HashSet<string>(StringComparer.Ordinal) { AclIdentityWords.SystemSid, AclIdentityWords.AdministratorsSid };

    /// The shape this project builds by default: the two server-side subjects keep full control (the
    /// same subjects the OS default SD names), and the only client-facing entry is the logon SID of
    /// the session, which is the收紧 measure Microsoft's named-pipe page actually names — "use the
    /// logon SID on the DACL for the pipe" (V-1 §1-A-4 item 4). No <c>world</c> entry at all.
    ///
    /// Why the logon SID is still the subject, stated as a measurement rather than as a convention: the
    /// arm matrix named the logon SID and the token's user SID in otherwise identical descriptors and
    /// both behaved identically at every mask, so the subject was never the variable — and the logon SID
    /// is the narrower of the two, since it stands for one logon session rather than for the user in
    /// every session. It is reachable on this machine: an entry naming it, carrying
    /// <see cref="PipeRights.ClientGrant"/>, opened from this same token with code 0. What stays unproven
    /// is the case this face cannot build — a client in another session or another integrity level, where
    /// the logon SID of the server's session is simply not in the client's token. See the seat's §6.
    public static AclSpec MinimalSpec(string? logonSid, string? systemSid = null, string? administratorsSid = null)
    {
        var grants = new List<AclGrant>
        {
            new(AclIdentityWords.SystemSid, systemSid ?? WellKnownSidText.System, PipeRights.GenericAll),
            new(AclIdentityWords.AdministratorsSid, administratorsSid ?? WellKnownSidText.Administrators, PipeRights.GenericAll),
        };

        if (!string.IsNullOrEmpty(logonSid))
            grants.Add(new AclGrant(AclIdentityWords.LogonSid, logonSid, PipeRights.ClientGrant));

        return new AclSpec(grants);
    }

    public static CompiledAcl Compile(AclSpec spec)
    {
        if (!spec.InheritanceProtected)
            throw new PipeAclRejectedException(PipeAclRejectWords.InheritedAclRefused, AclIdentityWords.World);

        foreach (var grant in spec.Grants)
        {
            if (!AclIdentityWords.IsPinned(grant.Identity))
                throw new PipeAclRejectedException(PipeAclRejectWords.IdentityMissing, grant.Identity);

            if (string.IsNullOrWhiteSpace(grant.Sid))
                throw new PipeAclRejectedException(PipeAclRejectWords.IdentityMissing, grant.Identity);

            if (ServerSideIdentities.Contains(grant.Identity))
                continue;

            // Refusal 1: the forbidden configuration, by name. Ruling §8.1 item 4.
            if (grant.Identity == AclIdentityWords.World && !grant.IsDeny && PipeRights.GrantsWrite(grant.AccessMask))
                throw new PipeAclRejectedException(PipeAclRejectWords.EveryoneWriteRefused, grant.Identity);

            // Refusal 2: coarse write masks expand to the create-instance right, so they are
            // unusable for a client-facing entry no matter which identity it names.
            if ((grant.AccessMask & PipeRights.GenericWrite) != 0
                || (grant.AccessMask & PipeRights.GenericAll) != 0
                || (grant.AccessMask & PipeRights.MaximumAllowed) != 0)
                throw new PipeAclRejectedException(PipeAclRejectWords.GenericWriteRefused, grant.Identity);

            // Refusal 3: the aliasing itself. Giving write in the individual form is fine; giving
            // 0x4 is handing out the right to claim this pipe's name.
            if ((grant.AccessMask & PipeRights.AppendDataOrCreatePipeInstance) != 0)
                throw new PipeAclRejectedException(PipeAclRejectWords.CreateInstanceBitRefused, grant.Identity);
        }

        // Refusal 4: without a logon SID entry there is no client that can pass the check at all, and
        // the fallback for that is not "widen the ACL" — an unreadable token is a hard stop.
        if (!spec.Grants.Any(g => g.Identity == AclIdentityWords.LogonSid && !g.IsDeny))
            throw new PipeAclRejectedException(PipeAclRejectWords.LogonSidMissing, AclIdentityWords.LogonSid);

        return new CompiledAcl(spec.Grants, ToSddl(spec), true);
    }

    /// A rendering, not the artifact. The rights field is written as the number itself because
    /// Microsoft's documentation contains **no minimal SDDL sample for a named pipe** (V-1 §1-B item 4),
    /// so there is no right-letter vocabulary this seat could quote; and because the string is a form
    /// the project cannot state exactly, the server builds from the numbers instead. Nothing here claims
    /// the string reached the object as another value — the native read-back says it did not. The
    /// rendering remains because a refusal has to be reportable and because the console face prints what
    /// was requested.
    public static string ToSddl(AclSpec spec)
    {
        if (!spec.InheritanceProtected)
            throw new PipeAclRejectedException(PipeAclRejectWords.InheritedAclRefused, AclIdentityWords.World);

        var sb = new StringBuilder("D:");
        if (spec.InheritanceProtected)
            sb.Append('P');

        // Canonical order: deny entries before allow entries, so a later widening cannot undo one.
        foreach (var grant in Ordered(spec))
        {
            var sid = grant.Sid;
            if (string.IsNullOrWhiteSpace(sid) || !IsSidShape(sid))
                throw new PipeAclRejectedException(PipeAclRejectWords.IdentityMissing, grant.Identity);

            sb.Append(grant.IsDeny ? "(D;" : "(A;")
                .Append(';')
                .Append("0x")
                .Append(grant.AccessMask.ToString("X8", CultureInfo.InvariantCulture))
                .Append(";;;")
                .Append(sid)
                .Append(')');
        }

        return sb.ToString();
    }

    private static IEnumerable<AclGrant> Ordered(AclSpec spec)
    {
        var ordered = new List<AclGrant>(spec.Grants);
        ordered.Sort((left, right) => (left.IsDeny == right.IsDeny)
            ? string.CompareOrdinal(left.Identity, right.Identity)
            : (left.IsDeny ? -1 : 1));
        return ordered;
    }

    /// A shape check on the SID text, not an authority check: a string that is not a SID must not be
    /// able to produce a descriptor that looks valid. The authority of a SID is the question the access
    /// check answers, and this seat has not measured that answer.
    public static bool IsSidShape(string? sid)
    {
        if (string.IsNullOrEmpty(sid) || !sid.StartsWith("S-1-", StringComparison.Ordinal))
            return false;

        var parts = sid.Split('-');
        if (parts.Length < 3)
            return false;

        for (var i = 2; i < parts.Length; i++)
        {
            var part = parts[i];
            if (part.Length == 0)
                return false;

            var hex = part.StartsWith("0x", StringComparison.OrdinalIgnoreCase);
            var digits = hex ? part[2..] : part;
            if (digits.Length == 0)
                return false;

            foreach (var c in digits)
            {
                var ok = hex
                    ? Uri.IsHexDigit(c)
                    : char.IsAsciiDigit(c);
                if (!ok)
                    return false;
            }
        }

        return true;
    }

    /// The client-facing mask this project asks for, as the invariant a test can state without
    /// restating the number: read and write the data, read and write the attributes, and **not one bit**
    /// of the create-instance right, which is the bit a coarse write would have carried in.
    public static bool CarriesNoInstanceBit(uint mask) => (mask & PipeRights.AppendDataOrCreatePipeInstance) == 0;
}

/// <summary>
/// The two well-known SID texts this project writes as defaults. They are texts, not claims about what
/// is in anyone's token: the server-side grants are built from them because the OS default descriptor
/// for a named pipe names those subjects (V-1 §1-A-2), and the client-facing grant is always built
/// from a SID this process read out of its own token.
/// </summary>
public static class WellKnownSidText
{
    public const string System = "S-1-5-18";
    public const string Administrators = "S-1-5-32-544";
    public const string World = "S-1-1-0";
}
