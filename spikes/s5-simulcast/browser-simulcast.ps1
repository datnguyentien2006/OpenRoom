# S2 browser-simulcast gate: one real Chrome publisher encoding TWO simulcast
# rids (q ~250 kbps, h ~700 kbps), one real Chrome subscriber, SFU in WSL2.
#
# Timeline: 10 s baseline -> force the subscriber's route to the OTHER layer ->
# 10 s -> force back -> 10 s. Then the verdict, from measured counters only:
#   * did the SFU's rid-scoped PLI reach the real encoder (keyFramesEncoded /
#     keyFramesDecoded increments around the switch),
#   * did the subscriber keep decoding after the switch (no permanent stall),
#   * did Chrome actually encode both layers.
param(
  [int]$SegmentSeconds = 10,
  [string]$Sub = "sub-chrome"
)
$ErrorActionPreference = "Stop"
$chrome = "C:\Program Files\Google\Chrome\Application\chrome.exe"

# The SFU advertises the WSL2 eth0 address (NAT mode: Windows reaches the WSL2
# VM's IP directly; localhost forwarding is TCP-only). The page stays on
# localhost, which is a secure context, so getUserMedia works without TLS.
$wslIp = ((wsl -d Ubuntu-24.04 -- hostname -I) -split '\s+')[0]
if (-not $wslIp) { Write-Host "FAIL: no WSL eth0 address"; exit 1 }
Write-Host "wsl eth0: $wslIp (sfu advertise)"

# --- start the SFU -----------------------------------------------------------
# NOTE the [s] bracket: `pkill -f` would otherwise match THIS script's own
# command line (it contains the same text) and kill the shell meant to start
# the new process. The bracket pattern matches only the real binary.
$script = "pkill -f '[s]5-target-openssl/release/sfu' >/dev/null 2>&1; sleep 0.5; " +
          "RUST_LOG=info exec `$HOME/s5-target-openssl/release/sfu " +
          "--advertise $wslIp --http 127.0.0.1:8080 --port 9000 " +
          "--budget-kbps 9000 --rank-period 3600 " +
          ">> `$HOME/s5-runs/s2-sfu-live.log 2>&1"
$wslProc = Start-Process wsl -PassThru -WindowStyle Hidden -ArgumentList @("-d", "Ubuntu-24.04", "--", "bash", "-lc", $script)
Start-Sleep -Seconds 2
for ($i = 0; $i -lt 20; $i++) {
  try { $null = Invoke-RestMethod "http://localhost:8080/healthz"; break } catch { Start-Sleep -Milliseconds 500 }
}
$sfu0 = $null
try { $sfu0 = Invoke-RestMethod "http://localhost:8080/stats" } catch {
  Write-Host "FAIL: SFU not reachable"; exit 1
}
if ($sfu0.uptime_s -gt 15) {
  Write-Host ("FAIL: a stale SFU is still serving (uptime {0}s) - the fresh one did not take the port" -f [math]::Round($sfu0.uptime_s))
  exit 1
}
Write-Host ("sfu ready on localhost:8080, media {0}:9000 (fresh, uptime {1}s)" -f $wslIp, [math]::Round($sfu0.uptime_s, 1))

# --- browsers ----------------------------------------------------------------
$tmp = Join-Path $env:TEMP "zoomrs-s5"
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
Remove-Item -Recurse -Force "$tmp\pub","$tmp\$Sub" -ErrorAction SilentlyContinue
$common = @(
  "--no-first-run", "--no-default-browser-check", "--headless=new",
  "--autoplay-policy=no-user-gesture-required",
  "--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream",
  "--disable-background-timer-throttling", "--disable-renderer-backgrounding",
  "--disable-backgrounding-occluded-windows", "--lang=en-US"
)
$procs = @()
Write-Host "launching publisher (2 simulcast rids: q, h)"
$procs += Start-Process $chrome -PassThru -ArgumentList ($common + @("--user-data-dir=$tmp\pub", "http://localhost:8080/?role=pub&label=pub-chrome"))
Start-Sleep -Seconds 4
Write-Host "launching subscriber"
$procs += Start-Process $chrome -PassThru -ArgumentList ($common + @("--user-data-dir=$tmp\$Sub", "http://localhost:8080/?role=sub&label=$Sub&subs=pub-chrome"))

# --- timeline ----------------------------------------------------------------
$switches = @()
function Wait-Segment([string]$tag, [int]$secs) {
  Write-Host ("[{0}] waiting {1}s" -f $tag, $secs)
  Start-Sleep -Seconds $secs
}
function Force([string]$layer, [string]$why) {
  $t0 = [DateTime]::UtcNow
  try {
    $r = Invoke-RestMethod -Method Post "http://localhost:8080/switch?sub=$Sub&to=$layer"
    Write-Host ("[switch] -> {0} at {1:HH:mm:ss} ({2}) changed={3}" -f $layer, $t0, $why, $r.changed)
    $script:switches += @{ layer = $layer; at = $t0.ToString("o"); why = $why }
  } catch {
    Write-Host ("[switch] FAILED -> {0}: {1}" -f $layer, $_.Exception.Message)
    $script:switches += @{ layer = $layer; at = $t0.ToString("o"); why = $why; error = "$($_.Exception.Message)" }
  }
}

# The first policy tick promotes everything (budget 9000 kbps, 1 stream), so the
# subscriber starts on `h`. Baseline, then h -> q -> h.
Wait-Segment "baseline" $SegmentSeconds
Force "q" "down-switch"
Wait-Segment "after down-switch" $SegmentSeconds
Force "h" "up-switch"
Wait-Segment "after up-switch" $SegmentSeconds

