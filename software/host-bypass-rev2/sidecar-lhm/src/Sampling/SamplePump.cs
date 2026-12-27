using System;
using System.Collections.Generic;
using System.Threading;
using SidecarLhm.Protocol;

namespace SidecarLhm.Sampling;

/// <summary>
/// The read side of <c>serve</c>, moved off the reply loop.
///
/// <para><b>Why this type exists.</b> A measured <c>LibreHardwareMonitor</c> pass on a machine whose
/// ring0 channel does not answer parks inside <c>ReadOnce</c> for longer than any receive budget (the
/// forensic run watched one pass exceed 75 s). The old serve loop called that read between
/// <c>hello</c> and the first <c>sample</c>, so the peer received a handshake and then silence —
/// which is indistinguishable from a dead process at the other end of the pipe.</para>
///
/// <para><b>The rule this type implements.</b> Exactly one read attempt is in flight at a time, on a
/// background thread. The reply loop never calls the source; every tick it snapshots the newest
/// <see cref="ReadOutcome"/> that has completed. An <see cref="ReadOutcome.Undetermined"/> result is
/// not a reading and does not replace a previous one.</para>
///
/// <para><b>The staleness rule, exactly.</b> A completed reading is served while
/// <c>now - completed_at &lt;= StaleAfterTicks * planned_tick_ms</c>. With the operator's
/// <c>--tick-ms 450</c> and <see cref="StaleAfterTicks"/> = 3 that is 1350 ms; at 1351 ms it is
/// stale. When no reading has ever completed, or the newest one is past that bound, the tick emits
/// the closed set's only "no current reading" word — <see cref="StatusWords.NeverTried"/> — with no
/// channels, no absent ids, no detail and <c>update_seq = 0</c>. No sensor value is invented, and no
/// other status word is borrowed for "stale": <c>hardware_absent</c> and friends are claims about the
/// machine, not about the age of a snapshot. The host codec accepts this exact word on the sample
/// plane (this project has no new word to spend).</para>
///
/// <para><b>What "bound" means here.</b> The read call itself cannot be cancelled — it is a
/// synchronous library call into a kernel channel — so a hung pass keeps its one background thread.
/// What is bounded is its effect on the wire: the reply loop keeps ticking, and the honest
/// <c>never_tried</c> line replaces the stale snapshot after three ticks. When the pass eventually
/// returns, its result becomes the newest reading and is served again.</para>
///
/// <para><b>Thread safety.</b> One lock around the single snapshot slot. The source is touched only by
/// the worker thread; the reply loop only reads the snapshot and owns the cadence.</para>
/// </summary>
public sealed class SamplePump : IDisposable
{
    /// <summary>
    /// Three planned ticks. See the class comment for the exact comparison: a reading completes at
    /// <c>t</c>, is still served at <c>t + 3 * tick</c>, and is stale at <c>t + 3 * tick + 1 ms</c>.
    /// </summary>
    public const int StaleAfterTicks = 3;
    internal const int MaximumTickMs = int.MaxValue; // ManualResetEventSlim wait limit.

    /// <summary>The exact word an honest no-reading sample carries.</summary>
    public const string NoReadingStatusWord = StatusWords.NeverTried;

    private readonly IReadingSource _source;
    private readonly IReadOnlyList<string> _requestedIds;
    private readonly IClock _clock;
    private readonly long _plannedTickMs;
    private readonly UpdateCadence _cadence;
    private readonly object _gate = new();
    private readonly ManualResetEventSlim _stop = new(false);

    private Snapshot? _newest;
    private Thread? _worker;
    private long _readAttempts;
    private bool _disposed;

    public SamplePump(IReadingSource source, IReadOnlyList<string> requestedIds, IClock clock, long plannedTickMs)
    {
        _source = source ?? throw new ArgumentNullException(nameof(source));
        _requestedIds = requestedIds ?? throw new ArgumentNullException(nameof(requestedIds));
        _clock = clock ?? throw new ArgumentNullException(nameof(clock));
        if (plannedTickMs is <= 0 or > MaximumTickMs)
            throw new ArgumentOutOfRangeException(nameof(plannedTickMs), "the tick is outside the supported wait range");
        _plannedTickMs = plannedTickMs;
        _cadence = new UpdateCadence(clock, plannedTickMs);
    }

    public long PlannedTickMs => _plannedTickMs;

