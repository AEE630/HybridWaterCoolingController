using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;
using System.Text.Json;
using System.Threading;
using SidecarLhm.Elevation;
using SidecarLhm.Protocol;
using SidecarLhm.Runtime;
using SidecarLhm.Sampling;
using SidecarLhm.Tests;
using SidecarLhm.Transport;

namespace SidecarLhm;

/// <summary>
/// The faces of this project. P3-S-1 shipped two that did anything (<c>selftest</c>, <c>hello</c>) and
/// one that refused on purpose (<c>serve</c>) to leave the elevation and authorization work to this
/// seat; this seat fills that seam and adds the read-only faces an operator needs in order to see the
/// facts without starting a server.
///
/// The discipline that shaped the argument surface: **nothing prompts by accident.** The branch that
/// calls <c>ShellExecuteExW</c> is reachable only through <c>--on-elevation restart</c>, because a
/// consent dialog is a system interaction and this seat has not measured how many of them a bring-up
/// costs (bench items 8 and 10). The default is <c>report</c>: decide, print the word, leave with the
/// code.
///
/// **P3-86R re-checked that discipline against the shipped callers, and it holds:** no file in
/// `Software.host.bypass` (Rust GUI, `bypass_client.py`, the HIL scripts, `tauri.conf.json`) starts this
/// process at all, and the elevation flag above is passed by nothing outside this project's own tests —
/// so the branch, and with it exit code 67 whose route `ElevationGate.ExitElevationRefused` documents,
/// is reachable only from a command line an operator typed. `SelfTests` C57 is the case that re-reads
/// that ordering from this file each run, and `scratch/p3_s4a_serve_refusal.txt` is the one recorded run
/// of the face, which stopped in the refusal branch above with 64.
/// </summary>
public static class Program
{
    public const int ExitOk = 0;
    public const int ExitSelfTestFailed = 1;
    public const int ExitRefused = 64;
    public const int ExitAclRefused = 73;
    public const int ExitServerCreateFailed = 74;
    public const int ExitPipeProbeFailed = 75;
    public const int ExitNoFactsFromToken = 76;

    /// 78, not 77: the elevation table already means 77 (<c>ExitNoSelfPath</c>), and a face leaving with a
    /// number another table owns is the collision C45 exists to refuse.
    public const int ExitDaclProbeFailed = 78;

