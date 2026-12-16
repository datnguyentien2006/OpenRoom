# Phase-1 browser gate entry point.
#
# Starts a real openroomd (in WSL2, from a generated config), runs the Playwright
# suite against it in real Chrome with fake media devices, then stops it.
# Every verdict in the suite comes from the pages' own RTP counters.
#
#   .\scripts\e2e.ps1                    # plain HTTP on localhost:8080
#   .\scripts\e2e.ps1 -Tls               # HTTPS on the WSL eth0 address:8443
#   .\scripts\e2e.ps1 -Lan               # plain HTTP on the WSL eth0 address:8080
#                                        #   (proves the Secure cookie IS dropped there)
#   .\scripts\e2e.ps1 -Drill             # rid-switch + PLI drill only
#   .\scripts\e2e.ps1 -Audio             # audio gate only (tone in, energy out)
#   .\scripts\e2e.ps1 -Native            # the NATIVE client publishes; Chrome receives
#                                        #   (opt-in; spawns openroom-desktop in WSL)
#   .\scripts\e2e.ps1 -NativeServer      # serve from the native Windows openroomd.exe on
#                                        #   127.0.0.1 (no WSL NAT hop: HD media)
#   .\scripts\e2e.ps1 -NativeServer -Serve   # same, but for a human to drive
#   .\scripts\e2e.ps1 -Perf              # the opt-in perf probes (audio-latency,
#                                        #   clientload, native-interop); long
#   .\scripts\e2e.ps1 -SendLatency       # hop-by-hop send-path latency table,
#                                        #   native WSLg mic -> SFU -> Chrome
#   .\scripts\e2e.ps1 -Audit             # UI audit: screenshots + axe + render cost
#                                        #   (writes a git-ignored dir unless -UpdateDocs)
#   .\scripts\e2e.ps1 -Parity            # design parity vs docs/ui/prototype
#   .\scripts\e2e.ps1 -Parity -Baseline  # (re)record the parity pixel baseline
#   .\scripts\e2e.ps1 -Tls -Spec tls.spec.ts
#
# Every run writes a Playwright JSON report and hands it to
# scripts/skip-classify.py, which sorts the skips into auth-mode / lan-only /
# env-gated / venue-missing. A venue-missing skip fails the run unless
# -AllowSkippedBrowser is given (recorded in the output).
#
# The drill runs the shipped defaults, rank tick included: a host-forced layer
# is pinned, so the 5 s policy tick must not undo it (the drill asserts that).

