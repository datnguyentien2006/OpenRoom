<#
.SYNOPSIS
    The Rust quality gate, run in WSL, writing a machine-readable-ish receipt.

.DESCRIPTION
    Runs fmt --check, clippy --workspace --all-targets -D warnings,
    the camera, screen and audio-device adapters' compile checks (camera-v4l
    and screen-portal here, camera-mf/screen-wgc/audio-device against the mingw
    target and `dlltool` when both are installed), the
    audio-latency and audio-detector
    steps, the doc-reference check, a `openroomd` build (the desktop e2e test boots
    that binary), test --workspace twice (once per auth mode),
    deny and audit inside WSL, plus the hard KPI gate step (W2-L14:
    scripts/kpi_gate.py against docs/perf/kpi-thresholds.json), and
    writes docs/perf/gate-latest.txt containing:

      - the git HEAD (sha + subject) and branch, and whether the tree was
        clean or dirty (with the dirty paths)
      - start and end timestamps, and each step's duration
      - every command as it was actually run, and its real exit code
      - the test counts (passed/failed/ignored), summed across test binaries,
        **separately per auth mode** (`OPENROOM_AUTH_MODE=anonymous` and `accounts`)
      - the output: full for the short steps, the result lines plus any
        failure lines for the test steps

    The suite is run in both deployment modes because the deployment mode is a
    variable of the product, not of the test: the smoke harness boots whichever
    mode `OPENROOM_AUTH_MODE` names, so "green" means green in either one. The
    real-process labs (`openroomd`) pin their own config in the generated file and
    are counted in both runs.

    A report that claims a gate result cites this file. The script exits
    non-zero if any step fails, so it cannot print a receipt for a red gate.

    Two tiers. The default is the fast Rust gate and runs **no browser tests**
    (the receipt says so). `-Full` first builds the release `openroomd` and
    `openroom-desktop` (the latter with `--features audio-device`, so the microphone
    the native and send-latency specs publish from is compiled in) the browser
    steps boot and proves each binary's embedded git SHA is HEAD's *and* that
    `openroom-desktop` carries `audio-device` (`scripts/binary-sha.sh`), then adds
    e2e plain, `-Audio -Repeat 3`, `-Drill -Repeat 3`, `-Tls -Repeat 3`,
    `-Native`, `-Parity` and `-Audit`. Every browser step runs its Playwright
    JSON report through `scripts/skip-classify.py`; a `venue-missing` skip fails
    the step unless `-AllowSkippedBrowser` records the override. The three
    `-Repeat 3` steps also pin the number of distinct tests they exercise
    (`expectTests`), so a test that silently drops out fails the step even
    though `N x 3` still divides evenly.

    The HD steps run on the native loopback venue. `e2e-plain` and `e2e-drill`
    boot the native Windows `openroomd.exe` (`scripts/e2e.ps1 -NativeServer`), built
    and HEAD-proved by `scripts/build-native-openroomd.ps1`, not the WSL binary: the
    WSL2 NAT hop pins a publisher's `availableOutgoingBitrate` at ~114 kbps
    (`docs/perf/raw/bwe-native-ab-2026-11-29.txt`), and `web/e2e/ridswitch.spec.ts`
    asserts a >=1000 px baseline a pinned publisher cannot feed. The WSL venue
    keeps the `-Audio`, `-Tls` and `-Native` tiers, so the NAT path is still
    exercised.
    `-InjectVenueSkip <spec>` injects a synthetic venue-missing skip (the
    classifier's negative control); `-UpdateDocs` writes the audit/parity
    artefacts into the tracked docs/ui/ instead of a git-ignored directory;
    `-Only <names>` runs a subset.

.PARAMETER Full
    Also run the browser gates. Slow (they build the web shell and start a real
    `openroomd`), and one at a time.

.PARAMETER Only
    Run only the named steps (a debugging aid; e.g. the classifier's negative
    control needs just `e2e-plain`).

.PARAMETER AllowSkippedBrowser
    Passed to every browser step: downgrade a venue-missing skip to a recorded
    warning. The only switch that lets a browser skip pass.

.PARAMETER InjectVenueSkip
    Passed to every browser step: inject a synthetic venue-missing skip so the
    classifier -- and thus the gate -- fails.

.PARAMETER UpdateDocs
    Passed to every browser step: write the audit/parity artefacts into the
    tracked docs/ui/ (a deliberate documentation update).

.PARAMETER Perf
    With -Full, also run the opt-in perf probes (audio-latency, clientload,
    native-interop) as an extra `e2e-perf` step. Slow (10-minute audits), and the
    reason the classifier has an `env-gated` skip class.

.PARAMETER Distro
    WSL distribution to run under. Default Ubuntu-24.04 (same as e2e.ps1).

.PARAMETER Out
    Receipt path, relative to the repository root.

.EXAMPLE
    .\scripts\gate.ps1
    .\scripts\gate.ps1 -Out docs/perf/gate-2026-11-18.txt
#>
[CmdletBinding()]
param(
    [switch]$Full,
    [string]$Distro = "Ubuntu-24.04",
    [string]$Out = "docs/perf/gate-latest.txt",
    # Run only these step names (a debugging aid: the skip classifier's negative
    # control runs just `e2e-plain`). Empty = every step.
    [string[]]$Only = @(),
    # Passed to every browser step: downgrade a venue-missing skip to a recorded
    # warning. The only switch that lets a browser skip pass.
    [switch]$AllowSkippedBrowser,
    # Passed to every browser step: inject a synthetic venue-missing skip, so the
    # classifier -- and therefore the gate -- must fail. The negative control.
    [string]$InjectVenueSkip = "",
    # Passed to every browser step: write the audit and parity artefacts into the
    # tracked docs/ui/ (a deliberate documentation update). Without it they go to
    # a git-ignored directory, so the receipt's HEAD is the pushed HEAD.
    [switch]$UpdateDocs,
    # With -Full, also run the opt-in perf probes (audio-latency, clientload,
    # native-interop) as an extra step. They are 10-minute audits and are the
    # reason the classifier has an `env-gated` skip class; not part of -Full.
    [switch]$Perf
)

$ErrorActionPreference = "Continue"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# Native tools (wsl, cargo, git) write progress to stderr; that is not an error
# here — the exit code is. Same PATH gate.sh uses, so the toolchain resolved is
# the one the receipts have always been produced with.
$envPrefix = 'export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"; export CARGO_TARGET_DIR="$HOME/openroom-target"; '

# -- steps: name, command, env ------------------------------------------------
# The commands match scripts/gate.sh, so a claim recorded here is the same gate
# a CI job or a human runs by hand. The test step runs twice: the deployment
# mode (anonymous | accounts) is a product variable, and the harness reads it
# from OPENROOM_AUTH_MODE.
$steps = @(
    @{ name = "fmt";           cmd = "cargo fmt --all -- --check";                      env = "" },
    @{ name = "clippy";        cmd = "cargo clippy --workspace --all-targets -- -D warnings"; env = "" },
    # The camera, screen and audio-device adapters are behind non-default
    # features, so the plain clippy step never compiles them. The M3 plan
    # promises the camera compile check (`camera-v4l` and the `dlopen`-only
    # `camera-pipewire` here on the host, `camera-mf` against the mingw target
    # when the target and its `dlltool` are installed); the screen adapter is
    # the SH12 check (`screen-wgc`, same condition) plus the Linux
    # `screen-portal` build and its pure parser tests on the host; the
    # system-audio adapter is the W2-L6 check (`audio-device`, same condition).
    # Each command matches `scripts/gate.sh camera` / `screen` / `audio-device`.
    # No `$` in these commands: gate.ps1 pastes them into double-quoted
    # PowerShell strings, which would interpolate a shell variable away. So each
    # is one `&&` chain, not a script with an `rc` accumulator.
    @{ name = "camera";        cmd = "cargo clippy -p openroom-client-media --all-targets --features camera-v4l,camera-pipewire -- -D warnings && if rustup target list --installed 2>/dev/null | grep -qx x86_64-pc-windows-gnu && command -v dlltool >/dev/null 2>&1; then cargo clippy --target x86_64-pc-windows-gnu -p openroom-client-media --features camera-mf -- -D warnings; else echo 'camera: x86_64-pc-windows-gnu + dlltool not installed; the Media Foundation adapter is not checked here'; fi"; env = "" },
    @{ name = "screen";        cmd = "cargo clippy -p openroom-client-media --all-targets --features screen-portal -- -D warnings && cargo test -p openroom-client-media --features screen-portal && cargo clippy -p openroom-desktop --features screen-portal -- -D warnings && if rustup target list --installed 2>/dev/null | grep -qx x86_64-pc-windows-gnu && command -v dlltool >/dev/null 2>&1; then cargo clippy --target x86_64-pc-windows-gnu -p openroom-client-media --all-targets --features screen-wgc -- -D warnings; else echo 'screen: x86_64-pc-windows-gnu + dlltool not installed; the Windows Graphics Capture adapter is not checked here'; fi"; env = "" },
    # The audio backends are behind non-default features, so the plain clippy step
    # never compiles them. The Linux system-audio loopback (`audio-pipewire`,
    # `dlopen`, no dev package) is compile-checked and its probe tests run on the
    # host; the Linux cpal backend (`audio-device`) needs ALSA dev headers, so
    # that half is checked only when `pkg-config alsa` is present. The pure parts
    # (`audio_linux`, `spa_audio`, the `loopback` classifier) are in the default
    # build and covered by `test`. Same mingw target + `dlltool` condition as
    # camera/screen for the Windows WASAPI adapter; the command matches
    # `scripts/gate.sh audio-device`.
    @{ name = "audio-device";  cmd = "cargo clippy -p openroom-client-media --all-targets --features audio-pipewire -- -D warnings && cargo test -p openroom-client-media --features audio-pipewire && ( if pkg-config --exists alsa; then cargo clippy -p openroom-client-media --all-targets --features audio-device,audio-pipewire -- -D warnings && cargo clippy -p openroom-desktop --features audio-device,audio-pipewire -- -D warnings; else echo 'audio-device: ALSA dev headers not installed; the Linux cpal backend is not checked here'; fi ) && ( if rustup target list --installed 2>/dev/null | grep -qx x86_64-pc-windows-gnu && command -v dlltool >/dev/null 2>&1; then cargo clippy --target x86_64-pc-windows-gnu -p openroom-client-media --all-targets --features audio-device -- -D warnings; else echo 'audio-device: x86_64-pc-windows-gnu + dlltool not installed; the WASAPI process-loopback adapter is not checked here'; fi )"; env = "" },
    # The virtual-time latency bound, run alone so the receipt carries the
    # measured max/p95 lines rather than only a pass inside the test step.
    @{ name = "audio-latency"; cmd = "bash scripts/audio-latency.sh";                  env = "" },
    # The audible-dropout detector's own controls (NEGATIVE + POSITIVE), so a
    # claim about criterion 4's numbers rests on a calibrated detector.
    @{ name = "audio-detector"; cmd = "python3 scripts/audio-dropout-scan.py --selftest"; env = "" },
    # Every repository path a doc/README/ADR names must exist. This is the
    # doc-reference check; the same script also checks a report (`claims-check`).
    @{ name = "doc-refs";     cmd = "python3 scripts/claims-check.py";                  env = "" },
    # `crates/openroom-desktop/src/e2e.rs` boots the real `openroomd` that sits beside the
    # test binary, and `cargo test --workspace` does not build another package's
    # binary into this target dir. Without this step a clean clone's first gate
    # run is red on a missing binary (`no openroomd binary near ...`), and a warm one
    # boots whatever `openroomd` was last built here. Build it, so the gate tests the
    # binary it just compiled.
    @{ name = "build-openroomd";   cmd = "cargo build -p openroomd";                             env = "" },
    @{ name = "test-anon";     cmd = "cargo test --workspace";                          env = "OPENROOM_AUTH_MODE=anonymous" },
    @{ name = "test-accounts"; cmd = "cargo test --workspace";                          env = "OPENROOM_AUTH_MODE=accounts" },
    @{ name = "kpi";           cmd = "python3 scripts/kpi_gate.py --profile debug --platform wsl"; env = "" },
    @{ name = "deny";          cmd = "cargo deny --workspace check";                    env = "" },
    @{ name = "audit";         cmd = "cargo audit";                                     env = "" }
)

# The browser tier is opt-in: it builds the web shell and starts a real `openroomd`
# for each gate, so the default receipt can honestly say it ran none of it.
if ($Full) {
    $steps += @(
        # Build what the browser tier boots, then prove the binary is HEAD's: a
        # warm target dir can hold a openroomd from an older commit, and a "green
        # gate" must describe the committed code.
        @{ name = "build-release"; cmd = "cargo build --release -p openroomd -p openroom-desktop --features openroom-desktop/audio-device"; env = "" },
        # The HD browser steps boot the native MSVC `openroomd.exe` (`-NativeServer`),
        # which `binary-sha.sh` cannot see (it is not under `$HOME`); this builds it
        # and proves its embedded SHA is HEAD's before any `-NativeServer` step runs.
        @{ name = "build-native"; win = $true; file = "scripts/build-native-openroomd.ps1"; args = @() },
        @{ name = "binary-sha";    cmd = "bash scripts/binary-sha.sh";                     env = "" },
        # Plain and drill run on the native loopback venue: the nil-hop path the
        # drill's HD premise needs. `-Audio`/`-Tls`/`-Native` stay on WSL below.
        @{ name = "e2e-plain";  win = $true; file = "scripts/e2e.ps1"; args = @("-NativeServer") },
        @{ name = "e2e-audio";  win = $true; file = "scripts/e2e.ps1"; args = @("-Audio", "-Repeat", "3"); expectTests = 1 },
        @{ name = "e2e-drill";  win = $true; file = "scripts/e2e.ps1"; args = @("-NativeServer", "-Drill", "-Repeat", "3"); expectTests = 1 },
        @{ name = "e2e-tls";    win = $true; file = "scripts/e2e.ps1"; args = @("-Tls", "-Repeat", "3"); expectTests = 2 },
        @{ name = "e2e-native"; win = $true; file = "scripts/e2e.ps1"; args = @("-Native") },
        @{ name = "e2e-parity"; win = $true; file = "scripts/e2e.ps1"; args = @("-Parity") },
        @{ name = "e2e-audit";  win = $true; file = "scripts/e2e.ps1"; args = @("-Audit") }
    )
}

# The perf probes need the release binary the -Full tier builds, so they ride it.
# They are the `env-gated` skip class: without this tier those specs skip, and the
# classifier says why rather than failing them.
if ($Full -and $Perf) {
    $steps += @( @{ name = "e2e-perf"; win = $true; file = "scripts/e2e.ps1"; args = @("-Perf") } )
}

# The classifier's switches ride every browser step, so one `-Full` receipt shows
# the same skip policy for every tier. Only `scripts/e2e.ps1` accepts them; the
# `build-native` step is also a `win` step but is `scripts/build-native-openroomd.ps1`,
# which would reject `-AllowSkippedBrowser`/`-InjectVenueSkip`/`-UpdateDocs` and
# fail the run before any browser step.
$browserArgs = @()
if ($AllowSkippedBrowser) { $browserArgs += "-AllowSkippedBrowser" }
if ($InjectVenueSkip) { $browserArgs += @("-InjectVenueSkip", $InjectVenueSkip) }
if ($UpdateDocs) { $browserArgs += "-UpdateDocs" }
if ($browserArgs.Count -gt 0) {
    foreach ($s in $steps) {
        if ($s.win -and $s.file -eq "scripts/e2e.ps1") { $s.args = @($s.args) + $browserArgs }
    }
}

if ($Only.Count -gt 0) {
    $steps = @($steps | Where-Object { $Only -contains $_.name })
    if ($steps.Count -eq 0) { throw "-Only matched no step; names are: fmt, clippy, camera, screen, audio-device, audio-latency, audio-detector, doc-refs, build-openroomd, test-anon, test-accounts, kpi, deny, audit, and (with -Full) build-release, build-native, binary-sha, e2e-*" }
}

function ToWslPath([string]$p) {
    # C:\OpenRoom -> /mnt/c/OpenRoom
    $full = (Resolve-Path $p).Path
    $drive = $full.Substring(0, 1).ToLower()
    "/mnt/$drive" + ($full.Substring(2) -replace '\\', '/')
}

$wslRoot = ToWslPath $root
$started = Get-Date

$head = (& git rev-parse HEAD).Trim()
$subject = (& git log -1 --pretty=%s).Trim()
$branch = (& git rev-parse --abbrev-ref HEAD).Trim()
$porcelain = @(& git status --porcelain)
$dirty = $porcelain.Count -gt 0

# A docs-only commit moves HEAD without touching Rust, so a warm `cargo build`
# keeps the previous commit's stamp and `binary-sha` fails — correctly, but for a
# non-code change. Setting `OPENROOM_GIT_SHA` (build.rs reruns on an env-value change)
# forces the restamp, so the binary the browser tier boots is stamped with the
# HEAD this receipt names. The receipt's `command:` line records the env.
foreach ($s in $steps) {
    if ($s.name -eq "build-release") { $s.env = "OPENROOM_GIT_SHA=$head" }
}

$lines = New-Object System.Collections.Generic.List[string]
function Add([string]$s = "") { $lines.Add($s) }

Add "gate receipt - scripts/gate.ps1"
Add "======================"
Add "started:   $($started.ToString('yyyy-MM-dd HH:mm:ss zzz'))"
Add "repo:      $($root -replace '\\', '/')"
Add "wsl:       $Distro  ($wslRoot)"
if ($Full) { Add "venue:     e2e-plain/e2e-drill on the native loopback openroomd.exe (no WSL NAT hop); audio/tls/native on WSL $Distro" }
Add "branch:    $branch"
Add "head:      $head"
Add "subject:   $subject"
Add "tree:      $(if ($dirty) { "DIRTY ($($porcelain.Count) path(s))" } else { 'clean' })"
if ($dirty) {
    foreach ($p in $porcelain) { Add "  $p" }
}
Add "tier:      $(if ($Full) { 'full (Rust + browser: plain, audio, drill, tls, native, parity, audit' + $(if ($Perf) { ', perf' }) + ')' } else { 'default (Rust only; NO browser tests - use -Full)' })"
if ($Only.Count -gt 0) { Add "only:      $($Only -join ', ')" }
Add ""

$results = @()
foreach ($step in $steps) {
    $name = $step.name
    if ($step.win) {
        $cmd = "powershell -NoProfile -ExecutionPolicy Bypass -File $($step.file) $($step.args -join ' ')".Trim()
        $stepEnv = ""
    } else {
        $cmd = $step.cmd
        $stepEnv = if ($step.env) { "export $($step.env); " } else { "" }
    }
    $t0 = Get-Date
    if ($step.win) {
        $output = @(& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root $step.file) @($step.args) 2>&1 | ForEach-Object { "$_" })
    } else {
        $output = @(& wsl -d $Distro -- bash -c "$envPrefix$stepEnv cd $wslRoot && $cmd" 2>&1 | ForEach-Object { "$_" })
    }
    $rc = $LASTEXITCODE
    $ms = [int]((Get-Date) - $t0).TotalMilliseconds

    # Spec-count guard for the repeat gates: `-Repeat 3` multiplies each
    # *distinct* test, so a test that silently disappears still divides evenly
    # (`1 x 3 = 3 [OK]`). Pin the number the step is expected to exercise, and
    # fail the step if the receipt reports fewer. A new test only raises the
    # count and passes.
    $specGuard = ""
    if ($step.expectTests) {
        $repeatLine = @($output | Where-Object { $_ -match '^\s*repeat:' } | Select-Object -Last 1)
        $found = 0
        if ($repeatLine -and $repeatLine[0] -match '>\s*(\d+)\s+distinct') { $found = [int]$Matches[1] }
        $want = [int]$step.expectTests
        $specGuard = "specs:     expected $want distinct test(s), receipt says $found"
        if ($found -lt $want) {
            $specGuard += " [DROPPED]"
            $rc = 1
        } else {
            $specGuard += " [OK]"
        }
    }

    Add "---- $name ----"
    if ($step.win) {
        Add "command:   $cmd   (on Windows, cwd $root)"
    } else {
        Add "command:   $cmd   (in WSL: $Distro, PATH as gate.sh, cwd $wslRoot$(if ($step.env) { ", $($step.env)" }))"
    }
    Add "rc:        $rc"
    Add "duration:  $($ms) ms"
    if ($specGuard) { Add $specGuard }

    if ($name -like "test-*") {
        # Counts are summed across the binaries; the detail lines are the
        # proof of which test binary each result belongs to.
        $resultLines = @($output | Where-Object { $_ -match '^test result: ' })
        $passed = 0; $failed = 0; $ignored = 0
        foreach ($rl in $resultLines) {
            if ($rl -match '(\d+) passed') { $passed += [int]$Matches[1] }
            if ($rl -match '(\d+) failed') { $failed += [int]$Matches[1] }
            if ($rl -match '(\d+) ignored') { $ignored += [int]$Matches[1] }
        }
        Add "tests:     passed=$passed failed=$failed ignored=$ignored  (binaries=$($resultLines.Count))"
        foreach ($rl in $resultLines) { Add "  $rl" }
        $problems = @($output | Where-Object { $_ -match '^(error|failures:|---- |thread .* panicked)' })
        if ($problems.Count -gt 0) {
            Add "failures:"
            foreach ($p in $problems) { Add "  $p" }
        }
        $results += [pscustomobject]@{ name = $name; rc = $rc; ms = $ms; passed = $passed; failed = $failed }
    }
    elseif ($step.win) {
        # Browser output is long; keep the verdict lines and a short tail, which
        # is what a receipt needs to prove the run happened and how it ended.
        $keep = @($output | Where-Object { $_ -match '(?i)(\bpassed\b|\bfailed\b|exit code|^error|PASS:|FAIL:|skip-classes|repeat:|tests:)' })
        if ($keep.Count -gt 0) {
            Add "result lines:"
            foreach ($o in $keep) { Add "  $o" }
        }
        Add "tail:"
        foreach ($o in ($output | Select-Object -Last 6)) { Add "  $o" }
        $results += [pscustomobject]@{ name = $name; rc = $rc; ms = $ms; passed = $null; failed = $null }
    }
    else {
        if ($output.Count -gt 0) {
            Add "output:"
            foreach ($o in $output) { Add "  $o" }
        }
        $results += [pscustomobject]@{ name = $name; rc = $rc; ms = $ms; passed = $null; failed = $null }
    }
    Add ""
}

