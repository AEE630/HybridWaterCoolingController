using System;
using System.Collections.Generic;
using System.Linq;
using System.Reflection;
using System.Text;
using System.Text.Json;
using System.Threading;
using SidecarLhm.Elevation;
using SidecarLhm.Protocol;
using SidecarLhm.Runtime;
using SidecarLhm.Sampling;
using SidecarLhm.Transport;

namespace SidecarLhm.Tests;

/// <summary>
/// This project's own gate. It is not wired into any existing repository gate and it is not a unit
/// test framework — none is obtainable offline here (`xunit` fails NU1100 with sources cleared), so
/// the runner is a dozen lines of counting and the entry point is `dotnet run -- selftest`.
///
/// Every case is deterministic, touches no hardware and no network, and stays runnable on a machine
/// where the ring0 driver is not there. The P3-S-3 cases keep that rule: they call the pure halves of
/// the elevation, token, DACL and lifecycle code, and the one self-restart path they reach is the one
/// that refuses before touching <c>ShellExecuteExW</c>.
///
/// One exception, added by P3-S-4c on purpose: <c>C50</c> creates a real named-pipe object and opens a
/// real client end against it, because the question it answers ("can this project's own client connect
/// to this project's own descriptor") is only answerable by the access check that runs on an object. It
/// is bounded the way the probe face is — no device, no network, no prompt, no serve loop, no
/// <c>ConnectNamedPipe</c> wait, and an early return at the first refusal so the red path cannot block.
/// On a non-windows runtime it reports itself as unanswerable rather than passing quietly.
/// </summary>
public static class SelfTests
{
    /// The seven `source.status` words, transcribed by hand from
    /// `crates/bypass-gui/src/source_state.rs::SourceStatus::as_str` at HEAD 834a33a. This copy is what the encoder's
    /// table is checked against and it is kept separate on purpose: if either side drifts, C07 goes
    /// red instead of the two drifting together unnoticed. Since P3-CLOSE-A the **live** declaration is
    /// read off disk too (see <see cref="ReadRustSpellingMirror"/>), so this copy is now a second
    /// witness rather than the only one — which is what stops it becoming a fourth spelling.
    private static readonly string[] RustStatusWords =
    {
        "live", "transport", "hardware_absent", "ring0_channel_missing",
        "driver_missing", "not_permitted", "never_tried",
    };

    /// The `source.detail` set has **no hand-transcribed copy in this file any more.** Until
    /// P3-CLOSE-A it did, and that copy is exactly how the 2026-10-18 drift survived a full gate run:
    /// it said seven while `crates/bypass-pipe/src/words.rs::DETAIL_WORDS` and
    /// `crates/bypass-gui/src/source_state.rs::SourceDetail::as_str` both said nine. C08 now parses both Rust
    /// declarations from disk and compares symmetric differences, so the comparison cannot be satisfied
    /// by a stale mirror and "one side widened a word while the other did not" goes red.

    /// The Rust banned-substring table has **no hand-transcribed copy in this file any more.**
    /// Until 2026-10-20 C09 held one (`RustMockBannedTable`, 15 words) plus the wider table's additions
    /// (`RustWireTableAdditions`, 7 words), and compared each against the same words typed into
    /// `Vocabulary.cs::BannedSubstrings` — four of that case's five assertions were the same sentence
    /// twice, and no code anywhere read the Rust file. That is how the copy survived at 22 tokens across
    /// round 5, which re-derived the Rust wide table down to 19. rev2 was rebuilt without `mock.rs`
    /// (release compiles no mock, ruling D3/D12), so the live source is now the single 19-word
    /// `for banned in [ … ]` table in `crates/bypass-gui/src/serial_link.rs`. C09 parses it off disk
    /// (see <see cref="ReadRustBannedMirror"/>) and demands set equality, so a stale mirror cannot
    /// satisfy it and a word added, removed or renamed on either side goes red.

    public sealed class Report
    {
        public int Cases;
        public int PassedCases;
        public int FailedCases;
        public int Assertions;
        public int FailedAssertions;
        public readonly List<string> Failures = new();

        public string Summary()
        {
            var sb = new StringBuilder();
            sb.AppendLine(
                $"SELFTEST cases={Cases} passed={PassedCases} failed={FailedCases} " +
                $"assertions={Assertions} failed_assertions={FailedAssertions}");
            foreach (var f in Failures)
                sb.AppendLine("  FAIL " + f);
            return sb.ToString();
        }
    }

    public static Report Run()
    {
        var report = new Report();
        var cases = new List<(string Name, Action<Assert> Body)>
        {
            ("C01_state1_measured_roundtrip", C01),
            ("C02_state2_zero_is_a_measurement_roundtrip", C02),
            ("C03_state3_absent_node_roundtrip", C03),
            ("C04_state4_unreachable_roundtrip", C04),
            ("C05_hello_carries_the_triple", C05),
            ("C06_no_producer_is_not_the_same_as_false", C06),
            ("C07_status_words_match_the_rust_table_one_to_one", C07),
            ("C08_detail_words_match_the_rust_table_one_to_one", C08),
            ("C09_banned_table_is_read_in_from_serial_link_rs", C09),
            ("C10_every_pinned_word_passes_the_banned_scan", C10),
            ("C11_zero_and_absent_are_never_the_same_line", C11),
            ("C12_json_null_in_a_reading_slot_is_refused", C12),
            ("C13_free_text_never_rides_a_periodic_frame", C13),
            ("C14_diagnostic_slot_emits_each_id_once", C14),
            ("C15_undetermined_read_cannot_become_a_frame", C15),
            ("C16_classifier_cells_are_exactly_the_documented_ones", C16),
            ("C17_cadence_self_reports_and_omits_the_first_interval", C17),
            ("C18_non_live_sample_cannot_carry_readings", C18),
            ("C19_measured_requires_the_update_bit", C19),
            ("C20_library_enum_names_survive_the_id_scheme", C20),
            ("C21_inbound_periodic_line_is_rescanned", C21),
            ("C22_duplicate_key_is_refused", C22),
            ("C23_unknown_msg_is_refused", C23),
            ("C24_lib_version_is_a_runtime_fact_not_the_evidence_version", C24),
            ("C25_bye_roundtrip_and_clean_close_is_not_a_failure", C25),
            ("C26_pipe_name_and_path_are_different_surfaces", C26),

            // P3-S-3: the cases the code P3-S-2 landed had before it. None of these existed when that
            // seat delivered, and each one is written so that the judgment it names can flip verdict —
            // the mutation proofs are in scratch/plan/p3-s2-sidecar-elevation-2026-10-17.md §6.
            // Same discipline as above: pure functions only, no device open, no pipe object, no prompt.
            ("C27_the_gate_gives_three_branches_three_exits", C27),
            ("C28_the_non_interactive_branch_cannot_reach_a_prompt", C28),
            ("C29_1223_is_intent_and_5_is_not_a_verdict", C29),
            ("C30_no_code_5_construction_point_says_not_permitted", C30),
            ("C31_the_dacl_refuses_world_write_and_tells_read_from_write", C31),
            ("C32_first_pipe_instance_and_the_aliased_bit", C32),
            ("C33_four_causes_of_a_closed_session_stay_four_words", C33),
            ("C34_the_call_site_is_half_the_key", C34),
            ("C35_the_tracker_ends_a_connection_on_the_pipe", C35),
            ("C36_the_handshake_pairs_every_value_with_its_basis", C36),
            ("C37_p3_s2_word_tables_pass_the_rust_banned_table", C37),
            ("C38_the_probe_shapes_name_the_two_open_experiments", C38),
            ("C39_token_facts_are_facts_and_not_verdicts", C39),
            ("C40_the_code_table_is_numbers_and_183_is_unmapped", C40),

            // P3-S-4a: one case per registered sidecar defect, written before the fix it gates.
            // Each of these is red on HEAD 86a4d02; the red/green counts are in
            // scratch/plan/p3-s4a-sidecar-defects-2026-10-17.md §2.
            ("C41_the_access_check_probe_answers_instead_of_throwing", C41),
            ("C42_the_permission_word_guard_is_wired_to_the_construction_point", C42),
            ("C43_the_elevation_call_code_is_not_replaced_on_the_way_out", C43),
            ("C44_the_tracker_counts_attachments_so_the_cap_isreachable", C44),
            ("C45_the_self_path_event_has_an_exit_of_its_own", C45),
            ("C46_the_identity_claim_is_pinned_on_both_sides_of_the_codec", C46),
            ("C47_the_acl_comments_state_the_mask_the_object_carried", C47),
            ("C48_the_default_security_control_arm_has_a_path", C48),
            ("C49_the_handover_interfaces_say_what_this_build_can_say", C49),

            // P3-S-4c: the case that asks the three earlier seats never asked of a real object — can a
            // client of this same process and this same token open, write and read the pipe this
            // project's own compiled descriptor describes. It is red on the shipped mask and the red is
            // the measurement, not a fixture: scratch/plan/p3-s4c-sidecar-pipe-dacl-2026-10-18.md §1.
            ("C50_this_projects_own_client_can_connect_and_use_the_pipe", C50),
            ("C51_the_granted_mask_covers_the_request_the_project_publishes", C51),

            // P3-S-4b: the driver plane after the move to LibreHardwareMonitorLib 0.9.6. Two cells now
            // have a real producer (the registry boolean and the installed-image version), the third
            // still has none because reading it would mean loading a driver module, and the library
            // version stopped being judged against a literal. Red/green counts:
            // scratch/plan/p3-s4b-sidecar-096-2026-10-18.md §4/§5.
            ("C52_the_driver_version_cell_has_a_real_producer", C52),
            ("C53_isloaded_has_no_read_only_producer_and_nothing_loads_the_module", C53),
            ("C54_the_new_cell_borrowed_no_machine_word_and_inserted_no_key", C54),

            // P3-CLOSE-A: the detail table widened to the nine words `source_state.rs`/`words.rs` already spell,
            // plus the per-row producer account. P3-CLOSE-A could say "this project can produce neither
            // new row"; P3-CLOSE-D's ownership ruling moved `elevation_required` onto the 740 cell, so the
            // label now says what the case actually checks — the account is read off the shipped mapping
            // each run, and the case goes red when a seat wires a word without updating it. C07/C08 became
            // read-in comparisons the same day; the red/green counts are in
            // scratch/plan/p3-close-a-sidecar-words-2026-10-18.md and
            // scratch/plan/p3-close-d-740-ownership-2026-10-18.md.
            ("C55_the_two_new_detail_rows_are_sayable_and_the_producer_account_is_read_not_remembered", C55),

            // P3-86: the two code-5 refusal words are owned by their **sites**, and both ends' tables are
            // re-read from disk each run to prove the ownership stays where the 2026-10-18 ruling put it
            // — plus the exit-code-67 audit: reachable only through the guarded elevation attempt, so its
            // shape is pinned instead of the path deleted. Red/green and mutation counts:
            // scratch/plan/p3-86-elevation-site-2026-10-18.md §2/§3/§4.
            ("C56_the_two_code_5_words_are_owned_by_their_sites_on_both_ends", C56),
            ("C57_exit_67_has_one_route_and_the_tests_now_name_its_number", C57),

            // The serve loop's read is no longer on its reply thread. C58 drives the shipped
            // EmitConnection sequence with a source that never returns; C59 drives it with one
            // completed reading and pins the exact staleness bound and the honest word after it.
            ("C58_a_hung_read_never_stops_the_handshake_or_the_tick", C58),
            ("C59_a_completed_reading_is_served_until_the_documented_staleness_bound", C59),

            // The stage that parked the forensic run: C60 drives a bounded CPU-only pass whose shape
            // and channel are read off the host's own Rust declarations; C61 pins both deadlines and
            // the one-in-flight rule; C62 proves a late pass can still become live, once; C63 pins the
            // operator's [lhm] log prefix and its idle throttle.
            ("C60_a_bounded_cpu_pass_emits_the_host_live_contract", C60),
            ("C61_open_and_update_deadlines_keep_the_honest_no_reading_line", C61),
            ("C62_a_slow_pass_that_finishes_becomes_live_exactly_once", C62),
            ("C63_the_operator_log_is_prefixed_and_idle_throttled", C63),
            ("C64_a_sample_follows_hello_while_the_close_watcher_runs", C64),

            // R-A7: the cadence used to be read by a throw, and `Main` catches nothing — so a missing
            // or non-positive `--tick-ms` left with a runtime exit number outside this project's table
            // and unwound past the `using` that owns the pipe. C65 pins the refusal code, the word, and
            // the released instance (the name is reusable afterwards).
            ("C65_a_missing_tick_is_a_refusal_that_releases_the_instance", C65),
        };

        foreach (var (name, body) in cases)
        {
            report.Cases++;
            var a = new Assert(name, report);
            try
            {
                body(a);
            }
            catch (Exception ex)
            {
                // An assertion that could not even be evaluated is a red case, not a crashed gate.
                a.Threw(ex.GetType().Name);
            }

            if (a.LocalFailures == 0) report.PassedCases++;
            else report.FailedCases++;
        }

        return report;
    }

    // ------------------------------------------------------------------ four states, one case each

    private static void C01(Assert a)
    {
        var frame = LiveSample(ChannelReading.Measured("cpu/power/0/0", 12.5, UnitWords.Watt, 7));
        var line = FrameCodec.Encode(frame);
        a.True(line.Contains("\"validity\":\"measured\""), "measured word written");
        a.True(line.Contains("\"from_update_seq\":7"), "the came-from-a-successful-update bit is present");
        a.False(line.Contains("null"), "state 1 renders no JSON null");

        var decoded = a.Decode(line);
        var sample = a.AsSample(decoded);
        a.Equal(1, sample.Channels.Count, "one channel");
        a.Equal(ValidityWords.Measured, sample.Channels[0].Validity, "validity survived");
        a.True(sample.Channels[0].TryGetValue(out var v), "a measured reading yields a number");
        a.Equal(12.5, v, "the number survived");
        a.Equal(7L, sample.Channels[0].FromUpdateSeq!, "update bit survived");
        a.Equal(line, FrameCodec.Encode(decoded.Frame!), "re-encoding is byte-identical");
    }

    private static void C02(Assert a)
    {
        var line = FrameCodec.Encode(LiveSample(ChannelReading.Measured("cpu/power/0/0", 0.0, UnitWords.Watt, 3)));
        a.True(line.Contains("\"value\":0"), "a measured zero is on the line as a number");
        a.True(line.Contains("\"from_update_seq\":3"), "and it still carries the update bit");

        var sample = a.AsSample(a.Decode(line));
        a.True(sample.Channels[0].TryGetValue(out var v), "zero is reachable as a value");
        a.Equal(0.0, v, "zero survived as a measurement of zero");
        a.Equal(ValidityWords.Measured, sample.Channels[0].Validity, "zero is not re-labelled as an absence");
    }

    private static void C03(Assert a)
    {
        var frame = LiveSample(ChannelReading.NodeNoValue("cpu/voltage/0/1"), new[] { "cpu/power/0/2" });
        var line = FrameCodec.Encode(frame);
        a.False(line.Contains("\"value\""), "state 3 writes no value key for the silent node");
        a.True(line.Contains("\"validity\":\"node_no_value\""), "the present-but-silent node names its own state");
        a.True(line.Contains("\"absent_channels\":[\"cpu/power/0/2\"]"), "the missing node is only an id in the absent list");

        var sample = a.AsSample(a.Decode(line));
        a.Equal(1, sample.Channels.Count, "one node existed");
        a.Equal(1, sample.AbsentChannels.Count, "one node was absent");
        a.True(sample.IsNodeAbsent("cpu/power/0/2"), "absent survives as absent");
        a.False(sample.Channels[0].TryGetValue(out var v), "a silent node gives no number");
        a.True(double.IsNaN(v), "and the failed read hands back NaN, never a default 0");
    }

    private static void C04(Assert a)
    {
        // State 4 is a transport or permission fact, so it is an error frame: the reply a peer would
        // otherwise read as "a round happened" is simply not sent.
        var error = new ErrorFrame(9, StatusWords.NotPermitted, DetailWords.OpenRefused, 5, CodeSpaceWords.Win32, "9-5");
        var line = FrameCodec.Encode(error);
        a.False(line.Contains("channels"), "state 4 carries no reading array");
        a.Equal(CodeSpaceWords.Win32, FieldOf(line, "code_space"), "code space is named");

        var decoded = a.AsError(a.Decode(line));
        a.Equal(StatusWords.NotPermitted, decoded.Status, "status survived");
        a.Equal(DetailWords.OpenRefused, decoded.Detail, "detail survived");
        a.Equal(5, decoded.Code, "the Win32 code survived as an integer");
        a.Equal("9-5", decoded.DiagId!, "the free-text pointer survived");

        var busy = new ErrorFrame(10, StatusWords.Transport, DetailWords.PeerBusy, 231, CodeSpaceWords.Win32, null);
        a.Equal(DetailWords.PeerBusy, a.AsError(a.Decode(FrameCodec.Encode(busy))).Detail, "busy stays distinct from refused");

        var died = new ErrorFrame(11, StatusWords.Transport, DetailWords.PeerDied, 109, CodeSpaceWords.Win32, null);
        a.Equal(DetailWords.PeerDied, a.AsError(a.Decode(FrameCodec.Encode(died))).Detail, "died stays distinct from busy");

        var dismissed = new ErrorFrame(12, StatusWords.NotPermitted, DetailWords.PromptDismissed, 1223, CodeSpaceWords.Win32, null);
        a.Equal(DetailWords.PromptDismissed, a.AsError(a.Decode(FrameCodec.Encode(dismissed))).Detail, "operator intent stays a word of its own (ruling 8.1 item 3)");
    }

    // ------------------------------------------------------------------ handshake

    private static void C05(Assert a)
    {
        var hello = TestHello(
            SelfReport.Asserted(true, DriverSelfReport.RegistryBasis, "PawnIo.IsInstalled"),
            SelfReport.Asserted(false, DriverSelfReport.ProcessHandleBasis, "PawnIo.IsLoaded"));
        var line = FrameCodec.Encode(hello);

        foreach (var key in new[] { "msg", "proto_gen", "lib_version", "lib_version_basis", "driver_installed", "driver_loaded", "identity" })
            a.True(line.Contains("\"" + key + "\""), "handshake field present: " + key);
        a.True(Count(line, "\"self_report\":true") == 2, "both driver values are marked as self-report");
        a.True(line.Contains("\"basis\":\"registry\""), "the registry value names its basis");
        a.True(line.Contains("\"basis\":\"process_handle\""), "the handle value names its basis");
        a.Equal(IdentityWords.Unverified, FieldOf(line, "identity"), "a connected peer is still an unverified peer");

        var decoded = (HelloFrame)a.Decode(line).Frame!;
        a.Equal(hello.ProtoGen, decoded.ProtoGen, "generation survived");
        a.Equal(hello.LibVersion, decoded.LibVersion, "library version survived");
        a.Equal(hello.DriverInstalled.State, decoded.DriverInstalled.State, "installed self-report survived");
        a.Equal(hello.DriverLoaded.State, decoded.DriverLoaded.State, "loaded self-report survived");
        a.Equal(false, decoded.DriverLoaded.Value!, "a reported false is a reported false, not an absent fact");
    }

    private static void C06(Assert a)
    {
        var hello = TestHello(
            SelfReport.NoProducer(DriverSelfReport.RegistryBasis, "PawnIo.IsInstalled"),
            SelfReport.NoProducer(DriverSelfReport.ProcessHandleBasis, "PawnIo.IsLoaded"));
        var line = FrameCodec.Encode(hello);
        a.False(line.Contains("\"value\""), "no_producer writes no boolean: a build with no producer must not read as 'driver absent'");
        a.True(line.Contains("\"state\":\"no_producer\""), "the missing fact is named as a missing fact");

        var decoded = (HelloFrame)a.Decode(line).Frame!;
        a.Equal(SelfReportStateWords.NoProducer, decoded.DriverInstalled.State, "installed state survived");
        a.True(!decoded.DriverInstalled.Value.HasValue, "installed value stays absent rather than becoming false");

        a.Throws(() => FrameCodec.Encode(TestHello(
            SelfReport.NoProducer("registry", "PawnIo.IsInstalled") with { Value = true },
            SelfReport.Asserted(true, "process_handle", "PawnIo.IsLoaded"))), "no_producer carrying a value is refused");

        a.Throws(() => FrameCodec.Encode(TestHello(
            SelfReport.Asserted(true, "registry", "PawnIo.IsInstalled"),
            new SelfReport(SelfReportStateWords.SelfReported, null, "process_handle", "PawnIo.IsLoaded"))), "self_reported without a value is refused");
    }

    /// The library version cell, judged as a fact rather than as a number.
    ///
    /// What P3-S-1 left here was `NotEqual("0.9.6", …)`, written when the build really was 0.9.4. That
    /// form has two measured problems, and P3-S-4b keeps both on the record instead of editing them out:
    /// it is a literal, so it silently means "not one specific string", and — the part that matters —
    /// **it did not even turn red when this project moved to 0.9.6**, because the loaded file reports
    /// `0.9.6.0` and a literal `0.9.6` is a different string (`scratch/p3_s4b_bump_red.txt`: the version
    /// bump turned C36 and C49 red and left C24 green). A guard that cannot see the event it names is
    /// worse than no guard, because it is cited as evidence later.
    ///
    /// So the judgment is now: the value equals an **independent re-read of the same file**, and it is
    /// the version **this project's own reference line asks for**, read out of `sidecar-lhm.csproj`. Both
    /// sides of that comparison are runtime facts; neither is typed into this file. Which build a machine
    /// actually loads therefore stays a fact, and a drift between the reference and the loaded file —
    /// someone repoints the package, or the wrong asset is copied next to the binary — is what turns red.
    private static void C24(Assert a)
    {
        var fromRuntime = LibraryIdentity.ForLoadedLib();
        var loadedAssembly = LibraryIdentity.LoadedLibAssembly();
        var directly = System.Diagnostics.FileVersionInfo
            .GetVersionInfo(loadedAssembly.Location).FileVersion;

        a.True(!string.IsNullOrEmpty(fromRuntime.LibVersion), "a version fact was produced");
        a.Equal(directly!, fromRuntime.LibVersion, "the handshake value equals the loaded file's own version");
        a.Equal(VersionBasisWords.LoadedAssemblyFileVersion, fromRuntime.Basis, "and it says where it came from");
        a.True(loadedAssembly.Location.Contains("LibreHardwareMonitorLib.dll", StringComparison.Ordinal),
            "and the file it re-read is the library this process resolved, not some other path");

        var referenced = ReferencedPackageVersion();
        a.True(referenced is not null, "the project states which package version it references (sidecar-lhm.csproj)");
        a.True(referenced is not null && SameVersionChain(fromRuntime.LibVersion, referenced),
            $"the loaded library is the referenced one: loaded file says [{fromRuntime.LibVersion}], the reference line says [{referenced}]");

        var hello = Program.BuildHelloFromRuntime();
        a.Equal(fromRuntime.LibVersion, hello.LibVersion, "the emitted line uses the same runtime read, never a literal");

        // And the judgment itself must not have smuggled a number back in: this case body, scanned for a
        // version-shaped string literal, finds none. (P3-S-2 §M19 established the form of this check.)
        var self = ReadSourceText(System.IO.Path.Combine("tests", "SelfTests.cs"));
        a.True(self is not null, "the gate can read its own source");
        if (self is null) return;
        var body = MethodBody(self, "C24");
        a.True(body is not null, "and can find C24's own body to scan");
        if (body is null) return;
        a.Equal(0, System.Text.RegularExpressions.Regex.Matches(body, "\"\\d+\\.\\d+(\\.\\d+)*\"").Count,
            "C24 judges the version only against runtime facts, so no version literal may sit in it");
    }

    /// The `PackageReference` this project actually carries, read as text rather than repeated as a
    /// constant here: a second copy of the number in the gate is exactly what drifts.
    private static string? ReferencedPackageVersion()
    {
        var csproj = ReadSourceText("sidecar-lhm.csproj");
        if (csproj is null) return null;

        var match = System.Text.RegularExpressions.Regex.Match(
            csproj, "Include=\"LibreHardwareMonitorLib\"\\s+Version=\"([^\"]+)\"");
        return match.Success ? match.Groups[1].Value : null;
    }

    /// Two dotted numbers agree when their leading components agree, so `0.9.6` (a package version) and
    /// `0.9.6.0` (the same package's file version) are the same library while `0.9.4.0` is not.
    private static bool SameVersionChain(string loaded, string? referenced)
    {
        var left = loaded.Split('.');
        var right = (referenced ?? string.Empty).Split('.');
        if (left.Length < 3 || right.Length < 3) return false;

        for (var i = 0; i < 3; i++)
            if (!string.Equals(left[i], right[i], StringComparison.Ordinal))
                return false;

        return true;
    }

    /// The source text of one case body, from its declaration to the closing brace at the same indent.
    private static string? MethodBody(string source, string methodName)
    {
        // Git may check out these source-shape fixtures with Windows line endings.
        source = source.Replace("\r\n", "\n", StringComparison.Ordinal);
        var start = source.IndexOf("private static void " + methodName + "(", StringComparison.Ordinal);
        if (start < 0) return null;

        var end = source.IndexOf("\n    }\n", start, StringComparison.Ordinal);
        return end < 0 ? null : source.Substring(start, end - start);
    }

    // ------------------------------------------------------------------ vocabulary alignment

    private static void C07(Assert a)
    {
        SameSet(a, StatusWords.All, RustStatusWords, "source.status");
        a.Throws(() => ReadOutcome.Determined("no_data", Array.Empty<ChannelReading>(), Array.Empty<string>()),
            "the retired word is refused, not kept beside its two successors (ruling 4)");
        a.Throws(() => FrameCodec.Encode(new SampleFrame(1, 1, 1, 1000, "liminal", null,
            new[] { ChannelReading.Measured("cpu/power/0/0", 1, UnitWords.Watt, 1) }, Array.Empty<string>())),
            "an invented status word cannot be encoded");

        // P3-CLOSE-A: the status side of the same read-in guard. The seven words did not move on
        // 2026-10-18 — only the detail set grew — and this is where that stays provable rather than
        // remembered: the live `words.rs::STATUS_WORDS` and `source_state.rs::SourceStatus::as_str` are parsed
        // off disk and compared in both directions against this table and against the hand copy above.
        var m = ReadRustSpellingMirror();
        a.Equal(0, m.Unread.Count, "both Rust files were read from disk: " + string.Join(",", m.Unread));
        if (m.Unread.Count > 0) return;

        a.True(m.StatusWordsRs.Length > 0, "words.rs::STATUS_WORDS was parsed, not defaulted");
        a.True(m.StatusAsStrDto.Length > 0, "source_state.rs::SourceStatus::as_str was parsed, not defaulted");
        a.Equal(m.StatusDeclaredLength, m.StatusWordsRs.Length,
            "the [&str; N] literal in words.rs matches the words under it, so the Rust table itself has not drifted");
        a.Equal(string.Join(",", m.StatusWordsRs), string.Join(",", m.StatusAsStrDto),
            "the two Rust declarations spell the same status set in the same order");
        a.Equal("", SymmetricDifference(StatusWords.All, m.StatusWordsRs),
            "this project's StatusWords ⇔ the live Rust STATUS_WORDS: symmetric difference empty in both directions");
        a.Equal("", SymmetricDifference(RustStatusWords, m.StatusWordsRs),
            "and the hand copy above is still the live set, so it cannot rot into a second spelling");
        a.Equal(7, StatusWords.All.Count, "source.status is still seven words — the 2026-10-18 ruling widened detail only");
    }

    private static void C08(Assert a)
    {
        a.Throws(() => ReadOutcome.Determined(StatusWords.Transport, "cancelled", Array.Empty<ChannelReading>(), Array.Empty<string>()),
            "cancelled is a disproved spelling: it contains the banned token can");
        a.Throws(() => ReadOutcome.Determined(StatusWords.Transport, "unavailable", Array.Empty<ChannelReading>(), Array.Empty<string>()),
            "unavailable is a disproved spelling: it contains the banned token ble");
        a.Throws(() => ReadOutcome.Determined(StatusWords.Transport, "back", Array.Empty<ChannelReading>(), Array.Empty<string>()),
            "back is a disproved spelling: it contains the banned token ack");

        // ---------------------------------------------------------------- read-in comparison
        // The cross-language pin P3-CLOSE-A was dispatched to add. Three sources, two Rust files and
        // this project's own table, compared as symmetric differences in both directions; the two Rust
        // declarations are also compared with each other, because a drift between `words.rs` (the pipe
        // client's transcription) and `source_state.rs` (the owner) is the same defect wearing a different hat.
        var m = ReadRustSpellingMirror();
        a.Equal(0, m.Unread.Count, "both Rust files were read from disk: " + string.Join(",", m.Unread));
        if (m.Unread.Count > 0) return;

        a.True(m.DetailWordsRs.Length > 0, "words.rs::DETAIL_WORDS was parsed, not defaulted");
        a.True(m.DetailAsStrDto.Length > 0, "source_state.rs::SourceDetail::as_str was parsed, not defaulted");
        a.Equal(m.DetailDeclaredLength, m.DetailWordsRs.Length,
            "the [&str; N] literal in words.rs matches the words under it, so the Rust table itself has not drifted");
        a.Equal("", SymmetricDifference(m.DetailWordsRs, m.DetailAsStrDto),
            "words.rs::DETAIL_WORDS ⇔ source_state.rs::SourceDetail::as_str name the same set");
        a.True(m.DetailWordsRs.SequenceEqual(m.DetailAsStrDto),
            "and in the same order, which is the append-only rule both Rust files claim");

        a.Equal("", SymmetricDifference(DetailWords.All, m.DetailWordsRs),
            "this project's DetailWords ⇔ the live Rust DETAIL_WORDS: symmetric difference empty in both directions");
        a.Equal("", SymmetricDifference(DetailWords.All, m.DetailAsStrDto),
            "the same against the owner, source_state.rs::SourceDetail::as_str");
        a.Equal(m.DetailWordsRs.Length, DetailWords.All.Count,
            "same word count, so a rename cannot hide as an extra row");

        // The shape of the widening, not just its outcome: the nine rows are the seven this project has
        // always had with the two new ones **appended**, so no existing row moved.
        a.Equal(9, DetailWords.All.Count, "source.detail is nine on both ends as of 2026-10-18");
        a.Equal(
            string.Join(",", DetailWords.OriginalSeven.Concat(DetailWords.RowsAddedByThe2026_10_18Ruling)),
            string.Join(",", DetailWords.All),
            "All is exactly the seven original rows plus the two appended ones, in that order");
        a.Equal(string.Join(",", m.DetailWordsRs), string.Join(",", DetailWords.All),
            "and that order is the Rust declaration order, word for word");

        // ---------------------------------------------------------------- the scan is not idle
        // Same move as the node suite's §13.9c: feed the comparison a deliberately short mirror and
        // require it to name the dropped word. Without this, a guard that silently compared nothing
        // would stay green forever.
        a.Equal("this side lacks:connect_timed_out,this side lacks:elevation_required",
            SymmetricDifference(DetailWords.OriginalSeven, m.DetailWordsRs),
            "a table that dropped the two new rows is reported by name, which is the red this seat was dispatched to make impossible");
        a.Equal("this side lacks:peer_absent",
            SymmetricDifference(DetailWords.All.Skip(1).ToArray(), m.DetailWordsRs),
            "a dropped first row is named too, so the guard is not tuned to one end of the table");
        a.Equal("this side extra:made_up_word",
            SymmetricDifference(DetailWords.All.Append("made_up_word").ToArray(), m.DetailWordsRs),
            "and a third invented word is named, which is what forbids this seat's own mandate from being exceeded silently");
    }

