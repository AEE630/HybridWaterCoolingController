using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;
using SidecarLhm.Protocol;

namespace SidecarLhm.Transport;

/// <summary>
/// The descriptor, built as the binary ACL the access check actually reads.
///
/// Why not the SDDL string. This seat first assembled <c>D:P(A;;0x00000183;;;&lt;logon sid&gt;)</c> and
/// handed it to the string translator. The object accepted it, and every client open shape still came
/// back 5 — bit for bit what the binary ACL later produced too. Reading that DACL back off the object
/// rendered the entry's rights as the letters <c>CCDCLOCR</c>, and the note in this file used to read
/// the letters as a wrong value. P3-S-4a withdrew that reading, because the native read-back
/// (<c>ReadAceList</c>, registered as §8 item 9) printed <c>0x00000183</c> for the same entry: with no
/// object-type GUID in the call, the translator spells the four individual bits 0x1|0x2|0x80|0x100 with
/// the directory-service extended-permission alphabet (CC/LO/DC/CR), so the letters and the number are
/// the same mask on the same object. What is still true, and is the reason this file writes bytes, is
/// the documented absence: Microsoft publishes no minimal SDDL sample for a named pipe (V-1 §1-B item
/// 4), so there is no quoted grammar this project could state its request in, and a descriptor nobody
/// can write down exactly is one it must not ship.
///
/// So the ACEs below are written as bytes: the mask is the number in <see cref="PipeRights"/>, nothing
/// between that number and the object. The read-back side of this file exists so that claim is
/// checkable rather than asserted — the delivered gate has the pure half, and the real object is
/// measured by the <c>pipe-probe</c> face.
///
/// What P3-S-4c added, and what it settled: the "every client open shape still came back 5" above was
/// never a fact about the delivery form, the Sid, or the machine's elevation policy. It was one bit of
/// the mask. <c>DaclExperiment</c> holds this file's descriptor fixed and varies one thing per arm, and
/// the same descriptor built here opened with code 0 the moment the client-facing entry carried
/// <see cref="PipeRights.ClientGrant"/> instead of <see cref="PipeRights.ClientMinimum"/> — with the
/// read-back of each arm printing exactly the mask that arm asked this file to write. The bytes this
/// file lays out were right; the number it was asked to put in them was one bit short.
/// </summary>
public static class NativeAcl
{
    private const byte AceRevision = 2;
    private const int AceHeaderBytes = 8;
    private const int AceTypeOffset = 0;
    private const int AceMaskOffset = 4;
    private const int AceSidOffset = 8;

    private const byte AccessAllowedAce = 0x00;
    private const byte AccessDeniedAce = 0x01;

    private const uint SecurityDescriptorRevision = 1;
    private const uint SeDaclProtected = 0x00001000;

    /// Room for an absolute descriptor on either word width this runtime can be loaded on; overcharging
    /// a buffer is safe, undercharging it is the access violation above.
    private const int SecurityDescriptorMinBytes = 64;

    [StructLayout(LayoutKind.Sequential)]
    private struct AclSizeInformation
    {
        public int AceCount;
        public int AclBytesInUse;
        public int AclBytesFree;
    }

    private const int AclSizeInformationClass = 2;

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool ConvertStringSidToSidW(string stringSid, out IntPtr sid);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool ConvertSidToStringSidW(IntPtr sid, out IntPtr stringSid);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern uint GetLengthSid(IntPtr sid);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool InitializeSecurityDescriptor(IntPtr descriptor, uint revision);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetSecurityDescriptorDacl(IntPtr descriptor, bool daclPresent, IntPtr dacl, bool daclDefaulted);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetSecurityDescriptorControl(IntPtr descriptor, uint mask, uint bits);

