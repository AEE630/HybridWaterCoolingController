using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Globalization;
using System.Linq;
using System.Threading.Tasks;
using LibreHardwareMonitor.Hardware;
using SidecarLhm.Protocol;

namespace SidecarLhm.Sampling;

/// <summary>The one-visit update pass the library expects its caller to drive.</summary>
public sealed class UpdateOnce : IVisitor
{
    public void VisitComputer(IComputer computer) => computer.Traverse(this);

    public void VisitHardware(IHardware hardware)
    {
        hardware.Update();
        foreach (var sub in hardware.SubHardware)
            sub.Accept(this);
    }

    public void VisitSensor(ISensor sensor) { }

    public void VisitParameter(IParameter parameter) { }
}

/// <summary>One sensor the library yielded, already carrying its stable id and its unit word.</summary>
public sealed record LhmSensor(string Id, double? Value, string Unit, string? DisplayName = null,
    string? PhysicalDeviceId = null);

/// <summary>
/// The library calls this side makes, behind one interface so the deadline and one-in-flight rules can
/// be exercised by the gate without opening a device. Production uses <see cref="LhmComputerBackend"/>.
/// </summary>
public interface ILhmBackend : IDisposable
{
    /// <summary>The library's own open. Can block inside the ring0 channel; the walker bounds it.</summary>
    void Open();

    /// <summary>One <c>Accept(UpdateOnce)</c> followed by a harvest of every sensor it updated.</summary>
    IReadOnlyList<LhmSensor> UpdateAndHarvest();
}

/// <summary>
/// Stable ids for the periodic payload. A sensor's **display name is never used**: LHM's own texts
/// include words that the payload gate refuses outright (the token `ble` inside a name such as
/// "Memory Available" is measured by the guard in <see cref="BannedSubstrings"/>, not by guesswork),
/// and a rename upstream would silently change a key the peer reads. So an id is
/// <c>{hardware-type}/{sensor-type}/{hw-index}/{sensor-index}</c>, all lowercase, all from the enum
/// names of the assembly actually loaded.
///
/// <para><b>The sensor index is per sensor type, and that is what makes the host's id real.</b>
/// The host consumes exactly one channel, <c>cpu/power/0/0</c>. On a CPU the sensor array starts with
/// temperatures, so an index over the whole array would name the first **temperature** <c>cpu/power/0/0</c>
/// and leave the package-power node with no id the host asks for. Counting per type makes index 0 of
/// <c>Power</c> the first power sensor — the CPU package — which is the node the host's
/// <c>POWER_CHANNELS</c> contract names.</para>
/// </summary>
public static class SensorIdScheme
{
    public static string StableId(string hardwareType, string sensorType, int hardwareIndex, int sensorIndex) =>
        string.Join("/",
            hardwareType.ToLowerInvariant(),
            sensorType.ToLowerInvariant(),
            hardwareIndex.ToString(CultureInfo.InvariantCulture),
            sensorIndex.ToString(CultureInfo.InvariantCulture));

    public static string UnitFor(SensorType type) => type switch
    {
        SensorType.Temperature => UnitWords.Celsius,
        SensorType.Power => UnitWords.Watt,
        SensorType.Load => UnitWords.Percent,
        SensorType.Fan => UnitWords.RevolutionsPerMinute,
        SensorType.Voltage => UnitWords.Volt,
        SensorType.Clock => UnitWords.Megahertz,
        SensorType.Noise => UnitWords.Decibel,
        SensorType.SmallData => UnitWords.Gigabyte,
        _ => UnitWords.NoUnitWord,
    };

