#Requires -Version 5.1
<#
.SYNOPSIS
  Prepare this Windows machine so a phone on the LAN can reach openroomd.

.DESCRIPTION
  Option A of docs/network/second-device.md, made repeatable:

    1. back up %USERPROFILE%\.wslconfig to a timestamped copy and add
       networkingMode=mirrored under [wsl2] plus hostAddressLoopback=true under
       [experimental] (nothing else);
    2. add two narrow inbound firewall rules on the LAN interface, Private
       profile only, remote scope LocalSubnet: TCP 8443 (HTTPS/WSS) and UDP 7000
       (SFU media). `-AllowPlainHttp` adds a third, TCP 8080, for the
       Android-Chrome quick path (plain HTTP is clear text, so it is opt-in).
       Each is added to BOTH firewalls that can drop the packet: Windows
       Defender Firewall (host) and the Hyper-V firewall (WSL).
    3. write an untracked openroomd.local.toml carrying the detected LAN address.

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
  Do not write openroomd.local.toml.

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

# Insert `key` directly under `[$section]`, creating the section at the end when
# the file has none. It mutates `$lines` in place and emits nothing: returning the
# collection would let PowerShell enumerate it into the pipeline, so the caller
# would receive an `Object[]` (or a bare `String` when the call yields one line),
# which has no `.ToArray()` — the failure this replaces.
function Add-WslKey([System.Collections.Generic.List[string]]$lines, [string]$section, [string]$key) {
    $at = -1
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match "^\s*\[$([regex]::Escape($section))\]\s*$") { $at = $i; break }
    }
    if ($at -lt 0) {
        if ($lines.Count -gt 0 -and $lines[$lines.Count - 1] -ne "") { $lines.Add("") }
        $lines.Add("[$section]")
        $at = $lines.Count - 1
    }
    $lines.Insert($at + 1, $key)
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

# --- 1. .wslconfig: mirrored networking + host-address loopback ---------------

$wslconfig = Join-Path $env:USERPROFILE ".wslconfig"
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$backup = "$wslconfig.openroom-bak-$stamp"
$script:backupMade = $false

# The backup means "the .wslconfig before this tool ever touched it". A re-run
# (e.g. to add hostAddressLoopback after an update) must reuse the backup the
# first run recorded: taking a fresh copy of the current file would record this
# tool's own previous output, and revert would then leave a half-configured
# .wslconfig instead of the operator's original.
$stateDir = Join-Path $env:LOCALAPPDATA "OpenRoom"
$stateFile = Join-Path $stateDir "lan-state.json"
if (Test-Path -LiteralPath $stateFile) {
    $prev = Get-Content -LiteralPath $stateFile -Raw | ConvertFrom-Json
    if ($prev.backup -and (Test-Path -LiteralPath $prev.backup)) {
        $backup = $prev.backup
        $script:backupMade = $true
    }
}

$lines = if (Test-Path -LiteralPath $wslconfig) { @(Get-Content -LiteralPath $wslconfig) } else { @() }

$existingKey = $null
$loopbackKey = $null
foreach ($line in $lines) {
    if ($line -match '^\s*networkingMode\s*=\s*(\S+)\s*$') { $existingKey = $Matches[1] }
    if ($line -match '^\s*hostAddressLoopback\s*=\s*(\S+)\s*$') { $loopbackKey = $Matches[1] }
}
if ($existingKey -and $existingKey -ne "mirrored") {
    throw ".wslconfig already sets networkingMode=$existingKey; change it to mirrored yourself (this script will not overwrite a setting you chose)."
}
if ($loopbackKey -and $loopbackKey -ne "true") {
    throw ".wslconfig already sets hostAddressLoopback=$loopbackKey; change it to true yourself (this script will not overwrite a setting you chose)."
}

$needMirrored = $existingKey -ne "mirrored"
# Under mirrored networking the SFU advertises the host's own LAN address as its
# media candidate. Without hostAddressLoopback the Linux side treats that address
# as local (`ip route get <lan>` -> `local ... dev lo`), so its STUN replies loop
# back inside WSL and a browser on this same host never completes ICE - the
# symptom the e2e pre-flight (scripts/e2e.ps1) reports. A phone over the real LAN
# is unaffected; the key is harmless when unused.
$needLoopback = $loopbackKey -ne "true"

if (-not $needMirrored -and -not $needLoopback) {
    Write-Host "wslconfig     : networkingMode=mirrored and hostAddressLoopback=true already present; no change"
} else {
    if (-not $script:backupMade -and (Test-Path -LiteralPath $wslconfig)) {
        $script:backupMade = $true
        Show-Action "back up .wslconfig -> $backup"
        if (-not $WhatIf) { Copy-Item -LiteralPath $wslconfig -Destination $backup }
    } elseif ($script:backupMade) {
        Show-Action "keep existing .wslconfig backup $backup"
    }

    $out = [System.Collections.Generic.List[string]]::new()
    foreach ($l in $lines) { $out.Add($l) }
    if ($needMirrored) {
        Show-Action "add networkingMode=mirrored under [wsl2] in $wslconfig"
        Add-WslKey $out "wsl2" "networkingMode=mirrored"
    }
    if ($needLoopback) {
        Show-Action "add hostAddressLoopback=true under [experimental] in $wslconfig"
        Add-WslKey $out "experimental" "hostAddressLoopback=true"
    }
    if (-not $WhatIf) { Set-Content -LiteralPath $wslconfig -Value ([string[]]$out) -Encoding ASCII }
}

# --- 2. the two firewalls, the narrow rules -----------------------------------

$rules = Get-LanRules -AllowPlainHttp:$AllowPlainHttp
$wslId = Get-WslCreatorId
Write-Host "WSL VMCreator : $wslId"
Write-Host ""

$display = "OpenRoom LAN"
$description = "OpenRoom dev LAN: lets a phone on the local subnet reach openroomd. Private profile, local subnet only."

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
$localConfig = Join-Path $repoRoot "openroomd.local.toml"
$cert = ToWslPath (Join-Path $env:LOCALAPPDATA "mkcert\openroom\dev.pem")
$key = ToWslPath (Join-Path $env:LOCALAPPDATA "mkcert\openroom\dev-key.pem")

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
max_room_participants = 50
max_live_rooms_per_user = 2
max_meeting_duration_secs = 108000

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
Write-Host "  2. wsl --shutdown                          # apply the .wslconfig changes"
Write-Host "  3. .\scripts\lan-verify.ps1                # from Windows: HTTPS + media port + candidate"
Write-Host ""
Write-Host "Revert with .\scripts\lan-revert.ps1 (elevated), then wsl --shutdown."