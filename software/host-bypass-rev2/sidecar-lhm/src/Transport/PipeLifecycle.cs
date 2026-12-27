using System;
using System.Collections.Generic;
using SidecarLhm.Protocol;
using SidecarLhm.Runtime;

namespace SidecarLhm.Transport;

/// <summary>One observed pipe fact: which call it came out of, and the number that call returned.</summary>
public sealed record PipeCall(string CallSite, int? Code);

/// <summary>
/// What this process asked <c>CreateNamedPipe</c> for. Held as data because the only honest producer of
/// the <c>attributes_differ</c> word is a comparison between what this process asked for and what it
/// asked for last time — a self-check. Inferring it about somebody else's pipe would be the guess
/// V-1 §2-B class 6 warns about.
/// </summary>
public sealed record PipeAttributes(
    string TransmissionMode,
    int MaxInstances,
    int InBufferSize,
    int OutBufferSize,
    uint OpenMode)
{
    public bool DiffersFrom(PipeAttributes? other) =>
        other is not null &&
        (TransmissionMode != other.TransmissionMode
         || MaxInstances != other.MaxInstances
         || InBufferSize != other.InBufferSize
         || OutBufferSize != other.OutBufferSize
         || OpenMode != other.OpenMode);
}

/// <summary>
/// The lifecycle answer for one observation: a life word, and the transport-plane words it is allowed
/// to carry. Only <c>transport</c> may appear here, by <see cref="PipeFacts.AssertTransportPlaneOnly"/>;
/// a driver word would be the collapse ruling §8.1 item 2 forbids.
/// </summary>
public sealed record PipeFact(
    string Life,
    string? Status,
    string? Detail,
    int? Code,
    string CallSite)
{
    public bool IsTransportPlane => Status == StatusWords.Transport;
}

