#Requires -Version 7.0
[CmdletBinding()]
param(
    [switch]$FirmwareBuilds,
    [switch]$Rev2Only,
    [switch]$OtaRelease
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$logDir = Join-Path $repoRoot 'artifacts/verification'
New-Item -ItemType Directory -Force -Path $logDir | Out-Null
$results = [System.Collections.Generic.List[object]]::new()

function Invoke-Check {
    param([string]$Name, [string]$Exe, [string[]]$CommandArgs, [string]$Directory = $repoRoot)
    $logFile = Join-Path $logDir ($Name + '.log')
    Write-Host "Running $Name ..."
    Push-Location $Directory
    try {
        & $Exe @CommandArgs *> $logFile
        $code = $LASTEXITCODE
    } catch {
        $_ | Out-String | Set-Content -LiteralPath $logFile -Encoding utf8
        $code = 1
    } finally {
        Pop-Location
    }
    $results.Add([PSCustomObject]@{ Check = $Name; ExitCode = $code; Log = $logFile })
    if ($code -eq 0) {
        Write-Host "PASS $Name" -ForegroundColor Green
    } else {
        Write-Host "FAIL $Name (exit $code)" -ForegroundColor Red
        Get-Content -LiteralPath $logFile -Tail 20 | Write-Host
    }
}

$rev2Root = Join-Path $repoRoot 'software/host-bypass-rev2'
Invoke-Check 'distribution-licenses' 'python' @('tools/distribution.py')
Invoke-Check 'rev2-tests' 'cargo' @('test', '--workspace', '--locked') $rev2Root
Invoke-Check 'rev2-release' 'cargo' @('build', '--locked', '--release', '-p', 'bypass-gui') $rev2Root
$rev2FrontendTests = @(Get-ChildItem -LiteralPath (Join-Path $rev2Root 'tools/ui-preview/tests') -Filter '*.test.mjs' | Sort-Object Name | Select-Object -ExpandProperty FullName)
if ($rev2FrontendTests.Count -eq 0) { throw 'No rev2 frontend test files found; check the workspace layout.' }
Invoke-Check 'rev2-frontend' 'node' (@('--test') + $rev2FrontendTests)
Invoke-Check 'rev2-sidecar' 'dotnet' @('run', '--', 'selftest') (Join-Path $rev2Root 'sidecar-lhm')
# The GUI loads the published copy beside its executable, not the self-test build.
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
if ($env:CARGO_BUILD_TARGET) { $targetDir = Join-Path $targetDir $env:CARGO_BUILD_TARGET }
$sidecarDir = Join-Path $targetDir 'release/sidecar-lhm'
Invoke-Check 'rev2-sidecar-publish' 'dotnet' @(
    'publish', 'sidecar-lhm/sidecar-lhm.csproj', '-c', 'Release', '-o', $sidecarDir
) $rev2Root

$publishRoot = if ([IO.Path]::IsPathRooted($targetDir)) { $targetDir } else { Join-Path $rev2Root $targetDir }
Invoke-Check 'distribution-metadata' 'pwsh' @(
    '-NoProfile', '-File', 'tools/verify-product.ps1', '-TargetDir', $publishRoot
)

if ($OtaRelease) {
    Invoke-Check 'ota-release-tests' 'node' @('--test', 'tools/ota/release.test.mjs')
}

if ($FirmwareBuilds) {
    $v2Project = Join-Path $repoRoot 'firmware/rp2040-v2'
    Invoke-Check 'rp2040-ota-image-tests' 'node' @('--test', 'test/ota-image.test.mjs') $v2Project
    Invoke-Check 'rp2040-bypass-build' 'pio' @('run', '-d', 'firmware/rp2040-bypass')
    Invoke-Check 'rp2040-bypass-tests' 'pio' @('test', '-d', 'firmware/rp2040-bypass', '-e', 'legacy_protocol')
    $buildDir = if ($env:PLATFORMIO_BUILD_DIR) { $env:PLATFORMIO_BUILD_DIR } else { '.pio/build' }
    $backportProject = Join-Path $repoRoot 'firmware/rp2040-v1backport'
    foreach ($test in 'pump_tach', 'usb_recovery') {
        $name = 'rp2040-v1backport-' + $test.Replace('_', '-')
        $binary = Join-Path $logDir "$name-test.exe"
        $sources = @("test/$test.c")
        if ($test -eq 'usb_recovery') { $sources += 'src/protocol/usb_recovery.c' }
        $flags = @('-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-Iinclude')
        Invoke-Check "$name-test-build" 'gcc' ($flags + $sources + @('-o', $binary)) $backportProject
        if ($results[-1].ExitCode -eq 0) {
            Invoke-Check "$name-test" $binary @() $backportProject
        }
    }
    $firmwareBuildsByVariant = [ordered]@{
        v1backport = 'rp2040_v1backport'
        'v1backport-usb-recovery' = 'rp2040_v1backport_usb_recovery'
        panel = 'rp2040_v2'; headless = 'rp2040_v2_headless'
        'display-only' = 'rp2040_v2_display_only'; 'panel-dma' = 'rp2040_v2_panel_dma'
    }
    foreach ($variant in $firmwareBuildsByVariant.Keys) {
        $buildEnv = $firmwareBuildsByVariant[$variant]
        $checkName = $buildEnv.Replace('_', '-')
        $isBackport = $variant -in @('v1backport', 'v1backport-usb-recovery')
        $project = if ($isBackport) { $backportProject } else { $v2Project }
        $profile = if ($isBackport) { 'confirmed' } else { 'provisional' }
        Invoke-Check "$checkName-build" 'pio' @('run', '-d', $project, '-e', $buildEnv)
        if ($results[-1].ExitCode -eq 0) {
            Invoke-Check "$checkName-$profile-image" 'node' @(
                'scripts/verify-ota-image.mjs', (Join-Path $buildDir "$buildEnv/firmware.uf2"), $variant
            ) $project
        }
    }
    Invoke-Check 'rp2040-usb-cdc-tests' 'pio' @('test', '-d', $v2Project, '-e', 'usb_cdc_codec')
    Invoke-Check 'rp2040-v2-tests' 'pio' @('test', '-d', $v2Project, '-e', 'v2_controller', '-e', 'v2_platform', '-e', 'v2_panel', '-e', 'v2_panel_dma')
    $simulator = Join-Path $logDir 'rp2040-v2-sim.exe'
    Invoke-Check 'rp2040-v2-sim-build' 'gcc' @(
        '-std=c11', '-Wall', '-Wextra', '-Werror', '-Iinclude',
        'test/simulator/v2_controller_sim.c', 'src/control/controller_v2.c',
        'src/control/temperature_calibration.c',
        'src/protocol/controller_v2_usb.c', 'src/protocol/usb_cdc_codec.c', '-o', $simulator
    ) $v2Project
    if ($results[-1].ExitCode -eq 0) {
        $previousSimulator = $env:HWCC_V2_SIMULATOR
        try {
            $env:HWCC_V2_SIMULATOR = $simulator
            Invoke-Check 'usb-cdc-v2-integration' 'cargo' @(
                'test', '--locked', '-p', 'bypass-core', '--test', 'v2_controller_sim', '--', '--ignored'
            ) $rev2Root
        } finally {
            $env:HWCC_V2_SIMULATOR = $previousSimulator
        }
    }
    foreach ($diagnostic in @('flow_diag', 'pin_test')) {
        Invoke-Check ($diagnostic + '-build') 'pio' @('run', '-d', "firmware/rp2040-bypass/tools/$diagnostic")
    }
}

$results | Format-Table -AutoSize
$summaryName = if ($Rev2Only) { 'rev2-summary.json' } else { 'summary.json' }
$results | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $logDir $summaryName) -Encoding utf8
if (@($results | Where-Object ExitCode -ne 0).Count -gt 0) { exit 1 }
exit 0
