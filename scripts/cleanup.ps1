# Reclaim the build/cache bloat without touching tracked files or the runnable
# release binaries.
#
#   .\scripts\cleanup.ps1                 # dry run: print what would be reclaimed
#   .\scripts\cleanup.ps1 -Apply          # delete the intermediate artefacts
#   .\scripts\cleanup.ps1 -Apply -Full    # cargo clean + every report/cache too
#
# What is kept with -Apply (the default):
#   - target\release\*.exe and any sibling *.dll (the built app stays runnable)
#   - web\node_modules and web\dist (typecheck/build keep working)
#   - everything tracked by git
#
# Every path this script deletes lives under a gitignored root (target/,
# test-results/, playwright-report/, blob-report/, node_modules/.cache), so a
# tracked file can never be in the delete set. The script also snapshots
# `git status --porcelain` and warns if the cleanup changed it.
#
# -KeepReleaseBin is part of the documented interface; the default mode always
# preserves the release executables/DLLs, and -Full is the explicit exception
# that removes the whole target tree (binaries included).
#
# Why a script and not a one-off: a warm target dir is worth keeping between
# sessions (incremental builds), but it grows without bound. This is the
# documented way to shed the weight while keeping the last verified binaries.

[CmdletBinding()]
param(
    [switch]$Apply,
    [switch]$Full,
    # Also clean the WSL2/Linux side (scripts/cleanup.sh in Ubuntu-24.04).
    [switch]$IncludeWsl,
    # Explicit dry run: the default when -Apply is absent. Kept as a named
    # switch so the documented interface reads the same either way.
    [switch]$DryRun,
    [bool]$KeepReleaseBin = $true
)

if ($DryRun) { $Apply = $false }

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

function Get-Gigabytes([string]$path) {
    if (-not (Test-Path $path)) { return 0.0 }
    $sum = (Get-ChildItem $path -Recurse -Force -ErrorAction SilentlyContinue |
        Measure-Object -Property Length -Sum).Sum
    if (-not $sum) { return 0.0 }
    return [math]::Round($sum / 1GB, 2)
}

function Invoke-Reclaim([string]$relative) {
    $path = Join-Path $root $relative
    $gb = Get-Gigabytes $path
    if ($gb -le 0) { return [pscustomobject]@{ Path = $relative; GB = 0.0 } }
    if ($Apply) {
        Remove-Item $path -Recurse -Force -ErrorAction SilentlyContinue
        Write-Host ("  removed  {0,-42} {1,8:N2} GB" -f $relative, $gb)
    } else {
        Write-Host ("  would    {0,-42} {1,8:N2} GB" -f $relative, $gb)
    }
    return [pscustomobject]@{ Path = $relative; GB = $gb }
}

# The git status snapshot: cleanup must not change it.
$statusBefore = (git -C $root status --porcelain) -join "`n"
$totalBefore = Get-Gigabytes $root
Write-Host ("cleanup: repo {0:N2} GB  ({1})" -f $totalBefore, $(if ($Apply) { "apply" } else { "dry run" }))

$rows = @()
if ($Full) {
    $rows += Invoke-Reclaim "target"
} else {
    $rows += Invoke-Reclaim "target\debug"
    foreach ($sub in @(
            "target\release\incremental",
            "target\release\deps",
            "target\release\build",
            "target\release\.fingerprint",
            "target\release\examples",
            "target\llvm-cov",
            "target\tmp",
            "target\doc",
            "target\package",
            "target\nextest")) {
        $rows += Invoke-Reclaim $sub
    }
    # Cross/target-specific trees (the MSVC one holds the runnable desktop exe):
    # drop every intermediate under each, keep the top-level exe/dll in release.
    Get-ChildItem (Join-Path $root "target") -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match 'windows|linux|apple|android' } |
        ForEach-Object {
            $triple = "target\$($_.Name)"
            $rows += Invoke-Reclaim "$triple\debug"
            foreach ($sub in @("release\incremental", "release\deps", "release\build", "release\.fingerprint", "release\examples")) {
                $rows += Invoke-Reclaim "$triple\$sub"
            }
        }
}
foreach ($sub in @(
        "test-results",
        "playwright-report",
        "blob-report",
        "web\test-results",
        "web\playwright-report",
        "web\blob-report",
        "web\node_modules\.cache")) {
    $rows += Invoke-Reclaim $sub
}

