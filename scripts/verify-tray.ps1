<#
.SYNOPSIS
    Checks "Close to tray" (M12) on a real desktop without the mouse.
.DESCRIPTION
    Starts memwarden itself (never touches a memwarden it did not start; refuses
    to run while one is running), with the journal on for this run only and
    written to a new temporary folder (MEMWARDEN_JOURNAL_DIR), so the user's
    journal and saved settings stay as they are.

    Run 1, "Close to tray" on: X (WM_CLOSE) hides the window and creates the
    tray window; CPU and private memory are measured while hidden; it stays
    hidden long enough for a 5-minute journal record; a left click on the icon
    (the shell's NIN_SELECT callback) shows the window again; X hides it again;
    TaskbarCreated (Explorer restarting) is sent; "Exit" from the icon's menu
    (WM_COMMAND 2) exits and the closing journal record is written.
    Run 2, "Close to tray" off: X exits as before, with a closing record.
    Then one screenshot of the one-time explanation per language.

    Prints OK / FAILED per step and exits with 1 when something failed.
    Do not use or close the memwarden windows while it runs.
.EXAMPLE
    .\scripts\verify-tray.ps1 -Exe .\target\release\memwarden.exe -OutDir .\reports\tray
#>
param(
    [string] $Exe = '.\target\debug\memwarden.exe',
    [string] $OutDir = '.\reports\tray',
    [int] $HiddenSeconds = 330,
    [string] $Lang = 'zh-TW',
    [string[]] $HintLangs = @('zh-TW', 'en', 'ja', 'ko')
)
$ErrorActionPreference = 'Stop'

if (Get-Process memwarden -ErrorAction SilentlyContinue) {
    Write-Output 'Another memwarden is running. Close it first; this script never stops a memwarden it did not start.'
    exit 2
}

Add-Type @"
using System; using System.Text; using System.Runtime.InteropServices;
public static class MemwardenTrayVerify {
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern uint RegisterWindowMessage(string s);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out Rect r);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    public struct Rect { public int Left, Top, Right, Bottom; }
    public static IntPtr FindTray(int pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p != pid) return true;
            var s = new StringBuilder(64); GetClassName(h, s, 64);
            if (s.ToString() == "memwarden-tray") { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
}
"@
Add-Type -AssemblyName System.Drawing
[MemwardenTrayVerify]::SetProcessDPIAware() | Out-Null

$Exe = (Resolve-Path $Exe).Path
$OutDir = (New-Item -ItemType Directory -Force $OutDir).FullName
$journal = Join-Path $env:TEMP ("memwarden-tray-verify-" + (Get-Date -Format 'yyyyMMdd-HHmmss'))
New-Item -ItemType Directory $journal | Out-Null
$script:failed = 0
$WM_APP_TRAY = 0x8001          # WM_APP + 1, the icon's callback message
$NIN_SELECT = 0x10400          # NIN_SELECT with icon ID 1 in the high word
$WM_COMMAND = 0x0111
$MENU_QUIT = 2

function Check($name, [bool] $ok, $detail = '') {
    if ($ok) { Write-Output "OK      $name $detail" } else { Write-Output "FAILED  $name $detail"; $script:failed++ }
}

function Start-Memwarden($trayFlags, $lang, $log) {
    $env:MEMWARDEN_LANG = $lang
    $env:MEMWARDEN_JOURNAL_DIR = $journal
    $env:MEMWARDEN_JOURNAL_VERIFY = 'on'
    $env:MEMWARDEN_TRAY_VERIFY = $trayFlags
    try {
        $p = Start-Process $Exe -PassThru -RedirectStandardError $log
    } finally {
        Remove-Item Env:MEMWARDEN_LANG, Env:MEMWARDEN_JOURNAL_DIR, Env:MEMWARDEN_JOURNAL_VERIFY, Env:MEMWARDEN_TRAY_VERIFY
    }
    for ($i = 0; $i -lt 60 -and $p.MainWindowHandle -eq 0; $i++) { Start-Sleep -Milliseconds 500; $p.Refresh() }
    # The first sample and a few frames.
    Start-Sleep 12
    $p.Refresh()
    return $p
}

function Save-Window($hwnd, $path) {
    $r = New-Object MemwardenTrayVerify+Rect
    [MemwardenTrayVerify]::GetWindowRect($hwnd, [ref]$r) | Out-Null
    $bmp = New-Object Drawing.Bitmap ($r.Right - $r.Left), ($r.Bottom - $r.Top)
    $g = [Drawing.Graphics]::FromImage($bmp)
    $hdc = $g.GetHdc()
    [MemwardenTrayVerify]::PrintWindow($hwnd, $hdc, 2) | Out-Null
    $g.ReleaseHdc($hdc)
    $bmp.Save($path)
    $g.Dispose(); $bmp.Dispose()
    Write-Output "        saved $path"
}

function Get-Kinds {
    Get-ChildItem $journal -Filter *.jsonl -ErrorAction SilentlyContinue |
        Get-Content | Where-Object { $_.Trim() } | ForEach-Object { ($_ | ConvertFrom-Json).kind }
}

function Wait-Exit($p, $seconds) {
    for ($i = 0; $i -lt $seconds * 4 -and -not $p.HasExited; $i++) { Start-Sleep -Milliseconds 250 }
    return $p.HasExited
}

function Stop-Own($p) {
    if (-not $p.HasExited) { Stop-Process -Id $p.Id -Confirm:$false }
    # Listed by name a little longer than by ID while it closes.
    for ($i = 0; $i -lt 40 -and (Get-Process memwarden -ErrorAction SilentlyContinue); $i++) { Start-Sleep -Milliseconds 250 }
}

Write-Output "Journal for this run: $journal"
Write-Output 'Do not use or close the memwarden windows while this runs.'

# ---------- run 1: close to tray on ----------
$log1 = Join-Path $journal 'run1-stderr.txt'
$p = Start-Memwarden 'on,hinted' $Lang $log1
$hwnd = $p.MainWindowHandle
Check 'window shown' ($hwnd -ne 0 -and [MemwardenTrayVerify]::IsWindowVisible($hwnd))
Save-Window $hwnd (Join-Path $OutDir "visible-$Lang.png")

$p.CloseMainWindow() | Out-Null
Start-Sleep 3
$p.Refresh()
$tray = [MemwardenTrayVerify]::FindTray($p.Id)
Check 'X hides the window' (-not $p.HasExited -and -not [MemwardenTrayVerify]::IsWindowVisible($hwnd))
Check 'tray window exists' ($tray -ne [IntPtr]::Zero)
Check 'icon added' ((Get-Content $log1 -Raw) -match 'tray: hidden')

$cpu0 = $p.TotalProcessorTime
$t0 = Get-Date
Start-Sleep 60
$p.Refresh()
$cpu = ($p.TotalProcessorTime - $cpu0).TotalSeconds
$wall = ((Get-Date) - $t0).TotalSeconds
$priv = $p.PrivateMemorySize64 / 1MB
Write-Output ("MEASURE hidden 60 s: CPU {0:N2} s ({1:N2}% of one core), private {2:N1} MB, working set {3:N1} MB" -f $cpu, (100 * $cpu / $wall), $priv, ($p.WorkingSet64 / 1MB))
Check 'private memory under 160 MB while hidden' ($priv -lt 160) ("({0:N1} MB)" -f $priv)

$waited = [int]((Get-Date) - $t0).TotalSeconds + 3
if ($HiddenSeconds -gt $waited) { Start-Sleep ($HiddenSeconds - $waited) }
$kinds = @(Get-Kinds)
Check 'journal keeps writing while hidden' (($kinds | Where-Object { $_ -eq 'interval' }).Count -ge 1) ("(kinds: $($kinds -join ', '))")

[MemwardenTrayVerify]::PostMessage($tray, $WM_APP_TRAY, [IntPtr]::Zero, [IntPtr]$NIN_SELECT) | Out-Null
Start-Sleep 4
Check 'click on the icon shows the window' ([MemwardenTrayVerify]::IsWindowVisible($hwnd) -and (Get-Content $log1 -Raw) -match 'tray: open')
Save-Window $hwnd (Join-Path $OutDir "restored-$Lang.png")

$p.CloseMainWindow() | Out-Null
Start-Sleep 3
Check 'X hides it again' (-not $p.HasExited -and -not [MemwardenTrayVerify]::IsWindowVisible($hwnd))
$taskbarCreated = [MemwardenTrayVerify]::RegisterWindowMessage('TaskbarCreated')
[MemwardenTrayVerify]::PostMessage($tray, $taskbarCreated, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
Start-Sleep 2
Check 'TaskbarCreated handled' (-not $p.HasExited)

$before = @(Get-Kinds).Count
[MemwardenTrayVerify]::PostMessage($tray, $WM_COMMAND, [IntPtr]$MENU_QUIT, [IntPtr]::Zero) | Out-Null
$exited = Wait-Exit $p 10
$kinds = @(Get-Kinds)
Check 'Exit from the menu exits' $exited
Check 'closing record written' ($kinds.Count -gt $before -and $kinds[-1] -eq 'exit') ("(kinds: $($kinds -join ', '))")
Stop-Own $p
Write-Output "        stderr: $((Get-Content $log1) -join ' | ')"

# ---------- run 2: close to tray off ----------
$log2 = Join-Path $journal 'run2-stderr.txt'
$p = Start-Memwarden 'off' $Lang $log2
$before = @(Get-Kinds).Count
$p.CloseMainWindow() | Out-Null
$exited = Wait-Exit $p 10
$kinds = @(Get-Kinds)
Check 'off: X exits' $exited
Check 'off: closing record written' ($kinds.Count -gt $before -and $kinds[-1] -eq 'exit')
Check 'off: no tray window' (-not ((Get-Content $log2 -Raw) -match 'tray: hidden'))
Stop-Own $p

# ---------- the one-time explanation ----------
foreach ($l in $HintLangs) {
    $p = Start-Memwarden 'on,fresh,hint' $l (Join-Path $journal "hint-$l-stderr.txt")
    Save-Window $p.MainWindowHandle (Join-Path $OutDir "hint-$l.png")
    Stop-Own $p
}

Write-Output "Journal and stderr logs: $journal"
if ($script:failed -gt 0) { Write-Output "$script:failed check(s) FAILED"; exit 1 }
Write-Output 'All checks OK'
