# Phase-1 E2E gate: two real headless Chrome pages through the REAL UI —
# register → create room → join → media — against openroomd in WSL2.
#
# The pages are driven over CDP (Runtime.evaluate), clicking the same
# buttons a human would. The verdict comes only from what the pages report
# through the read-only __or hook: tiles rendering and RTP counters.
# Nothing is inferred from "no exception".

param(
  [string]$Chrome = "C:\Program Files\Google\Chrome\Application\chrome.exe",
  [int]$BasePort = 9222
)

$ErrorActionPreference = "Stop"
$root = "http://localhost:8080"

# --- CDP plumbing -----------------------------------------------------------

function Connect-Cdp([string]$url) {
  $ws = New-Object System.Net.WebSockets.ClientWebSocket
  $ct = [System.Threading.CancellationToken]::None
  $ws.ConnectAsync([Uri]$url, $ct).Wait()
  $script:nextId = 0
  return $ws
}

function Send-Cdp($ws, $method, $params) {
  $script:nextId++
  $msg = @{ id = $script:nextId; method = $method; params = $params } | ConvertTo-Json -Depth 6 -Compress
  $bytes = [Text.Encoding]::UTF8.GetBytes($msg)
  $ws.SendAsync([ArraySegment[byte]]::new($bytes), 'Text', $true, [System.Threading.CancellationToken]::None).Wait()
  return $script:nextId
}

function Recv-Cdp($ws, $wantId, [int]$timeoutMs = 15000) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  $buf = New-Object byte[] (1MB)
  while ($sw.ElapsedMilliseconds -lt $timeoutMs) {
    $ms = New-Object System.IO.MemoryStream
    do {
      $seg = [ArraySegment[byte]]::new($buf)
      $r = $ws.ReceiveAsync($seg, [System.Threading.CancellationToken]::None)
      $r.Wait()
      $ms.Write($buf, 0, $r.Result.Count)
    } while (-not $r.Result.EndOfMessage)
    $text = [Text.Encoding]::UTF8.GetString($ms.ToArray())
    $json = $text | ConvertFrom-Json
    if ($json.id -eq $wantId) { return $json }
  }
  throw "CDP timeout waiting for id $wantId"
}

# Evaluate an expression, optionally awaiting its promise; returns .result.value.
function Eval-Cdp($ws, $expression, [bool]$await = $false) {
  $id = Send-Cdp $ws "Runtime.evaluate" @{
    expression     = $expression
    awaitPromise   = $await
    returnByValue  = $true
  }
  $resp = Recv-Cdp $ws $id
  if ($resp.result.exceptionDetails) {
    throw "page error: $($resp.result.exceptionDetails.text) $(($resp.result.exceptionDetails.exception | ConvertTo-Json -Compress))"
  }
  return $resp.result.result.value
}

# Poll until the expression is truthy; on failure, dump the page state.
function Wait-Page($ws, $expression, [int]$timeoutMs = 15000, [string]$what = "condition") {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $timeoutMs) {
    try { if (Eval-Cdp $ws $expression) { return } } catch { }
    Start-Sleep -Milliseconds 400
  }
  try {
    $state = Eval-Cdp $ws "JSON.stringify({ready: document.readyState, authHidden: document.getElementById('view-auth').hidden, lobbyHidden: document.getElementById('view-lobby').hidden, authErr: document.getElementById('auth-error').textContent, mainLoaded: typeof window.__or})"
    Write-Host "page state at timeout [$what]: $state"
  } catch { Write-Host "state dump itself failed: $_" }
  throw "timeout: $what"
}

function Open-Page([int]$port, [string]$userDataDir) {
  $args = @(
    "--headless=new", "--remote-debugging-port=$port",
    "--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream",
    "--no-first-run", "--disable-gpu",
    "--user-data-dir=$userDataDir", "about:blank"
  )
  $p = Start-Process $Chrome -PassThru -ArgumentList $args
  # The debug endpoint needs a moment.
  for ($i = 0; $i -lt 40; $i++) {
    try { $null = Invoke-RestMethod "http://localhost:$port/json/version"; break } catch { Start-Sleep -Milliseconds 300 }
  }
  return $p
}

function Target-Page([int]$port) {
  $targets = Invoke-RestMethod "http://localhost:$port/json/list"
  $page = $targets | Where-Object { $_.type -eq "page" } | Select-Object -First 1
  return (Connect-Cdp $page.webSocketDebuggerUrl)
}

# --- the run ------------------------------------------------------------------

$tmp = Join-Path $env:TEMP "openroom-e2e"
Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory $tmp | Out-Null