    /// The absolute descriptor built above is not what an object-creating call accepts: passing one to
    /// <c>CreateNamedPipeW</c> was measured here to fail with 1336 (ERROR_INVALID_ACL). A descriptor
    /// that travels to an object has to be **self-relative**, i.e. carry its ACL inline instead of
    /// pointing at one in this process's address space. Two calls: the first asks for the size, the
    /// second fills the buffer.
    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool MakeSelfRelativeSD(IntPtr absoluteDescriptor, IntPtr selfRelativeDescriptor, ref int size);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetAclInformation(
        IntPtr acl, ref AclSizeInformation info, int length, int infoClass);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetSecurityDescriptorControl(
        IntPtr descriptor, out ushort control, out byte revision);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetAce(IntPtr acl, int index, out IntPtr ace);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern int GetSecurityInfo(
        IntPtr handle, int objectType, uint securityInfo,
        IntPtr sidOwner, IntPtr sidGroup, IntPtr dacl, IntPtr sacl,
        out IntPtr securityDescriptor);

    /// The other half of "how does a descriptor reach an object": <see cref="BuildDescriptor"/> hands one
    /// to a creating call, this one writes onto an object that already exists. The experiment face needs
    /// both because "the descriptor was refused" and "the descriptor was never delivered at create time"
    /// are different claims, and only writing the same ACL after the fact separates them.
    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetKernelObjectSecurity(
        IntPtr handle, uint securityInformation, IntPtr securityDescriptor);

