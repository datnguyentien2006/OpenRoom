<#
.SYNOPSIS
    Start an s6-load soak inside WSL, detached, and print how to watch and stop it.

.DESCRIPTION
    A soak is only a measurement if nothing else is competing for the machine and
    nothing interrupts the clock. This script does four things in that order:

      1. **Checks the machine.** cargo, rustc, Chrome, Edge, Playwright and a
         running s6-load are refused (they would share the CPU the numbers are
         about); Node and an editor are warned about. `-Force` overrides, and the
         override is written into the run's meta.json so the receipt cannot
         pretend the run was clean.
      2. **Builds release** into the shared WSL target dir.
      3. **Creates a run dir that cannot collide** — `~/s6-runs/<yyyyMMdd-HHmmss>/`
         — and writes `meta.json` (peers, sample interval, requested duration,
         start, expected end, CPU sets, the commit the binary reports for
         itself, the exact argv).
      4. **Starts the run detached** through a generated `run.sh` that uses
         `nohup setsid`, so closing the terminal, the SSH session or this
         PowerShell does not send it SIGHUP. Output goes to the run dir:
         `soak.jsonl` (one row per sample, appended as it is taken), `soak.json`
         (the summary, written at the end), `soak.log`, and the `run.sh` that was
         actually executed.

    The CPU split is the S6 one: the SFU thread on CPU 0, the generator on
    1..(nproc-1), so "cores" means the media thread and not the load generator.

.PARAMETER Hours
    Duration. Fractions are allowed: `-Hours 0.034` is a two-minute smoke run.

.PARAMETER Peers
    Participants. 20 is the S6 soak size and the size the 30-minute reference was
    taken at, so a new run is comparable to it.

.PARAMETER SampleSecs
    60 s is the soak default (the 30-minute reference used 10 s). A 4-hour run
    at 60 s is 240 rows; at 10 s it is 1,440.

.PARAMETER Force
    Run despite the competing-process check. Recorded in meta.json.

.PARAMETER NoBuild
    Skip `cargo build --release`. The binary on disk is then only *assumed*
    current, so it is asked for its commit (`--version`) and that answer is
    checked against HEAD. The run FAILS if the binary cannot name a commit or
    names one that is not HEAD's, and the answer is recorded in meta.json as
    `binary_sha` / `binary_stale` — the identity is proven, not assumed.

.PARAMETER AllowStale
    Proceed anyway when the binary's commit is not HEAD's. The mismatch is still
    recorded (`binary_stale = true`, `binary_allow_stale = true`), so a receipt
    cannot quote the run as if it were the current tree.

.EXAMPLE
    .\scripts\soak.ps1 -Hours 4 -Peers 20

.EXAMPLE
    .\scripts\soak.ps1 -Hours 0.034          # ~2 minutes, the tooling smoke test

.NOTES
    Do not run this with the laptop on battery or with sleep enabled: a suspended
    machine is a hole in the series. `docs/perf/soak-howto.md` is the checklist.

    Every WSL command in this file is either a direct executable with an absolute
    path or a generated script. Nothing depends on shell quoting through
    `wsl.exe`, which is not reliable enough to trust with a measurement.
#>
[CmdletBinding()]
param(
    [double]$Hours = 4,
    [int]$Peers = 20,
    [int]$SampleSecs = 60,
    [string]$Distro = "Ubuntu-24.04",
    [switch]$Force,
    [switch]$NoBuild,
    # A stale binary is a failed identity check by default. This is the recorded
    # override for a run whose *point* is the stale binary (meta.json then says
    # binary_stale = true and binary_allow_stale = true).
    [switch]$AllowStale
)

# Native tools (wsl, cargo, git) write progress to stderr; with "Stop" that
# becomes a terminating error, so the exit code is the check here (as in
# gate.ps1).
$ErrorActionPreference = "Continue"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

function Fail([string]$Message) {
    Write-Host ""
    Write-Host "soak: $Message" -ForegroundColor Red
    exit 1
}

