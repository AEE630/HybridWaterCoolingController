using System;
using System.Collections.Generic;
using System.Linq;

namespace SidecarLhm.Protocol;

/// <summary>One NDJSON message. Implementations are the five tags in <see cref="MsgTagWords"/>.</summary>
public interface IFrame
{
    string Tag { get; }

    /// True for the frames that recur on a cadence, which are the frames ruling 2 keeps free of prose.
    bool IsPeriodic => MsgTagWords.IsPeriodic(Tag);
}

/// <summary>
/// One driver value as the peer self-reports it. `state` is <c>no_producer</c> when the library build
/// in play does not export the fact at all; that is a third condition and is deliberately not folded
/// into `value: false`.
/// </summary>
public sealed record SelfReport(string State, bool? Value, string Basis, string ReportedBy)
{
    public static SelfReport NoProducer(string basis, string reportedBy) =>
        new(SelfReportStateWords.NoProducer, null, basis, reportedBy);

    public static SelfReport Asserted(bool value, string basis, string reportedBy) =>
        new(SelfReportStateWords.SelfReported, value, basis, reportedBy);
}

/// <summary>
/// The third member of the driver plane, and the only one whose value is a string instead of a
/// boolean: the version the library reports for the **installed** driver. It carries the same three
/// provenance keys the boolean self-reports carry, because the question "who said this number and on
/// what basis" does not change shape when the number stops being a flag.
///
/// <c>no_producer</c> keeps its old meaning and its old refusal of a value: it says the library build
/// in play does not export the fact, never that the driver has no version.
/// </summary>
public sealed record DriverVersionReport(string State, string? Value, string Basis, string ReportedBy)
{
    public static DriverVersionReport NoProducer(string basis, string reportedBy) =>
        new(SelfReportStateWords.NoProducer, null, basis, reportedBy);

    /// The only text-shaped assertion. An empty or whitespace reading is **not** a version, so it goes
    /// through the same door as a missing fact instead of putting `"value":""` on the wire.
    public static DriverVersionReport AssertedText(string? value, string basis, string reportedBy)
    {
        if (string.IsNullOrWhiteSpace(value))
            return NoProducer(basis, reportedBy);

        return new DriverVersionReport(SelfReportStateWords.SelfReported, value!.Trim(), basis, reportedBy);
    }
}

/// <summary>
/// Fact A on the wire: the outcome of **one real attempt by this process** to open the ring0 device
/// object. The win32 code travels verbatim and is never translated into prose; when the attempt was
/// never made, `outcome` is <c>ring0_probe_not_run</c> and there is **no code key at all** — an
/// absent code is not code 0 and not a failure.
/// </summary>
public sealed record Ring0Probe(string Outcome, int? Code, string Basis, string ReportedBy)
{
    public static Ring0Probe NotRun(string basis, string reportedBy) =>
        new(Ring0ProbeWords.ProbeNotRun, null, basis, reportedBy);

    public static Ring0Probe Of(string outcome, int? code, string basis, string reportedBy)
    {
        if (!Ring0ProbeWords.IsPinned(outcome))
            throw new ArgumentException("probe outcome is not a pinned word: " + outcome, nameof(outcome));
        if (outcome == Ring0ProbeWords.ProbeNotRun && code.HasValue)
            throw new ArgumentException("a probe that never ran carries no win32 code", nameof(code));
        if (outcome != Ring0ProbeWords.ProbeNotRun && !code.HasValue)
            throw new ArgumentException("a probe that ran carries the code it measured", nameof(code));

        return new Ring0Probe(outcome, code, basis, reportedBy);
    }
}

/// <summary>
/// Fact B on the wire: the two independent existence reads (service key, driver store path). Both
/// slots are separate words because "the service key is not there" and "this process could not read
/// the registry" are two different sentences; only the first of those is an existence fact.
/// </summary>
public sealed record DriverPresence(string Service, string Store, string Basis, string ReportedBy)
{
    public static DriverPresence Of(string service, string store, string basis, string reportedBy)
    {
        if (!PresenceFactWords.IsPinned(service))
            throw new ArgumentException("service fact is not a pinned word: " + service, nameof(service));
        if (!PresenceFactWords.IsPinned(store))
            throw new ArgumentException("store fact is not a pinned word: " + store, nameof(store));

        return new DriverPresence(service, store, basis, reportedBy);
    }
}

/// <summary>
/// First frame of a connection. A `hello` proves only that *something on the other end writes this
/// protocol* — never that it is our sidecar: the payload cannot carry a process id (the token `pid`
/// is on the banned table), so identity is a kernel-side question
/// (<c>GetNamedPipeServerProcessId</c>, V-1 §3-C-1) and this frame says so in its own words.
///
/// The three library self-reports <c>driver_installed</c> / <c>driver_loaded</c> / <c>driver_version</c>
/// are the **library's** report and stay <c>no_producer</c> on a build that does not export the fact.
/// Measured on the build this project now references (<c>LibreHardwareMonitorLib 0.9.6</c>):
/// <c>IsInstalled</c> and <c>Version</c> are static and readable, <c>IsLoaded</c> is an instance member
/// with no public constructor, so it is the one cell of the three with no read-only producer here.
///
/// The two probe objects are the facts this process takes for itself — a device open and two existence
/// reads — and they are a **different plane** from the three self-reports, not a substitute for them.
/// All four optional objects are appended **after** <c>transport_connected</c> so the key order P3-S-1
/// registered stays intact. When a probe has no fact, its key is absent rather than false.
/// </summary>
public sealed record HelloFrame(
    long ProtoGen,
    string LibVersion,
    string LibVersionBasis,
    SelfReport DriverInstalled,
    SelfReport DriverLoaded,
    string Identity,
    Ring0Probe? Probe = null,
    DriverPresence? Presence = null,
    DriverVersionReport? DriverVersion = null) : IFrame
{
    public string Tag => MsgTagWords.Hello;
}

