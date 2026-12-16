#Requires -Version 5.1
<#
.SYNOPSIS
  Re-issue the dev TLS leaf so its SAN carries the detected LAN address.

.DESCRIPTION
  Uses the machine's existing mkcert CA (docs/adr/0012). It does NOT run
  `mkcert -install` and does NOT touch the Windows trust store. The leaf and
  its key stay in %LOCALAPPDATA%\mkcert\openroom, outside the repo, and the old
  pair is backed up first.

  The SAN is additive: localhost, 127.0.0.1, ::1, the LAN address (so a phone
  can verify it) and the WSL eth0 address (so `scripts/e2e.ps1 -Tls` keeps
  working in NAT and mirrored mode alike). Duplicates are removed.

.PARAMETER WhatIf
  Print the command and change nothing.

.PARAMETER LanIp
  Override the detected LAN address (default: the interface with the default
  route, via scripts/lan-common.ps1).

.EXAMPLE
  .\scripts\dev-cert.ps1 -WhatIf

.EXAMPLE
  .\scripts\dev-cert.ps1
#>
param(
    [switch]$WhatIf,
    [string]$LanIp = "",
    [string]$Distro = "Ubuntu-24.04"
)

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "lan-common.ps1")

$mkcert = (Get-Command mkcert -ErrorAction SilentlyContinue).Source
if (-not $mkcert) {
    $hit = Get-ChildItem -Path (Join-Path $env:LOCALAPPDATA "Microsoft\WinGet\Packages") -Recurse -Filter "mkcert.exe" -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if ($hit) { $mkcert = $hit.FullName }
}
if (-not $mkcert) {
    throw "mkcert not found. Install it (winget install FiloSottile.mkcert) first; this script will not fabricate a CA."
}

if (-not $LanIp) { $LanIp = (Get-LanTarget).Address }

$wslIp = (& wsl.exe -d $Distro -- hostname -I 2>$null) -split '\s+' | Where-Object { $_ } | Select-Object -First 1

$names = @("localhost", "127.0.0.1", "::1", $LanIp)
if ($wslIp) { $names += $wslIp }
$names = $names | Select-Object -Unique

$dir = Join-Path $env:LOCALAPPDATA "mkcert\openroom"
$cert = Join-Path $dir "dev.pem"
$key = Join-Path $dir "dev-key.pem"
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"

# mkcert on Windows keeps its CA under %LOCALAPPDATA%\mkcert; pin it explicitly
# so this cannot accidentally use a different CA.
$env:CAROOT = Join-Path $env:LOCALAPPDATA "mkcert"
if (-not (Test-Path -LiteralPath (Join-Path $env:CAROOT "rootCA.pem"))) {
    throw "no mkcert CA at $env:CAROOT\rootCA.pem; refusing to create a new one silently."
}

Write-Host "mkcert      : $mkcert"
Write-Host "CAROOT      : $env:CAROOT"
Write-Host "LAN address : $LanIp"
Write-Host "SANs        : $($names -join ', ')"
Write-Host ""

if ($WhatIf) {
    if (Test-Path -LiteralPath $cert) { Write-Host "[WhatIf] back up $cert -> $cert.openroom-bak-$stamp" }
    if (Test-Path -LiteralPath $key) { Write-Host "[WhatIf] back up $key -> $key.openroom-bak-$stamp" }
    Write-Host "[WhatIf] & `"$mkcert`" -cert-file `"$cert`" -key-file `"$key`" $($names -join ' ')"
    exit 0
}

New-Item -ItemType Directory -Force -Path $dir | Out-Null
if (Test-Path -LiteralPath $cert) { Copy-Item -LiteralPath $cert -Destination "$cert.openroom-bak-$stamp" }
if (Test-Path -LiteralPath $key) { Copy-Item -LiteralPath $key -Destination "$key.openroom-bak-$stamp" }

& $mkcert -cert-file $cert -key-file $key @names
if ($LASTEXITCODE -ne 0) { throw "mkcert failed with exit code $LASTEXITCODE" }

# Read back what was written, so the report is the certificate's own SAN list
# and not a guess from the arguments.
$x = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new((Resolve-Path $cert).Path)
$san = ($x.Extensions | Where-Object { $_.Oid.FriendlyName -match 'Subject Alternative Name' } | Select-Object -First 1)
Write-Host ""
Write-Host "issued      : $($x.Subject)"
Write-Host "issuer      : $($x.Issuer)"
Write-Host "not after   : $($x.NotAfter.ToString('u'))"
if ($san) { Write-Host "SAN         : $($san.Format($false))" }
Write-Host ""
Write-Host "Files kept outside the repo: $cert , $key"
Write-Host "No trust store was touched. A phone still needs rootCA.pem installed once (see docs/network/lan-setup-howto.md)."