$ended = Get-Date
$failedSteps = @($results | Where-Object { $_.rc -ne 0 })

Add "======================"
Add "ended:     $($ended.ToString('yyyy-MM-dd HH:mm:ss zzz'))"
Add ("elapsed:   {0:n1} s" -f ($ended - $started).TotalSeconds)
foreach ($r in $results) {
    $t = if ($null -ne $r.passed) { "  tests passed=$($r.passed) failed=$($r.failed)" } else { "" }
    Add ("step {0,-7} rc={1}{2}" -f $r.name, $r.rc, $t)
}
Add ("verdict:   " + $(if ($failedSteps.Count -eq 0) { "PASS" } else { "FAIL ($($failedSteps.name -join ', '))" }))

$outPath = Join-Path $root $Out
$outDir = Split-Path -Parent $outPath
if (-not (Test-Path $outDir)) { New-Item -ItemType Directory -Force -Path $outDir | Out-Null }
[System.IO.File]::WriteAllText($outPath, ($lines -join "`n") + "`n", (New-Object System.Text.UTF8Encoding($false)))

Write-Host ""
Write-Host "gate receipt: $outPath"
foreach ($r in $results) {
    $t = if ($null -ne $r.passed) { "  ($($r.passed) passed)" } else { "" }
    Write-Host ("  {0,-7} rc={1}{2}" -f $r.name, $r.rc, $t)
}
Write-Host ("  verdict: " + $(if ($failedSteps.Count -eq 0) { "PASS" } else { "FAIL" }))

if ($failedSteps.Count -gt 0) { exit 1 }
exit 0