#Requires -Version 5.1
<#
.SYNOPSIS
  Prepare this Windows machine so a phone on the LAN can reach zoomd.

.DESCRIPTION
  Option A of docs/network/second-device.md, made repeatable:

    1. back up %USERPROFILE%\.wslconfig to a timestamped copy and add
       networkingMode=mirrored under [wsl2] (nothing else);
    2. add two narrow inbound firewall rules on the LAN interface, Private
       profile only, remote scope LocalSubnet: TCP 8443 (HTTPS/WSS) and UDP 7000
       (SFU media). `-AllowPlainHttp` adds a third, TCP 8080, for the
       Android-Chrome quick path (plain HTTP is clear text, so it is opt-in).
       Each is added to BOTH firewalls that can drop the packet: Windows
       Defender Firewall (host) and the Hyper-V firewall (WSL).
    3. write an untracked zoomd.local.toml carrying the detected LAN address.

  It deliberately does NOT touch the Hyper-V inbound default (no blanket
  "allow all inbound"), the trust store, or any certificate. It does NOT run
  `wsl --shutdown`; it tells you to. Run scripts/dev-cert.ps1 (not elevated) to
  put the LAN address in the dev certificate.

  Idempotent: a second run replaces its own rules instead of stacking them.
  -WhatIf prints every action and changes nothing.

.PARAMETER WhatIf
  Print the plan and make no change.

.PARAMETER AllowPlainHttp
  Also add the TCP 8080 rule. Plain HTTP carries the passcode and the participant
  token in clear text over the LAN, so it is off by default.

.PARAMETER NoLocalConfig
  Do not write zoomd.local.toml.

.EXAMPLE
  .\scripts\lan-setup.ps1 -WhatIf

.EXAMPLE
  .\scripts\lan-setup.ps1
#>
param(
    [switch]$WhatIf,
    [switch]$AllowPlainHttp,
    [switch]$NoLocalConfig
)

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "lan-common.ps1")

function Show-Action([string]$text) {
    if ($WhatIf) { Write-Host "[WhatIf] $text" -ForegroundColor Cyan }
    else { Write-Host $text }
}

if (-not $WhatIf -and -not (Test-Elevated)) {
    throw "run this from an elevated PowerShell: the firewall rules need it. (-WhatIf works unelevated.)"
}

# --- the target ---------------------------------------------------------------

$lan = Get-LanTarget
Write-Host ""
Write-Host "LAN interface : $($lan.IfAlias)  $($lan.Address)/$($lan.Prefix)"
Write-Host "LAN subnet    : $($lan.Subnet)  (gateway $($lan.Gateway))"
Write-Host ""

$profile = Get-NetConnectionProfile -InterfaceAlias $lan.IfAlias
if ($profile.NetworkCategory -ne "Private") {
    Write-Host "REFUSING: '$($lan.IfAlias)' is on the $($profile.NetworkCategory) profile." -ForegroundColor Red
    Write-Host "The rules below are Private-only: on Public they do nothing, and a Public rule" -ForegroundColor Red
    Write-Host "would expose the anonymous server on any public Wi-Fi. Set the network to" -ForegroundColor Red
    Write-Host "Private once, elevated, then re-run this script:" -ForegroundColor Red
    Write-Host ""
    Write-Host "  Set-NetConnectionProfile -InterfaceAlias '$($lan.IfAlias)' -NetworkCategory Private" -ForegroundColor Yellow
    Write-Host ""
    Write-Host "When the phone test is done, set it back to Public:" -ForegroundColor Yellow
    Write-Host "  Set-NetConnectionProfile -InterfaceAlias '$($lan.IfAlias)' -NetworkCategory Public" -ForegroundColor Yellow
    Write-Host ""
    exit 1
}

# --- 1. .wslconfig: mirrored networking only ---------------------------------