# A shell script written by Set-Content has CRLF line endings, and bash reads
# `set -e\r` as an invalid option. Write LF explicitly, no BOM.
function Write-UnixScript([string]$Path, [string[]]$Lines) {
    $text = ($Lines -join "`n") + "`n"
    [System.IO.File]::WriteAllText($Path, $text, [System.Text.Encoding]::ASCII)
}

function ToWslPath([string]$WindowsPath) {
    "/mnt/" + $WindowsPath.Substring(0, 1).ToLower() + ($WindowsPath.Substring(2) -replace '\\', '/')
}

if ($Hours -le 0) { Fail "-Hours must be positive (use e.g. -Hours 0.034 for 2 minutes)." }
if ($Peers -lt 2) { Fail "-Peers must be at least 2." }
if ($SampleSecs -lt 1) { Fail "-SampleSecs must be at least 1." }

# C:\OpenRoom -> /mnt/c/OpenRoom
$wslRoot = "/mnt/" + $root.Substring(0, 1).ToLower() + ($root.Substring(2) -replace '\\', '/')
$wslHome = (& wsl -d $Distro -- bash -c 'cd ~ && pwd').Trim()
if (-not $wslHome) { Fail "could not resolve the WSL home directory (is $Distro up?)." }

# -- 1. competing work -------------------------------------------------------
# The point of the check is that a soak's numbers are only about the soak. A
# cargo build, a browser render or another generator turns "0.23 cores" into a
# number about the machine's mood.
$hard = @("cargo", "rustc", "chrome", "msedge", "playwright")
$soft = @("node", "Code")
$busy = @()
foreach ($name in $hard + $soft) {
    $p = @(Get-Process -Name $name -ErrorAction SilentlyContinue)
    if ($p.Count -gt 0) {
        $busy += [pscustomobject]@{ name = $name; pids = ($p.Id -join ","); hard = ($hard -contains $name) }
    }
}

# WSL side: a compile or a previous generator is just as disruptive there.
$wslBusy = @()
foreach ($n in @("cargo", "rustc", "s6-load")) {
    $out = @(& wsl -d $Distro -- pgrep -a -x $n 2>$null)
    if ($LASTEXITCODE -eq 0) { $wslBusy += @($out | Where-Object { "$_" -match '^\d+' }) }
}

if ($busy.Count -gt 0 -or $wslBusy.Count -gt 0) {
    Write-Host "soak: competing processes found:" -ForegroundColor Yellow
    foreach ($b in $busy) {
        $tag = if ($b.hard) { "refuse" } else { "warn  " }
        Write-Host ("  [{0}] {1,-10} pid {2}" -f $tag, $b.name, $b.pids)
    }
    foreach ($b in $wslBusy) { Write-Host "  [refuse] wsl $b" }

    $hardHit = @($busy | Where-Object { $_.hard }).Count -gt 0
    if ($hardHit -or $wslBusy.Count -gt 0) {
        if (-not $Force) {
            Fail "close them, or pass -Force (the override is recorded in meta.json, and the run is marked dirty)."
        }
        Write-Host "soak: -Force given; the run will be marked 'forced' and must not be quoted as clean." -ForegroundColor Yellow
    }
    else {
        Write-Host "soak: only soft processes (node/editor); continuing. Close them if the numbers matter." -ForegroundColor Yellow
    }
}

$forced = [bool]$Force
$dirtyReasons = @()
if ($forced -and ($busy.Count -gt 0 -or $wslBusy.Count -gt 0)) { $dirtyReasons += "forced with competing processes" }

