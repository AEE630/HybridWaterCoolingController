using System;
using System.Collections.Generic;
using System.IO;
using System.Text;
using System.Text.Json;

namespace SidecarLhm.Protocol;

/// <summary>What <see cref="FrameCodec.Decode"/> produced: a frame, or a code plus pinned words.</summary>
public readonly struct DecodeResult
{
    private DecodeResult(IFrame? frame, ProtocolFailure? failure)
    {
        Frame = frame;
        Failure = failure;
    }

    public IFrame? Frame { get; }
    public ProtocolFailure? Failure { get; }
    public bool Ok => Frame is not null;

    public static DecodeResult Success(IFrame frame) => new(frame, null);
    public static DecodeResult Rejected(ProtocolFailure failure) => new(null, failure);
}

/// <summary>A rejected line, named by code and word only — this is what makes the wire debuggable.</summary>
public sealed record ProtocolFailure(int Code, string Class, string Field);

/// <summary>
/// NDJSON line protocol: one message per line, LF-terminated, UTF-8, no BOM, no embedded raw LF.
/// Key order is fixed by the writer below so two builds that mean the same thing emit the same bytes.
/// </summary>
public static class FrameCodec
{
    public const long ProtoGeneration = 1;
    public const int MaxLineBytes = 16 * 1024;

    /// Encodes one frame to a single line **without** the terminator.
    /// Every periodic line is scanned against <see cref="BannedSubstrings"/> before it is returned.
    public static string Encode(IFrame frame)
    {
        var ms = new MemoryStream();
        using (var writer = new Utf8JsonWriter(ms, new JsonWriterOptions { Indented = false, SkipValidation = false }))
        {
            switch (frame)
            {
                case HelloFrame hello: WriteHello(writer, hello); break;
                case SampleFrame sample: WriteSample(writer, sample); break;
                case ByeFrame bye: WriteBye(writer, bye); break;
                case ErrorFrame error: WriteError(writer, error); break;
                case DiagFrame diag: WriteDiag(writer, diag); break;
                default: throw new ArgumentException("frame tag is not one of the five known messages", nameof(frame));
            }

            writer.Flush();
        }

        var line = Encoding.UTF8.GetString(ms.ToArray());

        // The one-shot slot is the only line ruling 2 lets prose onto; the periodic set stays clean.
        if (frame.IsPeriodic)
        {
            var hits = BannedSubstrings.Scan(line);
            if (hits.Count > 0)
                throw new FrameRejectedException(hits);
        }

        return line;
    }

    /// Encodes and appends the NDJSON terminator, and refuses a line that would break framing.
    public static string EncodeLine(IFrame frame)
    {
        var line = Encode(frame);
        if (line.IndexOf('\n') >= 0 || line.IndexOf('\r') >= 0)
            throw new FrameRejectedException(new[] { "newline-in-line-payload" });

        if (Encoding.UTF8.GetByteCount(line) > MaxLineBytes)
            throw new FrameRejectedException(new[] { "line-over-max-bytes" });

        return line + "\n";
    }

    public static DecodeResult Decode(string line)
    {
        JsonDocument doc;
        try
        {
            doc = JsonDocument.Parse(line, new JsonDocumentOptions
            { AllowTrailingCommas = false, CommentHandling = JsonCommentHandling.Disallow });
        }
        catch (JsonException)
        {
            return DecodeResult.Rejected(new ProtocolFailure(
                ProtocolCodes.BadValue, ProtocolErrorClassWords.BadValue, "line"));
        }

        using (doc)
        {
            if (doc.RootElement.ValueKind != JsonValueKind.Object)
                return DecodeResult.Rejected(new ProtocolFailure(
                    ProtocolCodes.BadValue, ProtocolErrorClassWords.BadValue, "root"));

            var seen = new HashSet<string>(StringComparer.Ordinal);
            foreach (var prop in doc.RootElement.EnumerateObject())
                if (!seen.Add(prop.Name))
                    return DecodeResult.Rejected(new ProtocolFailure(
                        ProtocolCodes.DuplicateKey, ProtocolErrorClassWords.DuplicateKey, prop.Name));

            if (!doc.RootElement.TryGetProperty("msg", out var msgEl) || msgEl.ValueKind != JsonValueKind.String)
                return DecodeResult.Rejected(new ProtocolFailure(
                    ProtocolCodes.MissingField, ProtocolErrorClassWords.MissingField, "msg"));

            var tag = msgEl.GetString();
            if (!MsgTagWords.IsPinned(tag))
                return DecodeResult.Rejected(new ProtocolFailure(
                    ProtocolCodes.UnknownMsg, ProtocolErrorClassWords.UnknownMsg, "msg"));

            var reader = new LineReader(doc.RootElement);
            IFrame? frame = tag switch
            {
                MsgTagWords.Hello => reader.ReadHello(),
                MsgTagWords.Sample => reader.ReadSample(),
                MsgTagWords.Bye => reader.ReadBye(),
                MsgTagWords.Error => reader.ReadError(),
                MsgTagWords.Diag => reader.ReadDiag(),
                _ => null,
            };

            if (reader.Failure is not null)
                return DecodeResult.Rejected(reader.Failure);
            if (frame is null)
                return DecodeResult.Rejected(new ProtocolFailure(
                    ProtocolCodes.MissingField, ProtocolErrorClassWords.MissingField, "msg"));

            // A line that decoded is still checked: an inbound periodic line must pass the same gate.
            if (frame.IsPeriodic)
            {
                var hits = BannedSubstrings.Scan(line);
                if (hits.Count > 0)
                    return DecodeResult.Rejected(new ProtocolFailure(
                        ProtocolCodes.BadWord, ProtocolErrorClassWords.BadWord, hits[0]));
            }

            return DecodeResult.Success(frame);
        }
    }