$wslconfig = Join-Path $env:USERPROFILE ".wslconfig"
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$backup = "$wslconfig.zoomrs-bak-$stamp"

$lines = if (Test-Path -LiteralPath $wslconfig) { @(Get-Content -LiteralPath $wslconfig) } else { @() }

$existingKey = $null
$script:backupMade = $false
foreach ($line in $lines) {
    if ($line -match '^\s*networkingMode\s*=\s*(\S+)\s*$') { $existingKey = $Matches[1] }
}
if ($existingKey -and $existingKey -ne "mirrored") {
    throw ".wslconfig already sets networkingMode=$existingKey; change it to mirrored yourself (this script will not overwrite a setting you chose)."
}

if ($existingKey -eq "mirrored") {
    Write-Host "wslconfig     : networkingMode=mirrored already present; no change"
} else {
    if (Test-Path -LiteralPath $wslconfig) {
        $script:backupMade = $true
        Show-Action "back up .wslconfig -> $backup"
        if (-not $WhatIf) { Copy-Item -LiteralPath $wslconfig -Destination $backup }
    }

    # Insert directly under [wsl2]; create the section if the file has none.
    $insertAt = -1
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match '^\s*\[wsl2\]\s*$') { $insertAt = $i; break }
    }
    if ($insertAt -lt 0) {
        $lines = @($lines) + @("", "[wsl2]")
        $insertAt = $lines.Count - 1
    }
    $out = New-Object System.Collections.Generic.List[string]
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $out.Add($lines[$i])
        if ($i -eq $insertAt) { $out.Add("networkingMode=mirrored") }
    }
    Show-Action "add networkingMode=mirrored under [wsl2] in $wslconfig"
    if (-not $WhatIf) { Set-Content -LiteralPath $wslconfig -Value $out.ToArray() -Encoding ASCII }
}

# --- 2. the two firewalls, the narrow rules -----------------------------------

$rules = Get-LanRules -AllowPlainHttp:$AllowPlainHttp
$wslId = Get-WslCreatorId
Write-Host "WSL VMCreator : $wslId"
Write-Host ""

$display = "ZoomRS LAN"
$description = "ZoomRS dev LAN: lets a phone on the local subnet reach zoomd. Private profile, local subnet only."

Write-Host "Windows Defender Firewall rules (Private, LocalSubnet, $($lan.IfAlias)):"
foreach ($r in $rules) {
    $winName = $r.Name
    if (-not $WhatIf) {
        Get-NetFirewallRule -Name $winName -ErrorAction SilentlyContinue | Remove-NetFirewallRule -ErrorAction SilentlyContinue
    }
    Show-Action ("  New-NetFirewallRule -Name {0} -Direction Inbound -Protocol {1} -LocalPort {2} -Profile Private -RemoteAddress LocalSubnet -InterfaceAlias '{3}'" -f $winName, $r.Protocol, $r.Port, $lan.IfAlias)
    if (-not $WhatIf) {
        New-NetFirewallRule -Name $winName `
            -DisplayName "$display $($r.Protocol) $($r.Port) ($($r.What))" `
            -Description $description `
            -Direction Inbound -Action Allow `
            -Protocol $r.Protocol -LocalPort $r.Port `
            -Profile Private -RemoteAddress LocalSubnet `
            -InterfaceAlias $lan.IfAlias | Out-Null
    }
}

