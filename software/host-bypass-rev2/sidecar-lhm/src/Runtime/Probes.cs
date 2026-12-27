using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using Microsoft.Win32;
using Microsoft.Win32.SafeHandles;
using SidecarLhm.Protocol;

namespace SidecarLhm.Runtime;

/// <summary>
/// Fact A of the main-session ruling: **this process** performs one real <c>CreateFile</c> against the
/// ring0 device object and reports what came back, with <c>GetLastError</c> carried verbatim. It stays
/// the producer of the ring0 fact on this plane even after the library was moved to
/// <c>LibreHardwareMonitorLib 0.9.6</c> (P3-S-4b), because that upgrade bought two **library** readings
/// — the registry-shaped <c>IsInstalled</c> and the installed-image <c>Version</c> — and neither of them
/// is "this process opened the device". The two planes ride the same <c>hello</c> line as their own
/// objects for exactly that reason. What the library still cannot give read-only is <c>IsLoaded</c>:
/// see <see cref="SidecarLhm.Runtime.DriverSelfReport"/>.
///
/// What this file deliberately does **not** do: no <c>DeviceIoControl</c>, no <c>IOCTL_*</c>, no module
/// loading, no write of any kind. Opening the object is the whole experiment and the handle is closed
/// before returning.
///
/// The classification boundary, stated once because it is the point of the exercise: code 2 means the
/// path is not there for this process, code 5 means the open was refused, and **5 is never read as
/// "not enough privilege"** — V-1 §3-A-2 leaves open whether a policy refusal returns 5 or 1223, and 5
/// is also what a pipe attribute mismatch returns (V-1 §2-B class 6). The permission verdict word
/// <c>not_permitted</c> has exactly one producer in this project, the token view
/// (<see cref="SidecarLhm.Elevation.TokenFacts"/>), never an access-check code.
/// </summary>
public static class Ring0DeviceProbe
{
    /// The path is spelled in the object-manager global root form, which is the form bench item 1
    /// names. Whether the object manager treats it as "the device name itself" or as "a path inside
    /// the driver" is V-1 §4-B item 2 and is **not** settled here; the two forms differ in how strong
    /// the access check is (§4-A-2), so the measured code below is stated for this spelling only.
    public const string DevicePath = @"\\?\GLOBALROOT\Device\PawnIO";

    /// The second spelling, probed alongside the first because V-1 §4-B item 2 asks which of the two
    /// the object manager treats as "the device name itself" (full access check) versus "a path inside
    /// the driver" (traverse check only). Comparing the two numbers is the whole measurement.
    public const string DosDevicePath = @"\\.\PawnIO";

    public const string Basis = "create_file_globalroot";
    public const string ReportedBy = "sidecar.create_file";

    /// Both spellings, so the serve path and the operator face cannot drift into reporting one and
    /// claiming the other.
    public static IReadOnlyList<(string Name, string Path)> ProbePaths() =>
        new (string, string)[]
        {
            ("globalroot", DevicePath),
            ("dos_device", DosDevicePath),
        };

    private const uint GenericRead = 0x80000000;
    private const uint GenericWrite = 0x40000000;
    private const uint OpenExisting = 3;
    private const uint FileAttributeNormal = 0x80;

    /// Returns the raw handle rather than a <c>SafeFileHandle</c> on purpose: with a safe-handle return
    /// type the marshaller consumes the error, and carrying <c>GetLastError</c> out unchanged is the
    /// requirement. The handle is wrapped and closed by the caller of this private method.
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateFileW(
        string name, uint access, uint share, IntPtr security, uint disposition, uint flags, IntPtr template);

    /// The measured attempt. On every path the handle is closed before returning and the caller
    /// receives an outcome word plus the number — never a boolean, because "no fact" and "false" are
    /// two different statements.
    public static Ring0Probe TryOpen(string path = DevicePath, string basis = Basis)
    {
        try
        {
            var raw = CreateFileW(
                path, GenericRead | GenericWrite, 0, IntPtr.Zero, OpenExisting, FileAttributeNormal, IntPtr.Zero);
            var code = Marshal.GetLastWin32Error();
            var opened = raw != new IntPtr(-1) && raw != IntPtr.Zero;
            if (opened)
            {
                using var handle = new SafeFileHandle(raw, true);
            }

            return Classify(opened, code, basis);
        }
        catch (Exception)
        {
            // The call could not be made at all (a non-Windows runtime, a marshal failure). The honest
            // word is "not run" with no code: it is not a report that the driver is absent.
            return Ring0Probe.NotRun(basis, ReportedBy);
        }
    }

    /// The pure half: did the open succeed, and what number came back, in; pinned word out. Split out
    /// so the gate can check the mapping without a driver, since a machine that has one cannot be
    /// simulated here. Unmapped numbers land on <c>ring0_code_not_classified</c> with their own value
    /// instead of on a guess, and 0 is only ever written for a call that actually succeeded.
    public static Ring0Probe Classify(bool opened, int errorCode, string basis = Basis)
    {
        // A successful call writes 0 = ERROR_SUCCESS, which is a reading of the call, not a placeholder:
        // GetLastError after a success is a stale number from some earlier call and must not ride along.
        if (opened)
            return Ring0Probe.Of(Ring0ProbeWords.ChannelOpen, 0, basis, ReportedBy);

        var outcome = errorCode switch
        {
            Win32Codes.FileNotFound => Ring0ProbeWords.ChannelMissing,
            Win32Codes.AccessDenied => Ring0ProbeWords.OpenRefused,
            _ => Ring0ProbeWords.CodeNotClassified,
        };

        return Ring0Probe.Of(outcome, errorCode, basis, ReportedBy);
    }

