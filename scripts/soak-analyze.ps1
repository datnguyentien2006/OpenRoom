<#
.SYNOPSIS
    Analyse an s6-load soak run directory and write docs/perf/soak-<date>.md.

.DESCRIPTION
    Reads `<run dir>/soak.jsonl` (and `meta.json` when present) and reports, from
    the series itself:

      - **validity first.** A gap between consecutive samples longer than twice
        the sample interval means the machine slept or was suspended. The run is
        then marked **INVALID**, every jump is listed, and no leak verdict is
        given: a fit across a hole is a fit of a different experiment.
      - **RSS** first/last/min/max, a least-squares fit over the whole run, a
        second fit after the warm-up, and a third over the last half. The warm-up
        is `clamp(10% of the run, 10 min, 30 min)`, and for runs of 20 minutes or
        less it is the first quarter of the run. It is stated in the output, never
        assumed silently. The last-half fit is the warm-up-independent cross-check:
        it cannot contain the fill phase, so a post-warm-up slope that the last
        half does not share means the warm-up ended before steady state.
      - **CPU stability**: the media thread's cores per window (mean, p95, peak),
        the first five minutes against the last five, and any window where the
        SFU loop did not advance at all (a stall, as opposed to a slow window).
      - **sessions lost**: samples where the SFU reports fewer clients than
        `2 x peers` after the participant set has ramp-up reached its size.
      - **throughput**: egress Mbps and pps over the post-warm-up windows, from
        the byte and datagram counters.

    **Leak-suspect rule:** post-warm-up RSS slope **above +3 MB/h with R2 above
    0.5**. It is applied only to a VALID run whose post-warm-up window is at
    least 20 minutes; anything shorter says "not judged", because a two-minute
    smoke run cannot speak to a leak and must not be allowed to sound like it.

    Nothing here is an estimate: every number is computed from the rows in the
    run directory, and the run directory is the evidence.

.PARAMETER RunDir
    The run directory as WSL sees it (`~/s6-runs/20261119-104500`) or a Windows
    path to a copy of the series. A Windows path is translated with `wslpath`.

.PARAMETER Out
    Markdown path, relative to the repository root. Default
    `docs/perf/soak-<yyyy-MM-dd>.md`, from the run's start date.

.PARAMETER Distro
    WSL distribution to read the series from.

.EXAMPLE
    .\scripts\soak-analyze.ps1 '~/s6-runs/20261119-104500'

.EXAMPLE
    .\scripts\soak-analyze.ps1 '~/s6-runs/20261119-104500' -Out docs/perf/soak-2026-11-19.md

.NOTES
    Dot-source this file in a test to get the functions without running the main
    path: `. .\scripts\soak-analyze.ps1` then call `Measure-Soak`.
