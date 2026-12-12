<#
.SYNOPSIS
    Physical page map check that needs administrator rights: scans and
    captures the result. Run it in a PowerShell opened with "Run as administrator".
.DESCRIPTION
    Uses the debug build (run cargo build first), then runs verify-pfnmap.ps1 -Scan, which starts
    memwarden once per view (usage, cells, single program), lets each scan
    (read-only queries, a few seconds), captures the window to
    reports\pfnmap\admin-*.png and stops it. Takes about 3 minutes; no mouse
    or keyboard input is needed. Close any running memwarden first.
.EXAMPLE
    & E:\memwarden\scripts\verify-pfnmap-admin.ps1
#>
#Requires -RunAsAdministrator
param([string] $Lang = 'zh-TW')
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$exe = Join-Path $root 'target\debug\memwarden.exe'
if (-not (Test-Path $exe)) { throw "Build first: cargo build (expected $exe)" }
# A fresh PowerShell process: Add-Type types stay loaded in a session, so a
# second run in the same window would clash with an older definition.
$shell = (Get-Process -Id $PID).Path
& $shell -NoProfile -File (Join-Path $PSScriptRoot 'verify-pfnmap.ps1') -Exe $exe -Lang $Lang -Scan
if ($LASTEXITCODE -ne 0) { throw "verify-pfnmap.ps1 failed (exit code $LASTEXITCODE)" }
"Screenshots: $(Join-Path $root 'reports\pfnmap')"
