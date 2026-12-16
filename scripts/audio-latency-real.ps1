# The real mouth-to-ear latency run: markers into Chrome, the native client out
# of the real device, the sink monitor captured and analysed.
#
#   .\scripts\audio-latency-real.ps1 -Label fixed
#   .\scripts\audio-latency-real.ps1 -Label prefix -Client /home/u/openroom-target/release/openroom-desktop.old
#   .\scripts\audio-latency-real.ps1 -Label fixed -Window 120      # a quick run
#
# It starts a real openroomd in WSL (from a generated config, media advertised at
# the WSL eth0 address so Windows Chrome's UDP reaches it), builds the web shell,
# generates the marker WAV (~10 MB per minute of window), and runs the
# Playwright drill `web/e2e/audio-latency.spec.ts`. The drill publishes the
# markers as Chrome's fake microphone, runs the chosen native client as the
# receiver through the real cpal device, captures the sink monitor with parec,
# and writes the analyzer's residual/drift report to docs/perf/raw/.
#
# -Client picks the binary: the acceptance run puts the shipped client on one
# side and the pre-fix client on the other, so the same drill measures both the
# failure and the fix. Nothing here decides PASS: the analyzer prints its own
# verdict and the operator's ear re-test is the acceptance test.
#
# Requirements: Windows Chrome, a WSLg PulseAudio sink (pactl), node, the WSL
# release client built with --features audio-device (scripts/audio-latency-run.sh
# build checks the client and the audio plumbing).