    private static void WriteHello(Utf8JsonWriter w, HelloFrame f)
    {
        w.WriteStartObject();
        w.WriteString("msg", MsgTagWords.Hello);
        w.WriteNumber("proto_gen", f.ProtoGen);
        w.WriteString("lib_version", f.LibVersion);
        w.WriteString("lib_version_basis", f.LibVersionBasis);
        // The identity claim is a pinned word like every other word on this protocol. P3-S-4a added the
        // check on both sides for registered §8 item 8: this project has no producer for a confirmed
        // identity, so it must not be able to write one, and must not accept one from a peer.
        if (!IdentityWords.IsPinned(f.Identity))
            throw new ArgumentException("identity claim is not a pinned word: " + f.Identity, nameof(f));

        WriteSelfReport(w, "driver_installed", f.DriverInstalled);
        WriteSelfReport(w, "driver_loaded", f.DriverLoaded);
        w.WriteString("identity", f.Identity);
        w.WriteBoolean("transport_connected", true);

        // Appended after the keys P3-S-1 registered, and only when the probe has a fact to state:
        // an untried probe writes no object at all, which is a different sentence from a false one.
        if (f.Probe is not null)
            WriteRing0Probe(w, f.Probe);
        if (f.Presence is not null)
            WriteDriverPresence(w, f.Presence);

        // Third on the library plane, and last on the line: the key order P3-S-1 registered (and the
        // two objects P3-S-2 appended) are unchanged, so an older peer reads exactly what it read
        // before and only a peer that asks for `driver_version` learns anything new.
        if (f.DriverVersion is not null)
            WriteDriverVersion(w, f.DriverVersion);
        w.WriteEndObject();
    }

    /// The installed driver's version **as the library reports it**. Same three provenance keys as the
    /// two boolean self-reports, same rule set: a cell with no producer writes no value, and a cell
    /// that claims to have been read writes the text it read. An empty reading is a missing fact, so
    /// <see cref="DriverVersionReport.AssertedText"/> will not build one and this writer refuses to
    /// invent one either.
    private static void WriteDriverVersion(Utf8JsonWriter w, DriverVersionReport r)
    {
        if (!SelfReportStateWords.IsPinned(r.State))
            throw new ArgumentException("driver version state is not a pinned word: " + r.State, nameof(r));
        if (r.State == SelfReportStateWords.NoProducer && r.Value is not null)
            throw new ArgumentException("no_producer must not carry a version", nameof(r));
        if (r.State == SelfReportStateWords.SelfReported && string.IsNullOrWhiteSpace(r.Value))
            throw new ArgumentException("self_reported must carry the version it was given", nameof(r));

        w.WriteStartObject("driver_version");
        w.WriteString("state", r.State);
        if (r.Value is not null)
            w.WriteString("value", r.Value);
        w.WriteString("basis", r.Basis);
        w.WriteString("reported_by", r.ReportedBy);
        w.WriteBoolean("self_report", true);
        w.WriteEndObject();
    }

