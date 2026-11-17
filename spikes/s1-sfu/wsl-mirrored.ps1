# Switch WSL2 to mirrored networking, measure, and report. The exact previous
# .wslconfig is preserved as .wslconfig.bak-nat so it can be restored byte-for-byte.
param([switch]$Revert)

$cfg = "$env:USERPROFILE\.wslconfig"
$bak = "$env:USERPROFILE\.wslconfig.bak-nat"

if ($Revert) {
  if (Test-Path $bak) {
    Copy-Item $bak $cfg -Force
    Write-Host "restored .wslconfig from $bak"
    wsl --shutdown
    Start-Sleep -Seconds 3
    Get-Content $cfg
    exit 0
  }
  Write-Host "no backup found at $bak"
  exit 1
}

if (-not (Test-Path $bak)) { Copy-Item $cfg $bak -Force; Write-Host "backed up to $bak" }
Write-Host "--- previous:"
Get-Content $bak

$content = @"
[wsl2]
memory=10GB
networkingMode=mirrored

[experimental]
autoMemoryReclaim=gradual
"@
Set-Content -Path $cfg -Value $content -Encoding ascii
Write-Host "--- new:"
Get-Content $cfg

wsl --shutdown
Start-Sleep -Seconds 3
Write-Host "--- wsl restarted"
wsl -d Ubuntu-24.04 -- bash -lc "ip -4 -o addr show | awk '{print \$2, \$4}'"