    /// The cadence is an operator-supplied number. No default is written here because the bypass side
    /// has no measured cadence figure yet (P3-S-1 §5), and inventing one would put a number on every
    /// periodic line.
    public static int Main(string[] args)
    {
        var mode = args.Length > 0 ? args[0] : "selftest";

        switch (mode)
        {
            case "selftest":
            {
                var report = SelfTests.Run();
                Console.Out.Write(report.Summary());
                return report.FailedCases == 0 ? ExitOk : ExitSelfTestFailed;
            }

            case "hello":
            {
                var withFacts = !HasFlag(args, "--no-facts");
                Console.Out.Write(FrameCodec.EncodeLine(BuildHelloFromRuntime(withFacts)));
                return ExitOk;
            }

            case "driver-facts":
            {
                var probe = Ring0DeviceProbe.TryOpen();
                var presence = DriverPresenceProbe.Read();
                Console.Out.WriteLine("probe=" + probe.Outcome + " code=" + (probe.Code?.ToString() ?? "none"));
                foreach (var (name, path) in Ring0DeviceProbe.ProbePaths())
                {
                    if (string.Equals(path, Ring0DeviceProbe.DevicePath, StringComparison.Ordinal))
                        continue;

                    var other = Ring0DeviceProbe.TryOpen(path, "create_file_" + name);
                    Console.Out.WriteLine("probe_" + name + "=" + other.Outcome +
                        " code=" + (other.Code?.ToString() ?? "none"));
                }

                Console.Out.WriteLine("service=" + presence.Service + " store=" + presence.Store);
                var (status, detail) = Ring0DeviceProbe.ToDriverPlane(probe);
                Console.Out.WriteLine("driver_plane=" + (status ?? "no_word") + " detail=" + (detail ?? "none"));
                Console.Out.WriteLine("implies_not_installed=" +
                    (DriverPresenceProbe.ImpliesNotInstalled(presence)?.ToString() ?? "no_fact"));

                // The library plane, printed next to the machine plane so the two can be compared but
                // never confused. Each line says whether the loaded library even exports the member,
                // because "no producer" and "producer said false" are two different sentences and the
                // operator face is where that difference is supposed to be visible.
                var installed = DriverSelfReport.Installed();
                var loaded = DriverSelfReport.Loaded();
                var version = DriverSelfReport.InstalledVersion();
                Console.Out.WriteLine("lib_installed_exported=" + DriverSelfReport.InstalledIsExported() +
                    " state=" + installed.State + " value=" + (installed.Value?.ToString() ?? "none"));
                Console.Out.WriteLine("lib_version_exported=" + DriverSelfReport.VersionIsExported() +
                    " state=" + version.State + " value=" + (version.Value ?? "none"));
                Console.Out.WriteLine("lib_loaded_exported=" + DriverSelfReport.LoadedIsExported() +
                    " state=" + loaded.State +
                    " reason=instance_member_only_and_the_only_public_instance_source_loads_a_module");
                return ExitOk;
            }

            case "elevate-check":
            {
                var view = TokenFacts.Read();
                var decision = ElevationGate.Decide(InputFromToken(view, args));
                Console.Out.WriteLine("token_view=" + view.View);
                Console.Out.WriteLine("is_elevated=" + (view.IsElevated?.ToString() ?? "not_read"));
                Console.Out.WriteLine("logon_sid=" + (view.LogonSid ?? "not_read"));
                Console.Out.WriteLine("session_id=" + (view.SessionId?.ToString() ?? "not_read"));
                Console.Out.WriteLine("administrators_deny_only=" +
                    (TokenFacts.IsAdministratorsDenyOnly(view.AdministratorsAttributes)?.ToString() ?? "not_read"));
                Console.Out.WriteLine("logon_sid_attributes=" + (TokenFacts.ReadLogonSidAttributes()?.ToString() ?? "not_read"));
                Console.Out.WriteLine("interactive=" + ElevationGate.IsInteractiveContext());
                Console.Out.WriteLine("action=" + decision.Action);
                return ElevationGate.ExitCodeFor(decision);
            }

            case "acl-dump":
            {
                var view = TokenFacts.Read();
                var spec = PipeServerFactory.SpecFromTokenOrRefuse(view.LogonSid);
                try
                {
                    var acl = PipeAclCompiler.Compile(spec);
                    Console.Out.WriteLine(PipeServerFactory.DescribeForConsole(acl, RelaunchPolicy.Shipped()));
                    Console.Out.WriteLine("sddl=" + acl.Sddl);
                    Console.Out.WriteLine("built=" + NativeAcl.InspectBuilt(acl.Grants));
                    foreach (var line in AccessCheckProbe.Run(acl.Grants))
                        Console.Out.WriteLine(line);
                    Console.Out.WriteLine("effect=not_verified_on_this_machine");
                    return ExitOk;
                }
                catch (PipeAclRejectedException rejected)
                {
                    Console.Error.WriteLine("acl_refused=" + rejected.Word);
                    return ExitAclRefused;
                }
            }

            case "pipe-probe":
                return RunPipeProbe(args);

            case "dacl-probe":
                return RunDaclProbe(args);

            case "serve":
                return Serve(args);

            case "lhm-tree":
                return RunLhmTreeDiagnostic(args);

            default:
                Console.Error.WriteLine("unknown mode: " + mode);
                return ExitRefused;
        }
    }

    /// Handshake triple plus, when asked, the two facts this process takes for itself. Of the three
    /// library self-reports, two now have a producer on the package this project references
    /// (<c>IsInstalled</c> and <c>Version</c> are static), and the third (<c>IsLoaded</c>) stays
    /// <c>no_producer</c> because reading it would mean loading a driver module — see
    /// <see cref="DriverSelfReport"/>. The probes are separate objects rather than a re-use of those
    /// slots: "this library build does not export the fact" is a fact about the library, "this process
    /// opened the device and got code N" is a fact about the machine, and "the installed driver reports
    /// version X" is a third one. Letting any of them answer for another is the collapse the rulings
    /// forbid.
    public static HelloFrame BuildHelloFromRuntime(bool withDriverFacts = false)
    {
        var identity = LibraryIdentity.ForLoadedLib();
        return new HelloFrame(
            FrameCodec.ProtoGeneration,
            identity.LibVersion,
            identity.Basis,
            DriverSelfReport.Installed(),
            DriverSelfReport.Loaded(),
            IdentityWords.Unverified,
            withDriverFacts ? Ring0DeviceProbe.TryOpen() : null,
            withDriverFacts ? DriverPresenceProbe.Read() : null,
            DriverSelfReport.InstalledVersion());
    }

    public static ElevationInput InputFromToken(TokenView view, string[] args) =>
        new(
            view.View,
            view.IsElevated,
            ElevationGate.IsInteractiveContext(),
            ElevationGate.HasRelaunchMarker(args),
            RequiresAdmin(args));