    /// C09 was four tautologies and a claim: both sides of every comparison below used to be words typed
    /// into this repository — the case's left side came out of `Vocabulary.cs`, its right side was a copy
    /// of the same list, and the Rust file that owns the table was only ever mentioned in a comment. It
    /// became a read-in gate on 2026-10-20, and rev2 forces one deliberate change of shape: release
    /// compiles no mock (ruling D3/D12), so there is no `mock.rs` and no second, narrower table to nest
    /// inside a wider one. The single live table is the 19-word payload gate in
    /// `crates/bypass-gui/src/serial_link.rs`, declared inside
    /// `a_held_write_answers_with_the_rule_that_holds_it_not_with_a_silent_no_op`. With one table the
    /// old containment band collapses to **set equality**: every token this side bans is in the parsed
    /// table and every token in that table is banned here, so adding, removing or renaming a word on
    /// either side is red. No count in this case is typed by hand: the case ends by scanning C09's and
    /// C37's own bodies for a hand-typed width (the form P3-S-2 §M19 established) and by forbidding the
    /// Rust-named hand copy from coming back into either file.
    private static void C09(Assert a)
    {
        var m = ReadRustBannedMirror();
        a.Equal(0, m.Unread.Count, "the Rust gate's file was read from disk: " + string.Join(",", m.Unread));
        if (m.Unread.Count > 0) return;

        // The read itself, guarded: an array the extractor could not parse must show up as a missing
        // table rather than as a smaller comparison that still passes.
        a.Equal(m.Anchors, m.Tables.Count,
            $"every `for banned in [` anchor in serial_link.rs became a table ({m.Anchors} anchors, {m.Tables.Count} parsed), so nothing hid from the comparison");
        a.Equal(1, m.Tables.Count,
            "rev2 declares exactly one banned table — the old mock.rs pair is gone and its two scopes are " +
            "the single payload gate now; found " + m.Tables.Count + ": " +
            string.Join(" / ", m.Tables.Select(t => t.Fn + "=" + t.Words.Length)));
        if (m.Tables.Count != 1) return;

        var rust = m.Tables[0].Words;
        a.True(rust.Length > 0, "the Rust table is non-empty");
        if (rust.Length == 0) return;
        a.Equal(rust.Length, rust.Distinct().Count(), "the Rust table has no duplicate token");
        a.Equal("a_held_write_answers_with_the_rule_that_holds_it_not_with_a_silent_no_op", m.Tables[0].Fn,
            "the table is the one the held-write refusal gate scans, not some other array that happens to sit in serial_link.rs");

        // The judgment: set equality against this project's live table, as one account string naming every
        // violation, so a red says which side moved and how.
        var account = BannedTableAccount(BannedSubstrings.All, rust, BannedSubstrings.SidecarOnlyAdditions);
        a.Equal("", account,
            $"this side bans {BannedSubstrings.All.Count} tokens and serial_link.rs declares {rust.Length} — the two sets have to be the same set this run");

        // And the account is not a proof by silence: mutations, each one fed to the same function the real
        // data went through. serial_link.rs is **never** written here — the first mutation is an in-memory
        // rename of one of its tokens, which is what makes the read-in observable rather than assumed.
        var renamed = RenameRustToken(m.Source, "rssi");
        var mutated = ParseRustBannedTables(renamed, m.Label);
        a.True(mutated.Unread.Count == 0 && mutated.Tables.Count == m.Tables.Count,
            "the in-memory rename still parses as the same one table, so the mutation tests the comparison and not the parser");
        if (mutated.Unread.Count > 0 || mutated.Tables.Count != 1) return;
        a.Equal("bans-without-a-rust-counterpart:rssi;rust-bans-a-word-this-side-allows:rssi_retired_by_this_mutation",
            BannedTableAccount(BannedSubstrings.All, mutated.Tables[0].Words, BannedSubstrings.SidecarOnlyAdditions),
            "rename one Rust token and both directions are named: this side still bans rssi, the mutated gate bans a word this side allows");

        // The other direction: a scan table that quietly drops one word the Rust gate refuses. The account
        // has to name the dropped word, which is what proves the Rust side is read and not remembered.
        var looser = BannedSubstrings.All.Where(w => w != rust[0]).ToArray();
        a.True(looser.Length == BannedSubstrings.All.Count - 1,
            $"the mutation really removed one token ({rust[0]}) rather than renaming the whole table");
        a.Equal("rust-bans-a-word-this-side-allows:" + rust[0],
            BannedTableAccount(looser, rust, BannedSubstrings.SidecarOnlyAdditions),
            $"a scan table that dropped a Rust token is reported by that word ({rust[0]}), so the Rust side has teeth");

        var invented = BannedSubstrings.All.Append("made_up_ban").ToArray();
        a.Equal("bans-without-a-rust-counterpart:made_up_ban",
            BannedTableAccount(invented, rust, BannedSubstrings.SidecarOnlyAdditions),
            "and a token this side adds to its own table that the Rust table cannot name is red while it stays unfiled — that is the second red this seat was dispatched to make impossible");

        var unexplained = new Dictionary<string, string>(BannedSubstrings.SidecarOnlyAdditions) { ["made_up_ban"] = "" };
        a.Equal("addition-without-a-reason:made_up_ban",
            BannedTableAccount(invented, rust, unexplained),
            "filing the same token as a sidecar-only addition with a blank reason moves the red to the missing reason, so the reason is what the escape hatch costs");

        var alreadyRust = new Dictionary<string, string> { ["rssi"] = "claimed as this side's own judgement" };
        a.True(BannedTableAccount(BannedSubstrings.All, rust, alreadyRust).Contains("sidecar-only-but-the-rust-table-bans-it:rssi"),
            "a token the Rust table already bans cannot be filed as a sidecar-only addition — that is how a mirror sneaks back in");

        // No width typed by hand, in this case or in the other case that used to quote it (C37).
        var self = ReadSourceText(System.IO.Path.Combine("tests", "SelfTests.cs"));
        a.True(self is not null, "the gate can read its own source to check what it did not write down");
        if (self is null) return;

        foreach (var name in new[] { "C09", "C37" })
        {
            var body = MethodBody(self, name);
            a.True(body is not null, $"and can find {name}'s own body to scan");
            if (body is null) continue;
            a.Equal(0, HandTypedBannedWidths(body),
                $"{name} pins no banned-table width or count as a typed number: " + HandTypedBannedWidthDetail(body));
        }

        // And the shape that made a stale copy possible stays gone. A hand-transcribed table is only ever
        // noticed after the fact, so the name that let one be called a mirror is what is forbidden here:
        // this file may not re-declare a Rust-named banned array, and `Vocabulary.cs` may not name a table
        // after a Rust file it does not read.
        a.Equal(0, System.Text.RegularExpressions.Regex.Matches(self, @"string\[\] Rust(MockBannedTable|WireTableAdditions)").Count,
            "no hand-transcribed banned table is declared in this file any more — the Rust table comes off disk");
        var vocabulary = ReadSourceText(System.IO.Path.Combine("src", "Protocol", "Vocabulary.cs"));
        a.True(vocabulary is not null, "the gate can read the production word tables too");
        if (vocabulary is null) return;
        a.Equal(0, System.Text.RegularExpressions.Regex.Matches(vocabulary, @"(RustMockTable|RustWireTableAdditions)\s*\{\s*get").Count,
            "Vocabulary.cs states this side's own decision, and does not keep a property named after the Rust gate");
        a.Equal(0, Count(vocabulary, "transcribed from the Rust gate"),
            "and its comment no longer claims a transcription of a file nothing read — the HEAD-hash sentence that made the 22-token copy look authoritative");
    }

    /// Everything an out-of-band edit can do to the banned table, stated as one account string.
    /// Empty means every claim holds; each violation is prefixed by the rule it broke, so a red line says
    /// which side moved rather than only that something did.
    ///
    /// * `bans-without-a-rust-counterpart` — the sidecar's scan table bans a word the parsed Rust table
    ///   does not (and that is not filed as an explained sidecar-only addition): a producer-less claim
    ///   nobody on either end owns;
    /// * `rust-bans-a-word-this-side-allows` — the Rust gate refuses a word this side's scan table does
    ///   not carry, i.e. this side just got looser than the gate its output is fed into;
    /// * `addition-without-a-reason` / `sidecar-only-but-the-rust-table-bans-it` /
    ///   `addition-not-in-the-scan-table` — the escape hatch being used as a second mirror, or a reason
    ///   that turns out not to bind;
    /// * `empty-table` / `duplicate-token-in-the-scan-table` / `duplicate-token-in-the-rust-table` — the
    ///   degenerate ends, so a guard that compared nothing cannot report itself as passing.
    ///
    /// Since rev2 has one table instead of the old narrow/wide pair, the criterion is **set equality**:
    /// each side's every token must be on the other, so adding, removing or renaming on either side is a
    /// named violation.
    private static string BannedTableAccount(IReadOnlyList<string> sidecarAll,
                                             IReadOnlyList<string> rust,
                                             IReadOnlyDictionary<string, string> sidecarOnly)
    {
        var hits = new List<string>();
        if (sidecarAll.Count == 0 || rust.Count == 0)
            return "empty-table:the sidecar table and the Rust table both have to be non-empty";

        foreach (var word in sidecarAll)
            if (!rust.Contains(word) && !sidecarOnly.ContainsKey(word))
                hits.Add("bans-without-a-rust-counterpart:" + word);

        foreach (var word in rust)
            if (!sidecarAll.Contains(word))
                hits.Add("rust-bans-a-word-this-side-allows:" + word);

        foreach (var (word, reason) in sidecarOnly)
        {
            if (string.IsNullOrWhiteSpace(reason) || reason.Length < 12)
                hits.Add("addition-without-a-reason:" + word);
            if (rust.Contains(word))
                hits.Add("sidecar-only-but-the-rust-table-bans-it:" + word);
            if (!sidecarAll.Contains(word))
                hits.Add("addition-not-in-the-scan-table:" + word);
        }

        if (sidecarAll.Count != sidecarAll.Distinct().Count())
            hits.Add("duplicate-token-in-the-scan-table");
        if (rust.Count != rust.Distinct().Count())
            hits.Add("duplicate-token-in-the-rust-table");

        return string.Join(";", hits);
    }

    /// One token of the Rust gate renamed **in memory**, so the read-in comparison can be shown to go red
    /// without this project writing to a file it does not own. The replacement is applied everywhere the
    /// quoted token appears, which is what a Rust-side retirement of a shared word actually looks like.
    private static string RenameRustToken(string rustSource, string word) =>
        rustSource.Replace("\"" + word + "\"", "\"" + word + "_retired_by_this_mutation\"");

    /// `a.Equal(<number>, …)` where the number is typed and the thing it is compared with is a banned
    /// table's width or count — whether that table is this side's (`BannedSubstrings.All`) or the one read
    /// off disk (`…Words.Length`). This is the shape C09 and C37 had before 2026-10-20, and the guard
    /// is why `22` (or the rev2 table's width) cannot come back as a remembered number.
    private static int HandTypedBannedWidths(string caseBody) =>
        System.Text.RegularExpressions.Regex.Matches(caseBody,
            @"a\.Equal\(\s*\d+\s*,[^;]*?(BannedSubstrings\.(All|SidecarTable|Union)\.Count|(?:Wide|Narrow|Rust)?Words\.Length|BannedTableAccount)").Count;

    private static string HandTypedBannedWidthDetail(string caseBody) => string.Join(" | ",
        System.Text.RegularExpressions.Regex.Matches(
                caseBody, @"a\.Equal\(\s*\d+\s*,[^;]*?(BannedSubstrings\.(All|SidecarTable|Union)\.Count|(?:Wide|Narrow|Rust)?Words\.Length|BannedTableAccount)[^;]*")
            .Cast<System.Text.RegularExpressions.Match>()
            .Select(x => x.Value.Trim()));

    /// Parses the banned table straight out of `../crates/bypass-gui/src/serial_link.rs` — the Rust gate
    /// this project's payload is fed into. rev2 carries no `mock.rs` (release compiles no mock, ruling
    /// D3/D12), so this one file is the source of truth. It is read here and nowhere edited: the sibling
    /// crates' sources are read-only witnesses, exactly as `words.rs` and `source_state.rs` are for
    /// C07/C08.
    private static RustBannedMirror ReadRustBannedMirror() =>
        ParseRustBannedTables(
            ReadSourceText(System.IO.Path.Combine("..", "crates", "bypass-gui", "src", "serial_link.rs")),
            "crates/bypass-gui/src/serial_link.rs");

    private sealed class RustBannedMirror
    {
        public readonly List<string> Unread = new();

        /// Every `for banned in [ … ]` array in the file, in file order, tagged with the Rust test
        /// function that declares it — so a table is named by the gate that runs it, not by which end of
        /// the file it happens to sit at.
        public readonly List<(string Fn, string[] Words)> Tables = new();

        /// Raw count of the `for banned in [` anchors, so an unparsed array cannot vanish quietly.
        public int Anchors;

        /// The source text this mirror was parsed from, kept for the in-memory mutation checks.
        public string Source = string.Empty;

        public string Label = "serial_link.rs";

        /// The single table the rev2 gate declares; empty when the parse found nothing, which C09 reports
        /// as a red before touching it.
        public string[] Words => Tables.Count == 0 ? Array.Empty<string>() : Tables[0].Words;

        public string Fn => Tables.Count == 0 ? "?" : Tables[0].Fn;
    }

    private static RustBannedMirror ParseRustBannedTables(string? source, string label)
    {
        var m = new RustBannedMirror { Label = label };
        if (string.IsNullOrEmpty(source))
        {
            m.Unread.Add(label);
            return m;
        }

        m.Source = source;
        m.Anchors = System.Text.RegularExpressions.Regex.Matches(source, @"for banned in\s*\[").Count;
        foreach (System.Text.RegularExpressions.Match match in
                 System.Text.RegularExpressions.Regex.Matches(source, @"for banned in\s*\[([^\]]*)\]"))
            m.Tables.Add((RustFnOwning(match.Index, source), QuotedWords(match.Groups[1].Value)));

        if (m.Tables.Count == 0) m.Unread.Add(label + ": no `for banned in [ … ]` array parsed");
        return m;
    }

    /// The last `fn name(` declared before `at`, which is the test whose `for banned in` loop this is.
    private static string RustFnOwning(int at, string source)
    {
        var picked = "?";
        foreach (System.Text.RegularExpressions.Match n in
                 System.Text.RegularExpressions.Regex.Matches(source, @"\n\s{4}fn ([a-z0-9_]+)\s*\("))
        {
            if (n.Index >= at) break;
            picked = n.Groups[1].Value;
        }

        return picked;
    }


    private static void C10(Assert a)
    {
        var tables = new (string Name, IReadOnlyList<string> Words)[]
        {
            ("source.status", StatusWords.All),
            ("source.detail", DetailWords.All),
            ("validity", ValidityWords.All),
            ("self report state", SelfReportStateWords.All),
            ("msg tag", MsgTagWords.All),
            ("bye reason", ByeReasonWords.All),
            ("protocol error class", ProtocolErrorClassWords.All),
            ("code space", CodeSpaceWords.All),
            ("identity", IdentityWords.All),
            ("unit", UnitWords.All),
            ("version basis", VersionBasisWords.All),
        };

        foreach (var (name, words) in tables)
            foreach (var word in words)
            {
                var hits = BannedSubstrings.Scan(word);
                a.Equal(0, hits.Count, $"word '{word}' of table '{name}' collides: {string.Join(",", hits)}");
            }

        a.Equal(11, tables.Length, "every vocabulary table the protocol has is scanned, none left out");
        a.Equal(51, tables.Sum(t => t.Words.Count),
            "total words the gate really scanned this run (49 before 2026-10-18, plus the two detail rows that ruling added)");
    }

    private static void C20(Assert a)
    {
        // The id scheme is built from the enum names of the assembly that is actually loaded, so this
        // scans those names instead of trusting anyone's transcription of them.
        var offenders = new List<string>();
        var sensorNames = Enum.GetNames(typeof(LibreHardwareMonitor.Hardware.SensorType));
        var hardwareNames = Enum.GetNames(typeof(LibreHardwareMonitor.Hardware.HardwareType));

        foreach (var name in sensorNames)
        {
            var id = SensorIdScheme.StableId("cpu", name, 0, 0);
            var hits = BannedSubstrings.Scan(id);
            if (hits.Count > 0) offenders.Add(id + "=" + string.Join(",", hits));
        }

        foreach (var name in hardwareNames)
        {
            var id = SensorIdScheme.StableId(name, "power", 0, 0);
            var hits = BannedSubstrings.Scan(id);
            if (hits.Count > 0) offenders.Add(id + "=" + string.Join(",", hits));
        }

        a.True(sensorNames.Length > 0 && hardwareNames.Length > 0, "both enums were really read");
        a.Equal(0, offenders.Count, "enum-derived ids the gate would refuse: " + string.Join(" ", offenders));
    }

    // ------------------------------------------------------------------ the four states stay four

    private static void C11(Assert a)
    {
        var zero = FrameCodec.Encode(LiveSample(ChannelReading.Measured("cpu/power/0/0", 0.0, UnitWords.Watt, 1)));
        var absent = FrameCodec.Encode(LiveSample(null, new[] { "cpu/power/0/0" }));
        var silent = FrameCodec.Encode(LiveSample(ChannelReading.NodeNoValue("cpu/power/0/0")));

        a.NotEqual(zero, absent, "a measured zero and a missing node are different lines");
        a.NotEqual(zero, silent, "a measured zero and a present-but-silent node are different lines");
        a.NotEqual(silent, absent, "a present-but-silent node and a missing node are different lines");
        a.True(absent.Contains("\"absent_channels\":[\"cpu/power/0/0\"]"), "the missing node is only ever an id in the list");
        a.False(absent.Contains("\"value\""), "and no value key appears for it");
        a.Equal(0.0, a.AsSample(FrameCodec.Decode(zero)).Channels[0].Value!, "the zero is still a zero after all three are compared");
    }

    private static void C12(Assert a)
    {
        var withNull = FrameCodec.Encode(LiveSample(ChannelReading.Measured("cpu/power/0/0", 2.0, UnitWords.Watt, 1)))
            .Replace("\"value\":2", "\"value\":null");
        var decoded = FrameCodec.Decode(withNull);
        a.True(!decoded.Ok, "a null in a reading slot is refused");
        a.Equal(ProtocolErrorClassWords.NullInReadingSlot, decoded.Failure!.Class, "and named by its own class");
        a.Equal(ProtocolCodes.NullInReadingSlot, decoded.Failure!.Code, "and by its own code");

        var stringNull = FrameCodec.Encode(new SampleFrame(2, 2, null, 1000, StatusWords.NeverTried, null,
                Array.Empty<ChannelReading>(), Array.Empty<string>()))
            .Replace("\"status\":\"never_tried\"", "\"status\":null");
        var rejected = FrameCodec.Decode(stringNull);
        a.True(!rejected.Ok, "a null status is refused too");
        a.Equal(ProtocolErrorClassWords.NullInReadingSlot, rejected.Failure!.Class, "one class, because one token must not carry two meanings");
    }

    private static void C15(Assert a)
    {
        a.True(!ReadOutcome.Undetermined.IsDetermined, "undetermined is a value, not an exception");
        a.Throws(() => ReadOutcome.Undetermined.ToFrame(new Tick(1, 1, null, 1000)), "no frame may be built from it");
        a.Throws(() => FrameCodec.Encode(new SampleFrame(1, 1, null, 1000, StatusWords.Live, null,
            new[] { ChannelReading.Measured("cpu/power/0/0", 0.0, UnitWords.Watt, 1) }, Array.Empty<string>())
            with { Status = "hardware_absent_but_zero" }), "an unpinned status cannot ride a reply either");
    }

    private static void C16(Assert a)
    {
        var none = Array.Empty<ChannelReading>();
        var noneIds = Array.Empty<string>();
        var one = new[] { ChannelReading.Measured("cpu/power/0/0", 1, UnitWords.Watt, 1) };

        a.Equal(StatusWords.DriverMissing, StatusClassifier.Classify(false, false, false, none, noneIds).Status!,
            "installed=false is driver_missing (self-reported, ruling 12)");
        a.Equal(StatusWords.Ring0ChannelMissing, StatusClassifier.Classify(true, false, false, none, noneIds).Status!,
            "installed but not loaded is ring0_channel_missing");
        a.Equal(StatusWords.Live, StatusClassifier.Classify(true, true, false, one, noneIds).Status!,
            "loaded and something was seen is live");

        a.True(!StatusClassifier.Classify(true, true, true, none, noneIds).IsDetermined,
            "an update that threw is NOT folded into not_permitted or hardware_absent: the library gives no signal to tell them apart");

        a.True(!StatusClassifier.Classify(true, true, false, none, noneIds).IsDetermined,
            "a channel-open pass that saw nothing is undecided: a live 0 W reading and a whole family of absent nodes both produce it");

        a.True(!StatusClassifier.Classify(null, null, false, one, noneIds).IsDetermined,
            "a library build with no producer for the two driver values decides nothing");
    }

    private static void C18(Assert a)
    {
        a.Throws(() => FrameCodec.Encode(new SampleFrame(1, 1, 5, 1000, StatusWords.DriverMissing, null,
            new[] { ChannelReading.Measured("cpu/power/0/0", 0.0, UnitWords.Watt, 1) }, Array.Empty<string>())),
            "a non-live sample cannot smuggle readings in");

        a.Throws(() => FrameCodec.Encode(new SampleFrame(1, 1, 5, 1000, StatusWords.Live, null,
            Array.Empty<ChannelReading>(), Array.Empty<string>())), "a live sample that looked at nothing is refused");

        var never = FrameCodec.Encode(new SampleFrame(1, 0, null, 1000, StatusWords.NeverTried, null,
            Array.Empty<ChannelReading>(), Array.Empty<string>()));
        a.True(never.Contains("\"status\":\"never_tried\""), "never_tried is a legal reply with no readings");
        a.Equal(StatusWords.NeverTried, a.AsSample(FrameCodec.Decode(never)).Status!, "and it round-trips");

        var undeterminedReply = new NeverTriedSource().ReadOnce(new[] { "cpu/power/0/0" }, 0);
        a.Equal(StatusWords.NeverTried, undeterminedReply.Status!, "the shipped source has exactly one honest word");
    }

    private static void C19(Assert a)
    {
        a.Throws(() => FrameCodec.Encode(LiveSample(
            new ChannelReading("cpu/power/0/0", ValidityWords.Measured, 1.0, UnitWords.Watt, null), null)),
            "measured without the update bit is refused");
        a.Throws(() => FrameCodec.Encode(new SampleFrame(9, 9, 5, 1000, StatusWords.Live, null,
            new[] { new ChannelReading("cpu/power/0/0", ValidityWords.Measured, 1.0, UnitWords.Watt, 44) },
            Array.Empty<string>())),
            "measured with an update bit that is not this round's is refused");
        a.Throws(() => FrameCodec.Encode(LiveSample(
            new ChannelReading("cpu/power/0/0", ValidityWords.NodeNoValue, 1.0, UnitWords.Watt, null), null)),
            "a silent node may not carry a value");

        var line = FrameCodec.Encode(LiveSample(ChannelReading.UnknownState("cpu/power/0/0"), null));
        a.True(line.Contains("\"validity\":\"unknown_state\""), "the encoder can say 'I do not know' about a node");
        a.False(line.Contains("\"value\""), "and says it without inventing a number");
        a.Equal(ValidityWords.UnknownState, a.AsSample(FrameCodec.Decode(line)).Channels[0].Validity, "unknown_state round-trips");
    }

    // ------------------------------------------------------------------ prose, slot, cadence, framing

    private static void C13(Assert a)
    {
        var slot = new DiagnosticSlot();
        var text = "CreateFile of the ring0 device refused: Access is denied. available, timestamp, mode, packet, back";
        var diag = slot.Take("1-5", 5, CodeSpaceWords.Win32, text);
        a.True(diag is not null, "the diagnostic slot produced a frame");
        var diagLine = FrameCodec.Encode(diag!);
        a.True(diagLine.Contains("timestamp"), "free text rides the one-shot slot, even text that would fail the gate");

        var error = new ErrorFrame(1, StatusWords.NotPermitted, DetailWords.OpenRefused, 5, CodeSpaceWords.Win32, "1-5");
        var errorLine = FrameCodec.Encode(error);
        a.False(errorLine.Contains("\"text\""), "the periodic error frame has no prose slot at all");
        foreach (var token in new[] { "timestamp", "available", "Access is denied", "packet", "back", "CreateFile" })
            a.False(errorLine.Contains(token), $"verbatim text leaked into a periodic frame: {token}");
        a.True(errorLine.Contains("5"), "the refusal is carried by the number instead");

        var sampleLine = FrameCodec.Encode(LiveSample(ChannelReading.Measured("cpu/power/0/0", 1, UnitWords.Watt, 1), null));
        a.False(sampleLine.Contains("\"text\""), "a periodic sample has no prose slot either");

        a.Throws(() => FrameCodec.Encode(LiveSample(ChannelReading.Measured("cpu/timestamp/0/0", 1, UnitWords.Watt, 1), null)),
            "text that collides with the gate is a refusal, not something to sanitise on the way out");
    }

    private static void C14(Assert a)
    {
        var slot = new DiagnosticSlot();
        a.True(slot.Take("dup", 5, CodeSpaceWords.Win32, "first") is not null, "first take yields a frame");
        a.True(slot.Take("dup", 5, CodeSpaceWords.Win32, "second") is null, "the same id never rides twice");
        a.Equal(1, slot.EmittedCount, "the slot counts emissions, not attempts");
    }

    private static void C17(Assert a)
    {
        var clock = new FakeClock();
        var cadence = new UpdateCadence(clock, 1000);

        var first = cadence.Next(true);
        a.True(first.TickMs is null, "the first reply reports no interval");
        a.Equal(1L, first.Seq, "sequence moves");
        a.Equal(1L, first.UpdateSeq, "and the update sequence moved with it");

        clock.Ms = 1000;
        var second = cadence.Next(true);
        a.Equal(1000L, second.TickMs!.Value, "the second reply self-reports the measured interval");
        a.Equal(1000L, second.PlannedTickMs, "and repeats the interval it was asked to keep");

        clock.Ms = 2500;
        var third = cadence.Next(false);
        a.Equal(1500L, third.TickMs!.Value, "a late round is reported as late, not smoothed away");
        a.Equal(3L, third.Seq, "a reply was sent");
        a.Equal(second.UpdateSeq, third.UpdateSeq, "but no update completed, so the update sequence stands still");

        var line = FrameCodec.Encode(new NeverTriedSource().ReadOnce(Array.Empty<string>(), 0).ToFrame(first));
        a.False(line.Contains("\"tick_ms\":"), "the first line really omits the key instead of writing null");
        a.True(line.Contains("\"planned_tick_ms\":1000"), "and still reports the cadence it was asked to keep");
        a.Throws(() => { var unused = new UpdateCadence(new FakeClock(), 0); _ = unused; }, "a cadence of zero is refused at construction");
    }

    private static void C21(Assert a)
    {
        var clean = FrameCodec.Encode(LiveSample(ChannelReading.Measured("cpu/power/0/0", 1, UnitWords.Watt, 1), null));
        var tampered = clean.Replace("cpu/power/0/0", "cpu/lhm-power/0/0");
        var decoded = FrameCodec.Decode(tampered);
        a.True(!decoded.Ok, "an inbound periodic line is scanned too");
        a.Equal(ProtocolErrorClassWords.BadWord, decoded.Failure!.Class, "and refused by word class");

        var diag = new DiagFrame("1-1", 5, CodeSpaceWords.Win32, "this text contains lhm and timestamp");
        a.True(FrameCodec.Decode(FrameCodec.Encode(diag)).Ok, "the one-shot slot is not gated, because it is not periodic");
    }

    private static void C22(Assert a)
    {
        var line = FrameCodec.Encode(new ByeFrame(4, ByeReasonWords.SessionEnd));
        var doubled = line.TrimEnd('}') + ",\"seq\":5}";
        var decoded = FrameCodec.Decode(doubled);
        a.True(!decoded.Ok, "a repeated key is refused");
        a.Equal(ProtocolCodes.DuplicateKey, decoded.Failure!.Code, "with its own code");
        a.Equal(ProtocolErrorClassWords.DuplicateKey, decoded.Failure!.Class, "and its own class");
    }

    private static void C23(Assert a)
    {
        a.Equal(ProtocolCodes.UnknownMsg, FrameCodec.Decode("{\"msg\":\"ping\",\"seq\":1}").Failure!.Code, "an unknown tag is refused by code");
        a.Equal(ProtocolErrorClassWords.MissingField, FrameCodec.Decode("{\"seq\":1}").Failure!.Class, "a missing tag is a missing field");
        a.Equal(ProtocolErrorClassWords.MissingField, FrameCodec.Decode("{\"msg\":\"hello\"}").Failure!.Class, "a handshake without the triple is refused");
        a.Equal(ProtocolErrorClassWords.BadValue, FrameCodec.Decode("not json").Failure!.Class, "a line that is not JSON is refused without a parse exception escaping");
        a.Throws(() => FrameCodec.Encode(new ByeFrame(1, "closing")), "an invented bye reason is refused");
    }

    private static void C25(Assert a)
    {
        foreach (var reason in ByeReasonWords.All)
        {
            var bye = new ByeFrame(7, reason);
            var decoded = a.AsBye(a.Decode(FrameCodec.Encode(bye)));
            a.Equal(reason, decoded.Reason, "bye reason survived");
            a.Equal(7L, decoded.Seq, "bye sequence survived");
            a.True(((IFrame)bye).IsPeriodic, "bye is in the periodic set, so it is scanned");
        }

        a.Equal(4, MsgTagWords.All.Count(w => MsgTagWords.IsPeriodic(w)), "four periodic tags");
        a.Equal(1, MsgTagWords.All.Count(w => !MsgTagWords.IsPeriodic(w)), "exactly one tag is the one-shot slot");
    }

    private static void C26(Assert a)
    {
        // A pipe name is not payload, but it is the one identifier both sides may end up echoing, so
        // it is checked. The directory name is measured as a *counter*-example: it does contain a
        // banned token, which is exactly why a path must never be put on a line.
        a.Equal(0, BannedSubstrings.Scan(PipeSeam.DefaultPipeName).Count, "the default pipe name passes the payload gate");
        a.Equal(1, BannedSubstrings.Scan("sidecar-lhm").Count, "the project directory name contains lhm, so paths are not payload material");
        a.Equal(0, BannedSubstrings.Scan("cpu/power/0/0").Count, "the id scheme itself passes the gate");
    }

    // ------------------------------------------------------------------ P3-S-2: the elevation gate

    /// An `ElevationInput` with the required flag on by default, because every branch this seat cares
    /// about is a branch that only exists once the ring0 plane is actually wanted.
    private static ElevationInput GateInput(
        string view, bool? isElevated, bool interactive, bool relaunched, bool required = true) =>
        new(view, isElevated, interactive, relaunched, required);

    private static void C27(Assert a)
    {
        var elevated = ElevationGate.Decide(GateInput(TokenElevationWords.Elevated, true, true, false));
        var limited = ElevationGate.Decide(GateInput(TokenElevationWords.Limited, false, true, false));
        var nonInteractive = ElevationGate.Decide(GateInput(TokenElevationWords.Limited, false, false, false));
        var relaunched = ElevationGate.Decide(GateInput(TokenElevationWords.Limited, false, true, true));
        var unreadable = ElevationGate.Decide(GateInput(TokenElevationWords.TokenNotRead, null, true, false));
        var notNeeded = ElevationGate.Decide(GateInput(TokenElevationWords.Limited, false, true, false, required: false));

        a.Equal(ElevationActionWords.NotRequired, elevated.Action, "an already elevated token elevates nothing");
        a.Equal(ElevationActionWords.RestartIssued, limited.Action, "limited + interactive + no marker is the restart branch");
        a.Equal(ElevationActionWords.NonInteractive, nonInteractive.Action, "no desktop to answer a prompt is a word of its own");
        a.Equal(ElevationActionWords.RestartIneffective, relaunched.Action, "the loop guard has a word of its own");
        a.Equal(ElevationActionWords.NotAttempted, unreadable.Action, "a token nobody read attempts nothing");
        a.Equal(ElevationActionWords.NotRequired, notNeeded.Action, "an invocation that needs no ring0 plane is not a permission case");

        var deciding = new[] { limited, nonInteractive, relaunched, unreadable };
        a.Equal(4, deciding.Select(d => d.ExitCode).Distinct().Count(),
            "the four branches that are not 'nothing to do' leave with four different numbers");
        a.Equal(ElevationGate.ExitNonInteractive, nonInteractive.ExitCode, "and the non-interactive one is the number the table names");
        a.Equal(ElevationGate.ExitYieldsToRestart, limited.ExitCode, "the restart branch yields, it does not report success");
        a.Equal(ElevationGate.ExitRestartIneffective, relaunched.ExitCode, "a second filtered token is not reported as the first");
        a.Equal(ElevationGate.ExitTokenNotRead, unreadable.ExitCode, "no facts is its own exit");

        a.True(limited.ParentMustExit, "the restart branch is the only one allowed to hand the process off");
        a.False(nonInteractive.ParentMustExit, "the deterministic failure exit hands off nothing");
        a.Equal(1, new[] { elevated, limited, nonInteractive, relaunched, unreadable, notNeeded }.Count(d => d.ParentMustExit),
            "exactly one branch in this table can end a process, so exactly one branch can lead anywhere near a prompt");
        a.Equal(TokenElevationWords.TokenNotRead, unreadable.Detail!, "the only branch that names its reason in the decision is the no-facts one");
        a.True(nonInteractive.Detail is null, "the non-interactive branch claims nothing about why there is no desktop");
        foreach (var d in deciding)
            a.Equal(ElevationGate.ExitCodeFor(d), d.ExitCode, "the verb and the gate read the same exit table");
    }

    private static void C28(Assert a)
    {
        // The plausible (token view, elevation read) pairs only: `elevated` beside isElevated=false is
        // not an input this project can produce, and enumerating it would let an impossible row carry
        // the count.
        var pairs = new (string View, bool? Elevated)[]
        {
            (TokenElevationWords.Elevated, true),
            (TokenElevationWords.Limited, false),
            (TokenElevationWords.DefaultToken, true),
            (TokenElevationWords.TokenNotRead, null),
        };

        var restartCells = new List<string>();
        var combos = 0;
        foreach (var (view, isElevated) in pairs)
            foreach (var interactive in new[] { true, false })
                foreach (var relaunched in new[] { true, false })
                {
                    combos++;
                    var d = ElevationGate.Decide(GateInput(view, isElevated, interactive, relaunched));
                    if (d.Action != ElevationActionWords.RestartIssued) continue;
                    restartCells.Add($"{view}/{interactive}/{relaunched}");

                    // Reached only through the branch that ends this process, which is the one the
                    // serve face gates behind --on-elevation restart.
                    a.True(d.ParentMustExit, "restart issued always means the parent leaves");
                }

        a.Equal(16, combos, "four token pairs, two desktop states, two marker states");
        a.Equal(1, restartCells.Count,
            "the prompt branch is reachable from exactly one cell of this table: " + string.Join(" ", restartCells));
        if (restartCells.Count == 1)
            a.Equal(TokenElevationWords.Limited + "/True/False", restartCells[0], "interactive and not already restarted, and nothing else");

        var nonInteractiveRestarts = 0;
        foreach (var (view, isElevated) in pairs)
            foreach (var relaunched in new[] { true, false })
                if (ElevationGate.Decide(GateInput(view, isElevated, false, relaunched)).Action == ElevationActionWords.RestartIssued)
                    nonInteractiveRestarts++;

        a.Equal(0, nonInteractiveRestarts,
            "with no desktop no token view and no marker state reaches the prompt: that branch is the only safety exit this seat has");
    }