#>
[CmdletBinding()]
param(
    [string]$RunDir = "",
    [string]$Out = "",
    [string]$Distro = "Ubuntu-24.04"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

# -- stats -------------------------------------------------------------------

function Get-Linreg {
    param([double[]]$Xs, [double[]]$Ys)
    $n = $Xs.Count
    if ($n -lt 2) { return [pscustomobject]@{ slope = 0.0; intercept = 0.0; r2 = 0.0 } }
    $mx = ($Xs | Measure-Object -Average).Average
    $my = ($Ys | Measure-Object -Average).Average
    $sxx = 0.0; $sxy = 0.0
    for ($i = 0; $i -lt $n; $i++) {
        $dx = $Xs[$i] - $mx
        $sxx += $dx * $dx
        $sxy += $dx * ($Ys[$i] - $my)
    }
    if ($sxx -eq 0) { return [pscustomobject]@{ slope = 0.0; intercept = $my; r2 = 1.0 } }
    $slope = $sxy / $sxx
    $intercept = $my - $slope * $mx
    $ssTot = 0.0; $ssRes = 0.0
    for ($i = 0; $i -lt $n; $i++) {
        $d = $Ys[$i] - $my; $ssTot += $d * $d
        $e = $Ys[$i] - ($slope * $Xs[$i] + $intercept); $ssRes += $e * $e
    }
    $r2 = if ($ssTot -gt 0) { 1.0 - ($ssRes / $ssTot) } else { 1.0 }
    [pscustomobject]@{ slope = $slope; intercept = $intercept; r2 = $r2 }
}

function Get-Percentile {
    param([double[]]$Values, [double]$P)
    if ($null -eq $Values -or $Values.Count -eq 0) { return 0.0 }
    $s = @($Values | Sort-Object)
    $k = [int][math]::Round(($P / 100.0) * ($s.Count - 1))
    if ($k -lt 0) { $k = 0 }
    if ($k -ge $s.Count) { $k = $s.Count - 1 }
    return [double]$s[$k]
}

function Get-WarmupSec {
    param([double]$DurationSec)
    # Stated in the output, chosen once: ten minutes, but never more than a
    # quarter of a short run and never more than half an hour of a long one.
    if ($DurationSec -le 1200) { return $DurationSec * 0.25 }
    return [math]::Min(1800.0, [math]::Max(600.0, 0.10 * $DurationSec))
}

# -- the analysis ------------------------------------------------------------

function Measure-Soak {
    param(
        [Parameter(Mandatory = $true)] $Series,
        $Meta = $null
    )

    $rows = @($Series)
    $result = [ordered]@{
        Samples          = $rows.Count
        DurationSec      = 0.0
        IntervalSec      = 0.0
        FirstRssMb       = 0.0
        LastRssMb        = 0.0
        MinRssMb         = 0.0
        MaxRssMb         = 0.0
        SlopeAllMbH      = 0.0
        R2All            = 0.0
        WarmupSec        = 0.0
        PostPoints       = 0
        SlopePostMbH     = 0.0
        R2Post           = 0.0
        LateFromSec      = 0.0
        LatePoints       = 0
        SlopeLateMbH     = 0.0
        R2Late           = 0.0
        CpuMean          = 0.0
        CpuP95           = 0.0
        CpuPeak          = 0.0
        CpuFirst5        = 0.0
        CpuLast5         = 0.0
        EgressMbps       = 0.0
        Pps              = 0.0
        TimeJumps        = @()
        ClockBackwards   = 0
        Stalls           = @()
        SessionsLost     = 0
        SessionLossMax   = 0
        ExpectedClients  = 0
        ExpectedSamples  = 0
        Valid            = $false
        InvalidReasons   = @()
        LeakVerdict      = "not judged"
        RequestedSec     = 0.0
    }

    $reasons = New-Object System.Collections.Generic.List[string]

    if ($rows.Count -lt 3) {
        $reasons.Add("fewer than three samples - nothing can be fitted")
        $result.Valid = $false
        $result.InvalidReasons = $reasons.ToArray()
        return [pscustomobject]$result
    }

    $times = @($rows | ForEach-Object { [double]$_.t_s })
    $rss = @($rows | ForEach-Object { [double]$_.rss_kb })
    $cpu = @($rows | ForEach-Object { [double]$_.media_cpu_s })
    $bytes = @($rows | ForEach-Object { [double]$_.sfu_bytes_out })
    $dgrams = @($rows | ForEach-Object { [double]$_.sfu_datagrams_out })
    $iters = @($rows | ForEach-Object { [double]$_.sfu_loop_iters })
    $clients = @($rows | ForEach-Object { [double]$_.sfu_clients })

    $t0 = $times[0]
    $rel = @($times | ForEach-Object { $_ - $t0 })
    $duration = $rel[$rel.Count - 1]

    if ($Meta) { $requested = [double]$Meta.seconds; $result.RequestedSec = $requested }

    $interval = if ($Meta -and $Meta.sample_secs) { [double]$Meta.sample_secs } else { 0.0 }
    if ($interval -le 0) {
        $dts = @()
        for ($i = 1; $i -lt $times.Count; $i++) { $dts += ($times[$i] - $times[$i - 1]) }
        $interval = Get-Percentile -Values $dts -P 50
    }

    # -- discontinuities -----------------------------------------------------
    $jumps = @()
    for ($i = 1; $i -lt $times.Count; $i++) {
        $dt = $times[$i] - $times[$i - 1]
        if ($dt -le 0) {
            $result.ClockBackwards++
        }
        elseif ($dt -gt 2.0 * $interval) {
            $jumps += [pscustomobject]@{ index = $i; at_s = $rel[$i]; gap_s = $dt; expected_s = $interval }
        }
    }
    $result.TimeJumps = $jumps
    if ($jumps.Count -gt 0) {
        $reasons.Add("$($jumps.Count) time jump(s) over 2x the ${interval}s interval - the machine slept or was suspended")
    }
    if ($result.ClockBackwards -gt 0) {
        $reasons.Add("$($result.ClockBackwards) sample(s) with a clock that went backwards")
    }

    # -- RSS ----------------------------------------------------------------
    $result.DurationSec = $duration
    $result.IntervalSec = $interval
    $result.FirstRssMb = $rss[0] / 1024.0
    $result.LastRssMb = $rss[$rss.Count - 1] / 1024.0
    $result.MinRssMb = ($rss | Measure-Object -Minimum).Minimum / 1024.0
    $result.MaxRssMb = ($rss | Measure-Object -Maximum).Maximum / 1024.0

    $fitAll = Get-Linreg -Xs $rel -Ys $rss
    $result.SlopeAllMbH = $fitAll.slope * 3600.0 / 1024.0
    $result.R2All = $fitAll.r2

    $warm = Get-WarmupSec -DurationSec $duration
    $result.WarmupSec = $warm
    $px = @(); $py = @()
    for ($i = 0; $i -lt $rel.Count; $i++) {
        if ($rel[$i] -ge $warm) { $px += $rel[$i]; $py += $rss[$i] }
    }
    $result.PostPoints = $px.Count
    if ($px.Count -ge 3) {
        $fitPost = Get-Linreg -Xs $px -Ys $py
        $result.SlopePostMbH = $fitPost.slope * 3600.0 / 1024.0
        $result.R2Post = $fitPost.r2
    }

    # The last half, independent of the warm-up rule. A workload whose pools take
    # longer to fill than the rule's clamp (a 4 h run gets a 24 min warm-up) puts
    # its fill phase inside the post-warm-up window and inflates that slope; the
    # last half cannot contain it. Both are reported, because neither alone is the
    # truth: the rule is what the verdict uses, this is what it should not hide.
    $lateFrom = $duration / 2.0
    $result.LateFromSec = $lateFrom
    $lx = @(); $ly = @()
    for ($i = 0; $i -lt $rel.Count; $i++) {
        if ($rel[$i] -ge $lateFrom) { $lx += $rel[$i]; $ly += $rss[$i] }
    }
    $result.LatePoints = $lx.Count
    if ($lx.Count -ge 3) {
        $fitLate = Get-Linreg -Xs $lx -Ys $ly
        $result.SlopeLateMbH = $fitLate.slope * 3600.0 / 1024.0
        $result.R2Late = $fitLate.r2
    }

    # -- CPU, throughput, stalls --------------------------------------------
    $cores = @(); $coreTimes = @()
    $mbps = @(); $pps = @()
    $stallList = @()
    for ($i = 1; $i -lt $rows.Count; $i++) {
        $dt = $times[$i] - $times[$i - 1]
        if ($dt -le 0) { continue }
        $cores += (($cpu[$i] - $cpu[$i - 1]) / $dt); $coreTimes += $rel[$i]
        $mbps += ((($bytes[$i] - $bytes[$i - 1]) * 8.0) / $dt / 1e6)
        $pps += (($dgrams[$i] - $dgrams[$i - 1]) / $dt)
        $dIters = $iters[$i] - $iters[$i - 1]
        if ($dIters -le 0 -and $dt -le 2.0 * $interval) {
            $stallList += [pscustomobject]@{ index = $i; at_s = $rel[$i] }
        }
    }
    $result.Stalls = $stallList
    if ($stallList.Count -gt 0) {
        $reasons.Add("$($stallList.Count) window(s) where the SFU loop did not advance (a stall, not a slow window)")
    }

    $postCores = @(); $postMbps = @(); $postPps = @()
    for ($i = 0; $i -lt $coreTimes.Count; $i++) {
        if ($coreTimes[$i] -ge $warm) {
            $postCores += $cores[$i]; $postMbps += $mbps[$i]; $postPps += $pps[$i]
        }
    }
    if ($postCores.Count -eq 0) { $postCores = $cores; $postMbps = $mbps; $postPps = $pps }

    if ($postCores.Count -gt 0) {
        $result.CpuMean = ($postCores | Measure-Object -Average).Average
        $result.CpuP95 = Get-Percentile -Values $postCores -P 95
        $result.CpuPeak = ($postCores | Measure-Object -Maximum).Maximum
    }
    $first5 = @(); $last5 = @()
    for ($i = 0; $i -lt $coreTimes.Count; $i++) {
        if ($coreTimes[$i] -le 300) { $first5 += $cores[$i] }
        if ($coreTimes[$i] -ge ($duration - 300)) { $last5 += $cores[$i] }
    }
    if ($first5.Count -gt 0) { $result.CpuFirst5 = ($first5 | Measure-Object -Average).Average }
    if ($last5.Count -gt 0) { $result.CpuLast5 = ($last5 | Measure-Object -Average).Average }
    if ($postMbps.Count -gt 0) { $result.EgressMbps = ($postMbps | Measure-Object -Average).Average }
    if ($postPps.Count -gt 0) { $result.Pps = ($postPps | Measure-Object -Average).Average }

    # -- sessions ------------------------------------------------------------
    $expected = 0
    if ($Meta -and $Meta.peers) { $expected = [int]$Meta.peers * 2 }
    else { $expected = [int](($clients | Measure-Object -Maximum).Maximum) }
    $result.ExpectedClients = $expected
    if ($expected -gt 0) {
        # Ignore the ramp: only count from the first sample that reached full size.
        $firstFull = -1
        for ($i = 0; $i -lt $clients.Count; $i++) {
            if ($clients[$i] -ge $expected) { $firstFull = $i; break }
        }
        if ($firstFull -lt 0) {
            $reasons.Add("the participant set never reached the expected $expected clients")
        }
        else {
            $lostSamples = 0; $lossMax = 0
            for ($i = $firstFull; $i -lt $clients.Count; $i++) {
                $missing = $expected - [int]$clients[$i]
                if ($missing -gt 0) { $lostSamples++; if ($missing -gt $lossMax) { $lossMax = $missing } }
            }
            $result.SessionsLost = $lostSamples
            $result.SessionLossMax = $lossMax
            if ($lostSamples -gt 0) {
                $reasons.Add("$lostSamples sample(s) below the expected $expected clients (worst: $lossMax missing)")
            }
        }
    }

    # -- truncated -----------------------------------------------------------
    # Counted in samples, not in wall-clock span: the first sample lands after
    # peer setup, so a two-minute run can never span two minutes. The requested
    # duration implies a sample count, and a run that stopped early has fewer.
    if ($result.RequestedSec -gt 0 -and $interval -gt 0) {
        $expectedSamples = [math]::Floor($result.RequestedSec / $interval)
        $result.ExpectedSamples = [int]$expectedSamples
        if ($expectedSamples -gt 0 -and $rows.Count -lt ($expectedSamples * 0.95 - 1)) {
            $reasons.Add(("ended early: {0} samples of the ~{1} the requested {2:N0} s implies" -f $rows.Count, $expectedSamples, $result.RequestedSec))
        }
    }

    # -- verdict -------------------------------------------------------------
    $result.Valid = ($reasons.Count -eq 0)
    $result.InvalidReasons = $reasons.ToArray()

    if (-not $result.Valid) {
        $result.LeakVerdict = "not judged - the run is INVALID (see the flags above)"
    }
    elseif (($duration - $warm) -lt 1200) {
        $result.LeakVerdict = ("not judged - the post-warm-up window is {0:N0} min, under the 20 min a slope verdict needs" -f (($duration - $warm) / 60.0))
    }
    elseif ($result.SlopePostMbH -gt 3.0 -and $result.R2Post -gt 0.5) {
        $result.LeakVerdict = ("LEAK SUSPECT - post-warm-up slope {0:+0.0;-0.0} MB/h with R2 {1:N2} is above the +3 MB/h / 0.5 rule" -f $result.SlopePostMbH, $result.R2Post)
    }
    else {
        $result.LeakVerdict = ("no leak suspected - post-warm-up slope {0:+0.0;-0.0} MB/h with R2 {1:N2} is inside the +3 MB/h / 0.5 rule" -f $result.SlopePostMbH, $result.R2Post)
    }

    [pscustomobject]$result
}

# -- reading a run -----------------------------------------------------------

function Get-SoakRun {
    param([string]$Dir, [string]$Distro)

    if ($Dir -match '^[A-Za-z]:') {
        $win = $Dir -replace '\\', '/'
        $Dir = (& wsl -d $Distro -- wslpath -a $win 2>$null).Trim()
    }

    $jsonLines = @(& wsl -d $Distro -- bash -lc "cd $Dir && cat soak.jsonl" 2>&1)
    $jsonLines = @($jsonLines | Where-Object { $_ -match '\S' })
    if ($jsonLines.Count -eq 0) { throw "no soak.jsonl rows in $Dir" }

    $series = @()
    foreach ($line in $jsonLines) {
        try { $series += ($line | ConvertFrom-Json) }
        catch { throw "unparsable row in $Dir/soak.jsonl: $line" }
    }

    $meta = $null
    $metaText = @(& wsl -d $Distro -- bash -lc "cd $Dir && cat meta.json 2>/dev/null" 2>&1)
    if ($metaText -and ($metaText -join '').Trim().StartsWith('{')) {
        try { $meta = ($metaText -join "`n") | ConvertFrom-Json } catch { $meta = $null }
    }

    [pscustomobject]@{ Series = $series; Meta = $meta; Dir = $Dir }
}

# -- main --------------------------------------------------------------------

function Invoke-SoakAnalyze {
    param([string]$Dir, [string]$OutPath, [string]$Distro)

    $run = Get-SoakRun -Dir $Dir -Distro $Distro
    $m = Measure-Soak -Series $run.Series -Meta $run.Meta

    $started = if ($run.Meta -and $run.Meta.started_utc) { [datetime]::Parse($run.Meta.started_utc).ToUniversalTime() } else { $null }
    $dateTag = if ($started) { $started.ToString("yyyy-MM-dd") } else { (Get-Date).ToString("yyyy-MM-dd") }
    if (-not $OutPath) { $OutPath = "docs/perf/soak-$dateTag.md" }
    if (-not [System.IO.Path]::IsPathRooted($OutPath)) { $OutPath = Join-Path $root $OutPath }

    $L = New-Object System.Collections.Generic.List[string]
    function Add([string]$s = "") { $L.Add($s) }

    Add "# Soak - $dateTag"
    Add ""
    Add "Generated by ``scripts/soak-analyze.ps1`` from ``$($run.Dir)``."
    Add "Every number below is computed from that run's own ``soak.jsonl``."
    Add ""
    if ($m.Valid) {
        Add "**Verdict: VALID.**"
    }
    else {
        Add "**Verdict: INVALID - not a result.** " + ($m.InvalidReasons -join "; ") + "."
    }
    Add ""

    Add "| Metric | Value |"
    Add "|---|---|"
    Add ("| Samples | {0} over {1:N0} s ({2:N2} h), interval {3:N0} s |" -f $m.Samples, $m.DurationSec, ($m.DurationSec / 3600.0), $m.IntervalSec)
    Add ("| RSS | first {0:N0} MB, last {1:N0} MB, min {2:N0}, max {3:N0} MB |" -f $m.FirstRssMb, $m.LastRssMb, $m.MinRssMb, $m.MaxRssMb)
    Add ("| RSS fit, whole run | {0:+0.0;-0.0} MB/h (R2 {1:N2}) |" -f $m.SlopeAllMbH, $m.R2All)
    Add ("| RSS fit, post-warm-up (t > {0:N0} s, {1} pts) | {2:+0.0;-0.0} MB/h (R2 {3:N2}) |" -f $m.WarmupSec, $m.PostPoints, $m.SlopePostMbH, $m.R2Post)
    if ($m.LatePoints -ge 3) {
        Add ("| RSS fit, last half (t > {0:N0} s, {1} pts) | {2:+0.0;-0.0} MB/h (R2 {3:N2}) |" -f $m.LateFromSec, $m.LatePoints, $m.SlopeLateMbH, $m.R2Late)
    }
    Add ("| Media-thread CPU | {0:N3} cores mean, p95 {1:N3}, peak {2:N3} |" -f $m.CpuMean, $m.CpuP95, $m.CpuPeak)
    Add ("| CPU drift | first 5 min {0:N3}, last 5 min {1:N3} cores |" -f $m.CpuFirst5, $m.CpuLast5)
    Add ("| Egress | {0:N1} Mbps, {1:N0} pps |" -f $m.EgressMbps, $m.Pps)
    Add ("| Sessions | expected {0} clients; {1} sample(s) short, worst {2} missing |" -f $m.ExpectedClients, $m.SessionsLost, $m.SessionLossMax)
    Add ("| Time jumps | {0} |" -f @($m.TimeJumps).Count)
    Add ("| SFU loop stalls | {0} |" -f @($m.Stalls).Count)
    Add ""

    Add "## Validity flags"
    Add ""
    if ($m.Valid) {
        Add "- No time jump over 2x the sample interval, no backwards clock, no truncated run, no lost session, no stalled loop window."
    }
    else {
        foreach ($r in $m.InvalidReasons) { Add "- **$r**" }
    }
    if ($m.TimeJumps.Count -gt 0) {
        Add ""
        Add "Jumps (the fit above crosses them and is therefore not a leak measurement):"
        Add ""
        Add "| # | at | gap | expected |"
        Add "|---|---|---|---|"
        foreach ($j in @($m.TimeJumps)) {
            Add ("| {0} | {1:N0} s | {2:N0} s | {3:N0} s |" -f $j.index, $j.at_s, $j.gap_s, $j.expected_s)
        }
    }
    Add ""

    Add "## How the warm-up was chosen"
    Add ""
    Add ("``warm-up = clamp(10% of the run, 10 min, 30 min)``; for a run of 20 min or less it is the first quarter. This run is {0:N1} min, so the warm-up is **{1:N0} s** and the post-warm-up fit uses {2} samples." -f ($m.DurationSec / 60.0), $m.WarmupSec, $m.PostPoints)
    Add ""
    Add "The clamp is deliberately fixed so two runs can be compared, but it is a guess about when the process stops filling its pools. On a long run it is a small fraction of the series, so a fill phase that lasts longer than the warm-up stays inside the fitted window and pulls that slope up. The last-half fit is reported next to it for exactly that reason: it cannot contain the start, so if the two disagree, the run had not reached steady state when the warm-up ended."
    Add ""

    Add "## Leak rule"
    Add ""
    Add "Post-warm-up RSS slope above **+3 MB/h** with **R2 above 0.5**, applied only to a VALID run with at least 20 post-warm-up minutes."
    Add ""
    Add "- **$($m.LeakVerdict)**"
    Add ""

    Add "## What this run cannot say"
    Add ""
    Add "- It is loopback on one machine, with synthetic payloads and no real encoder: see the caveats in [``s6-load.md``](s6-load.md)."
    Add "- A clean slope is not proof of no leak; it is the absence of one at this duration and this resolution."
    Add "- It says nothing about code paths the participant set does not exercise (joins, leaves, reconnects, screen share)."
    Add ""

    $dirOut = Split-Path -Parent $OutPath
    if ($dirOut -and -not (Test-Path $dirOut)) { New-Item -ItemType Directory -Path $dirOut -Force | Out-Null }
    Set-Content -Path $OutPath -Value ($L -join "`n") -Encoding utf8

    Write-Host ""
    if ($m.Valid) { Write-Host "soak: VALID" -ForegroundColor Green }
    else { Write-Host ("soak: INVALID - " + ($m.InvalidReasons -join "; ")) -ForegroundColor Red }
    Write-Host ("  post-warm-up RSS {0:+0.0;-0.0} MB/h (R2 {1:N2}) over {2} pts" -f $m.SlopePostMbH, $m.R2Post, $m.PostPoints)
    if ($m.LatePoints -ge 3) {
        Write-Host ("  last-half RSS   {0:+0.0;-0.0} MB/h (R2 {1:N2}) over {2} pts" -f $m.SlopeLateMbH, $m.R2Late, $m.LatePoints)
    }
    Write-Host ("  {0}" -f $m.LeakVerdict)
    Write-Host ("  written: {0}" -f $OutPath)
    Write-Host ""
    return [pscustomobject]@{ Result = $m; Out = $OutPath }
}

if ($MyInvocation.InvocationName -ne '.' -and $RunDir) {
    $null = Invoke-SoakAnalyze -Dir $RunDir -OutPath $Out -Distro $Distro
}
elseif ($MyInvocation.InvocationName -ne '.') {
    Write-Host "usage: .\scripts\soak-analyze.ps1 <run dir> [-Out docs/perf/soak-<date>.md] [-Distro Ubuntu-24.04]"
    exit 2
}