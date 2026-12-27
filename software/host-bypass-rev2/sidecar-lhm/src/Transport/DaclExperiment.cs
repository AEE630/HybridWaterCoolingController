using System;
using System.Collections.Generic;
using System.Linq;
using SidecarLhm.Elevation;
using SidecarLhm.Protocol;

namespace SidecarLhm.Transport;

/// <summary>
/// The attribution experiment: **why** a client of this same process, this same user, holding the very
/// SID the compiled DACL names, came back 5 on every open shape while a pipe created with no descriptor
/// at all accepted the same request with 0.
///
/// Three seats read that pair of numbers as a fact about the machine's elevation policy. It is not. The
/// default-SD control arm (P3-S-4a) already showed the request mask itself is fine; what it could not
/// show is *which property* of our descriptor the access check objects to, because that arm changed the
/// whole descriptor at once. This face changes one thing per arm:
///
/// * the **subject** the client-facing entry names — the logon SID, or the token's user SID, which is
///   the subject the OS's own descriptor names (read off the control object, row
///   <c>exp_control_default_sd_subject_of_the_user_entry</c>);
/// * the **mask** that entry carries, from the shipped individual bits up through individual-rights
///   shapes that add <c>SYNCHRONIZE</c> and/or <c>READ_CONTROL</c>;
/// * the **request** the client makes: the read half, the data-both-ways mask this project asks of a
///   client, and the coarse <c>GENERIC_WRITE</c> that has to stay refused;
/// * the **delivery** of the descriptor — at create time, or written onto the object after it exists.
///
/// Every arm creates its **own** instance under its own name. That is not tidiness: with an instance cap
/// of one, a successful open turns the next open into 231 (<c>ERROR_PIPE_BUSY</c>), which is a different
/// fact from 5 and would make the matrix unreadable. A reused name is also one of the three causes 5 is
/// ambiguous about, so an arm that shared a name could report an access-check verdict it never measured.
///
/// What this face can answer and what it cannot: both sides of every arm are one **non-elevated** token,
/// one session, one machine. "Can a non-elevated GUI client open the pipe of an elevated sidecar" is two
/// tokens and stays a bench measurement; nothing here is evidence about it.
/// </summary>
public static class DaclExperiment
{
    /// The client-facing grant shapes the matrix walks. Every one is a set of individual rights: none
    /// carries <c>FILE_APPEND_DATA</c> (so none hands out the right to claim the pipe's name) and none is
    /// a coarse generic mask. The mask travels as the number, never as a right-letter rendering.
    public static IReadOnlyList<(string Name, uint Mask)> GrantShapes() => new (string, uint)[]
    {
        ("individual", PipeRights.ClientMinimum),
        ("individual_synchronize", PipeRights.ClientMinimum | PipeRights.Synchronize),
        ("individual_read_control", PipeRights.ClientMinimum | PipeRights.ReadControl),
        ("individual_both", PipeRights.ClientMinimum | PipeRights.Synchronize | PipeRights.ReadControl),
    };

    /// The requests walked against each object. The first two are subsets of every grant shape by
    /// construction, so a refusal on either is a refusal of the **subject or the delivery**, not of the
    /// requested bit — which is exactly the discrimination the shipped shape could not make. The third is
    /// the coarse write the authorization discipline is about, and it must stay refused by every shape.
    public static IReadOnlyList<(string Name, uint Access)> RequestShapes() => new (string, uint)[]
    {
        ("read_half", PipeRights.ReadData | PipeRights.ReadAttributes),
        ("data_both", PipeRights.ClientMinimum),
        ("generic_write", PipeRights.GenericWrite),
    };

    /// One measured cell, kept as data so the verdict rows are computed from the numbers instead of
    /// written beside them.
    private sealed record Cell(
        string Subject, uint Grant, string GrantName,
        uint Request, string RequestName, int OpenCode);

    /// The two candidate client-facing subjects this machine can name, with the attributes the token
    /// reports for each. A null SID means the read failed and that subject is skipped — never that the
    /// subject is absent from the token.
    public sealed record Subjects(string? LogonSid, uint? LogonAttributes, string? UserSid, uint? UserAttributes)
    {
        public static Subjects FromToken()
        {
            var logon = TokenFacts.Read().LogonSid;
            var user = TokenFacts.ReadUserSid();
            return new Subjects(
                logon,
                string.IsNullOrEmpty(logon) ? null : TokenFacts.ReadSidAttributes(logon!),
                user,
                string.IsNullOrEmpty(user) ? null : TokenFacts.ReadSidAttributes(user!));
        }

        /// (pinned identity word, SID text) for every subject this machine can name, logon first.
        public IReadOnlyList<(string Identity, string Sid)> Named()
        {
            var named = new List<(string, string)>();
            if (!string.IsNullOrEmpty(LogonSid)) named.Add((AclIdentityWords.LogonSid, LogonSid!));
            if (!string.IsNullOrEmpty(UserSid)) named.Add((AclIdentityWords.UserSid, UserSid!));
            return named;
        }
    }