    private static void WriteRing0Probe(Utf8JsonWriter w, Ring0Probe p)
    {
        if (!Ring0ProbeWords.IsPinned(p.Outcome))
            throw new ArgumentException("probe outcome is not a pinned word: " + p.Outcome, nameof(p));
        if (p.Outcome == Ring0ProbeWords.ProbeNotRun && p.Code.HasValue)
            throw new ArgumentException("a probe that never ran carries no win32 code", nameof(p));
        if (p.Outcome != Ring0ProbeWords.ProbeNotRun && !p.Code.HasValue)
            throw new ArgumentException("a probe that ran carries the code it measured", nameof(p));

        w.WriteStartObject("ring0_probe");
        w.WriteString("outcome", p.Outcome);
        if (p.Code.HasValue)
        {
            w.WriteNumber("code", p.Code.Value);
            w.WriteString("code_space", CodeSpaceWords.Win32);
        }

        w.WriteString("basis", p.Basis);
        w.WriteString("reported_by", p.ReportedBy);
        w.WriteBoolean("self_report", true);
        w.WriteEndObject();
    }

    private static void WriteDriverPresence(Utf8JsonWriter w, DriverPresence d)
    {
        if (!PresenceFactWords.IsPinned(d.Service))
            throw new ArgumentException("service fact is not a pinned word: " + d.Service, nameof(d));
        if (!PresenceFactWords.IsPinned(d.Store))
            throw new ArgumentException("store fact is not a pinned word: " + d.Store, nameof(d));

        w.WriteStartObject("driver_presence");
        w.WriteString("service", d.Service);
        w.WriteString("store", d.Store);
        w.WriteString("basis", d.Basis);
        w.WriteString("reported_by", d.ReportedBy);
        w.WriteBoolean("self_report", true);
        w.WriteEndObject();
    }

    private static void WriteSelfReport(Utf8JsonWriter w, string name, SelfReport r)
    {
        if (!SelfReportStateWords.IsPinned(r.State))
            throw new ArgumentException("self-report state is not a pinned word: " + r.State, name);
        if (r.State == SelfReportStateWords.NoProducer && r.Value.HasValue)
            throw new ArgumentException("no_producer must not carry a value", name);
        if (r.State == SelfReportStateWords.SelfReported && !r.Value.HasValue)
            throw new ArgumentException("self_reported must carry the reported boolean", name);

        w.WriteStartObject(name);
        w.WriteString("state", r.State);
        if (r.Value.HasValue)
            w.WriteBoolean("value", r.Value.Value);
        w.WriteString("basis", r.Basis);
        w.WriteString("reported_by", r.ReportedBy);
        w.WriteBoolean("self_report", true);
        w.WriteEndObject();
    }

    private static void WriteSample(Utf8JsonWriter w, SampleFrame f)
    {
        if (!StatusWords.IsPinned(f.Status))
            throw new ArgumentException("sample status is not a pinned word: " + f.Status, nameof(f));
        if (f.Detail is not null && !DetailWords.IsPinned(f.Detail))
            throw new ArgumentException("sample detail is not a pinned word: " + f.Detail, nameof(f));

        // A reply that says "not live" must not look like a measurement round that came back empty,
        // and a reply that says "live" must have looked at something. Both are refusals, not defaults.
        if (f.Status != StatusWords.Live && (f.Channels.Count > 0 || f.AbsentChannels.Count > 0))
            throw new ArgumentException("a non-live sample may not carry readings", nameof(f));
        if (f.Status == StatusWords.Live && f.Channels.Count == 0 && f.AbsentChannels.Count == 0)
            throw new ArgumentException("a live sample with nothing looked at is a claim with no node behind it", nameof(f));

        w.WriteStartObject();
        w.WriteString("msg", MsgTagWords.Sample);
        w.WriteNumber("seq", f.Seq);
        w.WriteNumber("update_seq", f.UpdateSeq);
        if (f.TickMs.HasValue)
            w.WriteNumber("tick_ms", f.TickMs.Value);
        w.WriteNumber("planned_tick_ms", f.PlannedTickMs);
        w.WriteString("status", f.Status);
        if (f.Detail is not null)
            w.WriteString("detail", f.Detail);
        w.WriteStartArray("channels");
        foreach (var c in f.Channels)
            WriteChannel(w, c, f.UpdateSeq);
        w.WriteEndArray();
        w.WriteStartArray("absent_channels");
        foreach (var id in f.AbsentChannels)
            w.WriteStringValue(id);
        w.WriteEndArray();
        w.WriteEndObject();
    }

