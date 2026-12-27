using System;
using System.IO.Pipes;

namespace SidecarLhm.Transport;

/// <summary>
/// The transport seam, deliberately thin, and **the boundary of this seat**: P3-S-1 hands over a
/// construction point, P3-S-2 owns everything that decides who may connect.
///
/// What is NOT done here, on purpose:
/// * no elevation, no manifest, no `ShellExecute`/`runas` path;
/// * no DACL, no SDDL, no `PipeSecurity` argument — the server is created with .NET's own defaults,
///   which for a named pipe means the OS default security descriptor. The measured wording of that
///   default (Microsoft, CreateNamedPipeW): full control to LocalSystem, administrators and the
///   creator owner, **read only** to Everyone and the anonymous account. So the open question that
///   P3-S-2 must answer by experiment is exactly this: a non-elevated GUI client asking for
///   GENERIC_WRITE on a pipe created by an elevated sidecar is not covered by the default SD's
///   Everyone entry, and whether it still connects rests on how `creator owner` and the UAC
///   filtered `Administrators` SID resolve in the access check — both registered as unproven in
///   research-named-pipe-elevation §1-B (items 1, 2, 3, 7).
/// * no connection, read or write exercised across processes in this seat.
///
/// The name carries no `lhm`: the banned-token gate scans periodic payload strings, and a pipe name
/// that ever rode a frame would then be refused by its own spelling. Keeping the name clean is cheap
/// insurance, not a claim about where the gate applies.
/// </summary>
public static class PipeSeam
{
    public const string DefaultPipeName = "hwcc-bypass-src-1";

    /// The five message tags are the whole vocabulary; anything else is a decode refusal, not a type.
    public const int MaxInstances = 1;
    public const int InBufferSize = 8192;
    public const int OutBufferSize = 8192;

    public static NamedPipeServerStream CreateDefaultSecurityServer(string pipeName = DefaultPipeName)
        => new(
            pipeName,
            PipeDirection.InOut,
            MaxInstances,
            PipeTransmissionMode.Byte,
            PipeOptions.Asynchronous,
            InBufferSize,
            OutBufferSize);
}