    // ------------------------------------------------------------------ P3-S-2: the code-5 discipline

    private static void C29(Assert a)
    {
        var dismissed = ElevationGate.FromShellExecuteCode(Win32Codes.Cancelled);
        var accessDenied = ElevationGate.FromShellExecuteCode(Win32Codes.AccessDenied);
        var needsElevation = ElevationGate.FromShellExecuteCode(Win32Codes.ElevationRequired);
        var targetMissing = ElevationGate.FromShellExecuteCode(Win32Codes.FileNotFound);
        var success = ElevationGate.FromShellExecuteCode(0);
        var unmapped = ElevationGate.FromShellExecuteCode(9999);

        a.Equal(ElevationActionWords.PromptDismissed, dismissed.Action, "1223 is the operator's own decision");
        a.Equal(ElevationGate.ExitPromptDismissed, dismissed.ExitCode, "and leaves with its own number");
        a.Equal(ElevationActionWords.RefusedByPolicy, accessDenied.Action, "5 at the elevation call is a verdict about the path, not the operator");
        a.NotEqual(ElevationActionWords.PromptDismissed, accessDenied.Action, "dismissal and refusal are two words (§8.1 item 3)");
        a.NotEqual(ElevationActionWords.RefusedByPolicy, dismissed.Action, "and the other way round");
        a.Equal(accessDenied.Action, needsElevation.Action, "740 is the same verdict as 5, as a different number");
        a.Equal((int?)Win32Codes.ElevationRequired, needsElevation.Code,
            "the decision words the number and carries it (P3-S-4a fixed §8 item 3: it used to arrive with no code at all)");
        a.Equal(Win32Codes.ElevationRequired, needsElevation.WithCode(Win32Codes.ElevationRequired).Code ?? 0,
            "and a decision that was handed its number keeps it");
        var substituted = ElevationGate.ToErrorFrame(GateInput(TokenElevationWords.Limited, false, true, false), needsElevation, 13);
        a.Equal((int?)Win32Codes.ElevationRequired, substituted!.Code,
            "the frame carries the number the elevation call returned: a 740 no longer leaves as 5 (§8 item 3)");
        a.Equal(DetailWords.ElevationRequired, substituted.Detail,
            "the detail word is the receipt, not a verdict about a request (P3-CLOSE-D ownership ruling; "
            + "this assertion used to read elevation_refused, which made this end spell 740 differently "
            + "from bypass-pipe/src/winerror.rs::classify)");
        a.Equal(ElevationActionWords.RefusedByPolicy, needsElevation.Action,
            "the action stays shared with 5: the action says what the process does, the detail says what the machine answered");
        a.Equal(ElevationActionWords.LaunchTargetMissing, targetMissing.Action, "2 at the elevation call is a missing path, never a permission case");
        a.Equal(ElevationActionWords.RestartIssued, success.Action, "a successful call writes 0, and that 0 is a reading not a placeholder");
        a.True(success.ParentMustExit, "and it ends the parent");
        a.Equal(ElevationActionWords.RestartFailedOther, unmapped.Action, "an unmapped number is its own word, not a guess");

        a.Equal(4, new[] { dismissed, accessDenied, targetMissing, unmapped }
            .Select(d => d.ExitCode).Distinct().Count(), "four different exits across these four codes");

        // The reverse half of the split: only 1223 may become prompt_dismissed.
        foreach (var code in new[] { 5, 740, 2, 0, 121, 231, 535, 9999, Win32Codes.AlreadyExists })
            a.NotEqual(ElevationActionWords.PromptDismissed, ElevationGate.FromShellExecuteCode(code).Action,
                $"only 1223 may produce {ElevationActionWords.PromptDismissed}, code {code} must not");

        a.True(accessDenied.Action != StatusWords.NotPermitted, "an action word is not a status word");
        a.False(DetailWords.IsPinned(StatusWords.NotPermitted), "not_permitted lives in the status table, so a code that names a detail can never name it");
    }

    private static void C30(Assert a)
    {
        var leaks = new List<string>();

        var device = Ring0DeviceProbe.Classify(false, Win32Codes.AccessDenied);
        var (deviceStatus, deviceDetail) = Ring0DeviceProbe.ToDriverPlane(device);
        a.Equal(Ring0ProbeWords.OpenRefused, device.Outcome, "5 at the device open is ring0_open_failed");
        a.Equal<int?>(Win32Codes.AccessDenied, device.Code, "carried as the number, not as prose");
        a.Equal(StatusWords.Ring0ChannelMissing, deviceStatus, "the driver-plane status stays the channel word");
        a.Equal(DetailWords.Ring0OpenFailed, deviceDetail, "and the detail is the open-failed word");

        var client = PipeFacts.Classify(new PipeCall(CallSiteWords.ClientOpen, Win32Codes.AccessDenied));
        a.Equal(PipeLifeWords.DeniedOtherLogonSession, client.Life, "5 at a client open is a session-boundary observation");
        a.Equal(DetailWords.OpenRefused, client.Detail, "with the refused word, not a permission word");
        a.Equal(StatusWords.Transport, client.Status, "and on the transport plane only");

        foreach (var differs in new bool?[] { null, false, true })
        {
            var create = PipeFacts.Classify(new PipeCall(CallSiteWords.CreateNamedPipe, Win32Codes.AccessDenied), differs);
            a.True(create.Life == PipeLifeWords.SameNameConflict || create.Life == PipeLifeWords.AttributesDiffer,
                $"5 at the create call is one of two life words, got {create.Life}");
            a.Equal(DetailWords.OpenRefused, create.Detail, "and the open-refused detail");
            if (create.Status == StatusWords.NotPermitted) leaks.Add("create_named_pipe/" + differs);
        }

        // Every call site in the table, at code 5: none of them may produce the permission word.
        foreach (var site in CallSiteWords.All)
        {
            var fact = PipeFacts.Classify(new PipeCall(site, Win32Codes.AccessDenied));
            if (fact.Status == StatusWords.NotPermitted) leaks.Add("pipe_facts/" + site);
            if (fact.Detail == DetailWords.OpenRefused || fact.Detail is null ||
                fact.Detail == DetailWords.Ring0OpenFailed || fact.Detail == DetailWords.PeerBusy ||
                fact.Detail == DetailWords.PeerAbsent || fact.Detail == DetailWords.PeerDied) continue;
            leaks.Add("unexpected_detail/" + site + "=" + fact.Detail);
        }

        foreach (var probe in new[] { Ring0DeviceProbe.Classify(false, 5), Ring0DeviceProbe.Classify(false, 2), Ring0DeviceProbe.Classify(false, 9999) })
        {
            var (status, _) = Ring0DeviceProbe.ToDriverPlane(probe);
            if (status == StatusWords.NotPermitted) leaks.Add("driver_plane/" + probe.Outcome);
        }

        a.Equal(0, leaks.Count, "code 5 has no path to not_permitted: " + string.Join(" ", leaks));

        // The one construction point of a not_permitted frame, and what it refuses.
        foreach (var view in new[] { TokenElevationWords.Elevated, TokenElevationWords.DefaultToken, TokenElevationWords.TokenNotRead })
            foreach (var code in new[] { Win32Codes.AccessDenied, Win32Codes.Cancelled, Win32Codes.ElevationRequired })
                a.True(ElevationGate.ToErrorFrame(GateInput(view, null, true, false), ElevationGate.FromShellExecuteCode(code), 1) is null,
                    $"token view {view} at code {code} may not produce a permission frame at all");

        var limitedDenied = ElevationGate.ToErrorFrame(
            GateInput(TokenElevationWords.Limited, false, true, false), accessDeniedDecision(), 11);
        a.True(limitedDenied is not null, "the limited view is the one producer");
        a.Equal(StatusWords.NotPermitted, limitedDenied!.Status, "and the word is the token one");
        a.Equal(DetailWords.ElevationRefused, limitedDenied.Detail, "with the elevation-plane detail");
        a.Equal(Win32Codes.AccessDenied, limitedDenied.Code, "measured: 5 rides this frame, which is why the diag_id names the plane");
        a.Equal("elev-5", limitedDenied.DiagId!, "the pointer says which call the number came out of");

        var limitedDismissed = ElevationGate.ToErrorFrame(
            GateInput(TokenElevationWords.Limited, false, true, false), ElevationGate.FromShellExecuteCode(Win32Codes.Cancelled), 12);
        a.Equal(DetailWords.PromptDismissed, limitedDismissed!.Detail, "dismissal under a limited token is the intent word");
        a.Equal(Win32Codes.Cancelled, limitedDismissed.Code, "and 1223, not 5");

        // The guard the seat built for exactly this rule, stated as its rule. **One site, since the
        // 2026-10-18 site ruling**: the second arm this table used to accept was
        // <c>nothing_seen</c>, read as "no code at all" — but a frame is only built for a decision that
        // does carry a code, so the arm's only real effect was to admit a permission word for a number
        // nobody had attributed to a call. That is the "code 5 with no site" input the ruling requires to
        // produce nothing, and it is refused now. (Registered separately: nothing in the shipped code
        // ever passed it.)
        var accepted = new List<string>();
        foreach (var site in CallSiteWords.All)
        {
            try
            {
                ElevationGate.AssertPermissionWordSource(site);
                accepted.Add(site);
            }
            catch (ArgumentException)
            {
                // the refusal this function exists to make
            }
        }

        a.Equal(1, accepted.Count,
            "the permission word accepts a code from exactly one site; a different number means a site was admitted");
        a.True(accepted.Contains(CallSiteWords.ShellExecuteCall), "the elevation call itself, and nothing else");
        var refusedSites = CallSiteWords.All.Where(site => !accepted.Contains(site)).ToArray();
        a.Equal(10, refusedSites.Length, "the other ten sites are refused by enumeration, not by example");
        a.True(refusedSites.Contains(CallSiteWords.NothingSeen),
            "and a code whose site nobody stated is refused with them");
        foreach (var site in new[] { CallSiteWords.DeviceOpen, CallSiteWords.ClientOpen, CallSiteWords.CreateNamedPipe, CallSiteWords.RegistryRead })
            a.Throws(() => ElevationGate.AssertPermissionWordSource(site), $"a code from {site} may not back a permission word");

        // The same rule one layer down, at the only function that turns (site, number) into a detail word:
        // it admits the elevation-request site and no other, so a 5 that arrives without that site cannot
        // become a permission word even by direct call.
        a.Throws(() => ElevationGate.ElevationDetailWord(CallSiteWords.NothingSeen, Win32Codes.AccessDenied),
            "code 5 with no site stated produces no permission-class word");
        a.Throws(() => ElevationGate.ElevationDetailWord(CallSiteWords.ClientOpen, Win32Codes.AccessDenied),
            "and code 5 seen at an open is the open plane's sentence, not this one's");
        a.Throws(() => ElevationGate.ElevationDetailWord(CallSiteWords.DeviceOpen, Win32Codes.AccessDenied),
            "nor is the device open's");
        a.Throws(() => ElevationGate.ToErrorFrame(
                GateInput(TokenElevationWords.Limited, false, true, false), accessDeniedDecision(), 21, CallSiteWords.NothingSeen),
            "so a not_permitted frame cannot be built from a 5 whose site is nothing_seen, even under a limited token");

        var line = FrameCodec.Encode(limitedDenied);
        a.True(FrameCodec.Decode(line).Ok, "and the frame it builds is legal on the wire");
    }

    private static ElevationDecision accessDeniedDecision() => ElevationGate.FromShellExecuteCode(Win32Codes.AccessDenied);

    // ------------------------------------------------------------------ P3-S-2: the DACL compiler

    private const string FakeLogonSid = "S-1-5-5-0-123456";
    private const string FakeUserSid = "S-1-5-21-1000-2000-3000-1001";

    /// A spec shaped like the shipped one, plus the entry under test appended last, so the refusal the
    /// case names is the one that entry produced and not an earlier one.
    private static AclSpec SpecWith(AclGrant entry) => new(new List<AclGrant>
    {
        new(AclIdentityWords.SystemSid, WellKnownSidText.System, PipeRights.GenericAll),
        new(AclIdentityWords.AdministratorsSid, WellKnownSidText.Administrators, PipeRights.GenericAll),
        new(AclIdentityWords.LogonSid, FakeLogonSid, PipeRights.ClientMinimum),
        entry,
    });

    /// The compiler's answer as a word: either the refusal, or `compiled`. A case that only asserted
    /// "threw" could not tell one refusal from another, and the six refusals are the point.
    private static string RefusalOf(AclSpec spec)
    {
        try
        {
            PipeAclCompiler.Compile(spec);
            return "compiled";
        }
        catch (PipeAclRejectedException rejected)
        {
            return rejected.Word;
        }
    }

    private static void C31(Assert a)
    {
        a.Equal(PipeAclRejectWords.EveryoneWriteRefused,
            RefusalOf(SpecWith(new AclGrant(AclIdentityWords.World, WellKnownSidText.World, PipeRights.ClientMinimum))),
            "an Everyone-writable configuration is refused, by name (ruling 8.1 item 4)");

        // The same entry with the write bits taken out: a case that could not tell these two apart
        // would pass even if the compiler refused world for existing at all.
        a.Equal("compiled",
            RefusalOf(SpecWith(new AclGrant(AclIdentityWords.World, WellKnownSidText.World, PipeRights.ReadData | PipeRights.ReadAttributes))),
            "read for world is not the forbidden shape, so 'gave read' and 'gave write' stay distinguishable");

        a.Equal("compiled",
            RefusalOf(SpecWith(new AclGrant(AclIdentityWords.World, WellKnownSidText.World, PipeRights.ClientMinimum, IsDeny: true))),
            "a deny entry naming world is expressible: the compiler has to be able to say no to a configuration");

        a.Equal(PipeAclRejectWords.EveryoneWriteRefused,
            RefusalOf(SpecWith(new AclGrant(AclIdentityWords.World, WellKnownSidText.World, PipeRights.AppendDataOrCreatePipeInstance))),
            "world plus the aliased bit is the writable-world shape too");

        a.Equal(PipeAclRejectWords.CreateInstanceBitRefused,
            RefusalOf(SpecWith(new AclGrant(AclIdentityWords.UserSid, FakeUserSid, PipeRights.AppendDataOrCreatePipeInstance))),
            "0x4 at a client-facing entry is the create-instance right, whatever the identity");

        a.Equal(PipeAclRejectWords.GenericWriteRefused,
            RefusalOf(SpecWith(new AclGrant(AclIdentityWords.UserSid, FakeUserSid, PipeRights.GenericWrite))),
            "a coarse write is unusable for a client-facing entry");
        a.Equal(PipeAclRejectWords.GenericWriteRefused,
            RefusalOf(SpecWith(new AclGrant(AclIdentityWords.LogonSid, FakeLogonSid, PipeRights.MaximumAllowed))),
            "and so is MAXIMUM_ALLOWED, which expands the same way");

        // The asymmetry the compiler depends on: two identities are server-side and keep the coarse
        // masks, everybody else is under the narrow rules.
        a.Equal("compiled", RefusalOf(PipeAclCompiler.MinimalSpec(FakeLogonSid)), "the shipped spec compiles, GenericAll on the server side and all");
        a.Equal(PipeAclRejectWords.GenericWriteRefused,
            RefusalOf(new AclSpec(new List<AclGrant>
            {
                new(AclIdentityWords.LogonSid, FakeLogonSid, PipeRights.GenericAll),
            })),
            "the logon SID asking for GENERIC_ALL is refused, while LocalSystem asking for it is not");

        a.Equal(PipeAclRejectWords.LogonSidMissing,
            RefusalOf(new AclSpec(new List<AclGrant>
            {
                new(AclIdentityWords.SystemSid, WellKnownSidText.System, PipeRights.GenericAll),
            })),
            "no logon entry is a stop, never a widening");
        a.Equal(PipeAclRejectWords.LogonSidMissing,
            RefusalOf(PipeServerFactory.SpecFromTokenOrRefuse(null)),
            "and that is exactly what the serve path does with a token that gave no logon SID");
        a.Equal(PipeAclRejectWords.InheritedAclRefused,
            RefusalOf(new AclSpec(new List<AclGrant> { new(AclIdentityWords.LogonSid, FakeLogonSid, PipeRights.ClientMinimum) }, false)),
            "leaving inheritance on is refused rather than silently widened");
        a.Equal(PipeAclRejectWords.IdentityMissing,
            RefusalOf(SpecWith(new AclGrant("somebody_elses_sid", FakeUserSid, PipeRights.ReadData))),
            "an identity outside the pinned table cannot reach a descriptor");
        a.Equal(PipeAclRejectWords.IdentityMissing,
            RefusalOf(SpecWith(new AclGrant(AclIdentityWords.UserSid, null, PipeRights.ReadData))),
            "nor can a pinned identity with no SID beside it");
        a.Equal(PipeAclRejectWords.IdentityMissing,
            RefusalOf(SpecWith(new AclGrant(AclIdentityWords.UserSid, "BUILTIN\\Administrators", PipeRights.ReadData))),
            "and a name is not a SID: an unparseable subject is a refusal, not a skipped entry");

        var compiled = PipeAclCompiler.Compile(PipeAclCompiler.MinimalSpec(FakeLogonSid));
        a.True(compiled.EffectNotVerified, "compiling an ACL is never having measured what a check does with it");
        a.Equal(3, compiled.Grants.Count, "two server-side subjects and one client-facing logon SID");
        a.False(compiled.Grants.Any(g => g.Identity == AclIdentityWords.World), "and no world entry in the shape this project ships");
        a.Equal(PipeRights.ClientGrant, compiled.Grants.Single(g => g.Identity == AclIdentityWords.LogonSid).AccessMask,
            "the client-facing grant is the individual-rights mask plus the synchronize bit the open itself carries (P3-S-4c measured which bit that is)");
        a.True(compiled.Sddl.Contains("0x00100183"), "the rendering writes the mask as the number, not as right letters");
        a.True(compiled.Sddl.StartsWith("D:P"), "protected, so an inherited widening cannot arrive behind it");

        a.Throws(() => PipeAclCompiler.ToSddl(new AclSpec(new List<AclGrant>
        {
            new(AclIdentityWords.LogonSid, FakeLogonSid, PipeRights.ClientMinimum),
        }, false)), "the rendering refuses an unprotected spec too, so no caller can print the widened form");

        a.True(PipeAclCompiler.IsSidShape(FakeLogonSid), "the shape check accepts a SID");
        a.False(PipeAclCompiler.IsSidShape("S-1-5-"), "a trailing empty sub-authority is not a SID");
        a.False(PipeAclCompiler.IsSidShape("S-1-5-xx"), "a non-numeric sub-authority is not a SID");
        a.False(PipeAclCompiler.IsSidShape("BA"), "and a SDDL alias is not a SID either");
    }

    private static void C32(Assert a)
    {
        a.Equal(0x00000004u, PipeRights.AppendDataOrCreatePipeInstance, "the aliasing itself: one number, two names");
        a.Equal(0x00000183u, PipeRights.ClientMinimum, "the mask this project grants a client");
        a.Equal(0x00080000u, PipeServerFactory.FileFlagFirstPipeInstance, "and the flag that defends the name, a different number");
        a.Equal(0u, PipeRights.ClientMinimum & PipeRights.AppendDataOrCreatePipeInstance, "the granted mask carries no create-instance bit");
        a.Equal(PipeRights.ReadData | PipeRights.WriteData | PipeRights.ReadAttributes | PipeRights.WriteAttributes,
            PipeRights.ClientMinimum, "read and write the data, read and write the attributes");

        foreach (var bit in PipeRights.WriteFamily)
            a.True(PipeRights.GrantsWrite(bit), $"the write family sees 0x{bit:X8}");
        foreach (var bit in new[] { PipeRights.ReadData, PipeRights.ReadAttributes, PipeRights.ReadExtendedAttributes, PipeRights.ReadControl })
            a.False(PipeRights.GrantsWrite(bit), $"and does not see 0x{bit:X8}");
        a.True(PipeRights.GrantsWrite(PipeRights.ClientMinimum), "the shipped client mask is a writable one by this test, which is why world cannot hold it");

        var requested = PipeServerFactory.RequestedAttributes();
        a.True((requested.OpenMode & PipeServerFactory.FileFlagFirstPipeInstance) != 0,
            "FIRST_PIPE_INSTANCE is asked for, because FILE_APPEND_DATA == FILE_CREATE_PIPE_INSTANCE means a same-name claim is a write, not a race");
        a.Equal(PipeServerFactory.PipeAccessDuplex | PipeServerFactory.FileFlagFirstPipeInstance, requested.OpenMode,
            "duplex and first-instance, and nothing else rides the open mode");
        a.Equal(PipeSeam.MaxInstances, requested.MaxInstances, "one instance, so a re-armed instance cannot drift from the first");

        a.False(requested.DiffersFrom(requested), "identical to itself by construction");
        a.False(requested.DiffersFrom(null), "no earlier instance is not a difference — that is why class 6 stays one word without a self-check");
        var drifted = new[]
        {
            requested with { OpenMode = PipeServerFactory.PipeAccessDuplex },
            requested with { MaxInstances = 2 },
            requested with { InBufferSize = 1 },
            requested with { OutBufferSize = 1 },
            requested with { TransmissionMode = "message" },
        };
        foreach (var changed in drifted)
            a.True(changed.DiffersFrom(requested), $"a change in one requested attribute is the {PipeLifeWords.AttributesDiffer} word");
        a.Equal(drifted.Length, drifted.Count(c => c.DiffersFrom(requested)), "all five attributes are compared, none skipped");

        // The trap in the two checks: the bit test alone cannot see a coarse write, because the alias
        // only appears when the generic mask is expanded. Stating it so nobody adds a third check that
        // relies on the bit test by itself.
        a.True(PipeAclCompiler.CarriesNoInstanceBit(PipeRights.ClientMinimum), "the individual mask passes the bit test");
        a.True(PipeAclCompiler.CarriesNoInstanceBit(PipeRights.GenericWrite),
            "measured: GENERIC_WRITE passes the bit test too, so this test is necessary and not sufficient");
        a.True(PipeRights.GrantsWrite(PipeRights.GenericWrite), "the write test is the one that sees the coarse mask");
        a.Equal(PipeAclRejectWords.GenericWriteRefused,
            RefusalOf(SpecWith(new AclGrant(AclIdentityWords.UserSid, FakeUserSid, PipeRights.GenericWrite))),
            "and the compiler's separate refusal is what actually stops it");
    }

    // ------------------------------------------------------------------ P3-S-2: life follows the pipe

    private static void C33(Assert a)
    {
        var notStarted = PipeFacts.Classify(new PipeCall(CallSiteWords.ClientOpen, Win32Codes.FileNotFound));
        var dismissed = ElevationGate.ToErrorFrame(
            GateInput(TokenElevationWords.Limited, false, true, false),
            ElevationGate.FromShellExecuteCode(Win32Codes.Cancelled), 1);
        var ring0 = Ring0DeviceProbe.ToDriverPlane(Ring0DeviceProbe.Classify(false, Win32Codes.AccessDenied));
        var crashed = PipeFacts.Classify(new PipeCall(CallSiteWords.ReadSide, Win32Codes.BrokenPipe));
        var busy = PipeFacts.Classify(new PipeCall(CallSiteWords.ClientOpen, Win32Codes.PipeBusy));

        a.Equal(DetailWords.PeerAbsent, notStarted.Detail!, "the server never came up");
        a.Equal(DetailWords.PromptDismissed, dismissed!.Detail, "the operator declined");
        a.Equal(DetailWords.Ring0OpenFailed, ring0.Detail!, "it came up and the device will not open");
        a.Equal(DetailWords.PeerDied, crashed.Detail!, "the peer is gone");
        a.Equal(DetailWords.PeerBusy, busy.Detail!, "it is up and unreachable, which is neither of those");

        var causes = new[] { notStarted.Detail, dismissed.Detail, ring0.Detail, crashed.Detail, busy.Detail };
        a.Equal(causes.Length, causes.Distinct().Count(), "five causes of a closed or unusable session are five words (§8.1 item 2)");
        a.NotEqual(notStarted.Life, crashed.Life, "'never started' and 'the peer died' are not one life word");
        a.NotEqual(busy.Life, notStarted.Life, "and 'up but busy' is never readable as 'not started'");

        a.Equal(StatusWords.Transport, notStarted.Status, "the pipe-plane cells stay on the pipe plane");
        a.Equal(StatusWords.Ring0ChannelMissing, ring0.Status!, "the ring0 fact stays on the driver plane");
        a.NotEqual(notStarted.Status, ring0.Status, "and the two planes do not share a status word");
        a.True(notStarted.IsTransportPlane, "the never-started observation is a transport fact");
        a.True(ring0.Status != StatusWords.Transport, "the ring0 observation is not one, so the two cannot be read as each other");

        foreach (var outcome in Ring0ProbeWords.All)
        {
            var probe = Ring0Probe.Of(outcome, outcome == Ring0ProbeWords.ProbeNotRun ? null : 5,
                Ring0DeviceProbe.Basis, Ring0DeviceProbe.ReportedBy);
            PipeFacts.AssertDriverPlaneOnly(probe);
            var (status, _) = Ring0DeviceProbe.ToDriverPlane(probe);
            a.True(status != StatusWords.Transport, $"a ring0 observation never becomes {StatusWords.Transport} ({outcome})");
            a.True(status is null || StatusWords.IsPinned(status), $"and if it says anything it says it in a pinned word ({outcome})");
        }

        a.Throws(() => PipeFacts.AssertTransportPlaneOnly(new PipeFact(
            PipeLifeWords.InstanceConnected, StatusWords.NotPermitted, DetailWords.OpenRefused, 5, CallSiteWords.ClientOpen)),
            "a pipe observation may not carry the permission word");
        a.Throws(() => PipeFacts.AssertTransportPlaneOnly(new PipeFact(
            PipeLifeWords.InstanceConnected, StatusWords.Ring0ChannelMissing, null, null, CallSiteWords.ClientOpen)),
            "nor a driver-plane word");
        a.Throws(() => PipeFacts.AssertTransportPlaneOnly(new PipeFact(
            PipeLifeWords.InstanceConnected, StatusWords.Live, null, null, CallSiteWords.ClientOpen)),
            "nor a sampling word: only transport, or none");
        PipeFacts.AssertTransportPlaneOnly(busy);
        PipeFacts.AssertTransportPlaneOnly(notStarted);

        var produced = PipeFacts.ProducedLifeWords();
        var offenders = produced.Where(w => !PipeLifeWords.IsPinned(w)).ToList();
        a.Equal(0, offenders.Count, "every life word the classifier can produce is pinned: " + string.Join(",", offenders));
        a.Equal(13, produced.Count, "the classifier's own coverage, stated as a count so a dropped cell shows up");
        a.False(produced.Contains(PipeLifeWords.NameHeldByFirstCreator),
            "measured gap, registered: this word is on the table with no producer in this project");
    }

    private static void C34(Assert a)
    {
        var cells = new (string Site, int? Code, bool? Differs, string Life, string? Detail)[]
        {
            (CallSiteWords.ClientOpen, Win32Codes.FileNotFound, null, PipeLifeWords.NoLifeFact, DetailWords.PeerAbsent),
            (CallSiteWords.ClientOpen, Win32Codes.PipeBusy, null, PipeLifeWords.InstancesAllBusy, DetailWords.PeerBusy),
            (CallSiteWords.ClientOpen, Win32Codes.AccessDenied, null, PipeLifeWords.DeniedOtherLogonSession, DetailWords.OpenRefused),
            (CallSiteWords.WaitNamedPipe, Win32Codes.SemTimeout, null, PipeLifeWords.NoPendingListener, DetailWords.PeerBusy),
            (CallSiteWords.WaitNamedPipe, null, null, PipeLifeWords.NoPendingListener, DetailWords.PeerAbsent),
            (CallSiteWords.ConnectNamedPipe, Win32Codes.PipeConnected, null, PipeLifeWords.ClientConnectedEarly, null),
            (CallSiteWords.ConnectNamedPipe, Win32Codes.PipeListening, null, PipeLifeWords.InstanceListening, null),
            (CallSiteWords.ConnectNamedPipe, null, null, PipeLifeWords.InstanceConnected, null),
            (CallSiteWords.ConnectNamedPipe, Win32Codes.NoData, null, PipeLifeWords.ClosedNotDisconnected, DetailWords.PeerDied),
            (CallSiteWords.DisconnectSide, Win32Codes.NoData, null, PipeLifeWords.DisconnectInProgress, null),
            (CallSiteWords.WriteSide, null, null, PipeLifeWords.WriteBlockedByQuota, null),
            (CallSiteWords.ReadSide, Win32Codes.BrokenPipe, null, PipeLifeWords.ConnectionEnded, DetailWords.PeerDied),
            (CallSiteWords.ReadSide, Win32Codes.PipeNotConnected, null, PipeLifeWords.ConnectionEnded, DetailWords.PeerDied),
            (CallSiteWords.ReadSide, Win32Codes.NoData, null, PipeLifeWords.ClosedNotDisconnected, DetailWords.PeerDied),
            (CallSiteWords.CreateNamedPipe, Win32Codes.AccessDenied, null, PipeLifeWords.SameNameConflict, DetailWords.OpenRefused),
            (CallSiteWords.CreateNamedPipe, Win32Codes.AccessDenied, true, PipeLifeWords.AttributesDiffer, DetailWords.OpenRefused),
        };

        foreach (var (site, code, differs, life, detail) in cells)
        {
            var fact = PipeFacts.Classify(new PipeCall(site, code), differs);
            a.Equal(life, fact.Life, $"{site}/{code}/{differs} maps to one life word");
            a.Equal(detail, fact.Detail, $"{site}/{code}/{differs} maps to one detail word");
            a.Equal(code, fact.Code, "and the number it came with is kept, not folded away");
            a.Equal(site, fact.CallSite, "and the site travels with it, because the number is not self-describing");
        }

        // One number, several sentences: the tri-ambiguity of code 5 made concrete, cell by cell. The
        // three words below are the three causes V-1 2-B class 5/6 list for the same number, and the
        // fourth row is what a non-pipe call site says about it, which is nothing at all.
        var fiveAtClient = PipeFacts.Classify(new PipeCall(CallSiteWords.ClientOpen, Win32Codes.AccessDenied)).Life;
        var fiveAtCreate = PipeFacts.Classify(new PipeCall(CallSiteWords.CreateNamedPipe, Win32Codes.AccessDenied)).Life;
        var fiveAtCreateDiffer = PipeFacts.Classify(new PipeCall(CallSiteWords.CreateNamedPipe, Win32Codes.AccessDenied), true).Life;
        var fiveAtDevice = PipeFacts.Classify(new PipeCall(CallSiteWords.DeviceOpen, Win32Codes.AccessDenied)).Life;
        a.Equal(4, new[] { fiveAtClient, fiveAtCreate, fiveAtCreateDiffer, fiveAtDevice }.Distinct().Count(),
            $"code 5 is four different sentences depending on where it was seen: {fiveAtClient}/{fiveAtCreate}/{fiveAtCreateDiffer}/{fiveAtDevice}");

        // And the same for a code of 0 / a missing code, which means three different things too.
        var nullWords = new[] { CallSiteWords.WaitNamedPipe, CallSiteWords.ConnectNamedPipe, CallSiteWords.WriteSide, CallSiteWords.ClientOpen }
            .Select(site => PipeFacts.Classify(new PipeCall(site, null)).Life).ToArray();
        a.Equal(4, nullWords.Distinct().Count(), "an absent code is four different words depending on the site: " + string.Join(",", nullWords));

        // A 535 is a good connection, not a failed call: the boolean the platform returns would say
        // otherwise, which is V-1 2-B class 3.
        var early = PipeFacts.Classify(new PipeCall(CallSiteWords.ConnectNamedPipe, Win32Codes.PipeConnected));
        a.True(early.Life != PipeLifeWords.NoLifeFact, "the call failed and the connection is good");
        a.Equal(StatusWords.Transport, early.Status, "and that is still only ever a transport fact");

        foreach (var site in new[] { CallSiteWords.DeviceOpen, CallSiteWords.ShellExecuteCall, CallSiteWords.RegistryRead })
        {
            var outside = PipeFacts.Classify(new PipeCall(site, Win32Codes.AccessDenied));
            a.Equal(PipeLifeWords.NoLifeFact, outside.Life, $"{site} is not a pipe call, so it states no life");
            a.True(outside.Status is null, $"and no status at all: {site}");
            a.False(outside.IsTransportPlane, "which is why it cannot be read as a transport failure");
        }

        a.True(PipeLifeWords.IsPinned(PipeLifeWords.InstanceReused), "the reuse word is pinned even though only the tracker produces it");
    }