    /// <summary>
    /// Names one hardware's sensors in the order the library exposes them, with the index running
    /// **inside each sensor type**. Pure, so the gate can prove that a temperature ahead of the power
    /// sensors does not shift the package-power node off <c>cpu/power/0/0</c>.
    /// </summary>
    public static IReadOnlyList<LhmSensor> NameInOrder(
        string hardwareType,
        int hardwareIndex,
        IReadOnlyList<(SensorType Type, float? Value)> sensors)
    {
        var nextByType = new Dictionary<SensorType, int>();
        var named = new List<LhmSensor>(sensors.Count);
        foreach (var (type, value) in sensors)
        {
            var index = nextByType.TryGetValue(type, out var seen) ? seen : 0;
            nextByType[type] = index + 1;
            named.Add(new LhmSensor(
                StableId(hardwareType, type.ToString(), hardwareIndex, index),
                value.HasValue ? value.Value : (double?)null,
                UnitFor(type)));
        }

        return named;
    }
}

/// <summary>
/// The production backend samples CPU and, when requested, GPU. The
/// full ten-class tree is reachable only through <see cref="LhmComputerBackend(bool)"/> with
/// <c>allHardwareClasses: true</c>, which only the explicit <c>lhm-tree --all-hardware</c> diagnostic
/// face passes — never the sample path.
/// </summary>
public sealed class LhmComputerBackend : ILhmBackend
{
    private readonly Computer _computer;
    private readonly bool _heatSources;
    private bool _opened;
    private bool _disposed;

    public LhmComputerBackend(bool allHardwareClasses, bool heatSources = false)
    {
        _computer = allHardwareClasses ? AllHardwareClasses() : CpuOnly();
        _heatSources = heatSources;
        if (heatSources)
            _computer.IsGpuEnabled = true;
    }

    /// <summary>The sample path's computer: one class, one group, one read family. Every other flag is
    /// written as <c>false</c> rather than left to the property default, so the CPU-only promise is
    /// visible in the source a reviewer reads and cannot change with a library default.</summary>
    public static Computer CpuOnly() => new()
    {
        IsCpuEnabled = true,
        IsGpuEnabled = false,
        IsMotherboardEnabled = false,
        IsMemoryEnabled = false,
        IsControllerEnabled = false,
        IsNetworkEnabled = false,
        IsStorageEnabled = false,
        IsBatteryEnabled = false,
        IsPsuEnabled = false,
        IsPowerMonitorEnabled = false,
    };

    /// <summary>Diagnostic only. Enumerating every class is exactly the shape that parked the
    /// forensic run for over 75 seconds, so it must stay out of the sampling path.</summary>
    public static Computer AllHardwareClasses() => new()
    {
        IsCpuEnabled = true,
        IsGpuEnabled = true,
        IsMotherboardEnabled = true,
        IsMemoryEnabled = true,
        IsControllerEnabled = true,
        IsNetworkEnabled = true,
        IsStorageEnabled = true,
        IsBatteryEnabled = true,
        IsPsuEnabled = true,
        IsPowerMonitorEnabled = true,
    };

    public void Open()
    {
        if (_opened)
            return;
        _computer.Open();
        _opened = true;
    }

    public IReadOnlyList<LhmSensor> UpdateAndHarvest()
    {
        _computer.Accept(new UpdateOnce());

        var found = new List<LhmSensor>();
        // One ordinal over the whole tree: top-level hardware first, its subhardware next, so a
        // SuperIO child cannot share the top board's index. CPU-only has no subhardware, so the
        // sample path's CPU stays hardware index 0 on both sides of that rule.
        var ordinal = 0;
        foreach (var hardware in _computer.Hardware)
        {
            Harvest(hardware, ref ordinal, found, _heatSources);
            ordinal++;
        }

        return found;
    }

    private static void Harvest(IHardware hardware, ref int ordinal, List<LhmSensor> found, bool heatSources)
    {
        var current = ordinal;
        var raw = new List<(SensorType Type, float? Value)>(hardware.Sensors.Length);
        foreach (var sensor in hardware.Sensors)
        {
            raw.Add((sensor.SensorType, sensor.Value));
            if (heatSources && ThermalRole(hardware.HardwareType, sensor.SensorType, sensor.Name) is { } role)
            {
                // Use the library's identifiers so unrelated hardware order
                // cannot silently change the selected heat source.
                var id = "heat/" + role + hardware.Identifier.ToString() + "/" +
                    sensor.Index.ToString(CultureInfo.InvariantCulture);
                found.Add(new LhmSensor(id, sensor.Value, SensorIdScheme.UnitFor(sensor.SensorType),
                    $"{hardware.Name} · {sensor.Name}", PhysicalDeviceId(hardware)));
            }
        }

        found.AddRange(SensorIdScheme.NameInOrder(hardware.HardwareType.ToString(), current, raw));

        foreach (var sub in hardware.SubHardware)
        {
            ordinal++;
            Harvest(sub, ref ordinal, found, heatSources);
        }
    }