/// <summary>
/// One channel node of one update. `Validity` is the whole four-state story:
/// <c>measured</c> always carries <c>Value</c> and <c>FromUpdateSeq</c> (that pair is the "came out of
/// a successful update" bit); <c>node_no_value</c> and <c>unknown_state</c> carry **neither**, so a
/// reader cannot reach a number at all and therefore cannot read an absence as a zero.
/// </summary>
public sealed record ChannelReading(
    string Id,
    string Validity,
    double? Value,
    string? Unit,
    long? FromUpdateSeq)
{
    // For the connection's one-shot catalogue only. WriteChannel keeps periodic frames numeric.
    internal string? DisplayName { get; init; }
    internal string? PhysicalDeviceId { get; init; }

    public static ChannelReading Measured(string id, double value, string unit, long fromUpdateSeq) =>
        new(id, ValidityWords.Measured, value, unit, fromUpdateSeq);

    public static ChannelReading NodeNoValue(string id) =>
        new(id, ValidityWords.NodeNoValue, null, null, null);

    public static ChannelReading UnknownState(string id) =>
        new(id, ValidityWords.UnknownState, null, null, null);

    /// The only way a reader may obtain a number: it fails for every non-<c>measured</c> state and
    /// never yields a default 0.
    public bool TryGetValue(out double value)
    {
        if (Validity == ValidityWords.Measured && Value.HasValue)
        {
            value = Value.Value;
            return true;
        }

        value = double.NaN;
        return false;
    }
}

/// <summary>
/// One reply per <c>Update()</c>. `TickMs` is the measured interval since the previous reply and
/// `PlannedTickMs` the interval this process was asked to keep — both self-reported, because the peer
/// has no other way to learn the sidecar's cadence, and neither is a wall-clock reading (the token
/// `timestamp` is on the banned table and the two ends share no clock). The **first** reply omits
/// `tick_ms` entirely: there is no previous round to measure, and writing `0` there would give one
/// number two meanings.
/// </summary>
public sealed record SampleFrame(
    long Seq,
    long UpdateSeq,
    long? TickMs,
    long PlannedTickMs,
    string Status,
    string? Detail,
    IReadOnlyList<ChannelReading> Channels,
    IReadOnlyList<string> AbsentChannels) : IFrame
{
    public string Tag => MsgTagWords.Sample;

    /// A node the enumeration did not yield at all. Stands apart from <c>node_no_value</c>, which is a
    /// node that exists and gave nothing: here the whole node is absent from the line.
    public bool IsNodeAbsent(string id) => AbsentChannels.Contains(id);
}

/// <summary>Polite close. Not an error, so it borrows no word from the detail table.</summary>
public sealed record ByeFrame(long Seq, string Reason) : IFrame
{
    public string Tag => MsgTagWords.Bye;
}

/// <summary>
/// Failure, expressed as code + pinned words and **nothing else**: no message string is written into
/// this frame. The verbatim text belongs to <see cref="DiagFrame"/>, which is one-shot.
/// </summary>
public sealed record ErrorFrame(
    long Seq,
    string Status,
    string Detail,
    int Code,
    string CodeSpace,
    string? DiagId) : IFrame
{
    public string Tag => MsgTagWords.Error;

    /// A protocol-level failure of this codec itself, with its own integer space.
    public static ErrorFrame Protocol(long seq, string status, string detail, int code, string? diagId) =>
        new(seq, status, detail, code, CodeSpaceWords.Protocol, diagId);
}

/// <summary>
/// The one-shot diagnostic slot ruling 2 left standing: verbatim text may ride this line and only
/// this line, at most once per `DiagId`.
/// </summary>
public sealed record DiagFrame(string DiagId, int Code, string CodeSpace, string Text) : IFrame
{
    public string Tag => MsgTagWords.Diag;
}

/// <summary>
/// Hands out `diag` frames and guarantees each `diag_id` is emitted at most once, so free text cannot
/// turn into a periodic channel by accident.
/// </summary>
public sealed class DiagnosticSlot
{
    private readonly HashSet<string> _emitted = new(StringComparer.Ordinal);

    /// Null when this id has already been given out — the caller then sends nothing.
    public DiagFrame? Take(string diagId, int code, string codeSpace, string text)
    {
        if (!_emitted.Add(diagId))
            return null;

        return new DiagFrame(diagId, code, codeSpace, text);
    }

    public int EmittedCount => _emitted.Count;
}

/// <summary>A line this side could not build. Carries the pinned words, never prose.</summary>
public sealed class FrameRejectedException : Exception
{
    public FrameRejectedException(IReadOnlyList<string> hits)
        : base("banned token in periodic line: " + string.Join(",", hits)) => Hits = hits;

    public IReadOnlyList<string> Hits { get; }
}
