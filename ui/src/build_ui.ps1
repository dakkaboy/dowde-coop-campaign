param([string]$GameDir = "F:\SteamLibrary\steamapps\common\Dawn of War Definitive Edition")
$ErrorActionPreference = 'Stop'
$src = $PSScriptRoot
$vc = 'D:\Dev\tools\VS2022BuildTools\VC\Auxiliary\Build\vcvars64.bat'
$sdkInc = 'D:\Dev\tools\WindowsSDK28000\Include\10.0.28000.0'
$sdkLib = 'D:\Dev\tools\WindowsSDK28000\Lib\10.0.28000.0'
$cmd = @"
@echo off
call "$vc" >nul
set INCLUDE=$sdkInc\ucrt;$sdkInc\um;$sdkInc\shared;%INCLUDE%
set LIB=$sdkLib\ucrt\x64;$sdkLib\um\x64;%LIB%
cd /d "$src"
cl /nologo /O2 /EHsc /MT /std:c++17 /LD kronuscoop_ui.cpp /Fe:KronusCoopUI.dll /link /EXPORT:GetDllInterface /EXPORT:GetDllVersion user32.lib
"@
$bat = Join-Path $env:TEMP 'build_kronuscoop_ui.bat'
Set-Content -Path $bat -Value $cmd -Encoding ascii
& cmd.exe /c $bat
if ($LASTEXITCODE -ne 0) { throw "compile failed" }
$dll = Join-Path $src 'KronusCoopUI.dll'
if (-not (Test-Path $dll)) { throw "KronusCoopUI.dll missing" }
Copy-Item $dll (Join-Path $GameDir 'KronusCoopUI.dll') -Force
Write-Host "Installed KronusCoopUI.dll to $GameDir"