    private static void WriteChannel(Utf8JsonWriter w, ChannelReading c, long frameUpdateSeq)
    {
        if (!ValidityWords.IsPinned(c.Validity))
            throw new ArgumentException("channel validity is not a pinned word: " + c.Validity, nameof(c));

        w.WriteStartObject();
        w.WriteString("id", c.Id);
        w.WriteString("validity", c.Validity);
        if (c.Validity == ValidityWords.Measured)
        {
            if (!c.Value.HasValue || c.Unit is null || !UnitWords.IsPinned(c.Unit))
                throw new ArgumentException("measured needs a value and a pinned unit", nameof(c));
            if (!c.FromUpdateSeq.HasValue || c.FromUpdateSeq.Value != frameUpdateSeq)
                throw new ArgumentException("measured needs from_update_seq equal to the frame's update_seq", nameof(c));

            w.WriteNumber("value", c.Value.Value);
            w.WriteString("unit", c.Unit);
            w.WriteNumber("from_update_seq", c.FromUpdateSeq.Value);
        }
        else
        {
            // The two non-reading states write no `value` key at all: absence of the key is the claim,
            // and a JSON null in this slot would be a second meaning for one token.
            if (c.Value.HasValue || c.Unit is not null || c.FromUpdateSeq.HasValue)
                throw new ArgumentException(c.Validity + " must carry no value, unit or sequence", nameof(c));
        }

        w.WriteEndObject();
    }

    private static void WriteBye(Utf8JsonWriter w, ByeFrame f)
    {
        if (!ByeReasonWords.IsPinned(f.Reason))
            throw new ArgumentException("bye reason is not a pinned word: " + f.Reason, nameof(f));

        w.WriteStartObject();
        w.WriteString("msg", MsgTagWords.Bye);
        w.WriteNumber("seq", f.Seq);
        w.WriteString("reason", f.Reason);
        w.WriteEndObject();
    }

    private static void WriteError(Utf8JsonWriter w, ErrorFrame f)
    {
        if (!StatusWords.IsPinned(f.Status))
            throw new ArgumentException("error status is not a pinned word: " + f.Status, nameof(f));
        if (!DetailWords.IsPinned(f.Detail))
            throw new ArgumentException("error detail is not a pinned word: " + f.Detail, nameof(f));
        if (!CodeSpaceWords.IsPinned(f.CodeSpace))
            throw new ArgumentException("error code space is not a pinned word: " + f.CodeSpace, nameof(f));

        w.WriteStartObject();
        w.WriteString("msg", MsgTagWords.Error);
        w.WriteNumber("seq", f.Seq);
        w.WriteString("status", f.Status);
        w.WriteString("detail", f.Detail);
        w.WriteNumber("code", f.Code);
        w.WriteString("code_space", f.CodeSpace);
        if (f.DiagId is not null)
            w.WriteString("diag_id", f.DiagId);
        w.WriteEndObject();
    }

    private static void WriteDiag(Utf8JsonWriter w, DiagFrame f)
    {
        if (!CodeSpaceWords.IsPinned(f.CodeSpace))
            throw new ArgumentException("diag code space is not a pinned word: " + f.CodeSpace, nameof(f));

        w.WriteStartObject();
        w.WriteString("msg", MsgTagWords.Diag);
        w.WriteString("diag_id", f.DiagId);
        w.WriteNumber("code", f.Code);
        w.WriteString("code_space", f.CodeSpace);
        w.WriteString("text", f.Text);
        w.WriteBoolean("emitted_once", true);
        w.WriteEndObject();
    }
}

/// <summary>
/// Strict reader over one decoded object. Every failure is a (code, class, field) triple; nothing
/// about the offending bytes is turned into prose, because the caller may only ever learn which check
/// fired.
/// </summary>
internal sealed class LineReader
{
    private readonly JsonElement _root;

    internal LineReader(JsonElement root) => _root = root;

    public ProtocolFailure? Failure { get; private set; }

    public HelloFrame? ReadHello()
    {
        if (Failure is not null) return null;
        var proto = RequireInt("proto_gen");
        var libVersion = RequireString("lib_version");
        var libBasis = RequireString("lib_version_basis");
        if (Failure is not null) return null;
        if (libBasis is not null && !VersionBasisWords.IsPinned(libBasis)) { Fail(ProtocolErrorClassWords.BadWord, "lib_version_basis"); return null; }
        var installed = RequireSelfReport("driver_installed");
        var loaded = RequireSelfReport("driver_loaded");
        var identity = RequireString("identity");
        var connected = RequireBool("transport_connected");
        var probe = ReadRing0Probe();
        var presence = ReadDriverPresence();
        var driverVersion = ReadDriverVersion();
        if (Failure is not null) return null;
        if (!IdentityWords.IsPinned(identity)) { Fail(ProtocolErrorClassWords.BadWord, "identity"); return null; }

        return new HelloFrame(
            proto!.Value, libVersion!, libBasis!,
            installed!, loaded!, identity!, probe, presence, driverVersion);
    }

