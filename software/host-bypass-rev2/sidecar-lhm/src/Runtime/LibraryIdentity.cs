using System;
using System.Diagnostics;
using System.Reflection;
using SidecarLhm.Protocol;

namespace SidecarLhm.Runtime;

/// <summary>
/// Reads the handshake's three runtime facts from the process as it stands, never from a literal in
/// this repository. The point of the whole file is that <c>hello</c> must not be able to advertise a
/// version the binary did not actually load.
/// </summary>
public static class LibraryIdentity
{
    /// The assembly this process resolved for <c>LibreHardwareMonitor.Hardware.Computer</c> — that is
    /// the loaded one, which is not necessarily the one a build referenced.
    public static Assembly LoadedLibAssembly() => typeof(LibreHardwareMonitor.Hardware.Computer).Assembly;

    public static LibraryIdentityResult ForLoadedLib()
    {
        var asm = LoadedLibAssembly();

        string? fileVersion = null;
        try
        {
            if (!string.IsNullOrEmpty(asm.Location))
                fileVersion = FileVersionInfo.GetVersionInfo(asm.Location).FileVersion;
        }
        catch (Exception)
        {
            // A single-file or resource-less publish has no on-disk location to ask. That is a
            // missing fact, not an error to guess past.
        }

        if (!string.IsNullOrEmpty(fileVersion))
            return new LibraryIdentityResult(fileVersion!, VersionBasisWords.LoadedAssemblyFileVersion);

        var nameVersion = asm.GetName().Version?.ToString();
        if (!string.IsNullOrEmpty(nameVersion))
            return new LibraryIdentityResult(nameVersion!, VersionBasisWords.LoadedAssemblyNameVersion);

        return new LibraryIdentityResult(VersionBasisWords.NoVersionFact, VersionBasisWords.NoVersionFact);
    }
}

public sealed record LibraryIdentityResult(string LibVersion, string Basis);

/// <summary>
/// The three driver facts the handshake self-reports. Their availability is a per-version question this
/// seat measured on the package this project now references, not folklore:
/// * <c>LibreHardwareMonitorLib 0.9.4</c> — the namespace <c>LibreHardwareMonitor.PawnIo</c> does not
///   exist at all (compile probe CS0234), so **all three** cells were <c>no_producer</c>.
/// * <c>LibreHardwareMonitorLib 0.9.6</c>, reflected in this process (P3-S-1 §1.6, re-measured by
///   P3-S-4b on the loaded assembly): type <c>PawnIo.PawnIo</c> public; <c>IsInstalled</c> **static**
///   public; <c>Version</c> **static** public (type <c>System.Version</c>); <c>IsLoaded</c> **instance**
///   public; instance constructors `public=False`, the only public factory being
///   <c>LoadModuleFromResource(Assembly, string)</c>.
/// So on this build:
/// * <c>IsInstalled</c> has a read-only producer and is put on the wire (<c>driver_installed</c>).
/// * <c>Version</c> has a read-only producer and is put on the wire (<c>driver_version</c>). What the
///   library does internally is **not** established here: the package's own doc string says "Retrieves
///   the version information for the installed PawnIO", and on this machine the reading agrees with the
///   FileVersion of the image the service key's <c>ImagePath</c> names, while the service key itself
///   carries no <c>Version</c> value. The basis word therefore names the *installed driver image* plane,
///   not a mechanism nobody measured.
/// * <c>IsLoaded</c> still has **no** producer, and that is a refusal rather than an oversight: the cell
///   is only readable from an instance, the constructor is not public, and the one public way to an
///   instance loads a module into the driver. The bench turned that path down, so nothing in this
///   project calls it, and the honest word stays <c>no_producer</c> — never <c>false</c>, and never the
///   device-open probe either: "this process could or could not open <c>\\?\GLOBALROOT\Device\PawnIO</c>"
///   is a different fact and rides in <c>ring0_probe</c> with its own basis.
/// Reflection is used rather than a compile-time reference so one binary reports truthfully on either
/// library version.
/// </summary>
public static class DriverSelfReport
{
    public const string InstalledMemberName = "LibreHardwareMonitor.PawnIo.PawnIo";
    public const string RegistryBasis = "registry";
    public const string ProcessHandleBasis = "process_handle";

    /// The plane <c>driver_version</c> answers for: the installed driver image, as the library reads it.
    /// Not "registry", because this seat measured that the service key has no version value in it.
    public const string InstalledImageBasis = "installed_driver_image";

    public const string VersionMemberName = "PawnIo.Version";

    /// The member name as the library spells it, kept apart from the wire-facing name above so the
    /// reflection lookup has no string literal to drift away from.
    public const string VersionSimpleName = "Version";
    public const string InstalledSimpleName = "IsInstalled";
    public const string LoadedSimpleName = "IsLoaded";

