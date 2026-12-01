# Start a title on a native Windows/NVIDIA build.
#   .\scripts\play.ps1 -Exe 'D:\Games\...\default.xbe'
#   .\scripts\play.ps1 -Exe 'D:\Games\...\default.xbe' -Fsr4K balanced
#   .\scripts\play.ps1 -Exe 'D:\Games\...\default.xbe' -More @{ VICTORY_PANEL='1' }
# Run as the normal desktop user, not elevated, so the driver uses the usual shader cache.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Exe,
    [ValidateSet('quality', 'balanced', 'performance')][string]$Fsr4K,
    [ValidateSet('diag', 'release')][string]$Build = 'release',
    [switch]$NoRayTracing,
    [hashtable]$More = @{}
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$profile = if ($Build -eq 'diag') { 'diag' } else { 'release' }
$victory = Join-Path $root "target\x86_64-pc-windows-msvc\$profile\victory.exe"
if (-not (Test-Path $victory)) {
    throw "No $victory. Build first with .\scripts\build.ps1 -Build $Build."
}
if (-not (Test-Path $Exe)) { throw "No game executable at $Exe." }
$Exe = (Resolve-Path $Exe).Path

# NVIDIA defaults tuned for a 12 GB RTX 4070 Ti. The pool cap leaves room for
# title memory, descriptor heaps, and transient allocations; override any item
# with -More @{ NAME='value' }.
$settings = @{
    VICTORY_D3D12_DRED = 'light'
    VICTORY_TEXTURE_POOL_MB = '1536'
    VICTORY_VRAM_BUDGET_MB = '9216'
    VICTORY_PIPELINE_WORKERS = '10'
    VICTORY_WARM_LONGEST_S = '120'
    VICTORY_DRAW_WAIT_MS = '50'
    VICTORY_DISPATCH_WAIT_MS = '100'
}
if (-not $NoRayTracing) {
    $settings.VICTORY_BVH_BUILDER = '1'
    $settings.VICTORY_BVH_IN_PLACE = '1'
}
if ($Fsr4K) { $settings.VICTORY_FSR_4K = $Fsr4K.ToLowerInvariant() }

# Use the newest installed Windows SDK tools for optional shader validation
# and the RT benchmark, unless the caller supplied explicit paths.
$sdkBin = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
if (-not $env:VICTORY_DXIL -and (Test-Path $sdkBin)) {
    $found = Get-ChildItem $sdkBin -Filter dxil.dll -Recurse -ErrorAction SilentlyContinue |
        Where-Object { $_.DirectoryName -match '[\\/]x64$' } |
        Sort-Object FullName -Descending | Select-Object -First 1
    if ($found) { $settings.VICTORY_DXIL = $found.FullName }
}
if (-not $env:VICTORY_DXC -and (Test-Path $sdkBin)) {
    $found = Get-ChildItem $sdkBin -Filter dxc.exe -Recurse -ErrorAction SilentlyContinue |
        Where-Object { $_.DirectoryName -match '[\\/]x64$' } |
        Sort-Object FullName -Descending | Select-Object -First 1
    if ($found) { $settings.VICTORY_DXC = $found.FullName }
}
foreach ($key in $More.Keys) { $settings[$key] = [string]$More[$key] }

# Clear stale knobs inherited from another run, but leave locations of the
# user's game/config/cache/data and FidelityFX SDK alone.
$paths = @('VICTORY_CONFIG', 'VICTORY_GAME_DIR', 'VICTORY_CACHE_DIR', 'VICTORY_DATA_DIR', 'VICTORY_FIDELITYFX_DIR')
$discarded = @(Get-ChildItem Env: | Where-Object {
    $_.Name.StartsWith('VICTORY_', [StringComparison]::OrdinalIgnoreCase) -and
    $_.Name -notin $paths -and $_.Name -notin $More.Keys
})
foreach ($entry in $discarded) { Remove-Item "Env:$($entry.Name)" -ErrorAction SilentlyContinue }
foreach ($key in $settings.Keys) { Set-Item "Env:$key" $settings[$key] }
if ($discarded.Count -gt 0) {
    Write-Host "Cleared inherited VIctory settings: $(($discarded.Name | Sort-Object) -join ', ')"
}

Push-Location $root
try {
    & $victory run $Exe --execute
    $code = $LASTEXITCODE
} finally {
    Pop-Location
}
exit $code
