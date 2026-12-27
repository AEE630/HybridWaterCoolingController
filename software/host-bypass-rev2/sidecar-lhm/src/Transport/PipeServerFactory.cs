using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;
using SidecarLhm.Protocol;
using SidecarLhm.Runtime;

namespace SidecarLhm.Transport;

/// <summary>
/// The server-side construction this seat owns, replacing P3-S-1's hand-over point
/// (<c>PipeSeam.CreateDefaultSecurityServer</c>, which passed no security at all and therefore got the
/// OS descriptor). Two things are done here that the default path cannot do:
///
/// * an **explicit DACL** from <see cref="PipeAclCompiler"/>, because the default descriptor names the
///   three subjects the non-elevated client is not a member of in the way that matters, and whether it
///   can still write rests on cells V-1 §1-B leaves open;
/// * <c>FILE_FLAG_FIRST_PIPE_INSTANCE</c>, because .NET's <see cref="System.IO.Pipes"/> types cannot
///   ask for it, and without it the documentation offers no protection at all against another process
///   claiming the name first with its own descriptor (V-1 §1-A-7).
///
/// The instance count is pinned at one and the requested attributes are computed from one place
/// (<see cref="RequestedAttributes"/>), so a re-armed instance cannot disagree with the first — the
/// "all instances must specify the same type/access/count/timeout" rule is what makes code 5 show up
/// at <c>CreateNamedPipe</c> in the first place (V-1 §2-B class 6).
/// </summary>
public static class PipeServerFactory
{
    public const uint PipeAccessDuplex = 0x00000003;
    public const uint FileFlagFirstPipeInstance = 0x00080000;
    public const uint PipeTypeByte = 0x00000000;
    public const uint PipeReadmodeByte = 0x00000000;
    public const uint PipeWait = 0x00000000;
    public const uint PipeRejectRemoteClients = 0x00000008;

    private const uint SddlRevision1 = 1;

    [StructLayout(LayoutKind.Sequential)]
    private struct SECURITY_ATTRIBUTES
    {
        public int Length;
        public IntPtr SecurityDescriptor;
        [MarshalAs(UnmanagedType.Bool)]
        public bool InheritHandle;
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateNamedPipeW(
        string name, uint openMode, uint pipeMode, uint maxInstances,
        uint inBufferSize, uint outBufferSize, uint defaultCollectionTimeout, IntPtr securityAttributes);

    // The string-to-descriptor translator is deliberately still not used, for the reason that survives
    // the measurements: a named pipe has no documented minimal SDDL right-letter sample (V-1 §1-B item
    // 4), so the string is a form this project cannot state exactly. NativeAcl writes the ACE bytes
    // instead, and the mask that reaches the object is the number PipeAclCompiler approved — read back
    // as 0x00000183 while that approved number was ClientMinimum, and as 0x00100183 for the entry
    // PipeRights.ClientGrant describes since P3-S-4c measured which of the two a client can actually
    // open. The old note here said the string had delivered some other value; the native
    // read-back in §8 item 9 shows the letter rendering and the number are the same mask, so that claim
    // is withdrawn. Its counterpart, reading a descriptor back as a string, stays below because a
    // read-back rendering is exactly what a diagnostic needs.
    [DllImport("kernel32.dll")]
    private static extern IntPtr LocalFree(IntPtr handle);

    [DllImport("advapi32.dll", SetLastError = true)]
    private static extern int GetSecurityInfo(
        IntPtr handle, int objectType, uint securityInfo,
        IntPtr sidOwner, IntPtr sidGroup, IntPtr dacl, IntPtr sacl,
        out IntPtr securityDescriptor);

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool ConvertSecurityDescriptorToStringSecurityDescriptorW(
        IntPtr securityDescriptor, uint revision, uint securityInfo, out string stringSecurityDescriptor, out int length);

    private const int SeKernelObject = 6;
    private const uint DaclSecurityInformation = 0x00000004;
    private const uint LabelSecurityInformation = 0x00000010;