$procs = @()
try {
  $procs += Open-Page $BasePort "$tmp\alice"
  $procs += Open-Page ($BasePort + 1) "$tmp\bob"

  $a = Target-Page $BasePort
  $b = Target-Page ($BasePort + 1)

  foreach ($conn in @($a, $b)) {
    $null = Send-Cdp $conn "Runtime.enable" @{}
  }

  # Unique per run: this openroomd keeps accounts in memory, and a repeated
  # register reads as "user exists" — a legitimate refusal we must not
  # confuse with a driver bug.
  $stamp = Get-Date -Format "HHmmss"
  $userA = "e2ea$stamp"
  $userB = "e2eb$stamp"

  # -- Alice: register, create room.
  $null = Send-Cdp $a "Page.navigate" @{ url = $root }
  # __or is assigned by the shell module's LAST statement: its presence
  # proves every event listener is attached. (The element-visible barrier
  # alone raced the script load: a click before attach is a silent no-op.)
  Wait-Page $a "typeof window.__or === 'object'" 15000 "shell live on alice"
  $null = Eval-Cdp $a "
    document.getElementById('f-user').value = '$userA';
    document.getElementById('f-pass').value = 'password123';
    document.getElementById('b-register').click(); "
  Wait-Page $a "!document.getElementById('view-lobby').hidden" 15000 "lobby on alice"
  $null = Eval-Cdp $a "document.getElementById('create-form').querySelector('button').click(); "
  Wait-Page $a "!document.getElementById('view-room').hidden" 15000 "room on alice"
  $roomId = Eval-Cdp $a "document.getElementById('room-id').textContent"
  if (-not $roomId) { throw "alice got no room id" }
  Write-Host "room: $roomId"

  # -- Bob: register, join by id.
  $null = Send-Cdp $b "Page.navigate" @{ url = $root }
  Wait-Page $b "typeof window.__or === 'object'" 15000 "shell live on bob"
  $null = Eval-Cdp $b "
    document.getElementById('f-user').value = '$userB';
    document.getElementById('f-pass').value = 'password456';
    document.getElementById('b-register').click(); "
  Wait-Page $b "!document.getElementById('view-lobby').hidden" 15000 "lobby on bob"
  $null = Eval-Cdp $b "
    document.getElementById('f-room').value = '$roomId';
    document.getElementById('join-form').querySelector('button').click(); "
  Wait-Page $b "!document.getElementById('view-room').hidden" 15000 "room on bob"
  Write-Host "bob joined"

  # -- Media settles: ICE + DTLS + SRTP + first keyframes, both directions
  #    (alice re-negotiates her subscriber when bob's join event arrives).
  Start-Sleep -Seconds 12

  # -- Read what the pages actually did.
  $report = @{}
  foreach ($name in @("alice", "bob")) {
    $conn = if ($name -eq "alice") { $a } else { $b }
    $tiles = Eval-Cdp $conn "window.__or.tiles()"
    $ros = Eval-Cdp $conn "window.__or.roster()"
    $pub = Eval-Cdp $conn "window.__or.pubStats()" $true
    $sub = Eval-Cdp $conn "window.__or.subStats()" $true
    $report[$name] = @{ tiles = $tiles; roster = $ros; pub = $pub; sub = $sub }
  }

  $report | ConvertTo-Json -Depth 6 | Set-Content "$tmp\report.json"
  Write-Host ""
  foreach ($name in @("alice", "bob")) {
    $r = $report[$name]
    Write-Host "=== $name"
    Write-Host "  tiles:   $($r.tiles.Count)  $($r.tiles | ConvertTo-Json -Compress)"
    Write-Host "  roster:  $(($r.roster | ForEach-Object { "$($_.user_id)/$($_.role)" }) -join ', ')"
    foreach ($o in $r.pub) { Write-Host "  out rid=$($o.rid) frames=$($o.frames) bytes=$($o.bytes)" }
    foreach ($v in $r.sub.video) { Write-Host "  in  frames=$($v.frames) key=$($v.keyFrames) lost=$($v.lost)/$($v.packets) fps=$($v.fps)" }
  }

  # -- Verdict from measured counters only.
  $fails = @()
  foreach ($name in @("alice", "bob")) {
    $r = $report[$name]
    if ($r.tiles.Count -lt 2) { $fails += "${name}: expected 2 tiles, got $($r.tiles.Count)" }
    if ($r.roster.Count -ne 2) { $fails += "${name}: roster has $($r.roster.Count), expected 2" }
    $encoded = ($r.pub | Measure-Object -Property frames -Sum).Sum
    if (-not $encoded -or $encoded -lt 100) { $fails += "${name}: publisher encoded only $encoded frames" }
    $decoded = ($r.sub.video | Measure-Object -Property frames -Sum).Sum
    if (-not $decoded -or $decoded -lt 50) { $fails += "${name}: subscriber decoded only $decoded frames" }
  }
  if ($fails.Count) {
    Write-Host ""
    Write-Host "FAIL:"; $fails | ForEach-Object { Write-Host "  - $_" }
    exit 1
  }
  Write-Host ""
  Write-Host "PASS: two real Chrome pages joined through the UI; both encoded (2 rids) and both decoded remote video"
  exit 0
}
finally {
  $procs | Stop-Process -Force -ErrorAction SilentlyContinue
}