    public const string InstalledMemberShortName = "PawnIo.IsInstalled";
    public const string LoadedMemberShortName = "PawnIo.IsLoaded";

    /// True only when the library in play exposes a readable static <c>Version</c>. The gate asks this
    /// question separately from the value so a missing export and an export that reads empty are two
    /// different facts on the wire rather than one guess.
    public static bool VersionIsExported() => FindStaticProperty(VersionSimpleName) is not null;

    /// The version string of the installed driver, when the library in play exports it.
    public static string? InstalledDriverVersion()
    {
        var property = FindStaticProperty(VersionSimpleName);
        try { return property?.GetValue(null)?.ToString(); }
        catch (Exception) { return null; }
    }

    /// <c>driver_version</c> on the wire. Three ways out of this method and they are all statements
    /// about the **library**: no such export, the read threw, or the read handed back something that is
    /// not a version. Only the fourth case — a real text — becomes <c>self_reported</c>.
    public static DriverVersionReport InstalledVersion()
    {
        var property = FindStaticProperty(VersionSimpleName);
        if (property is null)
            return DriverVersionReport.NoProducer(InstalledImageBasis, VersionMemberName);

        try
        {
            return DriverVersionReport.AssertedText(property.GetValue(null)?.ToString(), InstalledImageBasis, VersionMemberName);
        }
        catch (Exception)
        {
            // The library's own static read could not complete in this process. That is a missing fact
            // here, and it is *not* a statement that the driver has no version or is not installed.
            return DriverVersionReport.NoProducer(InstalledImageBasis, VersionMemberName);
        }
    }

    /// Whether the library in play exposes the read-only registry fact behind <c>driver_installed</c>.
    public static bool InstalledIsExported() => FindStaticProperty(InstalledSimpleName) is not null;

    public static SelfReport Installed()
    {
        var property = FindStaticProperty(InstalledSimpleName);
        if (property is null)
            return SelfReport.NoProducer(RegistryBasis, InstalledMemberShortName);

        try
        {
            var raw = property.GetValue(null);
            return raw is bool value
                ? SelfReport.Asserted(value, RegistryBasis, InstalledMemberShortName)
                : SelfReport.NoProducer(RegistryBasis, InstalledMemberShortName);
        }
        catch (Exception)
        {
            // The library's own static read touching HKLM is the only thing that can throw here.
            // Saying "this process could not get the fact" is the whole claim; it is not "absent".
            return SelfReport.NoProducer(RegistryBasis, InstalledMemberShortName);
        }
    }

    /// Whether the library exposes the member at all. On 0.9.6 it does — as a **public instance**
    /// property — and that is precisely the fact this cell refuses to act on: exported is not the same
    /// as reachable without loading a module.
    public static bool LoadedIsExported() =>
        LoadedType()?.GetProperty(LoadedSimpleName, BindingFlags.Public | BindingFlags.Instance) is not null;

    /// No read-only producer exists for this cell on any package version this project has measured: the
    /// member is an instance property, the instance constructors are not public, and the one public way
    /// to an instance is <c>LoadModuleFromResource(Assembly, string)</c>, which loads a module into the
    /// driver. Refusing to make that call is the whole reason this cell stays <c>no_producer</c> after
    /// the upgrade — it is not a leftover, and it is not <c>false</c>.
    public static SelfReport Loaded() => SelfReport.NoProducer(ProcessHandleBasis, LoadedMemberShortName);

    /// A hand-over point for whoever does open the device: pass the instance and the value becomes
    /// self-reported instead of <c>no_producer</c>. Kept as an argument, not a call, so nothing here
    /// reaches for the driver. A device-open code is **not** an instance and must not be routed here.
    public static SelfReport LoadedFromInstance(object? pawnIoInstance)
    {
        if (pawnIoInstance is null)
            return Loaded();

        var property = pawnIoInstance.GetType().GetProperty(LoadedSimpleName, BindingFlags.Public | BindingFlags.Instance);
        if (property?.GetValue(pawnIoInstance) is bool value)
            return SelfReport.Asserted(value, ProcessHandleBasis, LoadedMemberShortName);

        return SelfReport.NoProducer(ProcessHandleBasis, LoadedMemberShortName);
    }

    private static PropertyInfo? FindStaticProperty(string name) =>
        LoadedType()?.GetProperty(name, BindingFlags.Public | BindingFlags.Static);

    private static Type? LoadedType()
    {
        try { return LibraryIdentity.LoadedLibAssembly().GetType(InstalledMemberName); }
        catch (Exception) { return null; }
    }
}