    /// Optional key on the library plane: an absent key means the peer did not speak this cell at all,
    /// which is a different sentence from a present cell that says <c>no_producer</c>.
    private DriverVersionReport? ReadDriverVersion()
    {
        if (Failure is not null) return null;
        if (!_root.TryGetProperty("driver_version", out var el)) return null;
        if (el.ValueKind != JsonValueKind.Object) { Fail(ProtocolErrorClassWords.BadValue, "driver_version"); return null; }

        var inner = new LineReader(el);
        var state = inner.RequireString("state");
        var basis = inner.RequireString("basis");
        var reportedBy = inner.RequireString("reported_by");
        var selfFlag = inner.RequireBool("self_report");
        string? value = null;
        if (el.TryGetProperty("value", out var valueEl))
        {
            if (valueEl.ValueKind != JsonValueKind.String)
            { Fail(ProtocolErrorClassWords.BadValue, "driver_version.value"); return null; }
            value = valueEl.GetString();
        }

        if (inner.Failure is not null) { Failure = inner.Failure; return null; }
        if (!SelfReportStateWords.IsPinned(state)) { Fail(ProtocolErrorClassWords.BadWord, "driver_version.state"); return null; }
        if (selfFlag != true) { Fail(ProtocolErrorClassWords.BadValue, "driver_version.self_report"); return null; }
        if (state == SelfReportStateWords.SelfReported && string.IsNullOrWhiteSpace(value))
        { Fail(ProtocolErrorClassWords.MissingField, "driver_version.value"); return null; }
        if (state == SelfReportStateWords.NoProducer && value is not null)
        { Fail(ProtocolErrorClassWords.BadValue, "driver_version.value"); return null; }

        return new DriverVersionReport(state!, value, basis!, reportedBy!);
    }

    /// Optional key: absent means "this process has no probe fact", which is not the same as a probe
    /// that ran and failed, and not the same as `false`.
    private Ring0Probe? ReadRing0Probe()
    {
        if (Failure is not null) return null;
        if (!_root.TryGetProperty("ring0_probe", out var el)) return null;
        if (el.ValueKind != JsonValueKind.Object) { Fail(ProtocolErrorClassWords.BadValue, "ring0_probe"); return null; }

        var inner = new LineReader(el);
        var outcome = inner.RequireString("outcome");
        int? code = null;
        if (el.TryGetProperty("code", out var codeEl))
        {
            if (codeEl.ValueKind != JsonValueKind.Number || !codeEl.TryGetInt64(out var c))
            { Fail(ProtocolErrorClassWords.BadValue, "ring0_probe.code"); return null; }
            code = (int)c;
        }

        string? space = null;
        if (el.TryGetProperty("code_space", out var spaceEl))
        {
            if (spaceEl.ValueKind != JsonValueKind.String)
            { Fail(ProtocolErrorClassWords.BadValue, "ring0_probe.code_space"); return null; }
            space = spaceEl.GetString();
        }

        if (code.HasValue && space != CodeSpaceWords.Win32)
        { Fail(ProtocolErrorClassWords.BadWord, "ring0_probe.code_space"); return null; }
        if (!code.HasValue && space is not null)
        { Fail(ProtocolErrorClassWords.BadValue, "ring0_probe.code_space"); return null; }

        var basis = inner.RequireString("basis");
        var reportedBy = inner.RequireString("reported_by");
        var selfFlag = inner.RequireBool("self_report");
        if (inner.Failure is not null) { Failure = inner.Failure; return null; }
        if (!Ring0ProbeWords.IsPinned(outcome)) { Fail(ProtocolErrorClassWords.BadWord, "ring0_probe.outcome"); return null; }
        if (selfFlag != true) { Fail(ProtocolErrorClassWords.BadValue, "ring0_probe.self_report"); return null; }
        if (outcome == Ring0ProbeWords.ProbeNotRun && code.HasValue)
        { Fail(ProtocolErrorClassWords.BadValue, "ring0_probe.code"); return null; }
        if (outcome != Ring0ProbeWords.ProbeNotRun && !code.HasValue)
        { Fail(ProtocolErrorClassWords.MissingField, "ring0_probe.code"); return null; }

        return new Ring0Probe(outcome!, code, basis!, reportedBy!);
    }