    internal static string? ThermalRole(HardwareType hardware, SensorType type, string name)
    {
        if (hardware == HardwareType.Cpu)
        {
            if (type == SensorType.Power && name is "CPU Package" or "CPU Package Power")
                return "cpu_power";
            if (type == SensorType.Temperature && name is "CPU Package" or "Core (Tctl/Tdie)" or "CPU (Tctl/Tdie)")
                return "cpu_temperature";
        }
        if (hardware is HardwareType.GpuNvidia or HardwareType.GpuAmd)
        {
            if (type == SensorType.Power && name is "GPU Package" or "GPU Total Board Power" or "GPU Board Power")
                return "gpu_power";
            if (type == SensorType.Temperature && name is "GPU Core")
                return "gpu_temperature";
        }
        return null;
    }

    private static string? PhysicalDeviceId(IHardware hardware)
    {
        if (hardware.HardwareType == HardwareType.Cpu)
            return hardware.Identifier.ToString();
        if (hardware is LibreHardwareMonitor.Hardware.Gpu.GenericGpu gpu &&
            !string.IsNullOrWhiteSpace(gpu.DeviceId))
            return gpu.DeviceId.ToUpperInvariant();
        return null;
    }

    public void Dispose()
    {
        if (_disposed)
            return;
        _disposed = true;
        if (_opened)
        {
            _computer.Close();
            _opened = false;
        }
    }
}

/// <summary>
/// The real tree read, now with a hard deadline on both stages that can park.
///
/// <para><b>What was measured.</b> The earlier serve loop called this walker synchronously between
/// <c>hello</c> and the first sample; one pass exceeded 75 s and never completed. Inside a pass the
/// first call is <see cref="Computer.Open"/>, which (per the library's own documentation) reads SMBIOS,
/// opens the PawnIO opcode channel and constructs one group per enabled hardware class — with CPU, GPU,
/// motherboard and memory all enabled, that is a set of vendor/kernel calls, each of which can wait.
/// The second candidate is <c>Accept(UpdateOnce)</c>, whose visitor calls <c>IHardware.Update()</c> on
/// every hardware including subhardware. Both are now bounded; the open is the one the forensic run is
/// most consistent with, because nothing was harvested at all.</para>
///
/// <para><b>The two rules.</b> An open or update call runs on a background task, and the reading thread
/// waits at most that stage's deadline. A timed-out call cannot be cancelled, so it keeps its one task
/// and the walker refuses to start a second one while it is in flight — one read at a time, ever. A
/// pass that finishes late still becomes the next reading, which is how a slow machine can go live
/// without a restart. A pass that times out or fails is not a reading: <see cref="ReadOnce"/> answers
/// <see cref="ReadOutcome.Undetermined"/> and the pump keeps emitting its honest no-reading sample.</para>
///
/// <para><b>The recorded stage.</b> <see cref="LastStage"/> names the stage that decided the last
/// attempt (<c>open</c>, <c>update</c>, <c>harvest</c> or <c>none</c>), and every start/end/timeout also
/// reaches <see cref="LhmDiagnostics"/> as a <c>[lhm]</c> line with elapsed milliseconds and a sensor
/// count. The wire carries no stage: the status set has no word for it and inventing one here would be
/// a contract change.</para>
/// </summary>
public sealed class LhmTreeWalker : IReadingSource, IDisposable
{
    /// <summary>Ten seconds. Long enough for a healthy PawnIO open, far below the 75 s the forensic
    /// pass spent, and short enough that the operator learns which stage parked.</summary>
    public const int DefaultOpenDeadlineMs = 10_000;

