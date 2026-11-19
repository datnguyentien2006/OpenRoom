<#
.SYNOPSIS
    Unit tests for scripts/soak-analyze.ps1, run without WSL or a real soak.

.DESCRIPTION
    Builds synthetic sample series in memory and asserts the classifications the
    analyser is trusted to make. The cases are the ones a real run can produce
    and the ones a wrong answer would be expensive on:

      1. a clean hour with no leak            -> VALID, "no leak suspected"
      2. an hour with a suspension in it      -> INVALID, the jump is listed,
                                                 and no leak verdict is given
      3. a session dropped mid-run            -> INVALID, sessions lost counted
      4. a genuine ramp above the rule        -> VALID, "LEAK SUSPECT"
      5. a two-minute smoke run               -> VALID, "not judged" (too short)
      6. a clock that goes backwards          -> INVALID
      7. a stalled SFU loop                   -> INVALID
      8. a run that ended early               -> INVALID
      9. a short table against a fitted line -> slope and R2 correct

    Usage:  pwsh -File scripts/soak-analyze.tests.ps1
    Exit code is the number of failed assertions.
#>
[CmdletBinding()]
param()

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "soak-analyze.ps1")

$script:failures = 0
function Assert-That {
    param([bool]$Condition, [string]$Message)
    if ($Condition) {
        Write-Host "ok   $Message" -ForegroundColor DarkGreen
    }
    else {
        Write-Host "FAIL $Message" -ForegroundColor Red
        $script:failures++
    }
}

$T0 = 1795000000.0
$PEERS = 20
$CLIENTS = 2 * $PEERS

function New-Sample {
    param(
        [double]$T,
        [double]$RssKb,
        [double]$Cores = 0.25,
        [double]$LoopIters = 1000,
        [double]$BytesOut = 1e9,
        [int]$Clients = $CLIENTS
    )
    [pscustomobject]@{
        t_s               = $T
        rss_kb            = $RssKb
        cpu_s             = 1000.0
        media_cpu_s       = $Cores * ($T - $T0)
        sfu_datagrams_out = 1e8 + ($T - $T0) * 30000.0
        sfu_frames_in     = 1e7
        sfu_bytes_out     = $BytesOut
        sfu_loop_iters    = $LoopIters
        sfu_clients       = $Clients
    }
}