param(
  [switch]$Tls,
  [switch]$Lan,
  [switch]$Drill,
  [switch]$Audio,
  [switch]$Native,
  # Serve from the native Windows `openroomd.exe` instead of WSL. The WSL2 NAT hop
  # caps a publisher's estimate at ~114 kbps (`docs/perf/raw/bwe-native-ab-2026-11-29.txt`),
  # which blurs the gallery and the Stage on every client; loopback has no hop.
  # Requires `.\scripts\build-native-openroomd.ps1` (builds the MSVC release openroomd
  # and proves its embedded SHA is HEAD's; `binary-sha.sh` cannot see this exe).
  [switch]$NativeServer,
  # The interface address the native venue's SDP answer advertises first. Needed
  # on a host whose only non-loopback adapters are `vEthernet*` (WSL/Hyper-V):
  # auto-detection refuses rather than advertise loopback-only, because that
  # answer leaves every Chrome client `Checking -> Disconnected`.
  [string]$AdvertiseIp,
  [switch]$Perf,
  [switch]$SendLatency,
  [switch]$Audit,
  [switch]$Parity,
  [switch]$Baseline,
  [switch]$Serve,
  # Write the audit/parity artefacts back into the tracked docs/ui/. Without it
  # they go to a git-ignored directory, so a gate receipt's HEAD is the pushed
  # HEAD. A deliberate documentation update passes this.
  [switch]$UpdateDocs,
  # Downgrade a venue-missing skip from a failure to a recorded warning. The
  # only switch that lets a skip through the classifier.
  [switch]$AllowSkippedBrowser,
  # Negative control for the skip classifier: name a spec that did NOT run and
  # the classifier must report (and fail on) a venue-missing skip. A gate-level
  # proof that the classifier is not a rubber stamp.
  [string]$InjectVenueSkip = "",
  [string[]]$Spec = @(),
  [string]$AuthMode = "",
  [int]$Repeat = 0,
  [int]$Port = 0,
  [string]$Distro = "Ubuntu-24.04"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$web = Join-Path $root "web"
$tmp = Join-Path $env:TEMP "openroom-e2e"
$openroomd = "/home/usertiendat/openroom-target/release/openroomd"

function ToWsl([string]$p) {
  $q = $p -replace '\\', '/'
  if ($q -match '^([A-Za-z]):/(.*)$') { $q = "/mnt/" + $Matches[1].ToLower() + "/" + $Matches[2] }
  return $q
}

# Native tools (npm, npx, wsl) write progress to stderr; with
# $ErrorActionPreference = "Stop" PowerShell 5.1 turns that into a terminating
# error. Run them with the preference relaxed and judge by exit code instead.
function Invoke-Native([string]$exe, [string[]]$argv, [switch]$Quiet) {
  $prev = $ErrorActionPreference
  $ErrorActionPreference = "Continue"
  try {
    $lines = & $exe @argv 2>&1
    $code = $LASTEXITCODE
  } finally {
    $ErrorActionPreference = $prev
  }
  if (-not $Quiet) { $lines | ForEach-Object { Write-Host "  $_" } }
  return [pscustomobject]@{ code = $code; out = $lines }
}

if ($Tls -and $Lan) { throw "-Tls and -Lan are mutually exclusive" }
# The TLS and LAN gates exist to exercise the WSL venue (the Secure cookie is
# dropped on a non-loopback origin, which is the point of the LAN run), and the
# native client gate spawns a WSL `openroom-desktop` that cannot reach a Windows
# loopback server under NAT. Both are refused here rather than silently testing
# something else.
if ($NativeServer -and ($Tls -or $Lan)) { throw "-NativeServer serves plain HTTP on 127.0.0.1; it is incompatible with -Tls/-Lan" }
if ($NativeServer -and $Native) { throw "-NativeServer and -Native are different venues (a Windows server vs a WSL client); run them separately" }
if ($AdvertiseIp -and -not $NativeServer) { throw "-AdvertiseIp names the native venue's advertised interface; it needs -NativeServer" }
# Recording a parity baseline is a deliberate documentation update: the baseline
# is a tracked input, so a `-Baseline` run must write the tracked tree, not the
# ignored one.
if ($Baseline) { $UpdateDocs = $true }
if (-not $Port) { $Port = if ($Tls) { 8443 } else { 8080 } }
$scheme = if ($Tls) { "https" } else { "http" }

# --- prerequisites -----------------------------------------------------------

# The native venue is a Windows server: the browser reaches it with no vEthernet
# hop, which is the whole point of the mode. The answer must still name a real
# interface address: an answer listing only 127.0.0.1 left every Chrome client
# `Checking -> Disconnected` (its local candidate is a real interface, and it
# forms no usable pair against a loopback-only remote). List the host's LAN
# address first and loopback second, exactly the iter-7 native config that
# reached ICE `Completed`.
$mediaIp = "127.0.0.1"
$advertiseToml = "`"127.0.0.1:7000`""
if ($NativeServer) {
  $hostName = "localhost"
  $lanIp = if ($AdvertiseIp) {
    $AdvertiseIp
  } else {
    (Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue |
      Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' -and $_.InterfaceAlias -notlike 'vEthernet*' } |
      Select-Object -First 1 -ExpandProperty IPAddress)
  }
  if (-not $lanIp) {
    throw "-NativeServer found no LAN IPv4 address to advertise; pass -AdvertiseIp <addr> (a loopback-only answer leaves every Chrome client Checking -> Disconnected)"
  }
  $advertiseToml = "[`"${lanIp}:7000`", `"127.0.0.1:7000`"]"
  $mediaIp = "${lanIp}, 127.0.0.1"
  Write-Host "server: native Windows openroomd.exe (no WSL NAT hop)"
} else {
  $wslIp = ((Invoke-Native wsl @("-d", $Distro, "--", "hostname", "-I") -Quiet).out -join " " -split '\s+')[0]
  if (-not $wslIp) { throw "no WSL eth0 address from 'wsl -d $Distro -- hostname -I'" }
  $mediaIp = $wslIp
  $advertiseToml = "`"${wslIp}:7000`""
  $hostName = if ($Tls -or $Lan) { $wslIp } else { "localhost" }
}
$baseUrl = "${scheme}://${hostName}:$Port"
Write-Host "base url: $baseUrl   (media advertised at ${mediaIp}:7000)"

# A host candidate only works if a reply sent *to* it reaches the browser. Under
# mirrored networking without `hostAddressLoopback`, WSL treats the host's own LAN
# address as local (`ip route get <lan>` answers `local ... dev lo`), so the SFU's
# STUN replies loop back inside WSL: the browser's checks go unanswered, ICE sits
# in Checking, the publisher encodes no frames, and every media spec times out a
# minute later with a message that points at the wrong layer.
#
# This check is meaningful *only* under mirrored networking, and the answer it
# tests for is not by itself a fault: in NAT (the shipped default, and the mode
# after `lan-revert`) the WSL eth0 address is an address of WSL itself, so
# `ip route get $wslIp` answers `local ... dev lo` too - yet a browser on this
# host still reaches it over the vEthernet pair and media connects. Firing here in
# NAT mode would reject a working venue, which is exactly what happened. So read
# the mode first (`wslinfo --networking-mode`; if the tool is absent the check is
# skipped, restoring the pre-LAN behaviour) and assert only when mirrored.
$netMode = ""
if (-not $NativeServer) {
$netMode = ((Invoke-Native wsl @("-d", $Distro, "--", "wslinfo", "--networking-mode") -Quiet).out -join " ").Trim()
if ($netMode -eq "mirrored") {
  $route = (Invoke-Native wsl @("-d", $Distro, "--", "ip", "route", "get", $wslIp) -Quiet).out
  if ($route -match '^\s*local\s') {
    throw ("WSL is in mirrored networking and the host address $wslIp routes to WSL's own " +
      "loopback (`ip route get $wslIp` -> '$($route -join ' ')'), so SFU replies to a browser " +
      "on this machine never leave WSL and no media can connect. Add " +
      "hostAddressLoopback=true under [experimental] in $env:USERPROFILE\.wslconfig " +
      "(scripts/lan-setup.ps1 does it), then run 'wsl --shutdown'.")
  }
}
Write-Host "wsl networking mode: $netMode"
}

$cert = $null
if ($Tls) {
  $dir = Join-Path $env:LOCALAPPDATA "mkcert\openroom"
  $cert = Join-Path $dir "dev.pem"
  $key = Join-Path $dir "dev-key.pem"
  if (-not (Test-Path $cert) -or -not (Test-Path $key)) {
    throw "missing dev certificate. Create it outside the repo first:`n" +
      "  mkcert -cert-file `"$cert`" -key-file `"$key`" $wslIp localhost 127.0.0.1 ::1"
  }
}