    /// The driver-plane pair a probe outcome is allowed to become. Three cells have **no** pair, and
    /// null means "this process states nothing on that plane": a probe that never ran, a code the
    /// table has no cell for, and a channel that opened (which says nothing about the readings).
    /// Nothing on this path can yield <c>not_permitted</c> and nothing can yield <c>transport</c>.
    public static (string? Status, string? Detail) ToDriverPlane(Ring0Probe probe) => probe.Outcome switch
    {
        Ring0ProbeWords.ChannelMissing => (StatusWords.Ring0ChannelMissing, null),
        Ring0ProbeWords.OpenRefused => (StatusWords.Ring0ChannelMissing, DetailWords.Ring0OpenFailed),
        _ => (null, null),
    };
}

/// <summary>
/// Fact B of the same ruling: two independent existence reads — the service key and the driver file /
/// driver-store path. Both are marked self-reported on the wire, and both live on a **different plane**
/// from a pipe disconnect: an absence here is never reported as a transport failure, and a transport
/// failure is never reported through these words (ruling 12, §8.1 item 2).
/// </summary>
public static class DriverPresenceProbe
{
    public const string ServiceKeyName = "PawnIO";
    public const string ServicesKeyPath = @"SYSTEM\CurrentControlSet\Services";
    public const string DriverRelativePath = @"System32\drivers\PawnIO.sys";
    public const string StoreRelativePath = @"System32\DriverStore\FileRepository";
    public const string Basis = "service_key_and_driver_file";
    public const string ReportedBy = "sidecar.registry_read";

    public static DriverPresence Read(string? systemRootOverride = null) =>
        new(ReadService(), ReadStoreFile(systemRootOverride), Basis, ReportedBy);

    /// A successful enumeration that found no such subkey is the only path to <c>*_absent</c>. Any
    /// failure to enumerate is <c>*_not_read</c>, which the classifier refuses to treat as absence.
    public static string ReadService()
    {
        if (!OperatingSystem.IsWindows())
            return PresenceFactWords.ServiceNotRead;

        try
        {
            using var hk = RegistryKey.OpenBaseKey(RegistryHive.LocalMachine, RegistryView.Default);
            using var services = hk.OpenSubKey(ServicesKeyPath);
            if (services is null)
                return PresenceFactWords.ServiceNotRead;

            return services.GetSubKeyNames()
                    .Any(n => string.Equals(n, ServiceKeyName, StringComparison.OrdinalIgnoreCase))
                ? PresenceFactWords.ServicePresent
                : PresenceFactWords.ServiceAbsent;
        }
        catch (Exception)
        {
            return PresenceFactWords.ServiceNotRead;
        }
    }

    /// Both halves of the existence question, kept separate from each other on purpose: the driver file
    /// being present says something a DriverStore directory listing does not, and neither is the
    /// service key. When every probe that could answer said "not there", the word is <c>absent</c>;
    /// anything else is <c>not_read</c>.
    public static string ReadStoreFile(string? systemRootOverride = null)
    {
        try
        {
            var root = systemRootOverride ?? Environment.GetFolderPath(Environment.SpecialFolder.Windows);
            if (string.IsNullOrEmpty(root))
                return PresenceFactWords.StoreNotRead;

            if (File.Exists(Path.Combine(root, DriverRelativePath)))
                return PresenceFactWords.StorePresent;

            var repo = Path.Combine(root, StoreRelativePath);
            if (!Directory.Exists(repo))
                return PresenceFactWords.StoreNotRead;

            return Directory.GetDirectories(repo, "*pawnio*", SearchOption.TopDirectoryOnly).Length > 0
                ? PresenceFactWords.StorePresent
                : PresenceFactWords.StoreAbsent;
        }
        catch (Exception)
        {
            return PresenceFactWords.StoreNotRead;
        }
    }

    /// The single derived claim this plane is allowed to make: the driver is not installed, stated only
    /// when **both** existence reads completed and both came back empty. Any other combination is
    /// "(null)", which callers must render as "no fact", never as "absent".
    ///
    /// <para><b>Name trap, kept because its self-test pins it.</b> This answers "did the two reads
    /// prove not-installed?", so the value is <c>false</c> for both-absent (the word "absent" is
    /// missing from the question) and <c>null</c> for every present or half-read combination. A sample
    /// path cannot use it as the <c>driverInstalled</c> fact: that would hand
    /// <c>StatusClassifier</c> only <c>false</c> or <c>null</c>, making its <c>live</c> cell
    /// unreachable on the very machine where the driver is installed. <see cref="Installed"/> is the
    /// question the sample path asks.</para>
    public static bool? ImpliesNotInstalled(DriverPresence presence) =>
        presence.Service == PresenceFactWords.ServiceAbsent
        && presence.Store == PresenceFactWords.StoreAbsent
            ? false
            : (bool?)null;

    /// <summary>
    /// The installed question, with all three answers reachable: <c>true</c> when either existence
    /// read found the driver, <c>false</c> only when both successfully found nothing, and <c>null</c>
    /// when a read did not complete. This is the projector the sample path passes as
    /// <c>driverInstalled</c>; <see cref="ImpliesNotInstalled"/> keeps its pinned, narrower meaning.
    /// </summary>
    public static bool? Installed(DriverPresence presence)
    {
        if (presence.Service == PresenceFactWords.ServicePresent
            || presence.Store == PresenceFactWords.StorePresent)
            return true;

        if (presence.Service == PresenceFactWords.ServiceAbsent
            && presence.Store == PresenceFactWords.StoreAbsent)
            return false;

        return null;
    }
}