    private DriverPresence? ReadDriverPresence()
    {
        if (Failure is not null) return null;
        if (!_root.TryGetProperty("driver_presence", out var el)) return null;
        if (el.ValueKind != JsonValueKind.Object) { Fail(ProtocolErrorClassWords.BadValue, "driver_presence"); return null; }

        var inner = new LineReader(el);
        var service = inner.RequireString("service");
        var store = inner.RequireString("store");
        var basis = inner.RequireString("basis");
        var reportedBy = inner.RequireString("reported_by");
        var selfFlag = inner.RequireBool("self_report");
        if (inner.Failure is not null) { Failure = inner.Failure; return null; }
        if (!PresenceFactWords.IsPinned(service)) { Fail(ProtocolErrorClassWords.BadWord, "driver_presence.service"); return null; }
        if (!PresenceFactWords.IsPinned(store)) { Fail(ProtocolErrorClassWords.BadWord, "driver_presence.store"); return null; }
        if (selfFlag != true) { Fail(ProtocolErrorClassWords.BadValue, "driver_presence.self_report"); return null; }

        return new DriverPresence(service!, store!, basis!, reportedBy!);
    }

    public SampleFrame? ReadSample()
    {
        if (Failure is not null) return null;
        var seq = RequireInt("seq");
        var updateSeq = RequireInt("update_seq");
        var planned = RequireInt("planned_tick_ms");
        var status = RequireString("status");
        if (Failure is not null) return null;

        // Absent `tick_ms` is the first reply of a session; a `0` there would be a measured interval
        // of zero, and those two are not the same statement.
        long? tickMs = null;
        if (_root.TryGetProperty("tick_ms", out var tickEl))
        {
            if (tickEl.ValueKind != JsonValueKind.Number || !tickEl.TryGetInt64(out var t))
            { Fail(ProtocolErrorClassWords.BadValue, "tick_ms"); return null; }
            tickMs = t;
        }
        if (status is not null && !StatusWords.IsPinned(status)) { Fail(ProtocolErrorClassWords.BadWord, "status"); return null; }

        string? detail = null;
        if (_root.TryGetProperty("detail", out var detailEl))
        {
            if (detailEl.ValueKind != JsonValueKind.String) { Fail(ProtocolErrorClassWords.BadValue, "detail"); return null; }
            detail = detailEl.GetString();
            if (!DetailWords.IsPinned(detail)) { Fail(ProtocolErrorClassWords.BadWord, "detail"); return null; }
        }

        var channels = new List<ChannelReading>();
        if (_root.TryGetProperty("channels", out var channelsEl))
        {
            if (channelsEl.ValueKind != JsonValueKind.Array) { Fail(ProtocolErrorClassWords.BadValue, "channels"); return null; }
            foreach (var node in channelsEl.EnumerateArray())
            {
                var c = ReadChannel(node, updateSeq!.Value);
                if (c is null) return null;
                channels.Add(c);
            }
        }
        else { Fail(ProtocolErrorClassWords.MissingField, "channels"); return null; }

        var absent = new List<string>();
        if (_root.TryGetProperty("absent_channels", out var absentEl))
        {
            if (absentEl.ValueKind != JsonValueKind.Array) { Fail(ProtocolErrorClassWords.BadValue, "absent_channels"); return null; }
            foreach (var node in absentEl.EnumerateArray())
            {
                if (node.ValueKind != JsonValueKind.String) { Fail(ProtocolErrorClassWords.BadValue, "absent_channels"); return null; }
                absent.Add(node.GetString()!);
            }
        }
        else { Fail(ProtocolErrorClassWords.MissingField, "absent_channels"); return null; }

        // The same refusals the writer enforces, so an inbound line cannot assert more than an
        // outbound one is allowed to.
        if (status != StatusWords.Live && (channels.Count > 0 || absent.Count > 0))
        { Fail(ProtocolErrorClassWords.BadValue, "channels"); return null; }
        if (status == StatusWords.Live && channels.Count == 0 && absent.Count == 0)
        { Fail(ProtocolErrorClassWords.BadValue, "channels"); return null; }

        return new SampleFrame(seq!.Value, updateSeq!.Value, tickMs, planned!.Value, status!, detail, channels, absent);
    }