# Loose artefacts beside the kept binaries (never the exe/dll themselves),
# in the host release dir and in every triple's release dir.
foreach ($release in @(Join-Path $root "target\release") + @(
        Get-ChildItem (Join-Path $root "target") -Directory -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -match 'windows|linux|apple|android' } |
            ForEach-Object { Join-Path $_.FullName "release" })) {
    if (-not (Test-Path $release)) { continue }
    $loose = Get-ChildItem $release -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Extension -in @(".pdb", ".d", ".rlib", ".rmeta") }
    $looseGb = if ($loose) { [math]::Round((($loose | Measure-Object -Property Length -Sum).Sum / 1GB), 2) } else { 0.0 }
    if ($looseGb -gt 0) {
        # Windows PowerShell 5.1 has no Path.GetRelativePath; the root prefix
        # is known, so trim it.
        $relative = $release.Substring($root.Length).TrimStart('\', '/')
        $label = "$relative\*.pdb/.d/.rlib/.rmeta"
        if ($Apply) {
            $loose | Remove-Item -Force -ErrorAction SilentlyContinue
            Write-Host ("  removed  {0,-52} {1,8:N2} GB" -f $label, $looseGb)
        } else {
            Write-Host ("  would    {0,-52} {1,8:N2} GB" -f $label, $looseGb)
        }
        $rows += [pscustomobject]@{ Path = $label; GB = $looseGb }
    }
}

$reclaimed = ($rows | Measure-Object -Property GB -Sum).Sum
if (-not $reclaimed) { $reclaimed = 0.0 }
$totalAfter = Get-Gigabytes $root
Write-Host ("cleanup: {0:N2} GB -> {1:N2} GB (reclaimed {2:N2} GB)" -f $totalBefore, $totalAfter, $reclaimed)

if ($Apply) {
    $statusAfter = (git -C $root status --porcelain) -join "`n"
    if ($statusAfter -ne $statusBefore) {
        Write-Warning "cleanup changed git status - inspect before continuing"
    } else {
        Write-Host "cleanup: git status unchanged"
    }
}

# The Linux target lives inside WSL2 (~/openroom-target), so the Windows side
# alone reclaims only half the bloat. Note: freeing space in WSL2 does not
# shrink ext4.vhdx until WSL is shut down and the VHDX compacted - the script
# prints the exact command rather than doing it (it would kill a live session).
if ($IncludeWsl) {
    $wslArgs = @("-d", "Ubuntu-24.04", "--", "bash", "/mnt/c/OpenRoom/scripts/cleanup.sh")
    if ($Apply) { $wslArgs += "--apply" }
    if ($Full) { $wslArgs += "--full" }
    & wsl.exe @wslArgs
    if (-not $Apply) {
        Write-Host "cleanup: WSL2 dry run only; add -Apply to reclaim inside WSL2"
    }
    $vhdx = Get-ChildItem "$env:LOCALAPPDATA\wsl" -Recurse -Filter 'ext4.vhdx' -ErrorAction SilentlyContinue |
        Sort-Object Length -Descending | Select-Object -First 1
    if ($vhdx) {
        Write-Host ("cleanup: ext4.vhdx is {0:N2} GB on disk: {1}" -f ($vhdx.Length / 1GB), $vhdx.FullName)
        Write-Host "cleanup: to shrink it on the Windows drive, run these three lines in an elevated PowerShell AFTER closing WSL:"
        Write-Host "  wsl --shutdown"
        Write-Host ("  Optimize-VHD -Path `"{0}`" -Mode Full" -f $vhdx.FullName)
        Write-Host "  # or: diskpart -> select vdisk file=`"$($vhdx.FullName)`" -> compact vdisk"
    }
}