    /// Whether this invocation needs the admin plane at all. Only <c>--tree-walk</c> does: the readings
    /// come from the ring0 channel, and everything else this project can do is unprivileged. The
    /// separate <c>lhm-tree</c> diagnostic face opens the same channel but does not promise a prompt:
    /// it reports the bounded stage it reached instead of asking for elevation.
    public static bool RequiresAdmin(string[] args) =>
        HasFlag(args, "--tree-walk") || HasFlag(args, "--require-admin");

    public static bool HasFlag(string[] args, string flag)
    {
        foreach (var arg in args)
            if (string.Equals(arg, flag, StringComparison.Ordinal))
                return true;
        return false;
    }

    public static string? ValueFor(string[] args, string key)
    {
        for (var i = 0; i < args.Length - 1; i++)
            if (string.Equals(args[i], key, StringComparison.Ordinal))
                return args[i + 1];
        return null;
    }

    /// The server face. Order matters and is the point of duty 3: the elevation gate first, then the
    /// ACL (which cannot be built without a logon SID to bind), then one instance held for the whole
    /// life of the process, then the connect/disconnect loop. Nothing here waits on a child process,
    /// and nothing here would terminate one.
    public static int Serve(string[] args)
    {
        var view = TokenFacts.Read();
        var decision = ElevationGate.Decide(InputFromToken(view, args));

        if (decision.Action == ElevationActionWords.RestartIssued)
        {
            if (ValueFor(args, "--on-elevation") != "restart")
            {
                // Visibility only, not a gate: the sentence below changes nothing and no test reads
                // the prose — C57 pins the positions of this guard, the attempt after it and the exit
                // it returns, not the wording. If this line ever needs a reader, pin that branch and
                // its exit code rather than the text. The ring0 side is not ours either: the channel
                // is LibreHardwareMonitor's PawnIO backend, this project ships no installer and
                // installs no driver, and this branch returns before any walker exists — a
                // --tree-walk run is where that library opens the PawnIO channel and loads its
                // module images into an already-installed driver.
                Console.Error.WriteLine(
                    "the gate would attempt an elevation but this invocation did not ask for one; " +
                    "pass --on-elevation restart to reach ShellExecuteExW. That elevation is for the " +
                    "admin plane --tree-walk needs for the ring0 channel, which comes from " +
                    "LibreHardwareMonitor's PawnIO backend: this project ships no installer and does " +
                    "not install PawnIO, and this branch builds no walker. Only a --tree-walk run " +
                    "would have that library open the PawnIO channel and load its module images " +
                    "into an already-installed driver. action=" + decision.Action);
                return ExitRefused;
            }

            var attempt = SelfRestart.TryRestart(Environment.ProcessPath, args);
            // The console face prints the word **and the site the number came out of**, because that is
            // the half that decides which of the two code-5 refusal words is true: `elevation_refused`
            // for a refusal of this request, `open_refused` only ever for an open. `DescribeAttempt` is
            // the only owner of that sentence and it states `none` for an action the elevation plane has
            // no word for, which is why a seat reading this line can tell "no word" from "a word I did
            // not print". `C57` counts this as the report's one shipped caller, so the elevation plane's
            // word-and-site sentence is not a face only the gate can reach.
            var described = SelfRestart.DescribeAttempt(attempt);
            Console.Error.WriteLine(
                "restart_action=" + attempt.Action + " code=" + (attempt.Code?.ToString() ?? "none") +
                " detail=" + (described.Detail ?? "none") + " code_source=" + described.CodeSource);
            return ElevationGate.ExitCodeFor(attempt);
        }

        if (decision.ExitCode != ExitOk)
        {
            Console.Error.WriteLine("elevation gate stopped the serve face: action=" + decision.Action);
            return decision.ExitCode;
        }

        var pipeName = ValueFor(args, "--pipe-name") ?? PipeSeam.DefaultPipeName;
        var creation = PipeServerFactory.Create(pipeName, PipeServerFactory.SpecFromTokenOrRefuse(view.LogonSid));
        if (!creation.Succeeded)
        {
            var fact = PipeFacts.Classify(creation.Call!, creation.AttributesDiffer);
            Console.Error.WriteLine(
                "server_create_failed life=" + fact.Life + " code=" + (fact.Code?.ToString() ?? "none") +
                " acl=" + (creation.Acl?.Sddl ?? "none"));
            return fact.Life == PipeLifeWords.SameNameConflict || fact.Life == PipeLifeWords.AttributesDiffer
                ? ExitServerCreateFailed
                : ExitAclRefused;
        }

        var rounds = ParseRound(ValueFor(args, "--rounds"), 1);
        return ServeLoop(creation.Server!, rounds, args);
    }

