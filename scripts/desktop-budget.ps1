<#
.SYNOPSIS
    Measure the desktop client against its budgets and print a verdict table.

.DESCRIPTION
    Builds `crates/openroom-desktop` in release, runs it under WSLg with
    OPENROOM_BUDGET_PROBE set, and evaluates the probe JSON against
    docs/perf/desktop-budgets.md. Exits non-zero if a budget is missed, so a
    report cannot cite this script and be wrong.

    The budgets are read from a table in this file (BUDGETS) and the numbers come
    from the app, not from here: this script only compares. A probe that never
    lands is a failure, not a pass.

.PARAMETER Distro
    WSL distribution. Default Ubuntu-24.04.

.PARAMETER Screen
    Which screen to measure: welcome (default), share, prejoin, grid, meeting.
    Passed to the app as OPENROOM_BUDGET_SCREEN. `meeting` is the live run: it starts
    openroomd and N publishers on loopback, then joins the client to the room (see
    scripts/desktop-meeting-run.sh). It needs the room stack, so it is slower.

.PARAMETER Renderer
    Which renderer to measure: auto (default, the runner's own choice = software),
    sw (Vulkan -> lavapipe) or hw (GL over Mesa's D3D12 gallium driver, which
    draws on the host GPU through /dev/dxg). The renderer is named in the probe's
    `machine` field (`wsl2-lavapipe` or `wsl2-d3d12`), and the run itself
    corroborates it, so a hardware number cannot wear a software label.

.PARAMETER TimeoutSec
    How long to wait for the probe JSON. Default 180 (meeting runs add the
    client's own window to this internally).

.PARAMETER Peers
    Meeting runs only: how many publishers to stream into the room. The client
    is one more receiver; the room's host is the harness's own, seated by
    creation.

.PARAMETER Seconds
    Meeting runs only: the client's measurement window. Default 0 = the app's
    own default (120 s).

.EXAMPLE
    .\scripts\desktop-budget.ps1 -Screen grid

.EXAMPLE
    .\scripts\desktop-budget.ps1 -Screen meeting -Peers 19

.EXAMPLE
    .\scripts\desktop-budget.ps1 -Screen meeting -Peers 19 -Renderer hw
#>
[CmdletBinding()]
param(
    [string]$Distro = "Ubuntu-24.04",
    [ValidateSet("welcome", "share", "prejoin", "grid", "meeting")]
    [string]$Screen = "welcome",
    [ValidateSet("auto", "sw", "hw")]
    [string]$Renderer = "auto",
    [int]$TimeoutSec = 180,
    [int]$Peers = 19,
    [int]$Seconds = 0
)

$ErrorActionPreference = "Continue"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# Metric, budget, hard limit (0 = none), key path into the probe. Only the
# metrics the budgets document sets a number for are judged here; anything else
# the probe reports (grid RSS, for one) still lands in the raw JSON, unjudged.
$BUDGETS = @(
    @{ name = "startup total"; key = "startup_ms.total"; budget = 1000; hard = 2000 }
)
switch ($Screen) {
    "welcome" {
        $BUDGETS += @{ name = "idle RSS";   key = "rss_kb.welcome_max";    budget = 122880; hard = 204800 }
        $BUDGETS += @{ name = "idle CPU %"; key = "cpu_pct.welcome_idle";  budget = 0.5;    hard = 0.5 }
    }
    "grid" {
        $BUDGETS += @{ name = "frame p95 ms";         key = "frames.p95_ms";      budget = 16.7; hard = 16.7 }
        $BUDGETS += @{ name = "frames over budget %"; key = "frames.over_budget"; budget = 1.0;  hard = 1.0 }
    }
    "meeting" {
        # The bar is perf/client-load.md's 0.82 cores for a 20-participant
        # meeting - a share of one core, so 82 % on the probe's own scale. RSS is
        # reported in the raw JSON but not judged: the budgets document sets no
        # target for a live meeting's memory, and inventing one here would be a
        # number without a reason.
        $BUDGETS += @{ name = "meeting CPU %"; key = "cpu_pct.meeting"; budget = 82; hard = 82 }
    }
}

function Get-Field($obj, [string]$path) {
    $cur = $obj
    foreach ($part in $path.Split(".")) {
        if ($null -eq $cur) { return $null }
        $cur = $cur.$part
    }
    return $cur
}

$wslRoot = "/mnt/" + $root.Substring(0, 1).ToLower() + ($root.Substring(2) -replace '\\', '/')
# A meeting run is a different machine: it brings up openroomd and N publishers
# itself, so it has its own runner and its own argument shape. The plain
# screens keep the runner that only knows how to launch the app.
$isMeeting = $Screen -eq "meeting"
$runner = if ($isMeeting) {
    "$wslRoot/scripts/desktop-meeting-run.sh"
} else {
    "$wslRoot/scripts/desktop-budget-run.sh"
}
$probe = "/tmp/openroom-desktop-probe-$([guid]::NewGuid().ToString('N').Substring(0,8)).json"

# The renderer is pinned the way the runners document. `sw` is software
# (Vulkan -> lavapipe, this host's default); `hw` adds Mesa's D3D12 gallium
# driver, the only hardware path WSL has here. The variables travel through
# `env` inside WSL because WSL does not hand arbitrary Windows environment
# variables to the Linux process (see the note on the commit label below).
$rendererEnv = switch ($Renderer) {
    "hw" { @("WGPU_BACKEND=gl", "GALLIUM_DRIVER=d3d12", "OPENROOM_BUDGET_MACHINE=wsl2-d3d12") }
    "sw" { @("WGPU_BACKEND=vulkan", "OPENROOM_BUDGET_MACHINE=wsl2-lavapipe") }
    default { @() }
}

# Provenance goes into the JSON, not just onto the console: the file that lands
# in docs/perf/raw is what a report cites later, and a number whose commit is
# "unknown" cannot be traced back. A dirty tree is marked, because the binary
# then contains code that is not in that commit.
$commit = (& git rev-parse --short HEAD).Trim()
# Dirty means "the binary contains code that is not in the commit", so only the
# paths that can change the binary count. `git status` on the whole tree made
# every run after the first one report +dirty, because the first run's own raw
# JSON lands in docs/perf/raw — the same trap the gate receipt documents.
$treeDirty = @(& git status --porcelain -- crates Cargo.toml Cargo.lock).Count -gt 0
$commitLabel = if ($treeDirty) { "$commit+dirty" } else { $commit }
# The label is passed to the runner as an argument, not through the
# environment: WSL only crosses the variables listed in WSLENV, so an exported
# OPENROOM_BUDGET_COMMIT never reached the probe and every raw file said "unknown".

Write-Host "commit: $commitLabel"
Write-Host "screen: $Screen"
if ($isMeeting) {
    Write-Host "publishers: $Peers   window: $(if ($Seconds -gt 0) { $Seconds } else { 120 }) s"
}

$build = & wsl -d $Distro -- bash $runner build 2>&1
if ($LASTEXITCODE -ne 0) {
    Write-Host ($build | Select-Object -Last 15 | Out-String)
    Write-Host "BUILD FAILED - no measurement, no verdict." -ForegroundColor Red
    exit 1
}

# The app runs under WSLg; the probe is written inside WSL and read back here.
# The run blocks until the app writes the probe and exits (or the timeout
# fires), so a landed probe file is the only success signal worth trusting.
# A meeting run's arguments differ: it names the probe, then the client's own
# deadline, the commit, the publisher count and the client's window.
if ($isMeeting) {
    $window = if ($Seconds -gt 0) { $Seconds } else { 120 }
    $limit = [Math]::Max($TimeoutSec, $window + 60)
    $run = & wsl -d $Distro -- env @rendererEnv bash $runner run $probe $limit $commitLabel $Peers $window 2>&1
} else {
    $run = & wsl -d $Distro -- env @rendererEnv bash $runner run $Screen $probe $TimeoutSec $commitLabel 2>&1
}
if ($LASTEXITCODE -ne 0) {
    Write-Host ($run | Out-String)
    Write-Host "NO PROBE - no measurement, no verdict." -ForegroundColor Red
    exit 1
}

$json = (& wsl -d $Distro -- bash -c "cat $probe" 2>$null) | Out-String
if (-not $json.TrimStart().StartsWith("{")) {
    Write-Host "PROBE UNREADABLE - no measurement, no verdict." -ForegroundColor Red
    exit 1
}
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