    /// <summary>Five seconds. A CPU-only update is expected in milliseconds; this is the bound that
    /// turns a wedged MSR read into a recorded timeout instead of an invisible stall.</summary>
    public const int DefaultUpdateDeadlineMs = 5_000;

    private static readonly Stopwatch Clock = Stopwatch.StartNew();

    private readonly ILhmBackend _backend;
    private readonly bool? _driverInstalled;
    private readonly bool? _driverLoaded;
    private readonly int _openDeadlineMs;
    private readonly int _updateDeadlineMs;
    private readonly LhmDiagnostics? _diagnostics;
    private readonly object _gate = new();

    private Task? _openTask;
    private long _openStartedMs;
    private bool _openDone;
    private bool _openFailed;

    private Task<IReadOnlyList<LhmSensor>>? _updateTask;
    private long _updateStartedMs;

    private string _lastStage = LhmStageWords.None;
    private long _lastStageElapsedMs;
    private int _lastSensorCount;
    private bool _disposed;

    /// <summary>The shipped constructor: CPU-only backend, documented deadlines, optional diagnostics.</summary>
    public LhmTreeWalker(bool? driverInstalled, bool? driverLoaded, LhmDiagnostics? diagnostics = null)
        : this(new LhmComputerBackend(allHardwareClasses: false), driverInstalled, driverLoaded,
            DefaultOpenDeadlineMs, DefaultUpdateDeadlineMs, diagnostics)
    {
    }

    /// <summary>The seam the gate uses: any backend, any positive deadlines.</summary>
    public LhmTreeWalker(
        ILhmBackend backend,
        bool? driverInstalled,
        bool? driverLoaded,
        int openDeadlineMs = DefaultOpenDeadlineMs,
        int updateDeadlineMs = DefaultUpdateDeadlineMs,
        LhmDiagnostics? diagnostics = null)
    {
        _backend = backend ?? throw new ArgumentNullException(nameof(backend));
        _driverInstalled = driverInstalled;
        _driverLoaded = driverLoaded;
        if (openDeadlineMs <= 0)
            throw new ArgumentOutOfRangeException(nameof(openDeadlineMs), "an open deadline has to be positive");
        if (updateDeadlineMs <= 0)
            throw new ArgumentOutOfRangeException(nameof(updateDeadlineMs), "an update deadline has to be positive");
        _openDeadlineMs = openDeadlineMs;
        _updateDeadlineMs = updateDeadlineMs;
        _diagnostics = diagnostics;
    }

    private static long NowMs => Clock.ElapsedMilliseconds;

    /// <summary>The stage that decided the last attempt. A timed-out pass keeps saying <c>update</c>
    /// until it completes or the walker is disposed.</summary>
    public string LastStage
    {
        get
        {
            lock (_gate)
                return _lastStage;
        }
    }

    public long LastStageElapsedMs
    {
        get
        {
            lock (_gate)
                return _lastStageElapsedMs;
        }
    }

    public int LastSensorCount
    {
        get
        {
            lock (_gate)
                return _lastSensorCount;
        }
    }