    /// The matrix, the two control arms and the computed verdicts, as raw rows.
    /// <paramref name="failures"/> counts the cells that did not produce a measurement at all, so the
    /// face's exit number says something about its own answer.
    public static IReadOnlyList<string> Run(string pipePrefix, out int failures)
    {
        var rows = new List<string>();
        var cells = new List<Cell>();
        failures = 0;

        var subjects = Subjects.FromToken();
        rows.Add("exp_token_view=" + TokenFacts.Read().View);
        rows.Add("exp_subject_logon_sid=" + (subjects.LogonSid ?? "not_read") +
            " attributes=" + (subjects.LogonAttributes?.ToString() ?? "not_read"));
        rows.Add("exp_subject_user_sid=" + (subjects.UserSid ?? "not_read") +
            " attributes=" + (subjects.UserAttributes?.ToString() ?? "not_read"));

        if (subjects.LogonSid is null && subjects.UserSid is null)
        {
            rows.Add("exp_refused=no_subject_sid_readable");
            failures++;
            return rows;
        }

        var index = 0;
        foreach (var (identity, sid) in subjects.Named())
        {
            foreach (var (grantName, grantMask) in GrantShapes())
            {
                var grants = GrantsFor(identity, sid, grantMask);
                foreach (var (requestName, request) in RequestShapes())
                {
                    index++;
                    var name = pipePrefix + "-exp" + index;
                    var (openCode, readBack) = MeasureOneObject(name, grants, request, rows, ref failures);
                    if (openCode is null) continue;

                    cells.Add(new Cell(identity, grantMask, grantName, request, requestName, openCode.Value));
                    rows.Add($"exp_arm subject={identity} grant_name={grantName} grant_0x={grantMask:X8} " +
                        $"request_name={requestName} request_0x={request:X8} open_code={openCode} " +
                        $"read_back={readBack}");
                }
            }
        }

        rows.AddRange(ControlArm(pipePrefix + "-default", ref failures));
        rows.AddRange(DeliveryArm(pipePrefix + "-setafter", subjects, ref failures));
        rows.AddRange(Verdict(cells));
        return rows;
    }

    /// The server-side entries are the two subjects the OS descriptor itself names and are unchanged in
    /// every arm, so two rows that differ differ in exactly one thing. Built as a grant list rather than
    /// an <see cref="AclSpec"/> because the arms deliberately include shapes
    /// <see cref="PipeAclCompiler"/> refuses to compile.
    private static IReadOnlyList<AclGrant> GrantsFor(string identity, string sid, uint mask) =>
        new List<AclGrant>
        {
            new(AclIdentityWords.SystemSid, WellKnownSidText.System, PipeRights.GenericAll),
            new(AclIdentityWords.AdministratorsSid, WellKnownSidText.Administrators, PipeRights.GenericAll),
            new(identity, sid, mask),
        };

    /// One object, one request, one number, and the read-back of the object that number was taken
    /// against. The code is null when nothing was measured at all: the create failed, and the row saying
    /// so goes through the shared failure count.
    private static (int? Code, string ReadBack) MeasureOneObject(
        string pipeName, IReadOnlyList<AclGrant> grants, uint request, List<string> rows, ref int failures)
    {
        var creation = PipeServerFactory.CreateWithGrantsForProbe(pipeName, grants);
        if (!creation.Succeeded)
        {
            rows.Add($"exp_arm_create_failed name={pipeName} code={(creation.Call?.Code?.ToString() ?? "none")}");
            failures++;
            return (null, string.Empty);
        }

        using var server = creation.Server!;
        var readBack = PipeServerFactory.ReadBackAces(server.Handle);
        var opened = RawPipeClient.Open(pipeName, request);
        var code = opened.Code;
        opened.Handle?.Dispose();
        return (code, readBack);
    }

    /// The default-SD control on the same request the shipped client makes, measured in the same process
    /// in the same minute, so the matrix has a row known to work beside the rows that do not.
    private static IEnumerable<string> ControlArm(string pipeName, ref int failures)
    {
        var lines = new List<string>();
        var shape = RawPipeClient.IndividualReadWrite;
        var creation = PipeServerFactory.CreateWithoutSecurity(pipeName);
        if (!creation.Succeeded)
        {
            lines.Add("exp_control_default_sd=create_failed code=" + (creation.Call?.Code?.ToString() ?? "none"));
            failures++;
            return lines;
        }

        using var server = creation.Server!;
        var opened = RawPipeClient.Open(pipeName, shape);
        lines.Add($"exp_control_default_sd request_0x={shape:X8} open_code={opened.Code} " +
            $"read_back={PipeServerFactory.ReadBackAces(server.Handle)}");
        opened.Handle?.Dispose();

        // The subject the OS itself picked for this user's pipe, read off the object: the row that lets
        // this seat say "the default descriptor names the token's user SID" from a measurement rather
        // than from the documentation's phrase "creator owner".
        var userEntry = NativeAcl.ReadAceList(server.Handle)
            .FirstOrDefault(a => a.Sid.StartsWith("S-1-5-21-", StringComparison.Ordinal));
        lines.Add("exp_control_default_sd_subject_of_the_user_entry=" +
            (userEntry.Sid is null
                ? "no_such_entry"
                : userEntry.Sid + " mask_0x" + userEntry.Mask.ToString("X8")));
        return lines;
    }