    /// Reads the descriptor **back off the object** as the ACE list it really carries — the mask
    /// numbers and SID texts the access check will see. This is the only way this machine can say
    /// "what we assembled is what the object holds". V-1 §1-B item 2's measurement recipe is the same
    /// call with the SACL bit set for the integrity label; having the DACL land is still not a proof
    /// about what a check across an integrity boundary does with it, and that half stays bench-only.
    public static string ReadBackAces(SafeFileHandle handle) =>
        NativeAcl.DescribeAceList(NativeAcl.ReadAceList(handle));

    /// Reads the descriptor **back off the object**, which is the only way this machine can say whether
    /// what it assembled is what the object carries. V-1 §1-B item 2's measurement recipe is the same
    /// call with the SACL bit set; the integrity label is reported alongside the DACL for that reason.
    /// Reading it back proves the assembly landed; it still does not prove what an access check across
    /// an integrity boundary does with it.
    public static string ReadBackDescriptor(SafeFileHandle handle, bool withLabel)
    {
        try
        {
            var info = DaclSecurityInformation | (withLabel ? LabelSecurityInformation : 0);
            var code = GetSecurityInfo(handle.DangerousGetHandle(), SeKernelObject, info,
                IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, out var sd);
            if (code != 0 || sd == IntPtr.Zero)
                return "read_back_failed_code=" + code;

            try
            {
                if (!ConvertSecurityDescriptorToStringSecurityDescriptorW(
                        sd, SddlRevision1, info, out var text, out _))
                    return "read_back_failed_code=" + Marshal.GetLastWin32Error();

                return text;
            }
            finally
            {
                LocalFree(sd);
            }
        }
        catch (Exception ex)
        {
            return "read_back_threw=" + ex.GetType().Name;
        }
    }

    /// What the factory produced, or which call failed and with what number. Never a boolean: a
    /// failure to create is an observation, and the observation is a <see cref="PipeCall"/>.
    /// <see cref="AttributesDiffer"/> is this process's own self-comparison against the attributes it
    /// asked for earlier — the only thing allowed to produce the <c>attributes_differ</c> word.
    public sealed record Creation(
        RawPipeServer? Server,
        PipeCall? Call,
        CompiledAcl? Acl,
        bool AttributesDiffer = false)
    {
        public bool Succeeded => Server is not null;
    }

    /// The attributes this server asks for, on every instance, so a re-armed instance is
    /// self-consistent with the first one by construction rather than by luck.
    public static PipeAttributes RequestedAttributes(int maxInstances = PipeSeam.MaxInstances) =>
        new("byte", maxInstances, PipeSeam.InBufferSize, PipeSeam.OutBufferSize,
            PipeAccessDuplex | FileFlagFirstPipeInstance);

    /// <c>CreateNamedPipeW</c> wants the whole object-manager path, not the bare name — measured here:
    /// passing the bare name is error 123 (ERROR_INVALID_NAME) and nothing else. The name stays separate
    /// from the path because the payload gate scans names and a path must never ride a frame (P3-S-1
    /// §2.4, C26).
    public static string PathOf(string pipeName) => @"\\.\pipe\" + pipeName;