    [DllImport("advapi32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetSecurityDescriptorDacl(IntPtr descriptor, out bool present, out IntPtr dacl, out bool defaulted);

    [DllImport("kernel32.dll")]
    private static extern IntPtr LocalFree(IntPtr handle);

    private const int SeKernelObject = 6;
    private const uint DaclSecurityInformation = 0x00000004;
    private const uint LabelSecurityInformation = 0x00000010;
    private const uint ProtectedDaclSecurityInformation = 0x80000000;

    /// One ACE as the builder will write it.
    private sealed record AceEntry(bool IsDeny, uint Mask, string Sid);

    /// The ACL is assembled by the system from explicit-access entries rather than from bytes this
    /// file lays out. Measured reason: a hand-written ACE in the order the ACCESS_ALLOWED_ACE table
    /// gives (type, flags, padding, mask, inline SID) walked back correctly through every user-mode
    /// reader and still reached <c>CreateNamedPipeW</c> as 1336 ERROR_INVALID_ACL, so at least one byte
    /// of that layout is not what the kernel expects and this seat has no authority to guess which.
    /// <c>SetEntriesInAclW</c> produces the bytes; the mask is still exactly the one
    /// <see cref="PipeAclCompiler"/> approved, and that is the part this project owns.
    [StructLayout(LayoutKind.Sequential)]
    private struct Trustee
    {
        public IntPtr MultipleTrustee;
        public uint MultipleTrusteeOperation;
        public uint TrusteeForm;
        public uint TrusteeType;

        /// With <c>TrusteeForm = TRUSTEE_IS_SID</c> this field carries the PSID itself, not a name.
        public IntPtr Name;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ExplicitAccess
    {
        public uint AccessPermissions;
        public uint AccessMode;
        public uint Inheritance;
        public Trustee Trustee;
    }

    private const uint TrusteeIsSid = 0;
    private const uint TrusteeIsUnknown = 0;
    private const uint GrantAccess = 1;
    private const uint DenyAccess = 3;
    private const uint NoInheritance = 0;

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern uint SetEntriesInAclW(
        uint count, ExplicitAccess[] explicitAccess, IntPtr oldAcl, out IntPtr newAcl);

    /// Builds the security descriptor in absolute form. The caller owns the returned pointer and must
    /// release it with <see cref="Free"/>; it stays alive for as long as
    /// <c>CreateNamedPipeW</c> needs it.
    /// <exception cref="PipeAclRejectedException">a SID text the system will not parse, or an empty
    /// request. An unparseable SID is a refusal, not a skipped entry: a descriptor missing the logon
    /// SID is exactly the widened shape §8.1 item 4 forbids.</exception>
    public static IntPtr BuildDescriptor(IReadOnlyList<AclGrant> grants)
    {
        var ordered = new List<AceEntry>();
        foreach (var grant in grants)
        {
            if (string.IsNullOrWhiteSpace(grant.Sid) || !PipeAclCompiler.IsSidShape(grant.Sid))
                throw new PipeAclRejectedException(PipeAclRejectWords.IdentityMissing, grant.Identity);

            ordered.Add(new AceEntry(grant.IsDeny, grant.AccessMask, grant.Sid!));
        }

        // Deny entries first: an access check walks the ACL in order, and that order is the only thing
        // that makes a deny mean anything.
        ordered.Sort((left, right) => left.IsDeny == right.IsDeny
            ? string.CompareOrdinal(left.Sid, right.Sid)
            : (left.IsDeny ? -1 : 1));

        var sidBuffers = new List<IntPtr>();
        var entries = new List<ExplicitAccess>();
        var dacl = IntPtr.Zero;
        var descriptor = IntPtr.Zero;
        try
        {
            foreach (var entry in ordered)
            {
                if (!ConvertStringSidToSidW(entry.Sid, out var sid) || sid == IntPtr.Zero)
                    throw new PipeAclRejectedException(PipeAclRejectWords.IdentityMissing, entry.Sid);

                sidBuffers.Add(sid);
                entries.Add(new ExplicitAccess
                {
                    AccessPermissions = entry.Mask,
                    AccessMode = entry.IsDeny ? DenyAccess : GrantAccess,
                    Inheritance = NoInheritance,
                    Trustee = new Trustee
                    {
                        MultipleTrustee = IntPtr.Zero,
                        MultipleTrusteeOperation = 0,
                        TrusteeForm = TrusteeIsSid,
                        TrusteeType = TrusteeIsUnknown,

                        // With TrusteeForm = TRUSTEE_IS_SID this field is the PSID, not a name.
                        Name = sid,
                    },
                });
            }

            if (entries.Count == 0)
                throw new PipeAclRejectedException(PipeAclRejectWords.LogonSidMissing, AclIdentityWords.LogonSid);

            var aclCode = SetEntriesInAclW((uint)entries.Count, entries.ToArray(), IntPtr.Zero, out dacl);
            if (aclCode != 0 || dacl == IntPtr.Zero)
                throw new PipeAclRejectedException(
                    PipeAclRejectWords.AclEffectNotVerified, "set_entries_in_acl_" + aclCode);

            // An absolute descriptor is a buffer the caller owns: InitializeSecurityDescriptor writes
            // into it rather than handing one back, and passing an uninitialized pointer to it is the
            // access violation this project measured on its first run.
            descriptor = Marshal.AllocHGlobal(SecurityDescriptorMinBytes);
            if (!InitializeSecurityDescriptor(descriptor, SecurityDescriptorRevision))
                throw new PipeAclRejectedException(PipeAclRejectWords.AclEffectNotVerified, "descriptor");

            // Present with an empty ACL means "nothing is allowed", which is the safe reading of a
            // request with no grants; a *null* DACL would mean the opposite, so it is never written.
            if (!SetSecurityDescriptorDacl(descriptor, true, dacl, false))
                throw new PipeAclRejectedException(PipeAclRejectWords.AclEffectNotVerified, "dacl");

            SetSecurityDescriptorControl(descriptor, SeDaclProtected, SeDaclProtected);
            return ToSelfRelative(descriptor);
        }
        catch
        {
            if (descriptor != IntPtr.Zero)
                Free(descriptor);
            throw;
        }
        finally
        {
            foreach (var sid in sidBuffers)
                LocalFree(sid);
            if (dacl != IntPtr.Zero)
                LocalFree(dacl);
        }
    }

    private static void WriteLittleEndian(int bits, byte[] target, int offset, int value)
    {
        var raw = BitConverter.GetBytes(value);
        Array.Copy(raw, 0, target, offset, bits / 8);
    }

    /// Converts the absolute descriptor into the self-relative form an object-creating call accepts, and
    /// releases the absolute one. A failure here is a refusal with a word: the caller must not be able
    /// to fall through to "no security at all", which is the wide-open shape and the one §8.1 item 4 is
    /// about.
    private static IntPtr ToSelfRelative(IntPtr absolute)
    {
        var size = 0;
        MakeSelfRelativeSD(absolute, IntPtr.Zero, ref size);
        var code = Marshal.GetLastWin32Error();
        if (size <= 0)
            throw new PipeAclRejectedException(
                PipeAclRejectWords.AclEffectNotVerified, "self_relative_size_" + code);

        var buffer = Marshal.AllocHGlobal(size);
        if (!MakeSelfRelativeSD(absolute, buffer, ref size))
        {
            Marshal.FreeHGlobal(buffer);
            throw new PipeAclRejectedException(
                PipeAclRejectWords.AclEffectNotVerified, "self_relative_" + Marshal.GetLastWin32Error());
        }

        Free(absolute);
        return buffer;
    }

    /// The descriptor buffer is one this file allocated, so it is released the same way. The pointers
    /// the security APIs hand back (a SID string, a descriptor read from an object) are the ones that
    /// need <c>LocalFree</c>, and mixing the two corrupts the heap.
    ///
    /// Reads the descriptor this file just built, before it has gone anywhere near an object, and
    /// reports what a walker sees: the control bits, whether the DACL is present, the ACE count and
    /// each ACE's type, mask and SID text. This exists because the first object-creating attempt
    /// failed with 1336 (ERROR_INVALID_ACL), and "the ACL we meant to build" is a claim only a walk can
    /// answer.
    public static string InspectBuilt(IReadOnlyList<AclGrant> grants)
    {
        var descriptor = IntPtr.Zero;
        try
        {
            descriptor = BuildDescriptor(grants);
            GetSecurityDescriptorControl(descriptor, out var control, out var revision);
            GetSecurityDescriptorDacl(descriptor, out var present, out var dacl, out var defaulted);
            return "control=0x" + control.ToString("X4") + " sd_revision=" + revision +
                " dacl_present=" + present + " dacl_defaulted=" + defaulted + " aces=" + Walk(dacl);
        }
        catch (Exception ex)
        {
            return "inspect_threw=" + ex.GetType().Name;
        }
        finally
        {
            Free(descriptor);
        }
    }

    private static string Walk(IntPtr dacl)
    {
        if (dacl == IntPtr.Zero)
            return "no_dacl";

        var info = new AclSizeInformation();
        if (!GetAclInformation(dacl, ref info, Marshal.SizeOf<AclSizeInformation>(), AclSizeInformationClass))
            return "acl_info_failed_" + Marshal.GetLastWin32Error();

        var found = new List<string>();
        for (var index = 0; index < info.AceCount; index++)
        {
            if (!GetAce(dacl, index, out var ace))
            {
                found.Add("ace_" + index + "_read_failed");
                continue;
            }

            var mask = (uint)Marshal.ReadInt32(ace, AceMaskOffset);
            var type = Marshal.ReadByte(ace, AceTypeOffset);
            if (!ConvertSidToStringSidW(IntPtr.Add(ace, AceSidOffset), out var sidTextPointer) || sidTextPointer == IntPtr.Zero)
            {
                found.Add("type_" + type + "_mask_0x" + mask.ToString("X8") + "_sid_unresolved");
                continue;
            }

            try
            {
                found.Add("type_" + type + "_mask_0x" + mask.ToString("X8") + "_sid_" + Marshal.PtrToStringUni(sidTextPointer));
            }
            finally
            {
                LocalFree(sidTextPointer);
            }
        }

        var dump = new StringBuilder("dump=");
        for (var offset = 0; offset < info.AclBytesInUse + 80; offset++)
            dump.Append(Marshal.ReadByte(dacl, offset).ToString("X2")).Append(' ');
        return dump + " ace_count=" + info.AceCount + " bytes_in_use=" + info.AclBytesInUse +
            " [" + string.Join("|", found) + "]";
    }

    public static void Free(IntPtr descriptor)
    {
        if (descriptor != IntPtr.Zero)
            Marshal.FreeHGlobal(descriptor);
    }

    /// Writes this project's compiled DACL onto an object that is already there, protected from
    /// inheritance, and reports the call's own number. Probe face only: the serve path delivers its
    /// descriptor at create time and never rewrites one, because an object that exists for the length of
    /// one call is an object a same-name claim can be served by in the meantime.
    /// <returns>the win32 number of the write, or null when the descriptor never reached a write at all
    /// — a refusal is not a code, and inventing one in this slot would turn "the ACL was refused" into a
    /// number a reader could look up in the wrong table.</returns>
    public static int? SetOnObject(SafeFileHandle handle, IReadOnlyList<AclGrant> grants)
    {
        var descriptor = IntPtr.Zero;
        try
        {
            descriptor = BuildDescriptor(grants);
            var ok = SetKernelObjectSecurity(
                handle.DangerousGetHandle(),
                DaclSecurityInformation | ProtectedDaclSecurityInformation,
                descriptor);
            return ok ? 0 : Marshal.GetLastWin32Error();
        }
        catch (PipeAclRejectedException)
        {
            return null;
        }
        finally
        {
            Free(descriptor);
        }
    }

    /// The read-back. Each ACE comes out as the number the object carries plus the SID text the object
    /// carries, which is the only pair of facts that can say "this descriptor is the one we asked for".
    /// A failure to read is reported as an empty list, never as an empty ACL.
    public static IReadOnlyList<(uint Mask, bool IsDeny, string Sid)> ReadAceList(SafeFileHandle handle)
    {
        var found = new List<(uint, bool, string)>();
        try
        {
            var code = GetSecurityInfo(handle.DangerousGetHandle(), SeKernelObject, DaclSecurityInformation,
                IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, out var sd);
            if (code != 0 || sd == IntPtr.Zero)
                return found;

            try
            {
                if (!GetSecurityDescriptorDacl(sd, out _, out var dacl, out _))
                    return found;

                var info = new AclSizeInformation();
                if (!GetAclInformation(dacl, ref info, Marshal.SizeOf<AclSizeInformation>(), AclSizeInformationClass))
                    return found;

                for (var index = 0; index < info.AceCount; index++)
                {
                    if (!GetAce(dacl, index, out var ace))
                        continue;

                    var mask = (uint)Marshal.ReadInt32(ace, AceMaskOffset);
                    var type = Marshal.ReadByte(ace, AceTypeOffset);

                    // The SID is stored inline at this offset, so the address of the field is the SID
                    // pointer the security APIs want; reading the field as a pointer value would be
                    // reading the SID's revision byte as an address.
                    var sid = IntPtr.Add(ace, AceSidOffset);
                    if (!ConvertSidToStringSidW(sid, out var sidTextPointer) || sidTextPointer == IntPtr.Zero)
                        continue;

                    try
                    {
                        var text = Marshal.PtrToStringUni(sidTextPointer) ?? string.Empty;
                        found.Add((mask, type == AccessDeniedAce, text));
                    }
                    finally
                    {
                        LocalFree(sidTextPointer);
                    }
                }

                return found;
            }
            finally
            {
                LocalFree(sd);
            }
        }
        catch (Exception)
            { return found; }
    }

    /// A stable rendering of the read-back for the console face. Not a payload line: a SID and a mask
    /// are diagnostic material and the periodic frames must not carry them.
    public static string DescribeAceList(IReadOnlyList<(uint Mask, bool IsDeny, string Sid)> aces)
    {
        var sb = new StringBuilder();
        foreach (var ace in aces)
        {
            if (sb.Length > 0)
                sb.Append('|');
            sb.Append(ace.IsDeny ? "D:" : "A:")
                .Append("0x")
                .Append(ace.Mask.ToString("X8"))
                .Append('@')
                .Append(ace.Sid);
        }

        return sb.Length == 0 ? "no_aces_read" : sb.ToString();
    }
}