    /// <summary>Starts the one background reader. Calling twice is a no-op.</summary>
    public void Start()
    {
        lock (_gate)
        {
            if (_worker is not null)
                return;

            _stop.Reset();
            _worker = new Thread(ReadLoop)
            {
                IsBackground = true,
                Name = "sidecar-sample-reader",
            };
            _worker.Start();
        }
    }

    /// <summary>
    /// One reply line. It advances the reply sequence and the measured interval regardless of whether
    /// a new read completed, because "a reply was sent" and "an Update() ran" are two different facts.
    /// </summary>
    public string NextSampleLine() => FrameCodec.EncodeLine(NextSample());

    internal SampleFrame NextSample()
    {
        Snapshot? snapshot;
        var fresh = false;
        lock (_gate)
        {
            snapshot = _newest;
            fresh = snapshot is not null && IsFresh(snapshot);
        }

        // `false`: this reply is not backed by a new Update() of its own. The update sequence the peer
        // sees is the one stamped into the reading (or zero when there is no reading at all).
        var tick = _cadence.Next(false);
        if (!fresh)
        {
            return new SampleFrame(
                tick.Seq,
                0,
                tick.TickMs,
                tick.PlannedTickMs,
                NoReadingStatusWord,
                null,
                Array.Empty<ChannelReading>(),
                Array.Empty<string>());
        }

        var outcome = snapshot!.Outcome;
        // A non-live status may not carry readings on this codec. The status word is the whole reply;
        // the ids the walker failed to see are not re-attached to it, because the writer and reader
        // both refuse that shape (and a reader must not be able to lift a number out of a non-live row).
        var channels = outcome.Status == StatusWords.Live ? outcome.Channels : Array.Empty<ChannelReading>();
        var absent = outcome.Status == StatusWords.Live ? outcome.AbsentChannels : Array.Empty<string>();
        return new SampleFrame(
            tick.Seq,
            snapshot.UpdateSeq,
            tick.TickMs,
            tick.PlannedTickMs,
            outcome.Status!,
            outcome.Detail,
            channels,
            absent);
    }

    /// <summary>Test seam: wait until at least one determined reading has completed. Production does not block on it.</summary>
    public bool WaitForReading(int timeoutMs)
    {
        var deadline = Environment.TickCount64 + timeoutMs;
        lock (_gate)
        {
            while (_newest is null)
            {
                var left = deadline - Environment.TickCount64;
                if (left <= 0)
                    return false;
                Monitor.Wait(_gate, (int)Math.Min(left, int.MaxValue));
            }

            return true;
        }
    }

    private bool IsFresh(Snapshot snapshot) =>
        _clock.NowMs() - snapshot.CompletedAtMs <= StaleAfterTicks * _plannedTickMs;

    private void ReadLoop()
    {
        while (!_stop.IsSet)
        {
            var updateSeq = Interlocked.Increment(ref _readAttempts);
            ReadOutcome outcome;
            try
            {
                outcome = _source.ReadOnce(_requestedIds, updateSeq);
            }
            catch (Exception)
            {
                // The library folds "absent" and "refused" into one shape; the classifier's answer for a
                // pass that did not finish is the same: no new fact. Keep the previous snapshot.
                outcome = ReadOutcome.Undetermined;
            }

            if (_stop.IsSet)
                break;

            if (outcome.IsDetermined)
            {
                lock (_gate)
                {
                    _newest = new Snapshot(outcome, updateSeq, _clock.NowMs());
                    Monitor.PulseAll(_gate);
                }
            }

            // One pass per planned tick at most. This parks the worker, not the reply loop.
            _stop.Wait(TimeSpan.FromMilliseconds(_plannedTickMs));
        }
    }

    public void Dispose()
    {
        if (_disposed)
            return;
        _disposed = true;

        _stop.Set();
        var worker = _worker;
        var exited = worker is null || (worker != Thread.CurrentThread && worker.Join(TimeSpan.FromSeconds(2)));
        if (exited)
        {
            (_source as IDisposable)?.Dispose();
            // Safe only when the worker can no longer wait on this event. A still-hung read keeps its
            // thread and this event alive with it; the process is the thing that owns that thread.
            _stop.Dispose();
        }
    }

    private sealed record Snapshot(ReadOutcome Outcome, long UpdateSeq, long CompletedAtMs);
}