    private ChannelReading? ReadChannel(JsonElement node, long frameUpdateSeq)
    {
        if (node.ValueKind != JsonValueKind.Object) { Fail(ProtocolErrorClassWords.BadValue, "channels"); return null; }

        var seen = new HashSet<string>(StringComparer.Ordinal);
        foreach (var prop in node.EnumerateObject())
            if (!seen.Add(prop.Name)) { Fail(ProtocolCodes.DuplicateKey.ToString(), prop.Name); return null; }

        var idEl = Element("id", node);
        var validityEl = Element("validity", node);
        if (Failure is not null) return null;
        if (idEl is null || idEl.Value.ValueKind != JsonValueKind.String) { Fail(ProtocolErrorClassWords.MissingField, "id"); return null; }
        if (validityEl is null || validityEl.Value.ValueKind != JsonValueKind.String) { Fail(ProtocolErrorClassWords.MissingField, "validity"); return null; }

        var id = idEl.Value.GetString()!;
        var validity = validityEl.Value.GetString()!;
        if (!ValidityWords.IsPinned(validity)) { Fail(ProtocolErrorClassWords.BadWord, "validity"); return null; }

        var hasValueKey = node.TryGetProperty("value", out var valueEl);
        if (hasValueKey && valueEl.ValueKind == JsonValueKind.Null)
        {
            Fail(ProtocolErrorClassWords.NullInReadingSlot, "value");
            return null;
        }

        if (validity == ValidityWords.Measured)
        {
            if (!hasValueKey || valueEl.ValueKind != JsonValueKind.Number) { Fail(ProtocolErrorClassWords.BadValue, "value"); return null; }
            var unitEl = Element("unit", node);
            var fromEl = Element("from_update_seq", node);
            if (Failure is not null) return null;
            if (unitEl is null || unitEl.Value.ValueKind != JsonValueKind.String || !UnitWords.IsPinned(unitEl.Value.GetString()))
            { Fail(ProtocolErrorClassWords.BadWord, "unit"); return null; }
            if (fromEl is null || fromEl.Value.ValueKind != JsonValueKind.Number || !fromEl.Value.TryGetInt64(out var from))
            { Fail(ProtocolErrorClassWords.BadValue, "from_update_seq"); return null; }
            if (from != frameUpdateSeq) { Fail(ProtocolErrorClassWords.BadValue, "from_update_seq"); return null; }
            return ChannelReading.Measured(id, valueEl.GetDouble(), unitEl!.Value.GetString()!, from);
        }

        if (hasValueKey) { Fail(ProtocolErrorClassWords.BadValue, "value"); return null; }
        if (node.TryGetProperty("unit", out _) || node.TryGetProperty("from_update_seq", out _))
        { Fail(ProtocolErrorClassWords.BadValue, validity); return null; }

        return new ChannelReading(id, validity, null, null, null);
    }

    public ByeFrame? ReadBye()
    {
        if (Failure is not null) return null;
        var seq = RequireInt("seq");
        var reason = RequireString("reason");
        if (Failure is not null) return null;
        if (!ByeReasonWords.IsPinned(reason)) { Fail(ProtocolErrorClassWords.BadWord, "reason"); return null; }
        return new ByeFrame(seq!.Value, reason!);
    }

    public ErrorFrame? ReadError()
    {
        if (Failure is not null) return null;
        var seq = RequireInt("seq");
        var status = RequireString("status");
        var detail = RequireString("detail");
        var code = RequireInt("code");
        var space = RequireString("code_space");
        if (Failure is not null) return null;
        if (!StatusWords.IsPinned(status)) { Fail(ProtocolErrorClassWords.BadWord, "status"); return null; }
        if (!DetailWords.IsPinned(detail)) { Fail(ProtocolErrorClassWords.BadWord, "detail"); return null; }
        if (!CodeSpaceWords.IsPinned(space)) { Fail(ProtocolErrorClassWords.BadWord, "code_space"); return null; }
        string? diagId = null;
        if (_root.TryGetProperty("diag_id", out var diagEl))
        {
            if (diagEl.ValueKind != JsonValueKind.String) { Fail(ProtocolErrorClassWords.BadValue, "diag_id"); return null; }
            diagId = diagEl.GetString();
        }

        return new ErrorFrame(seq!.Value, status!, detail!, (int)code!.Value, space!, diagId);
    }

    public DiagFrame? ReadDiag()
    {
        if (Failure is not null) return null;
        var diagId = RequireString("diag_id");
        var code = RequireInt("code");
        var space = RequireString("code_space");
        var text = RequireString("text");
        var once = RequireBool("emitted_once");
        if (Failure is not null) return null;
        if (!CodeSpaceWords.IsPinned(space)) { Fail(ProtocolErrorClassWords.BadWord, "code_space"); return null; }
        if (once != true) { Fail(ProtocolErrorClassWords.BadValue, "emitted_once"); return null; }
        return new DiagFrame(diagId!, (int)code!.Value, space!, text!);
    }