Write-Host ""
Write-Host "Hyper-V firewall rules (Private, LocalSubnet) for the WSL VM:"
foreach ($r in $rules) {
    $hvName = $r.Name
    if (-not $WhatIf) {
        Get-NetFirewallHyperVRule -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -eq $hvName } |
            Remove-NetFirewallHyperVRule -ErrorAction SilentlyContinue
    }
    Show-Action ("  New-NetFirewallHyperVRule -Name {0} -Direction Inbound -VMCreatorId {1} -Protocol {2} -LocalPorts {3} -Profiles Private -RemoteAddresses LocalSubnet -Action Allow" -f $hvName, $wslId, $r.Protocol, $r.Port)
    if (-not $WhatIf) {
        New-NetFirewallHyperVRule -Name $hvName `
            -DisplayName "$display $($r.Protocol) $($r.Port) ($($r.What))" `
            -Direction Inbound -VMCreatorId $wslId `
            -Protocol $r.Protocol -LocalPorts $r.Port `
            -Profiles Private -RemoteAddresses LocalSubnet `
            -Action Allow | Out-Null
    }
}

Write-Host ""
Write-Host "Hyper-V inbound default: left UNTOUCHED (a blanket Allow would open every port)."

# --- 3. the untracked local config -------------------------------------------

$repoRoot = Split-Path -Parent $PSScriptRoot
$localConfig = Join-Path $repoRoot "zoomd.local.toml"
$cert = ToWslPath (Join-Path $env:LOCALAPPDATA "mkcert\zoomrs\dev.pem")
$key = ToWslPath (Join-Path $env:LOCALAPPDATA "mkcert\zoomrs\dev-key.pem")

$configText = @"
# Generated by scripts/lan-setup.ps1 from the detected LAN address.
# Untracked (.gitignore) and machine-specific: the LAN IP lives here, never in a
# committed file. Run scripts/dev-cert.ps1 so the dev certificate carries the
# same LAN IP in its SAN.
accounts = "memory"

[http]
listen = "0.0.0.0:8443"
web_dir = "web/dist"
advertise = ["$($lan.Address):7000", "127.0.0.1:7000"]
public_base_url = "https://$($lan.Address):8443/"

[tls]
cert = "$cert"
key = "$key"

[auth]
session_ttl_secs = 86400
password_min_len = 8
password_max_len = 128
user_id_min_len = 3
user_id_max_len = 32

[entitlements]
default_plan = "free"
grants = {}

[[entitlements.plans]]
id = "free"
max_room_participants = 20
max_live_rooms_per_user = 2
max_meeting_duration_secs = 0

[meetings]
tick_period_secs = 30
expiry_warning_secs = 600
rooms = "memory"
auth_mode = "anonymous"

[media]
port = 7000
"@

if ($NoLocalConfig) {
    Write-Host ""
    Write-Host "local config  : skipped (-NoLocalConfig)"
} else {
    Show-Action "write $localConfig (advertise $($lan.Address):7000 + 127.0.0.1:7000, public_base_url https://$($lan.Address):8443/)"
    if (-not $WhatIf) { Set-Content -LiteralPath $localConfig -Value $configText -Encoding ASCII }
}

# --- state for revert ---------------------------------------------------------

$stateDir = Join-Path $env:LOCALAPPDATA "ZoomRS"
$stateFile = Join-Path $stateDir "lan-state.json"
$state = [pscustomobject]@{
    backup      = $(if ($script:backupMade) { $backup } else { $null })
    wslConfig   = $wslconfig
    lanIp       = $lan.Address
    interface   = $lan.IfAlias
    rules       = @($rules | ForEach-Object { $_.Name })
    localConfig = $(if ($NoLocalConfig) { $null } else { $localConfig })
}
if ($WhatIf) {
    Write-Host "[WhatIf] write $stateFile"
} else {
    New-Item -ItemType Directory -Force -Path $stateDir | Out-Null
    $state | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $stateFile -Encoding ASCII
}

Write-Host ""
Write-Host "Done. Next, in order:"
Write-Host "  1. .\scripts\dev-cert.ps1                 # put $($lan.Address) in the dev cert SAN (no trust store)"
Write-Host "  2. wsl --shutdown                          # apply networkingMode=mirrored"
Write-Host "  3. .\scripts\lan-verify.ps1                # from Windows: HTTPS + media port + candidate"
Write-Host ""
Write-Host "Revert with .\scripts\lan-revert.ps1 (elevated), then wsl --shutdown."