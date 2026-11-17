# Launch a browser pair and sample SFU + browser state over time, so the
# mirrored-vs-NAT comparison is a timeline rather than a single reading.
param([int]$Samples = 8, [int]$Every = 3)
$ErrorActionPreference = "Continue"
$chrome = "C:\Program Files\Google\Chrome\Application\chrome.exe"
$tmp = Join-Path $env:TEMP "zoomrs-s1"
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
Remove-Item -Recurse -Force "$tmp\pub","$tmp\sub0" -ErrorAction SilentlyContinue

$common = @("--no-first-run","--no-default-browser-check","--headless=new",
  "--autoplay-policy=no-user-gesture-required","--use-fake-device-for-media-stream",
  "--use-fake-ui-for-media-stream","--disable-background-timer-throttling",
  "--disable-renderer-backgrounding","--disable-backgrounding-occluded-windows")

$pub = Start-Process $chrome -PassThru -ArgumentList ($common + @("--user-data-dir=$tmp\pub","http://localhost:8080/?role=pub&label=pub-chrome"))
Start-Sleep -Seconds 2
$sub = Start-Process $chrome -PassThru -ArgumentList ($common + @("--user-data-dir=$tmp\sub0","http://localhost:8080/?role=sub&label=sub-chrome-0"))
Start-Sleep -Seconds 2

"{0,-4} {1,-7} {2,-10} {3,-12} {4,-12} {5,-10} {6,-9} {7,-9}" -f "t","clients","pub_ice","fwd_frames","out_MB","sub_frames","pub_enc","sub_lost"
for ($i = 0; $i -lt $Samples; $i++) {
  $s = $null; $r = $null
  try { $s = Invoke-RestMethod "http://localhost:8080/stats" } catch {}
  try { $r = Invoke-RestMethod "http://localhost:8080/reports" } catch {}
  $p = if ($r) { $r.'pub-chrome' } else { $null }
  $q = if ($r) { $r.'sub-chrome-0' } else { $null }
  $t = ($i + 1) * $Every
  "{0,-4} {1,-7} {2,-10} {3,-12} {4,-12} {5,-10} {6,-9} {7,-9}" -f `
    $t, `
    $(if ($s) { $s.clients } else { "?" }), `
    $(if ($p) { $p.ice } else { "-" }), `
    $(if ($s) { $s.frames_forwarded } else { "?" }), `
    $(if ($s) { [math]::Round($s.bytes_out / 1MB, 2) } else { "?" }), `
    $(if ($q -and $q.in_video) { $q.in_video.frames } else { 0 }), `
    $(if ($p) { $p.out_video.frames } else { 0 }), `
    $(if ($q -and $q.in_video) { $q.in_video.lost } else { "-" })
  Start-Sleep -Seconds $Every
}

foreach ($x in @($pub, $sub)) { if ($x) { taskkill /PID $x.Id /T /F 2>&1 | Out-Null } }
Get-Process chrome -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $chrome } | ForEach-Object { try { $_.Kill() } catch {} }
"done"