    public static Creation Create(
        string pipeName,
        AclSpec spec,
        int maxInstances = PipeSeam.MaxInstances,
        PipeAttributes? previouslyRequested = null)
    {
        CompiledAcl acl;
        try
        {
            acl = PipeAclCompiler.Compile(spec);
        }
        catch (PipeAclRejectedException rejected)
        {
            // Refused before anything was created: no permissive fallback, and no attempt to widen the
            // ACL to get a working server. The refusal word is the report.
            return new Creation(null,
                new PipeCall(CallSiteWords.NothingSeen, null),
                new CompiledAcl(Array.Empty<AclGrant>(), rejected.Word, true));
        }

        var requested = RequestedAttributes(maxInstances);
        var differs = requested.DiffersFrom(previouslyRequested);

        // The descriptor is the binary ACL, not a translated string: see NativeAcl's header note
        // for the measured reason. An unbuildable descriptor is a refusal with a word, never a
        // server created with no security at all.
        IntPtr sdPtr;
        try
        {
            sdPtr = NativeAcl.BuildDescriptor(acl.Grants);
        }
        catch (PipeAclRejectedException rejected)
        {
            return new Creation(null, new PipeCall(CallSiteWords.CreateNamedPipe, null),
                acl with { Sddl = rejected.Word }, differs);
        }

        try
        {
            var (handle, code) = CreateRaw(pipeName, sdPtr, maxInstances, requested);
            if (handle == new IntPtr(-1) || handle == IntPtr.Zero)
                return new Creation(null, new PipeCall(CallSiteWords.CreateNamedPipe, code), acl, differs);

            return new Creation(
                new RawPipeServer(new SafeFileHandle(handle, true)),
                new PipeCall(CallSiteWords.CreateNamedPipe, code),
                acl,
                differs);
        }
        catch (Exception)
        {
            return new Creation(null, new PipeCall(CallSiteWords.CreateNamedPipe, null), acl, differs);
        }
        finally
        {
            NativeAcl.Free(sdPtr);
        }
    }

    /// The one place that lays out <c>SECURITY_ATTRIBUTES</c> and calls <c>CreateNamedPipeW</c>, so the
    /// three paths that reach an object — the compiled descriptor, the probe's raw grant list, and no
    /// descriptor at all — cannot drift in their flags and differ only in the SD. Passing
    /// <c>IntPtr.Zero</c> here passes **no security attributes**, which is the default-SD control arm;
    /// an attributes block carrying a null descriptor would be a different object and is not built here.
    private static (IntPtr Handle, int Code) CreateRaw(
        string pipeName, IntPtr securityDescriptor, int maxInstances, PipeAttributes requested)
    {
        var saPtr = IntPtr.Zero;
        try
        {
            if (securityDescriptor != IntPtr.Zero)
            {
                var structSize = Marshal.SizeOf<SECURITY_ATTRIBUTES>();
                saPtr = Marshal.AllocHGlobal(structSize);
                var security = new SECURITY_ATTRIBUTES
                {
                    Length = structSize,
                    SecurityDescriptor = securityDescriptor,
                    InheritHandle = false,
                };
                Marshal.StructureToPtr(security, saPtr, false);
            }

            var handle = CreateNamedPipeW(
                PathOf(pipeName),
                requested.OpenMode,
                PipeTypeByte | PipeReadmodeByte | PipeWait | PipeRejectRemoteClients,
                (uint)maxInstances,
                (uint)PipeSeam.InBufferSize,
                (uint)PipeSeam.OutBufferSize,
                0,
                saPtr);

            return (handle, Marshal.GetLastWin32Error());
        }
        finally
        {
            if (saPtr != IntPtr.Zero)
            {
                Marshal.DestroyStructure<SECURITY_ATTRIBUTES>(saPtr);
                Marshal.FreeHGlobal(saPtr);
            }
        }
    }

    /// The experiment face's create: the grant list goes straight to the descriptor builder with **no
    /// compiler pass**, because an arm matrix that measures a shape has to be able to build shapes the
    /// shipped policy refuses. The compiled path above is the only one <c>Serve</c> reaches, and the
    /// gate asserts that split. An unbuildable descriptor yields a failed creation, never a server
    /// created with no security.
    public static Creation CreateWithGrantsForProbe(string pipeName, IReadOnlyList<AclGrant> grants)
    {
        var requested = RequestedAttributes();
        IntPtr sdPtr;
        try
        {
            sdPtr = NativeAcl.BuildDescriptor(grants);
        }
        catch (PipeAclRejectedException rejected)
        {
            return new Creation(null, new PipeCall(CallSiteWords.CreateNamedPipe, null),
                new CompiledAcl(grants, rejected.Word, true));
        }

        try
        {
            var (handle, code) = CreateRaw(pipeName, sdPtr, PipeSeam.MaxInstances, requested);
            if (handle == new IntPtr(-1) || handle == IntPtr.Zero)
                return new Creation(null, new PipeCall(CallSiteWords.CreateNamedPipe, code),
                    new CompiledAcl(grants, PipeAclCompiler.ToSddl(new AclSpec(grants)), true));

            return new Creation(
                new RawPipeServer(new SafeFileHandle(handle, true)),
                new PipeCall(CallSiteWords.CreateNamedPipe, code),
                new CompiledAcl(grants, PipeAclCompiler.ToSddl(new AclSpec(grants)), true));
        }
        catch (Exception)
        {
            return new Creation(null, new PipeCall(CallSiteWords.CreateNamedPipe, null), null);
        }
        finally
        {
            NativeAcl.Free(sdPtr);
        }
    }