    public ReadOutcome ReadOnce(IReadOnlyList<string> requestedIds, long updateSeq)
    {
        if (requestedIds is null)
            throw new ArgumentNullException(nameof(requestedIds));

        if (!TryHarvest(out var sensors, out var stage, out var elapsedMs))
        {
            RecordFailure(stage, elapsedMs);
            return ReadOutcome.Undetermined;
        }

        var found = new Dictionary<string, LhmSensor>(StringComparer.Ordinal);
        foreach (var sensor in sensors)
            found[sensor.Id] = sensor;

        var channels = new List<ChannelReading>();
        var absent = new List<string>();
        foreach (var id in requestedIds)
        {
            if (!found.TryGetValue(id, out var sensor))
            {
                absent.Add(id);
                continue;
            }

            channels.Add(sensor.Value.HasValue
                ? ChannelReading.Measured(id, sensor.Value.Value, sensor.Unit, updateSeq)
                : ChannelReading.NodeNoValue(id));
        }
        foreach (var sensorGroup in sensors.Where(sensor => sensor.Id.StartsWith("heat/", StringComparison.Ordinal))
            .GroupBy(sensor => sensor.Id, StringComparer.Ordinal))
        {
            var sensor = sensorGroup.First();
            if (sensorGroup.Count() != 1)
            {
                channels.Add(ChannelReading.UnknownState(sensor.Id));
                continue;
            }
            var reading = sensor.Value.HasValue
                ? ChannelReading.Measured(sensor.Id, sensor.Value.Value, sensor.Unit, updateSeq)
                : ChannelReading.NodeNoValue(sensor.Id);
            channels.Add(reading with { DisplayName = sensor.DisplayName, PhysicalDeviceId = sensor.PhysicalDeviceId });
        }

        var outcome = StatusClassifier.Classify(_driverInstalled, _driverLoaded, false, channels, absent);
        // A measured number is evidence that the read path worked. The driver words behind `Classify`
        // come from a separate probe taken before the library opened its channel, and on this build
        // that probe spells the device path differently (`GLOBALROOT` vs the DOS name). Letting a
        // failed probe veto a value that actually came out would reproduce "no reading" with the
        // strongest evidence of a reading sitting in hand. The exception is only for **measured**
        // rows: a silent or absent node still lets the driver words decide, because then the probe is
        // the only fact about why nothing was seen.
        if (outcome.Status != StatusWords.Live && HasMeasured(channels))
            return ReadOutcome.Determined(StatusWords.Live, channels, absent);

        return outcome;
    }

    private static bool HasMeasured(IReadOnlyList<ChannelReading> channels)
    {
        foreach (var channel in channels)
            if (channel.Validity == ValidityWords.Measured)
                return true;

        return false;
    }

    /// <summary>The diagnostic face's read: one bounded pass, every sensor it named, no status word.
    /// Never called from <see cref="ReadOnce"/>; the full enumeration stays out of the sample path.</summary>
    public IReadOnlyList<LhmSensor> EnumerateForDiagnostics(out string stage, out long elapsedMs)
    {
        if (!TryHarvest(out var sensors, out stage, out elapsedMs))
        {
            RecordFailure(stage, elapsedMs);
            return Array.Empty<LhmSensor>();
        }

        return sensors;
    }

    private bool TryHarvest(out IReadOnlyList<LhmSensor> sensors, out string stage, out long elapsedMs)
    {
        sensors = Array.Empty<LhmSensor>();
        if (!EnsureOpen(out stage, out elapsedMs))
            return false;

        Task<IReadOnlyList<LhmSensor>> task;
        long startedMs;
        var started = false;
        lock (_gate)
        {
            if (_updateTask is null)
            {
                _updateTask = Task.Run(() => _backend.UpdateAndHarvest());
                _updateStartedMs = NowMs;
                started = true;
            }

            task = _updateTask!;
            startedMs = _updateStartedMs;
        }

        if (started)
            _diagnostics?.Emit(LhmStageWords.Update, LhmPhaseWords.Start, 0, 0, throttle: true);

        var inFlightMs = NowMs - startedMs;
        var completed = task.IsCompleted;
        var remaining = _updateDeadlineMs - inFlightMs;
        if (!completed && remaining > 0)
            completed = WaitBounded(task, (int)remaining);

        if (completed)
        {
            elapsedMs = NowMs - startedMs;
            if (task.IsCompletedSuccessfully)
            {
                sensors = task.Result;
                lock (_gate)
                {
                    if (ReferenceEquals(_updateTask, task))
                        _updateTask = null;
                    _lastStage = LhmStageWords.Harvest;
                    _lastStageElapsedMs = elapsedMs;
                    _lastSensorCount = sensors.Count;
                }

                _diagnostics?.Emit(LhmStageWords.Update, LhmPhaseWords.Done, elapsedMs, sensors.Count, throttle: false);
                stage = LhmStageWords.Harvest;
                return true;
            }

            lock (_gate)
            {
                if (ReferenceEquals(_updateTask, task))
                    _updateTask = null;
            }

            _diagnostics?.Emit(LhmStageWords.Update, LhmPhaseWords.Failed, elapsedMs, 0, throttle: true);
            stage = LhmStageWords.Update;
            return false;
        }

        // Not returned inside the deadline. The task stays in flight (a synchronous library call cannot
        // be cancelled); no second pass is ever started beside it.
        elapsedMs = NowMs - startedMs;
        _diagnostics?.Emit(LhmStageWords.Update, LhmPhaseWords.Timeout, elapsedMs, 0, throttle: true);
        stage = LhmStageWords.Update;
        return false;
    }