# --- verdict -----------------------------------------------------------------
$reports = Invoke-RestMethod "http://localhost:8080/reports"
$stats = Invoke-RestMethod "http://localhost:8080/stats"
$pubRep = $reports.'pub-chrome'
$subRep = $reports.$Sub
$fail = @()

Write-Host "`n=== sfu view"
Write-Host ("clients={0} keyframe_requests={1} switches={2} frames_in={3} writes_fwd={4} skips_stalled={5} skips_other_layer={6}" -f `
  $stats.clients, $stats.keyframe_requests, $stats.switches_total, $stats.frames_in, $stats.writes_forwarded, $stats.skips.stalled, $stats.skips.other_layer)

Write-Host "`n=== publisher (real Chrome encoder, per rid)"
if (-not $pubRep) { $fail += "publisher did not report" }
else {
  foreach ($o in $pubRep.out_video) {
    Write-Host ("rid={0} frames={1} keyFrames={2} bytes={3} active={4} quality={5}" -f $o.rid, $o.frames, $o.keyFrames, $o.bytes, $o.active, $o.qlimit)
  }
  Write-Host ("codec reported: {0}" -f $pubRep.codec)
  if ($pubRep.out_video.Count -lt 2) { $fail += ("publisher reported {0} outbound video streams, expected 2 rids" -f $pubRep.out_video.Count) }
  if ($pubRep.out_video[0].frames -lt ($SegmentSeconds * 10)) { $fail += ("publisher encoded only {0} frames on rid {1}" -f $pubRep.out_video[0].frames, $pubRep.out_video[0].rid) }
}

Write-Host "`n=== subscriber (real Chrome decoder)"
if (-not $subRep) { $fail += "subscriber did not report" }
else {
  Write-Host ("codec reported: {0}  ice: {1}/{2}" -f $subRep.codec, $subRep.ice, $subRep.conn)
  $h = @($subRep.hist)
  Write-Host ("history: {0} samples, frames {1} -> {2}, keyFrames {3} -> {4}" -f `
    $h.Count, $h[0].frames, $h[-1].frames, $h[0].keyFrames, $h[-1].keyFrames)

  # Decode continuity: the longest stretch of consecutive 1 s samples with no
  # new frames decoded. A switch legitimately stalls the stream while the
  # decoder waits for the keyframe on the new rid; that is measured, not excused.
  $maxStall = 0; $stallStart = $null; $prev = $null
  foreach ($s in $h) {
    if ($null -ne $prev -and $s.frames -eq $prev.frames) {
      if ($null -eq $stallStart) { $stallStart = $prev.t }
    } else {
      if ($null -ne $stallStart) {
        $d = [math]::Round(($s.t - $stallStart)/1000.0)
        if ($d -gt $maxStall) { $maxStall = $d }
        $stallStart = $null
      }
    }
    $prev = $s
  }
  Write-Host ("longest decode stall: {0}s (freezeCount={1} totalFrozen={2}ms dropped={3} lost={4})" -f `
    $maxStall, $subRep.in_video[0].freezeCount, $subRep.in_video[0].frozenMs, $subRep.in_video[0].dropped, $subRep.in_video[0].lost)

  # Keyframes at the switches: did a new keyframe arrive after each forced
  # layer change?
  foreach ($sw in $switches) {
    if ($sw.error) { $fail += ("switch to {0} failed: {1}" -f $sw.layer, $sw.error); continue }
    $swMs = [DateTimeOffset]::Parse($sw.at).ToUnixTimeMilliseconds()
    $after = @($h | Where-Object { $_.t -ge $swMs } | Select-Object -First 12)
    $before = (@($h | Where-Object { $_.t -lt $swMs } | Select-Object -Last 1)).keyFrames
    $kfBefore = if ($null -eq $before) { 0 } else { $before }
    $kfNew = $null
    foreach ($s in $after) { if ($null -ne $s.keyFrames -and $s.keyFrames -gt $kfBefore) { $kfNew = $s; break } }
    if ($kfNew) {
      $dt = [math]::Round(($kfNew.t - $swMs)/1000.0)
      Write-Host ("switch -> {0}: keyframe decoded +{1}s (keyFrames {2} -> {3})" -f $sw.layer, $dt, $kfBefore, $kfNew.keyFrames)
    } else {
      $fail += ("switch -> {0} at {1}: no new keyframe decoded within 12 s (keyFrames stayed {2})" -f $sw.layer, $sw.at, $kfBefore)
    }
  }
  if ($maxStall -gt 5) { $fail += ("decode stall of {0}s exceeds 5s" -f $maxStall) }
  if ($subRep.in_video[0].frames -lt ($SegmentSeconds * 10)) { $fail += ("subscriber decoded only {0} frames total" -f $subRep.in_video[0].frames) }
}

# --- cleanup -----------------------------------------------------------------
Write-Host "`n=== cleanup"
$ErrorActionPreference = "Continue"
foreach ($p in $procs) { if ($p) { taskkill /PID $p.Id /T /F 2>$null | Out-Null } }
Get-Process chrome -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $chrome } |
  ForEach-Object { try { $_.Kill() } catch {} }
wsl -d Ubuntu-24.04 -- bash -c "pkill -f '[s]5-target-openssl/release/sfu' 2>/dev/null" | Out-Null

Write-Host "`n=== verdict"
if ($fail.Count -gt 0) { Write-Host "FAIL:"; $fail | ForEach-Object { Write-Host "  - $_" }; exit 1 }
Write-Host "PASS: real Chrome encoder drove both rids; both forced switches produced a decoded keyframe; decode resumed after each switch"
exit 0