    private static void C35(Assert a)
    {
        var observed = new List<string>();
        var tracker = new PipeLifecycleTracker();
        observed.Add(tracker.State);
        a.Equal(PipeLifeWords.NoLifeFact, tracker.State, "before an instance exists the tracker states nothing");
        a.True(tracker.HasFreeInstance, "and nothing is attached");

        tracker.OnInstanceCreated();
        observed.Add(tracker.State);
        a.Equal(PipeLifeWords.InstanceListening, tracker.State, "created is listening, not connected");

        tracker.OnClientConnected();
        observed.Add(tracker.State);
        a.Equal(PipeLifeWords.InstanceConnected, tracker.State, "a client arrived");
        a.Equal(1L, tracker.ConnectionCount, "counted once");
        a.Equal(0L, tracker.DisconnectCount, "and not yet left");
        a.True(tracker.ClientAttached, "the attachment is the tracker's own fact, not a process handle");
        a.False(tracker.HasFreeInstance, "the cap is one, so the instance is now spoken for");

        var whileBusy = tracker.OpenAttemptFromNewClient();
        a.Equal(Win32Codes.PipeBusy, whileBusy.Code!.Value, "a second client while the first is attached gets 231, not 2");
        a.Equal(PipeLifeWords.InstancesAllBusy, PipeFacts.Classify(whileBusy).Life,
            "and the classifier reads that as 'alive and unreachable', never as 'not started'");

        tracker.OnClientConnected();
        observed.Add(tracker.State);
        a.Equal(PipeLifeWords.InstancesAllBusy, tracker.State, "the connect attempt at the cap does not pretend a client arrived");
        a.Equal(1L, tracker.ConnectionCount, "and it does not count one");

        tracker.OnClientDisconnected();
        observed.Add(tracker.State);
        a.Equal(PipeLifeWords.ClosedNotDisconnected, tracker.State, "the client left; the instance's use is over but not yet reset");
        a.Equal(1L, tracker.DisconnectCount, "counted as a departure");

        tracker.OnDisconnectCalled();
        observed.Add(tracker.State);
        a.Equal(PipeLifeWords.InstanceReused, tracker.State, "the disconnect re-arms the same instance — the event duty 3 keys on");
        a.True(tracker.HasFreeInstance, "and a free instance is again available");

        tracker.OnClientConnected();
        observed.Add(tracker.State);
        a.Equal(PipeLifeWords.InstanceConnected, tracker.State, "the next client is a new connection on the instance that already existed");
        a.Equal(2L, tracker.ConnectionCount, "two connections, one instance, no second create call in this sequence");

        tracker.OnWriteParked();
        observed.Add(tracker.State);
        a.Equal(PipeLifeWords.WriteBlockedByQuota, tracker.State, "backpressure is its own state, not a dead peer");

        a.Equal(8, observed.Count, "eight state observations in the sequence");
        a.Equal(7, observed.Distinct().Count(),
            "seven different states, and the one repeat is exactly the reused instance arriving at instance_connected again");
        a.Equal(2, observed.Count(s => s == PipeLifeWords.InstanceConnected),
            "the repeat is the second client on the same instance — that is duty 3's claim, stated as a count");
        a.Equal(PipeLifeWords.NoLifeFact, observed[0], "the sequence starts from no fact at all");
        a.Equal(PipeLifeWords.WriteBlockedByQuota, observed[7], "and ends on backpressure, which is neither a death nor a refusal");

        var fresh = new PipeLifecycleTracker();
        fresh.OnDisconnectCalled();
        a.Equal(PipeLifeWords.InstanceListening, fresh.State, "a disconnect with no departure behind it is not a reuse");

        a.Throws(() => new PipeLifecycleTracker(0), "a cap of zero has no instance to lifecycle over");
        a.Throws(() => new PipeLifecycleTracker(256), "and 256 is past what CreateNamedPipe can be told");
        a.Equal(255, new PipeLifecycleTracker(255).MaxInstances, "255 is the top of the range");
        var wide = new PipeLifecycleTracker(2);
        wide.OnClientConnected();
        wide.OnClientConnected();
        a.Equal(2L, wide.ConnectionCount, "both connects counted, so the tracker counts attachments and not processes");
        a.Equal(2, wide.AttachedClients, "both attachments are counted, so the cap of two is what the tracker sees");
        a.False(wide.HasFreeInstance,
            "the 0/1 projection §8 item 6 registered is gone: a cap above one can now reach the full state");
        a.Equal(PipeLifeWords.InstanceConnected, wide.State, "and the second client is recorded as a connection, not as the cap word");
        a.Equal(Win32Codes.PipeBusy, wide.OpenAttemptFromNewClient().Code, "a third client at the cap of two is told 231");
        a.Equal(PipeLifeWords.InstancesAllBusy, PipeFacts.Classify(wide.OpenAttemptFromNewClient()).Life,
            "and the classifier can now be handed that observation at all");
    }

    // ------------------------------------------------------------------ P3-S-2: the handshake triple

    private static void C36(Assert a)
    {
        var fromRuntime = LibraryIdentity.ForLoadedLib();
        var hello = Program.BuildHelloFromRuntime(true);
        var line = FrameCodec.Encode(hello);

        a.Equal(fromRuntime.LibVersion, hello.LibVersion, "the version on the line is the runtime read");
        a.Equal(fromRuntime.Basis, hello.LibVersionBasis, "and it is always paired with where it came from");

        // Value equality alone cannot pin that claim: on a machine where the loaded library's file
        // version happens to equal a literal somebody typed, the comparison passes anyway. The check
        // that does flip reads the handshake's own producer and refuses a version-shaped literal inside
        // it. Mutation M19 in the seat's delivery document is the reason this assertion exists.
        var producerSource = ReadProducerSource();
        a.True(producerSource is not null, "the gate can read Program.cs, the only producer of the handshake triple");
        a.False(producerSource is not null &&
            System.Text.RegularExpressions.Regex.IsMatch(producerSource, "\"\\d+\\.\\d+\\.\\d+"),
            "no version-shaped literal may sit in the file that builds the handshake");
        a.True(producerSource is null || producerSource.Contains("identity.LibVersion", StringComparison.Ordinal),
            "and the field is passed straight from the identity read");
        a.True(VersionBasisWords.IsPinned(hello.LibVersionBasis), "the basis is a pinned word, not prose");
        foreach (var key in new[] { "\"lib_version\"", "\"lib_version_basis\"", "\"identity\"", "\"transport_connected\"" })
            a.True(line.Contains(key), "handshake key present: " + key);

        // Every self-reporting object the frame carries marks itself, and nothing that does not carry
        // one sneaks a marker in. The expected count is **derived from the frame**, not typed here, so
        // adding a cell to the handshake is a change in the frame rather than a change in this number.
        var expectedReporters = SelfReportedObjectCount(hello);
        a.True(expectedReporters > 0, "the frame declares at least one self-reported cell");
        a.Equal(expectedReporters, Count(line, "\"self_report\":true"),
            $"the {expectedReporters} self-reporting objects on this frame each say who reported them, and no key does it on its own");
        a.Equal(expectedReporters, Count(line, "\"basis\":"), "each of them names its basis");
        a.Equal(expectedReporters, Count(line, "\"reported_by\":"), "and the member it read");
        a.Equal(IdentityWords.Unverified, hello.Identity, "a hello is a connection, never an identity proof");
        a.True(line.Contains("\"identity\":\"unverified\""), "and the emitted line says so");
        a.Equal(1, IdentityWords.All.Count, "this project holds no word for a confirmed identity, so it cannot name one");
        a.False(IdentityWords.All.Contains("verified"), "and a confirmed identity is outside the vocabulary");
        a.True(line.Contains("\"transport_connected\":true"), "the writer's own constant is the connection claim");

        var bareFrame = Program.BuildHelloFromRuntime(false);
        var bare = FrameCodec.Encode(bareFrame);
        a.Equal(SelfReportedObjectCount(bareFrame), Count(bare, "\"self_report\":true"),
            "without the probes the library plane alone claims a reporter, and the count follows the frame");
        a.True(SelfReportedObjectCount(bareFrame) < SelfReportedObjectCount(hello),
            "so the facts hello really carries more self-reported cells than the bare one");
        a.False(bare.Contains("\"ring0_probe\""), "an untried probe writes no object at all — absent is not false");
        a.False(bare.Contains("\"driver_presence\""), "and an unread registry the same");

        var decoded = a.AsHello(a.Decode(line));
        a.Equal(hello.ProtoGen, decoded.ProtoGen, "generation survived");
        a.Equal(hello.LibVersion, decoded.LibVersion, "version survived");
        a.Equal(hello.LibVersionBasis, decoded.LibVersionBasis, "basis survived");
        a.Equal(IdentityWords.Unverified, decoded.Identity, "identity survived as unverified");
        a.True(decoded.Probe is not null && decoded.Presence is not null, "both probe objects round-tripped");
        a.True(decoded.Probe!.Code.HasValue, "a probe that ran carries its number");

        // A probe that *succeeded* still does not upgrade the identity claim.
        var opened = new HelloFrame(FrameCodec.ProtoGeneration, fromRuntime.LibVersion, fromRuntime.Basis,
            DriverSelfReport.Installed(), DriverSelfReport.Loaded(), IdentityWords.Unverified,
            Ring0Probe.Of(Ring0ProbeWords.ChannelOpen, 0, Ring0DeviceProbe.Basis, Ring0DeviceProbe.ReportedBy), null);
        var openedLine = FrameCodec.Encode(opened);
        a.True(openedLine.Contains("\"outcome\":\"ring0_channel_open\""), "the success word is writable");
        a.Equal(IdentityWords.Unverified, a.AsHello(a.Decode(openedLine)).Identity, "and still does not make the peer verified");

        // The three library cells state their own availability, and this case judges **the rule**, not
        // the package version: a cell whose member the loaded library exports must be self-reported with
        // a value, and one it does not export must be `no_producer` with none. That reads the same way on
        // a 0.9.4 build (both booleans absent) and on the 0.9.6 build this project now references (the
        // registry boolean and the version text present, the handle boolean still absent).
        var installed = DriverSelfReport.Installed();
        var loaded = DriverSelfReport.Loaded();
        var version = DriverSelfReport.InstalledVersion();
        a.Equal(DriverSelfReport.InstalledIsExported(), installed.State == SelfReportStateWords.SelfReported,
            "the installed cell is self-reported exactly when the loaded library exports the member");
        a.True(installed.State != SelfReportStateWords.SelfReported || installed.Value.HasValue,
            "so a reported installed state never arrives without its boolean");
        a.True(installed.State == SelfReportStateWords.SelfReported || !installed.Value.HasValue,
            "and no_producer never arrives with one");
        a.Equal(SelfReportStateWords.NoProducer, loaded.State,
            "the loaded cell stays a missing fact: reading it would mean loading a driver module");
        a.True(!loaded.Value.HasValue, "and that missing fact is never rendered as a boolean");
        a.Equal(DriverSelfReport.VersionIsExported(), version.State == SelfReportStateWords.SelfReported,
            "the version cell follows the same rule as the installed one");
        a.Equal(installed.State, Program.BuildHelloFromRuntime().DriverInstalled.State,
            "the bare and the facts handshake ask the library the same question");
        // The device-open object never borrows the boolean slot: it states an outcome and a number. This
        // is the shape check that replaced "the line contains no `"value":false`", which only held
        // because a 0.9.4 build could not write a boolean at all — on a machine whose driver really is
        // absent, `"value":false` in `driver_installed` is the honest reading and the old check would
        // have called the truth a failure.
        var probeObject = ObjectOf(line, "ring0_probe");
        a.True(probeObject is not null, "the facts hello carries the device-open object this case is about");
        a.True(probeObject is not null && !probeObject.Contains("\"value\"", StringComparison.Ordinal),
            "and it states an outcome plus a code, never a boolean — no borrowing the self-report slot");
        a.True(probeObject is not null && probeObject.Contains("\"" + Ring0DeviceProbe.Basis + "\"", StringComparison.Ordinal),
            "with its own basis, so it cannot be read as the library's handle fact");

        // An inbound line cannot drop the self-report flag or re-spell the basis.
        var noFlag = line.Replace("\"self_report\":true", "\"self_report\":false");
        var flagFailure = FrameCodec.Decode(noFlag).Failure!;
        a.Equal(ProtocolErrorClassWords.BadValue, flagFailure.Class, "a driver value that does not say it was self-reported is refused");
        a.Equal("driver_installed.self_report", flagFailure.Field, "and named by the slot it failed in");

        var badBasis = line.Replace("\"lib_version_basis\":\"loaded_assembly_file_version\"", "\"lib_version_basis\":\"evidence_md\"");
        var basisFailure = FrameCodec.Decode(badBasis).Failure!;
        a.Equal(ProtocolErrorClassWords.BadWord, basisFailure.Class, "an unpinned version basis is refused");
        a.Equal("lib_version_basis", basisFailure.Field, "by the field name");

        var noCode = line.Replace("\"code\":5,\"code_space\":\"win32\",", "");
        a.False(FrameCodec.Decode(noCode).Ok, "a probe that ran but withholds its number is refused");
        a.Equal("ring0_probe.code", FrameCodec.Decode(noCode).Failure!.Field, "and named by it");

        var noIdentity = line.Replace("\"identity\":\"unverified\",", "");
        a.Equal(ProtocolErrorClassWords.MissingField, FrameCodec.Decode(noIdentity).Failure!.Class, "a handshake with no identity word is a missing field");

        // What the identity slot guarantees is about the producer, not the grammar: every hello this
        // process can build says `unverified`, because the only writer of that field is the constant
        // below. (Registered separately: the codec pins every other vocabulary table and this one, the
        // identity word, on neither side — so the guarantee lives in the construction point.)
        a.True(typeof(IdentityWords).GetMethod("IsPinned") is not null,
            "identity is no longer the vocabulary table with no pin-check (§8 item 8, closed by P3-S-4a)");
        a.Equal(IdentityWords.Unverified, Program.BuildHelloFromRuntime().Identity, "the no-facts hello");
        a.Equal(IdentityWords.Unverified, Program.BuildHelloFromRuntime(true).Identity, "the with-facts hello");
        a.Equal(IdentityWords.Unverified, TestHello(SelfReport.NoProducer(DriverSelfReport.RegistryBasis, "PawnIo.IsInstalled"),
            SelfReport.NoProducer(DriverSelfReport.ProcessHandleBasis, "PawnIo.IsLoaded")).Identity,
            "and a hello built from the test seam, which is the only identity value this file can ask for");

        var policy = RelaunchPolicy.Shipped();
        a.True(policy.HasPromptCountProducer, "the shipped policy carries the not-measured word and the gate refuses a number for it");
        a.Equal(RelaunchPolicyWords.PromptCountNotMeasured, policy.PromptCountPerRestart, "which is the only honest content of that slot");
        a.Equal(RelaunchPolicyWords.NoAutomaticRelaunch, policy.WhoRestarts, "the sidecar does not bring itself back");
        a.Equal(PipeAclRejectWords.AclEffectNotVerified, "acl_effect_not_verified", "the standing note has its own word");
        a.True(PipeServerFactory.DescribeForConsole(PipeAclCompiler.Compile(PipeAclCompiler.MinimalSpec(FakeLogonSid)), policy)
            .Contains("prompt_count=prompt_count_not_measured"), "and the console face prints it rather than a count");
    }

    // ------------------------------------------------------------------ P3-S-2: word discipline

    private static void C37(Assert a)
    {
        var tables = new (string Name, IReadOnlyList<string> Words)[]
        {
            ("elevation action", ElevationActionWords.All),
            ("token elevation", TokenElevationWords.All),
            ("call site", CallSiteWords.All),
            ("pipe life", PipeLifeWords.All),
            ("acl refusal", PipeAclRejectWords.All),
            ("acl identity", AclIdentityWords.All),
            ("relaunch policy", RelaunchPolicyWords.All),
            ("ring0 probe", Ring0ProbeWords.All),
            ("driver presence", PresenceFactWords.All),
            ("version basis", VersionBasisWords.All),
        };

        var offenders = new List<string>();
        foreach (var (name, words) in tables)
            foreach (var word in words)
            {
                var hits = BannedSubstrings.Scan(word);
                if (hits.Count > 0) offenders.Add($"{name}/{word}={string.Join(",", hits)}");
            }

        a.Equal(0, offenders.Count, "a P3-S-2 word collides with the Rust banned tables: " + string.Join(" ", offenders));
        a.Equal(10, tables.Length, "the tables C10 does not cover are covered here");
        a.Equal(69, tables.Sum(t => t.Words.Count), "total words this case really scanned");
        foreach (var (name, words) in tables)
            a.Equal(words.Count, words.Distinct().Count(), $"no duplicate inside {name}");

        // The three spellings this wave already proved unusable, pinned to the token that kills each.
        a.True(BannedSubstrings.Scan("cancelled").Contains("can"), "cancelled carries the banned token can");
        a.True(BannedSubstrings.Scan("unavailable").Contains("ble"), "unavailable carries ble");
        a.True(BannedSubstrings.Scan("back").Contains("ack"), "back carries ack");
        a.False(BannedSubstrings.Scan("no_such_state").Contains("s2"), "and a word that merely looks risky is not a false alarm");
        a.True(BannedSubstrings.Scan("prompt_count_not_measured").Count == 0, "the unmeasured slot itself survives the scan, so the honest word is usable");

        // The strings this seat puts next to a number, none of which may collide either.
        foreach (var text in new[]
        {
            "elev-5", "elev-1223", ElevationGate.RelaunchMarkerArgument, SelfRestart.BuildParameters(new[] { "serve" }),
            PipeSeam.DefaultPipeName, PipeSeam.DefaultPipeName + "-probe", PipeSeam.DefaultPipeName + "-probe-acl5",
            Ring0DeviceProbe.Basis, DriverSelfReport.RegistryBasis, DriverSelfReport.ProcessHandleBasis,
            TokenFacts.Basis, DriverPresenceProbe.Basis, "no_self_path",
        })
            a.Equal(0, BannedSubstrings.Scan(text).Count, "free-standing string this project emits: " + text);

        // The table those scans ran against is the one on disk, not a remembered width. This case used to
        // end by quoting a hand-typed token count for `BannedSubstrings`'s union — 22, copied from a Rust
        // table no code in this repository had read, and already stale when it was written because round 5
        // had taken the Rust wide table down to nineteen. rev2 has no `mock.rs` and no narrow/wide pair:
        // the single payload gate lives in `crates/bypass-gui/src/serial_link.rs`. C09 owns the read-in;
        // this is the same account over the same read, so a drift in that table goes red on both the
        // P3-S-2 words and the payload words instead of being remembered as a number.
        var banned = ReadRustBannedMirror();
        a.Equal(0, banned.Unread.Count, "serial_link.rs was read off disk before this case claimed anything about the width of the table it scanned with");
        if (banned.Unread.Count > 0) return;

        a.Equal(1, banned.Tables.Count, $"rev2 declares the one banned table (found {banned.Tables.Count})");
        if (banned.Tables.Count != 1) return;
        a.Equal("", BannedTableAccount(BannedSubstrings.All, banned.Words, BannedSubstrings.SidecarOnlyAdditions),
            $"the {BannedSubstrings.All.Count} tokens these {tables.Sum(t => t.Words.Count)} words were scanned against are exactly the {banned.Words.Length} tokens {banned.Fn} declares today — no width is quoted from memory");
    }

    private static void C38(Assert a)
    {
        var shapes = RawPipeClient.ProbeOpenShapes();
        a.Equal(5, shapes.Count, "the five open shapes the local probe surveys");
        a.Equal(shapes.Count, shapes.Select(s => s.Name).Distinct().Count(), "each with its own name");
        a.Equal(shapes.Count, shapes.Select(s => s.Access).Distinct().Count(), "each with its own mask");

        var individual = shapes.Single(s => s.Name == "individual_read_write").Access;
        var withSync = shapes.Single(s => s.Name == "individual_with_synchronize").Access;
        var readOnly = shapes.Single(s => s.Name == "individual_read").Access;
        var genericReadWrite = shapes.Single(s => s.Name == "generic_read_write").Access;
        var genericWrite = shapes.Single(s => s.Name == "generic_write").Access;

        a.Equal(RawPipeClient.IndividualReadWrite, individual, "the request this project asks of a client");
        a.Equal(individual | RawPipeClient.Synchronize, withSync,
            "SYNCHRONIZE is probed as its own row rather than assumed either way");
        a.Equal(RawPipeClient.FileReadData | RawPipeClient.FileReadAttributes, readOnly,
            "the read-only row is what separates 'the write bit was refused' from 'the descriptor refused me entirely'");
        a.True(genericWrite == PipeRights.GenericWrite, "and the coarse row is the one the compiled DACL is meant to refuse");
        a.True(genericReadWrite == (RawPipeClient.GenericRead | RawPipeClient.GenericWrite), "the fully coarse row too");

        a.Equal(0u, individual & PipeRights.AppendDataOrCreatePipeInstance, "the asked-for shape carries no create-instance bit");
        a.Equal(0u, genericWrite & PipeRights.AppendDataOrCreatePipeInstance,
            "measured trap: neither does GENERIC_WRITE as a literal, because the aliasing arrives only after the generic map");

        var factory = PipeServerFactory.ClientProbeShapes();
        a.Equal(shapes.Count, factory.Count, "the factory surveys exactly the shapes the client declares");
        a.Equal(string.Join(",", shapes.Select(s => s.Name)), string.Join(",", factory.Select(s => s.Name)), "same names, same order");

        foreach (var shape in shapes)
            a.Equal(0, BannedSubstrings.Scan(shape.Name).Count, "the probe prints these names, so they pass the payload gate: " + shape.Name);

        var requests = AccessCheckProbe.Requests();
        a.Equal(3, requests.Count, "three access-check requests, all individual rights so no generic map can hide anything");
        a.Equal(PipeRights.ClientMinimum, requests.Single(r => r.Name == "client_minimum").Desired, "the granted mask");
        a.Equal(PipeRights.ReadData | PipeRights.ReadAttributes, requests.Single(r => r.Name == "read_only").Desired, "its read half");
        a.Equal(PipeRights.ClientMinimum | PipeRights.AppendDataOrCreatePipeInstance,
            requests.Single(r => r.Name == "with_instance_bit").Desired, "and the read half plus the bit this project refuses: the numeric form of ruling 8.1 item 4");
        foreach (var request in requests)
            a.Equal(0, BannedSubstrings.Scan(request.Name).Count, "the access-check face prints these names too: " + request.Name);
    }

    // ------------------------------------------------------------------ P3-S-2: token facts and the restart

    private static void C39(Assert a)
    {
        a.True(TokenFacts.IsAdministratorsDenyOnly(0x00000010) == true, "deny-only is the filtered shape V-1 1-B item 1 asks about");
        a.True(TokenFacts.IsAdministratorsDenyOnly(0xC0000010) == true, "with the mandatory and logon bits set as well");
        a.True(TokenFacts.IsAdministratorsDenyOnly(0x00000004) == false, "enabled and not deny-only is the unfiltered shape");
        a.True(TokenFacts.IsAdministratorsDenyOnly(0x00000006) == false, "enabled by default counts as enabled");
        a.True(TokenFacts.IsAdministratorsDenyOnly(null) is null, "attributes nobody read are not 'not deny-only'");
        a.True(TokenFacts.IsAdministratorsDenyOnly(0x00000000) is null, "and an entry that is neither enabled nor deny-only decides nothing");
        a.True(TokenFacts.IsAdministratorsDenyOnly(0x00000020) is null, "an integrity label is not an answer about Administrators");

        var unreadable = TokenView.Unreadable();
        a.Equal(TokenElevationWords.TokenNotRead, unreadable.View, "an unreadable token is named as one");
        a.False(unreadable.IsLimited, "and is not silently a limited one");
        a.True(unreadable.LogonSid is null && unreadable.SessionId is null && unreadable.AdministratorsAttributes is null,
            "every slot stays absent rather than becoming a default");
        a.Equal(ElevationActionWords.NotAttempted,
            ElevationGate.Decide(GateInput(unreadable.View, unreadable.IsElevated, true, false)).Action,
            "so the gate attempts nothing on the strength of it");
        a.Equal(TokenFacts.AdministratorsSid, "S-1-5-32-544", "the one SID this project quotes as a constant is the built-in group");
        a.Equal(TokenFacts.Basis, "token_information", "and the token plane names its own basis");
        a.Equal(TokenFacts.ReportedBy, "sidecar.get_token_information", "and who reports it");

        var parameters = SelfRestart.BuildParameters(new[] { "serve", "--tree-walk", "--tick-ms", "1000" });
        a.True(parameters.EndsWith(ElevationGate.RelaunchMarkerArgument, StringComparison.Ordinal),
            "the loop guard's marker is the last thing on the restarted command line, or the next process cannot see it");
        a.Equal(1, Count(parameters, ElevationGate.RelaunchMarkerArgument), "and it is written once");
        a.Equal(1, Count(SelfRestart.BuildParameters(new[] { "serve", "--relaunched" }), "--relaunched"),
            "a marker already present is moved, not duplicated — a doubled marker would still parse as one, and a count is the only thing that shows the difference");
        a.True(SelfRestart.BuildParameters(new[] { "--pipe-name", "a b" }).Contains("\"a b\"", StringComparison.Ordinal),
            "an argument with a space is quoted, so the restarted line means the same thing");
        a.False(SelfRestart.BuildParameters(Array.Empty<string>()).Contains("serve", StringComparison.Ordinal), "no arguments, no invented verb");

        a.True(ElevationGate.HasRelaunchMarker(new[] { "serve", "--relaunched" }), "the marker is read exactly");
        a.False(ElevationGate.HasRelaunchMarker(new[] { "serve", "--relaunche" }), "and a prefix of it is not it");
        a.False(Program.RequiresAdmin(new[] { "serve", "--relaunched" }), "the marker is a loop guard, not a request for the admin plane");
        a.False(Program.RequiresAdmin(Array.Empty<string>()), "nothing in the argument surface needs ring0 by default");
        a.True(Program.RequiresAdmin(new[] { "serve", "--tree-walk" }), "the tree walk does");
        a.True(Program.RequiresAdmin(new[] { "hello", "--require-admin" }), "and an explicit ask does");

        // The no-target path: it is the only TryRestart this gate may call, because every other one
        // reaches ShellExecuteExW and a consent dialog is a system interaction this seat has not
        // measured the cost of.
        var noPath = SelfRestart.TryRestart(null, new[] { "serve" });
        a.Equal(ElevationActionWords.NotAttempted, noPath.Action, "a process that cannot name its own executable does not guess");
        a.False(noPath.ParentMustExit, "and nothing is handed off, so no prompt is reachable from here");
        a.Equal("no_self_path", noPath.Detail, "the reason is its own word");
        a.Equal(ElevationGate.ExitNoSelfPath, noPath.ExitCode,
            "and it leaves with the number that means only this event (§8 item 7 was: one code, two meanings)");
        a.NotEqual(ElevationGate.ExitTokenNotRead, noPath.ExitCode, "which is no longer the token-could-not-be-read number");

        var described = SelfRestart.DescribeAttempt(noPath);
        a.Equal(CallSiteWords.ShellExecuteCall, described.CodeSource,
            "everything this file describes is attributed to the elevation call, which is what AssertPermissionWordSource's rule depends on");
        a.True(described.Detail is null,
            "and an action the elevation plane cannot name states no detail word at all: until the "
            + "2026-10-18 site ruling this arm answered open_refused, which is the word of an open, "
            + "and an elevation request is not one");

        foreach (var (action, expected) in new[]
        {
            (ElevationActionWords.PromptDismissed, (string?)DetailWords.PromptDismissed),
            (ElevationActionWords.RefusedByPolicy, (string?)DetailWords.ElevationRefused),
            (ElevationActionWords.LaunchTargetMissing, (string?)DetailWords.PeerAbsent),
            (ElevationActionWords.RestartFailedOther, (string?)null),
            (ElevationActionWords.NonInteractive, (string?)null),
            (ElevationActionWords.NotAttempted, (string?)null),
        })
        {
            var d = SelfRestart.DescribeAttempt(new ElevationDecision(action, 0, false, null, Win32Codes.AccessDenied));
            a.Equal(expected, d.Detail, $"{action} describes itself as one detail word");
            a.True(d.Detail != StatusWords.NotPermitted, $"{action} never becomes the status word");
            a.True(d.Detail != DetailWords.OpenRefused,
                $"{action} at the elevation call never borrows the open plane's refusal word");
            a.Equal(CallSiteWords.ShellExecuteCall, d.CodeSource, $"{action} names the elevation call as its code source");
        }

        // The refusal arm is the one that goes through the site-owning mapping, so a code the elevation
        // plane has no word for is a refusal *loudly*, not a fallback: the pair (5, shell_execute) is the
        // word's only legal producer, and every other number is somebody else's sentence.
        a.Throws(() => SelfRestart.DescribeAttempt(
                new ElevationDecision(ElevationActionWords.RefusedByPolicy, 0, false, null, Win32Codes.Cancelled)),
            "a dismissal number cannot be dressed as a RefusedByPolicy verdict");
        a.Throws(() => SelfRestart.DescribeAttempt(
                new ElevationDecision(ElevationActionWords.RefusedByPolicy, 0, false, null, null)),
            "and a refusal with no observed number is refused rather than defaulted");

        a.True(ElevationGate.ToErrorFrame(GateInput(TokenElevationWords.Limited, false, true, false), noPath, 1) is null,
            "and a not-attempted decision produces no permission frame even under a limited token");
    }

    // ------------------------------------------------------------------ P3-S-2: the code table

    private static void C40(Assert a)
    {
        var codes = new (string Name, int Value)[]
        {
            ("ERROR_FILE_NOT_FOUND", Win32Codes.FileNotFound),
            ("ERROR_ACCESS_DENIED", Win32Codes.AccessDenied),
            ("ERROR_BAD_NETPATH", Win32Codes.BadNetPath),
            ("ERROR_BROKEN_PIPE", Win32Codes.BrokenPipe),
            ("ERROR_SEM_TIMEOUT", Win32Codes.SemTimeout),
            ("ERROR_PIPE_BUSY", Win32Codes.PipeBusy),
            ("ERROR_NO_DATA", Win32Codes.NoData),
            ("ERROR_PIPE_NOT_CONNECTED", Win32Codes.PipeNotConnected),
            ("ERROR_PIPE_CONNECTED", Win32Codes.PipeConnected),
            ("ERROR_PIPE_LISTENING", Win32Codes.PipeListening),
            ("ERROR_ELEVATION_REQUIRED", Win32Codes.ElevationRequired),
            ("ERROR_CANCELLED", Win32Codes.Cancelled),
            ("ERROR_ALREADY_EXISTS", Win32Codes.AlreadyExists),
        };

        var expected = new[] { 2, 5, 53, 109, 121, 231, 232, 233, 535, 536, 740, 1223, 183 };
        a.Equal(codes.Length, expected.Length, "one entry per number the module names");
        for (var i = 0; i < codes.Length; i++)
            a.Equal(expected[i], codes[i].Value, codes[i].Name + " is the number itself");
        a.Equal(codes.Length, codes.Select(c => c.Value).Distinct().Count(), "no two names share a number in this table");

        // The number this project refuses to map, at every site.
        foreach (var site in CallSiteWords.All)
        {
            var fact = PipeFacts.Classify(new PipeCall(site, Win32Codes.AlreadyExists));
            a.Equal(PipeLifeWords.NoLifeFact, fact.Life, $"183 is never mapped, not at {site}");
            a.True(fact.Status is null && fact.Detail is null, $"and never inferred: {site}");
        }

        a.Equal(PipeLifeWords.NoLifeFact, PipeFacts.Classify(new PipeCall(CallSiteWords.CreateNamedPipe, Win32Codes.BadNetPath)).Life,
            "53 is not read as 2 either");

        var unjudged = Ring0DeviceProbe.Classify(false, 9999);
        a.Equal(Ring0ProbeWords.CodeNotClassified, unjudged.Outcome, "an unmapped device-open code is a not-judged word");
        a.Equal(9999, unjudged.Code!.Value, "the number still travels");
        a.True(Ring0DeviceProbe.ToDriverPlane(unjudged).Status is null, "and it states nothing on the driver plane");

        var succeeded = Ring0DeviceProbe.Classify(true, Win32Codes.AccessDenied);
        a.Equal(Ring0ProbeWords.ChannelOpen, succeeded.Outcome, "a success is a success whatever number was left behind");
        a.Equal(0, succeeded.Code!.Value, "and the code becomes the call's own 0, never the stale one");

        var notRun = Ring0Probe.NotRun(Ring0DeviceProbe.Basis, Ring0DeviceProbe.ReportedBy);
        a.True(notRun.Code is null, "a probe that never ran carries no code at all");
        a.Equal(Ring0ProbeWords.ProbeNotRun, notRun.Outcome, "and its own word");
        a.Throws(() => Ring0Probe.Of(Ring0ProbeWords.ProbeNotRun, Win32Codes.AccessDenied, Ring0DeviceProbe.Basis, Ring0DeviceProbe.ReportedBy),
            "and refuses to be built with a number beside it");
        a.Throws(() => Ring0Probe.Of(Ring0ProbeWords.ChannelMissing, null, Ring0DeviceProbe.Basis, Ring0DeviceProbe.ReportedBy),
            "or without one when it did run");
        a.Throws(() => Ring0Probe.Of("ring0_possibly_denied", Win32Codes.AccessDenied, Ring0DeviceProbe.Basis, Ring0DeviceProbe.ReportedBy),
            "an invented outcome is refused at the construction point, where 5 is tempting a third spelling");

        a.Equal(Ring0ProbeWords.OpenRefused, DetailWords.Ring0OpenFailed, "the probe re-uses the pinned detail spelling rather than adding a third one");
        a.Equal(Ring0ProbeWords.ChannelMissing, StatusWords.Ring0ChannelMissing, "and the pinned status spelling");

        var presence = DriverPresence.Of(PresenceFactWords.ServiceAbsent, PresenceFactWords.StoreAbsent,
            DriverPresenceProbe.Basis, DriverPresenceProbe.ReportedBy);
        a.Equal(false, DriverPresenceProbe.ImpliesNotInstalled(presence)!, "the one derived claim needs both reads completed and both empty");
        foreach (var other in new[]
        {
            DriverPresence.Of(PresenceFactWords.ServicePresent, PresenceFactWords.StoreAbsent, DriverPresenceProbe.Basis, DriverPresenceProbe.ReportedBy),
            DriverPresence.Of(PresenceFactWords.ServiceNotRead, PresenceFactWords.StoreNotRead, DriverPresenceProbe.Basis, DriverPresenceProbe.ReportedBy),
            DriverPresence.Of(PresenceFactWords.ServiceAbsent, PresenceFactWords.StoreNotRead, DriverPresenceProbe.Basis, DriverPresenceProbe.ReportedBy),
            DriverPresence.Of(PresenceFactWords.ServiceNotRead, PresenceFactWords.StoreAbsent, DriverPresenceProbe.Basis, DriverPresenceProbe.ReportedBy),
        })
            a.True(DriverPresenceProbe.ImpliesNotInstalled(other) is null,
                $"anything else is no fact: {other.Service}/{other.Store}");
    }