    /// The delivery candidate: the shipped DACL content written onto an object that was created with the
    /// OS descriptor instead. If create-time delivery were what failed, this arm connects while the
    /// shipped arm does not.
    private static IEnumerable<string> DeliveryArm(string pipeName, Subjects subjects, ref int failures)
    {
        var lines = new List<string>();
        var identity = subjects.LogonSid is not null ? AclIdentityWords.LogonSid : AclIdentityWords.UserSid;
        var sid = subjects.LogonSid ?? subjects.UserSid!;
        var grants = GrantsFor(identity, sid, PipeRights.ClientMinimum);
        var (creation, setCode) = PipeServerFactory.CreateThenSetAcl(pipeName, grants);
        if (!creation.Succeeded)
        {
            lines.Add("exp_set_acl_after_create=create_failed code=" + (creation.Call?.Code?.ToString() ?? "none"));
            failures++;
            return lines;
        }

        using var server = creation.Server!;
        var shape = RawPipeClient.IndividualReadWrite;
        var opened = RawPipeClient.Open(pipeName, shape);
        lines.Add($"exp_set_acl_after_create subject={identity} grant_0x={PipeRights.ClientMinimum:X8} " +
            $"request_0x={shape:X8} set_code={(setCode?.ToString() ?? "refused")} open_code={opened.Code} " +
            $"read_back={PipeServerFactory.ReadBackAces(server.Handle)}");
        opened.Handle?.Dispose();
        return lines;
    }

    /// The verdict rows, every one of them computed out of the cells: for each subject the smallest
    /// granted shape whose individual requests all opened, whether the coarse write stayed refused at
    /// every shape, and whether the shipped mask or the synchronize-carrying one is the one that works.
    private static IEnumerable<string> Verdict(IReadOnlyList<Cell> cells)
    {
        var lines = new List<string>();
        var individual = RequestShapes().Where(r => r.Name != "generic_write").ToList();

        foreach (var subject in cells.Select(c => c.Subject).Distinct())
        {
            var working = GrantShapes()
                .Where(shape => individual.All(request =>
                    cells.Any(c => c.Subject == subject && c.Grant == shape.Mask &&
                        c.Request == request.Access && c.OpenCode == 0)))
                .Select(shape => shape.Mask)
                .OrderBy(BitCount)
                .ToList();

            var refusedEverywhere = GrantShapes().Count(shape =>
                cells.Where(c => c.Subject == subject && c.Grant == shape.Mask && c.Request == PipeRights.GenericWrite)
                    .All(c => c.OpenCode != 0) &&
                cells.Any(c => c.Subject == subject && c.Grant == shape.Mask && c.Request == PipeRights.GenericWrite));

            lines.Add("exp_verdict_subject_" + subject +
                " minimal_working_grant_0x" + (working.Count > 0 ? working[0].ToString("X8") : "none_of_the_tested_shapes") +
                " working_shapes=" + working.Count +
                " generic_write_refused_at_every_shape=" + (refusedEverywhere == GrantShapes().Count) +
                " shapes_measured=" + refusedEverywhere);
        }

        var shipped = PipeRights.ClientMinimum;
        var withSync = shipped | PipeRights.Synchronize;
        lines.Add("exp_verdict_shipped_mask_0x" + shipped.ToString("X8") + "_opened_anything=" +
            cells.Any(c => c.Grant == shipped && c.RequestName != "generic_write" && c.OpenCode == 0));
        lines.Add("exp_verdict_mask_0x" + withSync.ToString("X8") + "_opened_anything=" +
            cells.Any(c => c.Grant == withSync && c.RequestName != "generic_write" && c.OpenCode == 0));
        lines.Add("exp_verdict_read_control_was_needed=" + ReadControlWasNeeded(cells));
        return lines;
    }

    /// Read-control counts as needed only where the numbers say so: a shape carrying it opened while the
    /// same subject's synchronize-only shape did not. Anything else, including a combination that never
    /// got measured, comes back false — the row names the question it actually answered.
    private static bool ReadControlWasNeeded(IReadOnlyList<Cell> cells)
    {
        var syncOnly = PipeRights.ClientMinimum | PipeRights.Synchronize;
        var syncAndReadControl = syncOnly | PipeRights.ReadControl;
        return OpenedAt(cells, syncAndReadControl) && !OpenedAt(cells, syncOnly);
    }

    private static bool OpenedAt(IReadOnlyList<Cell> cells, uint grant) =>
        cells.Any(c => c.Grant == grant && c.RequestName != "generic_write" && c.OpenCode == 0);

    private static int BitCount(uint mask)
    {
        var count = 0;
        for (var bit = mask; bit != 0; bit &= bit - 1) count++;
        return count;
    }
}
