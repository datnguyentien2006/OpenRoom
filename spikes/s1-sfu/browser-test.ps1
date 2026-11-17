# Real-browser gate: one headless Chrome publisher + N headless Chrome
# subscribers, all with fake camera/mic, against the SFU in WSL2.
#
# Prints the reports the browsers make about themselves and a PASS/FAIL verdict
# derived only from measured numbers.
param(
  [int]$Seconds = 20,
  [int]$Subscribers = 3,
  [string]$Page = "http://localhost:8080/"
)
$ErrorActionPreference = "Stop"
$chrome = "C:\Program Files\Google\Chrome\Application\chrome.exe"
$tmp = Join-Path $env:TEMP "zoomrs-s1"
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
Remove-Item -Recurse -Force "$tmp\pub","$tmp\sub*" -ErrorAction SilentlyContinue

$common = @(
  "--no-first-run", "--no-default-browser-check", "--headless=new",
  "--autoplay-policy=no-user-gesture-required",
  "--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream",
  "--disable-background-timer-throttling",
  "--disable-renderer-backgrounding",
  "--disable-backgrounding-occluded-windows",
  "--lang=en-US"
)

$procs = @()
Write-Host "launching publisher"
$procs += Start-Process $chrome -PassThru -ArgumentList ($common + @("--user-data-dir=$tmp\pub", "${Page}?role=pub&label=pub-chrome"))
Start-Sleep -Seconds 3
for ($i = 0; $i -lt $Subscribers; $i++) {
  Write-Host "launching subscriber $i"
  $procs += Start-Process $chrome -PassThru -ArgumentList ($common + @("--user-data-dir=$tmp\sub$i", "${Page}?role=sub&label=sub-chrome-$i"))
  Start-Sleep -Milliseconds 400
}
Start-Sleep -Seconds $Seconds

Write-Host "`n=== /reports"
$reports = $null
try { $reports = Invoke-RestMethod "http://localhost:8080/reports" } catch { Write-Host "reports failed: $_" }
$reports | ConvertTo-Json -Depth 8

Write-Host "`n=== verdict"
if (-not $reports) { Write-Host "FAIL: no reports"; exit 1 }
$pub = $reports.'pub-chrome'
$fail = @()
if (-not $pub) { $fail += "publisher did not report" }
elseif (-not $pub.out_video.frames -or $pub.out_video.frames -lt ($Seconds * 10)) {
  $fail += "publisher encoded only $($pub.out_video.frames) frames"
} else {
  Write-Host ("pub: out_video frames={0} bytes={1}" -f $pub.out_video.frames, $pub.out_video.bytes)
}
for ($i = 0; $i -lt $Subscribers; $i++) {
  $s = $reports."sub-chrome-$i"
  if (-not $s) { $fail += "subscriber $i did not report"; continue }
  if (-not $s.in_video -or $s.in_video.frames -lt ($Seconds * 5)) {
    $fail += ("subscriber {0} decoded only {1} video frames" -f $i, $s.in_video.frames)
  } elseif ($s.in_video.lost -ne 0) {
    $fail += ("subscriber {0} lost {1} packets" -f $i, $s.in_video.lost)
  } else {
    Write-Host ("sub{0}: in_video frames={1} bytes={2} lost={3} rtt={4}ms" -f $i, $s.in_video.frames, $s.in_video.bytes, $s.in_video.lost, $s.rtt_ms)
  }
}

Write-Host "`n=== cleanup"
$ErrorActionPreference = "Continue"
foreach ($p in $procs) { if ($p) { taskkill /PID $p.Id /T /F 2>&1 | Out-Null } }
Get-Process chrome -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $chrome } |
  ForEach-Object { try { $_.Kill() } catch {} }

if ($fail.Count -gt 0) { Write-Host "FAIL:"; $fail | ForEach-Object { Write-Host "  - $_" }; exit 1 }
Write-Host "PASS: all measured subscribers decoded video with zero packet loss"
exit 0