/// <summary>
/// The seven misjudgment classes of V-1 §2-B, each with its own word, plus the states that are not
/// misjudgments but still have to be tellable apart. This is the half of duty 3 that can be gated
/// without a second process: an observation goes in, a word comes out, and nothing in the table may
/// answer "the sidecar is not running" for a server that is running.
/// </summary>
public static class PipeFacts
{
    /// <paramref name="requestedAttributesDiffer"/> is this process's own self-check, not a claim about
    /// another creator's pipe. Null means no earlier instance to compare with, which keeps class 6 on
    /// the <c>same_name_conflict</c> cell instead of picking a cause.
    public static PipeFact Classify(PipeCall call, bool? requestedAttributesDiffer = null)
    {
        var code = call.Code;
        return (call.CallSite, code) switch
        {
            // Not started: no instance was ever created. The only cell in this table that is allowed to
            // say that, and the only one whose detail word is `peer_absent`.
            (CallSiteWords.ClientOpen, Win32Codes.FileNotFound) =>
                Transport(call, PipeLifeWords.NoLifeFact, DetailWords.PeerAbsent),

            // Class 1: the server is alive and every instance is connected. Reporting this as "not
            // started" is the misjudgment this word exists to prevent.
            (CallSiteWords.ClientOpen, Win32Codes.PipeBusy) =>
                Transport(call, PipeLifeWords.InstancesAllBusy, DetailWords.PeerBusy),

            // Class 2: a wait that timed out, or a wait that found no pending ConnectNamedPipe.
            (CallSiteWords.WaitNamedPipe, Win32Codes.SemTimeout) =>
                Transport(call, PipeLifeWords.NoPendingListener, DetailWords.PeerBusy),
            (CallSiteWords.WaitNamedPipe, null) =>
                Transport(call, PipeLifeWords.NoPendingListener, DetailWords.PeerAbsent),

            // Class 3: the call reports failure and the connection is good, and the listening state on
            // its own is not a death either.
            (CallSiteWords.ConnectNamedPipe, Win32Codes.PipeConnected) =>
                Transport(call, PipeLifeWords.ClientConnectedEarly, null),
            (CallSiteWords.ConnectNamedPipe, Win32Codes.PipeListening) =>
                Transport(call, PipeLifeWords.InstanceListening, null),
            (CallSiteWords.ConnectNamedPipe, null) =>
                Transport(call, PipeLifeWords.InstanceConnected, null),

            // Class 3/7: a previous client left and the server has not disconnected yet — a transition,
            // and the same number a crash reports on a read, which is why the call site is half the key.
            (CallSiteWords.ConnectNamedPipe, Win32Codes.NoData) =>
                Transport(call, PipeLifeWords.ClosedNotDisconnected, DetailWords.PeerDied),
            (CallSiteWords.DisconnectSide, Win32Codes.NoData) =>
                Transport(call, PipeLifeWords.DisconnectInProgress, null),

            // Class 4: a write parked on the pipe write quota. The buffer sizes are advisory, so a
            // parked write is evidence about the buffer, not about whether the peer is alive.
            (CallSiteWords.WriteSide, null) =>
                Transport(call, PipeLifeWords.WriteBlockedByQuota, null),

            // The peer is gone, by the codes V-1 §2-A-2 lists for a pipe with nothing on the other end.
            // Which of the three a crash produces on which call is 2-C item 1 and is **not** claimed
            // here; the number travels with the word so a peer can separate them later.
            (CallSiteWords.ReadSide, Win32Codes.BrokenPipe) =>
                Transport(call, PipeLifeWords.ConnectionEnded, DetailWords.PeerDied),
            (CallSiteWords.ReadSide, Win32Codes.PipeNotConnected) =>
                Transport(call, PipeLifeWords.ConnectionEnded, DetailWords.PeerDied),
            (CallSiteWords.ReadSide, Win32Codes.NoData) =>
                Transport(call, PipeLifeWords.ClosedNotDisconnected, DetailWords.PeerDied),

            // Class 5: refused across a logon-session boundary. Refused, and not absent. Code 5, and
            // still not a permission verdict about anyone's token.
            (CallSiteWords.ClientOpen, Win32Codes.AccessDenied) =>
                Transport(call, PipeLifeWords.DeniedOtherLogonSession, DetailWords.OpenRefused),

            // Class 6: three causes share this number at this call. The self-check splits off the one
            // this process can actually know about; the rest stays one word.
            (CallSiteWords.CreateNamedPipe, Win32Codes.AccessDenied) =>
                Transport(
                    call,
                    requestedAttributesDiffer == true ? PipeLifeWords.AttributesDiffer : PipeLifeWords.SameNameConflict,
                    DetailWords.OpenRefused),

            _ => new PipeFact(PipeLifeWords.NoLifeFact, null, null, code, call.CallSite),
        };
    }

    private static PipeFact Transport(PipeCall call, string life, string? detail) =>
        new(life, StatusWords.Transport, detail, call.Code, call.CallSite);

    /// An observation that came out of a pipe call may only carry the transport status word, or none.
    public static void AssertTransportPlaneOnly(PipeFact fact)
    {
        if (fact.Status is not null && fact.Status != StatusWords.Transport)
            throw new ArgumentException("a pipe-call observation may not carry a driver-plane status word");
    }

    /// The other direction, stated once so both planes have a guard to point at: a ring0 probe may only
    /// carry ring0 / driver words, never <c>transport</c>, because "came up but cannot open ring0" and
    /// "did not come up" are two different sentences.
    public static void AssertDriverPlaneOnly(Ring0Probe probe)
    {
        var (status, _) = Ring0DeviceProbe.ToDriverPlane(probe);
        if (status == StatusWords.Transport)
            throw new ArgumentException("a ring0 observation may not be reported as a transport failure");
    }

    /// Every life word this classifier can produce, so a case can assert coverage of the set instead of
    /// a sample of it.
    public static IReadOnlyCollection<string> ProducedLifeWords() =>
        new[]
        {
            PipeLifeWords.NoLifeFact, PipeLifeWords.InstancesAllBusy, PipeLifeWords.NoPendingListener,
            PipeLifeWords.ClientConnectedEarly, PipeLifeWords.InstanceListening, PipeLifeWords.InstanceConnected,
            PipeLifeWords.ConnectionEnded, PipeLifeWords.ClosedNotDisconnected, PipeLifeWords.DisconnectInProgress,
            PipeLifeWords.WriteBlockedByQuota, PipeLifeWords.DeniedOtherLogonSession, PipeLifeWords.AttributesDiffer,
            PipeLifeWords.SameNameConflict,
        };
}

