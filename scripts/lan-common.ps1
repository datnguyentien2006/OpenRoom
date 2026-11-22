# Shared pieces of the LAN scripts (setup, revert, verify).
#
# One definition of "this machine's LAN target" and "the exact rule set" is what
# lets setup and revert agree on what to add and what to remove: a re-run after
# the network changes replaces the old rules instead of stacking new ones, and
# revert removes exactly what setup created. Nothing here is elevated and
# nothing here writes anything.

$LanRulePrefix = "ZoomRS-LAN"

# The interface that carries the default route: the one a phone on the LAN would
# have to reach. Detected at run time, never hardcoded — the hotspot subnet here
# is 172.20.10.0/28 today and a normal router Wi-Fi would be 192.168.x tomorrow.
function Get-LanTarget {
    $cfg = Get-NetIPConfiguration |
        Where-Object { $_.IPv4DefaultGateway -and $_.IPv4Address } |
        Select-Object -First 1
    if (-not $cfg) {
        throw "no interface has an IPv4 default gateway; connect to a network first"
    }
    $addr = @($cfg.IPv4Address)[0]
    $ip = $addr.IPAddress
    $prefix = [int]$addr.PrefixLength
    $gw = @($cfg.IPv4DefaultGateway)[0].NextHop
    [pscustomobject]@{
        IfAlias = $cfg.InterfaceAlias
        Address = $ip
        Prefix  = $prefix
        Gateway = $gw
        Subnet  = Get-NetworkCidr $ip $prefix
    }
}

# The network address of `ip`/`prefix` in dotted CIDR form, e.g. 172.20.10.0/28.
function Get-NetworkCidr([string]$ip, [int]$prefix) {
    $bytes = [System.Net.IPAddress]::Parse($ip).GetAddressBytes()
    $net = New-Object byte[] 4
    for ($i = 0; $i -lt 4; $i++) {
        $bits = [Math]::Max(0, [Math]::Min(8, $prefix - $i * 8))
        $mask = if ($bits -eq 0) { 0 } else { 256 - (1 -shl (8 - $bits)) }
        $net[$i] = $bytes[$i] -band $mask
    }
    return ("{0}/{1}" -f ([System.Net.IPAddress]::new($net).ToString()), $prefix)
}

# The Hyper-V firewall's WSL VMCreatorId, queried rather than assumed; the
# documented constant is the fallback so the script still works on a build whose
# query returns nothing.
function Get-WslCreatorId {
    $creator = Get-NetFirewallHyperVVMCreator -ErrorAction SilentlyContinue |
        Where-Object { $_.FriendlyName -eq "WSL" } |
        Select-Object -First 1
    if ($creator) { return $creator.VMCreatorId }
    return "{40E0AC32-46A5-438A-A0B2-2B479E8F2E90}"
}

# The rules the LAN needs, exactly: HTTPS/WSS (8443), the SFU's UDP media port
# (7000), and plain HTTP (8080) for the Android-Chrome quick path the howto
# documents. Plain HTTP carries the room passcode and the participant token in
# clear text over the LAN, so `-HttpsOnly` drops that rule when the phone test
# does not need it. Each rule is named with the shared prefix so revert can
# remove exactly what setup added.
function Get-LanRules {
    param([switch]$HttpsOnly)
    $rules = @(
        [pscustomobject]@{ Name = "$LanRulePrefix-Tcp-8443"; Protocol = "TCP"; Port = "8443"; What = "HTTPS/WSS" }
        [pscustomobject]@{ Name = "$LanRulePrefix-Udp-7000"; Protocol = "UDP"; Port = "7000"; What = "SFU media" }
    )
    if (-not $HttpsOnly) {
        $rules += [pscustomobject]@{ Name = "$LanRulePrefix-Tcp-8080"; Protocol = "TCP"; Port = "8080"; What = "plain HTTP (Android Chrome flag)" }
    }
    return $rules
}

function Test-Elevated {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    return ([Security.Principal.WindowsPrincipal]$id).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

# A Windows path as WSL sees it, for a config file zoomd (running in WSL) reads.
function ToWslPath([string]$p) {
    $q = $p -replace '\\', '/'
    if ($q -match '^([A-Za-z]):/(.*)$') { $q = "/mnt/" + $Matches[1].ToLower() + "/" + $Matches[2] }
    return $q
}
