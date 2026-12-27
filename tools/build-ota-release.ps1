#Requires -Version 7.0
[CmdletBinding()]
param(
    [ValidateSet('Software', 'Firmware', 'Both', 'Sidecar')]
    [string]$Component = 'Both',
    [switch]$IncludeSidecar,
    [Parameter(Mandatory)]
    [ValidatePattern('^release-\d{4}\.\d{2}\.\d{2}\.[1-9]\d*$')]
    [string]$ReleaseTag,
    [string]$PreviousIndex,
    [string]$OutputDirectory,
    [Parameter(Mandatory)]
    [string]$PublicKeyPath,
    [Parameter(Mandatory)]
    [string]$PrivateKeyPath,
    [ValidateSet('panel', 'headless', 'display-only', 'panel-dma', 'v1backport', 'v1backport-usb-recovery')]
    [string[]]$FirmwareVariant = 'panel'
)

$ErrorActionPreference = 'Stop'
$download = "https://github.com/AEE630/HybridWaterCoolingController/releases/download/$ReleaseTag/"
$PublicKeyPath = (Resolve-Path -LiteralPath $PublicKeyPath).Path
if ($PreviousIndex) { $PreviousIndex = (Resolve-Path -LiteralPath $PreviousIndex).Path }
$publicKey = (Get-Content -LiteralPath $PublicKeyPath -Raw).Trim()
$privateKeyFile = (Resolve-Path -LiteralPath $PrivateKeyPath).Path
$repo = (Resolve-Path "$PSScriptRoot/..").Path
$legal = if (Test-Path -LiteralPath "$repo/tools/public-source/LICENSE") { "$repo/tools/public-source" } else { $repo }
$hostRoot = Join-Path $repo 'software/host-bypass-rev2'
$gui = Join-Path $hostRoot 'crates/bypass-gui'
$target = Join-Path $hostRoot 'target'
$timestamp = (Get-Date).ToUniversalTime().ToString('yyyyMMdd-HHmmss-fff')
$scratchRoot = Join-Path $repo 'artifacts/ota-builds'
$scratch = Join-Path $scratchRoot ([guid]::NewGuid().ToString('N'))
$release = Join-Path $scratch 'input'
$assets = Join-Path $scratch 'assets'
$catalog = Join-Path $repo 'tools/ota/release.mjs'
$completed = Join-Path $repo "artifacts/releases/$timestamp"
if ($OutputDirectory) { $completed = [IO.Path]::GetFullPath($OutputDirectory) }
if (Test-Path -LiteralPath $completed) { throw "Output directory already exists: $completed" }
New-Item -ItemType Directory -Path $release | Out-Null

function Invoke-ReleaseTool([string]$Command, [string[]]$Arguments) {
    & $Command @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Command exited with status $LASTEXITCODE." }
}

function Invoke-ReleaseSignature([string]$Version, [string]$Artifact) {
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = (Get-Command node -CommandType Application | Select-Object -First 1).Source
    $start.UseShellExecute = $false
    # Sign with the installed CLI only. Build-time Node preload hooks must not run with the key.
    [void]$start.Environment.Remove('NODE_OPTIONS')
    [void]$start.Environment.Remove('NODE_PATH')
    foreach ($argument in @($tauriCli, 'signer', 'sign', '--app-version', $Version, $Artifact)) {
        $start.ArgumentList.Add($argument)
    }
    $start.Environment['TAURI_SIGNING_PRIVATE_KEY'] = (Get-Content -LiteralPath $privateKeyFile -Raw).Trim()
    if ($null -ne $previousPassword) {
        $start.Environment['TAURI_SIGNING_PRIVATE_KEY_PASSWORD'] = $previousPassword
    }
    $signer = [Diagnostics.Process]::Start($start)
    try {
        $signer.WaitForExit()
        if ($signer.ExitCode -ne 0) { throw "Tauri signer exited with status $($signer.ExitCode)." }
    } finally {
        $signer.Dispose()
    }
}