param(
  [string]$Label = "run",
  [int]$Window = 600,
  [string]$Client = "/home/usertiendat/openroom-target/release/openroom-desktop",
  [string]$Markers = "",
  [int]$Port = 8080,
  [string]$Distro = "Ubuntu-24.04",
  # Extra environment for the *client*, as `KEY=VALUE KEY=VALUE`. The sweep sets
  # PULSE_LATENCY_MSEC (the WSLg sink buffer) and OPENROOM_AUDIO_JITTER (the
  # jitter-buffer policy) here; they are passed explicitly rather than relying on
  # WSL->Windows->WSL environment inheritance, which is not reliable.
  [string]$ClientEnv = "",
  [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$web = Join-Path $root "web"
$tmp = Join-Path $env:TEMP "openroom-e2e"
$openroomd = "/home/usertiendat/openroom-target/release/openroomd"
$period = 15
# A whole number of periods, longer than the window so the loop point lands past
# the measurement.
$markerSeconds = [int]([math]::Ceiling(($Window + 60) / $period) * $period)
if (-not $Markers) {
  $Markers = Join-Path $env:TEMP ("zr-markers-{0}s.wav" -f $markerSeconds)
}

function ToWsl([string]$p) {
  $q = $p -replace '\\', '/'
  if ($q -match '^([A-Za-z]):/(.*)$') { $q = "/mnt/" + $Matches[1].ToLower() + "/" + $Matches[2] }
  return $q
}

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

# --- markers -----------------------------------------------------------------

if (-not (Test-Path $Markers)) {
  Write-Host "generating $markerSeconds s of markers -> $Markers"
  $gen = Invoke-Native node.exe @(
    (Join-Path $web "e2e\fixtures\make-markers.mjs"), $Markers, "$markerSeconds", "$period"
  )
  if ($gen.code -ne 0) { throw "marker generation failed" }
}
if (-not (Test-Path $Markers)) { throw "no marker WAV at $Markers" }

# --- server ------------------------------------------------------------------

$wslIp = ((Invoke-Native wsl @("-d", $Distro, "--", "hostname", "-I") -Quiet).out -join " " -split '\s+')[0]
if (-not $wslIp) { throw "no WSL eth0 address from 'wsl -d $Distro -- hostname -I'" }
# The page must come from a *secure origin* or Chrome hides getUserMedia and the
# publisher captures nothing: localhost qualifies, the WSL IP does not. The
# media plane still advertises the WSL eth0 address, which is where Chrome's UDP
# goes. Same split as scripts/e2e.ps1.
$baseUrl = "http://localhost:$Port"
Write-Host "base url: $baseUrl   (media advertised at ${wslIp}:7000)"

New-Item -ItemType Directory -Force -Path $tmp | Out-Null
$cfg = Join-Path $tmp "openroomd.latency.toml"
$log = Join-Path $tmp "openroomd.latency.log"
Set-Content -Path $log -Value "" -Encoding ASCII

# A server left behind by an earlier run answers /healthz just as this run's
# would, so the port is forced free first and the run refuses to continue while
# it is still held -- otherwise the drill measures the wrong process.
$stopOpenroomd = "pkill -f 'openroom[d]' >/dev/null 2>&1; " +
  "for i in `$(seq 1 25); do ss -ltn 2>/dev/null | grep -q ':$Port ' || exit 0; sleep 0.2; done; " +
  "pkill -9 -f 'openroom[d]' >/dev/null 2>&1; sleep 0.5"
Invoke-Native wsl @("-d", $Distro, "--", "bash", "-c", $stopOpenroomd) -Quiet | Out-Null
$held = (Invoke-Native wsl @("-d", $Distro, "--", "bash", "-c", "ss -ltn 2>/dev/null | grep -c ':$Port ' || true") -Quiet).out -join ""
if (($held -replace '\D', '') -ne "0") {
  throw "port $Port is still held inside WSL after stopping openroomd; free it before running"
}

@"
# Generated by scripts/audio-latency-real.ps1 - ephemeral instrument config.
accounts = "memory"

[http]
listen = "0.0.0.0:$Port"
web_dir = "web/dist"
advertise = "${wslIp}:7000"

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
auth_mode = "anonymous"
failed_joins_per_room_per_minute = 0
join_attempts_per_address_per_minute = 0
room_creations_per_minute = 0

[media]
port = 7000
"@ | Set-Content -Path $cfg -Encoding ASCII

if (-not $SkipBuild) {
  Push-Location $web
  try {
    $build = Invoke-Native npm.cmd @("run", "build")
    if ($build.code -ne 0) { throw "web build failed" }
  } finally {
    Pop-Location
  }
}

$launch = "cd $(ToWsl $root) && exec $openroomd $(ToWsl $cfg) >> $(ToWsl $log) 2>&1"
$server = Start-Process wsl -PassThru -WindowStyle Hidden -ArgumentList @("-d", $Distro, "--", "bash", "-lc", $launch)

$up = $false
for ($i = 0; $i -lt 60; $i++) {
  $code = & curl.exe @("-s", "-o", "NUL", "-w", "%{http_code}", "--max-time", "2") "$baseUrl/healthz" 2>$null
  if ($code -eq "200") { $up = $true; break }
  Start-Sleep -Milliseconds 400
}
if (-not $up) {
  Write-Host "openroomd did not answer on $baseUrl/healthz. Log tail:"
  if (Test-Path $log) { Get-Content $log -Tail 20 | ForEach-Object { Write-Host "  $_" } }
  Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
  exit 1
}
# /healthz alone cannot prove *this* run's server answered (any openroomd answers
# it), so the bind line only a successful start prints is the proof.
if (-not (Select-String -Path $log -Pattern "openroomd up \(http \+ ws \+ media\)" -Quiet)) {
  Write-Host "the server answering $baseUrl is not the one this run started. Log tail:"
  Get-Content $log -Tail 20 | ForEach-Object { Write-Host "  $_" }
  Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
  throw "the server answering $baseUrl is not the one this run started"
}
Write-Host "openroomd up (pid $($server.Id), log $log)"

# --- the drill ---------------------------------------------------------------

$env:OPENROOM_BASE_URL = $baseUrl
$env:OPENROOM_IGNORE_HTTPS_ERRORS = "0"
$env:OPENROOM_AUDIO_FILE = $Markers
$env:OPENROOM_LATENCY = "1"
$env:OPENROOM_LATENCY_CLIENT = $Client
$env:OPENROOM_LATENCY_WINDOW = "$Window"
$env:OPENROOM_LATENCY_LABEL = $Label
$env:OPENROOM_WSL_DISTRO = $Distro

# The client-side knobs the sweep varies. Set here (not in the parent shell) so
# the value the run used is in the script that started it; the drill forwards
# them into the client command.
foreach ($pair in ($ClientEnv -split '\s+' | Where-Object { $_ -ne "" })) {
  $kv = $pair -split '=', 2
  if ($kv.Count -eq 2) {
    Set-Item -Path "env:$($kv[0])" -Value $kv[1]
    Write-Host "client env: $($kv[0])=$($kv[1])"
  }
}

Push-Location $web
try {
  $run = Invoke-Native npx.cmd @("playwright", "test", "audio-latency.spec.ts")
  $code = $run.code
} finally {
  Pop-Location
  Invoke-Native wsl @("-d", $Distro, "--", "bash", "-c", "pkill -f 'openroom[d]'") -Quiet | Out-Null
  Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
}

Write-Host ""
Write-Host "audio-latency-real exit code: $code (label $Label, client $Client)"
Write-Host "analysis: $(Join-Path $root "docs\perf\raw")  (audio-latency-$Label-*.txt)"
exit $code