New-Item -ItemType Directory -Force -Path $tmp | Out-Null
$cfg = Join-Path $tmp "openroomd.e2e.toml"
$log = Join-Path $tmp "openroomd.e2e.log"

# A server left behind by an interrupted run keeps the port and answers
# /healthz, so the gate would happily test the wrong binary in the wrong auth
# mode. Stop it first and refuse to continue while the port is still held.
if ($NativeServer) {
  # A native openroomd left behind by an interrupted run keeps the port and answers
  # /healthz, so the gate would test the wrong binary in the wrong auth mode.
  # Stop it first and refuse to continue while the port is still held.
  Get-Process openroomd -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 500
  $held = (Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue | Measure-Object).Count
  if ($held -gt 0) { throw "port $Port is still held on Windows after stopping openroomd; free it before running the gate" }
} else {
  # The [o] bracket keeps pkill from matching this script's own command line.
  $stopOpenroomd = "pkill -f 'openroom[d]' >/dev/null 2>&1; " +
    "for i in `$(seq 1 25); do ss -ltn 2>/dev/null | grep -q ':$Port ' || exit 0; sleep 0.2; done; " +
    "pkill -9 -f 'openroom[d]' >/dev/null 2>&1; sleep 0.3"
  Invoke-Native wsl @("-d", $Distro, "--", "bash", "-c", $stopOpenroomd) -Quiet | Out-Null
  $stillHeld = (Invoke-Native wsl @("-d", $Distro, "--", "bash", "-c", "ss -ltn 2>/dev/null | grep -c ':$Port ' || true") -Quiet).out -join ""
  if (($stillHeld -replace '\D', '') -ne "0" -and $stillHeld.Trim() -ne "") {
    throw "port $Port is still held inside WSL after stopping openroomd; free it before running the gate"
  }
}
Set-Content -Path $log -Value "" -Encoding ASCII
$cfgWsl = ToWsl $cfg
$logWsl = ToWsl $log

