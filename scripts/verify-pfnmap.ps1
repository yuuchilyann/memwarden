<#
.SYNOPSIS
    Verifies the physical page map window: starts memwarden once per state
    (view and pinned cell), waits until it shows that state, captures it, and
    stops it again.
.DESCRIPTION
    The state comes from verification-only environment variables, set for the
    started process only:
      MEMWARDEN_PFNMAP_VERIFY = open | scan   window open at start (scan: also scans, when elevated)
      MEMWARDEN_PFNMAP_VIEW   = program[:N]   single-program view of program N after the scan
      MEMWARDEN_PFNMAP_HOVER  = col,row       cell shown in the side panel, as if hovered
    With them memwarden pins the window, shows draw timings, ignores the real
    mouse over the map and ends its window title with the map's state, e.g.
    "memwarden [pfnmap scanned program:0 cell:20,30]". The script waits for
    the expected state instead of a fixed time and reports what it saw.
    Without the variables memwarden behaves as usual.

    Captures use PrintWindow, so only memwarden's window is captured. They
    contain this machine's process names and go to reports\pfnmap\ (ignored
    by git). Each scan is read-only and takes a few seconds.

    -Scan needs an elevated PowerShell (see verify-pfnmap-admin.ps1).
    -DryRun runs every state, program views included, without scanning, to
    check the flow with normal rights.
    Exit code 0 when every state was reached, 1 otherwise.
.EXAMPLE
    .\scripts\verify-pfnmap.ps1 -DryRun
.EXAMPLE
    .\scripts\verify-pfnmap.ps1 -Scan -Lang en
#>
param(
    [string] $Exe = (Join-Path $PSScriptRoot '..\target\debug\memwarden.exe'),
    [string] $OutDir = (Join-Path $PSScriptRoot '..\reports\pfnmap'),
    [string] $Lang = 'zh-TW',
    [switch] $Scan,
    [switch] $DryRun,
    # Longest wait for the window, and for the scan to finish.
    [int] $WindowTimeout = 30,
    [int] $ScanTimeout = 90,
    # Cells for the side panel, as column,row of the 64 x 64 grid.
    [string[]] $Cells = @('20,30', '45,50', '30,62'),
    # Programs (largest first) for the single-program view.
    [int[]] $Programs = @(0, 1)
)
$ErrorActionPreference = 'Stop'
if ($Scan -and $DryRun) { throw 'Use -Scan or -DryRun, not both.' }

Add-Type -AssemblyName System.Drawing
# A name of its own, defined once per session: Add-Type cannot redefine a type.
if (-not ('MemwardenPfnCapture' -as [type])) {
    Add-Type @"
using System; using System.Runtime.InteropServices;
public static class MemwardenPfnCapture {
    public struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out Rect r);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
}
"@
}
[MemwardenPfnCapture]::SetProcessDPIAware() | Out-Null
$OutDir = (New-Item -ItemType Directory -Force $OutDir).FullName
$Exe = (Resolve-Path $Exe).Path

$elevated = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
if ($Scan -and -not $elevated) { throw '-Scan needs an elevated PowerShell (Run as administrator).' }
$tag = if ($Scan) { 'admin' } elseif ($DryRun) { 'dryrun' } else { 'normal' }
"exe $Exe (built $((Get-Item $Exe).LastWriteTime)), elevated: $elevated, mode: $tag"
$handsOff = '執行中請勿操作或關閉 memwarden 視窗（包括「實體分頁地圖」視窗），也不要另外開啟 memwarden。 / Do not touch or close memwarden while this runs.'
Write-Host $handsOff -ForegroundColor Yellow

# A second memwarden shows no window, so none may be running. Only processes
# this script started are ever stopped.
$others = @(Get-Process memwarden -ErrorAction SilentlyContinue)
if ($others) {
    throw "memwarden is already running (PID $($others.Id -join ', ')). Close it first, then run this script again."
}

# One memwarden per state: name, view, cell (empty for none).
$states = @(, @('01-usage', '', ''))
$n = 2
foreach ($c in $Cells) { $states += , @(('{0:D2}-usage-cell-{1}' -f $n, ($c -replace ',', 'x')), '', $c); $n++ }
if ($Scan -or $DryRun) {
    foreach ($p in $Programs) {
        $states += , @(('{0:D2}-program{1}' -f $n, $p), "program:$p", ''); $n++
        $states += , @(('{0:D2}-program{1}-cell-{2}' -f $n, $p, ($Cells[0] -replace ',', 'x')), "program:$p", $Cells[0]); $n++
    }
}

function Get-Title($proc) { $proc.Refresh(); $proc.MainWindowTitle }

# A stopped memwarden stays in the process list for a moment while it shuts
# down (Wait-Process already considers it gone), so wait until it has left.
function Wait-Gone([int] $id, [int] $seconds = 20) {
    $deadline = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $deadline) {
        if (-not (Get-Process memwarden -ErrorAction SilentlyContinue | Where-Object Id -eq $id)) { return $true }
        Start-Sleep -Milliseconds 200
    }
    $false
}

