<#
.SYNOPSIS
    Uninstall `wx.exe` and optionally remove `~/.wechatcli` (including DPAPI key vault).
.DESCRIPTION
    Never touches WeChat installation or WeChat data directories.
#>
[CmdletBinding()]
param(
    [switch]$DryRun,
    [switch]$KeepData
)

$ErrorActionPreference = "Stop"

$BinPath = Join-Path $env:USERPROFILE ".local\bin\wx.exe"
$DataDir = Join-Path $env:USERPROFILE ".wechatcli"

Write-Host "[uninstall] Target binary : $BinPath"
if (-not $KeepData) {
    Write-Host "[uninstall] Target data   : $DataDir (includes config, state.db, logs, models, keys.dpapi)"
}

if ($DryRun) {
    Write-Host "[uninstall] Dry-run complete. No files were modified."
    exit 0
}

if (Test-Path $BinPath) {
    try { & $BinPath daemon stop | Out-Null } catch {}
    $confirmBin = Read-Host "Remove $BinPath ? [y/N]"
    if ($confirmBin -match '^[yY]$') {
        Remove-Item -Path $BinPath -Force
        Write-Host "[uninstall] Removed $BinPath"
    }
}

if (-not $KeepData -and (Test-Path $DataDir)) {
    $confirmData = Read-Host "Remove $DataDir (irreversible, includes DPAPI keys and models)? [y/N]"
    if ($confirmData -match '^[yY]$') {
        Remove-Item -Path $DataDir -Recurse -Force
        Write-Host "[uninstall] Removed $DataDir"
    }
}

Write-Host "[uninstall] Done. WeChat files were not touched."