    /// One instance, held across connections: a client leaves, the instance is disarmed and re-armed,
    /// and the next client is a new connection on the same instance (<c>instance_reused</c>). The
    /// tracker records the events, and the only thing the loop keys on is whether a client is attached
    /// — never a process-exit event.
    ///
    /// <para><b>The read is not on this thread.</b> A <see cref="SamplePump"/> owns the one hardware
    /// reader; this loop only writes its snapshots. <c>hello</c> is written the moment a client is
    /// connected, then a sample is written immediately (not after an <c>Update()</c>), and further
    /// samples follow on the planned cadence until the peer closes. A pass that hangs changes the
    /// sample's status word to <c>never_tried</c> after the documented staleness bound; it never stops
    /// the handshake or the tick.</para>
    public static int ServeLoop(RawPipeServer server, int rounds, string[] args)
    {
        // The cadence is read before anything is built, and a refusal is a **code, not an exception**:
        // `Main` has no catch, so the throw this used to be exited the process with a runtime number
        // this project's table does not own (R-A7). It also unwound past the `using` below, so the
        // instance the caller handed in was never released. Ownership of that instance transfers here
        // and the caller never sees it again, which makes this branch the one that has to dispose it.
        if (!TryParseTick(args, out var plannedTickMs))
        {
            var reason = plannedTickMs > SamplePump.MaximumTickMs ? "tick_ms_out_of_range" : "tick_ms_missing_or_not_positive";
            Console.Error.WriteLine(
                $"serve_refused reason={reason}; pass --tick-ms <ms> in 1..{SamplePump.MaximumTickMs}");
            server.Dispose();
            return ExitRefused;
        }

        var tracker = new PipeLifecycleTracker();
        var hello = FrameCodec.EncodeLine(BuildHelloFromRuntime(true));
        // Declared before the pump so it outlives it: the walker's last lines describe the dispose.
        using var diagnostics = new LhmDiagnostics(Console.Error, ValueFor(args, "--log-file"));
        var source = BuildSource(args, diagnostics);
        using var pump = new SamplePump(
            source, new[] { "cpu/power/0/0" }, new MonotonicClock(), plannedTickMs);
        pump.Start();
        var failures = 0;

        using (server)
        {
            tracker.OnInstanceCreated();
            for (var round = 0; round < rounds; round++)
            {
                var connect = server.WaitForClient();
                tracker.OnClientConnected();
                if (!connect.Connected)
                    failures++;

                var closed = new ManualResetEventSlim(false);
                var disconnected = false;
                var watcherStarted = false;

                // The peer's close is what ends a connection. This watcher must **not** park in
                // ReadLine: on a synchronous duplex handle a pending read blocks the reply thread's
                // write, and the first sample after hello never left the process (measured with a
                // real client: hello arrived, the sample WriteFile stayed parked). A non-blocking
                // peek notices the same close without holding the handle's read direction.
                var watcher = new Thread(() =>
                {
                    try
                    {
                        while (!closed.Wait(50) && !server.PeerGone(out _))
                        {
                        }
                    }
                    catch (Exception)
                    {
                        // A failed peek is still the end of this connection; the event below is the signal.
                    }
                    finally
                    {
                        closed.Set();
                    }
                })
                {
                    IsBackground = true,
                    Name = "sidecar-pipe-watcher",
                };

                try
                {
                    watcher.Start();
                    watcherStarted = true;
                    failures += EmitConnection(
                        hello, pump, line => server.WriteLine(line, out _), closed.Wait);
                }
                catch (Exception)
                {
                    failures++;
                }
                finally
                {
                    closed.Set();
                    // A reader still parked on a handle whose peer left is unblocked by the disconnect;
                    // the join is bounded so a wedged transport cannot hold the accept loop either.
                    if (watcherStarted && !watcher.Join(TimeSpan.FromSeconds(1)))
                    {
                        disconnected = server.Disconnect(out _);
                        watcher.Join(TimeSpan.FromSeconds(1));
                    }
                }

                tracker.OnClientDisconnected();
                if (!disconnected)
                    server.Disconnect(out _);
                tracker.OnDisconnectCalled();
            }
        }

        return failures == 0 && tracker.ConnectionCount > 0 ? ExitOk : ExitServerCreateFailed;
    }

