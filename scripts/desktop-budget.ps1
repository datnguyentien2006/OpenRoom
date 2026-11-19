<#
.SYNOPSIS
    Measure the desktop client against its budgets and print a verdict table.

.DESCRIPTION
    Builds `crates/zoom-desktop` in release, runs it under WSLg with
    ZR_BUDGET_PROBE set, and evaluates the probe JSON against
    docs/perf/desktop-budgets.md. Exits non-zero if a budget is missed, so a
    report cannot cite this script and be wrong.

    The budgets are read from a table in this file (BUDGETS) and the numbers come
    from the app, not from here: this script only compares. A probe that never
    lands is a failure, not a pass.

.PARAMETER Distro
    WSL distribution. Default Ubuntu-24.04.

.PARAMETER Screen
    Which screen to measure: welcome (default), share, prejoin, grid.
    Passed to the app as ZR_BUDGET_SCREEN.

.PARAMETER TimeoutSec
    How long to wait for the probe JSON. Default 180.

.EXAMPLE
    .\scripts\desktop-budget.ps1 -Screen grid
#>
[CmdletBinding()]
param(
    [string]$Distro = "Ubuntu-24.04",
    [ValidateSet("welcome", "share", "prejoin", "grid")]
    [string]$Screen = "welcome",
    [int]$TimeoutSec = 180
)

$ErrorActionPreference = "Continue"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# metric, budget, hard limit (0 = none), direction ("<=" always), key path into the probe
$BUDGETS = @(
    @{ name = "startup total";        key = "startup_ms.total";          budget = 1000;  hard = 2000 },
    @{ name = "idle RSS";             key = "rss_kb.welcome_max";        budget = 122880; hard = 204800 },
    @{ name = "idle CPU %";           key = "cpu_pct.welcome_idle";      budget = 0.5;   hard = 0.5 },
    @{ name = "frame p95 ms";         key = "frames.p95_ms";             budget = 16.7;  hard = 16.7 },
    @{ name = "frames over budget %"; key = "frames.over_budget";        budget = 1.0;   hard = 1.0 }
)

function Get-Field($obj, [string]$path) {
    $cur = $obj
    foreach ($part in $path.Split(".")) {
        if ($null -eq $cur) { return $null }
        $cur = $cur.$part
    }
    return $cur
}

$wslRoot = "/mnt/" + $root.Substring(0, 1).ToLower() + ($root.Substring(2) -replace '\\', '/')
$probe = "/tmp/zr-desktop-probe-$([guid]::NewGuid().ToString('N').Substring(0,8)).json"
$envPrefix = 'export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"; export CARGO_TARGET_DIR="$HOME/zoomrs-target"; '

Write-Host "commit: $((& git rev-parse --short HEAD).Trim())"
Write-Host "screen: $Screen"

$build = & wsl -d $Distro -- bash -c "$envPrefix cd $wslRoot && cargo build --release -p zoom-desktop" 2>&1
if ($LASTEXITCODE -ne 0) {
    Write-Host ($build | Select-Object -Last 15 | Out-String)
    Write-Host "BUILD FAILED - no measurement, no verdict." -ForegroundColor Red
    exit 1
}

# The app runs under WSLg; the probe is written inside WSL and read back here.
# The binary path must match CARGO_TARGET_DIR above — a probe run against a
# stale `./target/release` copy would measure a different build than the one
# just made.
$run = & wsl -d $Distro -- bash -c "$envPrefix cd $wslRoot && ZR_BUDGET_PROBE=$probe ZR_BUDGET_SCREEN=$Screen timeout 60 `$CARGO_TARGET_DIR/release/zoom-desktop >/dev/null 2>&1; echo rc=`$?" 2>&1
$deadline = (Get-Date).AddSeconds($TimeoutSec)
while (-not (& wsl -d $Distro -- bash -c "test -s $probe; echo `$?").Trim().EndsWith("0")) {
    if ((Get-Date) -gt $deadline) {
        Write-Host "NO PROBE after $TimeoutSec s ($run) - no measurement, no verdict." -ForegroundColor Red
        exit 1
    }
    Start-Sleep -Seconds 2
}

$json = (& wsl -d $Distro -- bash -c "cat $probe") | Out-String
$data = $json | ConvertFrom-Json

$stamp = (Get-Date).ToString("yyyy-MM-ddTHH-mm-ss")
$rawDir = Join-Path $root "docs/perf/raw"
New-Item -ItemType Directory -Force -Path $rawDir | Out-Null
$rawPath = Join-Path $rawDir "desktop-budget-$stamp.json"
$json | Set-Content -Path $rawPath -Encoding utf8

Write-Host ""
Write-Host ("{0,-24} {1,12} {2,12} {3,8}" -f "metric", "budget", "measured", "verdict")
$verdicts = @()
foreach ($b in $BUDGETS) {
    $v = Get-Field $data $b.key
    if ($null -eq $v) {
        $verdicts += @{ name = $b.name; ok = $false; why = "missing from probe" }
        Write-Host ("{0,-24} {1,12} {2,12} {3,8}" -f $b.name, $b.budget, "-", "MISSING")
        continue
    }
    $ok = [double]$v -le [double]$b.budget
    $verdicts += @{ name = $b.name; ok = $ok; why = "$v vs $($b.budget)" }
    Write-Host ("{0,-24} {1,12} {2,12} {3,8}" -f $b.name, $b.budget, $v, $(if ($ok) { "ok" } else { "MISS" }))
}
Write-Host ""
Write-Host "raw: $($rawPath -replace '\\','/')"

$missed = @($verdicts | Where-Object { -not $_.ok })
if ($missed.Count -gt 0) {
    Write-Host ("MISSED: " + (($missed | ForEach-Object { "$($_.name) ($($_.why))" }) -join "; ")) -ForegroundColor Red
    exit 1
}
Write-Host "all budgets within limits for screen '$Screen'." -ForegroundColor Green