# -- 2. build ----------------------------------------------------------------
$bin = "$wslHome/openroom-target/release/s6-load"
if (-not $NoBuild) {
    Write-Host "soak: building release (spikes/s6-load)..." -ForegroundColor Cyan
    $buildScript = Join-Path $env:TEMP "soak-build.sh"
    Write-UnixScript $buildScript @(
        '#!/usr/bin/env bash',
        'set -e',
        'export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"',
        'export CARGO_TARGET_DIR="$HOME/openroom-target"',
        "cd '$wslRoot/spikes/s6-load'",
        'cargo build --release'
    )
    $buildWsl = ToWslPath $buildScript
    $buildOut = @(& wsl -d $Distro -- bash $buildWsl 2>&1)
    $buildRc = $LASTEXITCODE
    foreach ($line in $buildOut) { Write-Host "  $line" }
    Remove-Item $buildScript -ErrorAction SilentlyContinue
    if ($buildRc -ne 0) { Fail "release build failed (rc=$buildRc)." }
}

# -- 2b. the binary proves which commit it is --------------------------------
# `-NoBuild` assumes the binary on disk is current, and an assumption nobody
# checks is how a receipt comes to describe a binary that is not the tree it
# quotes. So the binary is asked directly: `--version` must name its commit
# (that is the contract `openroomd` honours), and the answer is recorded and
# compared against HEAD. Bounded, because a harness that does not know
# `--version` would otherwise start a run instead of printing one line.
$head = (& git rev-parse HEAD).Trim()
$probeScript = Join-Path $env:TEMP "soak-version.sh"
Write-UnixScript $probeScript @(
    '#!/usr/bin/env bash',
    'timeout -k 5 10 "$1" --version 2>&1 || true'
)
$probeWsl = ToWslPath $probeScript
$probeOut = @(& wsl -d $Distro -- bash $probeWsl $bin 2>&1) -join "`n"
Remove-Item $probeScript -ErrorAction SilentlyContinue

$versionLines = @($probeOut -split "`n") | Where-Object { "$_".Trim() }
$versionLine = (@($versionLines) | Select-Object -First 1) -join ""
$versionLine = "$versionLine".Trim()
$shaMatch = [regex]::Match($versionLine, '\(git ([0-9a-fA-F]{7,40})\)')
$binarySha = if ($shaMatch.Success) { $shaMatch.Groups[1].Value } else { "" }
$binaryStale = if ($binarySha) { $binarySha -ne $head } else { $null }

if (-not $binarySha) {
    Fail ("the binary reports no git SHA (`--version` said '$versionLine'). It cannot be " +
          "checked against HEAD, so the run would describe a binary nobody can identify. " +
          "Rebuild (drop -NoBuild).")
}
elseif ($binaryStale) {
    Write-Host ""
    Write-Host "soak: STALE BINARY - $bin" -ForegroundColor Red
    Write-Host "      the binary was built from $binarySha" -ForegroundColor Red
    Write-Host "      HEAD is                      $head" -ForegroundColor Red
    if (-not $AllowStale) {
        Write-Host "      this run would measure a binary that is not this tree; meta.json records binary_stale = true." -ForegroundColor Red
        Write-Host "      rebuild (drop -NoBuild), or pass -AllowStale if the stale binary is the point of the run." -ForegroundColor Red
        Write-Host ""
        Fail "the binary is not HEAD; refusing to measure it as if it were (pass -AllowStale to override)."
    }
    Write-Host "      -AllowStale given: the run proceeds, and meta.json records binary_stale = true." -ForegroundColor Yellow
    Write-Host ""
}
else {
    Write-Host "soak: binary identity proven: git $binarySha == HEAD" -ForegroundColor Cyan
}

# -- 3. run dir and meta -----------------------------------------------------
$stamp = (Get-Date).ToString("yyyyMMdd-HHmmss")
$absRun = "$wslHome/s6-runs/$stamp"
$exists = $false
& wsl -d $Distro -- test -e $absRun
if ($LASTEXITCODE -eq 0) {
    # Never overwrite: two runs started in the same second get distinct dirs.
    $stamp = "$stamp-" + (Get-Random -Maximum 9999)
    $absRun = "$wslHome/s6-runs/$stamp"
}
& wsl -d $Distro -- mkdir -p $absRun
if ($LASTEXITCODE -ne 0) { Fail "could not create the run dir in WSL." }
$runDirPretty = "~/s6-runs/$stamp"