    /// <summary>
    /// The wire shape of one connection: the handshake first, then one sample per planned tick until
    /// the peer closes or a write fails. Extracted from <see cref="ServeLoop"/> so the self-test can
    /// drive the shipped sequence against a reader that never returns, without a pipe or a device.
    /// Returns the number of failed writes (0 or 1).
    /// </summary>
    public static int EmitConnection(
        string hello,
        SamplePump pump,
        Func<string, bool> writeLine,
        Func<TimeSpan, bool> waitForClose)
    {
        if (hello is null) throw new ArgumentNullException(nameof(hello));
        if (pump is null) throw new ArgumentNullException(nameof(pump));
        if (writeLine is null) throw new ArgumentNullException(nameof(writeLine));
        if (waitForClose is null) throw new ArgumentNullException(nameof(waitForClose));

        if (!writeLine(hello))
            return 1;

        // Descriptive text belongs to diag. Send it once per connection, as soon as
        // enumeration has produced real channels, even if the first ticks were empty.
        var catalogueSent = false;
        var lastDevices = "{}";
        while (true)
        {
            var sample = pump.NextSample();
            var deviceUpdate = HeatDeviceUpdate(sample.Channels, ref lastDevices);
            if (deviceUpdate is not null && !writeLine(deviceUpdate))
                return 1;
            if (!catalogueSent && sample.Channels.Count > 0)
            {
                var names = new Dictionary<string, string>(StringComparer.Ordinal);
                foreach (var channel in sample.Channels)
                    if (channel.DisplayName is { } name)
                        names[channel.Id] = name;
                if (names.Count > 0)
                {
                    catalogueSent = true;
                    var catalogue = new DiagFrame("heat_names", 0, CodeSpaceWords.Protocol, JsonSerializer.Serialize(names));
                    string? line = null;
                    try { line = FrameCodec.EncodeLine(catalogue); }
                    catch (FrameRejectedException) { /* Oversized metadata must not interrupt sampling. */ }
                    if (line is not null && !writeLine(line))
                        return 1;
                }
            }
            if (!writeLine(FrameCodec.EncodeLine(sample)))
                return 1;
            if (waitForClose(TimeSpan.FromMilliseconds(pump.PlannedTickMs)))
                return 0;
        }
    }

    // An enumeration path can be reused within a connection. Send the updated mapping
    // before its sample, including an empty map when identities disappear.
    internal static string? HeatDeviceUpdate(IReadOnlyList<ChannelReading> channels, ref string previous)
    {
        var devices = new SortedDictionary<string, string>(StringComparer.Ordinal);
        foreach (var channel in channels)
            if (!string.IsNullOrWhiteSpace(channel.PhysicalDeviceId))
                devices[channel.Id] = channel.PhysicalDeviceId;
        var current = JsonSerializer.Serialize(devices);
        if (current == previous) return null;
        previous = current;
        try
        {
            return FrameCodec.EncodeLine(new DiagFrame("heat_devices", 0, CodeSpaceWords.Protocol, current));
        }
        catch (FrameRejectedException)
        {
            // Do not let an oversized update leave the recipient using the old card.
            return FrameCodec.EncodeLine(new DiagFrame("heat_devices", 0, CodeSpaceWords.Protocol, "{}"));
        }
    }