    private JsonElement? Element(string name, JsonElement node)
    {
        if (!node.TryGetProperty(name, out var el)) { Fail(ProtocolErrorClassWords.MissingField, name); return null; }
        return el;
    }

    private void Fail(string classWord, string field) => Fail(
        classWord == ProtocolErrorClassWords.DuplicateKey ? ProtocolCodes.DuplicateKey
        : classWord == ProtocolErrorClassWords.MissingField ? ProtocolCodes.MissingField
        : classWord == ProtocolErrorClassWords.UnknownMsg ? ProtocolCodes.UnknownMsg
        : classWord == ProtocolErrorClassWords.BadWord ? ProtocolCodes.BadWord
        : classWord == ProtocolErrorClassWords.NullInReadingSlot ? ProtocolCodes.NullInReadingSlot
        : ProtocolCodes.BadValue, classWord, field);

    private void Fail(int code, string classWord, string field)
    {
        if (Failure is null)
            Failure = new ProtocolFailure(code, classWord, field);
    }

    private long? RequireInt(string name)
    {
        if (!_root.TryGetProperty(name, out var el)) { Fail(ProtocolErrorClassWords.MissingField, name); return null; }
        if (el.ValueKind == JsonValueKind.Null) { Fail(ProtocolErrorClassWords.NullInReadingSlot, name); return null; }
        if (el.ValueKind != JsonValueKind.Number) { Fail(ProtocolErrorClassWords.BadValue, name); return null; }
        // TryGetInt64 rather than GetInt64: a peer that sent 1.5 where a counter belongs must be
        // refused by name, not by an exception message this side is not allowed to put on the wire.
        if (!el.TryGetInt64(out var value)) { Fail(ProtocolErrorClassWords.BadValue, name); return null; }
        return value;
    }

    private string? RequireString(string name)
    {
        if (!_root.TryGetProperty(name, out var el)) { Fail(ProtocolErrorClassWords.MissingField, name); return null; }
        if (el.ValueKind == JsonValueKind.Null) { Fail(ProtocolErrorClassWords.NullInReadingSlot, name); return null; }
        if (el.ValueKind != JsonValueKind.String) { Fail(ProtocolErrorClassWords.BadValue, name); return null; }
        return el.GetString();
    }

    private bool? RequireBool(string name)
    {
        if (!_root.TryGetProperty(name, out var el)) { Fail(ProtocolErrorClassWords.MissingField, name); return null; }
        if (el.ValueKind != JsonValueKind.True && el.ValueKind != JsonValueKind.False) { Fail(ProtocolErrorClassWords.BadValue, name); return null; }
        return el.GetBoolean();
    }

    private SelfReport? RequireSelfReport(string name)
    {
        if (!_root.TryGetProperty(name, out var el)) { Fail(ProtocolErrorClassWords.MissingField, name); return null; }
        if (el.ValueKind != JsonValueKind.Object) { Fail(ProtocolErrorClassWords.BadValue, name); return null; }

        var inner = new LineReader(el);
        var state = inner.RequireString("state");
        var basis = inner.RequireString("basis");
        var reportedBy = inner.RequireString("reported_by");
        bool? value = null;
        if (el.TryGetProperty("value", out var valueEl))
        {
            if (valueEl.ValueKind != JsonValueKind.True && valueEl.ValueKind != JsonValueKind.False)
            { Fail(ProtocolErrorClassWords.BadValue, name + ".value"); return null; }
            value = valueEl.GetBoolean();
        }

        var selfFlag = inner.RequireBool("self_report");
        if (inner.Failure is not null) { Failure = inner.Failure; return null; }
        if (!SelfReportStateWords.IsPinned(state)) { Fail(ProtocolErrorClassWords.BadWord, name + ".state"); return null; }
        if (selfFlag != true) { Fail(ProtocolErrorClassWords.BadValue, name + ".self_report"); return null; }
        if (state == SelfReportStateWords.SelfReported && !value.HasValue) { Fail(ProtocolErrorClassWords.MissingField, name + ".value"); return null; }
        if (state == SelfReportStateWords.NoProducer && value.HasValue) { Fail(ProtocolErrorClassWords.BadValue, name + ".value"); return null; }

        return new SelfReport(state!, value, basis!, reportedBy!);
    }
}
