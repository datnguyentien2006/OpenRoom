# S2 UI-cost spike harness: serves the page + wasm, drives real Chrome once per
# implementation (wasm, js), and derives the comparison from what the browser
# itself reported. Decides nothing beyond arithmetic on the collected numbers.
param(
  [int]$Tiles = 100,
  [int]$Ticks = 300,
  [int]$IntervalMs = 100,
  [string]$Chrome = "C:\Program Files\Google\Chrome\Application\chrome.exe"
)
$ErrorActionPreference = "Stop"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path

# --- fresh results + server ---------------------------------------------------
$server = $null
$chromeProcs = @()
try {
  # A dedicated user-data-dir gives us a throwaway profile: no existing session,
  # no extensions, no interference from whatever Chrome the operator runs.
  $profileDir = Join-Path $env:TEMP "s2-ui-profile"
  if (Test-Path $profileDir) { Remove-Item -Recurse -Force $profileDir -ErrorAction SilentlyContinue }

  $server = Start-Process python -PassThru -WindowStyle Hidden `
    -ArgumentList @((Join-Path $here "serve.py"), "8090")
  $up = $false
  for ($i = 0; $i -lt 40 -and -not $up; $i++) {
    try { $null = Invoke-RestMethod "http://localhost:8090/healthz"; $up = $true }
    catch { Start-Sleep -Milliseconds 250 }
  }
  if (-not $up) { throw "server did not come up on :8090" }
  Write-Host "server up on :8090"

  foreach ($impl in @("wasm", "js")) {
    Write-Host "`n=== running $impl ($Tiles tiles, $Ticks ticks @ ${IntervalMs}ms)"
    $args_ = @(
      "--user-data-dir=$profileDir", "--no-first-run", "--no-default-browser-check",
      "--disable-extensions", "--autoplay-policy=no-user-gesture-required",
      "--window-size=1400,1000", "--headless=new",
      "http://localhost:8090/index.html?impl=$impl&tiles=$Tiles&ticks=$Ticks&interval=$IntervalMs"
    )
    $chromeProcs += Start-Process $Chrome -PassThru -WindowStyle Hidden -ArgumentList $args_

    # The page posts /results when the last tick completes; poll for it.
    $got = $false
    for ($i = 0; $i -lt 240 -and -not $got; $i++) {
      Start-Sleep -Seconds 1
      try {
        $r = Invoke-RestMethod "http://localhost:8090/results"
        if ($r.PSObject.Properties.Name -contains $impl) { $got = $true }
      } catch { }
    }
    if (-not $got) { Write-Host "TIMEOUT: $impl did not report" }
    else { Write-Host "$impl reported." }

    foreach ($p in $chromeProcs) { if ($p -and -not $p.HasExited) { try { $p.Kill() } catch {} } }
    $chromeProcs = @()
  }

  # --- collect + compare ------------------------------------------------------
  $r = Invoke-RestMethod "http://localhost:8090/results"
  Write-Host "`n=== results"
  foreach ($impl in @("wasm", "js")) {
    if ($r.PSObject.Properties.Name -notcontains $impl) { Write-Host "${impl}: NO RESULT"; continue }
    $x = $r.$impl
    if ($x.error) { Write-Host "${impl}: ERROR $($x.error)"; continue }
    Write-Host ("{0}: init={1:N1}ms wasm={2}B heapPages={3} tick p50={4:N3} p95={5:N3} max={6:N3}ms longTasks={7} domWrites={8}" -f `
      $impl, $x.init_ms, $x.wasm_bytes, $x.wasm_heap_pages, $x.tick_p50_ms, $x.tick_p95_ms, $x.tick_max_ms, $x.long_tasks, $x.dom_writes)
  }
  if (($r.PSObject.Properties.Name -contains "wasm") -and ($r.PSObject.Properties.Name -contains "js") -and
      -not $r.wasm.error -and -not $r.js.error) {
    $w = $r.wasm; $j = $r.js
    Write-Host "`n=== comparison (wasm vs js)"
    Write-Host ("tick p50:  {0:N3} vs {1:N3} ms  ({2:N2}x)" -f $w.tick_p50_ms, $j.tick_p50_ms, ($w.tick_p50_ms / $j.tick_p50_ms))
    Write-Host ("tick p95:  {0:N3} vs {1:N3} ms  ({2:N2}x)" -f $w.tick_p95_ms, $j.tick_p95_ms, ($w.tick_p95_ms / $j.tick_p95_ms))
    Write-Host ("init:      {0:N1} vs {1:N1} ms" -f $w.init_ms, $j.init_ms)
    Write-Host ("payload:   wasm {0} B ({1:N1} KiB compressed-on-wire? measured raw), js glue ~13.5 KiB" -f $w.wasm_bytes, ($w.wasm_bytes / 1024))
    Write-Host ("heap:      wasm {0} pages ({1:N1} MiB linear); js heap {2} -> {3} B" -f `
      $w.wasm_heap_pages, ($w.wasm_heap_pages * 64 / 1024), $j.js_heap_before, $j.js_heap_after)
    if ($w.dom_writes -ne $j.dom_writes) { Write-Host "MISMATCH: dom writes differ ($($w.dom_writes) vs $($j.dom_writes)) - the twins are not identical" }
    else { Write-Host ("dom writes identical: {0} over {1} ticks" -f $w.dom_writes, $w.ticks) }
  }
  exit 0
}
finally {
  foreach ($p in $chromeProcs) { if ($p -and -not $p.HasExited) { try { $p.Kill() } catch {} } }
  if ($server -and -not $server.HasExited) { try { $server.Kill() } catch {} }
}