    /// The local two-thread probe. On **this** machine it proves the plumbing: an instance built from
    /// the compiled DACL accepts a client that asks for the individual rights, refuses or accepts the
    /// coarse request as a measured number, and accepts a second connection after the first left.
    /// What it cannot prove is anything about a client in another integrity level or another logon
    /// session, and the delivery document keeps that line explicit.
    public static int RunPipeProbe(string[] args)
    {
        var view = TokenFacts.Read();
        if (string.IsNullOrEmpty(view.LogonSid))
        {
            Console.Error.WriteLine("no logon sid to bind: " + PipeAclRejectWords.LogonSidMissing);
            return ExitNoFactsFromToken;
        }

        var pipeName = (ValueFor(args, "--pipe-name") ?? PipeSeam.DefaultPipeName) + "-probe";
        var creation = PipeServerFactory.Create(pipeName, PipeAclCompiler.MinimalSpec(view.LogonSid));
        if (!creation.Succeeded)
        {
            var fact = PipeFacts.Classify(creation.Call!, creation.AttributesDiffer);
            Console.Error.WriteLine("create_failed life=" + fact.Life + " code=" + (fact.Code?.ToString() ?? "none"));
            return ExitServerCreateFailed;
        }

        var server = creation.Server!;
        var tracker = new PipeLifecycleTracker();
        var hello = FrameCodec.EncodeLine(BuildHelloFromRuntime(true));
        var bye = FrameCodec.EncodeLine(new ByeFrame(1, ByeReasonWords.SessionEnd));
        var results = new List<string>();
        var failures = 0;

        results.Add("read_back=" + PipeServerFactory.ReadBackDescriptor(server.Handle, true));
        foreach (var line in RunAclSurvey(pipeName, view.LogonSid!))
            results.Add(line);
        foreach (var line in RunDefaultSecurityControl(pipeName))
            results.Add(line);

        using (server)
        {
            tracker.OnInstanceCreated();

            // Round 1: the individual-rights client, hello on the wire, and a second client that must
            // hit the instance cap while the first is attached (class 1 measured, not asserted).
            var clientA = RawPipeClient.Open(pipeName, RawPipeClient.IndividualReadWrite);
            results.Add("open_individual_code=" + clientA.Code);
            if (clientA.Handle is null)
                failures++;

            var busyWhileAttached = RawPipeClient.Open(pipeName, RawPipeClient.IndividualReadWrite);
            results.Add("open_second_while_attached_code=" + busyWhileAttached.Code);
            busyWhileAttached.Handle?.Dispose();

            var serverThread = ServeOneRound(server, hello, tracker, results, "round_1");
            var readCodeA = 0;
            var readA = clientA.Handle is not null ? PipeIo.ReadLine(clientA.Handle, out readCodeA) : null;
            results.Add("round_1_hello_decoded=" + (readA is null ? "none" : FrameCodec.Decode(readA).Ok.ToString()));
            results.Add("round_1_hello_read_code=" + readCodeA);
            if (readA is null || !FrameCodec.Decode(readA).Ok)
                failures++;

            clientA.Handle?.Dispose();
            serverThread.Join(3000);
            results.Add("round_1_state=" + tracker.State);

            // Round 2 on the same instance: proves the disconnect destroyed the use of the instance and
            // the server accepted again, which is what duty 3 asks for instead of a process-exit event.
            var serverThread2 = ServeOneRound(server, bye, tracker, results, "round_2");
            var clientB = RawPipeClient.Open(pipeName, RawPipeClient.IndividualReadWrite);
            var readCodeB = 0;
            var readB = clientB.Handle is not null ? PipeIo.ReadLine(clientB.Handle, out readCodeB) : null;
            results.Add("round_2_bye_decoded=" + (readB is null ? "none" : FrameCodec.Decode(readB).Ok.ToString()));
            results.Add("round_2_bye_read_code=" + readCodeB);
            if (readB is null || !FrameCodec.Decode(readB).Ok)
                failures++;
            clientB.Handle?.Dispose();
            serverThread2.Join(3000);
            results.Add("round_2_state=" + tracker.State);

            // The coarse request, recorded as a number. Whether the compiled DACL refuses it is measured
            // here and only here; nothing in the classifier depends on which way it came out.
            var generic = RawPipeClient.Open(pipeName, RawPipeClient.GenericWrite);
            results.Add("open_generic_write_code=" + generic.Code);
            generic.Handle?.Dispose();

            results.Add("connections=" + tracker.ConnectionCount + " disconnects=" + tracker.DisconnectCount);
            if (tracker.ConnectionCount < 2 || tracker.DisconnectCount < 1)
                failures++;
        }

        foreach (var line in results)
            Console.Out.WriteLine(line);
        Console.Out.WriteLine("acl=" + (creation.Acl?.Sddl ?? "none"));
        Console.Out.WriteLine("acl_effect_not_verified=true");
        return failures == 0 ? ExitOk : ExitPipeProbeFailed;
    }

    /// One accept-and-write round on a background thread, so the main thread can be the client. The
    /// tracker is written from the server thread only; the results list is the one shared object and is
    /// appended under a lock because a probe that races is a probe that lies.
    private static Thread ServeOneRound(
        RawPipeServer server, string line, PipeLifecycleTracker tracker, List<string> results, string label)
    {
        var thread = new Thread(() =>
        {
            try
            {
                var connect = server.WaitForClient();
                var code = connect.Connected ? 0 : connect.Code;
                lock (results)
                    results.Add(label + "_connect_code=" + code);
                tracker.OnClientConnected();

                server.WriteLine(line, out var writeCode);
                lock (results)
                    results.Add(label + "_write_code=" + writeCode);

                // The read returning nothing is the client's own close: the event duty 3 is about.
                server.ReadLine(out var readCode);
                tracker.OnClientDisconnected();
                lock (results)
                    results.Add(label + "_peer_left_read_code=" + readCode);

                server.Disconnect(out var disconnectCode);
                tracker.OnDisconnectCalled();
                lock (results)
                    results.Add(label + "_disconnect_code=" + disconnectCode);
            }
            catch (Exception ex)
            {
                lock (results)
                    results.Add(label + "_server_threw=" + ex.GetType().Name);
            }
        });

        thread.IsBackground = true;
        thread.Start();
        return thread;
    }