$results = @()
foreach ($s in $states) {
    $name, $view, $cell = $s
    # What the title must say before the capture; without rights the outline
    # is marked "not-elevated".
    $want = if ($Scan) { 'scanned' } else { 'outline' }
    $rest = ''
    if ($Scan -and $view) { $rest += " $view" }
    if ($cell) { $rest += " cell:$cell" }
    $pattern = '\[pfnmap ' + $want + $(if (-not $Scan) { '( not-elevated)?' }) + [regex]::Escape($rest) + '( autoscan:\S+)?\]'
    $want += $rest

    $still = @(Get-Process memwarden -ErrorAction SilentlyContinue)
    if ($still) {
        $results += [pscustomobject]@{ State = $name; Ok = $false; Detail = "skipped: memwarden PID $($still.Id -join ', ') is running" }
        "$name : skipped, memwarden PID $($still.Id -join ', ') is still running"
        continue
    }

    $env:MEMWARDEN_LANG = $Lang
    $env:MEMWARDEN_PFNMAP_VERIFY = if ($Scan) { 'scan' } else { 'open' }
    if ($view) { $env:MEMWARDEN_PFNMAP_VIEW = $view }
    if ($cell) { $env:MEMWARDEN_PFNMAP_HOVER = $cell }
    Write-Host "$name : starting memwarden. $handsOff" -ForegroundColor Yellow
    $proc = Start-Process $Exe -PassThru
    Remove-Item Env:MEMWARDEN_LANG, Env:MEMWARDEN_PFNMAP_VERIFY
    Remove-Item Env:MEMWARDEN_PFNMAP_VIEW, Env:MEMWARDEN_PFNMAP_HOVER -ErrorAction SilentlyContinue
    $ok = $false; $detail = ''
    try {
        # The window, then the expected state in its title.
        $deadline = (Get-Date).AddSeconds($WindowTimeout)
        while ((Get-Date) -lt $deadline -and $proc.MainWindowHandle -eq [IntPtr]::Zero -and -not $proc.HasExited) {
            Start-Sleep -Milliseconds 500; $proc.Refresh()
        }
        $why = '可能是視窗被關閉，或有其他 memwarden 在執行（第二個 memwarden 不會顯示視窗） / it may have been closed, or another memwarden is running'
        if ($proc.HasExited) { throw "memwarden exited (code $($proc.ExitCode)): $why" }
        if ($proc.MainWindowHandle -eq [IntPtr]::Zero) { throw "memwarden has no window after $WindowTimeout s: $why" }
        $deadline = (Get-Date).AddSeconds($(if ($Scan) { $ScanTimeout } else { $WindowTimeout }))
        $title = Get-Title $proc
        while ((Get-Date) -lt $deadline -and $title -notmatch $pattern -and $title -notmatch 'error-|no-ranges') {
            Start-Sleep -Milliseconds 500; $title = Get-Title $proc
        }
        # Let the first samples and the map settle.
        Start-Sleep 3
        $title = Get-Title $proc
        if ($proc.HasExited) { throw "memwarden exited before the capture: $why" }
        $ok = $title -match $pattern
        $detail = if ($ok) { "reached '$want'" } elseif ($title -match 'outline' -and $title -match 'autoscan:started') {
            "expected '$want', window title '$title': the scan started but its result is gone (was the map window closed?)"
        } elseif ($title -notmatch 'pfnmap') {
            "title '$title' has no map state: MEMWARDEN_PFNMAP_VERIFY did not reach memwarden"
        } else { "expected '$want', window title '$title'" }

        $h = $proc.MainWindowHandle
        $r = New-Object MemwardenPfnCapture+Rect; [MemwardenPfnCapture]::GetWindowRect($h, [ref]$r) | Out-Null
        $bmp = New-Object Drawing.Bitmap ($r.Right - $r.Left), ($r.Bottom - $r.Top)
        $g = [Drawing.Graphics]::FromImage($bmp); $hdc = $g.GetHdc()
        [MemwardenPfnCapture]::PrintWindow($h, $hdc, 2) | Out-Null   # PW_RENDERFULLCONTENT
        $g.ReleaseHdc($hdc)
        $out = Join-Path $OutDir "$tag-$Lang-$name.png"
        $bmp.Save($out); $g.Dispose(); $bmp.Dispose()
        $proc.Refresh()
        $detail += ('; {0} (private {1:N1} MB)' -f (Split-Path $out -Leaf), ($proc.PrivateMemorySize64 / 1MB))
    } catch {
        $detail = "failed: $($_.Exception.Message)"
    } finally {
        if (-not $proc.HasExited) { Stop-Process -Id $proc.Id -Confirm:$false -ErrorAction SilentlyContinue }
        # The next memwarden must not start before this one is gone.
        if (-not (Wait-Gone $proc.Id)) { $detail += "; PID $($proc.Id) did not exit within 20 s" }
    }
    $results += [pscustomobject]@{ State = $name; Ok = $ok; Detail = $detail }
    '{0} : {1} - {2}' -f $name, $(if ($ok) { 'OK' } else { 'FAILED' }), $detail
}

$failed = @($results | Where-Object { -not $_.Ok })
''
"{0} of {1} states reached. Screenshots in {2}" -f ($results.Count - $failed.Count), $results.Count, $OutDir
if ($failed) { exit 1 }