$nproc = [int]((& wsl -d $Distro -- nproc).Trim())
$seconds = [int][math]::Round($Hours * 3600)
$startedUtc = (Get-Date).ToUniversalTime()
$expectedEnd = $startedUtc.AddSeconds($seconds)

# CPU sets: SFU on 0, generator on the rest. With one CPU there is nothing to
# separate, so the flags are omitted rather than passed a lie.
if ($nproc -ge 4) {
    $cpuArgs = @("--sfu-cpu", "0", "--gen-cpus", "1-$($nproc - 1)")
    $cpuNote = "SFU cpu 0; generator 1-$($nproc - 1) of $nproc"
}
else {
    $cpuArgs = @()
    $cpuNote = "not separated ($nproc cpus)"
}

$runArgs = @("--peers", "$Peers", "--seconds", "$seconds", "--sample-secs", "$SampleSecs") + $cpuArgs + @("--out", "$absRun/soak.json", "--soak-jsonl", "$absRun/soak.jsonl")
$argvText = "$bin " + ($runArgs -join " ")

$meta = [ordered]@{
    tool             = "scripts/soak.ps1"
    started_utc      = $startedUtc.ToString("yyyy-MM-ddTHH:mm:ssZ")
    expected_end_utc = $expectedEnd.ToString("yyyy-MM-ddTHH:mm:ssZ")
    hours            = $Hours
    seconds          = $seconds
    peers            = $Peers
    sample_secs      = $SampleSecs
    cpus             = $cpuNote
    nproc            = $nproc
    forced           = $forced
    dirty            = ($dirtyReasons -join "; ")
    build            = (-not $NoBuild)
    argv             = $argvText
    run_dir          = $absRun
    binary           = $bin
    binary_version   = $versionLine
    binary_sha       = $binarySha
    binary_stale     = $binaryStale
    binary_allow_stale = [bool]$AllowStale
    git_head         = $head
    git_branch       = (& git rev-parse --abbrev-ref HEAD).Trim()
    distro           = $Distro
}
$tmpMeta = Join-Path $env:TEMP "soak-meta-$stamp.json"
$meta | ConvertTo-Json -Depth 4 | Set-Content -Path $tmpMeta -Encoding utf8
$tmpMetaWsl = ToWslPath $tmpMeta
& wsl -d $Distro -- cp $tmpMetaWsl "$absRun/meta.json"
Remove-Item $tmpMeta -ErrorAction SilentlyContinue

# -- 4. start detached -------------------------------------------------------
# Two things must survive the terminal, and they are different problems.
#
# (a) The WSL VM itself. WSL2 shuts the distro down a short time after the last
#     wsl.exe client disconnects, taking every process in it — measured here:
#     `nohup setsid sleep` and even a systemd user unit both died and /tmp was
#     wiped when the next call arrived. A hidden `wsl sleep` holds a client open
#     for the whole run, which is what keeps the VM alive.
# (b) The soak process. A transient systemd *user* unit belongs to the user
#     manager rather than to the session, so logind's session cleanup does not
#     take it (a plain `nohup ... &` does get taken; that was measured too).
$keepSecs = $seconds + 300
$keeper = Start-Process -FilePath "wsl.exe" `
    -ArgumentList @("-d", $Distro, "--", "sleep", "$keepSecs") `
    -WindowStyle Hidden -PassThru
if (-not $keeper) { Fail "could not start the WSL keep-alive client." }
$keeperPid = $keeper.Id