    /// One fresh instance per open shape, so an access-check answer cannot be confused with the
    /// instance-cap answer (V-1 §2-B class 1 and class 5 both arrive as "the open failed", and only
    /// isolation separates them). The descriptor is read back off each object, because "what we
    /// assembled" and "what the object carries" are two different claims and only the second one is
    /// what an access check reads.
    public static IReadOnlyList<string> RunAclSurvey(string pipeName, string logonSid)
    {
        var lines = new List<string>();
        var index = 0;
        foreach (var (name, access) in PipeServerFactory.ClientProbeShapes())
        {
            index++;
            var surveyName = pipeName + "-acl" + index;
            var creation = PipeServerFactory.Create(surveyName, PipeAclCompiler.MinimalSpec(logonSid));
            if (!creation.Succeeded)
            {
                lines.Add("acl_survey_" + name + "=create_failed code=" + (creation.Call?.Code?.ToString() ?? "none"));
                continue;
            }

            using var handle = creation.Server!;
            var readBack = PipeServerFactory.ReadBackAces(handle.Handle) + " sddl=" + PipeServerFactory.ReadBackDescriptor(handle.Handle, true);
            var opened = RawPipeClient.Open(surveyName, access);
            lines.Add("acl_survey_" + name + "_open_code=" + opened.Code);
            lines.Add("acl_survey_" + name + "_read_back=" + readBack);
            opened.Handle?.Dispose();
        }

        return lines;
    }

    /// The control arm registered as §8 item 10 / §4.2: the **same object, the same requested
    /// attributes, and no security descriptor at all**, which is what separates "this project's
    /// descriptor refuses the client" from "something above the descriptor refuses the client". Until
    /// P3-S-4a <c>PipeServerFactory.CreateWithoutSecurity</c> had no caller at all, which made the
    /// control undone rather than unrecorded. Probe face only: <c>Serve</c> above never builds a server
    /// without a descriptor, and the gate asserts that split.
    public static IReadOnlyList<string> RunDefaultSecurityControl(string pipeName)
    {
        var lines = new List<string>();
        var controlName = pipeName + "-default";
        var creation = PipeServerFactory.CreateWithoutSecurity(controlName);
        if (!creation.Succeeded)
        {
            lines.Add("control_default_sd=create_failed code=" + (creation.Call?.Code?.ToString() ?? "none"));
            return lines;
        }

        using var server = creation.Server!;
        lines.Add("control_default_sd_read_back=" + PipeServerFactory.ReadBackAces(server.Handle) +
            " sddl=" + PipeServerFactory.ReadBackDescriptor(server.Handle, true));

        // The same five requests as the explicit arm, one fresh object each is not possible here (one
        // instance, and a client never attaches), so the shapes are recorded against this one object and
        // the row prefix keeps them out of the explicit-DACL numbers.
        foreach (var (name, access) in PipeServerFactory.ClientProbeShapes())
        {
            var opened = RawPipeClient.Open(controlName, access);
            lines.Add("control_default_sd_" + name + "_open_code=" + opened.Code);
            opened.Handle?.Dispose();
        }

        return lines;
    }

    /// The attribution face, and the reason the seat's conclusion changed: it holds the descriptor fixed
    /// and varies one thing per arm — the subject the client-facing entry names, the mask that entry
    /// carries, the request the client makes, and whether the descriptor was delivered at create time or
    /// written after. Bounded by construction: one instance per arm, no <c>ConnectNamedPipe</c> wait, no
    /// blocking read, no device, no prompt, no serve loop.
    public static int RunDaclProbe(string[] args)
    {
        var pipeName = (ValueFor(args, "--pipe-name") ?? PipeSeam.DefaultPipeName) + "-exp";
        var rows = DaclExperiment.Run(pipeName, out var failures);
        foreach (var row in rows)
            Console.Out.WriteLine(row);

        Console.Out.WriteLine("exp_failures=" + failures);

        // The shape the serve path would build, printed next to the rows that measured it. Compiled here
        // rather than passed in, and refused rather than thrown: a token with no logon SID to bind is the
        // hard stop the compiler already names, and a diagnostic face must not crash on it.
        try
        {
            Console.Out.WriteLine("exp_shipped_dacl_shape=" + PipeAclCompiler.Compile(
                PipeAclCompiler.MinimalSpec(TokenFacts.Read().LogonSid)).Sddl);
        }
        catch (PipeAclRejectedException rejected)
        {
            Console.Out.WriteLine("exp_shipped_dacl_shape=acl_refused " + rejected.Word);
        }

        // Every row above is one non-elevated token talking to an object its own process created. The
        // cross-integrity half of the question is not in this face and must not be read out of it.
        Console.Out.WriteLine("exp_cross_integrity_effect_not_verified=true");
        return failures == 0 ? ExitOk : ExitDaclProbeFailed;
    }