# --- generated config (no secrets in the repo) --------------------------------

$tlsSection = if ($Tls) {
  "`n[tls]`ncert = `"$(ToWsl $cert)`"`nkey = `"$(ToWsl $key)`"`n"
} else { "" }

$rankLine = ""

# The TLS/LAN gates measure the account session cookie (`Secure`, dropped on
# plain http). That surface only exists in accounts mode, so those two runs boot
# it; every other run is the product: anonymous.
#
# `-AuthMode` overrides this. It exists because `tls.spec.ts` has two tests with
# contradictory needs in one file: the cookie proof needs accounts mode, and the
# anonymous-flow proof (secure context, getUserMedia, wss) needs the shipped
# anonymous default. One server is one mode, so the anonymous half is run as
# `-Tls -AuthMode anonymous -Spec tls.spec.ts`.
if ($AuthMode -and $AuthMode -notin @("anonymous", "accounts")) {
  throw "-AuthMode must be 'anonymous' or 'accounts', got '$AuthMode'"
}
$authMode = if ($AuthMode) { $AuthMode } elseif ($Tls -or $Lan) { "accounts" } else { "anonymous" }

@"
# Generated by scripts/e2e.ps1 - ephemeral dev config, not a deployment file.
accounts = "memory"

[http]
listen = "0.0.0.0:$Port"
web_dir = "web/dist"
advertise = ${advertiseToml}

[auth]
session_ttl_secs = 108000
password_min_len = 8
password_max_len = 128
user_id_min_len = 3
user_id_max_len = 32

[entitlements]
default_plan = "free"
grants = {}

[[entitlements.plans]]
id = "free"
max_room_participants = 25
max_live_rooms_per_user = 2
max_meeting_duration_secs = 108000

[meetings]
tick_period_secs = 5
expiry_warning_secs = 600
rooms = "memory"
auth_mode = "$authMode"
# The browser suite repeats the same rooms and joins from one address inside a
# single server process, so the per-address windows are turned off here. This is
# configuration, not a code bypass: a deployment keeps the shipped defaults.
failed_joins_per_room_per_minute = 0
join_attempts_per_address_per_minute = 0
room_creations_per_minute = 0

[media]
port = 7000
$rankLine
$tlsSection
"@ | Set-Content -Path $cfg -Encoding ASCII

Write-Host "config: $cfg"

# --- web assets --------------------------------------------------------------

Push-Location $web
try {
  $build = Invoke-Native npm.cmd @("run", "build")
  if ($build.code -ne 0) { throw "web build failed" }
} finally {
  Pop-Location
}

# --- openroomd -------------------------------------------------------------------

