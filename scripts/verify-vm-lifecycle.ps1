<#
.SYNOPSIS
    Automated installation, upgrade, deactivation, and zero-residue uninstallation
    verification script for RME (designed for Windows 11 VM snapshot testing).
#>
param(
    [string]$ReleaseDir = "$PSScriptRoot\..\target\release",
    [string]$TestInstallDir = "$env:TEMP\RME_VM_TestInstall"
)

$ErrorActionPreference = "Stop"
$SetupExe = Join-Path $ReleaseDir "rme-setup.exe"
if (-not (Test-Path $SetupExe)) {
    throw "rme-setup.exe not found at '$SetupExe'. Run 'cargo build --release --workspace' first."
}

if (Test-Path $TestInstallDir) {
    Remove-Item -Recurse -Force $TestInstallDir
}

Write-Host "[1/6] Running compatibility check..."
& $SetupExe --check

Write-Host "[2/6] Running clean install (unprivileged, isolated dir, with 32 MiB reserve)..."
& $SetupExe --install --dir $TestInstallDir --source-dir $ReleaseDir --reserve-mb 32 --reserve-now --confirm
if ($LASTEXITCODE -ne 0) { throw "Clean install failed" }

$cfg = Get-Content (Join-Path $TestInstallDir "config.json") -Raw
if ($cfg -notmatch '"experimental_enabled": false') {
    throw "Safety violation: experimental feature was auto-enabled on install!"
}

Write-Host "[3/6] Simulating in-place upgrade..."
& $SetupExe --install --dir $TestInstallDir --source-dir $ReleaseDir --reserve-mb 32 --confirm
if ($LASTEXITCODE -ne 0) { throw "Upgrade failed" }

Write-Host "[4/6] Exporting diagnostic report..."
$diagFile = Join-Path $env:TEMP "rme_vm_diag.json"
& $SetupExe --diagnostics $diagFile --dir $TestInstallDir
if (-not (Test-Path $diagFile)) { throw "Diagnostic export missing" }
Remove-Item $diagFile -Force

Write-Host "[5/6] Testing feature deactivation..."
& $SetupExe --deactivate --dir $TestInstallDir
if (Test-Path (Join-Path $TestInstallDir "rme_backing.rme")) {
    throw "Deactivation failed to remove backing file"
}

Write-Host "[6/6] Running complete uninstall and zero-residue audit..."
& $SetupExe --uninstall --dir $TestInstallDir --confirm
if (Test-Path $TestInstallDir) {
    throw "Residual files left in '$TestInstallDir' after uninstall!"
}

Write-Host "PASS: Clean install, upgrade, diagnostics, deactivation, and zero-residue uninstall verified."