    /// <summary>
    /// The sample path's source. Without <c>--tree-walk</c> it is the honest "never tried" word; with
    /// it, the library is read **CPU-only**, because the host consumes exactly one channel —
    /// <c>cpu/power/0/0</c>, the CPU package power — and every other hardware class only adds group
    /// construction and kernel calls to a pass that must finish inside a tick budget. The full
    /// enumeration this build measured at over 75 seconds is reachable only through
    /// <see cref="RunLhmTreeDiagnostic"/>, which is not this method.
    /// </summary>
    private static IReadingSource BuildSource(string[] args, LhmDiagnostics diagnostics)
    {
        if (!HasFlag(args, "--tree-walk"))
            return new NeverTriedSource();

        var probe = Ring0DeviceProbe.TryOpen();
        var presence = DriverPresenceProbe.Read();
        return new LhmTreeWalker(
            new LhmComputerBackend(allHardwareClasses: false, heatSources: true),
            // `Installed`, not `ImpliesNotInstalled`: the latter is false only for both-absent and
            // null everywhere else, so passing it here made the classifier's `live` cell unreachable
            // on a machine that actually has the driver.
            DriverPresenceProbe.Installed(presence),
            probe.Outcome == Ring0ProbeWords.ChannelOpen,
            diagnostics: diagnostics);
    }

    /// <summary>
    /// The explicit diagnostic face for the tree itself. It builds no pipe, starts no pump and is never
    /// reachable from <c>serve</c>: the all-hardware enumeration is passed here by the operator's own
    /// flag (<c>lhm-tree --all-hardware</c>), because that is the shape that parked the forensic run and
    /// it must not sit anywhere near the sample path. Every line speaks stable ids, value state and unit
    /// words only — no path or account. With <c>--heat-sources</c>, the diagnostic also prints the
    /// display name attached to the heat-source candidate so an operator can bind the correct GPU
    /// when multiple adapters are present. The periodic protocol keeps this metadata in its separate
    /// one-time catalogue frame.
    /// </summary>
    public static int RunLhmTreeDiagnostic(string[] args)
    {
        var allHardware = HasFlag(args, "--all-hardware");
        var heatSources = HasFlag(args, "--heat-sources");
        using var diagnostics = new LhmDiagnostics(Console.Error, ValueFor(args, "--log-file"));
        var view = TokenFacts.Read();
        Console.Out.WriteLine("elevated=" + (view.IsElevated?.ToString() ?? "not_read") +
            " all_hardware=" + allHardware + " heat_sources=" + heatSources);

        using var walker = new LhmTreeWalker(
            new LhmComputerBackend(allHardware, heatSources),
            driverInstalled: null,
            driverLoaded: null,
            LhmTreeWalker.DefaultOpenDeadlineMs,
            LhmTreeWalker.DefaultUpdateDeadlineMs,
            diagnostics);

        var sensors = walker.EnumerateForDiagnostics(out var stage, out var elapsedMs);
        Console.Out.WriteLine(
            "stage=" + stage + " elapsed_ms=" + elapsedMs.ToString(CultureInfo.InvariantCulture) +
            " sensors=" + sensors.Count.ToString(CultureInfo.InvariantCulture));

        foreach (var sensor in sensors)
        {
            var line = "id=" + sensor.Id +
                " validity=" + (sensor.Value.HasValue ? ValidityWords.Measured : ValidityWords.NodeNoValue) +
                " unit=" + sensor.Unit;
            if (sensor.Value.HasValue)
                line += " value=" + sensor.Value.Value.ToString(CultureInfo.InvariantCulture);
            if (heatSources && sensor.Id.StartsWith("heat/", StringComparison.Ordinal) &&
                sensor.DisplayName is { } displayName)
                line += " name=" + displayName;
            if (heatSources && sensor.PhysicalDeviceId is { } physicalDevice)
                line += " physical_device_id=" + physicalDevice;
            Console.Out.WriteLine(line);
        }

        return stage == LhmStageWords.Harvest ? ExitOk : ExitRefused;
    }

    /// Accept a positive cadence the pump and reply loop can both pass to Wait. The caller reports
    /// a refusal before constructing the pump or accepting a client.
    internal static bool TryParseTick(string[] args, out long tickMs)
    {
        var text = ValueFor(args, "--tick-ms");
        return long.TryParse(text, NumberStyles.Integer, CultureInfo.InvariantCulture, out tickMs) &&
            tickMs is > 0 and <= SamplePump.MaximumTickMs;
    }

    private static int ParseRound(string? text, int fallback) =>
        int.TryParse(text, out var parsed) && parsed > 0 ? parsed : fallback;
}
