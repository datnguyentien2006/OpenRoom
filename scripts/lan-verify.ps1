#Requires -Version 5.1
<#
.SYNOPSIS
  Check, from the Windows host, that the LAN side of openroomd is reachable.

.DESCRIPTION
  Not elevated. Reads GET /api/mode over HTTPS on the detected LAN address,
  prints what the deployment says it advertises, and checks that the media UDP
  port is bound inside WSL. Every answer is printed as measured; a failure is
  reported as a failure, not smoothed over.

  The certificate check is skipped (-k): this is the dev mkcert leaf, and the
  point here is reachability, not trust. Run scripts/dev-cert.ps1 first so the
  leaf also carries the LAN IP, which is what a phone's browser will check.

.PARAMETER Distro
  The WSL distribution that runs openroomd.

.PARAMETER Port
  The HTTPS port openroomd listens on. Default 8443.

.EXAMPLE
  .\scripts\lan-verify.ps1
#>
param(
    [string]$Distro = "Ubuntu-24.04",
    [int]$Port = 8443
)

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "lan-common.ps1")

$lan = Get-LanTarget
$base = "https://$($lan.Address):$Port"
Write-Host "LAN address : $($lan.Address)  (interface $($lan.IfAlias), subnet $($lan.Subnet))"
Write-Host "base url    : $base"
Write-Host ""

# --- HTTPS + /api/mode --------------------------------------------------------

$raw = & curl.exe -k -s -m 4 "$base/api/mode" 2>$null
$code = & curl.exe -k -s -o NUL -w "%{http_code}" -m 4 "$base/healthz" 2>$null
if ($LASTEXITCODE -ne 0 -or -not $raw) {
    Write-Host "HTTPS       : FAILED - no answer from $base/api/mode" -ForegroundColor Red
    Write-Host "              (is openroomd running on $Port? did you run wsl --shutdown after setup?)" -ForegroundColor Red
} else {
    Write-Host "HTTPS       : ok (healthz $code)"
    try {
        $mode = $raw | ConvertFrom-Json
        Write-Host "auth mode   : $($mode.auth_mode)"
        $baseUrl = if ($null -ne $mode.public_base_url) { $mode.public_base_url } else { "(null: links use the browser's address bar)" }
        Write-Host "public base : $baseUrl"
        $cands = @($mode.media_advertise)
        if ($cands.Count -eq 0) {
            Write-Host "advertised  : (none reported)" -ForegroundColor Yellow
        } else {
            Write-Host "advertised  : $($cands -join ', ')"
        }
    } catch {
        Write-Host "HTTPS       : answered, but /api/mode is not JSON: $raw" -ForegroundColor Yellow
    }
}

# --- the media UDP port, inside WSL -------------------------------------------

$udp = & wsl.exe -d $Distro -- bash -lc "ss -lun 2>/dev/null | grep -E ':7000([[:space:]]|$)' || netstat -lun 2>/dev/null | grep -E ':7000([[:space:]]|$)' || true" 2>$null
if ($LASTEXITCODE -ne 0) {
    Write-Host "media UDP   : could not query WSL ($Distro)" -ForegroundColor Yellow
} elseif ($udp) {
    Write-Host "media UDP   : bound in WSL -> $($udp.Trim())"
} else {
    Write-Host "media UDP   : NOT bound on :7000 in WSL" -ForegroundColor Red
    Write-Host "              (openroomd is not running, or it uses another media port)" -ForegroundColor Red
}

Write-Host ""
Write-Host "What a phone needs: it must reach $($lan.Address) on $Port (and UDP 7000)."
Write-Host "If the phone cannot connect, see docs/network/lan-setup-howto.md (guest Wi-Fi /"
Write-Host "AP isolation, DHCP address change, firewall rule, certificate SAN)."