# The exact argv is in the run dir as run.sh: auditable, re-runnable, and not at
# the mercy of wsl.exe's argument quoting.
$unit = "soak-$stamp"
$runScriptWin = Join-Path $env:TEMP "soak-run-$stamp.sh"
Write-UnixScript $runScriptWin @(
    '#!/usr/bin/env bash',
    'set -u',
    'cd "$(dirname "$0")" || exit 1',
    'export XDG_RUNTIME_DIR=/run/user/$(id -u)',
    "systemd-run --user --collect --unit=$unit \",
    '  --property=WorkingDirectory="$PWD" \',
    '  --property=StandardOutput=file:"$PWD/soak.log" \',
    '  --property=StandardError=inherit \',
    "  $argvText",
    "pid=`$(systemctl --user show -p MainPID --value $unit)",
    'echo "$pid" > pid'
)
$stopScriptWin = Join-Path $env:TEMP "soak-stop-$stamp.sh"
Write-UnixScript $stopScriptWin @(
    '#!/usr/bin/env bash',
    'set -u',
    'export XDG_RUNTIME_DIR=/run/user/$(id -u)',
    "systemctl --user stop $unit",
    "systemctl --user show -p ActiveState --value $unit || true"
)
$runScriptWsl = ToWslPath $runScriptWin
& wsl -d $Distro -- cp $runScriptWsl "$absRun/run.sh"
Remove-Item $runScriptWin -ErrorAction SilentlyContinue
$stopScriptWsl = ToWslPath $stopScriptWin
& wsl -d $Distro -- cp $stopScriptWsl "$absRun/stop.sh"
Remove-Item $stopScriptWin -ErrorAction SilentlyContinue
& wsl -d $Distro -- chmod +x "$absRun/run.sh" "$absRun/stop.sh"

$launchOut = @(& wsl -d $Distro -- bash "$absRun/run.sh" 2>&1)
if ($LASTEXITCODE -ne 0) {
    Fail "could not start the run: $($launchOut -join ' | ')"
}

# Confirm it is alive a moment later; a bad argv dies immediately.
Start-Sleep -Seconds 2
$pidText = (& wsl -d $Distro -- cat "$absRun/pid" 2>$null | Select-Object -First 1)
$loadPid = if ("$pidText" -match '^\d+') { $Matches[0] } else { "" }
if (-not $loadPid) { Fail "no pid written; see $runDirPretty/soak.log" }
& wsl -d $Distro -- kill -0 $loadPid
if ($LASTEXITCODE -ne 0) {
    $log = @(& wsl -d $Distro -- tail -20 "$absRun/soak.log" 2>&1)
    Fail "the run exited immediately. soak.log:`n$($log -join "`n")"
}

Write-Host ""
Write-Host "soak started" -ForegroundColor Green
Write-Host "  run dir      : $runDirPretty   ($absRun)"
Write-Host "  pid          : $loadPid   (s6-load, transient unit $unit)"
Write-Host "  keep-alive   : wsl client pid $keeperPid (sleeps $keepSecs s; holds the WSL VM open)"
Write-Host "  duration     : $seconds s ($Hours h) at $Peers peers, sample every $SampleSecs s"
Write-Host "  cpus         : $cpuNote"
Write-Host "  expected end : $($expectedEnd.ToString('yyyy-MM-dd HH:mm:ss')) UTC   ($($expectedEnd.ToLocalTime().ToString('yyyy-MM-dd HH:mm:ss')) local)"
Write-Host "  series       : $runDirPretty/soak.jsonl  (one row per sample, appended live)"
Write-Host "  flags        : $(if ($forced) { 'FORCED' } else { 'clean' })$(if ($dirtyReasons.Count) { " - $($dirtyReasons -join '; ')" } else { '' })"
Write-Host ""
Write-Host "watch progress:" -ForegroundColor Cyan
Write-Host "  wsl -d $Distro -- bash -c 'wc -l $absRun/soak.jsonl && tail -n 2 $absRun/soak.jsonl'"
Write-Host ""
Write-Host "stop it (graceful; the series already on disk stays):" -ForegroundColor Cyan
Write-Host "  wsl -d $Distro -- bash $absRun/stop.sh"
Write-Host "  # the keep-alive wsl client exits on its own; to end it now: Stop-Process -Id $keeperPid"
Write-Host ""
Write-Host "analyse when it ends:" -ForegroundColor Cyan
Write-Host "  .\scripts\soak-analyze.ps1 $runDirPretty"
Write-Host ""