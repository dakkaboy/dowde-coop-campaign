param([string]$GameDir)
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$vcLib = 'D:\Dev\tools\VS2026BuildTools\VC\Tools\MSVC\14.44.35207\lib\x64'
$sdkLib = 'D:\Dev\tools\WindowsSDK28000\Lib\10.0.28000.0'
if ((Test-Path $vcLib) -and (Test-Path (Join-Path $sdkLib 'ucrt\x64'))) {
    $env:LIB = "$vcLib;$sdkLib\ucrt\x64;$sdkLib\um\x64"
}
$targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$ErrorActionPreference = 'Continue'
cargo build --release --manifest-path (Join-Path $root 'Cargo.toml') 2>&1 | ForEach-Object { Write-Host "$_" }
$cargoCode = $LASTEXITCODE
$ErrorActionPreference = 'Stop'
if ($cargoCode -ne 0) { throw "cargo build failed ($cargoCode)" }
$dll = Join-Path $targetRoot 'release\KronusCoopMod.dll'
if (-not (Test-Path $dll)) { throw "KronusCoopMod.dll not found at $dll" }
Write-Host "Built: $dll"
if ($GameDir) {
    Copy-Item $dll (Join-Path $GameDir 'KronusCoopMod.dll') -Force
    $modSrc = Join-Path $root 'mod'
    if (Test-Path $modSrc) {
        Copy-Item (Join-Path $modSrc '*') $GameDir -Recurse -Force
    }
    $oldUi = Join-Path $GameDir 'KronusCoopUI.dll'
    if (Test-Path $oldUi) {
        Remove-Item $oldUi -Force -ErrorAction SilentlyContinue
    }
    Write-Host "Installed to $GameDir"
}
