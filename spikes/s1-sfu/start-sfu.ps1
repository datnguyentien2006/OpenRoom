# Start the SFU in a detached wsl.exe process. Holding the wsl.exe keeps the
# WSL2 VM alive between tool calls (a bare `setsid &` inside `bash -lc` does not
# survive session teardown).
param(
  [Parameter(Mandatory = $true)][string]$Advertise,
  [int]$HttpPort = 8080,
  [int]$UdpPort = 9000
)
$ErrorActionPreference = "Stop"
Get-Process wsl -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowTitle -eq "" } | Out-Null
$script = "pkill -f 's1-target/release/sfu' >/dev/null 2>&1; sleep 0.3; mkdir -p `$HOME/s1-runs; " +
          "RUST_LOG=info exec `$HOME/s1-target/release/sfu --advertise $Advertise --udp-port $UdpPort --http-port $HttpPort " +
          ">> `$HOME/s1-runs/sfu-live.log 2>&1"
$p = Start-Process wsl -PassThru -WindowStyle Hidden -ArgumentList @("-d", "Ubuntu-24.04", "--", "bash", "-lc", $script)
Start-Sleep -Seconds 2
Write-Host "wsl host pid: $($p.Id)"
try { $s = Invoke-RestMethod "http://localhost:$HttpPort/stats"; Write-Host "reachable: clients=$($s.clients) uptime=$([math]::Round($s.uptime_s,1))s" }
catch { Write-Host "NOT reachable from windows: $($_.Exception.Message)" }