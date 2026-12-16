#Requires -Version 5.1
<#
.SYNOPSIS
  Build the MSVC release `openroomd.exe` the HD browser gate boots, and prove it is HEAD's.

.DESCRIPTION
  The `-Full` browser tier's `e2e-plain` and `e2e-drill` steps run against
  `scripts/e2e.ps1 -NativeServer`. The WSL2 NAT hop pins a publisher's
  `availableOutgoingBitrate` at ~114 kbps (`docs/perf/raw/bwe-native-ab-2026-11-29.txt`),
  which cannot carry the drill's HD premise (`web/e2e/ridswitch.spec.ts` asserts a
  >=1000 px baseline); loopback has no hop. That venue boots the MSVC Windows
  `openroomd.exe`, which is not the binary `scripts/binary-sha.sh` checks (that one is
  the WSL release build under `$HOME`), so this script builds it and applies the
  same HEAD proof to it: a warm `target\x86_64-pc-windows-msvc` can hold a openroomd
  from an older commit, and "the gate passed" must describe the committed code.

  `vcvars64.bat` is located with `vswhere` (the Build Tools install) rather than a
  hardcoded path. The build uses the pinned MSVC toolchain: `rust-toolchain.toml`
  names the channel and the `<channel>-x86_64-pc-windows-msvc` toolchain carries
  the target's std.

.PARAMETER Target
  The Rust target triple. Default `x86_64-pc-windows-msvc`.
#>
[CmdletBinding()]
param([string]$Target = "x86_64-pc-windows-msvc")

# Cargo writes progress to stderr; with 'Stop' PowerShell 5.1 would turn every
# such line into a terminating error. Judge by exit code instead.
$ErrorActionPreference = "Continue"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# --- the MSVC environment (link.exe and friends) -----------------------------
$vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
$vsPath = ""
if (Test-Path $vswhere) {
  $vsPath = (& $vswhere -latest -products * `
    -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 `
    -property installationPath 2>$null | Select-Object -First 1)
}
if (-not $vsPath) { $vsPath = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools" }
$vcvars = Join-Path $vsPath "VC\Auxiliary\Build\vcvars64.bat"
if (-not (Test-Path $vcvars)) {
  throw "vcvars64.bat not found under '$vsPath'; install the VS Build Tools C++ workload"
}
Write-Output "vcvars: $vcvars"
cmd /c "`"$vcvars`" >nul 2>&1 && set" | ForEach-Object {
  if ($_ -match '^([^=]+)=(.*)$') { Set-Item -Path "env:$($matches[1])" -Value $matches[2] }
}

# --- the pinned toolchain -----------------------------------------------------
$channel = "1.100.0"
$tcFile = Join-Path $root "rust-toolchain.toml"
if (Test-Path $tcFile) {
  $m = [regex]::Match((Get-Content $tcFile -Raw), 'channel\s*=\s*"([^"]+)"')
  if ($m.Success) { $channel = $m.Groups[1].Value }
}
$toolchain = "$channel-x86_64-pc-windows-msvc"

$head = (& git rev-parse HEAD).Trim()
Write-Output "HEAD=$head"

& cargo "+$toolchain" build --release -p openroomd --target $Target 2>&1 |
  Select-Object -Last 5
$rc = $LASTEXITCODE
Write-Output "BUILD_RC=$rc"
if ($rc -ne 0) { exit $rc }

# --- the HEAD proof ------------------------------------------------------------
# `openroomd --version` prints the sha its build.rs stamped; `build.rs` watches
# `.git/HEAD` and the ref, so a warm target restamps on a new commit — this check
# is what makes that a promise instead of a hope.
$exe = Join-Path $root "target\$Target\release\openroomd.exe"
if (-not (Test-Path $exe)) { throw "no openroomd.exe at $exe after a successful build" }
$line = (& $exe --version 2>&1 | Select-Object -First 1)
Write-Output "binary: $line"
$m = [regex]::Match("$line", '\(git ([0-9a-fA-F]{7,40})\)')
if (-not $m.Success) {
  Write-Output "native-openroomd: FAIL (reports no git SHA; rebuild)"
  exit 1
}
if ($m.Groups[1].Value -ne $head) {
  Write-Output "native-openroomd: FAIL (built from $($m.Groups[1].Value), HEAD is $head; rebuild)"
  exit 1
}
Write-Output "native-openroomd: PASS (built from $head)"
exit 0
