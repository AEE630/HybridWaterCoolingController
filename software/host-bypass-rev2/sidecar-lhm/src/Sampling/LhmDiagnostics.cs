using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Text;

namespace SidecarLhm.Sampling;

/// <summary>The stage words a bounded LHM pass can be parked in. Machine words, so a log line is
/// greppable and a self-test can name the stage without repeating its spelling.</summary>
public static class LhmStageWords
{
    public const string Open = "open";
    public const string Update = "update";
    public const string Harvest = "harvest";
    public const string None = "none";

    public static IReadOnlyList<string> All { get; } = new[] { Open, Update, Harvest, None };
}

/// <summary>The four phases one stage can report. <c>timeout</c> is the phase this project needs
/// because the library call cannot be cancelled; <c>failed</c> is a call that returned by throwing.</summary>
public static class LhmPhaseWords
{
    public const string Start = "start";
    public const string Done = "done";
    public const string Timeout = "timeout";
    public const string Failed = "failed";

    public static IReadOnlyList<string> All { get; } = new[] { Start, Done, Timeout, Failed };
}

/// <summary>
/// The operator's only witness on an elevated run: every LHM stage writes one <c>[lhm]</c>-prefixed
/// stderr line with the stage, the phase, the elapsed milliseconds and the number of sensors the stage
/// harvested, and the same lines may also go to a file named by <c>--log-file</c>.
///
/// <para><b>What is never logged.</b> No sensor name, no machine name, no account, no path and no
/// library exception text: the four numbers plus two machine words are the whole line. The banned
/// substring table is a **payload** gate (`FrameCodec`), so the prefix has no reason to pass it — this
/// text never rides a frame and is written to stderr/log only.</para>
///
/// <para><b>Throttling.</b> A timed-out pass is retried by the pump every tick, so the timeout phase is
/// throttled to one line per second per stage while the process is idle. <c>start</c>/<c>done</c> lines
/// describe a pass actually beginning or finishing and are not throttled: they cannot repeat faster
/// than the planned tick, and they stop entirely once the pass is in flight.</para>
/// </summary>
public sealed class LhmDiagnostics : IDisposable
{
    public const string Prefix = "[lhm]";

    /// The idle throttle, one second. Measured on the monotonic clock below, never on wall time.
    public const long IdleThrottleMs = 1000;

    private readonly TextWriter _stderr;
    private readonly object _gate = new();
    private readonly Stopwatch _clock = Stopwatch.StartNew();
    private readonly Dictionary<string, long> _lastThrottledMs = new(StringComparer.Ordinal);
    private TextWriter? _file;
    private bool _disposed;

    public LhmDiagnostics(TextWriter stderr, string? logPath)
    {
        _stderr = stderr ?? throw new ArgumentNullException(nameof(stderr));
        if (string.IsNullOrWhiteSpace(logPath))
            return;

        try
        {
            var full = Path.GetFullPath(logPath);
            var directory = Path.GetDirectoryName(full);
            if (!string.IsNullOrEmpty(directory))
                Directory.CreateDirectory(directory);

            _file = new StreamWriter(
                new FileStream(full, FileMode.Append, FileAccess.Write, FileShare.Read),
                new UTF8Encoding(encoderShouldEmitUTF8Identifier: false))
            {
                AutoFlush = true,
            };
        }
        catch (Exception)
        {
            // A log path that cannot be opened must not stop the sampling loop. The one line says the
            // sink is absent; it names no path, because a path can carry an account name.
            _file = null;
            WriteRaw(Prefix + " log_file_unavailable\n");
        }
    }

    public long NowMs => _clock.ElapsedMilliseconds;

    /// <summary>One line. <paramref name="sensors"/> is what the stage harvested, zero when it harvested
    /// nothing (a start or a timeout has no count to report). Returns whether a line was written.</summary>
    public bool Emit(string stage, string phase, long elapsedMs, int sensors, bool throttle)
    {
        var line = Prefix + " stage=" + stage + " phase=" + phase +
            " elapsed_ms=" + elapsedMs.ToString(System.Globalization.CultureInfo.InvariantCulture) +
            " sensors=" + sensors.ToString(System.Globalization.CultureInfo.InvariantCulture) + "\n";

        lock (_gate)
        {
            if (_disposed)
                return false;

            if (throttle)
            {
                // One bucket per stage, not per stage+phase: an idle machine can report a start, a
                // timeout and a failure for the same parked pass, and those three must not add up to
                // three lines a second. `done` is never throttled because it means the pass returned.
                var key = stage;
                var now = _clock.ElapsedMilliseconds;
                if (_lastThrottledMs.TryGetValue(key, out var last) && now - last < IdleThrottleMs)
                    return false;
                _lastThrottledMs[key] = now;
            }

            WriteRaw(line);
            return true;
        }
    }

    private void WriteRaw(string line)
    {
        try
        {
            _stderr.Write(line);
            _stderr.Flush();
        }
        catch (Exception)
        {
            // stderr can be closed by the host; lose the line, never the sampling loop.
        }

        var file = _file;
        if (file is null)
            return;

        try
        {
            file.Write(line);
        }
        catch (Exception)
        {
            // A full or unmounted log volume must not stop the read either. Disable the sink and say so
            // on stderr once; the file itself carries no path this line could echo.
            try
            {
                file.Dispose();
            }
            catch (Exception)
            {
            }

            _file = null;
            try
            {
                _stderr.Write(Prefix + " log_file_unavailable\n");
            }
            catch (Exception)
            {
            }
        }
    }

    public void Dispose()
    {
        lock (_gate)
        {
            if (_disposed)
                return;
            _disposed = true;
            if (_file is not null)
            {
                try
                {
                    _file.Dispose();
                }
                catch (Exception)
                {
                }

                _file = null;
            }
        }
    }
}