    private bool EnsureOpen(out string stage, out long elapsedMs)
    {
        Task task;
        long startedMs;
        var started = false;
        lock (_gate)
        {
            if (_openDone)
            {
                stage = LhmStageWords.None;
                elapsedMs = 0;
                return true;
            }

            if (_openFailed)
            {
                stage = LhmStageWords.Open;
                elapsedMs = _lastStageElapsedMs;
                return false;
            }

            if (_openTask is null)
            {
                _openTask = Task.Run(() => _backend.Open());
                _openStartedMs = NowMs;
                started = true;
            }

            task = _openTask!;
            startedMs = _openStartedMs;
        }

        if (started)
            _diagnostics?.Emit(LhmStageWords.Open, LhmPhaseWords.Start, 0, 0, throttle: false);

        var inFlightMs = NowMs - startedMs;
        var completed = task.IsCompleted;
        var remaining = _openDeadlineMs - inFlightMs;
        if (!completed && remaining > 0)
            completed = WaitBounded(task, (int)remaining);

        if (completed)
        {
            elapsedMs = NowMs - startedMs;
            if (task.IsCompletedSuccessfully)
            {
                lock (_gate)
                    _openDone = true;
                _diagnostics?.Emit(LhmStageWords.Open, LhmPhaseWords.Done, elapsedMs, 0, throttle: false);
                stage = LhmStageWords.None;
                elapsedMs = 0;
                return true;
            }

            lock (_gate)
                _openFailed = true;
            _diagnostics?.Emit(LhmStageWords.Open, LhmPhaseWords.Failed, elapsedMs, 0, throttle: false);
            stage = LhmStageWords.Open;
            return false;
        }

        elapsedMs = NowMs - startedMs;
        _diagnostics?.Emit(LhmStageWords.Open, LhmPhaseWords.Timeout, elapsedMs, 0, throttle: true);
        stage = LhmStageWords.Open;
        return false;
    }

    private void RecordFailure(string stage, long elapsedMs)
    {
        lock (_gate)
        {
            _lastStage = stage;
            _lastStageElapsedMs = elapsedMs;
            _lastSensorCount = 0;
        }
    }

    private static bool WaitBounded(Task task, int timeoutMs)
    {
        try
        {
            task.Wait(timeoutMs);
        }
        catch (AggregateException)
        {
            // The task's own fault is read from IsFaulted below; the wait is not the failure.
        }

        return task.IsCompleted;
    }

    public void Dispose()
    {
        Task? open;
        Task<IReadOnlyList<LhmSensor>>? update;
        lock (_gate)
        {
            if (_disposed)
                return;
            _disposed = true;
            open = _openTask;
            update = _updateTask;
        }

        // Closing the library while its own call is still parked would race the one ring0 channel this
        // process has. A task that is still running keeps the backend alive with it; the process owns
        // that thread, exactly as SamplePump's own comment says.
        var idle = (open is null || open.IsCompleted) && (update is null || update.IsCompleted);
        if (idle)
        {
            try
            {
                _backend.Dispose();
            }
            catch (Exception)
            {
                // Closing the library is not the sample path; a throw here must not escape a using.
            }
        }
    }
}