/// <summary>
/// The instance lifecycle as events, not as a process-exit subscription. Duty 3 states the rule this
/// implements: a client leaving ends that connection and the server accepts again; the sidecar learns
/// nothing from a child-process exit event, and the GUI does not terminate an elevated child
/// (ruling §8.1 item 2). The tracker is pure, so the sequence is gated without a second process.
/// </summary>
public sealed class PipeLifecycleTracker
{
    private readonly int _maxInstances;
    private string _state = PipeLifeWords.NoLifeFact;
    private long _connections;
    private long _disconnects;
    private int _attached;

    public PipeLifecycleTracker(int maxInstances = PipeSeam.MaxInstances)
    {
        if (maxInstances < 1 || maxInstances > 255)
            throw new ArgumentOutOfRangeException(nameof(maxInstances), "instance count must be 1..255");
        _maxInstances = maxInstances;
    }

    public int MaxInstances => _maxInstances;
    public string State => _state;
    public long ConnectionCount => _connections;
    public long DisconnectCount => _disconnects;
    public bool ClientAttached => _attached > 0;

    /// With the cap reached, a new client open is refused while the server is healthy: that is the
    /// difference between <c>instances_all_busy</c> and <c>peer_absent</c>, and the cap is why this
    /// tracker counts attachments instead of assuming one client per process. It projected one flag
    /// to 0/1 until P3-S-4a (registered §8 item 6), which made <c>instances_all_busy</c> unreachable
    /// for every cap above one; the number is the number now.
    public int AttachedClients => _attached;
    public bool HasFreeInstance => AttachedClients < _maxInstances;

    public void OnInstanceCreated() => _state = PipeLifeWords.InstanceListening;

    public void OnClientConnected()
    {
        if (!HasFreeInstance)
        {
            _state = PipeLifeWords.InstancesAllBusy;
            return;
        }

        _attached++;
        _connections++;
        _state = PipeLifeWords.InstanceConnected;
    }

    /// The event duty 3 is about: the client left. The instance's use ends and the next connect is a
    /// new connection on the same instance, which is what <c>instance_reused</c> names. Nothing here
    /// subscribes to a process exit.
    public void OnClientDisconnected()
    {
        _attached = _attached > 0 ? _attached - 1 : 0;
        _disconnects++;
        _state = PipeLifeWords.ClosedNotDisconnected;
    }

    public void OnDisconnectCalled() =>
        _state = _disconnects > 0 ? PipeLifeWords.InstanceReused : PipeLifeWords.InstanceListening;

    public void OnWriteParked() => _state = PipeLifeWords.WriteBlockedByQuota;

    public PipeCall OpenAttemptFromNewClient() =>
        new(CallSiteWords.ClientOpen, HasFreeInstance ? null : Win32Codes.PipeBusy);
}

/// <summary>
/// Who brings the process back. Held as data because the honest content right now is mostly
/// <see cref="RelaunchPolicyWords.PromptCountNotMeasured"/>: bench item 10 asks how many prompts each
/// bring-up costs and nobody has counted, so this type refuses to carry a number for it, and nothing in
/// this seat says an operator will see one prompt.
/// </summary>
public sealed record RelaunchPolicy(string WhoStarts, string WhoRestarts, string PromptCountPerRestart)
{
    /// The shape this seat ships: the sidecar does not bring itself back after it is gone, and the
    /// prompt count per bring-up is unmeasured. Whether the GUI or an operator performs the bring-up is
    /// the round's open归属 question, so both slots are stated instead of being decided here.
    public static RelaunchPolicy Shipped() =>
        new(RelaunchPolicyWords.StartedByOperator, RelaunchPolicyWords.NoAutomaticRelaunch,
            RelaunchPolicyWords.PromptCountNotMeasured);

    /// A policy that claimed "one prompt per session" would have a producer for nothing. This is the
    /// cell the gate asserts, so the claim cannot be introduced by editing a string.
    public bool HasPromptCountProducer => PromptCountPerRestart == RelaunchPolicyWords.PromptCountNotMeasured;
}
