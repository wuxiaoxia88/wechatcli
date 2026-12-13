<#
.SYNOPSIS
    Build and atomically install `wx.exe` on Windows (x86_64).
.DESCRIPTION
    Builds the release binary into `$env:LOCALAPPDATA\wechatcli-target` (overridable via
    `$env:CARGO_TARGET_DIR`), verifies `--version` on a staged temporary binary, stops any
    running `wx-daemon`, and atomically replaces `$env:USERPROFILE\.local\bin\wx.exe`.
    Never modifies or re-signs WeChat installation files.
#>
[CmdletBinding()]
param(
    [switch]$Offline
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $env:LOCALAPPDATA "wechatcli-target" }
$BinDir = Join-Path $env:USERPROFILE ".local\bin"
$Dest = Join-Path $BinDir "wx.exe"

Write-Host "[install] Building release wx.exe (CARGO_TARGET_DIR=$TargetDir)..."
$env:CARGO_TARGET_DIR = $TargetDir
Push-Location $RepoRoot
try {
    $buildArgs = @("build", "--release", "--locked")
    if ($Offline) { $buildArgs += "--offline" }
    & cargo @buildArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
} finally {
    Pop-Location
}

$Built = Join-Path $TargetDir "release\wx.exe"
if (-not (Test-Path $Built)) {
    throw "Release binary not found at $Built"
}

New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
$Staged = Join-Path $BinDir (".wx.new.{0}.exe" -f [System.Guid]::NewGuid().ToString("N"))

try {
    Copy-Item -Path $Built -Destination $Staged -Force
    $ver = & $Staged --version
    if ($LASTEXITCODE -ne 0) { throw "Staged binary --version check failed" }
    Write-Host "[install] Verified staged binary: $ver"

    if (Test-Path $Dest) {
        try { & $Dest daemon stop | Out-Null } catch {}
    }

    Move-Item -Path $Staged -Destination $Dest -Force
    Write-Host "[install] Installed to $Dest"
} finally {
    if (Test-Path $Staged) {
        Remove-Item -Path $Staged -Force -ErrorAction SilentlyContinue
    }
}

Write-Host ""
Write-Host "Next steps (Windows, no WeChat modification needed):"
Write-Host "  1. Add '$BinDir' to your User PATH if not present."
Write-Host "  2. Open an Administrator PowerShell while WeChat 4.x is logged in and run:"
Write-Host "       wx init"
Write-Host "  3. Subsequent queries run as a normal user:"
Write-Host "       wx doctor --json"
Write-Host "       wx asr install   # optional offline voice transcription"
Write-Host "       wx ocr status    # check system OCR availability"
Write-Host "Windows OCR is unverified on hardware. Check package identity and Simplified Chinese OCR language support."
if (-not (Get-Command ffmpeg.exe -CommandType Application -ErrorAction SilentlyContinue)) {
    Write-Warning "HEVC/wxgf OCR requires ffmpeg.exe. Install ffmpeg, add its directory to PATH and restart the daemon."
}
