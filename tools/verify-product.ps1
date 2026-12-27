#Requires -Version 7.0
param(
    [Parameter(Mandatory, ParameterSetName='Host')][string]$TargetDir,
    [Parameter(Mandatory, ParameterSetName='Sidecar')][string]$SidecarDirectory
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$gui = Join-Path $repo 'software/host-bypass-rev2/crates/bypass-gui'
$config = Get-Content -Raw -LiteralPath "$gui/tauri.conf.json" | ConvertFrom-Json
$project = [xml](Get-Content "$repo/software/host-bypass-rev2/sidecar-lhm/sidecar-lhm.csproj" -Raw)
$sidecar = $SidecarDirectory
$products = @{}
if ($TargetDir) {
    $release = Join-Path $TargetDir 'release'
    $sidecar = Join-Path $release 'sidecar-lhm'
    $products["$release/bypass-gui.exe"] = $config.version
}
$products["$sidecar/sidecar-lhm.exe"] = $project.Project.PropertyGroup.Version
$products["$sidecar/sidecar-lhm.dll"] = $project.Project.PropertyGroup.Version
$legal = if (Test-Path "$repo/tools/public-source/LICENSE") { "$repo/tools/public-source" } else { $repo }

foreach ($binary in $products.Keys) {
    $info = (Get-Item -LiteralPath $binary).VersionInfo
    if ($info.ProductName -cne $config.productName -or $info.ProductVersion -cne $products[$binary] -or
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