    /// The same object with the descriptor written **after** creation instead of at it. Another arm of
    /// the same question: if the create-time delivery is what fails, this shape connects while the other
    /// one does not. Probe face only, for the same reason <see cref="CreateWithoutSecurity"/> is.
    public static (Creation Creation, int? SetCode) CreateThenSetAcl(string pipeName, IReadOnlyList<AclGrant> grants)
    {
        var creation = CreateWithoutSecurity(pipeName);
        if (!creation.Succeeded) return (creation, null);
        return (creation, NativeAcl.SetOnObject(creation.Server!.Handle, grants));
    }

    /// The same creation with **no security descriptor at all**, which is the control that separates
    /// "this project's descriptor refuses the client" from "something above the descriptor refuses the
    /// client" — the second half of V-1 §1-B items 3 and 7. Used only by the probe face, never by
    /// <c>serve</c>: a server built this way carries the OS descriptor, whose Everyone entry is
    /// read-only, and this seat's whole authorization claim is the explicit descriptor.
    public static Creation CreateWithoutSecurity(string pipeName)
    {
        var requested = RequestedAttributes();
        try
        {
            var (handle, code) = CreateRaw(pipeName, IntPtr.Zero, PipeSeam.MaxInstances, requested);
            if (handle == new IntPtr(-1) || handle == IntPtr.Zero)
                return new Creation(null, new PipeCall(CallSiteWords.CreateNamedPipe, code), null, false);

            return new Creation(
                new RawPipeServer(new SafeFileHandle(handle, true)),
                new PipeCall(CallSiteWords.CreateNamedPipe, code),
                null,
                false);
        }
        catch (Exception)
        {
            return new Creation(null, new PipeCall(CallSiteWords.CreateNamedPipe, null), null, false);
        }
    }

    /// The one place that decides what the serve path does when the token has no logon SID to bind:
    /// it stops. A wider descriptor is not the fallback, because the wider descriptor is the thing
    /// §8.1 item 4 forbids.
    public static AclSpec SpecFromTokenOrRefuse(string? logonSid) =>
        string.IsNullOrEmpty(logonSid)
            ? new AclSpec(new List<AclGrant>())
            : PipeAclCompiler.MinimalSpec(logonSid);

    /// A short rendering of the compiled descriptor for the operator's console. It is **not** a payload
    /// line: an SDDL string is not something the periodic frames may carry, and the periodic gate
    /// would refuse it on sight.
    public static string DescribeForConsole(CompiledAcl acl, RelaunchPolicy policy) =>
        new StringBuilder()
            .Append("grants=").Append(acl.Grants.Count)
            .Append(" effect_not_verified=").Append(acl.EffectNotVerified ? "true" : "false")
            .Append(" restart=").Append(policy.WhoRestarts)
            .Append(" prompt_count=").Append(policy.PromptCountPerRestart)
            .ToString();

    /// The client shapes the local probe opens with, in one pass: the individual-rights request this
    /// project asks of a client, and the coarse <c>GENERIC_WRITE</c> request the compiled DACL is
    /// supposed to refuse. Recorded side by side so the bench gets a pair, not a number and an
    /// inference.
    public static IReadOnlyList<(string Name, uint Access)> ClientProbeShapes() => RawPipeClient.ProbeOpenShapes();
}
