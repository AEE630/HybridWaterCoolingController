#Requires -Version 7.0
param([Parameter(Mandatory)][string]$TargetDir)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$gui = Join-Path $repo 'software/host-bypass-rev2/crates/bypass-gui'
$config = Get-Content -Raw -LiteralPath "$gui/tauri.conf.json" | ConvertFrom-Json
$release = Join-Path $TargetDir 'release'
$sidecar = Join-Path $release 'sidecar-lhm'
$legal = if (Test-Path "$repo/tools/public-source/LICENSE") { "$repo/tools/public-source" } else { $repo }

foreach ($binary in "$release/bypass-gui.exe", "$sidecar/sidecar-lhm.exe", "$sidecar/sidecar-lhm.dll") {
    $info = (Get-Item -LiteralPath $binary).VersionInfo
    if ($info.ProductName -cne $config.productName -or $info.ProductVersion -cne $config.version -or
        $info.CompanyName -cne $config.bundle.publisher -or $info.LegalCopyright -cne $config.bundle.copyright) {
        throw "Product metadata mismatch in $binary"
    }
    Write-Output "$binary $($info.ProductName) $($info.ProductVersion) $($info.CompanyName)"
}
$files = @('LICENSE', 'THIRD-PARTY-NOTICES.txt')
$files += Get-ChildItem -File -LiteralPath "$legal/licenses" | ForEach-Object { "licenses/$($_.Name)" }
foreach ($file in $files) {
    if ((Get-FileHash -LiteralPath "$sidecar/$file").Hash -ne (Get-FileHash -LiteralPath "$legal/$file").Hash) {
        throw "Missing or stale distribution file: $file"
    }
}