if ($NativeServer) {
  # Media on 127.0.0.1: no vEthernet hop, so a publisher's estimate is not pinned
  # at the WSL2 NAT floor. The binary is the MSVC release build, which is the one
  # the client's loopback tests and the operator's manual test also run.
  $nativeOpenroomd = Join-Path $root "target\x86_64-pc-windows-msvc\release\openroomd.exe"
  if (-not (Test-Path $nativeOpenroomd)) {
    throw ("missing $nativeOpenroomd - build it first:`n" +
      "  .\scripts\build-native-openroomd.ps1")
  }
  # Prove the exe is HEAD's before booting it. `scripts/binary-sha.sh` checks the
  # WSL release binaries, which is what every other browser step boots; this
  # Windows exe is not under `$HOME`, so a stale build would otherwise be what
  # the venue measures. `openroomd --version` prints the SHA its build.rs stamped.
  $headSha = (& git -C $root rev-parse HEAD).Trim()
  $verLine = (& $nativeOpenroomd --version 2>&1 | Select-Object -First 1)
  $shaMatch = [regex]::Match("$verLine", '\(git ([0-9a-fA-F]{7,40})\)')
  if (-not $shaMatch.Success) {
    throw "the native openroomd at $nativeOpenroomd reports no git SHA ($verLine); rebuild with .\scripts\build-native-openroomd.ps1"
  }
  if ($shaMatch.Groups[1].Value -ne $headSha) {
    throw "the native openroomd at $nativeOpenroomd was built from $($shaMatch.Groups[1].Value), HEAD is $headSha; rebuild with .\scripts\build-native-openroomd.ps1"
  }
  Write-Host "native openroomd: $verLine"
  if (-not $env:RUST_LOG) { $env:RUST_LOG = "info" }
  Write-Host "openroomd binary: $nativeOpenroomd"
  $server = Start-Process -FilePath $nativeOpenroomd -ArgumentList @($cfg) -WorkingDirectory $root `
    -PassThru -WindowStyle Hidden -RedirectStandardOutput $log -RedirectStandardError "$log.err"
} else {
  # The [o] bracket keeps pkill from matching this script's own command line.
  $launch = "cd $(ToWsl $root) && exec $openroomd $cfgWsl >> $logWsl 2>&1"
  $server = Start-Process wsl -PassThru -WindowStyle Hidden -ArgumentList @("-d", $Distro, "--", "bash", "-lc", $launch)
}

$curl = @("-s", "-o", "NUL", "-w", "%{http_code}", "--max-time", "2")
if ($Tls) { $curl += "-k" }
$up = $false
for ($i = 0; $i -lt 60; $i++) {
  $code = & curl.exe @curl "$baseUrl/healthz" 2>$null
  if ($code -eq "200") { $up = $true; break }
  Start-Sleep -Milliseconds 400
}
if (-not $up) {
  Write-Host "openroomd did not answer on $baseUrl/healthz. Log tail:"
  if (Test-Path $log) { Get-Content $log -Tail 20 | ForEach-Object { Write-Host "  $_" } }
  Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
  exit 1
}
# The health answer must come from the process this run started. A foreign
# server cannot be ruled out by /healthz alone (any openroomd answers it), so the
# log line that only a successful bind prints is the proof.
if (-not (Select-String -Path $log -Pattern "openroomd up \(http \+ ws \+ media\)" -Quiet)) {
  Write-Host "openroomd did not bind its own port. Log tail:"
  Get-Content $log -Tail 20 | ForEach-Object { Write-Host "  $_" }
  Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
  throw "the server answering $baseUrl is not the one this run started"
}
Write-Host "openroomd up (pid $($server.Id), log $log)"

# --- manual serving mode -----------------------------------------------------
# Same config, same binary, no tests: for the human checklist in
# docs/phase1-manual-checklist.md. Ctrl+C stops openroomd.
if ($Serve) {
  Write-Host ""
  Write-Host "serving $baseUrl - open it in Chrome. Ctrl+C to stop."
  try {
    while ($true) { Start-Sleep -Seconds 60 }
  } finally {
    if ($NativeServer) { Get-Process openroomd -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue }
    else { Invoke-Native wsl @("-d", $Distro, "--", "bash", "-c", "pkill -f 'openroom[d]'") -Quiet | Out-Null }
    Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
  }
  exit 0
}

# --- suite -------------------------------------------------------------------

$env:OPENROOM_BASE_URL = $baseUrl
# The audit and parity harnesses write reports and screenshots under docs/ui/.
# By default the gate redirects them into a git-ignored directory so a `-Full`
# receipt's HEAD is the pushed HEAD and the tree it names is clean; `-UpdateDocs`
# is the deliberate opt-in that writes the tracked files.
if ($UpdateDocs) {
  Remove-Item Env:\OPENROOM_UI_OUT -ErrorAction SilentlyContinue
  Write-Host "docs: writing audit/parity artefacts into the tracked docs/ui/ (-UpdateDocs)"
} else {
  $env:OPENROOM_UI_OUT = ".ui-out"
}
$env:OPENROOM_IGNORE_HTTPS_ERRORS = "0"
# Known 440 Hz tone as the fake microphone's input (web/e2e/fixtures/tone.wav,
# regenerated by fixtures/make-tone.mjs). The audio gate measures the receiver's
# decoded energy, so the signal has to be deterministic.
$tone = Join-Path $web "e2e\fixtures\tone.wav"
if (-not (Test-Path $tone)) {
  throw "missing $tone - run: node web/e2e/fixtures/make-tone.mjs"
}
$env:OPENROOM_AUDIO_FILE = $tone
if ($Tls) {
  $spki = ((Invoke-Native wsl @("-d", $Distro, "--", "bash", "$(ToWsl $root)/scripts/spki.sh", (ToWsl $cert)) -Quiet).out -join "").Trim()
  if (-not $spki) { throw "could not compute the certificate SPKI hash" }
  $env:OPENROOM_CHROME_SPKI = $spki
  Write-Host "chrome trusts the dev cert by SPKI: $spki"
}

$tests = @("playwright", "test")
if ($Drill -and $Spec.Count -eq 0) { $Spec = @("ridswitch.spec.ts") }
if ($Audio -and $Spec.Count -eq 0) { $Spec = @("audio.spec.ts") }
# The native smoke gate: the Rust client publishes through the SFU and this
# Chrome reads the receiver's own getStats. Opt-in because it spawns the WSL
# desktop binary; the spec skips itself without OPENROOM_NATIVE_PUBLISH.
if ($Native) {
  $env:OPENROOM_NATIVE_PUBLISH = "1"
  # The release `openroom-desktop` this gate boots must be HEAD's: a warm target dir
  # can hold one from an older commit, and "the native gate passed" would then
  # describe code that was never committed. Prove it before spawning anything.
  $shaCheck = Invoke-Native wsl @("-d", $Distro, "--", "bash", (ToWsl (Join-Path $root "scripts/binary-sha.sh")))
  if ($shaCheck.code -ne 0) {
    throw "the release binaries are not HEAD's; rebuild with .\scripts\gate.ps1 -Full"
  }
  if ($Spec.Count -eq 0) { $Spec = @("native-publish.spec.ts") }
  # A local speech WAV, if the operator set one, rides the same path as the
  # tone. It is never committed; the spec skips the speech half without it.
  Write-Host "native gate: publishing from $Distro (tone$(if ($env:OPENROOM_SPEECH_WAV) { ' + speech' }))"
}
# The send-path latency harness: the real WSLg microphone, published from the
# native client through the SFU, with each hop timed on the side that owns it.
# Opt-in because it boots the release `openroom-desktop` and runs ~90 s per run;
# its spec self-skips without OPENROOM_SEND_LATENCY.
if ($SendLatency) {
  $env:OPENROOM_SEND_LATENCY = "1"
  if ($env:OPENROOM_CLIENT_OS -eq "native") {
    # The publisher is the Windows MSVC exe, not the WSL `openroom-desktop` that
    # binary-sha.sh checks, so prove *this* exe's HEAD and microphone feature: a
    # stale Windows build must not measure the code and claim it passed. The WSL
    # openroomd (the SFU) is still HEAD-checked below.
    $exe = if ($env:OPENROOM_DESKTOP_EXE) { $env:OPENROOM_DESKTOP_EXE } else {
      Join-Path $root "target\x86_64-pc-windows-msvc\release\openroom-desktop.exe"
    }
    if (-not (Test-Path $exe)) {
      throw ("no native client at $exe; build it with:`n" +
        "  cargo build --release -p openroom-desktop --features audio-device,camera-mf,screen-wgc --target x86_64-pc-windows-msvc")
    }
    $headSha = ((Invoke-Native git @("-C", $root, "rev-parse", "HEAD") -Quiet).out -join "").Trim()
    if (-not $headSha) { throw "could not read HEAD with 'git -C $root rev-parse HEAD'" }
    $ver = Invoke-Native $exe @("--version") -Quiet
    $verLine = ($ver.out -join " ").Trim()
    if ($ver.code -ne 0) { throw "the native client $exe did not report a version (exit $($ver.code)): $verLine" }
    $m = [regex]::Match($verLine, '\(git ([0-9a-fA-F]{7,40})\)')
    if (-not $m.Success) { throw "the native client reports no git SHA: $verLine" }
    if ($m.Groups[1].Value -ne $headSha) {
      throw "the native client was built from $($m.Groups[1].Value), HEAD is $headSha; rebuild it"
    }
    if ($verLine -notmatch '\[audio: audio-device,') {
      throw "the native client was built without --features audio-device: the real microphone is absent"
    }
    Write-Host "native client: $verLine"
    $shaCheck = Invoke-Native wsl @("-d", $Distro, "--", "bash", (ToWsl (Join-Path $root "scripts/binary-sha.sh")), "openroomd")
    if ($shaCheck.code -ne 0) { throw "the release openroomd is not HEAD's; rebuild with .\scripts\gate.ps1 -Full" }
  } else {
    # It boots the release WSL `openroom-desktop` as the publisher, so the same HEAD
    # proof the -Native gate makes applies: a stale binary must not measure the code.
    $shaCheck = Invoke-Native wsl @("-d", $Distro, "--", "bash", (ToWsl (Join-Path $root "scripts/binary-sha.sh")))
    if ($shaCheck.code -ne 0) {
      throw "the release binaries are not HEAD's; rebuild with .\scripts\gate.ps1 -Full"
    }
  }
  if ($Spec.Count -eq 0) { $Spec = @("send-latency.spec.ts") }
  if ($env:OPENROOM_CLIENT_OS -eq "native") {
    Write-Host "send-latency: publishing from the native Windows client ($exe)"
  } else {
    Write-Host "send-latency: publishing the real WSLg microphone from $Distro"
  }
}
# The perf probes are their own tier: they are slow (two of them are 10-minute
# audits) and their specs self-skip without their opt-in env, so they run here
# and nowhere else. This is the fourth skip class the classifier allows.
if ($Perf) {
  $env:OPENROOM_LATENCY = "1"; $env:OPENROOM_CLIENTLOAD = "1"; $env:OPENROOM_INTEROP = "1"
  if ($Spec.Count -eq 0) { $Spec = @("audio-latency.spec.ts", "clientload.spec.ts", "native-interop.spec.ts") }
  Write-Host "perf tier: $($Spec -join ', ') (long: the client-load and latency audits)"
}
# The TLS and LAN gates are about the *account session cookie*, which exists only
# in accounts mode (the mode those two flags boot). The rest of the suite is the
# anonymous product, so running all of it against an accounts deployment is not
# the gate — it fails every anonymous spec by construction. Each flag therefore
# defaults to its own spec, exactly as -Drill and -Audio do.
if ($Tls -and $Spec.Count -eq 0) { $Spec = @("tls.spec.ts") }
if ($Lan -and $Spec.Count -eq 0) { $Spec = @("http-cookie.spec.ts") }
# The audit is a separate config: it writes the screenshots, the manifest and
# docs/ui/index.md rather than asserting a gate verdict.
if ($Audit -and $Spec.Count -eq 0) { $Spec = @("--config", "playwright.audit.config.ts") }
# Parity is its own config too: it compares the shell against the prototypes and
# writes docs/ui/parity.md plus the raw captures, rather than asserting behaviour.
if ($Parity -and $Spec.Count -eq 0) { $Spec = @("--config", "playwright.parity.config.ts") }
if ($Baseline) { $env:OPENROOM_PARITY_BASELINE = "write" }
$tests += $Spec
if ($Repeat -gt 0) { $tests += @("--repeat-each", "$Repeat") }
# A machine-readable report beside the human one, so the skip classifier judges
# the same run the terminal showed.
$report = Join-Path $tmp "pw-report.json"
Remove-Item $report -Force -ErrorAction SilentlyContinue
$env:PLAYWRIGHT_JSON_OUTPUT_NAME = $report
$tests += @("--reporter", "list", "--reporter", "json")
Push-Location $web
try {
  $run = Invoke-Native npx.cmd $tests
  $code = $run.code
} finally {
  Pop-Location
  if ($NativeServer) { Get-Process openroomd -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue }
  else { Invoke-Native wsl @("-d", $Distro, "--", "bash", "-c", "pkill -f 'openroom[d]'") -Quiet | Out-Null }
  Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
}

