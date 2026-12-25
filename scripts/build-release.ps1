# Builds the release Hulk-Smash installer in two stages and prints the final
# artifact path, size, and SHA-256.
#
# Stage 1 builds hulk-helper.exe. Stage 2 builds hulk-setup.exe with the helper
# embedded via HULK_HELPER_EXE (see assets/payloads/README.md).
#
# Optional parameters:
#   -WebView2LoaderPath  Path to WebView2Loader.dll embedded as RCDATA 102.
#   -MsiPath             Path to an .msi payload embedded as RCDATA 103.
#
# Both stages use --release. Run from the repository root or anywhere; the
# script resolves the repo root from its own location.

[CmdletBinding()]
param(
    [string]$WebView2LoaderPath,
    [string]$MsiPath
)

$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

# Optional payload environment variables consumed by build.rs.
if ($WebView2LoaderPath) {
    if (-not (Test-Path $WebView2LoaderPath)) {
        throw "WebView2LoaderPath not found: $WebView2LoaderPath"
    }
    $env:WEBVIEW2_LOADER_DLL = (Resolve-Path $WebView2LoaderPath).Path
    Write-Host "Embedding WebView2Loader.dll: $env:WEBVIEW2_LOADER_DLL"
}
if ($MsiPath) {
    if (-not (Test-Path $MsiPath)) {
        throw "MsiPath not found: $MsiPath"
    }
    $env:LDB_MSI = (Resolve-Path $MsiPath).Path
    Write-Host "Embedding MSI payload: $env:LDB_MSI"
}

Write-Host '=== Stage 1: building hulk-helper (release) ==='
cargo build --release --bin hulk-helper
if ($LASTEXITCODE -ne 0) {
    throw 'Stage 1 failed: cargo build --release --bin hulk-helper'
}

$helperPath = Join-Path $repoRoot 'target\release\hulk-helper.exe'
if (-not (Test-Path $helperPath)) {
    throw "Helper binary not found after stage 1: $helperPath"
}

Write-Host '=== Stage 2: building hulk-setup (release, helper embedded) ==='
$env:HULK_HELPER_EXE = $helperPath
cargo build --release --bin hulk-setup
if ($LASTEXITCODE -ne 0) {
    throw 'Stage 2 failed: cargo build --release --bin hulk-setup'
}

$setupPath = Join-Path $repoRoot 'target\release\hulk-setup.exe'
if (-not (Test-Path $setupPath)) {
    throw "Setup binary not found after stage 2: $setupPath"
}

$sizeBytes = (Get-Item $setupPath).Length
$sizeMiB = [math]::Round($sizeBytes / 1MB, 2)
$sha256 = (Get-FileHash -Path $setupPath -Algorithm SHA256).Hash.ToLowerInvariant()

Write-Host ''
Write-Host '=== Release artifact ==='
Write-Host "Path:    $setupPath"
Write-Host "Size:    $sizeBytes bytes ($sizeMiB MiB)"
Write-Host "SHA-256: $sha256"