    // ------------------------------------------------------------------ P3-S-4a: the twelve registered defects

    /// Reads a file of this project's own source tree, resolved the same way `ReadProducerSource` does.
    /// Used by the cases whose judgment is about a **construction point** (who calls what, and which
    /// claim a comment still makes), because a value-equality assertion cannot see those — the lesson
    /// P3-S-3 recorded as mutation M19.
    private static string? ReadSourceText(string relativePath)
    {
        var dir = System.IO.Path.GetDirectoryName(typeof(Program).Assembly.Location);
        if (string.IsNullOrEmpty(dir))
            return null;

        var file = System.IO.Path.GetFullPath(System.IO.Path.Combine(dir, "..", "..", "..", relativePath));
        return System.IO.File.Exists(file) ? System.IO.File.ReadAllText(file) : null;
    }

    // ------------------------------------------------------ cross-language vocabulary read-in
    //
    // Added by P3-CLOSE-A on 2026-10-18, and the reason it exists is that the gate it replaces was a
    // hand-typed copy of a table owned by another language. `crates/bypass-pipe/src/words.rs::DETAIL_WORDS`
    // went to nine rows and this project's copy stayed at seven for a full gate cycle, because nothing
    // read the Rust file. The two Rust files are **read-only witnesses** here: this project parses them,
    // never edits them, and the files it edits are the ones under its own directory.

    /// One read of the Rust declarations that own the spelling of the two contract word sets. Every
    /// member comes from parsing a Rust source file off disk; an empty array means the extractor could
    /// not find the declaration it was told to find, and the cases that use this report that as a
    /// failure instead of comparing against nothing.
    private sealed class RustSpellingMirror
    {
        public readonly List<string> Unread = new();

        public int DetailDeclaredLength = -1;
        public string[] DetailWordsRs = Array.Empty<string>();
        public string[] DetailAsStrDto = Array.Empty<string>();

        public int StatusDeclaredLength = -1;
        public string[] StatusWordsRs = Array.Empty<string>();
        public string[] StatusAsStrDto = Array.Empty<string>();
    }

    /// Parses `crates/bypass-pipe/src/words.rs` and `crates/bypass-gui/src/source_state.rs` — the sibling
    /// crates this project's line protocol is pinned against — out of the same repository this gate lives in.
    private static RustSpellingMirror ReadRustSpellingMirror()
    {
        var mirror = new RustSpellingMirror();
        var wordsRs = ReadSourceText(System.IO.Path.Combine("..", "crates", "bypass-pipe", "src", "words.rs"));
        var dto = ReadSourceText(System.IO.Path.Combine("..", "crates", "bypass-gui", "src", "source_state.rs"));

        if (wordsRs is null) mirror.Unread.Add("crates/bypass-pipe/src/words.rs");
        if (dto is null) mirror.Unread.Add("crates/bypass-gui/src/source_state.rs");
        if (mirror.Unread.Count > 0) return mirror;

        (mirror.DetailDeclaredLength, mirror.DetailWordsRs) = ReadRustStrArray(wordsRs!, "DETAIL_WORDS");
        (mirror.StatusDeclaredLength, mirror.StatusWordsRs) = ReadRustStrArray(wordsRs!, "STATUS_WORDS");
        mirror.DetailAsStrDto = ReadRustAsStrWords(dto!, "SourceDetail");
        mirror.StatusAsStrDto = ReadRustAsStrWords(dto!, "SourceStatus");
        return mirror;
    }

    /// <summary>
    /// The live-sample contract as the host declares it, read off disk rather than remembered: the
    /// status set (`words.rs::STATUS_WORDS`), the one power id the GUI sums
    /// (`source_state.rs::POWER_CHANNELS`), and the keys `codec.rs::read_sample` makes mandatory.
    /// </summary>
    private sealed class RustHostContract
    {
        public readonly List<string> Unread = new();

        public int PowerChannelCount = -1;
        public string[] PowerChannels = Array.Empty<string>();
        public string[] StatusWords = Array.Empty<string>();
        public string[] SampleRequiredKeys = Array.Empty<string>();
    }

    private static RustHostContract ReadRustHostContract()
    {
        var contract = new RustHostContract();
        var sourceState = ReadSourceText(System.IO.Path.Combine("..", "crates", "bypass-gui", "src", "source_state.rs"));
        var words = ReadSourceText(System.IO.Path.Combine("..", "crates", "bypass-pipe", "src", "words.rs"));
        var codec = ReadSourceText(System.IO.Path.Combine("..", "crates", "bypass-pipe", "src", "codec.rs"));

        if (sourceState is null) contract.Unread.Add("crates/bypass-gui/src/source_state.rs");
        if (words is null) contract.Unread.Add("crates/bypass-pipe/src/words.rs");
        if (codec is null) contract.Unread.Add("crates/bypass-pipe/src/codec.rs");
        if (contract.Unread.Count > 0) return contract;

        (contract.PowerChannelCount, contract.PowerChannels) = ReadRustConstStrArray(sourceState!, "POWER_CHANNELS");
        (_, contract.StatusWords) = ReadRustStrArray(words!, "STATUS_WORDS");

        var at = codec!.IndexOf("fn read_sample(&mut self)", StringComparison.Ordinal);
        if (at >= 0)
        {
            var body = BraceBalanced(codec, codec.IndexOf('{', at));
            var keys = new List<string>();
            foreach (System.Text.RegularExpressions.Match m in System.Text.RegularExpressions.Regex.Matches(
                         body, @"self\.(?:require_int|require_string|missing)\(""([a-z_]+)""\)"))
                if (!keys.Contains(m.Groups[1].Value))
                    keys.Add(m.Groups[1].Value);

            contract.SampleRequiredKeys = keys.ToArray();
        }

        return contract;
    }

    /// <summary>
    /// Reads a **non-public** `const NAME: [&str; N] = [ "a", … ];` declaration — the shape
    /// `source_state.rs::POWER_CHANNELS` uses. Kept apart from <see cref="ReadRustStrArray"/> so the
    /// `pub const` anchor cannot silently stop matching.
    /// </summary>
    private static (int DeclaredLength, string[] Words) ReadRustConstStrArray(string rustSource, string name)
    {
        var match = System.Text.RegularExpressions.Regex.Match(
            rustSource,
            @"const\s+" + name + @":\s*\[&str;\s*(\d+)\s*\]\s*=\s*\[([^\]]*)\];");

        if (!match.Success) return (-1, Array.Empty<string>());

        // Not `QuotedWords`: a channel id carries `/` (`cpu/power/0/0`), which the word extractor's
        // `[a-z0-9_]` alphabet would silently drop, leaving a declared [&str; 1] with zero words.
        var words = new List<string>();
        foreach (System.Text.RegularExpressions.Match quoted in
                 System.Text.RegularExpressions.Regex.Matches(match.Groups[2].Value, @"""([^""]+)"""))
            words.Add(quoted.Groups[1].Value);

        return (int.Parse(match.Groups[1].Value), words.ToArray());
    }

    /// Reads a `pub const NAME: [&str; N] = [ "a", "b", … ];` declaration. The anchor is the
    /// declaration itself: a doc comment that merely names the constant, or prose that quotes one of its
    /// words, cannot match because it carries neither the `pub const` prefix nor the `[&str;` type.
    private static (int DeclaredLength, string[] Words) ReadRustStrArray(string rustSource, string name)
    {
        var match = System.Text.RegularExpressions.Regex.Match(
            rustSource,
            @"pub const " + name + @":\s*\[&str;\s*(\d+)\s*\]\s*=\s*\[([^\]]*)\];");

        if (!match.Success) return (-1, Array.Empty<string>());
        return (int.Parse(match.Groups[1].Value), QuotedWords(match.Groups[2].Value));
    }

    /// The `=> "word"` arms of `impl NAME { … }`, in the order the Rust file declares them. Anchored on
    /// a line that *starts* the block, so a doc comment naming the impl is not mistaken for it.
    private static string[] ReadRustAsStrWords(string dtoSource, string enumName)
    {
        var anchor = "\nimpl " + enumName + " {";
        var at = dtoSource.IndexOf(anchor, StringComparison.Ordinal);
        if (at < 0) return Array.Empty<string>();

        var body = BraceBalanced(dtoSource, dtoSource.IndexOf('{', at));
        var words = new List<string>();
        foreach (System.Text.RegularExpressions.Match m in
                 System.Text.RegularExpressions.Regex.Matches(body, @"=>\s*""([a-z0-9_]+)"""))
            words.Add(m.Groups[1].Value);

        return words.ToArray();
    }

    /// The text from `openAt` (a `{`) through the brace that closes it, so a nested `match` block ends
    /// where the impl does and a later `impl` in the same file cannot leak in.
    private static string BraceBalanced(string text, int openAt)
    {
        if (openAt < 0) return string.Empty;

        var depth = 0;
        for (var i = openAt; i < text.Length; i++)
        {
            if (text[i] == '{') depth++;
            else if (text[i] == '}')
            {
                depth--;
                if (depth == 0) return text.Substring(openAt, i - openAt + 1);
            }
        }

        return string.Empty;
    }

    /// Every `"lower_snake_word"` in `text`, in order of appearance.
    private static string[] QuotedWords(string text)
    {
        var words = new List<string>();
        foreach (System.Text.RegularExpressions.Match m in
                 System.Text.RegularExpressions.Regex.Matches(text, @"""([a-z0-9_]+)"""))
            words.Add(m.Groups[1].Value);

        return words.ToArray();
    }

    /// Both directions of a symmetric difference, named by side, so a red line says which table moved
    /// rather than only that something did. An empty string means the two sets are the same set.
    private static string SymmetricDifference(IReadOnlyList<string> left, IReadOnlyList<string> right)
    {
        var hits = new List<string>();
        foreach (var word in right)
            if (!left.Contains(word)) hits.Add("this side lacks:" + word);
        foreach (var word in left)
            if (!right.Contains(word)) hits.Add("this side extra:" + word);
        return string.Join(",", hits);
    }

    /// How many objects on this handshake are allowed to say "someone reported me". Derived from the
    /// frame rather than typed into a case, so a new self-reported cell is a change in the payload and
    /// not a change in an expected number.
    private static int SelfReportedObjectCount(HelloFrame hello) =>
        2 + (hello.DriverVersion is null ? 0 : 1)
            + (hello.Probe is null ? 0 : 1)
            + (hello.Presence is null ? 0 : 1);

    /// The raw text of one top-level object of a line, so an assertion can speak about **one** cell
    /// instead of about the whole line. Null when the key or the object is not there.
    private static string? ObjectOf(string line, string key)
    {
        using var doc = JsonDocument.Parse(line);
        return doc.RootElement.TryGetProperty(key, out var el) && el.ValueKind == JsonValueKind.Object
            ? el.GetRawText()
            : null;
    }

    /// The top-level key order of a line, exactly as the writer emitted it. The handshake's order is a
    /// cross-end registration (P3-S-1 §7 to P3-S-4b §2), so a new cell must be **appended**, and this is
    /// how the gate checks that instead of trusting the writer's layout.
    private static List<string> KeysOf(string line)
    {
        using var doc = JsonDocument.Parse(line);
        var keys = new List<string>();
        foreach (var property in doc.RootElement.EnumerateObject())
            keys.Add(property.Name);
        return keys;
    }

    private static void C41(Assert a)
    {
        var view = TokenFacts.Read();
        var logonSid = view.LogonSid;

        // Without a logon SID the descriptor this probe builds names nobody in this token, so the rows
        // would answer a different question than the one §8-1 is about. The probe face is only honest
        // on a token that carries one, and the case says so instead of quietly skipping.
        a.True(logonSid is not null, "the token really handed a logon SID to bind: without one the access check answers a different question");
        if (logonSid is null) return;

        var grants = PipeAclCompiler.Compile(PipeAclCompiler.MinimalSpec(logonSid)).Grants;
        var requests = AccessCheckProbe.Requests();
        var lines = AccessCheckProbe.Run(grants);

        foreach (var line in lines)
            a.False(line.StartsWith("access_check_threw", StringComparison.Ordinal),
                "the in-process access check must answer, not report its own failure: " + line);

        var rows = new Dictionary<string, (uint Granted, uint Desired, string Status)>(StringComparer.Ordinal);
        foreach (var line in lines)
        {
            if (line.StartsWith("access_check_verdict", StringComparison.Ordinal)) continue;
            var m = System.Text.RegularExpressions.Regex.Match(line,
                @"^access_check_(?<name>[a-z_]+)_desired_0x(?<desired>[0-9A-Fa-f]{8}) granted_0x(?<granted>[0-9A-Fa-f]{8}) status=(?<status>\S+)$");
            a.True(m.Success, "the row carries desired, granted and a status word: " + line);
            if (!m.Success) continue;

            var name = m.Groups["name"].Value;
            a.True(requests.Any(r => r.Name == name), $"the row names a request the probe declares: {name}");
            var granted = Convert.ToUInt32(m.Groups["granted"].Value, 16);
            var desired = Convert.ToUInt32(m.Groups["desired"].Value, 16);
            var status = m.Groups["status"].Value;
            a.Equal(requests.Single(r => r.Name == name).Desired, desired, $"{name}: the row reports the mask the probe asked for");
            a.True(status == "granted" || status == "refused" ||
                    (status.StartsWith("call_failed_", StringComparison.Ordinal) && status.Length > "call_failed_".Length &&
                     int.TryParse(status["call_failed_".Length..], out var c) && c != 0),
                $"{name}: either a verdict or a failed call carrying a non-zero number ({status})");
            if (status == "granted")
                a.True((granted & ~desired) == 0u, $"{name}: a granted mask is inside what was asked for");
            rows[name] = (granted, desired, status);
        }

        a.Equal(requests.Count, rows.Count, "one answer row per request the probe declares");
        foreach (var request in requests)
            a.True(rows.ContainsKey(request.Name), $"the probe answered {request.Name}");

        var answered = rows.Values.Count(r => r.Status == "granted" || r.Status == "refused");
        var verdict = lines.SingleOrDefault(l => l.StartsWith("access_check_verdict", StringComparison.Ordinal));
        a.True(verdict is not null, "the answer states whether any row reached a verdict at all");
        a.True(verdict is not null && verdict.Contains("verdict_rows=" + answered),
            "and the stated count is the count of verdict rows, not a claimed success: " + verdict);
        a.True(answered == 0 && verdict is not null && verdict.Contains("verdict=not_answered") || answered > 0,
            "when no row reached a verdict the face says so, because a zero mask beside a failed call is not 'the descriptor grants nothing'");

        if (answered == rows.Count && rows.Count == requests.Count)
        {
            // Only reachable on a machine where AccessCheck really answers. Nothing here loosens: the
            // case fails on this machine until the call works, and the registered reason is §3 of the
            // seat's delivery document.
            a.True((rows["read_only"].Granted & ~rows["client_minimum"].Granted) == 0u,
                "a narrower request cannot be granted more than the mask it is a subset of");
            a.Equal("granted", rows["client_minimum"].Status, "the limited token holding the bound logon SID passes the DACL half");
            a.Equal("refused", rows["with_instance_bit"].Status, "adding the create-instance bit is what the DACL refuses");
        }
    }

    /// §8 item 2: the guard built for "code 5 is not a permission verdict" had no caller at all. A
    /// value-equality assertion cannot see a missing call site (the lesson P3-S-3 registered as M19), so
    /// this reads the shipped file and asks where the guard is actually reached from.
    private static void C42(Assert a)
    {
        var source = ReadSourceText(System.IO.Path.Combine("src", "Elevation", "ElevationGate.cs"));
        a.True(source is not null, "the gate can read ElevationGate.cs, the only file that builds a not_permitted frame");
        if (source is null) return;

        var sites = Count(source, "AssertPermissionWordSource(");
        a.True(sites >= 2,
            $"the guard must be declared **and** called on this plane, not declared only: found {sites} site(s)");

        var start = source.IndexOf("public static ErrorFrame? ToErrorFrame(", StringComparison.Ordinal);
        var end = source.IndexOf("/// Cross-check the gate depends on", StringComparison.Ordinal);
        a.True(start >= 0 && end > start, "the method that constructs the frame was located in the file");
        if (start < 0 || end <= start) return;

        var body = source.Substring(start, end - start);
        a.True(body.Contains("AssertPermissionWordSource(", StringComparison.Ordinal),
            "and the call sits inside ToErrorFrame itself, which is the only construction point of the permission word");
    }

    /// §8 item 3: a decision worded from 740 left this file with no number, and the frame builder fell
    /// back to 5 — the same number a device open writes. The case asks for the number to travel, for
    /// the wire code to be the number that was seen, and for a code-less refusal to be a refusal rather
    /// than a fabricated 5.
    private static void C43(Assert a)
    {
        foreach (var code in new[] { Win32Codes.Cancelled, Win32Codes.AccessDenied, Win32Codes.ElevationRequired, Win32Codes.FileNotFound, 0, 9999 })
        {
            var decision = ElevationGate.FromShellExecuteCode(code);
            a.True(decision.Code.HasValue, $"the decision worded from {code} keeps {code}");
            a.Equal((int?)code, decision.Code, $"the number beside the word is the number that was seen, not a stand-in ({code})");
        }

        var limitedInput = GateInput(TokenElevationWords.Limited, false, true, false);
        var refused = ElevationGate.FromShellExecuteCode(Win32Codes.ElevationRequired);
        var frame = ElevationGate.ToErrorFrame(limitedInput, refused, 13);
        a.True(frame is not null, "a refusal under a limited token is reportable");
        a.Equal((int?)Win32Codes.ElevationRequired, frame!.Code, "the wire code is 740, the code the elevation call returned");
        a.Equal("elev-740", frame.DiagId!, "and the pointer names the same number the frame carries");
        // P3-CLOSE-D, the ownership ruling: 740 is the receipt that the operation *requires* elevation,
        // not a verdict that a request was refused. This is the assertion that used to read
        // `DetailWords.ElevationRefused` — i.e. the shipped frame spelled the same code the Rust client
        // spells `elevation_required` (winerror.rs::classify (740, shell_execute)) as a second word.
        a.Equal(DetailWords.ElevationRequired, frame.Detail, "the detail word is now the one the receipt says");
        a.NotEqual(DetailWords.ElevationRefused, frame.Detail, "and 740 may never be re-read as a refusal of a request");
        a.NotEqual(DetailWords.PromptDismissed, frame.Detail, "nor as the operator's click; the three words stay three");

        // The split is by the number the call returned, not by the action word: 5 and 740 share the
        // action (`C29` pins that on purpose, because the action says what the process *does*) and must
        // still say different things about the machine.
        var five = ElevationGate.ToErrorFrame(limitedInput, ElevationGate.FromShellExecuteCode(Win32Codes.AccessDenied), 19);
        a.Equal(DetailWords.ElevationRefused, five!.Detail, "5 at the elevation call keeps the cell it has always had (registered 待裁, see C55)");
        a.Equal(Win32Codes.AccessDenied, five.Code, "and it travels as 5, unreplaced");
        a.Equal(frame.Status, five.Status, "both ride the token view's status, the only producer of not_permitted");
        a.Equal(ElevationGate.ElevationDetailWord(CallSiteWords.ShellExecuteCall, Win32Codes.ElevationRequired), DetailWords.ElevationRequired,
            "the mapping has exactly one owner, reachable as a function, and it is handed the site");
        a.Equal(ElevationGate.ElevationDetailWord(CallSiteWords.ShellExecuteCall, Win32Codes.AccessDenied), DetailWords.ElevationRefused,
            "5 at the elevation request is the word's one legal production pair");
        a.Throws(() => ElevationGate.ElevationDetailWord(CallSiteWords.ShellExecuteCall, null),
            "a numberless decision now yields no word at all: until the 2026-10-18 site ruling this arm "
            + "returned elevation_refused for anything that was not 740, which is a permission sentence "
            + "invented from a missing number (ToErrorFrame already threw for it, so no shipped frame did)");
        a.Throws(() => ElevationGate.ElevationDetailWord(CallSiteWords.ShellExecuteCall, 9999),
            "and an unmapped number at the elevation call is refused rather than defaulted to a refusal");
        a.Throws(() => ElevationGate.ElevationDetailWord(CallSiteWords.NothingSeen, Win32Codes.AccessDenied),
            "code 5 without a site is the ruling's own red case: no word, from any of the three");

        var dismissed = ElevationGate.ToErrorFrame(limitedInput, ElevationGate.FromShellExecuteCode(Win32Codes.Cancelled), 14);
        a.Equal((int?)Win32Codes.Cancelled, dismissed!.Code, "1223 rides its own frame, because that is what was seen");

        // The fallback itself: a refusal nobody observed a number for must not become a 5.
        a.Throws(() => ElevationGate.ToErrorFrame(limitedInput,
            new ElevationDecision(ElevationActionWords.RefusedByPolicy, ElevationGate.ExitElevationRefused, false, null), 15),
            "a code-less refusal is refused at the construction point, not written to the wire as 5");
        a.Throws(() => ElevationGate.ToErrorFrame(limitedInput,
            new ElevationDecision(ElevationActionWords.PromptDismissed, ElevationGate.ExitPromptDismissed, false, null), 16),
            "and so is a code-less dismissal");

        // The guard now has a caller, so a code from another plane cannot ride the permission word even
        // when the decision itself is well-formed.
        a.Throws(() => ElevationGate.ToErrorFrame(limitedInput, refused, 17, CallSiteWords.DeviceOpen),
            "a 740 seen at a device open may not become not_permitted");
        a.True(ElevationGate.ToErrorFrame(limitedInput, refused, 18, CallSiteWords.ShellExecuteCall) is not null,
            "the same decision from the elevation call is reportable");
    }

    /// §8 item 6: <c>AttachedClients</c> projected one bool to 0/1, so with a cap above one the tracker
    /// could never reach <c>instances_all_busy</c> — the state whose whole purpose is "up but
    /// unreachable". The factory pins one instance today, which is why this is latent and not a lie.
    private static void C44(Assert a)
    {
        var two = new PipeLifecycleTracker(2);
        two.OnInstanceCreated();
        two.OnClientConnected();
        two.OnClientConnected();

        a.Equal(2, two.AttachedClients, "two attachments are counted, not projected through one flag");
        a.False(two.HasFreeInstance, "and a cap of two is really full at two");
        a.Equal(Win32Codes.PipeBusy, two.OpenAttemptFromNewClient().Code!.Value, "a third client at the cap gets 231, not 2");
        a.Equal(PipeLifeWords.InstancesAllBusy, PipeFacts.Classify(two.OpenAttemptFromNewClient()).Life,
            "which the classifier reads as alive and unreachable, never as not started");

        two.OnClientConnected();
        a.Equal(PipeLifeWords.InstancesAllBusy, two.State, "the tracker says the cap word about itself");
        a.Equal(2L, two.ConnectionCount, "and counts nobody for a connect that had no instance behind it");

        two.OnClientDisconnected();
        a.Equal(1, two.AttachedClients, "one departure frees one instance, not all of them");
        a.True(two.HasFreeInstance, "so there is room again");
        two.OnClientConnected();
        a.Equal(2, two.AttachedClients, "and the next client fills it");

        var one = new PipeLifecycleTracker(1);
        one.OnInstanceCreated();
        one.OnClientConnected();
        a.Equal(1, one.AttachedClients, "the shipped shape: cap one, attached one");
        one.OnClientDisconnected();
        a.Equal(0, one.AttachedClients, "and zero after the departure");
        one.OnClientDisconnected();
        a.Equal(0, one.AttachedClients, "a second departure cannot take the count below zero");
        a.Throws(() => new PipeLifecycleTracker(-1), "a negative cap is refused at the construction point");
    }

    /// §8 item 7: the "this process cannot name its own executable" exit borrowed number 70, which is
    /// the token-could-not-be-read number. Two events, one exit code. The case reads the table through
    /// reflection so it does not have to name a constant that does not exist yet.
    private static void C45(Assert a)
    {
        var noPath = SelfRestart.TryRestart(null, new[] { "serve" });
        a.Equal(ElevationActionWords.NotAttempted, noPath.Action, "a process that cannot name itself attempts nothing");
        a.Equal("no_self_path", noPath.Detail, "and the reason keeps its own word");
        a.NotEqual(ElevationGate.ExitTokenNotRead, noPath.ExitCode,
            "but the exit number must not be the one that means 'the token could not be read'");

        var gateExits = PublicIntConstants(typeof(ElevationGate), "Exit");
        a.True(gateExits.Count >= 9, "the elevation exit table is stated as data, not scattered as literals");
        a.True(gateExits.Any(e => e.Name == "ExitNoSelfPath"),
            "the self-path event has a name of its own in the table: " + string.Join(",", gateExits.Select(e => e.Name)));
        a.Equal(gateExits.Count, gateExits.Select(e => e.Value).Distinct().Count(),
            "no two elevation events share a number: " + Duplicated(gateExits));

        var programExits = PublicIntConstants(typeof(Program), "Exit");
        var collisions = gateExits.Where(g => g.Name != "ExitOk")
            .Join(programExits.Where(q => q.Name != "ExitOk"), g => g.Value, q => q.Value, (g, q) => g.Name + "/" + q.Name + "=" + g.Value)
            .ToList();
        a.Equal(0, collisions.Count, "and a sidecar face never leaves with a number the elevation table already means: " + string.Join(",", collisions));
    }

    private static System.Collections.Generic.List<(string Name, int Value)> PublicIntConstants(System.Type type, string prefix)
    {
        var found = new System.Collections.Generic.List<(string, int)>();
        foreach (var field in type.GetFields(System.Reflection.BindingFlags.Public | System.Reflection.BindingFlags.Static))
            if (field.FieldType == typeof(int) && field.Name.StartsWith(prefix, StringComparison.Ordinal))
                found.Add((field.Name, (int)field.GetValue(null)!));
        return found;
    }

    private static string Duplicated(System.Collections.Generic.IEnumerable<(string Name, int Value)> entries)
    {
        return string.Join(",", entries.GroupBy(e => e.Value).Where(g => g.Count() > 1)
            .Select(g => g.Key + "=" + string.Join("|", g.Select(e => e.Name))));
    }

    /// §8 item 8: `identity` was the one vocabulary table with no pin-check, on either side of the
    /// codec, so an inbound `"identity":"verified"` decoded as well as the honest line does. The case
    /// forges that line and asks for a refusal; it also checks that closing the gap added no word.
    private static void C46(Assert a)
    {
        var hello = FrameCodec.Encode(Program.BuildHelloFromRuntime());
        var forged = hello.Replace("\"identity\":\"unverified\"", "\"identity\":\"verified\"");
        a.True(hello.Contains("\"identity\":\"unverified\""), "the shipped writer says the only thing it has a producer for");
        a.NotEqual(hello, forged, "the forged line really differs from the honest one");

        var decoded = FrameCodec.Decode(forged);
        a.True(!decoded.Ok, "a hello that claims a verified identity is refused, not accepted");
        a.Equal(ProtocolErrorClassWords.BadWord, decoded.Failure?.Class, "refused by the word class, like every other unpinned word");
        a.Equal("identity", decoded.Failure?.Field, "and named by the field it failed in");

        a.Throws(() => FrameCodec.Encode(new HelloFrame(
                FrameCodec.ProtoGeneration, "9.9.9", VersionBasisWords.LoadedAssemblyFileVersion,
                DriverSelfReport.Installed(), DriverSelfReport.Loaded(), "verified")),
            "the writer refuses the same claim, so no caller can build the line either");

        a.True(typeof(IdentityWords).GetMethod("IsPinned") is not null,
            "identity now has the pin-check every other vocabulary table has");

        // Closing the gap must not have widened the vocabulary: one word, spelled as before.
        a.Equal(1, IdentityWords.All.Count, "no word was added to the identity table by this fix");
        a.Equal("unverified", IdentityWords.All[0], "and the one word is spelled exactly as the round-2 contract left it");

        // The two contract tables this seat was forbidden to touch, re-stated where a drift would show.
        // P3-CLOSE-A moved the second one on 2026-10-18, and it moved it **to the Rust spelling**, so
        // the count below is no longer "untouched by P3-S-4a" but "aligned with source_state.rs, which C08 now
        // reads off disk": the status set this seat could not touch is still the seven it was.
        a.Equal(7, StatusWords.All.Count, "the seven status words are still seven");
        a.Equal(9, DetailWords.All.Count, "the detail set is the nine words the Rust side spells, not the seven this file could not widen");
    }

    /// §8 item 9 / §3.1: three shipped comments justify the binary ACL by claiming the SDDL string put
    /// a *different* mask on the object. The read-back refutes that — <c>CCDCLOCR</c> is how the string
    /// translator renders the very same <c>0x183</c> when no object-type GUID is in play. A comment that
    /// states a measurement nobody made is a false statement in the file that explains the design.
    private static void C47(Assert a)
    {
        var disproved = new[]
        {
            "not the mask that was asked for",
            "different mask",
            "other than the mask",
        };

        foreach (var file in new[]
        {
            System.IO.Path.Combine("src", "Transport", "NativeAcl.cs"),
            System.IO.Path.Combine("src", "Transport", "PipeServerFactory.cs"),
            System.IO.Path.Combine("src", "Transport", "PipeAcl.cs"),
        })
        {
            var text = ReadSourceText(file);
            a.True(text is not null, "the gate can read " + file);
            if (text is null) continue;

            foreach (var claim in disproved)
                a.False(text.Contains(claim, StringComparison.OrdinalIgnoreCase),
                    $"{file} still claims \"{claim}\", which no on-disk row supports and the native read-back refutes");
        }

        var native = ReadSourceText(System.IO.Path.Combine("src", "Transport", "NativeAcl.cs"));
        a.True(native is not null && native.Contains("CCDCLOCR", StringComparison.Ordinal),
            "the letter rendering the project actually measured stays named in the file that names it");
        a.True(native is not null && native.Contains("same mask", StringComparison.Ordinal),
            "and the note now says what was measured: the letters and 0x183 are the same mask");
    }

    /// §8 item 10 / §4.2: <c>PipeServerFactory.CreateWithoutSecurity</c> is the control arm that
    /// separates "this project's descriptor refuses the client" from "something above the descriptor
    /// refuses it" — and it had no caller, which makes the experiment undone rather than unrecorded.
    private static void C48(Assert a)
    {
        var program = ReadSourceText(System.IO.Path.Combine("src", "Program.cs"));
        a.True(program is not null, "the gate can read Program.cs, the only face that creates objects");
        if (program is null) return;

        a.True(Count(program, "PipeServerFactory.CreateWithoutSecurity(") >= 1,
            "the default-SD control arm must have a caller on the probe face; without a path the control was never run");
        a.True(program.Contains("control_default_sd", StringComparison.Ordinal),
            "and its rows print under their own prefix, so they can never be read as the explicit-DACL rows");

        var start = program.IndexOf("public static int Serve(", StringComparison.Ordinal);
        var end = program.IndexOf("public static int ServeLoop(", StringComparison.Ordinal);
        a.True(start >= 0 && end > start, "the serve method was located in the file");
        if (start < 0 || end <= start) return;

        a.False(program.Substring(start, end - start)
                    .Contains("CreateWithoutSecurity", StringComparison.Ordinal),
            "serve never builds a server with no descriptor: the control arm belongs to the probe only");
        a.True(program.IndexOf("PipeServerFactory.CreateWithoutSecurity(", StringComparison.Ordinal) > end ||
               program.IndexOf("RunDefaultSecurityControl(", StringComparison.Ordinal) >= 0,
            "and the call sits on a probe path, not between the gate and the serve loop");
    }