# --- repeat accounting -------------------------------------------------------
# `-Repeat N` becomes Playwright's `--repeat-each N`, and the JSON reporter
# emits one `specs[]` entry *per execution*: the repeats are separate entries
# with distinct ids and identical titles, and each spec's single `tests[]` entry
# carries that execution's status. So the report's spec count is already
# (distinct test functions) x N, and multiplying it by N again double-counts —
# which is exactly the MISMATCH this line first reported on a correct run. This
# reads (distinct titles) x N and cross-checks the report's own `repeatEach`, so
# a dropped `--repeat-each` (report says 1, fewer executions) shows up as
# MISMATCH and fails the run instead of hiding in the passed count.
if ($Repeat -gt 0 -and (Test-Path $report)) {
  try {
    $rpt = Get-Content $report -Raw | ConvertFrom-Json
    $script:tot = 0; $script:pass = 0; $script:skip = 0; $script:fail = 0
    $script:titles = [System.Collections.Generic.HashSet[string]]::new()
    function Walk-Report($suites) {
      foreach ($s in $suites) {
        foreach ($sp in $s.specs) {
          [void]$script:titles.Add($sp.title)
          foreach ($t in $sp.tests) {
            $script:tot++
            switch ($t.status) {
              "expected" { $script:pass++ }
              "skipped"  { $script:skip++ }
              default    { $script:fail++ }
            }
          }
        }
        if ($s.suites) { Walk-Report $s.suites }
      }
    }
    Walk-Report $rpt.suites
    $reportRepeat = 1
    if ($rpt.config.projects -and $rpt.config.projects[0].repeatEach) {
      $reportRepeat = [int]$rpt.config.projects[0].repeatEach
    }
    $distinct = $script:titles.Count
    $expect = $distinct * $Repeat
    $verdict = if ($script:tot -eq $expect -and $reportRepeat -eq $Repeat) { "OK" } else { "MISMATCH" }
    Write-Host ("repeat:    -Repeat {0} (--repeat-each {0}, report says {1}) -> {2} distinct test(s) x {0} = {3} runs expected; report holds {4} [{5}]" -f $Repeat, $reportRepeat, $distinct, $expect, $script:tot, $verdict)
    Write-Host ("tests:     total={0} passed={1} failed={2} skipped={3}  ({4} per repeat)" -f $script:tot, $script:pass, $script:fail, $script:skip, ($script:tot / [Math]::Max($Repeat, 1)))
    # A flattened `--repeat-each` must not pass as a bare count: it fails the run.
    if ($verdict -ne "OK" -and $code -eq 0) { $code = 1 }
  } catch {
    Write-Host "repeat:    -Repeat $Repeat, but the JSON report could not be parsed: $_"
  }
}

# Classify the skips. A venue-missing skip (a spec that should have run and did
# not) fails the run; -AllowSkippedBrowser is the recorded override.
if (Test-Path $report) {
  $classify = "python3 $(ToWsl $root)/scripts/skip-classify.py '$(ToWsl $report)'"
  if ($AllowSkippedBrowser) { $classify += " --allow-skipped" }
  if ($InjectVenueSkip) { $classify += " --inject-venue '$InjectVenueSkip'" }
  Write-Host ""
  $cls = Invoke-Native wsl @("-d", $Distro, "--", "bash", "-lc", $classify)
  if ($code -eq 0 -and $cls.code -ne 0) { $code = $cls.code }
} else {
  Write-Host "no Playwright JSON report at $report; the skip classifier did not run"
  if ($code -eq 0) { $code = 1 }
}

Write-Host ""
Write-Host "e2e exit code: $code"
exit $code
