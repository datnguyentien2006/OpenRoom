<#
    Hard KPI gate, Windows/MSVC entry point (W2-L14). Downloads nothing:
    runs scripts/kpi_gate.py under vcvars64 so the pinned MSVC toolchain
    links. Exit code is the Python gate's (non-zero on any KPI breach).
    The fast-tier gate (scripts/gate.ps1) wires the same runner in WSL
    debug mode; this wrapper is the release windows-msvc tier:
      .\scripts\kpi-gate.ps1                      # release + binaries
      .\scripts\kpi-gate.ps1 -NoBinaries          # probes only
# >
[CmdletBinding()]
param(
    [ValidateSet('debug', 'release')][string]$Profile = 'release',
    [string]$ReceiptOut = 'docs/perf/kpi-latest.json',
    [switch]$NoBinaries
)
$ErrorActionPreference = 'Continue'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
$vcvars = 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat'
if (-not (Test-Path $vcvars)) { Write-Error "vcvars64.bat not found at $vcvars"; exit 2 }
$binFlag = if ($NoBinaries) { '' } else { '--check-binaries' }
$cmd = "`"$vcvars`" >nul 2>&1 && python scripts\kpi_gate.py --profile $Profile --platform windows-msvc $binFlag --receipt-out $ReceiptOut"
cmd /c $cmd
exit $LASTEXITCODE