function New-Series {
    param(
        [int]$Count,
        [double]$StepSec = 60.0,
        [double]$StartT = $T0,
        [double]$StartRss = 300000.0,
        [double]$RssPerSample = 10.0,
        [scriptblock]$Mutate = $null
    )
    $rows = @()
    for ($i = 0; $i -lt $Count; $i++) {
        $t = $StartT + $i * $StepSec
        $row = New-Sample -T $t -RssKb ($StartRss + $i * $RssPerSample) -LoopIters (1000 + $i * 500) `
            -BytesOut (1e9 + $i * 1.1e9)
        if ($Mutate) { $row = & $Mutate $row $i }
        $rows += $row
    }
    $rows
}

$meta = [pscustomobject]@{ peers = $PEERS; sample_secs = 60; seconds = 3600 }

# -- 1. clean hour -----------------------------------------------------------
$m = Measure-Soak -Series (New-Series -Count 61) -Meta $meta
Assert-That ($m.Valid) "clean hour is VALID"
Assert-That (@($m.TimeJumps).Count -eq 0) "clean hour has no time jumps"
Assert-That ($m.SessionsLost -eq 0) "clean hour loses no sessions"
Assert-That ($m.LeakVerdict -like 'no leak suspected*') "clean hour is not a leak suspect ($($m.LeakVerdict))"
Assert-That ($m.SlopePostMbH -gt 0.5 -and $m.SlopePostMbH -lt 0.7) "0.6 MB/h ramp is measured as such ($([math]::Round($m.SlopePostMbH,2)))"

# -- 2. a suspension ---------------------------------------------------------
# A 10-minute hole after sample 30: exactly what closing the lid produces.
$m = Measure-Soak -Series (New-Series -Count 61 -Mutate {
        param($row, $i)
        if ($i -ge 31) { $row.t_s = $row.t_s + 600 }
        $row
    }) -Meta $meta
Assert-That (-not $m.Valid) "a time jump makes the run INVALID"
Assert-That (@($m.TimeJumps).Count -eq 1) "the jump is recorded once"
Assert-That ($m.TimeJumps[0].gap_s -eq 660) "the jump gap is 660 s (60 + 600)"
Assert-That ($m.LeakVerdict -like 'not judged*') "no leak verdict is given across a hole"
Assert-That (($m.InvalidReasons -join ' ') -like '*time jump*') "the reason names the time jump"

# -- 3. a session dropped ----------------------------------------------------
$m = Measure-Soak -Series (New-Series -Count 61 -Mutate {
        param($row, $i)
        if ($i -ge 20 -and $i -lt 30) { $row.sfu_clients = $CLIENTS - 2 }
        $row
    }) -Meta $meta
Assert-That (-not $m.Valid) "a dropped session makes the run INVALID"
Assert-That ($m.SessionsLost -eq 10) "ten samples are below the expected client count"
Assert-That ($m.SessionLossMax -eq 2) "the worst sample is two clients short"

# -- 4. a real ramp ----------------------------------------------------------
$m = Measure-Soak -Series (New-Series -Count 61 -RssPerSample 1000) -Meta $meta
Assert-That ($m.Valid) "a one-hour ramp is still a VALID run"
Assert-That ($m.LeakVerdict -like 'LEAK SUSPECT*') "1000 kB/min is a leak suspect ($($m.LeakVerdict))"
Assert-That ($m.R2Post -gt 0.99) "a perfect line fits with R2 ~ 1"

# -- 5. a two-minute smoke run ----------------------------------------------
$m = Measure-Soak -Series (New-Series -Count 20 -StepSec 6) -Meta ([pscustomobject]@{ peers = $PEERS; sample_secs = 6; seconds = 120 })
Assert-That ($m.Valid) "a two-minute run can be VALID"
Assert-That ($m.LeakVerdict -like 'not judged*') "a two-minute run gets no leak verdict"

# -- 6. a backwards clock ----------------------------------------------------
$m = Measure-Soak -Series (New-Series -Count 61 -Mutate {
        param($row, $i)
        if ($i -eq 40) { $row.t_s = $row.t_s - 300 }
        $row
    }) -Meta $meta
Assert-That (-not $m.Valid) "a clock that went backwards makes the run INVALID"
Assert-That ($m.ClockBackwards -ge 1) "the backwards step is counted"

# -- 7. a stalled loop -------------------------------------------------------
$m = Measure-Soak -Series (New-Series -Count 61 -Mutate {
        param($row, $i)
        if ($i -ge 25 -and $i -le 27) { $row.sfu_loop_iters = 1000 + 25 * 500 }
        $row
    }) -Meta $meta
Assert-That (-not $m.Valid) "a stalled SFU loop makes the run INVALID"
Assert-That (@($m.Stalls).Count -ge 1) "the stall window is recorded"

# -- 8. ended early ----------------------------------------------------------
$m = Measure-Soak -Series (New-Series -Count 20) -Meta ([pscustomobject]@{ peers = $PEERS; sample_secs = 60; seconds = 3600 })
Assert-That (-not $m.Valid) "twenty minutes of a requested hour is INVALID"
Assert-That (($m.InvalidReasons -join ' ') -like '*ended early*') "the reason says it ended early"

# -- 9. the fit itself -------------------------------------------------------
$fit = Get-Linreg -Xs @(0.0, 1.0, 2.0) -Ys @(1.0, 3.0, 5.0)
Assert-That ([math]::Abs($fit.slope - 2.0) -lt 1e-9) "fitted slope is 2"
Assert-That ([math]::Abs($fit.r2 - 1.0) -lt 1e-9) "a perfect line has R2 1"
$fit = Get-Linreg -Xs @(0.0, 1.0) -Ys @(1.0, 1.0)
Assert-That ($fit.slope -eq 0.0) "a flat line has slope 0"

Write-Host ""
if ($script:failures -eq 0) {
    Write-Host "soak-analyze: all assertions passed" -ForegroundColor Green
    exit 0
}
Write-Host "soak-analyze: $($script:failures) assertion(s) failed" -ForegroundColor Red
exit $script:failures