    /// §8 item 4 and item 10 judged **not** implementation defects: the bit test does what its name
    /// says, and the four caller-less members are deliberate hand-over interfaces. They were nevertheless
    /// unguarded, so this case states what each one answers on this build. It is coverage, not a fix: it
    /// was never red, and the delivery document says so.
    private static void C49(Assert a)
    {
        var none = DriverSelfReport.LoadedFromInstance(null);
        a.Equal(DriverSelfReport.Loaded().State, none.State,
            "the hand-over point with nothing handed to it says exactly what the shipped slot says");
        a.Equal(SelfReportStateWords.NoProducer, none.State, "and on this package version that is the honest word");
        a.True(!none.Value.HasValue, "neither one turns the missing fact into a boolean");

        var handed = DriverSelfReport.LoadedFromInstance(new FakePawnIo(isLoaded: true));
        a.Equal(SelfReportStateWords.SelfReported, handed.State,
            "given an instance that does expose a public IsLoaded, the slot becomes self-reported instead of absent");
        a.Equal(true, handed.Value, "and carries the value it was handed, not an inferred one");
        a.Equal(DriverSelfReport.ProcessHandleBasis, handed.Basis, "naming the plane it came from");

        // Judged as a rule, not as the answer one package version happens to give: the hand-over reports
        // a text exactly when the loaded library exports the static member, and no text exactly when it
        // does not. P3-S-4a pinned the 0.9.4 side of that rule as "`is null`"; on 0.9.6 the same rule
        // says "a version-shaped string", which is the point of writing it as a rule.
        var rawVersion = DriverSelfReport.InstalledDriverVersion();
        a.Equal(DriverSelfReport.VersionIsExported(), rawVersion is not null,
            "the version hand-over answers exactly when the loaded library exports the member");
        a.True(!DriverSelfReport.VersionIsExported() || rawVersion!.Length > 0,
            "and when it answers it answers with text, not with an empty stand-in");

        var versionCell = DriverSelfReport.InstalledVersion();
        a.Equal(rawVersion is null || rawVersion.Length == 0 ? SelfReportStateWords.NoProducer : SelfReportStateWords.SelfReported,
            versionCell.State, "and the wire cell is the same answer in its three-state form");
        a.True(versionCell.State != SelfReportStateWords.NoProducer || versionCell.Value is null,
            "a missing producer writes no version text at all");
        a.Equal(DriverSelfReport.InstalledImageBasis, versionCell.Basis,
            "and it names the installed-image plane, never a mechanism this seat did not read");

        a.True(PipeAclCompiler.CarriesNoInstanceBit(PipeRights.GenericWrite),
            "the bit test cannot see a coarse mask — that is the trap §8 item 4 names, and it is the function's own claim");
        a.False(PipeAclCompiler.CarriesNoInstanceBit(PipeRights.AppendDataOrCreatePipeInstance),
            "it does see the aliased bit itself");
        a.Equal(PipeAclRejectWords.GenericWriteRefused,
            RefusalOf(SpecWith(new AclGrant(AclIdentityWords.UserSid, FakeUserSid, PipeRights.GenericWrite))),
            "and the compiler's separate refusal, not this test, is what stops the coarse mask");
    }

    /// P3-S-4c. The question three seats kept answering with a number about someone else's policy, asked
    /// here of a real object: does a client of **this** process, holding **this** token, open the pipe
    /// that this project's own compiled descriptor describes — and can it then be used in both
    /// directions? Red on the shipped client mask, green on the one the arm matrix measured; the raw
    /// before/after rows are in scratch/plan/p3-s4c-sidecar-pipe-dacl-2026-10-18.md.
    ///
    /// This is the first case in this file that creates a pipe object. It stays inside the discipline
    /// that made the rest of the file hermetic: no device, no network, no prompt, no serve loop, no
    /// unbounded wait. Nothing here calls <c>ConnectNamedPipe</c>, and every read is preceded by the
    /// write that supplies its bytes, with an early return on any refusal — so the red path stops at the
    /// failed open instead of blocking behind it.
    private static void C50(Assert a)
    {
        if (!OperatingSystem.IsWindows())
        {
            a.True(false, "this case is a win32 object experiment, so a non-windows runtime cannot answer it");
            return;
        }

        var view = TokenFacts.Read();
        var logonSid = view.LogonSid;
        a.True(!string.IsNullOrEmpty(logonSid),
            "the token really handed the logon SID the DACL binds, so the subject the entry names is one this process holds");
        if (string.IsNullOrEmpty(logonSid)) return;

        var pipeName = PipeSeam.DefaultPipeName + "-gate";
        var creation = PipeServerFactory.Create(pipeName, PipeAclCompiler.MinimalSpec(logonSid));
        a.True(creation.Succeeded,
            "the shipped spec built an object to test against, code=" + (creation.Call?.Code?.ToString() ?? "none"));
        if (!creation.Succeeded) return;

        using var server = creation.Server!;

        var client = RawPipeClient.Open(pipeName, RawPipeClient.IndividualReadWrite);
        a.Equal(0, client.Code, "the client shape this project publishes opens the pipe it ships: " +
            "read_back=" + PipeServerFactory.ReadBackAces(server.Handle));
        if (client.Handle is null) return;

        // Both directions, because "connects" is not the claim. The write goes into an 8192-byte quota
        // the reader then finds, so neither call waits on the other end's ordering.
        var bye = new ByeFrame(1, ByeReasonWords.SessionEnd);
        var wrote = PipeIo.Write(client.Handle, FrameCodec.EncodeLine(bye), out var writeCode);
        a.True(wrote, "the client wrote one line, code=" + writeCode);
        if (!wrote) { client.Handle.Dispose(); return; }

        var fromClient = server.ReadLine(out var serverReadCode);
        a.Equal(0, serverReadCode, "the server's read returned, code=" + serverReadCode);
        a.Equal(FrameCodec.Encode(bye), fromClient, "the server read exactly the line the client wrote");

        var hello = FrameCodec.EncodeLine(Program.BuildHelloFromRuntime(false));
        a.True(server.WriteLine(hello, out var serverWriteCode), "the server wrote back, code=" + serverWriteCode);
        if (serverWriteCode != 0) { client.Handle.Dispose(); return; }

        var fromServer = PipeIo.ReadLine(client.Handle, out var clientReadCode);
        a.Equal(0, clientReadCode, "the client read the reply, code=" + clientReadCode);
        a.True(fromServer is not null && FrameCodec.Decode(fromServer).Ok, "and the reply decodes on the client side");

        client.Handle.Dispose();
    }

    /// The invariant whose absence **was** the bug, stated as data so a later change cannot quietly
    /// re-introduce it: the mask the descriptor grants a client has to cover the mask this project
    /// publishes as the right way for a client to open, while carrying none of the aliased
    /// create-instance bit and none of the coarse generic rights. C50 proves the coverage on a real
    /// object; this case keeps it checkable on a machine where no object is available, and keeps the
    /// refusals ruling §8.1 item 4 depends on pinned to the new number rather than to the old one.
    private static void C51(Assert a)
    {
        a.Equal(0x00100183u, PipeRights.ClientGrant, "the grant is the request plus one synchronize bit, spelled as the number");
        a.Equal(PipeRights.ClientMinimum | PipeRights.Synchronize, PipeRights.ClientGrant, "and it is stated as that sum, not as a literal");
        a.Equal(0x00000183u, PipeRights.ClientMinimum, "the request shape did not move: only what the descriptor grants did");
        a.Equal(0u, PipeRights.ClientGrant & PipeRights.AppendDataOrCreatePipeInstance, "the aliased create-instance bit is not in it");
        a.True(PipeAclCompiler.CarriesNoInstanceBit(PipeRights.ClientGrant), "the bit test sees that");
        a.Equal(0u, PipeRights.ClientGrant & (PipeRights.GenericRead | PipeRights.GenericWrite
                | PipeRights.GenericExecute | PipeRights.GenericAll | PipeRights.MaximumAllowed),
            "no coarse generic right rides a client-facing entry either");
        a.True((RawPipeClient.IndividualReadWrite & ~PipeRights.ClientGrant) == 0u,
            "the request this project publishes is inside what it grants — that coverage is the whole bug");
        a.NotEqual(PipeRights.ClientMinimum, PipeRights.ClientGrant,
            "grant and request are two numbers, so 'we grant what they ask' cannot be asserted by an equality that hides a bit");

        var compiled = PipeAclCompiler.Compile(PipeAclCompiler.MinimalSpec(FakeLogonSid));
        var grant = compiled.Grants.Single(g => g.Identity == AclIdentityWords.LogonSid);
        a.Equal(PipeRights.ClientGrant, grant.AccessMask, "the shipped spec grants the measured mask to the logon SID");
        a.False(compiled.Grants.Any(g => g.Identity == AclIdentityWords.World), "still no world entry at all");
        a.True((RawPipeClient.IndividualReadWrite & ~grant.AccessMask) == 0u, "and a real client request is inside the shipped entry");
        a.Equal(0x00100183u, grant.AccessMask,
            "the shipped client-facing entry carries the number the arm matrix measured as the smallest one that opens, pinned as a literal so drift is a red case and not a silent widening");

        // The refusals the new number must not have cost. Ruling §8.1 item 4, both halves of it.
        a.Equal(PipeAclRejectWords.EveryoneWriteRefused,
            RefusalOf(SpecWith(new AclGrant(AclIdentityWords.World, WellKnownSidText.World, PipeRights.ClientGrant))),
            "world holding the new grant mask is still the writable-world shape and is still refused");
        a.Equal(PipeAclRejectWords.CreateInstanceBitRefused,
            RefusalOf(SpecWith(new AclGrant(AclIdentityWords.UserSid, FakeUserSid,
                PipeRights.ClientGrant | PipeRights.AppendDataOrCreatePipeInstance))),
            "adding the create-instance bit to it is still refused, by name");
        a.Equal(PipeAclRejectWords.GenericWriteRefused,
            RefusalOf(SpecWith(new AclGrant(AclIdentityWords.UserSid, FakeUserSid,
                PipeRights.ClientGrant | PipeRights.GenericWrite))),
            "and a coarse write on top of it is refused too");

        // The first-instance flag is part of the same ruling and the fix must not have traded it away.
        var requested = PipeServerFactory.RequestedAttributes();
        a.True((requested.OpenMode & PipeServerFactory.FileFlagFirstPipeInstance) != 0,
            "FIRST_PIPE_INSTANCE is still asked for: the fix was one mask bit, not a weaker claim on the name");
        a.Equal(PipeServerFactory.PipeAccessDuplex | PipeServerFactory.FileFlagFirstPipeInstance, requested.OpenMode,
            "and nothing else rides the open mode");

        // The matrix that produced all of the above has to stay reachable from a face, or the finding
        // becomes folklore the next seat is invited to re-litigate.
        var program = ReadSourceText(System.IO.Path.Combine("src", "Program.cs"));
        a.True(program is not null, "the gate can read Program.cs");
        if (program is null) return;

        a.True(program.Contains("case \"dacl-probe\"", StringComparison.Ordinal), "the face is reachable by name");
        a.True(program.Contains("DaclExperiment.Run(", StringComparison.Ordinal), "and really calls the experiment");
        a.True(program.Contains("exp_cross_integrity_effect_not_verified", StringComparison.Ordinal),
            "and prints the limit of what its own rows can say");

        // The experiment needs descriptors the shipped policy refuses, so it reaches an object through
        // probe-only paths. That split is the discipline: serve's server is only ever the compiled one.
        var start = program.IndexOf("public static int Serve(", StringComparison.Ordinal);
        var end = program.IndexOf("public static int ServeLoop(", StringComparison.Ordinal);
        a.True(start >= 0 && end > start, "the serve method was located in the file");
        if (start >= 0 && end > start)
        {
            var serveRegion = program.Substring(start, end - start);
            a.False(serveRegion.Contains("CreateWithGrantsForProbe", StringComparison.Ordinal),
                "serve never builds a server from an uncompilable grant list");
            a.False(serveRegion.Contains("CreateThenSetAcl", StringComparison.Ordinal),
                "and never rewrites a descriptor after the object exists");
        }

        a.True(DaclExperiment.GrantShapes().Count(s => s.Mask == PipeRights.ClientGrant) == 1,
            "one arm is the shipped grant, so the face and the policy agree on one number");
        a.Equal(3, DaclExperiment.RequestShapes().Count,
            "three request shapes: the read half, this project's request, and the coarse write that must stay refused");
        foreach (var shape in DaclExperiment.GrantShapes())
        {
            a.Equal(0, BannedSubstrings.Scan(shape.Name).Count, "grant-shape name passes the payload gate: " + shape.Name);
            a.True(PipeAclCompiler.CarriesNoInstanceBit(shape.Mask), "no arm grants the create-instance bit: 0x" + shape.Mask.ToString("X8"));
        }

        foreach (var request in DaclExperiment.RequestShapes())
            a.Equal(0, BannedSubstrings.Scan(request.Name).Count, "request-shape name passes the payload gate: " + request.Name);

        a.Equal(PipeRights.ClientGrant, DaclExperiment.GrantShapes().Single(s => s.Name == "individual_synchronize").Mask,
            "the arm that measured the fix is the shipped shape under a different name");
    }

    /// The shape 0.9.6 exposes for <c>PawnIo.IsLoaded</c>: a public instance property. Used only to give
    /// the hand-over point something to read, so no driver is touched.
    private sealed class FakePawnIo
    {
        public FakePawnIo(bool isLoaded) => IsLoaded = isLoaded;
        public bool IsLoaded { get; }
    }

    // ------------------------------------------------------------------ P3-S-4b: the driver plane on 0.9.6

    /// The cell P3-S-4b came to give this project a producer: <c>driver_version</c>, read from the
    /// library's static <c>PawnIo.Version</c>. Judged against an **independent reflection read** made
    /// here, in the same shape C24 re-reads the loaded file, so the case does not simply echo whatever
    /// the producer decided. The three things it must never do are asserted too: answer for the library
    /// version, borrow the device-open plane, or insert itself into the key order P3-S-1 registered.
    private static void C52(Assert a)
    {
        var exported = IndependentStaticMember("Version");
        var cell = DriverSelfReport.InstalledVersion();
        var hello = Program.BuildHelloFromRuntime(true);
        var line = FrameCodec.Encode(hello);

        a.True(SelfReportStateWords.IsPinned(cell.State), "the version cell speaks one of the two pinned states");
        a.Equal(DriverSelfReport.InstalledImageBasis, cell.Basis, "and names the plane the reading belongs to");
        a.Equal("PawnIo.Version", cell.ReportedBy, "naming the member it read");

        // The basis word itself, pinned by spelling. P3-S-1's M-8 note called this cell a registry fact;
        // P3-S-4b measured otherwise (the `PawnIO` service key carries the values Type, Start,
        // ErrorControl, ImagePath, DisplayName, Owners — **no** version among them, while the image the
        // ImagePath names has its own FileVersion), so the cell must not be allowed to slide back onto
        // the registry word: that word is another cell's provenance and a mechanism claim nobody tested.
        a.Equal("installed_driver_image", DriverSelfReport.InstalledImageBasis,
            "the version cell's basis is one spelled thing, stated once");
        a.NotEqual(DriverSelfReport.RegistryBasis, DriverSelfReport.InstalledImageBasis,
            "and it is not the registry word the installed cell answers with");
        a.NotEqual(DriverSelfReport.ProcessHandleBasis, DriverSelfReport.InstalledImageBasis,
            "nor the handle word the loaded cell would answer with");

        a.Equal(exported is not null, cell.State == SelfReportStateWords.SelfReported,
            "self-reported exactly when the loaded library really exports the static member");
        a.Equal(exported is not null, cell.Value is not null,
            "and a value exactly then — no_producer never arrives with a version text");

        if (exported is not null)
        {
            var independent = exported.GetValue(null)?.ToString();
            a.Equal(independent, cell.Value,
                "the wire value equals an independent reflection read of the same member");
            a.True(!string.IsNullOrWhiteSpace(independent), "and that read is a text, not an empty stand-in");
            a.NotEqual(hello.LibVersion, cell.Value!,
                "the driver version is not the library version: two planes, two readings");
            a.Equal(hello.DriverVersion?.Value, cell.Value, "the handshake emits what the producer read");
        }
        else
        {
            a.True(false, "the referenced library exports no static Version, so this build cannot answer for the cell");
            return;
        }

        var decoded = a.AsHello(a.Decode(line));
        a.True(decoded.DriverVersion is not null, "the cell round-trips as its own object");
        a.Equal(cell.State, decoded.DriverVersion!.State, "state survived");
        a.Equal(cell.Value, decoded.DriverVersion.Value, "value survived");
        a.Equal(cell.Basis, decoded.DriverVersion.Basis, "basis survived");
        a.Equal(cell.ReportedBy, decoded.DriverVersion.ReportedBy, "and the member name");

        var versionObject = ObjectOf(line, "driver_version");
        a.True(versionObject is not null, "the key is on the line once and as an object");
        a.Equal(1, Count(line, "\"driver_version\":"), "exactly one driver_version object");
        a.True(versionObject is not null && !versionObject.Contains("\"code\"", StringComparison.Ordinal),
            "it carries no win32 code — that is the probe's plane, not this one");
        a.True(versionObject!.Contains("\"self_report\":true", StringComparison.Ordinal),
            "and it marks itself as reported, like every other cell on this plane");

        // Appended, never inserted: the order P3-S-1 registered and the two objects P3-S-2 added stay
        // exactly as they were, so a peer that reads the old keys reads the same line it read before.
        a.Equal(
            string.Join(",", new[]
            {
                "msg", "proto_gen", "lib_version", "lib_version_basis", "driver_installed",
                "driver_loaded", "identity", "transport_connected", "ring0_probe", "driver_presence",
                "driver_version",
            }),
            string.Join(",", KeysOf(line)),
            "the handshake key order is the registered one with driver_version appended last");

        // The two refusals that keep this cell honest, stated as construction failures rather than as
        // comments about them.
        a.Throws(() => FrameCodec.Encode(new HelloFrame(
                FrameCodec.ProtoGeneration, hello.LibVersion, hello.LibVersionBasis,
                DriverSelfReport.Installed(), DriverSelfReport.Loaded(), IdentityWords.Unverified,
                null, null, DriverVersionReport.NoProducer(DriverSelfReport.InstalledImageBasis, "PawnIo.Version") with { Value = "1.2.3" })),
            "no_producer carrying a version text is refused, the same rule as for the booleans");
        a.Throws(() => FrameCodec.Encode(new HelloFrame(
                FrameCodec.ProtoGeneration, hello.LibVersion, hello.LibVersionBasis,
                DriverSelfReport.Installed(), DriverSelfReport.Loaded(), IdentityWords.Unverified,
                null, null, new DriverVersionReport(SelfReportStateWords.SelfReported, "   ",
                    DriverSelfReport.InstalledImageBasis, "PawnIo.Version"))),
            "and an empty reading cannot be dressed up as a reported version");
        a.Throws(() => FrameCodec.Encode(new HelloFrame(
                FrameCodec.ProtoGeneration, hello.LibVersion, hello.LibVersionBasis,
                DriverSelfReport.Installed(), DriverSelfReport.Loaded(), IdentityWords.Unverified,
                null, null, new DriverVersionReport("installed_and_ready", "2",
                    DriverSelfReport.InstalledImageBasis, "PawnIo.Version"))),
            "a third state word would be a new machine word, and this seat has no authority to mint one");
        a.Equal(0, BannedSubstrings.Scan(versionObject).Count,
            "the whole cell passes the payload ban check, value text included");

        // The seam that would have made this cell a lie: an absent export must not become a guess.
        var fromNothing = DriverVersionReport.AssertedText(null, DriverSelfReport.InstalledImageBasis, "PawnIo.Version");
        a.Equal(SelfReportStateWords.NoProducer, fromNothing.State, "a reading of nothing is a missing producer");
        a.True(fromNothing.Value is null, "and it writes no text");
        var fromBlank = DriverVersionReport.AssertedText("  ", DriverSelfReport.InstalledImageBasis, "PawnIo.Version");
        a.Equal(SelfReportStateWords.NoProducer, fromBlank.State, "so is a reading of blank");
        var spaced = DriverVersionReport.AssertedText(" 1.2.3 ", DriverSelfReport.InstalledImageBasis, "PawnIo.Version");
        a.Equal(SelfReportStateWords.SelfReported, spaced.State, "a real text is reported");
        a.Equal("1.2.3", spaced.Value, "and the payload keeps one spelling of it, without the padding");
    }

    /// The reflection read this gate makes for itself, independent of <see cref="DriverSelfReport"/>.
    /// Null means "this loaded library does not expose a public static member of that name".
    private static PropertyInfo? IndependentStaticMember(string name)
    {
        var type = LibraryIdentity.LoadedLibAssembly().GetType("LibreHardwareMonitor.PawnIo.PawnIo");
        return type?.GetProperty(name, BindingFlags.Public | BindingFlags.Static);
    }

    /// <c>driver_loaded</c> stays <c>no_producer</c> after the upgrade, and this case is the reason that
    /// is a refusal rather than laziness. It checks the **structure of the export** — the member exists,
    /// it is an instance property, and the type has no public constructor — so the claim "there is no
    /// read-only way to this fact" is measured here instead of being inherited from a document. It then
    /// checks that no live line of this project reaches for the one public way to an instance, and that
    /// the device-open probe is kept in its own object instead of being allowed to answer this cell.
    private static void C53(Assert a)
    {
        var loaded = DriverSelfReport.Loaded();
        a.Equal(SelfReportStateWords.NoProducer, loaded.State, "the shipped cell says there is no producer");
        a.True(!loaded.Value.HasValue, "and does not turn that into a boolean");
        a.Equal(DriverSelfReport.ProcessHandleBasis, loaded.Basis, "naming the plane it would have answered for");

        var type = LibraryIdentity.LoadedLibAssembly().GetType("LibreHardwareMonitor.PawnIo.PawnIo");
        a.True(type is not null, "the referenced library does expose the PawnIo type");
        if (type is null) return;

        var isLoaded = type.GetProperty("IsLoaded", BindingFlags.Public | BindingFlags.Instance);
        a.True(isLoaded is not null, "the member is exported — as an instance property");
        a.True(isLoaded is not null && !isLoaded.GetMethod!.IsStatic,
            "and it is not static, which is the whole reason a read-only producer does not exist");
        a.True(type.GetProperty("IsLoaded", BindingFlags.Public | BindingFlags.Static) is null,
            "there is no static overload to read instead");
        a.Equal(0, type.GetConstructors(BindingFlags.Public | BindingFlags.Instance).Length,
            "and the type has no public constructor, so no instance can be had without a factory call");

        a.True(DriverSelfReport.LoadedIsExported(), "exported: yes");
        a.Equal(SelfReportStateWords.NoProducer, loaded.State, "readable without loading a module: no");

        // Nothing in this project's live code reaches for the factory or for the driver itself. The
        // names below are the whole surface by which a .sys could be talked into loading: the library's
        // module factory, the two ioctl entry points, and the ioctl numbers it would use.
        var liveCode = LiveSourceText();
        a.True(liveCode is not null, "the gate can read this project's live source lines");
        if (liveCode is null) return;
        foreach (var banned in new[] { "LoadModuleFromResource", "DeviceIoControl", "IOCTL_" })
            a.False(liveCode.Contains(banned, StringComparison.Ordinal),
                $"no live line of this project mentions {banned}, let alone calls it");

        // The one instance hand-over point exists to be called by a seat that is given the device. Until
        // then its only appearance in live code is its own definition — a call site would be the moment
        // this cell stops being honest, so it is counted rather than asserted away.
        var handover = liveCode.Split('\n').Where(l => l.Contains("LoadedFromInstance(", StringComparison.Ordinal)).ToList();
        a.Equal(1, handover.Count, "the instance hand-over appears once in live code");
        a.True(handover.Count == 1 && handover[0].StartsWith("public static SelfReport", StringComparison.Ordinal),
            "and that one is the definition, not a caller: " + (handover.Count == 1 ? handover[0] : "none"));

        // The two planes stay two objects. This is the guard against the collapse the task forbids: a
        // `CreateFile` code is not `IsLoaded`, whatever a later seat decides to do with it.
        var hello = Program.BuildHelloFromRuntime(true);
        a.True(hello.Probe is not null, "the device open really ran on this build");
        a.Equal(SelfReportStateWords.NoProducer, hello.DriverLoaded.State,
            "and the loaded cell still reports no producer beside it");
        a.NotEqual(Ring0DeviceProbe.Basis, DriverSelfReport.ProcessHandleBasis,
            "the two cells name different bases, so nothing can read one as the other");
        a.NotEqual(Ring0DeviceProbe.ReportedBy, "PawnIo.IsLoaded",
            "and different reporters: one is this process, one is the library's instance member");
        // The collapse this seat was told not to commit, tested head-on rather than by counting words:
        // a hello in which the device **did** open must still carry a loaded cell that says no producer.
        // A probe-derived reading in that slot is the false statement, whatever else changes.
        var openedFrame = new HelloFrame(
            hello.ProtoGen, hello.LibVersion, hello.LibVersionBasis,
            SelfReport.NoProducer(DriverSelfReport.RegistryBasis, "PawnIo.IsInstalled"),
            DriverSelfReport.Loaded(), IdentityWords.Unverified,
            Ring0Probe.Of(Ring0ProbeWords.ChannelOpen, 0, Ring0DeviceProbe.Basis, Ring0DeviceProbe.ReportedBy),
            null, DriverVersionReport.NoProducer(DriverSelfReport.InstalledImageBasis, "PawnIo.Version"));
        var openedLine = FrameCodec.Encode(openedFrame);
        var loadedObject = ObjectOf(openedLine, "driver_loaded");
        a.True(loadedObject is not null, "the loaded cell is on the line");
        a.True(loadedObject!.Contains("\"" + SelfReportStateWords.NoProducer + "\"", StringComparison.Ordinal),
            "and a ring0_channel_open beside it does not upgrade it to a reading");
        a.False(loadedObject.Contains(Ring0DeviceProbe.Basis, StringComparison.Ordinal),
            "the loaded cell never carries the device-open basis");
    }

    /// The source of this project with comment lines removed, so a structural claim about "nothing calls
    /// this" is about code and not about the documentation that explains the refusal.
    private static string? LiveSourceText()
    {
        var files = new List<string>();
        var dir = System.IO.Path.GetDirectoryName(typeof(Program).Assembly.Location);
        if (string.IsNullOrEmpty(dir)) return null;

        var root = System.IO.Path.GetFullPath(System.IO.Path.Combine(dir, "..", "..", "..", "src"));
        if (!System.IO.Directory.Exists(root)) return null;

        files.AddRange(System.IO.Directory.GetFiles(root, "*.cs", System.IO.SearchOption.AllDirectories));
        var lines = new List<string>();
        foreach (var file in files)
            foreach (var line in System.IO.File.ReadAllLines(file))
            {
                var trimmed = line.Trim();
                if (trimmed.StartsWith("///", StringComparison.Ordinal) || trimmed.StartsWith("//", StringComparison.Ordinal))
                    continue;
                lines.Add(trimmed);
            }

        return string.Join("\n", lines);
    }

    /// The upgrade must not have cost this project a word. <c>driver_version</c> is a new **key** on a
    /// frame the peer already parses by name; every **value** on it is drawn from tables that existed
    /// before this seat, and the two contract tables the Rust side pins are untouched **by P3-S-4b**.
    /// This case is the machine-readable form of "no new machine words", next to the word counts
    /// C07/C08/C46 re-assert.
    ///
    /// P3-CLOSE-A re-read this case on 2026-10-18 because the detail count it names moved from seven to
    /// nine — not here, but on the Rust side, one day before. The claim that survives untouched is
    /// P3-S-4b's own: this seat put no word into either contract table. The three driver-plane facts it
    /// delivered (<c>driver_installed</c> self_reported, <c>driver_version</c> = the loaded image's own
    /// FileVersion <c>2.1.0.0</c>, <c>driver_loaded</c> still no_producer) do not read the detail table
    /// at all, so widening it cannot make any of them false; the cells below still measure them.
    private static void C54(Assert a)
    {
        a.Equal(2, SelfReportStateWords.All.Count,
            "the self-report state table is still the two words P3-S-1 registered — the new cell did not need a third");
        a.Equal(3, VersionBasisWords.All.Count, "the library-version basis table is unchanged too");
        a.Equal(7, StatusWords.All.Count, "and the seven source.status words are still seven");
        a.Equal(9, DetailWords.All.Count,
            "the source.detail table is the nine the Rust side spells; P3-S-4b added none of them and P3-CLOSE-A only aligned the count");

        var cell = DriverSelfReport.InstalledVersion();
        foreach (var text in new[] { "driver_version", cell.Basis, cell.ReportedBy, cell.Value ?? "absent" })
            a.Equal(0, BannedSubstrings.Scan(text).Count, "string this seat put next to the payload passes the ban table: " + text);

        a.True(SelfReportStateWords.IsPinned(cell.State), "the cell's state is a pinned word, not a new spelling");
        a.False(StatusWords.All.Contains(cell.State), "and it is not masquerading as a status word");
        a.False(DetailWords.All.Contains(cell.Basis), "nor as a detail word");

        var bare = FrameCodec.Encode(Program.BuildHelloFromRuntime(false));
        a.Equal(
            string.Join(",", new[]
            {
                "msg", "proto_gen", "lib_version", "lib_version_basis", "driver_installed",
                "driver_loaded", "identity", "transport_connected", "driver_version",
            }),
            string.Join(",", KeysOf(bare)),
            "the bare handshake is P3-S-1's eight keys plus driver_version appended, with nothing inserted between");

        // An older peer's line (no such key) still decodes: the key is optional on this side too, so the
        // handshake face this seat added cannot be the reason a connection stops working.
        var withoutCell = bare.Replace("\"" + "driver_version" + "\":", "\"driver_version_unused\":");
        var parsed = FrameCodec.Decode(withoutCell);
        a.True(parsed.Ok, "a line whose version cell is renamed still decodes");
        a.True(parsed.Ok && ((HelloFrame)parsed.Frame!).DriverVersion is null,
            "and the reader then reports no cell rather than inventing one");
        a.True(withoutCell.Contains("\"driver_version_unused\":"), "the substitution really happened");
    }

