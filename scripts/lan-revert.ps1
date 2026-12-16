#Requires -Version 5.1
<#
.SYNOPSIS
  Undo scripts/lan-setup.ps1: remove its firewall rules and restore .wslconfig.

.DESCRIPTION
  Removes exactly the rules whose name starts with the shared prefix, from both
  firewall stores, and restores the .wslconfig backup that setup recorded (or
  the newest .wslconfig.openroom-bak-* if the state file is gone). It does NOT
  run `wsl --shutdown`; it tells you to.

  A `.wslconfig` that already had networkingMode=mirrored before setup is left
  alone: setup made no backup in that case, so there is nothing to restore.

.PARAMETER WhatIf
  Print the plan and make no change.

.EXAMPLE
  .\scripts\lan-revert.ps1 -WhatIf

.EXAMPLE
  .\scripts\lan-revert.ps1
#>
param([switch]$WhatIf)

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "lan-common.ps1")

function Show-Action([string]$text) {
    if ($WhatIf) { Write-Host "[WhatIf] $text" -ForegroundColor Cyan }
    else { Write-Host $text }
}

if (-not $WhatIf -and -not (Test-Elevated)) {
    throw "run this from an elevated PowerShell: removing firewall rules needs it. (-WhatIf works unelevated.)"
}

$stateFile = Join-Path (Join-Path $env:LOCALAPPDATA "OpenRoom") "lan-state.json"
$state = if (Test-Path -LiteralPath $stateFile) { Get-Content -LiteralPath $stateFile -Raw | ConvertFrom-Json } else { $null }

# --- firewall rules -----------------------------------------------------------

$winRules = @(Get-NetFirewallRule -ErrorAction SilentlyContinue |
    Where-Object { $_.DisplayName -like "$LanRulePrefix*" })
$hvRules = @(Get-NetFirewallHyperVRule -ErrorAction SilentlyContinue |
    Where-Object { $_.DisplayName -like "$LanRulePrefix*" })

Write-Host "Windows Defender Firewall rules to remove: $($winRules.Count)"
foreach ($r in $winRules) {
    Show-Action "  Remove-NetFirewallRule -Name $($r.Name) ($($r.DisplayName))"
    if (-not $WhatIf) { $r | Remove-NetFirewallRule }
}
Write-Host "Hyper-V firewall rules to remove: $($hvRules.Count)"
foreach ($r in $hvRules) {
    Show-Action "  Remove-NetFirewallHyperVRule -Name $($r.Name) ($($r.DisplayName))"
    if (-not $WhatIf) { $r | Remove-NetFirewallHyperVRule }
}

# --- .wslconfig ---------------------------------------------------------------

$wslconfig = if ($state) { $state.wslConfig } else { Join-Path $env:USERPROFILE ".wslconfig" }
$backup = if ($state -and $state.backup) {
    $state.backup
} else {
    $newest = Get-ChildItem -LiteralPath (Split-Path -Parent $wslconfig) -Filter ".wslconfig.openroom-bak-*" -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1
    if ($newest) { $newest.FullName } else { $null }
}

Write-Host ""
if ($backup -and (Test-Path -LiteralPath $backup)) {
    Show-Action "restore $backup -> $wslconfig"
    if (-not $WhatIf) { Copy-Item -LiteralPath $backup -Destination $wslconfig -Force }
} else {
    Write-Host "No recorded .wslconfig backup: leaving $wslconfig as it is."
    Write-Host "(If setup added networkingMode=mirrored and made no backup, this machine already had it.)"
}

if (-not $WhatIf) {
    Remove-Item -LiteralPath $stateFile -ErrorAction SilentlyContinue
}
if ($state -and $state.localConfig -and (Test-Path -LiteralPath $state.localConfig)) {
    Write-Host ""
    Write-Host "Kept $($state.localConfig) (an untracked config; delete it if you no longer want it)."
}

Write-Host ""
Write-Host "Now apply the networking change:"
Write-Host "  wsl --shutdown"
Write-Host "Then start WSL again; it comes back on the default (NAT) networking."