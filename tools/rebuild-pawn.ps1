#Requires -Version 7.0
# Test a local rebuild in an isolated directory. Never install modules or run a sensor read.
[CmdletBinding()]
param(
    [string]$SourceRoot = $PSScriptRoot,
    [Parameter(Mandatory)][string]$SidecarDirectory,
    [Parameter(Mandatory)][string]$OutputDirectory,
    [string]$PawnCompiler = 'pawncc'
)
$ErrorActionPreference = 'Stop'
$src = (Resolve-Path -LiteralPath $SourceRoot).Path
$sidecar = (Resolve-Path -LiteralPath $SidecarDirectory).Path
$cc = (Get-Command $PawnCompiler -CommandType Application).Source
$work = (New-Item -ItemType Directory -Path $OutputDirectory).FullName
$project = "$work/LibreHardwareMonitorLib/LibreHardwareMonitorLib"
$resources = "$project/Resources/PawnIo"
Copy-Item -LiteralPath "$src/LibreHardwareMonitorLib", "$src/PawnIO.Modules" -Destination $work -Recurse
New-Item -ItemType Directory -Path $resources -Force | Out-Null

function Read-PawnResources([string]$Library) {
    $inputStream = [IO.File]::OpenRead($Library)
    $reader = [Reflection.PortableExecutable.PEReader]::new($inputStream)
    try {
        $metadata = [Reflection.Metadata.PEReaderExtensions]::GetMetadataReader($reader)
        $data = $reader.GetSectionData($reader.PEHeaders.CorHeader.ResourcesDirectory.RelativeVirtualAddress)
        $modules = @{}
        foreach ($handle in $metadata.ManifestResources) {
            $resource = $metadata.GetManifestResource($handle)
            $name = $metadata.GetString($resource.Name)
            if ($name -cnotmatch '^LibreHardwareMonitor\.Resources\.PawnIo\.([A-Za-z0-9]+)\.bin$') { continue }
            $offset = [int]$resource.Offset
            $size = [BitConverter]::ToInt32([byte[]]$data.GetContent($offset, 4), 0)
            $modules[$Matches[1]] = [byte[]]$data.GetContent($offset + 4, $size)
        }
        if ($modules.Count -ne 12) { throw 'Review the changed PawnIO resource list.' }
        return $modules
    } finally {
        $reader.Dispose()
        $inputStream.Dispose()
    }
}

$original = Read-PawnResources "$sidecar/LibreHardwareMonitorLib.dll"
Push-Location "$work/PawnIO.Modules"
try {
    foreach ($name in ($original.Keys | Sort-Object)) {
        & $cc "$name.p" '-iinclude' '-C64' '-;+' '-(+' '-p'
        if ($LASTEXITCODE) { throw "Pawn compilation failed for $name" }
        $amx = [IO.File]::ReadAllBytes("$PWD/$name.amx")
        $signed = $original[$name]
        # Upstream .bin = little-endian signature length, signature, AMX bytecode.
        $start = 4 + [BitConverter]::ToUInt32($signed, 0)
        if ($start -ne 516 -or $signed.Length -ne $start + $amx.Length -or
            [Convert]::ToBase64String($signed, $start, $amx.Length) -cne [Convert]::ToBase64String($amx)) {
            throw "AMX differs from the published module: $name"
        }
        # Deliberately distinct unsigned resource for build/embedding tests only.
        [IO.File]::WriteAllBytes("$resources/$name.bin", $amx)
        Write-Output "AMX match $name ($($amx.Length) bytes)"
    }
} finally {
    Pop-Location
}

& dotnet build "$project/LibreHardwareMonitorLib.csproj" -c Release -f net8.0 -p:TargetFrameworks=net8.0 -p:RuntimeIdentifiers=win-x64 -p:Platform=x64 -p:GeneratePackageOnBuild=false -p:EnableSourceLink=false -o "$work/library"
if ($LASTEXITCODE) { throw 'LHM rebuild failed' }
$probe = "$work/test-only"
Copy-Item -LiteralPath $sidecar -Destination $probe -Recurse
Copy-Item -LiteralPath "$work/library/LibreHardwareMonitorLib.dll" -Destination $probe -Force
$rebuilt = Read-PawnResources "$probe/LibreHardwareMonitorLib.dll"
foreach ($name in $original.Keys) {
    $actual = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($rebuilt[$name]))
    if ($actual -cne (Get-FileHash "$resources/$name.bin").Hash) { throw "Replacement failed: $name" }
}
$hello = & "$probe/sidecar-lhm.exe" hello --no-facts
if ($LASTEXITCODE -or ($hello | ConvertFrom-Json).msg -ne 'hello' -or
    ($hello | ConvertFrom-Json).lib_version -ne (Get-Item "$probe/LibreHardwareMonitorLib.dll").VersionInfo.FileVersion) {
    throw 'Sidecar could not load the rebuilt library.'
}
Write-Output 'PASS: 12 AMX comparisons, 12 replacement resources and a non-sampling sidecar hello. Test copy only.'
