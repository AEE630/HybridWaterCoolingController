using System;
using System.Collections.Generic;
using SidecarLhm.Protocol;

namespace SidecarLhm.Sampling;

/// <summary>Millisecond source, injected so the cadence face is testable without a wall clock.</summary>
public interface IClock
{
    long NowMs();
}

public sealed class MonotonicClock : IClock
{
    private readonly System.Diagnostics.Stopwatch _stopwatch = System.Diagnostics.Stopwatch.StartNew();
    public long NowMs() => _stopwatch.ElapsedMilliseconds;
}

/// <summary>One reply slot: its sequence numbers plus the self-reported interval it is riding.</summary>
public sealed record Tick(long Seq, long UpdateSeq, long? TickMs, long PlannedTickMs);

/// <summary>
/// The shape of "one reply per <c>Update()</c>". The library starts no timer of its own — the caller
/// drives <c>UpdateVisitor</c> — so the interval is this process's own bookkeeping, and the reply must
/// say what it was rather than let the peer assume the GUI's 50 ms tick.
/// Only the first tick reports <c>null</c> (nothing precedes it to measure against).
/// </summary>
public sealed class UpdateCadence
{
    private readonly IClock _clock;
    private long _lastReplyMs;
    private long _seq;
    private long _updateSeq;
    private bool _hasLastReply;

    public UpdateCadence(IClock clock, long plannedTickMs)
    {
        if (plannedTickMs <= 0)
            throw new ArgumentOutOfRangeException(nameof(plannedTickMs), "a cadence has to be a positive interval");
        _clock = clock;
        PlannedTickMs = plannedTickMs;
    }

    public long PlannedTickMs { get; }

    /// Advances one round. <c>updateSucceeded</c> decides whether the update sequence moves, which is
    /// what keeps "a reply was sent" apart from "an Update() really ran".
    public Tick Next(bool updateSucceeded)
    {
        var now = _clock.NowMs();
        long? interval = _hasLastReply ? now - _lastReplyMs : null;
        _lastReplyMs = now;
        _hasLastReply = true;
        _seq += 1;
        if (updateSucceeded)
            _updateSeq += 1;
        return new Tick(_seq, _updateSeq, interval, PlannedTickMs);
    }
}

/// <summary>
/// What one read produced. <c>Undetermined</c> is a first-class answer: this seat refuses to hand the
/// peer a status word it has no producer for, and the caller must then send no <c>sample</c> at all
/// rather than a sample whose status would be a guess.
/// </summary>
public readonly struct ReadOutcome
{
    private ReadOutcome(bool determined, string? status, string? detail, IReadOnlyList<ChannelReading> channels, IReadOnlyList<string> absent)
    {
        IsDetermined = determined;
        Status = status;
        Detail = detail;
        Channels = channels;
        AbsentChannels = absent;
    }

    public bool IsDetermined { get; }
    public string? Status { get; }
    public string? Detail { get; }
    public IReadOnlyList<ChannelReading> Channels { get; }
    public IReadOnlyList<string> AbsentChannels { get; }

    public static ReadOutcome Undetermined { get; } =
        new(false, null, null, Array.Empty<ChannelReading>(), Array.Empty<string>());

    public static ReadOutcome Determined(string status, IReadOnlyList<ChannelReading> channels, IReadOnlyList<string> absent)
    {
        if (!StatusWords.IsPinned(status))
            throw new ArgumentException("status word is not one of the pinned seven: " + status, nameof(status));
        return new ReadOutcome(true, status, null, channels, absent);
    }

    public static ReadOutcome Determined(string status, string detail, IReadOnlyList<ChannelReading> channels, IReadOnlyList<string> absent)
    {
        if (!StatusWords.IsPinned(status))
            throw new ArgumentException("status word is not one of the pinned seven: " + status, nameof(status));
        if (!DetailWords.IsPinned(detail))
            throw new ArgumentException("detail word is not one of the pinned nine: " + detail, nameof(detail));
        return new ReadOutcome(true, status, detail, channels, absent);
    }

    /// Builds the reply frame for this outcome. Refuses to build one from an undetermined outcome, so
    /// the "I do not know" cell cannot leak out as a zero-valued reading.
    public SampleFrame ToFrame(Tick tick)
    {
        if (!IsDetermined || Status is null)
            throw new InvalidOperationException("an undetermined read has no status word to send");

        return new SampleFrame(tick.Seq, tick.UpdateSeq, tick.TickMs, tick.PlannedTickMs, Status, Detail, Channels, AbsentChannels);
    }
}

public interface IReadingSource
{
    /// One pass. <paramref name="requestedIds"/> is the set the peer expects to see; ids the tree did
    /// not yield go to <see cref="ReadOutcome.AbsentChannels"/>, which is state 3 and is **not** the
    /// same as a node that exists with no value.
    ReadOutcome ReadOnce(IReadOnlyList<string> requestedIds, long updateSeq);
}

/// <summary>
/// The classifier this seat is willing to stand behind. Every cell that needs a fact the library does
/// not give stays <see cref="ReadOutcome.Undetermined"/> — measured reason: with
/// <c>LibreHardwareMonitorLib</c> the ring0 open failure is folded into one shape, so "device absent"
/// and "access refused" arrive as the same <c>null</c> handle and the Win32 code is not taken
/// (<c>decision-lhm-sidecar</c> R-1). Writing <c>not_permitted</c> from here would be exactly the
/// inference the rulings forbid.
/// </summary>
public static class StatusClassifier
{
    public static ReadOutcome Classify(
        bool? driverInstalled,
        bool? driverLoaded,
        bool updateThrew,
        IReadOnlyList<ChannelReading> channels,
        IReadOnlyList<string> absentChannels)
    {
        if (updateThrew)
            return ReadOutcome.Undetermined;

        if (driverInstalled == false)
            return ReadOutcome.Determined(StatusWords.DriverMissing, channels, absentChannels);

        if (driverInstalled == true && driverLoaded == false)
            return ReadOutcome.Determined(StatusWords.Ring0ChannelMissing, channels, absentChannels);

        if (driverInstalled is null || driverLoaded is null)
            return ReadOutcome.Undetermined;

        if (channels.Count + absentChannels.Count == 0)
            return ReadOutcome.Undetermined;

        return ReadOutcome.Determined(StatusWords.Live, channels, absentChannels);
    }
}

/// <summary>
/// The only source this seat ships as runnable: it has done nothing, so it says <c>never_tried</c>.
/// That is the same single honest word the Rust payload is allowed to carry for round 2, and it is the
/// shape a peer must be able to read before any real enumeration exists.
/// </summary>
public sealed class NeverTriedSource : IReadingSource
{
    public ReadOutcome ReadOnce(IReadOnlyList<string> requestedIds, long updateSeq)
    {
        _ = requestedIds;
        _ = updateSeq;
        return ReadOutcome.Determined(StatusWords.NeverTried, Array.Empty<ChannelReading>(), Array.Empty<string>());
    }
}