$previousKey = $env:TAURI_SIGNING_PRIVATE_KEY
$previousKeyPath = $env:TAURI_SIGNING_PRIVATE_KEY_PATH
$previousPassword = $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD
$previousTargetDir = $env:CARGO_TARGET_DIR
$previousFirmwareBuildDir = $env:PLATFORMIO_BUILD_DIR
try {
    Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY, Env:TAURI_SIGNING_PRIVATE_KEY_PATH, Env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD -ErrorAction SilentlyContinue
    Invoke-ReleaseTool 'python' @("$repo/tools/distribution.py")
    $env:CARGO_TARGET_DIR = $target
    Invoke-ReleaseTool 'npm.cmd' @('install', '--prefix', $scratch, '--ignore-scripts', '--no-audit',
        '--no-fund', '--no-package-lock', '@tauri-apps/cli@2.13.0')
    $tauriCli = Join-Path $scratch 'node_modules/@tauri-apps/cli/tauri.js'

    if ($Component -eq 'Sidecar' -or $IncludeSidecar) {
        Invoke-ReleaseTool 'python' @('-B', "$repo/tools/sidecar.py", 'build', $release)
        $project = [xml](Get-Content "$hostRoot/sidecar-lhm/sidecar-lhm.csproj" -Raw)
        $sidecarVersion = $project.Project.PropertyGroup.Version
        Invoke-ReleaseSignature $sidecarVersion "$release/Clearflow-LHM_${sidecarVersion}_win-x64.zip"
    }

    if ($Component -in 'Software','Both') {
        $SoftwareVersion = (Get-Content -LiteralPath "$gui/tauri.conf.json" -Raw | ConvertFrom-Json).version
        $workspace = Get-Content -LiteralPath "$hostRoot/Cargo.toml" -Raw
        if ($workspace -notmatch '(?m)^version\s*=\s*"([^"]+)"' -or $Matches[1] -ne $SoftwareVersion) {
            throw 'The Cargo workspace version must match the Tauri version.'
        }
        if ($SoftwareVersion -notmatch '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$') {
            throw 'SoftwareVersion must be a stable three-part version.'
        }
        # The default NSIS template sets Manufacturer but omits the PE CompanyName.
        $publisher = (Get-Content -LiteralPath "$gui/tauri.conf.json" -Raw | ConvertFrom-Json).bundle.publisher
        if ($publisher -notmatch '^[A-Za-z0-9 .-]+$') { throw 'Unexpected publisher for NSIS.' }
        $hook = Join-Path $scratch 'metadata.nsh'
        Set-Content -LiteralPath $hook -Value ('VIAddVersionKey "CompanyName" "' + $publisher + '"') -Encoding utf8NoBOM
        $resources = @{
            "$legal/LICENSE" = 'LICENSE'
            "$legal/THIRD-PARTY-NOTICES.txt" = 'THIRD-PARTY-NOTICES.txt'
            "$legal/README.md" = 'README.md'
            "$legal/licenses/" = 'licenses/'
        }
        $config = @{
            version = $SoftwareVersion
            bundle = @{
                active = $true
                createUpdaterArtifacts = $false
                resources = $resources
                windows = @{ nsis = @{ compression = 'zlib'; installerHooks = $hook } }
            }
            plugins = @{ updater = @{ pubkey = $publicKey } }
        } | ConvertTo-Json -Depth 5
        New-Item -ItemType Directory -Force -Path $target | Out-Null
        $configPath = Join-Path $target "ota-release-$timestamp.json"
        Set-Content -LiteralPath $configPath -Value $config -Encoding utf8NoBOM
        Push-Location $gui
        try {
            Invoke-ReleaseTool 'node' @($tauriCli, 'build', '--ci',
                '--target', 'x86_64-pc-windows-msvc', '--bundles', 'nsis', '--config', $configPath, '--', '--locked')
        } finally {
            Pop-Location
            Remove-Item -LiteralPath $configPath
        }
        $installerName = "Clearflow_${SoftwareVersion}_x64-setup.exe"
        $installer = Join-Path $target "x86_64-pc-windows-msvc/release/bundle/nsis/$installerName"
        if ((Get-Item -LiteralPath $installer).Length -gt 128MB) {
            throw 'The Windows installer exceeds the 128 MiB client download limit.'
        }
        $metadata = (Get-Item -LiteralPath $installer).VersionInfo
        if ($metadata.ProductName -cne 'Clearflow' -or $metadata.ProductVersion -cne $SoftwareVersion -or
            $metadata.CompanyName -cne $publisher) { throw 'NSIS product metadata mismatch.' }
        $publishedInstaller = Join-Path $release $installerName
        Copy-Item -LiteralPath $installer -Destination $publishedInstaller
        Invoke-ReleaseSignature $SoftwareVersion $publishedInstaller
        $signature = (Get-Content -LiteralPath "$publishedInstaller.sig" -Raw).Trim()
        @{
            version = $SoftwareVersion
            platforms = @{
                'windows-x86_64-nsis' = @{
                    signature = $signature
                    url = "$download$installerName"
                }
            }
        } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath "$release/latest.json" -Encoding utf8NoBOM
    }

    if ($Component -in 'Firmware','Both') {
        if ($env:PLATFORMIO_BUILD_FLAGS) {
            throw 'Clear PLATFORMIO_BUILD_FLAGS to build the selected firmware profile.'
        }
        $env:PLATFORMIO_BUILD_DIR = Join-Path $scratch 'pio'
        foreach ($selection in ($FirmwareVariant | Sort-Object -Unique)) {
            $variant = $selection.ToLowerInvariant()
            $backport = $variant -in @('v1backport', 'v1backport-usb-recovery')
            $firmware = if ($backport) { Join-Path $repo 'firmware/rp2040-v1backport' } else { Join-Path $repo 'firmware/rp2040-v2' }
            $profile = if ($backport) { 'confirmed' } else { 'provisional' }
            $buildEnv = @{
                v1backport = 'rp2040_v1backport'
                'v1backport-usb-recovery' = 'rp2040_v1backport_usb_recovery'
                panel = 'rp2040_v2'; headless = 'rp2040_v2_headless'
                'display-only' = 'rp2040_v2_display_only'; 'panel-dma' = 'rp2040_v2_panel_dma'
            }[$variant]
            Invoke-ReleaseTool 'pio' @('run', '-d', $firmware, '-e', $buildEnv)
            $builtImage = Join-Path $env:PLATFORMIO_BUILD_DIR "$buildEnv/firmware.uf2"
            $version = Invoke-ReleaseTool 'node' @("$firmware/scripts/verify-ota-image.mjs", $builtImage, $variant)
            $image = Join-Path $release "rp2040-v2-$profile-$variant-$version.uf2"
            Move-Item -LiteralPath $builtImage -Destination $image
            $manifest = Join-Path $release "firmware-rp2040-v2-$profile-$variant.json"
            @{
                schema = 2
                board = 'rp2040_v2'
                variant = $variant
                outputs_confirmed = $backport
                version = $version
                sha256 = (Get-FileHash -LiteralPath $image -Algorithm SHA256).Hash.ToLowerInvariant()
                size = (Get-Item -LiteralPath $image).Length
            } | ConvertTo-Json | Set-Content -LiteralPath $manifest -Encoding utf8NoBOM
            Invoke-ReleaseSignature $version $manifest
        }
    }

    $params = @($release, $assets, $ReleaseTag, $PublicKeyPath)
    if ($PreviousIndex) { $params += $PreviousIndex }
    Invoke-ReleaseTool 'node' (@($catalog, 'prepare') + $params)
    Invoke-ReleaseTool 'python' @("$repo/tools/distribution.py", '--assets', $assets)
    # Index schema version, independent of product versions.
    Invoke-ReleaseSignature '1.0.0' (Join-Path $release 'index.payload')
    Invoke-ReleaseTool 'node' @($catalog, 'seal', $release, $assets)
    Invoke-ReleaseSignature '1.0.0' (Join-Path $assets 'SHA256SUMS.txt')
    Invoke-ReleaseTool 'node' (@($catalog, 'verify') + $params)
    [IO.Directory]::CreateDirectory((Split-Path -Parent $completed)) | Out-Null
    [IO.Directory]::Move($assets, $completed)
} finally {
    $env:TAURI_SIGNING_PRIVATE_KEY = $previousKey
    $env:TAURI_SIGNING_PRIVATE_KEY_PATH = $previousKeyPath
    $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = $previousPassword
    $env:CARGO_TARGET_DIR = $previousTargetDir
    $env:PLATFORMIO_BUILD_DIR = $previousFirmwareBuildDir
    if ((Split-Path -Parent (Resolve-Path -LiteralPath $scratch).Path) -eq $scratchRoot) {
        Remove-Item -LiteralPath $scratch -Recurse -Force
    }
}
Write-Host "Release files are in $completed."