    /// P3-CLOSE-A, re-read and re-cut by P3-CLOSE-D on 2026-10-18. The two rows C08 pins into this
    /// project's table are **words, not claims**, and this case proves both halves of that sentence:
    /// * expressible — the encoder writes them, the decoder reads them back, and the sample-plane gate
    ///   accepts them. Before P3-CLOSE-A both were refused, which is what "the peer cannot say the word"
    ///   actually looked like in code;
    /// * produced — the account is now **per row and read off the shipped mapping**, because P3-CLOSE-D's
    ///   ownership ruling gave `elevation_required` its construction point (win32 `740` at the elevation
    ///   call, through `ElevationGate.ElevationDetailWord`, which is the cell
    ///   `crates/bypass-pipe/src/winerror.rs::classify` already spells the same way). Three states now have to be
    ///   told apart, and the case enumerates all three instead of remembering them: a row whose cell a
    ///   call this project really makes can reach, a row whose cell exists but has never been reached on
    ///   this machine (`elevation_refused`: the request-refused observation has never been produced), and
    ///   a row with no cell at all on this side (`connect_timed_out`). It goes red for anybody who wires
    ///   one without updating the account.
    ///
    /// It also states, with the shipped cells read back rather than paraphrased, what the true producers
    /// are and why this seat refused to invent the rest.
    private static void C55(Assert a)
    {
        var mirror = ReadRustSpellingMirror();
        a.Equal(0, mirror.Unread.Count, "the Rust declarations were read before the producer account ran");
        if (mirror.Unread.Count > 0) return;

        // (1) The two rows are exactly the tail of the Rust table, in the same order.
        var rustAdded = mirror.DetailWordsRs.Skip(DetailWords.OriginalSeven.Count).ToArray();
        a.Equal(string.Join(",", DetailWords.RowsAddedByThe2026_10_18Ruling), string.Join(",", rustAdded),
            "the rows this project appended are the rows the Rust table appended, same order");
        a.Equal(2, rustAdded.Length, "exactly two rows were added — no third word came in with them");

        // (2) Expressible on every shipped face that takes a detail word.
        foreach (var (word, code) in new[]
        {
            (DetailWords.ConnectTimedOut, Win32Codes.SemTimeout),
            (DetailWords.ElevationRequired, Win32Codes.ElevationRequired),
        })
        {
            a.True(DetailWords.IsPinned(word), $"{word} is now a pinned detail word");
            a.False(StatusWords.IsPinned(word), $"{word} is a detail, never a status word");
            a.Equal(0, BannedSubstrings.Scan(word).Count, $"{word} passes the same banned tables the Rust gate runs");

            var frame = new ErrorFrame(80, StatusWords.Transport, word, code, CodeSpaceWords.Win32, "80-" + code);
            var line = FrameCodec.Encode(frame);
            var decoded = a.AsError(a.Decode(line));
            a.Equal(word, decoded.Detail, $"{word} survives encode → decode on the error plane");
            a.Equal(code, decoded.Code, $"and the raw win32 number still travels beside {word}, unreplaced");
            a.Equal(StatusWords.Transport, decoded.Status,
                $"{word} is spellable on the transport plane, which is the plane the hand-built frame below names; "
                + "the elevation plane's own frame for elevation_required rides not_permitted, and C43/C30 are where that pairing is guarded");

            var outcome = ReadOutcome.Determined(StatusWords.Transport, word,
                Array.Empty<ChannelReading>(), new[] { "cpu/power/0/9" });
            a.Equal(word, outcome.Detail, $"{word} is also spellable on the sample plane, not only on errors");

            // Ruling ② again, on the frame this seat made legal: no verbatim error text anywhere on it.
            a.True(!line.Contains("ERROR_", StringComparison.Ordinal) && !line.Contains("The ", StringComparison.Ordinal),
                $"the line carrying {word} holds a word and a number, not a Windows message");
        }

        // (3) The construction-point account, re-cut by P3-CLOSE-D. It used to be two states ("the seven
        //     have a cell, the two new rows have none"); 740's ownership ruling gave `elevation_required`
        //     a cell, so the scan now has to say which rows a call this project really makes can reach and
        //     which it cannot. Comment lines are stripped first, so the account is about code, and the
        //     known limit of a textual scan is stated in (4b) rather than hidden: an alias line such as
        //     `ElevationActionWords.RefusedByPolicy = DetailWords.ElevationRefused` also counts as a
        //     reference, which is why the behavioural read below is the one that carries the claim.
        var live = LiveSourceText();
        a.True(live is not null, "the gate can read this project's own source to count construction points");
        if (live is null) return;

        var constToWord = typeof(DetailWords)
            .GetFields(BindingFlags.Public | BindingFlags.Static)
            .Where(f => f.IsLiteral && f.FieldType == typeof(string))
            .ToDictionary(f => f.Name, f => (string)f.GetRawConstantValue()!);
        a.Equal(9, constToWord.Count, "the detail table's own const face is nine words, which is what the scan enumerates");

        var produced = new List<string>();
        var unproduced = new List<string>();
        foreach (var (name, word) in constToWord)
        {
            // The `ReferenceEquals` style reference `DetailWords.<Name>` a construction point always
            // writes; the definition lines in Vocabulary.cs itself spell the value, not the qualified
            // name, so they cannot count for themselves.
            if (Count(live, "DetailWords." + name) > 0) produced.Add(word);
            else unproduced.Add(word);
        }

        var sorted = new Func<IEnumerable<string>, string>(ws =>
            string.Join(",", ws.OrderBy(w => w, StringComparer.Ordinal)));
        a.Equal(sorted(DetailWords.OriginalSeven.Append(DetailWords.ElevationRequired)), sorted(produced),
            "eight rows have a construction point, the last one being elevation_required via the 740 cell "
            + "this seat gave the word; the scan therefore still measures real references, not intent");
        a.Equal(DetailWords.ConnectTimedOut, sorted(unproduced),
            "exactly one row still has no construction point on this side: connect_timed_out, whose 121 cell "
            + "this seat was told not to re-cut (see (4a) below)");

        // (4) What the true producers are, read out of the shipped mappings rather than described.
        //     121: this project's classifier already has the cell, and the transport seat ruled it to
        //     `peer_busy` + `no_pending_listener`. `crates/bypass-pipe/src/winerror.rs::classify` rules the same
        //     pair to `connect_timed_out` and says explicitly that it is *not* `peer_busy`. Re-cutting
        //     this cell is a mapping decision, not a vocabulary one, so this seat registers the
        //     disagreement and leaves the cell standing.
        var waited = PipeFacts.Classify(new PipeCall(CallSiteWords.WaitNamedPipe, Win32Codes.SemTimeout));
        a.Equal(DetailWords.PeerBusy, waited.Detail, "the shipped 121 cell still answers peer_busy — untouched by this seat");
        a.NotEqual(DetailWords.ConnectTimedOut, waited.Detail,
            "so connect_timed_out has no producer here, and the cross-end disagreement is 待裁 for the main session, not quietly resolved");

        //     740: the elevation call is the only place this project can receive it, and since
        //     P3-CLOSE-D it is rendered `elevation_required` with the raw 740 beside it. That is the same
        //     pair `crates/bypass-pipe/src/winerror.rs::classify` spells the same way, which is the whole point
        //     of the ownership ruling: one code, one word, on both ends. The word it used to be rendered
        //     as is asserted against below, so a regression back to the two-word spelling cannot hide.
        var refused = ElevationGate.FromShellExecuteCode(Win32Codes.ElevationRequired);
        a.Equal(ElevationActionWords.RefusedByPolicy, refused.Action,
            "the action 5 and 740 share is unchanged: it says what the process does, not what the machine answered");
        var described = SelfRestart.DescribeAttempt(refused);
        a.Equal(DetailWords.ElevationRequired, described.Detail, "the shipped rendering of 740 is the receipt word");
        a.Equal(Win32Codes.ElevationRequired, described.Code!.Value, "with 740 travelling unreplaced");
        a.NotEqual(DetailWords.ElevationRefused, described.Detail,
            "and 740 is never fed to elevation_refused again: that word needs a request that was actually made and refused");
        a.NotEqual(DetailWords.PromptDismissed, described.Detail,
            "nor to the operator's click; the three words stay three (§8.1 item 3)");

        // (4b) The whole elevation-call mapping, read out of the shipped function rather than paraphrased,
        //      so the account of who can still spell `elevation_refused` is a measurement.
        foreach (var (code, expected) in new (int Code, string? Word)[]
        {
            (Win32Codes.ElevationRequired, (string?)DetailWords.ElevationRequired),
            (Win32Codes.AccessDenied, (string?)DetailWords.ElevationRefused),
            (Win32Codes.FileNotFound, (string?)DetailWords.PeerAbsent),
            (Win32Codes.Cancelled, (string?)DetailWords.PromptDismissed),
            (9999, null),
        })
        {
            var pair = SelfRestart.DescribeAttempt(ElevationGate.FromShellExecuteCode(code));
            a.Equal(expected, pair.Detail, $"code {code} at the elevation call describes itself as {expected ?? "no word"}");
            a.Equal(code, pair.Code!.Value, $"and keeps {code} as its own number");
            a.Equal(CallSiteWords.ShellExecuteCall, pair.CodeSource, $"attributed to the elevation call, never to another plane");
        }

        //      What is therefore *not* claimed, stated where somebody wiring a prompt could read it, and
        //      re-cut by the 2026-10-18 **site** ruling: `elevation_refused` is not "a word with no live
        //      producer". It is a word with **one** producer, at one named site — `(5, shell_execute)`
        //      through `ElevationGate.ElevationDetailWord`, which takes the site as an argument and throws
        //      for any other — and that site is on this machine, in `SelfRestart.TryRestart`, reachable
        //      from `Program.Serve` behind `--on-elevation restart`. What is still not claimed is an
        //      *observation*: the call has never been run here (no UAC prompt was raised; C39 calls only
        //      the null-target arm, which returns before any prompt), and the Rust end now has no cell for
        //      the pair at all, because it never makes the request whose refusal the word reports. The
        //      cross-end read that used to register this as 待裁 is therefore closed, and `C56` is where
        //      both ends' tables are re-read to prove it stays closed.
        a.Equal(DetailWords.ElevationRefused,
            ElevationGate.ElevationDetailWord(CallSiteWords.ShellExecuteCall, Win32Codes.AccessDenied),
            "the word's one legal pair, read directly, site and number both stated");
        a.Equal(2, Count(live ?? string.Empty, "ShellExecuteExW("),
            "and the elevation call appears in live code exactly twice — its declaration and its one call "
            + "site — so 'never observed on this machine' is a statement about runs, not about missing wiring; "
            + "a third call site would land here and force the account to be re-read");

        // (5) Widening one table did not touch the others. C10/C37 re-count their own totals, so the
        //     account below is the one this seat is responsible for.
        a.Equal(9, DetailWords.All.Count, "the detail table is nine");
        a.Equal(7, StatusWords.All.Count, "the status table is still seven");
        a.Equal(DetailWords.All.Count, DetailWords.All.Distinct().Count(), "and nine rows means nine distinct words");
    }

    /// P3-86. **The site is half of the key, and this case reads both ends' tables off disk.**
    ///
    /// Two of the nine `source.detail` rows are refusals of win32 `5`, and the 2026-10-18 ruling owns
    /// them by observation point: `elevation_refused` belongs to the elevation request, `open_refused`
    /// to an open or a create-instance of an object (and to the read / write / disconnect calls on the
    /// handle one returned), `ring0_open_failed` to the device open. What a seat may *not* do is read
    /// the number and pick a word — so every assertion below states the site as an input.
    ///
    /// It is also the falsifier for the mutation the brief names: put `shell_execute` back into the Rust
    /// open-refusal arm, or loosen `ElevationGate.ElevationDetailWord` to a number-only reading, and
    /// this is the case that goes red.
    private static void C56(Assert a)
    {
        var permissionClass = new[]
        {
            DetailWords.OpenRefused, DetailWords.ElevationRefused, DetailWords.Ring0OpenFailed,
            DetailWords.PromptDismissed, DetailWords.ElevationRequired, StatusWords.NotPermitted,
        };

        // (1) The elevation-plane mapping, enumerated over **all eleven** call sites at code 5. One site
        //     answers with the word; the other ten refuse. A catch-all `else` here is what used to let
        //     any number at all spell a refusal, so the refusals are counted, not sampled.
        var elevationWords = new List<string>();
        var refusedSites = new List<string>();
        foreach (var site in CallSiteWords.All)
        {
            try
            {
                var word = ElevationGate.ElevationDetailWord(site, Win32Codes.AccessDenied);
                elevationWords.Add(site + "=" + word);
                a.True(site == CallSiteWords.ShellExecuteCall,
                    $"only the elevation-request site may word a 5, and {site} did it as {word}");
            }
            catch (ArgumentException)
            {
                refusedSites.Add(site);
            }
        }

        a.Equal(1, elevationWords.Count, "exactly one of the eleven sites words a code 5 on the elevation plane");
        a.Equal(CallSiteWords.ShellExecuteCall + "=" + DetailWords.ElevationRefused, string.Join(",", elevationWords),
            "and the pair is (shell_execute, 5) => elevation_refused, the word's only legal producer");
        a.Equal(10, refusedSites.Count, "the other ten sites are refused by enumeration");
        a.True(refusedSites.Contains(CallSiteWords.NothingSeen),
            "including the site-less input the brief asks for: a 5 nobody attributed produces no permission word");

        // (2) The transport plane of this same end, over the same eleven sites, at the same number. The
        //     two planes are the ruling's point: `open_refused` has exactly the open-and-use sites and
        //     never the elevation one.
        var openSites = new List<string>();
        var otherDetails = new List<string>();
        foreach (var site in CallSiteWords.All)
        {
            var detail = PipeFacts.Classify(new PipeCall(site, Win32Codes.AccessDenied)).Detail;
            if (detail is null) continue;
            if (detail == DetailWords.OpenRefused) openSites.Add(site);
            else otherDetails.Add(site + "=" + detail);
        }

        a.Equal(CallSiteWords.ClientOpen + "," + CallSiteWords.CreateNamedPipe,
            string.Join(",", openSites.OrderBy(s => s, StringComparer.Ordinal)),
            "this end words a code 5 as open_refused at exactly the two open / create-instance calls");
        a.Equal(0, otherDetails.Count, "and at no other site does a 5 become any detail word here: " + string.Join(",", otherDetails));
        a.True(!openSites.Contains(CallSiteWords.ShellExecuteCall), "the elevation request is not an open, so it is not in this list");

        // (3) The no-site input, asked of **every** producer on this end: none of the six permission-class
        //     words may come out of a bare 5. This is self-proof (a) of the brief, kept as a case rather
        //     than as a run.
        var leaks = new List<string>();
        foreach (var site in new[] { CallSiteWords.NothingSeen, CallSiteWords.RegistryRead, CallSiteWords.WaitNamedPipe })
        {
            try
            {
                var word = ElevationGate.ElevationDetailWord(site, Win32Codes.AccessDenied);
                if (permissionClass.Contains(word)) leaks.Add("ElevationDetailWord/" + site + "=" + word);
            }
            catch (ArgumentException)
            {
                // the required answer
            }

            var pipeDetail = PipeFacts.Classify(new PipeCall(site, Win32Codes.AccessDenied)).Detail;
            if (pipeDetail is not null && permissionClass.Contains(pipeDetail))
                leaks.Add("PipeFacts/" + site + "=" + pipeDetail);

            foreach (var action in new[] { ElevationActionWords.RefusedByPolicy, ElevationActionWords.PromptDismissed })
            {
                try
                {
                    var frame = ElevationGate.ToErrorFrame(
                        GateInput(TokenElevationWords.Limited, false, true, false),
                        new ElevationDecision(action, 0, false, null, Win32Codes.AccessDenied),
                        40, site);
                    if (frame is not null)
                        leaks.Add("ToErrorFrame/" + action + "/" + site + "=" + frame.Status + "/" + frame.Detail);
                }
                catch (ArgumentException)
                {
                    // the guard refusing is the whole point of the ruling
                }
            }
        }

        a.Equal(0, leaks.Count, "code 5 with no elevation site is silent on every permission word: " + string.Join(",", leaks));

        // (4) The other end, read from its shipped file rather than from anyone's summary of it. The
        //     2026-10-18 defect this seat was dispatched for was a **site** claim: `winerror::classify`
        //     listed `CallSite::ShellExecuteCall` in the arm that answers `open_refused`, so the Rust
        //     client spelled an elevation request as an open while the sidecar spelled the same pair as
        //     `elevation_refused`.
        var rust = ReadSourceText(System.IO.Path.Combine("..", "crates", "bypass-pipe", "src", "winerror.rs"));
        a.True(rust is not null, "the Rust client's judgement file was read from disk");
        if (rust is null) return;

        var rustOpenSites = ReadRustClassifyArmSites(rust, "OpenRefused");
        a.True(rustOpenSites is not null,
            "the code-5 open-refusal arm was found in winerror.rs::classify, so the scan below is not comparing nothing");
        if (rustOpenSites is null) return;
        a.Equal("create_file_client,disconnect_pipe,read_pipe,write_pipe",
            string.Join(",", rustOpenSites.OrderBy(s => s, StringComparer.Ordinal)),
            "open_refused's Rust sites are the open and the uses of the handle it returned — shell_execute "
            + "is gone, which is the mutation this case exists to catch");
        a.True(!rustOpenSites.Contains("shell_execute"),
            "and the elevation-request site is not among them: one site, one word, on both ends");

        var rustDeviceSites = ReadRustClassifyArmSites(rust, "Ring0OpenFailed");
        a.True(rustDeviceSites is not null && rustDeviceSites.Length == 1 && rustDeviceSites[0] == "device_open",
            "the device open keeps its own word and its own single site: "
            + string.Join(",", rustDeviceSites ?? Array.Empty<string>()));

        //     The refusal word has no local cell on that end at all — the enum cannot name it, which is
        //     the structural half of the ownership claim, and the rows of that enum are read off the file
        //     so a ninth cannot be added without this case knowing.
        a.Equal(0, Count(rust, "LocallyDerivableDetail::ElevationRefused"),
            "the Rust local enum has no elevation_refused case anywhere in the file");
        var rustLocalWords = ReadRustAsStrWords(rust, "LocallyDerivableDetail");
        a.Equal(8, rustLocalWords.Length, "eight locally derivable details, read off the shipped as_str arms");
        a.True(!rustLocalWords.Contains(DetailWords.ElevationRefused),
            "and the refusal of an elevation request is not one of them: only the process that made the "
            + "request may say it was refused, and it says it in a frame this end decodes as a peer claim");
        a.True(DetailWords.IsPinned(DetailWords.ElevationRefused),
            "while the word itself stays a pinned row of the nine, so the peer can still send it");

        // (5) The tables this ruling was forbidden to widen are still the tables.
        a.Equal(9, DetailWords.All.Count, "nine detail rows: no third code-5 word came in with the ruling");
        a.Equal(7, StatusWords.All.Count, "seven status rows");
        a.Equal(11, CallSiteWords.All.Count, "eleven sites stay nameable, the elevation request included");
    }

    /// P3-86, second half: **is exit code 67 reachable, and what pins it?** This seat's disposition is
    /// "reachable by construction, unobserved on this machine — keep it and pin its shape", and this case
    /// is the shape: which two numbers carry it, that no decision made without an elevation call can
    /// produce it, and that the only route into it is the one guarded branch §3 of the delivery document
    /// names.
    ///
    /// It is also the coverage answer the brief demands before any deletion is even discussable: until
    /// this case existed the number itself had never been asserted. `git show HEAD:…SelfTests.cs` names
    /// `ExitElevationRefused` twice — once in `C29`'s distinct-exit *count* across four codes, once in
    /// `C43` as a field of a hand-built decision it expects to be refused — and never against the value.
    private static void C57(Assert a)
    {
        // (1) Which numbers leave with 67? Enumerated over everything the elevation call is documented or
        //     measured to return, not sampled.
        var codes = new[]
        {
            Win32Codes.Cancelled, Win32Codes.AccessDenied, Win32Codes.ElevationRequired,
            Win32Codes.FileNotFound, Win32Codes.BadNetPath, Win32Codes.BrokenPipe,
            Win32Codes.SemTimeout, Win32Codes.PipeBusy, Win32Codes.NoData,
            Win32Codes.PipeNotConnected, 0, 183, 9999,
        };
        var with67 = codes
            .Where(code => ElevationGate.FromShellExecuteCode(code).ExitCode == ElevationGate.ExitElevationRefused)
            .ToArray();
        a.Equal(ElevationGate.ExitElevationRefused, 67, "the number itself, pinned rather than paraphrased");
        a.Equal("5,740", string.Join(",", with67),
            "exactly two numbers leave with 67: the refusal of the request (5) and the machine's own "
            + "elevation receipt (740). They share what the process does next and differ only in the word.");

        //     …and each of those two still keeps its own number and its own detail word, so a shared exit
        //     code is not a merged sentence.
        foreach (var (code, word) in new[]
                 {
                     (Win32Codes.AccessDenied, DetailWords.ElevationRefused),
                     (Win32Codes.ElevationRequired, DetailWords.ElevationRequired),
                 })
        {
            var decision = ElevationGate.FromShellExecuteCode(code);
            a.Equal(ElevationGate.ExitElevationRefused, decision.ExitCode, $"{code} leaves with 67");
            a.Equal(ElevationActionWords.RefusedByPolicy, decision.Action, $"{code} is the shared action");
            a.Equal(word, ElevationGate.ElevationDetailWord(CallSiteWords.ShellExecuteCall, decision.Code),
                $"{code} still words its own sentence at the one legal site");
            a.False(decision.ParentMustExit, $"{code} hands nothing off, which is why it leaves at all");
        }

        // (2) No decision made **without** an elevation call can leave with 67. The same sixteen cells
        //     C28 builds — the four *plausible* (token view, elevation read) pairs, not a cross product
        //     that invents rows this project cannot produce and lets an impossible row carry the count.
        var gateHits = 0;
        var gateCells = 0;
        foreach (var (view, isElevated) in new[]
                 {
                     (TokenElevationWords.Elevated, (bool?)true),
                     (TokenElevationWords.Limited, false),
                     (TokenElevationWords.DefaultToken, true),
                     (TokenElevationWords.TokenNotRead, null),
                 })
            foreach (var interactive in new[] { false, true })
                foreach (var relaunched in new[] { false, true })
                {
                    gateCells++;
                    var d = ElevationGate.Decide(GateInput(view, isElevated, interactive, relaunched));
                    if (d.ExitCode == ElevationGate.ExitElevationRefused) gateHits++;
                }

        a.Equal(16, gateCells, "four plausible token pairs × two desktop states × two marker states");
        a.Equal(0, gateHits,
            "and not one of the sixteen leaves with the refusal number: 67 can only follow a call this "
            + "process actually made, which keeps it out of every automated and accidental-prompt surface");

        // (3) One number, one event. C45 already refuses duplicates inside each table; this is the row.
        var gateExits = PublicIntConstants(typeof(ElevationGate), "Exit");
        var carriers = gateExits.Where(e => e.Value == ElevationGate.ExitElevationRefused).Select(e => e.Name).ToArray();
        a.Equal("ExitElevationRefused", string.Join(",", carriers),
            "exactly one name in the elevation table carries 67, so the number states one event");
        foreach (var programExit in PublicIntConstants(typeof(Program), "Exit"))
            a.NotEqual(ElevationGate.ExitElevationRefused, programExit.Value,
                $"and Program's {programExit.Name} does not reuse it");

        // (4) The shipped route, read out of `Program.cs` rather than trusted: the call that can produce
        //     67 sits behind the operator's own `--on-elevation restart`, and the refusal branch in front
        //     of it is what keeps a consent dialog out of every automated path.
        var program = ReadProducerSource();
        a.True(program is not null, "the gate can read Program.cs");
        if (program is null) return;

        var guard = program.IndexOf("\"--on-elevation\") != \"restart\"", StringComparison.Ordinal);
        var attempt = program.IndexOf("SelfRestart.TryRestart(", StringComparison.Ordinal);
        var reported = program.IndexOf("SelfRestart.DescribeAttempt(", StringComparison.Ordinal);
        a.True(guard >= 0, "the flag guard is in the serve face");
        a.True(attempt > guard, "the restart attempt comes after it, never before");
        a.True(reported > attempt, "and the word-and-site report comes after the attempt it reports");
        a.True(program.Substring(guard, attempt - guard).Contains("ExitRefused", StringComparison.Ordinal),
            "the branch between them refuses with Program's own number: no flag means no prompt and no 67");
        a.Equal(1, Count(program, "SelfRestart.TryRestart("), "exactly one call site reaches the elevation attempt");
        a.True(program.Substring(attempt).Contains("ElevationGate.ExitCodeFor(attempt)", StringComparison.Ordinal),
            "and the decision it returns is what the process leaves with — that is the whole reachability of 67");

        // (5) Live-code reach of the mapping, counted so "unobserved on this machine" stays a statement
        //     about runs and not about unwired code.
        var live = LiveSourceText();
        a.True(live is not null, "the gate can read this project's live source");
        a.Equal(2, Count(live ?? string.Empty, "FromShellExecuteCode("),
            "declaration plus one caller: the elevation call's number is judged in exactly one place");
        a.Equal(2, Count(live ?? string.Empty, "TryRestart("), "declaration plus the one Serve call");
        a.Equal(2, Count(live ?? string.Empty, "DescribeAttempt("),
            "declaration plus the one Serve call: the elevation plane's word-and-site report has a shipped "
            + "caller, so it is not a face only this gate can reach (which is the shape of dead wiring this "
            + "wave has already caught twice)");
        a.Equal(3, Count(live ?? string.Empty, "ExitElevationRefused"),
            "the declaration and the two arms that hand it out — a fourth would be a new event wearing 67");
        a.True(Count(live ?? string.Empty, "ElevationDetailWord(") >= 3,
            "the site-owning mapping is declared and called on the shipped plane, not declared only");
    }

    /// <summary>
    /// The forensic shape, replayed against the shipped emitter: a reader that never returns must not
    /// keep <c>hello</c> or the samples off the wire. The sequence driven here is
    /// <see cref="Program.EmitConnection"/> — the same body <see cref="Program.ServeLoop"/> runs for
    /// every connection — so the case is about the production ordering, not a copy of it. The clock is
    /// fake and advanced by the close-wait delegate; no real 450 ms sleep is spent. The expected answer
    /// for every tick is the closed set's only "no current reading" cell, <c>never_tried</c>, with no
    /// channels, no absent ids, no detail and update sequence zero: exactly what the host codec accepts.
    /// </summary>
    private static void C58(Assert a)
    {
        var clock = new FakeClock();
        var source = new BlockingReadSource();
        using var pump = new SamplePump(source, new[] { "cpu/power/0/0" }, clock, 450);
        pump.Start();

        try
        {
            a.True(source.WaitForCall(2000), "the pump put one read on its background thread");
            a.True(!pump.WaitForReading(100), "an unfinished read is not a reading, so nothing is published yet");

            var lines = new List<string>();
            var waits = 0;
            var failures = Program.EmitConnection(
                FrameCodec.EncodeLine(Program.BuildHelloFromRuntime(false)),
                pump,
                line => { lines.Add(line); return true; },
                span =>
                {
                    waits++;
                    clock.Ms += (long)span.TotalMilliseconds;
                    return waits >= 4;
                });

            a.Equal(0, failures, "every scheduled write went out while the reader was parked");
            a.Equal(5, lines.Count, "the peer got hello plus four samples on the 450 ms cadence");
            a.Equal(MsgTagWords.Hello, a.Decode(lines[0]).Frame!.Tag, "the first line is still the handshake");

            for (var i = 1; i < lines.Count; i++)
            {
                var sample = a.AsSample(a.Decode(lines[i]));
                a.Equal(SamplePump.NoReadingStatusWord, sample.Status,
                    "the honest no-reading word, not a zero and not silence");
                a.Equal(StatusWords.NeverTried, sample.Status, "the constant and the pinned table agree");
                a.Equal(0, sample.Channels.Count, "and no sensor value is invented for it");
                a.Equal(0, sample.AbsentChannels.Count, "nor is a node claimed absent");
                a.True(sample.Detail is null, "no failure detail is borrowed for an unfinished read");
                a.Equal(0L, sample.UpdateSeq, "no Update() backs the honest line");
                a.Equal(450L, sample.PlannedTickMs, "the cadence it was asked to keep still rides the line");
                a.Equal(i == 1 ? (long?)null : 450L, sample.TickMs,
                    "the first reply omits tick_ms and later replies report the measured interval");
            }

            // The behavioural case above is only about the shipped loop if the serve face really uses
            // it. Pin the wiring too: no read call on the serve thread, and the tested emitter is the
            // one body ServeLoop runs.
            var program = ReadSourceText(System.IO.Path.Combine("src", "Program.cs"));
            a.True(program is not null, "the gate can read the serve face");
            if (program is not null)
            {
                var start = program.IndexOf("public static int ServeLoop(", StringComparison.Ordinal);
                var end = program.IndexOf("public static int EmitConnection(", StringComparison.Ordinal);
                a.True(start >= 0 && end > start, "ServeLoop and the emitter it delegates to were located");
                if (start >= 0 && end > start)
                {
                    var serveBody = program.Substring(start, end - start);
                    a.False(serveBody.Contains("ReadOnce(", StringComparison.Ordinal),
                        "the serve loop never calls the hardware read itself");
                    a.True(serveBody.Contains("EmitConnection(", StringComparison.Ordinal),
                        "it delegates the connection to the body this case just exercised");
                    a.True(serveBody.Contains("pump.Start()", StringComparison.Ordinal),
                        "and starts the background reader that owns the blocking call");
                }
            }
        }
        finally
        {
            source.Release();
        }
    }

    /// <summary>
    /// The other half: a completed reading is served on every tick, with its own value and update bit,
    /// and the exact staleness bound is pinned. The reading completes at fake <c>t = 0</c>; the session
    /// runs three 450 ms waits, so the last sample is written at 900 ms and the clock ends at 1350 ms.
    /// At exactly 1350 ms (three planned ticks) the reading is still served; one millisecond later it is
    /// withdrawn and the line says <c>never_tried</c> instead of repeating an old number.
    /// </summary>
    private static void C59(Assert a)
    {
        var clock = new FakeClock();
        var source = new OneReadingSource(42.5);
        using var pump = new SamplePump(source, new[] { "cpu/power/0/0" }, clock, 450);
        pump.Start();

        try
        {
            a.True(pump.WaitForReading(2000), "the completed reading reached the snapshot slot");
            a.Equal(3, SamplePump.StaleAfterTicks, "the documented bound is three planned ticks");

            var lines = new List<string>();
            var waits = 0;
            var failures = Program.EmitConnection(
                FrameCodec.EncodeLine(Program.BuildHelloFromRuntime(false)),
                pump,
                line => { lines.Add(line); return true; },
                span =>
                {
                    waits++;
                    clock.Ms += (long)span.TotalMilliseconds;
                    return waits >= 3;
                });

            a.Equal(0, failures, "the session wrote hello and every sample");
            a.Equal(4, lines.Count, "hello plus three ticks");
            a.Equal(MsgTagWords.Hello, a.Decode(lines[0]).Frame!.Tag, "hello still leads");

            for (var i = 1; i < lines.Count; i++)
            {
                var sample = a.AsSample(a.Decode(lines[i]));
                a.Equal(StatusWords.Live, sample.Status, "the completed reading is served inside the bound");
                a.Equal(1, sample.Channels.Count, "carrying the node the source returned");
                a.Equal("cpu/power/0/0", sample.Channels[0].Id, "with the requested id");
                a.Equal(42.5, sample.Channels[0].Value, "and the value the stub returned, not a fabricated one");
                a.Equal(UnitWords.Watt, sample.Channels[0].Unit, "with the unit the source gave it");
                a.Equal(sample.UpdateSeq, sample.Channels[0].FromUpdateSeq!.Value,
                    "the measured bit is this reading's update");
            }

            a.Equal(1350L, clock.Ms, "three 450 ms ticks have elapsed since the reading completed");
            var atBound = a.AsSample(a.Decode(pump.NextSampleLine()));
            a.Equal(StatusWords.Live, atBound.Status, "a reading exactly three ticks old is still served");
            a.Equal(42.5, atBound.Channels[0].Value, "and still carries the completed value");

            clock.Ms += 1;
            var stale = a.AsSample(a.Decode(pump.NextSampleLine()));
            a.Equal(SamplePump.NoReadingStatusWord, stale.Status,
                "one millisecond past the bound the word is never_tried");
            a.Equal(0, stale.Channels.Count, "the stale value is withdrawn instead of repeated");
            a.Equal(0, stale.AbsentChannels.Count, "and no absence is claimed");
            a.Equal(0L, stale.UpdateSeq, "because no update backs this line");
        }
        finally
        {
            source.Release();
        }
    }

