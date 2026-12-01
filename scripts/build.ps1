# Native Windows/MSVC build. Run from a Visual Studio Developer PowerShell so
# cl.exe and the Windows SDK are on PATH.
#   .\scripts\build.ps1                     # optimized x86-64-v3 build
#   .\scripts\build.ps1 -Build diag         # diagnostics profile
#   .\scripts\build.ps1 -Portable           # omit the AVX2 x86-64-v3 tuning
[CmdletBinding()]
param(
    [ValidateSet('diag', 'release')][string]$Build = 'release',
    [switch]$Portable,
    [string]$Package = 'victory'
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw 'Rust/cargo is not installed. Install Rust via rustup; rust-toolchain.toml selects the pinned toolchain and Windows target.'
}
if (-not (Get-Command cl.exe -ErrorAction SilentlyContinue) -or -not (Get-Command link.exe -ErrorAction SilentlyContinue)) {
    throw 'MSVC C/C++ tools are not on PATH. Open a Visual Studio Developer PowerShell (Desktop development with C++ workload + Windows 10/11 SDK).'
}
$env:CARGO_BUILD_TARGET = 'x86_64-pc-windows-msvc'
$env:CARGO_TARGET_DIR = Join-Path $root 'target'
if ($Portable) {
    Remove-Item Env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS -ErrorAction SilentlyContinue
} else {
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-C target-cpu=x86-64-v3'
}
$cargoArgs = @('build', '--locked', '--target', 'x86_64-pc-windows-msvc', '-p', $Package)
if ($Build -eq 'diag') {
    $cargoArgs += @('--profile', 'diag', '--features', 'diagnostics')
} else {
    $cargoArgs += '--release'
}
Push-Location $root
try {
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} finally {
    Pop-Location
}
$profile = if ($Build -eq 'diag') { 'diag' } else { 'release' }
$exe = Join-Path $root "target\x86_64-pc-windows-msvc\$profile\victory.exe"
Write-Host "Built: $exe"