    /// <summary>
    /// The shape the host really consumes, read off its own sources each run: the status word set from
    /// `words.rs::STATUS_WORDS`, the one id from `source_state.rs::POWER_CHANNELS`, and the required
    /// sample keys from `codec.rs::read_sample`'s own <c>require_*</c>/<c>missing</c> calls. The stub
    /// passes a temperature ahead of the power sensors on purpose — with an index over the whole sensor
    /// array, the package-power node would be named <c>cpu/power/0/1</c> and the host would see an
    /// absent node, which is exactly the shape that produced "connected, no reading" without a fault.
    /// </summary>
    private static void C60(Assert a)
    {
        var host = ReadRustHostContract();
        a.Equal(0, host.Unread.Count, "the host's status/channel/sample declarations were read from disk: " + string.Join(",", host.Unread));
        if (host.Unread.Count > 0) return;

        a.Equal(6, host.SampleRequiredKeys.Length, "codec.rs::read_sample's required keys were parsed, not defaulted");
        a.True(host.PowerChannelCount > 0, "POWER_CHANNELS' [&str; N] declaration was parsed");
        a.Equal(host.PowerChannelCount, host.PowerChannels.Length, "POWER_CHANNELS' declared width matches its words");
        a.Equal(1, host.PowerChannels.Length, "the host consumes one power channel today");
        if (host.PowerChannels.Length != 1) return;
        a.Equal("cpu/power/0/0", host.PowerChannels[0], "and the walker must name that exact id");
        a.True(host.StatusWords.Contains(StatusWords.Live), "the host's status table carries the live word this side emits");

        var named = SensorIdScheme.NameInOrder("cpu", 0, new (LibreHardwareMonitor.Hardware.SensorType, float?)[]
        {
            (LibreHardwareMonitor.Hardware.SensorType.Temperature, 54.0f),
            (LibreHardwareMonitor.Hardware.SensorType.Power, 42.5f),
            (LibreHardwareMonitor.Hardware.SensorType.Power, 20.0f),
            (LibreHardwareMonitor.Hardware.SensorType.Load, 7.0f),
        });
        a.Equal("cpu/temperature/0/0", named[0].Id, "the first temperature keeps its own type index");
        a.Equal("cpu/power/0/0", named[1].Id, "the first power sensor is the package, not the array's first sensor");
        a.Equal("cpu/power/0/1", named[2].Id, "the second power sensor is index one inside its own type");
        a.Equal("cpu/load/0/0", named[3].Id, "a later type starts at zero again");
        a.Equal(UnitWords.Watt, named[1].Unit, "power's unit word is the w the host checks");

        a.Equal("cpu_power", LhmComputerBackend.ThermalRole(LibreHardwareMonitor.Hardware.HardwareType.Cpu,
            LibreHardwareMonitor.Hardware.SensorType.Power, "CPU Package"), "package power is a candidate");
        a.Equal("gpu_power", LhmComputerBackend.ThermalRole(LibreHardwareMonitor.Hardware.HardwareType.GpuNvidia,
            LibreHardwareMonitor.Hardware.SensorType.Power, "GPU Total Board Power"), "total board power is a candidate");
        a.Equal("gpu_temperature", LhmComputerBackend.ThermalRole(LibreHardwareMonitor.Hardware.HardwareType.GpuAmd,
            LibreHardwareMonitor.Hardware.SensorType.Temperature, "GPU Core"), "GPU core temperature is independent of power");
        a.True(LhmComputerBackend.ThermalRole(LibreHardwareMonitor.Hardware.HardwareType.GpuNvidia,
            LibreHardwareMonitor.Hardware.SensorType.Power, "GPU Core") is null, "a per-rail reading is outside the GPU total role");
        a.True(LhmComputerBackend.ThermalRole(LibreHardwareMonitor.Hardware.HardwareType.GpuIntel,
            LibreHardwareMonitor.Hardware.SensorType.Temperature, "GPU Core") is null, "Intel GPU stays outside the discrete heat role");

        var cpuOnly = LhmComputerBackend.CpuOnly();
        a.True(cpuOnly.IsCpuEnabled, "the CPU-only baseline enables the CPU");
        a.False(cpuOnly.IsGpuEnabled || cpuOnly.IsMotherboardEnabled || cpuOnly.IsMemoryEnabled ||
                cpuOnly.IsControllerEnabled || cpuOnly.IsNetworkEnabled || cpuOnly.IsStorageEnabled ||
                cpuOnly.IsBatteryEnabled || cpuOnly.IsPsuEnabled || cpuOnly.IsPowerMonitorEnabled,
            "every other hardware class is off, including the three that used to be on");

        // The driver fact the sample path passes must be able to say **true**. `ImpliesNotInstalled`
        // is false only for both-absent and null everywhere else, so using it as `driverInstalled`
        // made the classifier's live cell unreachable on a machine that has the driver.
        var present = DriverPresence.Of(PresenceFactWords.ServicePresent, PresenceFactWords.StorePresent,
            DriverPresenceProbe.Basis, DriverPresenceProbe.ReportedBy);
        a.Equal(true, DriverPresenceProbe.Installed(present)!, "either existence read finding the driver is installed=true");
        var absent = DriverPresence.Of(PresenceFactWords.ServiceAbsent, PresenceFactWords.StoreAbsent,
            DriverPresenceProbe.Basis, DriverPresenceProbe.ReportedBy);
        a.Equal(false, DriverPresenceProbe.Installed(absent)!, "only both-absent answers installed=false");
        var halfPresent = DriverPresence.Of(PresenceFactWords.ServicePresent, PresenceFactWords.StoreNotRead,
            DriverPresenceProbe.Basis, DriverPresenceProbe.ReportedBy);
        a.Equal(true, DriverPresenceProbe.Installed(halfPresent)!, "one present half is enough to be installed");
        var unread = DriverPresence.Of(PresenceFactWords.ServiceNotRead, PresenceFactWords.StoreNotRead,
            DriverPresenceProbe.Basis, DriverPresenceProbe.ReportedBy);
        a.True(DriverPresenceProbe.Installed(unread) is null, "two unread halves say no fact at all");

        // A measured number is the stronger evidence: it came out of the read after the pre-probe, and
        // a probe that failed (or ran before the library opened its channel) must not veto it.
        var measured = new[] { new LhmSensor(host.PowerChannels[0], 12.0, UnitWords.Watt) };
        using (var evidence = new LhmTreeWalker(new FixedSensorsBackend(measured), true, false, 1000, 1000))
        {
            var outcome = evidence.ReadOnce(host.PowerChannels, 3);
            a.Equal(StatusWords.Live, outcome.Status!, "a measured number outranks the pre-probe's ring0 word");
            a.Equal(1, outcome.Channels.Count, "and the number reaches the outcome");
        }

        using (var unknownDriver = new LhmTreeWalker(new FixedSensorsBackend(measured), null, null, 1000, 1000))
            a.Equal(StatusWords.Live, unknownDriver.ReadOnce(host.PowerChannels, 4).Status!,
                "nor can a missing driver fact hide a measured number");

        const string heatId = "heat/cpu_power/intelcpu/0/0";
        var previousDevices = "{}";
        var gpu = ChannelReading.Measured("heat/gpu_power/gpu-nvidia/0/0", 25, UnitWords.Watt, 1)
            with { PhysicalDeviceId = "PCI-A" };
        a.True(Program.HeatDeviceUpdate(new[] { gpu }, ref previousDevices)!.Contains("PCI-A"), "first device map");
        a.True(Program.HeatDeviceUpdate(new[] { gpu }, ref previousDevices) is null, "unchanged map is silent");
        var replacement = gpu with { PhysicalDeviceId = "PCI-B" };
        a.True(Program.HeatDeviceUpdate(new[] { replacement }, ref previousDevices)!.Contains("PCI-B"), "same path, new GPU");
        var cleared = Program.HeatDeviceUpdate(Array.Empty<ChannelReading>(), ref previousDevices);
        a.Equal("{}", ((DiagFrame)a.Decode(cleared!).Frame!).Text, "missing identity clears the earlier GPU");
        const string displayName = "水冷 CPU · CPU Package";
        var namedSensors = new[] { measured[0], new LhmSensor(heatId, 12.0, UnitWords.Watt, displayName) };
        using (var namedWalker = new LhmTreeWalker(new FixedSensorsBackend(namedSensors), true, true, 1000, 1000))
        using (var namedPump = new SamplePump(namedWalker, host.PowerChannels, new FakeClock(), 1000))
        {
            namedPump.Start();
            a.True(namedPump.WaitForReading(2000), "named heat source produced a reading");
            var emitted = new List<string>();
            var waits = 0;
            Program.EmitConnection(FrameCodec.EncodeLine(Program.BuildHelloFromRuntime(false)), namedPump,
                line => { emitted.Add(line); return true; }, _ => ++waits == 2);
            a.Equal(4, emitted.Count, "hello, one catalogue and two samples");
            var catalogue = (DiagFrame)a.Decode(emitted[1]).Frame!;
            a.Equal("heat_names", catalogue.DiagId, "heat catalogue is a diagnostic");
            a.Equal(displayName, JsonSerializer.Deserialize<Dictionary<string, string>>(catalogue.Text)![heatId],
                "the original device and sensor names round-trip");
            a.Equal(heatId, a.AsSample(a.Decode(emitted[2])).Channels[1].Id, "sample keeps the original channel ID");
            a.False(emitted[2].Contains("Package", StringComparison.Ordinal), "display text stays in the catalogue");
        }

        var silent = new[] { new LhmSensor(host.PowerChannels[0], null, UnitWords.Watt) };
        using (var noNumber = new LhmTreeWalker(new FixedSensorsBackend(silent), true, false, 1000, 1000))
            a.Equal(StatusWords.Ring0ChannelMissing, noNumber.ReadOnce(host.PowerChannels, 5).Status!,
                "with no number, the driver words still say why nothing was seen");

        var program = ReadSourceText(System.IO.Path.Combine("src", "Program.cs"));
        a.True(program is not null, "the gate can read the face that chooses the sample source");
        if (program is not null)
        {
            a.False(program.Contains("allHardwareClasses: true", StringComparison.Ordinal),
                "the sample path never asks the walker for the full enumeration");
            a.True(program.Contains("new LhmComputerBackend(allHardware, heatSources)", StringComparison.Ordinal),
                "the one all-class backend is built by the lhm-tree diagnostic flag");
            a.True(program.Contains("HasFlag(args, \"--heat-sources\")", StringComparison.Ordinal),
                "the tree diagnostic can request named heat candidates");
            a.True(program.Contains("sensor.Id.StartsWith(\"heat/\"", StringComparison.Ordinal),
                "heat candidate names stay on the diagnostic face");
            a.True(program.Contains("DriverPresenceProbe.Installed(presence)", StringComparison.Ordinal),
                "the sample path asks the installed question, not the not-installed one");
            a.False(program.Contains("DriverPresenceProbe.ImpliesNotInstalled(presence),", StringComparison.Ordinal),
                "the narrower probe result is not passed as the driver-installed fact");
        }

        using var walker = new LhmTreeWalker(new FixedSensorsBackend(named), true, true, 1000, 1000);
        using var pump = new SamplePump(walker, host.PowerChannels, new FakeClock(), 1000);
        pump.Start();
        a.True(pump.WaitForReading(2000), "the bounded pass produced a snapshot");
        if (!pump.WaitForReading(0)) return;

        var sample = a.AsSample(a.Decode(pump.NextSampleLine()));
        a.Equal(StatusWords.Live, sample.Status!, "a harvested pass is live");
        a.True(host.StatusWords.Contains(sample.Status!), "and that word is the host's own status-table word");
        a.Equal(1, sample.Channels.Count, "one channel reaches the line");
        a.Equal(host.PowerChannels[0], sample.Channels[0].Id, "with the exact id the host sums");
        a.Equal(ValidityWords.Measured, sample.Channels[0].Validity, "measured, so the host may use the number");
        a.Equal(42.5, sample.Channels[0].Value!.Value, "carrying the library's number, not a default");
        a.Equal(UnitWords.Watt, sample.Channels[0].Unit!, "in the unit word the host checks");
        a.Equal(sample.UpdateSeq, sample.Channels[0].FromUpdateSeq!.Value, "from this pass's update");
        a.Equal(0, sample.AbsentChannels.Count, "and the node is not also claimed absent");

        var keys = KeysOf(FrameCodec.Encode(sample));
        foreach (var required in host.SampleRequiredKeys)
            a.True(keys.Contains(required), "the host codec's required sample key is present: " + required);
        foreach (var key in keys)
            a.True(host.SampleRequiredKeys.Contains(key) || key == "msg" || key == "tick_ms" || key == "detail",
                "no key outside the host's sample shape: " + key);
    }

    /// <summary>
    /// Both stages that can park are bounded, and the bound is the walker's number rather than the
    /// library's. An open that has not returned starts no update; an update that has not returned is
    /// never joined by a second pass; and the pump keeps writing the honest <c>never_tried</c> line for
    /// every tick it serves while the pass is parked.
    /// </summary>
    private static void C61(Assert a)
    {
        var ids = new[] { "cpu/power/0/0" };

        var openGate = new BlockingOpenBackend();
        try
        {
            using (var walker = new LhmTreeWalker(openGate, true, true, 60, 60))
            {
                var started = Environment.TickCount64;
                var outcome = walker.ReadOnce(ids, 1);
                var elapsed = Environment.TickCount64 - started;
                a.True(!outcome.IsDetermined, "an open that has not returned is not a reading");
                a.Equal(LhmStageWords.Open, walker.LastStage, "the parked stage is recorded by name");
                a.True(elapsed >= 40, "the walker waited for its own deadline");
                a.True(elapsed < 2000, "but the deadline is the walker's number, not the library's 75 s");
                a.Equal(1, openGate.OpenCalls, "exactly one open task");
                a.Equal(0, openGate.UpdateCalls, "and no update is started behind an unopened computer");

                a.True(!walker.ReadOnce(ids, 2).IsDetermined, "the next attempt still has no reading");
                a.Equal(1, openGate.OpenCalls, "and never a second open while the first is in flight");
            }
        }
        finally
        {
            openGate.Release();
        }

        var updateGate = new BlockingUpdateBackend();
        try
        {
            var clock = new FakeClock();
            using var walker = new LhmTreeWalker(updateGate, true, true, 60, 60);
            using var pump = new SamplePump(walker, ids, clock, 50);
            pump.Start();

            var started = Environment.TickCount64;
            var first = walker.ReadOnce(ids, 1);
            var elapsed = Environment.TickCount64 - started;
            a.True(!first.IsDetermined, "an update that has not returned is not a reading");
            a.Equal(LhmStageWords.Update, walker.LastStage, "the update stage is recorded, not a borrowed status word");
            a.True(elapsed >= 40 && elapsed < 2000, "bounded by the update deadline");
            a.Equal(1, updateGate.UpdateCalls, "one pass in flight");

            a.True(!walker.ReadOnce(ids, 2).IsDetermined, "the next attempt still has no reading");
            a.Equal(1, updateGate.UpdateCalls, "and the walker never starts a second pass beside the parked one");

            for (var i = 0; i < 3; i++)
            {
                var sample = a.AsSample(a.Decode(pump.NextSampleLine()));
                a.Equal(StatusWords.NeverTried, sample.Status, "a never-returning pass keeps the honest no-reading word");
                a.Equal(0, sample.Channels.Count, "no value is invented for it");
                a.Equal(0, sample.AbsentChannels.Count, "nor is an absence claimed");
                a.Equal(0L, sample.UpdateSeq, "because no completed update backs the line");
            }
        }
        finally
        {
            updateGate.Release();
        }
    }

    /// <summary>
    /// The other side of the deadline: a pass that times out can still finish, and when it does its
    /// reading is harvested by the next attempt rather than dropped with the timeout. The emitted
    /// sequence crosses from <c>never_tried</c> to <c>live</c> exactly once and stays there.
    /// </summary>
    private static void C62(Assert a)
    {
        var host = ReadRustHostContract();
        a.Equal(0, host.Unread.Count, "the host's channel declaration was read from disk: " + string.Join(",", host.Unread));
        if (host.Unread.Count > 0) return;
        if (host.PowerChannels.Length != 1) { a.Equal(1, host.PowerChannels.Length, "one power channel"); return; }

        var backend = new SlowThenLiveBackend(42.5);
        try
        {
            using var walker = new LhmTreeWalker(backend, true, true, 100, 60);
            using var pump = new SamplePump(walker, host.PowerChannels, new FakeClock(), 50);
            pump.Start();

            a.True(backend.WaitForUpdate(2000), "the first pass reached the backend");
            var before = new List<string>();
            for (var i = 0; i < 3; i++)
                before.Add(a.AsSample(a.Decode(pump.NextSampleLine())).Status!);
            a.True(before.All(word => word == StatusWords.NeverTried),
                "every line written before the pass finishes is never_tried");

            backend.Release();
            a.True(pump.WaitForReading(2000), "the late pass became the newest reading");

            var transitions = 0;
            var previous = before[before.Count - 1];
            for (var i = 0; i < 4; i++)
            {
                var sample = a.AsSample(a.Decode(pump.NextSampleLine()));
                if (sample.Status == StatusWords.Live && previous != StatusWords.Live)
                    transitions++;
                previous = sample.Status;
                if (sample.Status == StatusWords.Live)
                {
                    a.Equal(1, sample.Channels.Count, "the live line carries the channel the pass harvested");
                    a.Equal(host.PowerChannels[0], sample.Channels[0].Id, "under the host's own id");
                    a.Equal(42.5, sample.Channels[0].Value!.Value, "and the value the late pass returned");
                }
            }
            a.Equal(1, transitions, "the slow-then-completing pass becomes live exactly once");
        }
        finally
        {
            backend.Release();
        }
    }

    /// <summary>
    /// The operator is the only one who can run the elevated binary, so the log line is the evidence
    /// face: every line starts with <c>[lhm]</c>, carries the stage, the phase, elapsed milliseconds and
    /// a sensor count, and a timeout that repeats while idle is held to one line per second.
    /// </summary>
    private static void C63(Assert a)
    {
        using var writer = new System.IO.StringWriter();
        using var diagnostics = new LhmDiagnostics(writer, null);

        a.True(diagnostics.Emit(LhmStageWords.Update, LhmPhaseWords.Timeout, 5000, 0, throttle: true),
            "the first timeout line goes out");
        a.False(diagnostics.Emit(LhmStageWords.Update, LhmPhaseWords.Timeout, 5001, 0, throttle: true),
            "a repeated timeout inside one second is held back while idle");
        a.False(diagnostics.Emit(LhmStageWords.Update, LhmPhaseWords.Start, 0, 0, throttle: true),
            "the same stage's bucket covers its start line too, so idle never writes two lines a second");
        a.True(diagnostics.Emit(LhmStageWords.Update, LhmPhaseWords.Done, 42, 17, throttle: false),
            "a completed pass is never held back");

        var lines = writer.ToString().Split('\n', StringSplitOptions.RemoveEmptyEntries);
        a.Equal(2, lines.Length, "one throttled timeout plus the unthrottled done");
        foreach (var line in lines)
        {
            a.True(line.StartsWith(LhmDiagnostics.Prefix + " ", StringComparison.Ordinal),
                "every line carries the operator prefix");
            a.True(line.Contains("stage=" + LhmStageWords.Update, StringComparison.Ordinal), "and names the stage");
            a.True(line.Contains("elapsed_ms=", StringComparison.Ordinal), "with an elapsed millisecond count");
            a.True(line.Contains("sensors=", StringComparison.Ordinal), "and a sensor count");
        }
        a.True(lines[1].Contains("elapsed_ms=42", StringComparison.Ordinal), "the done line reports its pass time");
        a.True(lines[1].Contains("sensors=17", StringComparison.Ordinal), "and the count it harvested");
    }

    /// <summary>
    /// The reply loop must write a sample while its close watcher is watching. The watcher used to park
    /// in <c>ReadFile</c>; on a synchronous duplex handle that pending read serialized the reply
    /// thread's <c>WriteFile</c>, so a real client received <c>hello</c> and then nothing — the GUI's
    /// 「已连接 · 暂无读数」. This case drives the shipped <see cref="Program.ServeLoop"/> over a real
    /// pipe and requires two samples after the handshake (the second lands after a tick, when a
    /// blocking watcher is certainly parked); with the old watcher it times out on the sample read.
    /// </summary>
    private static void C64(Assert a)
    {
        if (!OperatingSystem.IsWindows())
        {
            a.True(false, "this case needs a real named pipe, so a non-windows runtime cannot answer it");
            return;
        }

        var view = TokenFacts.Read();
        a.True(!string.IsNullOrEmpty(view.LogonSid), "the token handed the logon SID the pipe ACL binds");
        if (string.IsNullOrEmpty(view.LogonSid)) return;

        var pipeName = PipeSeam.DefaultPipeName + "-c64-" + Environment.ProcessId;
        var creation = PipeServerFactory.Create(pipeName, PipeAclCompiler.MinimalSpec(view.LogonSid));
        a.True(creation.Succeeded,
            "the serve path's own pipe was created, code=" + (creation.Call?.Code?.ToString() ?? "none"));
        if (!creation.Succeeded) return;

        using var server = creation.Server!;
        var serveExit = -1;
        var serve = new Thread(() =>
        {
            try
            {
                serveExit = Program.ServeLoop(server, 1, new[] { "serve", "--tick-ms", "100" });
            }
            catch (Exception)
            {
                serveExit = -2;
            }
        })
        {
            IsBackground = true,
            Name = "c64-serve",
        };
        serve.Start();

        var client = RawPipeClient.Open(pipeName, RawPipeClient.IndividualReadWrite);
        a.Equal(0, client.Code, "the client the GUI shape uses connects to the serve loop");
        if (client.Handle is null)
        {
            serve.Join(3000);
            return;
        }

        var hello = PipeIo.ReadLine(client.Handle, out var helloCode);
        a.Equal(0, helloCode, "the handshake is readable");
        a.True(hello is not null && FrameCodec.Decode(hello).Ok, "and it decodes");

        string? sample = null;
        var sampleCode = 0;
        var samples = new List<string>();
        var reader = new Thread(() =>
        {
            for (var i = 0; i < 2; i++)
            {
                var line = PipeIo.ReadLine(client.Handle, out sampleCode);
                if (line is null)
                    break;
                samples.Add(line);
                if (i == 0)
                    sample = line;
            }
        })
        {
            IsBackground = true,
            Name = "c64-reader",
        };
        reader.Start();
        var received = reader.Join(2500);
        a.True(received,
            "two samples follow hello while the close watcher runs; a blocking watcher read parks the reply thread's writes");
        if (received)
        {
            a.Equal(0, sampleCode, "the sample read completed");
            a.Equal(2, samples.Count, "the reply loop kept its cadence beside the watcher");
            a.True(sample is not null && sample.Contains("\"msg\":\"sample\"", StringComparison.Ordinal),
                "the line is a sample");
        }

        client.Handle.Dispose();
        reader.Join(2000);
        a.True(serve.Join(5000), "the serve loop left after the peer closed");
        a.True(serveExit == Program.ExitOk, "one clean round exits ok, got " + serveExit);
    }

    /// <summary>
    /// R-A7. The cadence is an operator-supplied number, and its absence used to be an
    /// <c>ArgumentException</c> thrown from inside the serve loop: `Main` has no catch, so the process
    /// exited with a runtime number outside this project's table, and because the throw unwound before
    /// the loop's <c>using</c>, the pipe instance the caller handed in was never released. The case pins
    /// all three halves: exit 64, one stable word on stderr, and an instance whose handle is closed —
    /// which is also why the same pipe name can be created again (the factory asks for
    /// <c>FILE_FLAG_FIRST_PIPE_INSTANCE</c>, so a leaked instance would fail that create).
    /// </summary>
    private static void C65(Assert a)
    {
        if (!OperatingSystem.IsWindows())
        {
            a.True(false, "this case needs a real named pipe, so a non-windows runtime cannot answer it");
            return;
        }

        var view = TokenFacts.Read();
        a.True(!string.IsNullOrEmpty(view.LogonSid), "the token handed the logon SID the pipe ACL binds");
        if (string.IsNullOrEmpty(view.LogonSid)) return;

        var spec = PipeAclCompiler.MinimalSpec(view.LogonSid);
        var pipeName = PipeSeam.DefaultPipeName + "-c65-" + Environment.ProcessId;
        var creation = PipeServerFactory.Create(pipeName, spec);
        a.True(creation.Succeeded,
            "the serve path's own pipe was created, code=" + (creation.Call?.Code?.ToString() ?? "none"));
        if (!creation.Succeeded) return;

        var server = creation.Server!;
        var exit = int.MinValue;
        var stderr = new System.IO.StringWriter();
        var previous = Console.Error;
        try
        {
            Console.SetError(stderr);
            exit = Program.ServeLoop(server, 1, new[] { "serve" });
        }
        catch (Exception ex)
        {
            a.True(false, "a refused cadence is a code, not a throw; got " + ex.GetType().Name);
        }
        finally
        {
            Console.SetError(previous);
        }

        a.Equal(Program.ExitRefused, exit, "a missing --tick-ms leaves with 64, inside the documented set");
        a.True(stderr.ToString().Contains("tick_ms_missing_or_not_positive", StringComparison.Ordinal),
            "and names the reason on stderr");
        a.True(server.Handle.IsClosed, "the instance was released on the refusal branch, not leaked");

        var again = PipeServerFactory.Create(pipeName, spec);
        a.True(again.Succeeded,
            "the same pipe name is free again, code=" + (again.Call?.Code?.ToString() ?? "none"));
        again.Server?.Dispose();

        // A number that parses but cannot be a cadence is the same refusal, on the same branch.
        var zero = PipeServerFactory.Create(pipeName, spec);
        a.True(zero.Succeeded, "a fresh instance for the non-positive case was created");
        if (!zero.Succeeded) return;

        var zeroServer = zero.Server!;
        var zeroExit = int.MinValue;
        try
        {
            Console.SetError(System.IO.TextWriter.Null);
            zeroExit = Program.ServeLoop(zeroServer, 1, new[] { "serve", "--tick-ms", "0" });
        }
        catch (Exception ex)
        {
            a.True(false, "--tick-ms 0 threw " + ex.GetType().Name + " instead of returning a code");
        }
        finally
        {
            Console.SetError(previous);
        }

        a.Equal(Program.ExitRefused, zeroExit, "--tick-ms 0 is refused with 64 as well");
        a.True(zeroServer.Handle.IsClosed, "and that branch releases its instance too");
        a.True(Program.TryParseTick(new[] { "serve", "--tick-ms", "2147483647" }, out _),
            "the maximum wait interval is accepted");
        a.True(!Program.TryParseTick(new[] { "serve", "--tick-ms", "2147483648" }, out _),
            "a cadence too large for the wait primitive is refused before sampling starts");
    }

    /// <summary>A reader that never returns while the case is measuring the reply loop.</summary>
    private sealed class BlockingReadSource : IReadingSource
    {
        private readonly ManualResetEventSlim _gate = new(false);
        private int _calls;

        public ReadOutcome ReadOnce(IReadOnlyList<string> requestedIds, long updateSeq)
        {
            _ = requestedIds;
            Interlocked.Increment(ref _calls);
            _gate.Wait();
            return ReadOutcome.Determined(
                StatusWords.Live,
                new[] { ChannelReading.Measured("cpu/power/0/0", 1.0, UnitWords.Watt, updateSeq) },
                Array.Empty<string>());
        }

        public bool WaitForCall(int timeoutMs) =>
            SpinWait.SpinUntil(() => Volatile.Read(ref _calls) >= 1, timeoutMs);

        public void Release() => _gate.Set();
    }

    /// <summary>One immediate value, then a pass that does not return, so the snapshot stays the first read.</summary>
    private sealed class OneReadingSource : IReadingSource
    {
        private readonly ManualResetEventSlim _gate = new(false);
        private readonly double _value;
        private int _calls;

        public OneReadingSource(double value) => _value = value;

        public ReadOutcome ReadOnce(IReadOnlyList<string> requestedIds, long updateSeq)
        {
            _ = requestedIds;
            if (Interlocked.Increment(ref _calls) == 1)
                return ReadOutcome.Determined(
                    StatusWords.Live,
                    new[] { ChannelReading.Measured("cpu/power/0/0", _value, UnitWords.Watt, updateSeq) },
                    Array.Empty<string>());

            _gate.Wait();
            return ReadOutcome.Undetermined;
        }

        public void Release() => _gate.Set();
    }

    /// <summary>A backend that opens and harvests immediately, so the shipped walker mapping is what
    /// C60 exercises rather than a stub <c>IReadingSource</c> that could disagree with it.</summary>
    private sealed class FixedSensorsBackend : ILhmBackend
    {
        private readonly IReadOnlyList<LhmSensor> _sensors;

        public FixedSensorsBackend(IReadOnlyList<LhmSensor> sensors) => _sensors = sensors;

        public void Open() { }

        public IReadOnlyList<LhmSensor> UpdateAndHarvest() => _sensors;

        public void Dispose() { }
    }

    /// <summary>An open that never returns until the case releases it.</summary>
    private sealed class BlockingOpenBackend : ILhmBackend
    {
        private readonly ManualResetEventSlim _gate = new(false);
        private int _openCalls;
        private int _updateCalls;

        public int OpenCalls => Volatile.Read(ref _openCalls);
        public int UpdateCalls => Volatile.Read(ref _updateCalls);

        public void Open()
        {
            Interlocked.Increment(ref _openCalls);
            _gate.Wait();
        }

        public IReadOnlyList<LhmSensor> UpdateAndHarvest()
        {
            Interlocked.Increment(ref _updateCalls);
            return Array.Empty<LhmSensor>();
        }

        public void Release() => _gate.Set();

        public void Dispose() { }
    }

    /// <summary>An update pass that never returns until the case releases it.</summary>
    private sealed class BlockingUpdateBackend : ILhmBackend
    {
        private readonly ManualResetEventSlim _gate = new(false);
        private int _updateCalls;

        public int UpdateCalls => Volatile.Read(ref _updateCalls);

        public void Open() { }

        public IReadOnlyList<LhmSensor> UpdateAndHarvest()
        {
            Interlocked.Increment(ref _updateCalls);
            _gate.Wait();
            return Array.Empty<LhmSensor>();
        }

        public void Release() => _gate.Set();

        public void Dispose() { }
    }

    /// <summary>First pass parks past the deadline; everything after it returns the value at once.</summary>
    private sealed class SlowThenLiveBackend : ILhmBackend
    {
        private readonly ManualResetEventSlim _gate = new(false);
        private readonly double _watts;
        private int _updateCalls;

        public SlowThenLiveBackend(double watts) => _watts = watts;

        public void Open() { }

        public IReadOnlyList<LhmSensor> UpdateAndHarvest()
        {
            if (Interlocked.Increment(ref _updateCalls) == 1)
                _gate.Wait();

            return new[] { new LhmSensor("cpu/power/0/0", _watts, UnitWords.Watt) };
        }

        public bool WaitForUpdate(int timeoutMs) =>
            SpinWait.SpinUntil(() => Volatile.Read(ref _updateCalls) >= 1, timeoutMs);

        public void Release() => _gate.Set();

        public void Dispose() { }
    }

    /// The `CallSite::X` names inside the arm of `winerror.rs::classify` that answers win32 `5` with the
    /// given local detail. Null when the arm is not in the file: a missing arm has to be a red assertion,
    /// because an empty list would make "shell_execute is not in this arm" true by accident — the failure
    /// mode C42 registered for a scan that silently compares nothing.
    private static string[]? ReadRustClassifyArmSites(string winerrorSource, string detailConst)
    {
        var match = System.Text.RegularExpressions.Regex.Match(
            winerrorSource,
            @"\(ERROR_ACCESS_DENIED,\s*([^)]*)\)\s*=>\s*\{?\s*LocallyDerivableDetail::" + detailConst + @"\b");
        if (!match.Success) return null;

        var sites = new List<string>();
        foreach (System.Text.RegularExpressions.Match m in
                 System.Text.RegularExpressions.Regex.Matches(match.Groups[1].Value, @"CallSite::(\w+)"))
            sites.Add(RustCallSiteWord(m.Groups[1].Value));

        return sites.ToArray();
    }

    /// A Rust `CallSite` variant name as the word `CALL_SITE_WORDS` / <see cref="CallSiteWords"/> gives
    /// it, read out of the Rust file's own `as_str` arms — so the two ends are compared in words and not
    /// in identifiers, and a respelled variant cannot slip past this case.
    private static string RustCallSiteWord(string variant)
    {
        var rust = ReadSourceText(System.IO.Path.Combine("..", "crates", "bypass-pipe", "src", "winerror.rs"));
        if (rust is null) return "unread_winerror_rs";

        foreach (System.Text.RegularExpressions.Match m in
                 System.Text.RegularExpressions.Regex.Matches(rust, @"CallSite::(\w+)\s*=>\s*""([a-z0-9_]+)"""))
            if (m.Groups[1].Value == variant) return m.Groups[2].Value;

        return "unmapped_variant_" + variant;
    }

    /// The handshake producer's own source text, read out of the repository this gate lives in. Null
    /// when the assembly is not sitting in the `bin/<config>/<tfm>` layout the project builds into,
    /// which the case above then reports as a failure rather than skipping the check in silence.
    private static string? ReadProducerSource()
    {
        var dir = System.IO.Path.GetDirectoryName(typeof(Program).Assembly.Location);
        if (string.IsNullOrEmpty(dir))
            return null;

        var file = System.IO.Path.GetFullPath(System.IO.Path.Combine(dir, "..", "..", "..", "src", "Program.cs"));
        if (!System.IO.File.Exists(file))
            return null;

        return System.IO.File.ReadAllText(file);
    }

    private static SampleFrame LiveSample(ChannelReading? channel = null, IReadOnlyList<string>? absent = null)
    {
        var list = new List<ChannelReading>();
        if (channel is not null) list.Add(channel);
        var absentList = new List<string>(absent ?? Array.Empty<string>());
        if (list.Count == 0 && absentList.Count == 0)
            absentList.Add("cpu/power/0/9");

        // The frame's round number is the one the reading claims to come from; the writer refuses the
        // pair any other way, so the helper has to build it honestly rather than hard-code 1.
        var updateSeq = channel?.FromUpdateSeq ?? 1L;
        return new SampleFrame(updateSeq, updateSeq, 5, 1000, StatusWords.Live, null, list, absentList);
    }

    private static HelloFrame TestHello(SelfReport installed, SelfReport loaded) =>
        new(FrameCodec.ProtoGeneration, "9.9.9", VersionBasisWords.LoadedAssemblyFileVersion, installed, loaded, IdentityWords.Unverified);

    private static void SameSet(Assert a, IReadOnlyList<string> actual, string[] expected, string name)
    {
        foreach (var word in expected)
            a.True(actual.Contains(word), $"{name}: the Rust table has '{word}' and this side must too");
        foreach (var word in actual)
            a.True(expected.Contains(word), $"{name}: this side has '{word}', the Rust table does not");
        a.Equal(expected.Length, actual.Count, $"{name}: same word count, so a rename cannot hide as an extra");
    }

    private static int Count(string haystack, string needle)
    {
        var n = 0;
        for (var i = haystack.IndexOf(needle, StringComparison.Ordinal); i >= 0; i = haystack.IndexOf(needle, i + needle.Length, StringComparison.Ordinal))
            n++;
        return n;
    }

    private static string FieldOf(string json, string key)
    {
        using var doc = JsonDocument.Parse(json);
        return doc.RootElement.GetProperty(key).ToString();
    }

    private sealed class FakeClock : IClock
    {
        public long Ms;
        public long NowMs() => Ms;
    }

    // ------------------------------------------------------------------ assertion plumbing

    private sealed class Assert
    {
        private readonly string _case;
        private readonly Report _report;

        public Assert(string name, Report report) { _case = name; _report = report; }

        public int LocalFailures { get; private set; }

        private void Record(bool ok, string what)
        {
            _report.Assertions++;
            if (ok) return;
            _report.FailedAssertions++;
            LocalFailures++;
            _report.Failures.Add($"{_case}: {what}");
        }

        public void True(bool condition, string what) => Record(condition, "expected true: " + what);
        public void False(bool condition, string what) => Record(!condition, "expected false: " + what);

        public void Equal<T>(T expected, T actual, string what) =>
            Record(EqualityComparer<T>.Default.Equals(expected, actual), $"{what}: expected [{expected}] got [{actual}]");

        public void NotEqual<T>(T unexpected, T actual, string what) =>
            Record(!EqualityComparer<T>.Default.Equals(unexpected, actual), $"{what}: both sides are [{actual}]");

        public void Throws(Action body, string what)
        {
            try
            {
                body();
            }
            catch (Exception)
            {
                Record(true, what);
                return;
            }

            Record(false, what + ": nothing was thrown");
        }

        public void Threw(string what) => Record(false, "case could not finish: threw " + what);

        public DecodeResult Decode(string line)
        {
            var result = FrameCodec.Decode(line);
            Record(result.Ok, $"line must decode: {line}");
            return result;
        }

        public SampleFrame AsSample(DecodeResult r)
        {
            Record(r.Frame is SampleFrame, "frame must be a sample");
            return (SampleFrame)r.Frame!;
        }

        public ErrorFrame AsError(DecodeResult r)
        {
            Record(r.Frame is ErrorFrame, "frame must be an error");
            return (ErrorFrame)r.Frame!;
        }

        public ByeFrame AsBye(DecodeResult r)
        {
            Record(r.Frame is ByeFrame, "frame must be a bye");
            return (ByeFrame)r.Frame!;
        }

        public HelloFrame AsHello(DecodeResult r)
        {
            Record(r.Frame is HelloFrame, "frame must be a hello");
            return (HelloFrame)r.Frame!;
        }
    }
}
