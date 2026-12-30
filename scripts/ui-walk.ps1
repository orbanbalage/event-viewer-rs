<#
.SYNOPSIS
  Clicks everything clickable in event-viewer-rs and reports crashes, hangs, dead controls, layout glitches and
  unpolished details.
.DESCRIPTION
  Meant to run inside a throwaway Windows Sandbox (see scripts\sandbox-ui-test.ps1), because it moves the real
  mouse, writes test events, changes log settings and clears the Application log. Running it on your own desktop
  works too, but it takes over the mouse and keyboard for several minutes and clears your Application log.

  Windows PowerShell 5.1, run as administrator. It:
    * walks every menu item (File, Action, View, Help, and the list's right-click menu) with real mouse clicks,
      in several states (log open, row selected, filter on, custom view open, saved log open), and records what
      each one visibly did;
    * opens every dialog and, inside it, clicks every button, check box, radio button, combo box item and date
      picker, types into every edit box, walks the Tab order, and checks Cancel, Esc and the close box;
    * clicks every node of the tree (up to -MaxTreeItems), every column header, drags the splitters and a column
      header, double-clicks and right-clicks rows, presses every keyboard shortcut;
    * runs the end-to-end checks (filter, find, properties, copy, save in all four formats, open saved log,
      custom views create/edit/export/import/delete, columns, detail pane modes, log properties, clear log,
      new-event notice, attach task, overview, stopping a search, analytic logs, classic reader, About, restart as administrator, exit);
    * checks layout after every dialog opens and after resizing the main window: controls that overlap, stick
      out of their window, have clipped text, are misaligned with their label, are hidden, never get enabled,
      or have duplicate or missing keyboard mnemonics;
    * watches for crashes, the app's panic dialog, its crash log, Application Error events, and a UI thread
      that stops answering for more than -HangMs.

  Results go to -OutDir: report.md (findings by severity), findings.json, and a screenshot per step.
  Exit code: 0 when there are no 'fail' or 'glitch' findings (with -Strict, no 'polish' findings either), else 1.
#>
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\event-viewer-rs.exe'),
    [string]$OutDir = $(if ($env:SBX_OUT) { Join-Path $env:SBX_OUT 'ui-walk' } else { Join-Path $env:TEMP 'event-viewer-rs-ui-walk' }),
    [int]$MaxTreeItems = 2000,
    [int]$HangMs = 2000,
    [switch]$Strict,
    # Skip the steps that change machine state (clear log, log size, restart as administrator).
    [switch]$Safe,
    # Run only the sections whose name matches this regular expression, e.g. 'scenarios|custom views'.
    [string]$Only = '',
    # Leave out the menu walks (most of the running time), for working on one section.
    [switch]$SkipMenuWalk
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
Add-Type -Path (Join-Path $PSScriptRoot 'ui-walk\Win32.cs') -ReferencedAssemblies System.Drawing
# Physical pixels everywhere, like the app (per-monitor aware v2).
[W]::SetProcessDpiAwarenessContext([IntPtr](-4)) | Out-Null

$Exe = (Resolve-Path $Exe).Path
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
Get-ChildItem $OutDir | Remove-Item -Recurse -Force
$shots = Join-Path $OutDir 'shots'
New-Item -ItemType Directory -Force -Path $shots | Out-Null
$files = Join-Path $OutDir 'files'
New-Item -ItemType Directory -Force -Path $files | Out-Null
$startTime = Get-Date

# ---------------------------------------------------------------------------------------------------------------
# Findings and logging

$script:findings = New-Object System.Collections.ArrayList
$script:steps = 0
$script:shotIndex = 0
$script:currentArea = 'start'

function Log($text) { $line = "[{0:mm\:ss}] {1}" -f ((Get-Date) - $startTime), $text; Write-Host $line; Add-Content (Join-Path $OutDir 'walk.log') $line -Encoding UTF8 }

function Finding([ValidateSet('fail', 'glitch', 'polish', 'info')]$Severity, $Message, $Shot = $null) {
    # One finding per message: the same glitch seen in many states is reported once, with a count.
    foreach ($f in $script:findings) {
        if ($f.message -eq $Message -and $f.severity -eq $Severity) { $f.count++; return }
    }
    [void]$script:findings.Add([pscustomobject]@{
            severity = $Severity; area = $script:currentArea; message = $Message; shot = $Shot; count = 1
        })
    Log ("{0,-6} {1}" -f $Severity.ToUpper(), $Message)
}

function Write-Report {
    $order = @{ fail = 0; glitch = 1; polish = 2; info = 3 }
    $sorted = $script:findings | Sort-Object { $order[$_.severity] }, area
    $sorted | ConvertTo-Json -Depth 4 | Set-Content (Join-Path $OutDir 'findings.json') -Encoding UTF8
    $md = New-Object System.Text.StringBuilder
    [void]$md.AppendLine('# event-viewer-rs UI walk')
    [void]$md.AppendLine('')
    [void]$md.AppendLine("Run $(Get-Date -Format 'yyyy-MM-dd HH:mm') on $([Environment]::OSVersion.VersionString), $([math]::Round(((Get-Date) - $startTime).TotalMinutes, 1)) min, $($script:steps) checks passed, slowest UI response $($script:maxLatency) ms.")
    [void]$md.AppendLine('')
    foreach ($sev in 'fail', 'glitch', 'polish', 'info') {
        $list = @($sorted | Where-Object { $_.severity -eq $sev })
        [void]$md.AppendLine("## $sev ($($list.Count))")
        [void]$md.AppendLine('')
        foreach ($f in $list) {
            $line = "- **$($f.area)**: $($f.message)"
            if ($f.count -gt 1) { $line += " (seen $($f.count) times)" }
            if ($f.shot) { $line += " [screenshot]($($f.shot))" }
            [void]$md.AppendLine($line)
        }
        [void]$md.AppendLine('')
    }
    Set-Content (Join-Path $OutDir 'report.md') $md.ToString() -Encoding UTF8

    Log ("done: {0} passed; {1} fail, {2} glitch, {3} polish, {4} info" -f $script:steps,
        @($script:findings | Where-Object severity -EQ 'fail').Count, @($script:findings | Where-Object severity -EQ 'glitch').Count,
        @($script:findings | Where-Object severity -EQ 'polish').Count, @($script:findings | Where-Object severity -EQ 'info').Count)
    Log "report: $(Join-Path $OutDir 'report.md')"
}

# A walk that stops early still writes its report.
trap {
    Finding fail ("The walk stopped: {0} (line {1})" -f $_.Exception.Message, $_.InvocationInfo.ScriptLineNumber)
    try { Write-Report } catch { }
    if ($script:proc -and -not $script:proc.HasExited) { Stop-Process -Id $script:proc.Id -ErrorAction SilentlyContinue }
    exit 1
}

function Enter-Section {
    if ($Only -and $script:currentArea -notmatch $Only) { throw 'section skipped' }
    Log "=== $($script:currentArea)"
    # A box left open by the section before would block the main window for the rest of the run.
    foreach ($h in Popups) {
        if (-not [W]::IsWindow($h)) { continue }
        Finding fail "A $(Kind $h) window '$([W]::GetText($h))' was left open: $(MessageText $h)" (Shot "left-open-$($script:currentArea)" $h)
        if ((Kind $h) -eq 'message') { Answer $h @(2, 7, 1) } else { Close-Window $h }
    }
}

# A step that throws is reported, and the walk goes on with the next section.
function Section-Failed($err) {
    if ($err.Exception.Message -eq 'section skipped') { return }
    $s = Shot "stopped-$($script:currentArea)"
    Finding fail ("The '{0}' section stopped: {1} (line {2})" -f $script:currentArea, $err.Exception.Message, $err.InvocationInfo.ScriptLineNumber) $s
    try {
        if ([W]::InMenuMode($script:main)) { [W]::Key(0x1B, $false, $false, $false); [W]::Key(0x1B, $false, $false, $false) }
        foreach ($h in Popups) { Close-Window $h }
    } catch { }
    if (-not (Alive)) { Start-App }
}
function Pass($Message) { $script:steps++; Log "ok     $Message" }

function Check($ok, $Message, $Detail = '') {
    if ($ok) { Pass "$Message $Detail" } else { Finding fail "$Message. $Detail" (Shot ($Message -replace '[^\w]+', '-')) }
}

function Shot($name, $hwnd = $script:main) {
    if (-not [W]::IsWindow($hwnd)) { return $null }
    $script:shotIndex++
    $file = '{0:D3}-{1}.png' -f $script:shotIndex, (($name -replace '[^\w\-]+', '-').Trim('-'))
    if ($file.Length -gt 90) { $file = $file.Substring(0, 86) + '.png' }
    try {
        $bmp = [W]::Capture($hwnd)
        $bmp.Save((Join-Path $shots $file), [System.Drawing.Imaging.ImageFormat]::Png)
        $bmp.Dispose()
        return "shots/$file"
    } catch { return $null }
}

function Wait-Until([scriptblock]$Condition, [double]$Seconds = 10, [int]$PollMs = 150) {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    while ($sw.Elapsed.TotalSeconds -lt $Seconds) {
        try { if (& $Condition) { return $true } } catch { }
        Start-Sleep -Milliseconds $PollMs
    }
    return $false
}

# ---------------------------------------------------------------------------------------------------------------
# The app

$script:proc = $null
$script:main = [IntPtr]::Zero

function Start-App([string[]]$AppArgs = @('--log', 'Application')) {
    # A loader error box left over from an earlier launch would be mistaken for this one's.
    while (($stale = [W]::FindWindowEx([IntPtr]::Zero, [IntPtr]::Zero, '#32770', 'event-viewer-rs.exe - System Error')) -ne [IntPtr]::Zero) {
        [W]::PostMessage($stale, 0x0111, [IntPtr]1, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 300
        if ([W]::IsWindow($stale)) { [W]::PostMessage($stale, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 500 }
        if ([W]::IsWindow($stale)) { break }
    }
    $script:proc = Start-Process -FilePath $Exe -ArgumentList $AppArgs -PassThru
    $ok = Wait-Until {
        if ($script:proc.HasExited) { return $true }
        # Windows' loader error box ("VCRUNTIME140.dll was not found") belongs to csrss, not to the app.
        if ([W]::FindWindowEx([IntPtr]::Zero, [IntPtr]::Zero, '#32770', 'event-viewer-rs.exe - System Error') -ne [IntPtr]::Zero) { return $true }
        ($script:main = [W]::FindWindowEx([IntPtr]::Zero, [IntPtr]::Zero, 'EventViewerRsMain', [NullString]::Value)) -ne [IntPtr]::Zero -and [W]::Pid($script:main) -eq $script:proc.Id
    } 20
    $sysErr = [W]::FindWindowEx([IntPtr]::Zero, [IntPtr]::Zero, '#32770', 'event-viewer-rs.exe - System Error')
    if ($sysErr -ne [IntPtr]::Zero) {
        $text = MessageText $sysErr
        Shot 'system-error' $sysErr | Out-Null
        Finding fail "The app cannot start: $text"
        throw "the app cannot start: $text"
    }
    if ($script:proc.HasExited) { Finding fail "The app exited at launch with code $($script:proc.ExitCode)"; throw 'the app exited at launch' }
    if (-not $ok) { throw 'the main window did not appear within 20 s' }
    Bind-Main
    Wait-Rows | Out-Null
}

function Bind-Main {
    $script:tree = [W]::FindWindowEx($script:main, [IntPtr]::Zero, 'SysTreeView32', [NullString]::Value)
    $script:list = [W]::FindWindowEx($script:main, [IntPtr]::Zero, 'SysListView32', [NullString]::Value)
    $script:detail = [W]::FindWindowEx($script:main, [IntPtr]::Zero, 'Edit', [NullString]::Value)
    $script:status = [W]::FindWindowEx($script:main, [IntPtr]::Zero, 'msctls_statusbar32', [NullString]::Value)
    $script:header = [W]::SendMessage($script:list, 0x101F, [IntPtr]::Zero, [IntPtr]::Zero)
    $script:menu = [W]::GetMenu($script:main)
}

function Alive { return $script:proc -and -not $script:proc.HasExited -and [W]::IsWindow($script:main) }

function Status { if (-not (Alive)) { return '' }; return ((0..([math]::Max(0, [W]::StatusParts($script:status) - 1))) | ForEach-Object { [W]::StatusPart($script:status, $_) }) -join ' | ' }
function Row([int]$i) { $n = [W]::HeaderCount($script:header); return ((0..($n - 1)) | ForEach-Object { [W]::ItemText($script:list, $i, $_) }) -join ' | ' }
$script:stuckStatus = ''
# Work in progress always ends with an ellipsis in the status bar.
function Busy { $s = Status; if ($s -eq $script:stuckStatus) { return $false }; return $s.IndexOf([char]0x2026) -ge 0 }

function Wait-Rows([double]$Seconds = 30) {
    return Wait-Until { (Alive) -and [W]::ListCount($script:list) -gt 0 -and (Row 0) -match '\d' -and (Row 0) -notmatch 'Loading' } $Seconds
}

function Wait-Quiet([double]$Seconds = 20) {
    Start-Sleep -Milliseconds 250
    if (Wait-Until { -not (Busy) } $Seconds 200) { return $true }
    # Say so once, then stop waiting for this text.
    $script:stuckStatus = Status
    Finding glitch "The status bar kept saying '$($script:stuckStatus)' for $Seconds s after the work should have ended" (Shot 'status-stuck')
    return $false
}

# Crash, panic dialog, crash log and hang watch, run after every action.
$crashLog = Join-Path $env:TEMP 'event-viewer-rs-crash.log'
Remove-Item $crashLog -ErrorAction SilentlyContinue
$script:maxLatency = 0

function Watch($what) {
    if ($script:proc.HasExited) {
        Finding fail ("The app exited (code {0}) after: {1}" -f $script:proc.ExitCode, $what)
        Log 'restarting the app'
        Start-App
        return
    }
    $ms = [W]::Ping($script:main, $HangMs)
    if ($ms -lt 0) {
        $s = Shot "hang-$what"
        Finding fail "The UI thread did not answer for $HangMs ms after: $what" $s
        $ms = [W]::Ping($script:main, 30000)
        if ($ms -lt 0) { Finding fail "The UI thread stayed frozen for 30 s after: $what"; Stop-Process -Id $script:proc.Id -Force; Start-App; return }
    }
    if ($ms -gt $script:maxLatency) { $script:maxLatency = $ms }
    if (Test-Path $crashLog) {
        $text = Get-Content $crashLog -Raw
        Finding fail ("A panic was logged after {0}: {1}" -f $what, (($text -split "`n")[1].Trim()))
        Move-Item $crashLog (Join-Path $OutDir ("crash-{0}.log" -f $script:shotIndex)) -Force
    }
}

# ---------------------------------------------------------------------------------------------------------------
# Windows that pop up: dialogs, message boxes, file dialogs

$knownDialogs = 'Filter Current Log', 'Custom View', 'Find', 'Add/Remove Columns', 'Event Properties', 'Log Properties', 'Attach Task To This Event'
$script:explored = @{}

function Popups {
    if (-not (Alive)) { return @() }
    return @([W]::TopWindows([uint32]$script:proc.Id) | Where-Object {
            $_ -ne $script:main -and [W]::ClassName($_) -notmatch '^(tooltips_class32|IME|MSCTFIME UI|#32768|SysShadow|ComboLBox|SysMonthCal32|DropDown)$'
        })
}

function Kind($h) {
    $title = [W]::GetText($h)
    if ([W]::ClassName($h) -ne '#32770') { return 'other' }
    $kids = [W]::Children($h)
    if ($title -eq 'Confirm Save As') { return 'confirm' }
    if ($kids | Where-Object { [W]::ClassName($_) -eq 'DirectUIHWND' -or [W]::ClassName($_) -eq 'DUIViewWndClassName' }) { return 'file' }
    if ($knownDialogs -contains $title -and $kids.Count -gt 5) { return 'dialog' }
    return 'message'
}

function MessageText($h) {
    return ([W]::Children($h) | Where-Object { [W]::ClassName($_) -eq 'Static' } | ForEach-Object { [W]::GetText($_) } | Where-Object { $_ }) -join ' '
}

function Center($r) { return @([int](($r.Left + $r.Right) / 2), [int](($r.Top + $r.Bottom) / 2)) }

function Click-Window($h, [switch]$Right, [switch]$Double) {
    $c = Center ([W]::Rect($h))
    [W]::Click($c[0], $c[1], [bool]$Right)
    if ($Double) { Start-Sleep -Milliseconds 40; [W]::Click($c[0], $c[1], $false) }
}

# In "Label:<tab>value" text, every value has to start at the same place.
function Check-ValueColumn($edit, $what) {
    $text = [W]::GetText($edit); $xs = @{}; $at = 0
    foreach ($line in $text -split "`n") {
        if ($line -match '^([^\t:]+:)\t+\S') {
            $pos = [W]::SendMessage($edit, 0xD6, [IntPtr]($at + $Matches[0].Length - 1), [IntPtr]::Zero).ToInt64()   # EM_POSFROMCHAR
            $xs[$Matches[1]] = $pos -band 0xFFFF
        }
        $at += $line.Length + 1
    }
    $columns = @($xs.Values | Sort-Object -Unique)
    Check ($xs.Count -ge 5 -and $columns.Count -eq 1) "${what}: the values line up in one column" (($xs.GetEnumerator() | ForEach-Object { "$($_.Key) $($_.Value)" }) -join ', ')
}

function Press-Button($dlg, [int]$id) {
    $b = [W]::GetDlgItem($dlg, $id)
    if ($b -eq [IntPtr]::Zero) { return $false }
    [W]::Front($dlg); Start-Sleep -Milliseconds 100
    Click-Window $b
    return $true
}

# Answers a message box: the first of $Prefer that it has (IDOK 1, IDCANCEL 2, IDYES 6, IDNO 7).
function Answer($h, [int[]]$Prefer = @(2, 7, 1)) {
    foreach ($id in $Prefer) {
        $b = [W]::GetDlgItem($h, $id)
        if ($b -ne [IntPtr]::Zero -and [W]::IsWindowVisible($b)) { Press-Button $h $id | Out-Null; break }
    }
    if (-not (Wait-Until { -not [W]::IsWindow($h) -or -not [W]::IsWindowVisible($h) } 5)) {
        [W]::PostMessage($h, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null   # WM_CLOSE
        Wait-Until { -not [W]::IsWindow($h) } 5 | Out-Null
    }
}

# The "replace it?" question is a task dialog: no button windows, and it ignores WM_CLOSE. 6 is Yes, 7 is No.
function Answer-Confirm($h, [int]$button) {
    [W]::PostMessage($h, 0x0466, [IntPtr]$button, [IntPtr]::Zero) | Out-Null   # TDM_CLICK_BUTTON
    Wait-Until { -not [W]::IsWindow($h) } 3 | Out-Null
}

function Close-Window($h) {
    if (-not [W]::IsWindow($h)) { return }
    if ((Kind $h) -eq 'confirm') { Answer-Confirm $h 7; return }
    [W]::PostMessage($h, 0x0111, [IntPtr]2, [IntPtr]::Zero) | Out-Null   # IDCANCEL
    if (-not (Wait-Until { -not [W]::IsWindow($h) } 3)) {
        [W]::PostMessage($h, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
        Wait-Until { -not [W]::IsWindow($h) } 3 | Out-Null
    }
}

# Deals with every window that popped up after an action. Message boxes are answered with $Prefer, file dialogs
# are cancelled, and the app's dialogs are explored the first time each one appears ($Reopen shows it again).
# Returns what appeared, as text.
function Handle-Popups($what, [int[]]$Prefer = @(2, 7, 1), [scriptblock]$Reopen = $null, [int]$Depth = 0, $Ignore = [IntPtr]::Zero) {
    $seen = @()
    for ($round = 0; $round -lt 6; $round++) {
        $pop = @(Popups | Where-Object { $_ -ne $Ignore })
        if (-not $pop.Count) { break }
        foreach ($h in $pop) {
            if (-not [W]::IsWindow($h)) { continue }
            $title = [W]::GetText($h)
            switch (Kind $h) {
                'message' {
                    $text = MessageText $h
                    $s = Shot "msg-$title" $h
                    if ($title -eq 'event-viewer-rs' -and $text -match 'Something went wrong') {
                        Finding fail "Panic dialog after ${what}: $text" $s
                    }
                    Check-MessageBox $h $title $text $what $s
                    $seen += "message '$title': $text"
                    Answer $h $Prefer
                }
                'confirm' { $seen += "question '$title'"; Answer-Confirm $h 7 }
                'file' {
                    Shot "file-$title" $h | Out-Null
                    $seen += "file dialog '$title'"
                    Close-Window $h
                }
                'dialog' {
                    $seen += "dialog '$title'"
                    if ($Depth -eq 0 -and -not $script:explored.ContainsKey($title)) {
                        $script:explored[$title] = $true
                        Explore-Dialog $h $title $Reopen
                    } else {
                        Check-Layout $h "dialog '$title'"
                        Close-Window $h
                    }
                }
                default {
                    $seen += "window '$title' ($([W]::ClassName($h)))"
                    Shot "window-$title" $h | Out-Null
                    Close-Window $h
                }
            }
        }
        Start-Sleep -Milliseconds 300
    }
    # Something the app started in another process (MMC for the classic viewer, a second instance).
    foreach ($p in Get-Process mmc, event-viewer-rs -ErrorAction SilentlyContinue) {
        if ($p.Id -ne $script:proc.Id -and $p.StartTime -gt $startTime) {
            $seen += "process $($p.ProcessName) started"
            Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
        }
    }
    return $seen
}

function Check-MessageBox($h, $title, $text, $what, $shot) {
    if (-not $title) { Finding polish "A message box after '$what' has no title" $shot }
    if ($text -match '\b(Error|error) (code )?\d+|0x[0-9A-Fa-f]{8}|HRESULT|panicked|unwrap|Os \{ code') {
        Finding polish "A message box after '$what' shows a raw error code instead of plain words: $text" $shot
    }
}

# ---------------------------------------------------------------------------------------------------------------
# Layout checks

function Scale($h) { $d = [W]::GetDpiForWindow($h); if (-not $d) { $d = 96 }; return $d / 96.0 }

$script:dialogFont = $null
function Font-For($h, $dialog) {
    $s = Scale $h
    if ($dialog) { return New-Object System.Drawing.Font('Segoe UI', [single](9 * $s * 96 / 72), [System.Drawing.GraphicsUnit]::Pixel) }
    $f = [System.Drawing.SystemFonts]::MessageBoxFont
    return New-Object System.Drawing.Font($f.FontFamily, [single]($f.SizeInPoints * $s * 96 / 72), [System.Drawing.GraphicsUnit]::Pixel)
}

function Measure-Text($text, $font, [int]$width = 0) {
    $flags = [System.Windows.Forms.TextFormatFlags]::NoPadding
    if ($width -gt 0) {
        $flags = $flags -bor [System.Windows.Forms.TextFormatFlags]::WordBreak
        return [System.Windows.Forms.TextRenderer]::MeasureText($text, $font, (New-Object System.Drawing.Size($width, 100000)), $flags)
    }
    return [System.Windows.Forms.TextRenderer]::MeasureText($text, $font, (New-Object System.Drawing.Size(100000, 100000)), $flags)
}

function Strip-Mnemonic($t) { $t = $t -replace "`t.*$", ''; $one = [string][char]1; return (($t -replace '&&', $one) -replace '&', '') -replace $one, '&' }

function Describe($h) {
    $t = [W]::GetText($h); $c = [W]::ClassName($h); $id = [W]::GetDlgCtrlID($h)
    if ($t.Length -gt 40) { $t = $t.Substring(0, 40) + '...' }
    if ($t) { return "$c '$t'" } else { return "$c #$id" }
}

function Intersect($a, $b) {
    return [math]::Min($a.Right, $b.Right) - [math]::Max($a.Left, $b.Left) -gt 1 -and [math]::Min($a.Bottom, $b.Bottom) - [math]::Max($a.Top, $b.Top) -gt 1
}
function Inside($inner, $outer) {
    return $inner.Left -ge $outer.Left -and $inner.Top -ge $outer.Top -and $inner.Right -le $outer.Right -and $inner.Bottom -le $outer.Bottom
}

# Checks one window's direct child controls: hidden, zero-size, outside the window, overlapping, clipped text,
# labels out of line with their field, mnemonics, and margins.
function Check-Layout($h, $label) {
    $isDialog = [W]::ClassName($h) -eq '#32770'
    $s = Scale $h
    $font = Font-For $h $isDialog
    $client = [W]::ClientScreenRect($h)
    $kids = @([W]::Children($h) | Where-Object { [W]::GetParent($_) -eq $h })
    $shot = $null
    $visible = @()
    foreach ($k in $kids) {
        $d = Describe $k
        $r = [W]::Rect($k)
        if (-not [W]::IsWindowVisible($k)) { if ($label -eq 'Overview') { continue }; Finding polish "$label has a hidden control: $d (hidden or unused element)"; continue }
        if ($r.Right - $r.Left -lt 2 -or $r.Bottom - $r.Top -lt 2) { Finding glitch "$label has a visible control with no size: $d"; continue }
        if (-not (Inside $r $client)) {
            if (-not $shot) { $shot = Shot "layout-$label" $h }
            Finding glitch ("$label`: {0} sticks out of the window (control {1},{2}-{3},{4}; client {5},{6}-{7},{8})" -f $d,
                ($r.Left - $client.Left), ($r.Top - $client.Top), ($r.Right - $client.Left), ($r.Bottom - $client.Top), 0, 0, ($client.Right - $client.Left), ($client.Bottom - $client.Top)) $shot
        }
        $visible += $k
    }
    # Overlaps. A group box may contain controls; the status bar and splitter gaps are the main window's business.
    for ($i = 0; $i -lt $visible.Count; $i++) {
        for ($j = $i + 1; $j -lt $visible.Count; $j++) {
            $a = $visible[$i]; $b = $visible[$j]
            $ga = ([W]::Style($a) -band 0xF) -eq 7 -and [W]::ClassName($a) -eq 'Button'
            $gb = ([W]::Style($b) -band 0xF) -eq 7 -and [W]::ClassName($b) -eq 'Button'
            $ra = [W]::Rect($a); $rb = [W]::Rect($b)
            if ($ga -and (Inside $rb $ra)) { continue }
            if ($gb -and (Inside $ra $rb)) { continue }
            if (Intersect $ra $rb) {
                if (-not $shot) { $shot = Shot "layout-$label" $h }
                Finding glitch "$label`: $(Describe $a) overlaps $(Describe $b)" $shot
            }
        }
    }
    # Clipped text.
    $box = [int](13 * $s) + [int](6 * $s)
    foreach ($k in $visible) {
        $cls = [W]::ClassName($k); $style = [W]::Style($k); $text = Strip-Mnemonic ([W]::GetText($k))
        if (-not $text) { continue }
        $r = [W]::Rect($k); $w = $r.Right - $r.Left; $ht = $r.Bottom - $r.Top
        $kind = $style -band 0xF
        if ($cls -eq 'Button' -and $kind -eq 7) {
            $need = (Measure-Text $text $font).Width + [int](12 * $s)
            if ($need -gt $w + 1) { Finding glitch "$label`: group box title '$text' is cut off (needs $need px, has $w)" }
        } elseif ($cls -eq 'Button' -and ($kind -in 2, 3, 4, 5, 6, 9)) {
            $need = (Measure-Text $text $font).Width + $box
            if ($need -gt $w + 1) {
                if (-not $shot) { $shot = Shot "layout-$label" $h }
                Finding glitch "$label`: '$text' is cut off (needs about $need px, has $w)" $shot
            }
        } elseif ($cls -eq 'Button') {
            $need = (Measure-Text $text $font).Width + [int](10 * $s)
            if ($need -gt $w) {
                if (-not $shot) { $shot = Shot "layout-$label" $h }
                Finding glitch "$label`: button '$text' is too narrow for its text (needs $need px, has $w)" $shot
            }
        } elseif ($cls -eq 'Static' -and ($style -band 0x1F) -in 0, 1, 2) {
            $m = Measure-Text ($text -replace "`t", '    ') $font $w
            if ($m.Height -gt $ht + 2 -or ($text -notmatch "`n" -and (Measure-Text $text $font).Width -gt $w -and $m.Height -gt $ht + 2)) {
                if (-not $shot) { $shot = Shot "layout-$label" $h }
                Finding glitch "$label`: label '$($text -replace "`r?`n", ' / ')' is cut off (needs $($m.Width)x$($m.Height) px, has ${w}x$ht)" $shot
            }
        }
    }
    if (-not $isDialog) { return }

    # Labels should sit on the same line as the field to their right.
    $statics = @($visible | Where-Object { [W]::ClassName($_) -eq 'Static' -and [W]::GetText($_) })
    $fields = @($visible | Where-Object { [W]::ClassName($_) -match '^(Edit|ComboBox|SysDateTimePick32)$' })
    foreach ($l in $statics) {
        $lr = [W]::Rect($l); $lc = ($lr.Top + $lr.Bottom) / 2
        $field = $fields | Where-Object { $fr = [W]::Rect($_); $fr.Left -ge $lr.Right - 2 -and $fr.Left - $lr.Right -lt 40 * $s -and [math]::Abs(($fr.Top + [math]::Min($fr.Bottom, $fr.Top + 25 * $s)) / 2 - $lc) -lt 12 * $s } | Select-Object -First 1
        if ($field) {
            $fr = [W]::Rect($field); $fc = ($fr.Top + [math]::Min($fr.Bottom, $fr.Top + [int](23 * $s))) / 2
            $text = [W]::GetText($l)
            if ($lr.Bottom - $lr.Top -lt 20 * $s -and [math]::Abs($fc - $lc) -gt 3 * $s) {
                Finding polish ("{0}: label '{1}' is {2:N0} px off the middle of its field" -f $label, $text, [math]::Abs($fc - $lc))
            }
        }
    }
    # Mnemonics: duplicates, and fields whose label has none (no keyboard way to reach them).
    $keys = @{}
    foreach ($k in $visible) {
        $t = [W]::GetText($k)
        if ($t -match '(?<!&)&([^&])') {
            $c = $Matches[1].ToUpper()
            if ($keys.ContainsKey($c)) { Finding polish "$label`: '$(Strip-Mnemonic $t)' and '$(Strip-Mnemonic $keys[$c])' share the access key Alt+$c" } else { $keys[$c] = $t }
        }
    }
    # A label above check boxes or option buttons is a heading; those have keys of their own.
    $headings = @(for ($i = 0; $i -lt $visible.Count - 1; $i++) {
        $next = $visible[$i + 1]
        if ([W]::ClassName($visible[$i]) -eq 'Static' -and [W]::ClassName($next) -eq 'Button' -and ([W]::Style($next) -band 0xF) -in 2, 3, 5, 6, 9) { $visible[$i] }
    })
    $noKey = @($visible | Where-Object { $_ -notin $headings } | Where-Object { $cls = [W]::ClassName($_); $t = [W]::GetText($_); $t -and $t -notmatch '&' -and (($cls -eq 'Static' -and $t.Trim().EndsWith(':')) -or ($cls -eq 'Button' -and (([W]::Style($_) -band 0xF) -in 2, 3, 5, 6, 9)) -or ($cls -eq 'Button' -and ([W]::Style($_) -band 0xF) -in 0, 1 -and [W]::GetDlgCtrlID($_) -notin 1, 2)) } | ForEach-Object { Strip-Mnemonic ([W]::GetText($_)) })
    if ($noKey.Count) { Finding polish ("{0}: no access key (Alt+letter) on: {1}" -f $label, ($noKey -join ', ')) }

    # Default button and margins.
    $def = @($visible | Where-Object { [W]::ClassName($_) -eq 'Button' -and ([W]::Style($_) -band 0xF) -eq 1 })
    if (-not $def.Count) { Finding polish "$label has no default button (Enter does nothing visible)" }
    if ($visible.Count) {
        $left = ($visible | ForEach-Object { [W]::Rect($_).Left } | Measure-Object -Minimum).Minimum - $client.Left
        $right = $client.Right - ($visible | ForEach-Object { [W]::Rect($_).Right } | Measure-Object -Maximum).Maximum
        $top = ($visible | ForEach-Object { [W]::Rect($_).Top } | Measure-Object -Minimum).Minimum - $client.Top
        $bottom = $client.Bottom - ($visible | ForEach-Object { [W]::Rect($_).Bottom } | Measure-Object -Maximum).Maximum
        if ([math]::Abs($left - $right) -gt 4 * $s) { Finding polish "$label`: left and right margins differ ($left px vs $right px)" }
        if ([math]::Abs($top - $bottom) -gt 4 * $s) { Finding polish "$label`: top and bottom margins differ ($top px vs $bottom px)" }
        # Push buttons in one row should share a top and a height.
        $buttons = @($visible | Where-Object { [W]::ClassName($_) -eq 'Button' -and ([W]::Style($_) -band 0xF) -in 0, 1 })
        $rows = $buttons | Group-Object { [int]([W]::Rect($_).Top / (6 * $s)) }
        foreach ($g in $rows) {
            $hs = @($g.Group | ForEach-Object { $r = [W]::Rect($_); $r.Bottom - $r.Top } | Sort-Object -Unique)
            if ($hs.Count -gt 1) { Finding polish "$label`: buttons in one row have different heights ($($hs -join ', ') px)" }
        }
        # Every dialog should fit on the screen.
        $wa = [System.Windows.Forms.Screen]::FromHandle($h).WorkingArea
        $wr = [W]::Rect($h)
        if ($wr.Left -lt $wa.Left -or $wr.Top -lt $wa.Top -or $wr.Right -gt $wa.Right -or $wr.Bottom -gt $wa.Bottom) {
            Finding glitch "$label does not fit on the screen"
        }
    }
    # Combo box lists wide enough for their items.
    foreach ($c in @($visible | Where-Object { [W]::ClassName($_) -eq 'ComboBox' })) {
        $n = [W]::ComboCount($c); $dw = [W]::ComboDroppedWidth($c) - [W]::GetSystemMetrics(2) - [int](6 * $s)
        for ($i = 0; $i -lt [math]::Min($n, 200); $i++) {
            $t = [W]::ComboItem($c, $i)
            $need = (Measure-Text $t $font).Width
            if ($need -gt $dw) { Finding polish "$label`: the drop-down list of $(Describe $c) cuts off '$t' (needs $need px, list $dw px)"; break }
        }
    }
}

# Pixel check: a visible control drawn as solid black usually means it failed to paint.
function Check-Paint($h, $label) {
    $bmp = [W]::Capture($h)
    try {
        $wr = [W]::Rect($h)
        foreach ($k in @([W]::Children($h) | Where-Object { [W]::GetParent($_) -eq $h -and [W]::IsWindowVisible($_) })) {
            $r = [W]::Rect($k)
            if ($r.Right - $r.Left -lt 8 -or $r.Bottom - $r.Top -lt 8) { continue }
            $f = [W]::BlackFraction($bmp, $r.Left - $wr.Left, $r.Top - $wr.Top, $r.Right - $wr.Left, $r.Bottom - $wr.Top)
            if ($f -gt 0.9) { Finding glitch "$label`: $(Describe $k) is drawn solid black (not painted)" (Shot "black-$label" $h) }
        }
    } finally { $bmp.Dispose() }
}

# ---------------------------------------------------------------------------------------------------------------
# Dialog explorer

function Dialog-State($dlg) {
    if (-not [W]::IsWindow($dlg)) { return @{} }
    $state = @{}
    foreach ($k in [W]::Children($dlg)) {
        if ([W]::GetParent($k) -ne $dlg) { continue }
        $id = [W]::GetDlgCtrlID($k); $cls = [W]::ClassName($k)
        $t = [W]::GetText($k)
        $v = '{0}|{1}|{2}|{3}' -f [W]::IsWindowVisible($k), [W]::IsWindowEnabled($k), $t.GetHashCode(), $t.Length
        if ($cls -eq 'Button') { $v += '|' + [W]::Checked($k) }
        if ($cls -eq 'ComboBox') { $v += '|' + [W]::ComboSel($k) }
        $state["$cls#$id#$($k.ToInt64())"] = $v
    }
    $state['popups'] = (@(Popups | Where-Object { $_ -ne $dlg }) | ForEach-Object { [W]::GetText($_) }) -join ','
    $state['clipboard'] = Clip-Hash
    return $state
}

function Changed($a, $b) {
    $out = @()
    foreach ($k in $b.Keys) { if (-not $a.ContainsKey($k) -or $a[$k] -ne $b[$k]) { $out += $k } }
    foreach ($k in $a.Keys) { if (-not $b.ContainsKey($k)) { $out += $k } }
    return $out
}

function Get-Clip { try { $t = Get-Clipboard -Raw; if ($null -eq $t) { return '' }; return [string]$t } catch { return '' } }
function Clip-Hash { $t = Get-Clip; return '{0}:{1}' -f $t.Length, $t.GetHashCode() }

function Find-Dialog($title, [double]$Seconds = 10) {
    $found = [IntPtr]::Zero
    Wait-Until {
        foreach ($h in Popups) { if ([W]::GetText($h) -eq $title -and (Kind $h) -eq 'dialog') { $script:found = $h; return $true } }
        return $false
    } $Seconds | Out-Null
    $h = $script:found; $script:found = [IntPtr]::Zero
    if ($h -and [W]::IsWindow($h)) { Start-Sleep -Milliseconds 250; return $h }
    return [IntPtr]::Zero
}
$script:found = [IntPtr]::Zero

$sampleText = @{ 'Event IDs' = '1'; default = 'x' }

# Opens every part of a dialog: types into edits, toggles every check box and radio button, picks every combo box
# item, opens every date picker, clicks every other button, walks the Tab order, and checks that Cancel, Esc and
# the close box all close it. $Reopen shows the dialog again after a button closed it.
function Explore-Dialog($dlg, $title, [scriptblock]$Reopen) {
    $script:currentArea = "dialog: $title"
    Log "exploring dialog '$title'"
    [W]::Front($dlg)
    Shot "dialog-$title" $dlg | Out-Null
    Check-Layout $dlg "Dialog '$title'"
    Check-Paint $dlg "Dialog '$title'"

    # Tab order: every enabled, visible tab stop must be reachable.
    # Only the ticked radio button of a group is a Tab stop.
    $stops = @([W]::Children($dlg) | Where-Object { [W]::GetParent($_) -eq $dlg -and [W]::IsWindowVisible($_) -and [W]::IsWindowEnabled($_) -and ([W]::Style($_) -band 0x10000) -and -not ((([W]::Style($_) -band 0xF) -in 4, 9) -and [W]::Checked($_) -ne 1) })
    $reached = @{}
    for ($i = 0; $i -lt $stops.Count + 3; $i++) {
        [W]::Key(0x09, $false, $false, $false); Start-Sleep -Milliseconds 80
        $f = [W]::Focus($dlg)
        while ($f -ne [IntPtr]::Zero -and [W]::GetParent($f) -ne $dlg -and [W]::GetParent($f) -ne [IntPtr]::Zero) { $f = [W]::GetParent($f) }
        $reached[$f.ToInt64()] = $true
    }
    $missed = @($stops | Where-Object { -not $reached.ContainsKey($_.ToInt64()) } | ForEach-Object { Describe $_ })
    if ($missed.Count) { Finding polish "Dialog '$title': Tab never reaches $($missed -join ', ')" } else { Pass "Dialog '$title': Tab reaches all $($stops.Count) controls" }

    $everEnabled = @{}
    $clicked = @{}
    $closers = @()
    foreach ($pass in 1, 2) {
        if (-not [W]::IsWindow($dlg)) { break }
        $kids = @([W]::Children($dlg) | Where-Object { [W]::GetParent($_) -eq $dlg -and [W]::IsWindowVisible($_) })
        foreach ($k in $kids) { if ([W]::IsWindowEnabled($k)) { $everEnabled[[W]::GetDlgCtrlID($k)] = $true } }
        # Fields first, then check boxes and radio buttons, then push buttons (which may close the dialog).
        $order = @($kids | Sort-Object {
                $c = [W]::ClassName($_); $k = [W]::Style($_) -band 0xF
                if ($c -match 'Edit|ComboBox|SysDateTimePick32') { 0 } elseif ($c -eq 'Button' -and $k -in 2, 3, 5, 6, 9) { 1 } elseif ($c -eq 'Button' -and $k -in 0, 1) { 2 } else { 3 }
            })
        foreach ($k in $order) {
            if (-not [W]::IsWindow($dlg)) { break }
            $id = [W]::GetDlgCtrlID($k); $cls = [W]::ClassName($k); $kind = [W]::Style($k) -band 0xF
            $key = "$cls#$id"
            if ($clicked.ContainsKey($key) -or -not [W]::IsWindowEnabled($k)) { continue }
            if ($cls -eq 'Static' -or ($cls -eq 'Button' -and $kind -eq 7)) { continue }
            if ($cls -eq 'Button' -and $id -in 1, 2) { continue }   # OK / Cancel: below
            # Clicking the ticked radio button changes nothing; the second pass clicks it once another one is ticked.
            if ($cls -eq 'Button' -and $kind -in 4, 9 -and [W]::Checked($k) -eq 1) { continue }
            $clicked[$key] = $true
            $label = Describe $k
            # Find the label to the left of a field, for messages and sample text.
            $before = Dialog-State $dlg
            [W]::Front($dlg)
            switch -Regex ($cls) {
                '^Edit$' {
                    Click-Window $k; Start-Sleep -Milliseconds 100
                    if (-not ([W]::Style($k) -band 0x800)) {
                        [W]::Key(0x41, $true, $false, $false)   # Ctrl+A
                        $prev = (@($kids | Where-Object { [W]::ClassName($_) -eq 'Static' -and [W]::Rect($_).Right -le [W]::Rect($k).Left + 2 -and [math]::Abs([W]::Rect($_).Top - [W]::Rect($k).Top) -lt 12 }) | ForEach-Object { [W]::GetText($_) }) -join ''
                        $sample = if ($prev -match 'Event IDs') { '1' } elseif ($prev -match 'size') { '20480' } elseif ([W]::Style($k) -band 0x4) { '<QueryList />' } else { 'x' }
                        [W]::Type($sample)
                    }
                }
                '^ComboBox$' {
                    $n = [W]::ComboCount($k)
                    if ($n -eq 0 -and ([W]::Style($k) -band 3) -eq 3) { Finding polish "Dialog '$title': $label is a drop-down list with nothing to choose" }
                    for ($i = 0; $i -lt [math]::Min($n, 12); $i++) {
                        Click-Window $k; Start-Sleep -Milliseconds 150
                        if (([W]::Style($k) -band 3) -eq 2) { [W]::Key(0x73, $false, $false, $false); Start-Sleep -Milliseconds 150 }   # F4 opens an editable combo's list
                        if ($i -eq 0) { Shot "dialog-$title-combo-$id-open" $dlg | Out-Null }
                        [W]::Key(0x24, $false, $false, $false)
                        for ($d = 0; $d -lt $i; $d++) { [W]::Key(0x28, $false, $false, $false) }
                        [W]::Key(0x0D, $false, $false, $false); Start-Sleep -Milliseconds 150
                        $popped = Handle-Popups "picking item $i of $label in '$title'" @(1, 2) $null 1 $dlg
                        if (-not [W]::IsWindow($dlg)) { Finding fail "Dialog '$title' closed when picking an item of $label"; break }
                    }
                    if (([W]::Style($k) -band 3) -eq 2 -and [W]::IsWindow($dlg)) { Click-Window $k; [W]::Key(0x41, $true, $false, $false); [W]::Type('x') }
                }
                'SysDateTimePick32' {
                    $r = [W]::Rect($k)
                    [W]::Click($r.Right - [int](8 * (Scale $dlg)), [int](($r.Top + $r.Bottom) / 2), $false); Start-Sleep -Milliseconds 400
                    Shot "dialog-$title-date-$id" $dlg | Out-Null
                    [W]::Key(0x1B, $false, $false, $false); Start-Sleep -Milliseconds 150
                    Click-Window $k; [W]::Key(0x26, $false, $false, $false)   # Up: change the day
                }
                default { Click-Window $k }
            }
            Start-Sleep -Milliseconds 350
            $after = Dialog-State $dlg
            $popped = @(Handle-Popups "clicking $label in '$title'" @(2, 7, 1) $null 1 $dlg)
            Watch "clicking $label in '$title'"
            if (-not [W]::IsWindow($dlg)) {
                Pass "Dialog '$title': $label closes the dialog$(if ($popped.Count) { ' and shows ' + ($popped -join '; ') })"
                $closers += $label
                if ($Reopen) { $dlg = & $Reopen; if (-not $dlg) { Finding fail "Could not reopen dialog '$title'"; return } } else { return }
                continue
            }
            $diff = @(Changed $before $after | Where-Object { $_ -notmatch "^$([regex]::Escape($cls))#$id#" })
            $self = @(Changed $before $after | Where-Object { $_ -match "^$([regex]::Escape($cls))#$id#" })
            if ($cls -eq 'Button' -and $kind -in 0, 1 -and -not $diff.Count -and -not $popped.Count) {
                Finding fail "Dialog '$title': button $label does nothing visible" (Shot "dead-$title-$id" $dlg)
            } elseif ($cls -eq 'Button' -and $kind -notin 0, 1 -and -not $self.Count -and -not $diff.Count) {
                Finding fail "Dialog '$title': clicking $label does not change it" (Shot "dead-$title-$id" $dlg)
            } else {
                $what = @()
                if ($diff.Count) { $what += "$($diff.Count) other control(s) changed" }
                if ($popped.Count) { $what += ($popped -join '; ') }
                Pass "Dialog '$title': $label $(if ($what.Count) { '-> ' + ($what -join ', ') } else { 'responds' })"
            }
            foreach ($c in [W]::Children($dlg)) { if ([W]::IsWindowEnabled($c) -and [W]::IsWindowVisible($c)) { $everEnabled[[W]::GetDlgCtrlID($c)] = $true } }
        }
    }
    if ([W]::IsWindow($dlg)) {
        $never = @([W]::Children($dlg) | Where-Object { [W]::GetParent($_) -eq $dlg -and [W]::IsWindowVisible($_) -and [W]::ClassName($_) -ne 'Static' -and -not $everEnabled.ContainsKey([W]::GetDlgCtrlID($_)) } | ForEach-Object { Describe $_ })
        # Windows cannot turn classic logs off, so the box is greyed for them. The log properties section
        # checks that, and turns another log off with the box.
        if ($title -eq 'Log Properties') { $never = @($never | Where-Object { (Strip-Mnemonic $_) -notmatch 'Enable logging' }) }
        if ($never.Count) { Finding polish "Dialog '$title': never enabled while every other control was tried: $($never -join ', ') (unused element?)" }
        Shot "dialog-$title-after-clicks" $dlg | Out-Null
    }

    # Closing: Cancel (or Close), Esc, and the close box.
    $cancel = [W]::GetDlgItem($dlg, 2)
    $ways = @()
    if ($cancel -ne [IntPtr]::Zero) { $ways += 'Cancel button' } else { $ways += 'Close button' }
    $ways += 'Esc', 'close box'
    foreach ($way in $ways) {
        if (-not [W]::IsWindow($dlg)) {
            if (-not $Reopen) { break }
            $dlg = & $Reopen
            if (-not $dlg) { Finding fail "Could not reopen dialog '$title'"; break }
        }
        [W]::Front($dlg); Start-Sleep -Milliseconds 150
        switch ($way) {
            'Cancel button' { Press-Button $dlg 2 | Out-Null }
            'Close button' { Press-Button $dlg 1 | Out-Null }
            'Esc' { [W]::Key(0x1B, $false, $false, $false) }
            'close box' { [W]::PostMessage($dlg, 0x0112, [IntPtr]0xF060, [IntPtr]::Zero) | Out-Null }   # SC_CLOSE
        }
        $closed = Wait-Until { -not [W]::IsWindow($dlg) } 3
        Handle-Popups "closing '$title' with $way" | Out-Null
        Check $closed "Dialog '$title' closes with $way"
        if (-not $closed) { Close-Window $dlg }
    }
    $script:currentArea = 'main'
}

# ---------------------------------------------------------------------------------------------------------------
# Menus

function Menu-Model($bar) {
    # The app greys its items when a menu is about to open, so ask for that before reading them.
    if ($bar -eq $script:menu) { [W]::SendMessage($script:main, 0x0117, $bar, [IntPtr]::Zero) | Out-Null }   # WM_INITMENUPOPUP
    $items = @()
    for ($t = 0; $t -lt [W]::GetMenuItemCount($bar); $t++) {
        $sub = [W]::GetSubMenu($bar, $t)
        $top = Strip-Mnemonic ([W]::MenuText($bar, $t))
        for ($p = 0; $p -lt [W]::GetMenuItemCount($sub); $p++) {
            $state = [W]::GetMenuState($sub, [uint32]$p, 0x400)
            if ($state -band 0x800) { continue }   # separator
            $raw = [W]::MenuText($sub, $p)
            $items += [pscustomobject]@{
                top = $t; pos = $p; id = [W]::GetMenuItemID($sub, $p); raw = $raw; menu = $top
                name = Strip-Mnemonic $raw; enabled = -not ($state -band 3); checked = [bool]($state -band 8)
            }
        }
    }
    return $items
}

function Check-MenuText($bar, $label) {
    $tops = @(); for ($t = 0; $t -lt [W]::GetMenuItemCount($bar); $t++) { $tops += [W]::MenuText($bar, $t) }
    Check-Mnemonics $tops "$label bar"
    for ($t = 0; $t -lt $tops.Count; $t++) {
        $sub = [W]::GetSubMenu($bar, $t)
        $texts = @(); for ($p = 0; $p -lt [W]::GetMenuItemCount($sub); $p++) { if (-not ([W]::GetMenuState($sub, [uint32]$p, 0x400) -band 0x800)) { $texts += [W]::MenuText($sub, $p) } }
        Check-Mnemonics $texts "$label > $(Strip-Mnemonic $tops[$t])"
        # Two separators in a row, or one at an end.
        $prevSep = $true
        for ($p = 0; $p -lt [W]::GetMenuItemCount($sub); $p++) {
            $sep = [bool]([W]::GetMenuState($sub, [uint32]$p, 0x400) -band 0x800)
            if ($sep -and $prevSep) { Finding polish "$label > $(Strip-Mnemonic $tops[$t]) has a separator at the top or two in a row" }
            $prevSep = $sep
        }
        if ($prevSep -and [W]::GetMenuItemCount($sub) -gt 0) { Finding polish "$label > $(Strip-Mnemonic $tops[$t]) ends with a separator" }
    }
}

function Check-Mnemonics($texts, $label) {
    $keys = @{}
    foreach ($t in $texts) {
        $name = Strip-Mnemonic $t
        if ($t -notmatch '(?<!&)&([^&])') { Finding polish "$label`: '$name' has no access key (underlined letter)"; continue }
        $c = $Matches[1].ToUpper()
        if ($keys.ContainsKey($c)) { Finding polish "$label`: '$name' and '$($keys[$c])' share the access key '$c'" } else { $keys[$c] = $name }
    }
}

# Opens a top-level menu with the mouse and clicks one item. Returns $false if the item could not be found.
function Click-Menu($top, $pos) {
    [W]::Front($script:main); Start-Sleep -Milliseconds 150
    $r = New-Object W+RECT
    if (-not [W]::GetMenuItemRect($script:main, $script:menu, [uint32]$top, [ref]$r)) { return $false }
    $c = Center $r
    [W]::Click($c[0], $c[1], $false)
    if (-not (Wait-Until { [W]::FindWindowEx([IntPtr]::Zero, [IntPtr]::Zero, '#32768', [NullString]::Value) -ne [IntPtr]::Zero } 3 100)) {
        [W]::Front($script:main); [W]::Click($c[0], $c[1], $false)
        if (-not (Wait-Until { [W]::FindWindowEx([IntPtr]::Zero, [IntPtr]::Zero, '#32768', [NullString]::Value) -ne [IntPtr]::Zero } 3 100)) { return $false }
    }
    Start-Sleep -Milliseconds 200
    $sub = [W]::GetSubMenu($script:menu, $top)
    if (-not [W]::GetMenuItemRect([IntPtr]::Zero, $sub, [uint32]$pos, [ref]$r)) { [W]::Key(0x1B, $false, $false, $false); [W]::Key(0x1B, $false, $false, $false); return $false }
    $c = Center $r
    [W]::Click($c[0], $c[1], $false)
    Start-Sleep -Milliseconds 200
    if ([W]::InMenuMode($script:main)) { [W]::Key(0x1B, $false, $false, $false); [W]::Key(0x1B, $false, $false, $false); Start-Sleep -Milliseconds 100 }
    return $true
}

function Menu-Item($name) {
    return Menu-Model $script:menu | Where-Object { $_.name -eq $name } | Select-Object -First 1
}

function Invoke-Menu($name) {
    $m = Menu-Item $name
    if (-not $m) { throw "no menu item '$name'" }
    if (-not (Click-Menu $m.top $m.pos)) { Log "menu click failed for '$name'; sending the command"; [W]::Command($script:main, $m.id) }
}

function Main-State {
    $s = @{}
    if (-not (Alive)) { return $s }
    $s.status = Status
    $parts = $s.status -split ' \| '
    for ($i = 0; $i -lt $parts.Count; $i++) { if ($parts[$i].Trim()) { $script:statusUsed[$i] = $true } }
    $s.count = [W]::ListCount($script:list)
    $s.sel = [W]::ListSelected($script:list)
    $s.row0 = Row 0
    $s.cols = [W]::HeaderCount($script:header)
    $s.headers = ((0..([math]::Max(0, $s.cols - 1))) | ForEach-Object { '{0}:{1:X}' -f [W]::HeaderText($script:header, $_), ([W]::HeaderFormat($script:header, $_) -band 0x600) }) -join ','
    $t = [W]::GetText($script:detail); $s.detail = '{0}:{1}' -f $t.Length, $t.GetHashCode()
    $sel = [W]::TreeNext($script:tree, [IntPtr]::Zero, 9); $s.tree = if ($sel -ne [IntPtr]::Zero) { [W]::TreeText($script:tree, $sel) } else { '' }
    $s.treeCount = [int][W]::SendMessage($script:tree, 0x1105, [IntPtr]::Zero, [IntPtr]::Zero)
    $s.checks = (Menu-Model $script:menu | ForEach-Object { if ($_.checked) { $_.id } }) -join ','
    $s.clipboard = Clip-Hash
    return $s
}

# Clicks one menu item (or runs $Action), waits, handles what pops up, and records what visibly changed.
function Try-Command($label, [scriptblock]$Action, [int[]]$Prefer = @(2, 7, 1), [scriptblock]$Reopen = $null, $Raw = '') {
    $before = Main-State
    & $Action
    Start-Sleep -Milliseconds 600
    # The first file dialog on a fresh machine takes a while to load.
    if ($Raw -match '\.\.\.') { Wait-Until { @(Popups).Count } 10 | Out-Null }
    $popped = @(Handle-Popups $label $Prefer $Reopen)
    Wait-Quiet 15 | Out-Null
    Watch $label
    $after = Main-State
    $changes = @(Changed $before $after)
    $effect = @()
    if ($popped.Count) { $effect += $popped }
    if ($changes.Count) { $effect += "changed: $($changes -join ', ')" }
    # Windows UX: "..." means the command asks for more input before it acts.
    if ($Raw -match '\.\.\.') {
        if (-not ($popped | Where-Object { $_ -match 'dialog|message' })) { Finding polish "'$label' ends with '...' but opened no dialog" }
    } elseif ($Raw -and $Raw -notmatch 'Find &Next' -and ($popped | Where-Object { $_ -match "dialog '(Filter Current Log|Custom View|Find|Add/Remove Columns)'|file dialog" })) {
        Finding polish "'$label' opens a dialog that asks for input, but has no '...'"
    }
    return [pscustomobject]@{ effect = $effect; popped = $popped; changes = $changes }
}

$script:statusUsed = @{}
$script:menuSeen = @{}   # id -> @{ name; enabled count; effect count }

function Walk-Menus($state, [string[]]$Skip = @()) {
    if ($SkipMenuWalk) { return }
    $script:currentArea = "menus ($state)"
    Log "walking every menu item: $state"
    foreach ($m in @(Menu-Model $script:menu)) {
        $key = '{0}' -f $m.id
        if (-not $script:menuSeen.ContainsKey($key)) { $script:menuSeen[$key] = [pscustomobject]@{ name = "$($m.menu) > $($m.name)"; enabled = 0; effects = 0; states = @() } }
        $rec = $script:menuSeen[$key]
        $fresh = Menu-Item $m.name
        if ($Skip -contains $m.name) { continue }
        if (-not $fresh.enabled) {
            # A greyed item must not do anything when clicked.
            $r = Try-Command "$($m.menu) > $($m.name) (greyed)" { Click-Menu $fresh.top $fresh.pos | Out-Null }
            if ($r.popped.Count) { Finding fail "Greyed menu item '$($m.menu) > $($m.name)' still did something: $($r.popped -join '; ')" }
            continue
        }
        $rec.enabled++
        $item = $fresh
        $script:reopenName = $item.name
        $r = Try-Command "$($m.menu) > $($m.name)" { if (-not (Click-Menu $item.top $item.pos)) { [W]::Command($script:main, $item.id) } } @(2, 7, 1) { Invoke-Menu $script:reopenName; return (Find-Dialog-Any) } $m.raw
        if ($r.effect.Count) {
            $rec.effects++; $rec.states += $state
            Pass "$($m.menu) > $($m.name): $($r.effect -join ' | ')"
        } else {
            Log "       $($m.menu) > $($m.name): no visible effect in state '$state'"
        }
        Restore-Baseline $state
    }
}

function Find-Dialog-Any {
    $h = [IntPtr]::Zero
    Wait-Until { $script:found = @(Popups | Where-Object { [W]::ClassName($_) -eq '#32770' }) | Select-Object -First 1; $script:found } 8 | Out-Null
    $h = $script:found; $script:found = [IntPtr]::Zero
    if ($h) { Start-Sleep -Milliseconds 250 }
    return $h
}

function Select-Row([int]$i) {
    [W]::ListEnsureVisible($script:list, $i)
    $r = [W]::ListItemRect($script:list, $i); $c = [W]::ClientScreenRect($script:list)
    [W]::Front($script:main)
    [W]::Click($c.Left + 40, $c.Top + [int](($r.Top + $r.Bottom) / 2), $false); Start-Sleep -Milliseconds 500
}

# Undo what a menu command may have changed, so the next one starts from the same place.
$script:baselineTarget = 'Application'
function Restore-Baseline($state) {
    foreach ($h in Popups) { Close-Window $h }
    # Refresh and the like drop the selection; the commands for one event need it.
    if ([W]::ListCount($script:list) -gt 0 -and [W]::ListSelected($script:list) -lt 0) { Select-Row 0 }
    $s = Main-State
    if ($s.cols -ne $script:defaultCols) { Set-Columns-Default }
    if ($script:baselineChecks -ne $null -and $s.checks -ne $script:baselineChecks) {
        foreach ($name in 'Show Analytic and Debug Logs', 'Use the classic reader for classic logs') {
            $m = Menu-Item $name
            $want = $script:baselineChecks -split ',' -contains "$($m.id)"
            if ($m.checked -ne $want) { [W]::Command($script:main, $m.id); Start-Sleep -Milliseconds 800; Wait-Quiet | Out-Null }
        }
    }
}

# ---------------------------------------------------------------------------------------------------------------
# Tree

function Tree-Items {
    $out = New-Object System.Collections.ArrayList
    $stack = New-Object System.Collections.Stack
    $root = [W]::TreeNext($script:tree, [IntPtr]::Zero, 0)
    $item = $root
    $depth = 0
    function Visit($h, $path) {
        while ($h -ne [IntPtr]::Zero) {
            $text = [W]::TreeText($script:tree, $h)
            [void]$out.Add([pscustomobject]@{ h = $h; text = $text; path = "$path/$text" })
            [W]::TreeExpand($script:tree, $h)
            $child = [W]::TreeNext($script:tree, $h, 4)
            if ($child -ne [IntPtr]::Zero) { Visit $child "$path/$text" }
            $h = [W]::TreeNext($script:tree, $h, 1)
        }
    }
    Visit $root ''
    return $out
}

function Select-Tree($path) {
    $item = Tree-Items | Where-Object { $_.path -eq $path -or $_.path -like "*/$path" } | Select-Object -First 1
    if (-not $item) { return $false }
    Click-TreeItem $item.h
    return $true
}

$script:lastTreeClick = [datetime]::MinValue; $script:lastTreeX = $script:lastTreeY = -1000
function Click-TreeItem($h) {
    [W]::TreeEnsureVisible($script:tree, $h); Start-Sleep -Milliseconds 80
    $r = [W]::TreeItemRect($script:tree, $h)
    $p = New-Object W+POINT; $p.X = [int](($r.Left + $r.Right) / 2); $p.Y = [int](($r.Top + $r.Bottom) / 2)
    $tr = [W]::ClientScreenRect($script:tree)
    [W]::Front($script:main)
    $x = $tr.Left + $p.X; $y = $tr.Top + $p.Y
    # Two quick clicks on one spot (rows scroll under the mouse) are a double-click to Windows, which selects nothing.
    if ([math]::Abs($x - $script:lastTreeX) -le 8 -and [math]::Abs($y - $script:lastTreeY) -le 8) {
        $left = [W]::GetDoubleClickTime() + 60 - ((Get-Date) - $script:lastTreeClick).TotalMilliseconds
        if ($left -gt 0) { Start-Sleep -Milliseconds ([int]$left) }
    }
    [W]::Click($x, $y, $false)
    $script:lastTreeClick = Get-Date; $script:lastTreeX = $x; $script:lastTreeY = $y
}

# ---------------------------------------------------------------------------------------------------------------
# File dialogs

$script:fileDialogSaid = @()   # message boxes that followed the last file dialog
function Fill-FileDialog($dlg, $path, [string]$type = $null) {
    $script:fileDialogSaid = @()
    [W]::Front($dlg); Start-Sleep -Milliseconds 300
    if ($type) {
        # The dialog fills this list a moment after it appears.
        $script:typeCombo = $null
        Wait-Until {
            foreach ($c in [W]::Children($dlg)) {
                if ([W]::ClassName($c) -ne 'ComboBox' -or -not [W]::IsWindowVisible($c)) { continue }
                for ($i = 0; $i -lt [W]::ComboCount($c); $i++) { if ([W]::ComboItem($c, $i) -like "$type*") { $script:typeCombo = $c; return $true } }
            }
            return $false
        } 5 | Out-Null
        $combo = $script:typeCombo
        if ($combo) {
            $n = [W]::ComboCount($combo)
            $index = (0..($n - 1)) | Where-Object { [W]::ComboItem($combo, $_) -like "$type*" } | Select-Object -First 1
            Click-Window $combo; Start-Sleep -Milliseconds 250
            [W]::Key(0x24, $false, $false, $false)
            for ($i = 0; $i -lt $index; $i++) { [W]::Key(0x28, $false, $false, $false) }
            [W]::Key(0x0D, $false, $false, $false); Start-Sleep -Milliseconds 300
            if ([W]::GetText($combo) -notlike "$type*") { Finding fail "Could not pick file type '$type' in the file dialog (it shows '$([W]::GetText($combo))')" }
        } else { Finding fail "The file dialog has no file type '$type'" }
    }
    $edit = [W]::Children($dlg) | Where-Object { [W]::ClassName($_) -eq 'Edit' -and [W]::IsWindowVisible($_) -and [W]::ClassName([W]::GetParent($_)) -eq 'ComboBox' } | Select-Object -First 1
    if (-not $edit) { $edit = [W]::Children($dlg) | Where-Object { [W]::ClassName($_) -eq 'Edit' -and [W]::IsWindowVisible($_) } | Select-Object -First 1 }
    Click-Window $edit; Start-Sleep -Milliseconds 100
    [W]::Key(0x41, $true, $false, $false)
    [W]::Type($path); Start-Sleep -Milliseconds 200
    [W]::Key(0x0D, $false, $false, $false)
    Start-Sleep -Milliseconds 800
    # "Replace it?" and similar follow-up boxes.
    foreach ($h in Popups) {
        if (-not [W]::IsWindow($h) -or $h -eq $dlg) { continue }
        if ((Kind $h) -eq 'confirm') { Answer-Confirm $h 6 }
        elseif ((Kind $h) -eq 'message') { $script:fileDialogSaid += "message '$([W]::GetText($h))': $(MessageText $h)"; Answer $h @(6, 1) }
    }
    return (Wait-Until { -not [W]::IsWindow($dlg) } 5)
}

function Find-FileDialog([double]$Seconds = 10) {
    Wait-Until { $script:found = @(Popups | Where-Object { (Kind $_) -eq 'file' }) | Select-Object -First 1; $script:found } $Seconds | Out-Null
    $h = $script:found; $script:found = [IntPtr]::Zero
    return $h
}

function Set-Columns-Default {
    Invoke-Menu 'Add/Remove Columns...'
    $d = Find-Dialog 'Add/Remove Columns'
    if ($d) { Press-Button $d 200 | Out-Null; Start-Sleep -Milliseconds 200; Press-Button $d 1 | Out-Null; Wait-Until { -not [W]::IsWindow($d) } 5 | Out-Null }
}

# ===============================================================================================================
# The run

Log "event-viewer-rs UI walk: $Exe"
Log "results: $OutDir"

# Test data: a few events of each level from our own source, so filter and find have something to match.
$script:currentArea = 'setup'
foreach ($e in @(@('information', 101), @('warning', 102), @('error', 103), @('information', 104))) {
    & eventcreate.exe /l Application /t $e[0] /so EvUiWalk /id $e[1] /d "ui-walk test event $($e[1])" 2>&1 | Out-Null
}
foreach ($p in Get-Process event-viewer-rs -ErrorAction SilentlyContinue) { Stop-Process -Id $p.Id -Force }
Start-App
Check ([W]::ListCount($script:list) -gt 0) 'Application opens with rows' "status: $(Status)"
Shot 'opened' | Out-Null
$script:defaultCols = [W]::HeaderCount($script:header)
$lc = [W]::ClientScreenRect($script:list)
$script:baselineChecks = (Main-State).checks
$skip = @('Exit', 'Restart as administrator')
if ($Safe) { $skip += 'Clear Log...' }
$allPath = Join-Path $files 'all.evtx'

# --- Main window: inventory and layout --------------------------------------------------------------------------
$script:currentArea = 'main window'
try {
Enter-Section
$all = [W]::Children($script:main)
foreach ($k in $all) {
    if (-not [W]::IsWindowVisible($k) -and [W]::GetParent($k) -eq $script:main) { Finding polish "Main window has a hidden control: $(Describe $k) (hidden or unused element)" }
}
Check-Layout $script:main 'Main window'
Check-Paint $script:main 'Main window'
Check-MenuText $script:menu 'Menu'
# Column headers: text that does not fit.
$hfont = Font-For $script:main $false
for ($i = 0; $i -lt [W]::HeaderCount($script:header); $i++) {
    $t = [W]::HeaderText($script:header, $i); $r = [W]::HeaderItemRect($script:header, $i)
    $need = (Measure-Text $t $hfont).Width + [int](16 * (Scale $script:main))
    if ($need -gt $r.Right - $r.Left) { Finding glitch "Column header '$t' is cut off at its default width ($($r.Right - $r.Left) px, needs about $need)" (Shot 'header-clipped') }
}
# Status bar parts: text that does not fit.
for ($i = 0; $i -lt [W]::StatusParts($script:status); $i++) {
    $t = [W]::StatusPart($script:status, $i); $r = [W]::StatusPartRect($script:status, $i)
    if ($t -and (Measure-Text $t $hfont).Width + 8 -gt $r.Right - $r.Left -and $i -lt [W]::StatusParts($script:status) - 1) { Finding glitch "Status bar part $i cuts off '$t'" (Shot 'status-clipped') }
}
# Tree, list and detail pane must not overlap and must leave the gaps the splitters use.
$tr = [W]::Rect($script:tree); $lr = [W]::Rect($script:list); $dr = [W]::Rect($script:detail); $sr = [W]::Rect($script:status)
Check ($lr.Left -ge $tr.Right) 'List starts right of the tree' "tree right $($tr.Right), list left $($lr.Left)"
Check ($dr.Top -ge $lr.Bottom) 'Detail pane starts below the list' "list bottom $($lr.Bottom), detail top $($dr.Top)"
Check ($sr.Top -ge [math]::Max($tr.Bottom, $dr.Bottom)) 'Status bar is below the panes'

# Row selected for the commands that need one.
Click-Window $script:list; Start-Sleep -Milliseconds 300
$r0 = [W]::ListItemRect($script:list, 0); $lc = [W]::ClientScreenRect($script:list)
[W]::Click($lc.Left + 40, $lc.Top + [int](($r0.Top + $r0.Bottom) / 2), $false); Start-Sleep -Milliseconds 600
Check ([W]::ListSelected($script:list) -eq 0) 'Clicking the first row selects it'
Wait-Until { [W]::GetText($script:detail).Length -gt 0 } 10 | Out-Null
Check ([W]::GetText($script:detail).Length -gt 0) 'The detail pane shows the selected event'

# --- Every menu item, log open and a row selected ---------------------------------------------------------------
Walk-Menus 'log open, row selected' $skip

# --- Keyboard shortcuts ------------------------------------------------------------------------------------------
} catch { Section-Failed $_ }
$script:currentArea = 'shortcuts'
try {
Enter-Section
Select-Tree 'Windows Logs/Application' | Out-Null; Wait-Rows | Out-Null
Click-Window $script:list; Start-Sleep -Milliseconds 300
$r0 = [W]::ListItemRect($script:list, 0); [W]::Click($lc.Left + 40, $lc.Top + [int](($r0.Top + $r0.Bottom) / 2), $false); Start-Sleep -Milliseconds 400
$shortcuts = @(
    @{ name = 'Ctrl+F'; vk = 0x46; ctrl = $true; expect = "dialog 'Find'" },
    @{ name = 'Ctrl+O'; vk = 0x4F; ctrl = $true; expect = "file dialog 'Open Saved Log'" },
    @{ name = 'Enter'; vk = 0x0D; expect = "dialog 'Event Properties'" },
    @{ name = 'Ctrl+C'; vk = 0x43; ctrl = $true; expect = 'clipboard' },
    @{ name = 'Ctrl+Shift+C'; vk = 0x43; ctrl = $true; shift = $true; expect = 'clipboard' },
    @{ name = 'F5'; vk = 0x74; expect = 'any' },
    @{ name = 'F3'; vk = 0x72; expect = 'any' },
    @{ name = 'Esc'; vk = 0x1B; expect = 'none' }
)
foreach ($k in $shortcuts) {
    Set-Clipboard -Value "before $($k.name)"
    [W]::Front($script:main); Click-Window $script:list; Start-Sleep -Milliseconds 200
    # Clicking the middle of the list may select another row; that is fine.
    $r = Try-Command "shortcut $($k.name)" { [W]::Key([byte]$k['vk'], [bool]$k['ctrl'], [bool]$k['shift'], $false) }
    switch ($k.expect) {
        'clipboard' {
            $clip = (Get-Clip)
            $ok = if ($k['shift']) { $clip -match '<Event ' } else { $clip -match 'Log Name:' }
            Check $ok "$($k.name) copies the selected event" ($clip.Substring(0, [math]::Min(60, $clip.Length)) -replace "`r?`n", ' / ')
        }
        'any' { Check ($r.effect.Count -gt 0) "$($k.name) runs" ($r.effect -join ' | ') }
        'none' { Check (-not $r.popped.Count) "$($k.name) does nothing unexpected" }
        default { Check (@($r.popped | Where-Object { $_ -like "*$($k.expect)*" }).Count -gt 0) "$($k.name) opens $($k.expect)" ($r.popped -join ' | ') }
    }
}

# --- Rows: double-click, right-click menu -----------------------------------------------------------------------
} catch { Section-Failed $_ }
$script:currentArea = 'list'
try {
Enter-Section
$r0 = [W]::ListItemRect($script:list, 1)
$y = $lc.Top + [int](($r0.Top + $r0.Bottom) / 2)
$r = Try-Command 'double-click a row' { [W]::Click($lc.Left + 60, $y, $false); Start-Sleep -Milliseconds 40; [W]::Click($lc.Left + 60, $y, $false) }
Check (@($r.popped | Where-Object { $_ -match 'Event Properties' }).Count) 'Double-clicking a row opens Event Properties' ($r.popped -join ' | ')

$r = Try-Command 'right-click a row' { [W]::Click($lc.Left + 60, $y, $true); Start-Sleep -Milliseconds 500; Shot 'context-menu' | Out-Null; [W]::Key(0x1B, $false, $false, $false) }
Check ([W]::ListSelected($script:list) -eq 1) 'Right-clicking a row selects it'
# Each item of the right-click menu, by position.
$ctxItems = 'Event Properties', 'Copy Details as Text', 'Copy as XML', 'Attach Task To This Event...', 'Filter Current Log...', 'Find...', 'Create Custom View...', 'Save All Events As...'
for ($i = 0; $i -lt $ctxItems.Count; $i++) {
    Set-Clipboard -Value 'before context menu'
    $idx = $i
    $r = Try-Command "right-click menu > $($ctxItems[$i])" {
        [W]::Front($script:main)
        [W]::Click($lc.Left + 60, $y, $true)
        Wait-Until { [W]::FindWindowEx([IntPtr]::Zero, [IntPtr]::Zero, '#32768', [NullString]::Value) -ne [IntPtr]::Zero } 3 | Out-Null
        Start-Sleep -Milliseconds 200
        # Down to the item (the separator is skipped by the keyboard), then Enter.
        for ($d = 0; $d -le $idx; $d++) { [W]::Key(0x28, $false, $false, $false) }
        [W]::Key(0x0D, $false, $false, $false)
    } @(2, 7, 1) $null "$($ctxItems[$i])"
    Check ($r.effect.Count -gt 0) "Right-click menu > $($ctxItems[$i]) does something" ($r.effect -join ' | ')
}

# Selection stays put when the list reloads (F5).
Select-Row 2
$selText = Row ([W]::ListSelected($script:list))
Try-Command 'F5 with a row selected' { [W]::Front($script:main); [W]::Key(0x74, $false, $false, $false) } | Out-Null
Wait-Until { [W]::ListSelected($script:list) -ge 0 } 5 | Out-Null
$sel = [W]::ListSelected($script:list)
Check ($sel -ge 0 -and (Row $sel) -eq $selText) 'F5 (Refresh) keeps the selected event' "row $sel; was '$selText'"

# Keyboard in the list: Down, End, Home, Page Down move the selection and the detail pane follows.
Click-Window $script:list
foreach ($k in @(@('Down', 0x28), @('End', 0x23), @('Home', 0x24), @('Page Down', 0x22))) {
    $beforeDetail = [W]::GetText($script:detail)
    $beforeSel = [W]::ListSelected($script:list)
    [W]::Key([byte]$k[1], $false, $false, $false); Start-Sleep -Milliseconds 800
    Watch "list key $($k[0])"
    $afterSel = [W]::ListSelected($script:list)
    Check (($afterSel -ne $beforeSel) -or ($k[0] -eq 'Home' -and $afterSel -eq 0)) "$($k[0]) moves the list selection" "$beforeSel -> $afterSel"
    Wait-Until { [W]::GetText($script:detail) -ne $beforeDetail } 5 | Out-Null
    Check (([W]::GetText($script:detail) -ne $beforeDetail) -or ($afterSel -eq $beforeSel)) "the detail pane follows $($k[0])"
}
Shot 'list-keys' | Out-Null
[W]::Key(0x24, $false, $false, $false); Start-Sleep -Milliseconds 400

# --- Column headers: click each, drag one ------------------------------------------------------------------------
} catch { Section-Failed $_ }
$script:currentArea = 'column headers'
try {
Enter-Section
$n = [W]::HeaderCount($script:header)
for ($i = 0; $i -lt $n; $i++) {
    $t = [W]::HeaderText($script:header, $i)
    foreach ($pass in 1, 2) {
        $hr = [W]::HeaderItemRect($script:header, $i); $hw = [W]::Rect($script:header)
        $before = Row 0
        [W]::Front($script:main)
        [W]::Click($hw.Left + [int](($hr.Left + $hr.Right) / 2), $hw.Top + [int](($hr.Top + $hr.Bottom) / 2), $false)
        Wait-Until { -not (Busy) -and [W]::ListCount($script:list) -gt 0 } 90 | Out-Null
        Start-Sleep -Milliseconds 400
        Watch "clicking column '$t'"
        $Popped = Handle-Popups "clicking column '$t'"
        $fmts = (0..($n - 1)) | ForEach-Object { [W]::HeaderFormat($script:header, $_) -band 0x600 }
        $arrows = @($fmts | Where-Object { $_ -ne 0 }).Count
        Check (($fmts[$i] -ne 0) -and $arrows -eq 1) "Clicking '$t' ($pass) shows one sort arrow, on that column" "arrows on $arrows column(s); status: $(Status)"
        # The first column values must be in order.
        $vals = @((0..([math]::Min(15, [W]::ListCount($script:list)) - 1)) | ForEach-Object { [W]::ItemText($script:list, $_, $i) })
        $asc = ($fmts[$i] -band 0x400) -ne 0
        $sorted = $true
        for ($j = 1; $j -lt $vals.Count; $j++) {
            $a = $vals[$j - 1]; $b = $vals[$j]
            $na = 0; $nb = 0
            $cmp = if ([int]::TryParse($a, [ref]$na) -and [int]::TryParse($b, [ref]$nb)) { $na.CompareTo($nb) } else { [string]::Compare($a, $b, $true) }
            if (($asc -and $cmp -gt 0) -or (-not $asc -and $cmp -lt 0)) { $sorted = $false }
        }
        if ($t -match 'Event ID') { Check $sorted "Rows are in order after clicking '$t' ($(if ($asc) { 'ascending' } else { 'descending' }))" ($vals[0..([math]::Min(4, $vals.Count - 1))] -join ', ') }
    }
}
Shot 'sorted' | Out-Null
# Back to newest first.
$hr = [W]::HeaderItemRect($script:header, 1); $hw = [W]::Rect($script:header)
for ($k = 0; $k -lt 2 -and ([W]::HeaderFormat($script:header, 1) -band 0x200) -eq 0; $k++) {
    [W]::Click($hw.Left + [int](($hr.Left + $hr.Right) / 2), $hw.Top + 8, $false); Wait-Quiet 60 | Out-Null
}
# Drag the first header to the third place.
$h0 = [W]::HeaderText($script:header, 0)
$r0 = [W]::HeaderItemRect($script:header, 0); $r2 = [W]::HeaderItemRect($script:header, 2)
$sx = $hw.Left + [int](($r0.Left + $r0.Right) / 2); $sy = $hw.Top + [int](($r0.Top + $r0.Bottom) / 2)
[W]::SetCursorPos($sx, $sy) | Out-Null; Start-Sleep -Milliseconds 100
[W]::mouse_event([W]::LEFTDOWN, 0, 0, 0, [UIntPtr]::Zero)
$tx = $hw.Left + $r2.Right - 10
for ($i = 1; $i -le 15; $i++) { [W]::SetCursorPos($sx + [int](($tx - $sx) * $i / 15), $sy) | Out-Null; Start-Sleep -Milliseconds 30 }
[W]::mouse_event([W]::LEFTUP, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 600
Watch 'dragging a column header'
$order = [W]::Remote($script:header, 0x1211, [IntPtr]$n, (New-Object byte[] (4 * $n)), 4 * $n)   # HDM_GETORDERARRAY
$first = [BitConverter]::ToInt32($order, 0)
Check ($first -ne 0) "Dragging the '$h0' header moves the column" "order: $((0..($n-1)) | ForEach-Object { [BitConverter]::ToInt32($order, 4 * $_) })"
Shot 'column-dragged' | Out-Null
Restore-Baseline 'columns'

# --- Splitters and window sizes ----------------------------------------------------------------------------------
} catch { Section-Failed $_ }
$script:currentArea = 'layout'
try {
Enter-Section
function Drag([double]$x, [double]$y, [double]$dx, [double]$dy) {
    [W]::SetCursorPos([int]$x, [int]$y) | Out-Null; Start-Sleep -Milliseconds 150
    [W]::mouse_event([W]::LEFTDOWN, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 120
    for ($i = 1; $i -le 10; $i++) { [W]::SetCursorPos([int]($x + $dx * $i / 10), [int]($y + $dy * $i / 10)) | Out-Null; Start-Sleep -Milliseconds 30 }
    [W]::mouse_event([W]::LEFTUP, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 300
}
[W]::Front($script:main)
$tr = [W]::Rect($script:tree); $lr = [W]::Rect($script:list)
Drag (($tr.Right + $lr.Left) / 2) ($lr.Top + 100) 120 0
$lr2 = [W]::Rect($script:list)
Check ([math]::Abs($lr2.Left - $lr.Left) -gt 60) 'Dragging the tree/list gap resizes the panes' "list left $($lr.Left) -> $($lr2.Left)"
$dr = [W]::Rect($script:detail)
Drag ($lr2.Left + 200) (($lr2.Bottom + $dr.Top) / 2) 0 (-120)
$dr2 = [W]::Rect($script:detail)
Check ([math]::Abs($dr2.Top - $dr.Top) -gt 60) 'Dragging the list/detail gap resizes the panes' "detail top $($dr.Top) -> $($dr2.Top)"
# Dragging a splitter all the way must not make a pane vanish. Positions are read afresh before every drag, and
# each drag must really move something, so a missed splitter cannot pass.
function Drag-TreeGap([double]$dx) { $t = [W]::Rect($script:tree); $l = [W]::Rect($script:list); Drag (($t.Right + $l.Left) / 2) ($l.Top + 100) $dx 0 }
function Drag-DetailGap([double]$dy) { $l = [W]::Rect($script:list); $d = [W]::Rect($script:detail); Drag (($d.Left + $d.Right) / 2) (($l.Bottom + $d.Top) / 2) 0 $dy }
$treeHome = [W]::Rect($script:tree).Right
$x0 = [W]::Rect($script:list).Left; Drag-TreeGap -2000
$t = [W]::Rect($script:tree); $x1 = [W]::Rect($script:list).Left
Check ($x1 -lt $x0 -and $t.Right - $t.Left -gt 20) 'The tree keeps a minimum width when its gap is dragged far left' "tree width $($t.Right - $t.Left), list left $x0 -> $x1"
Shot 'splitter-far-left' | Out-Null
Drag-TreeGap 4000
$l = [W]::Rect($script:list)
Check ($l.Left -gt $x1 -and $l.Right - $l.Left -gt 20) 'The list keeps a minimum width when the gap is dragged far right' "list width $($l.Right - $l.Left), list left $x1 -> $($l.Left)"
Shot 'splitter-far-right' | Out-Null
Drag-TreeGap ($treeHome - [W]::Rect($script:tree).Right)
$y0 = [W]::Rect($script:detail).Top; Drag-DetailGap 4000
$d = [W]::Rect($script:detail)
Check ($d.Top -gt $y0 -and $d.Bottom - $d.Top -gt 10) 'The detail pane keeps a minimum height when its gap is dragged far down' "detail height $($d.Bottom - $d.Top), top $y0 -> $($d.Top)"
Shot 'splitter-far-down' | Out-Null
$y1 = $d.Top; Drag-DetailGap -4000
$l = [W]::Rect($script:list); $d = [W]::Rect($script:detail)
Check ($d.Top -lt $y1 -and $l.Bottom - $l.Top -gt 10) 'The list keeps a minimum height when the gap is dragged far up' "list height $($l.Bottom - $l.Top), detail top $y1 -> $($d.Top)"
Shot 'splitter-vertical-extremes' | Out-Null
Watch 'dragging the splitters'
# Put the splitters back near the default.
$wr = [W]::Rect($script:main)
Drag-TreeGap ($wr.Left + 280 - [W]::Rect($script:tree).Right)
Drag-DetailGap ($wr.Top + [int](($wr.Bottom - $wr.Top) * 0.6) - [W]::Rect($script:list).Bottom)
foreach ($size in @(@(400, 300, 'small'), @(1600, 1000, 'large'), @(640, 480, 'VGA'))) {
    [W]::ShowWindow($script:main, 9) | Out-Null
    [W]::MoveWindow($script:main, 20, 20, [int]($size[0] * (Scale $script:main)), [int]($size[1] * (Scale $script:main)), $true) | Out-Null
    Start-Sleep -Milliseconds 700
    Watch "resizing to $($size[2])"
    Check-Layout $script:main "Main window ($($size[2]) $($size[0])x$($size[1]))"
    foreach ($c in $script:tree, $script:list, $script:detail, $script:status) {
        $r = [W]::Rect($c)
        if ($r.Right - $r.Left -lt 1 -or $r.Bottom - $r.Top -lt 1) { Finding glitch "At $($size[2]) size ($($size[0])x$($size[1])) $(Describe $c) has no room" (Shot "size-$($size[2])") }
    }
    Shot "size-$($size[2])" | Out-Null
}
[W]::ShowWindow($script:main, 3) | Out-Null; Start-Sleep -Milliseconds 700
Check-Layout $script:main 'Main window (maximized)'; Shot 'maximized' | Out-Null
[W]::ShowWindow($script:main, 6) | Out-Null; Start-Sleep -Milliseconds 500; Watch 'minimize'
[W]::ShowWindow($script:main, 9) | Out-Null; Start-Sleep -Milliseconds 700; Watch 'restore'
Check-Paint $script:main 'Main window after restore'
[W]::MoveWindow($script:main, 40, 40, [int](1100 * (Scale $script:main)), [int](720 * (Scale $script:main)), $true) | Out-Null
Start-Sleep -Milliseconds 500

# --- End-to-end checks -------------------------------------------------------------------------------------------
} catch { Section-Failed $_ }
$script:currentArea = 'scenarios'
try {
Enter-Section
Select-Tree 'Windows Logs/Application' | Out-Null; Wait-Rows | Out-Null; Wait-Quiet | Out-Null

# Filter by our test event ID.
Invoke-Menu 'Filter Current Log...'
$d = Find-Dialog 'Filter Current Log'
Check ($d -ne [IntPtr]::Zero) 'Filter Current Log opens'
if ($d) {
    $hints = @(120, 121, 122, 123, 124, 125) | ForEach-Object { [W]::GetText([W]::GetDlgItem($d, $_)) }
    Check (-not ($hints -join '')) 'Filter boxes start empty (the <All ...> hints are cue banners)' ($hints -join ' | ')
    [W]::SetText([W]::GetDlgItem($d, 121), 'not-a-number')
    Press-Button $d 1 | Out-Null; Start-Sleep -Milliseconds 600
    $popped = Handle-Popups 'filter with a bad event ID' @(1) $null 0 $d
    Check (@($popped | Where-Object { $_ -match 'message' }).Count -and [W]::IsWindow($d)) 'A bad event ID is refused with a message and the dialog stays open' ($popped -join ' | ')
    [W]::SetText([W]::GetDlgItem($d, 121), '102')
    Press-Button $d 1 | Out-Null
}
Wait-Until { (Status) -match 'Filtered' -and -not (Busy) } 30 | Out-Null
$count = [W]::ListCount($script:list)
$ids = @((0..([math]::Min($count, 20) - 1)) | ForEach-Object { [W]::ItemText($script:list, $_, 3) } | Sort-Object -Unique)
Check ($count -ge 1 -and ($ids -join ',') -eq '102') 'Filter by event ID 102 shows only event 102' "rows $count, ids $($ids -join ','), status: $(Status)"
Shot 'filtered' | Out-Null
Walk-Menus 'filter on' $skip
# Access keys: Alt+E goes to the Event IDs box, Alt+C ticks Critical.
Invoke-Menu 'Filter Current Log...'; $d = Find-Dialog 'Filter Current Log'
if ($d) {
    Press-Button $d 140 | Out-Null; Start-Sleep -Milliseconds 200
    [W]::Key(0x45, $false, $false, $true); Start-Sleep -Milliseconds 200; [W]::Type('77'); Start-Sleep -Milliseconds 200
    [W]::Key(0x43, $false, $false, $true); Start-Sleep -Milliseconds 200
    $ids = [W]::GetText([W]::GetDlgItem($d, 121)); $critical = [W]::Checked([W]::GetDlgItem($d, 110))
    Check ($ids -eq '77' -and $critical -eq 1) 'Alt+letter reaches the fields of Filter Current Log' "Event IDs '$ids', Critical $critical"
    Close-Window $d
}

Select-Tree 'Windows Logs/Application' | Out-Null; Wait-Rows | Out-Null
Invoke-Menu 'Filter Current Log...'; $d = Find-Dialog 'Filter Current Log'
if ($d) {
    # Start from empty fields: the filter of the step before may still be on.
    Press-Button $d 140 | Out-Null; Start-Sleep -Milliseconds 200
    # Level check boxes: Error only.
    foreach ($id in 110..114) { if ([W]::Checked([W]::GetDlgItem($d, $id)) -eq 1) { Click-Window ([W]::GetDlgItem($d, $id)) } }
    $err = (110..114 | Where-Object { (Strip-Mnemonic ([W]::GetText([W]::GetDlgItem($d, $_)))) -match 'Error' } | Select-Object -First 1)
    Click-Window ([W]::GetDlgItem($d, $err)); Start-Sleep -Milliseconds 200
    Press-Button $d 1 | Out-Null
    Wait-Until { (Status) -match 'Filtered' -and -not (Busy) } 30 | Out-Null
    $levels = @((0..([math]::Min([W]::ListCount($script:list), 20) - 1)) | ForEach-Object { [W]::ItemText($script:list, $_, 0) } | Sort-Object -Unique)
    Check (($levels -join ',') -eq 'Error') 'Filter by level Error shows only errors' "levels: $($levels -join ',')"
}
# Save filtered events in each format, and all events as .evtx.
$saved = @{}
foreach ($fmt in @(@('Event Files', 'filtered.evtx'), @('XML', 'filtered.xml'), @('Text', 'filtered.txt'), @('CSV', 'filtered.csv'))) {
    $path = Join-Path $files $fmt[1]
    Remove-Item $path -ErrorAction SilentlyContinue
    Invoke-Menu 'Save Filtered Events As...'
    $fd = Find-FileDialog
    if (-not $fd) { Finding fail 'Save Filtered Events As opened no file dialog'; break }
    Fill-FileDialog $fd ([IO.Path]::GetFileNameWithoutExtension($path) | ForEach-Object { Join-Path $files $_ }) $fmt[0] | Out-Null
    Wait-Until { (Test-Path $path) -and -not (Busy) } 30 | Out-Null
    Handle-Popups "saving $($fmt[1])" | Out-Null
    $len = if (Test-Path $path) { (Get-Item $path).Length } else { 0 }
    Check ($len -gt 0) "Save Filtered Events As $($fmt[0]) writes $($fmt[1])" "$len bytes; status: $(Status)"
    $saved[$fmt[1]] = $path
}
if ($saved['filtered.csv'] -and (Test-Path $saved['filtered.csv'])) {
    $csv = @(Import-Csv $saved['filtered.csv'])
    $csvLevels = @($csv | ForEach-Object { $_.Level } | Sort-Object -Unique)
    Check ($csv.Count -eq [W]::ListCount($script:list) -and ($csvLevels -join ',') -eq 'Error') 'The saved CSV has exactly the filtered (Error) rows' "$($csv.Count) rows, levels $($csvLevels -join ',')"
}
if ($saved['filtered.xml'] -and (Test-Path $saved['filtered.xml'])) {
    try { [xml](Get-Content $saved['filtered.xml'] -Raw) | Out-Null; Pass 'The saved XML parses' } catch { Finding fail "The saved XML does not parse: $($_.Exception.Message)" }
}
# A name typed with another extension than the chosen type.
Invoke-Menu 'Save Filtered Events As...'
$fd = Find-FileDialog
if ($fd) {
    Fill-FileDialog $fd (Join-Path $files 'typed-name.csv') | Out-Null
    Wait-Quiet | Out-Null; Start-Sleep -Seconds 2
    $typed = Join-Path $files 'typed-name.csv'
    $rows = if (Test-Path $typed) { @(Import-Csv $typed).Count } else { -1 }
    Check ($rows -gt 0 -and $rows -eq [W]::ListCount($script:list) -and -not (Test-Path "$typed.evtx")) "Typing 'name.csv' in Save As saves a CSV, whatever the chosen type" "$rows rows; $((Get-ChildItem $files -Filter 'typed-name*').Name -join ', ')"
}
# A name without an extension: the added one may lead to a file that is already there.
$old = Join-Path $files 'no-extension.evtx'; Set-Content $old 'old'
Invoke-Menu 'Save Filtered Events As...'
$fd = Find-FileDialog
if ($fd) {
    Fill-FileDialog $fd (Join-Path $files 'no-extension') | Out-Null
    Wait-Quiet | Out-Null; Start-Sleep -Seconds 1
    Check ("$script:fileDialogSaid" -match 'already exists') 'Save As asks before replacing a file when it adds the extension itself' "$script:fileDialogSaid"
    Check ((Get-Item $old).Length -gt 100) 'Answering Yes replaces the file' "$((Get-Item $old).Length) bytes"
}
Invoke-Menu 'Clear Filter'; Wait-Until { (Status) -notmatch 'Filtered' } 15 | Out-Null
Check ((Status) -notmatch 'Filtered') 'Clear Filter shows every event' (Status)
Check (-not (Menu-Item 'Clear Filter').enabled) 'Clear Filter is greyed once no filter is on'

$allPath = Join-Path $files 'all.evtx'
Invoke-Menu 'Save All Events As...'
$fd = Find-FileDialog
if ($fd) { Fill-FileDialog $fd $allPath 'Event Files' | Out-Null }
Wait-Until { (Test-Path $allPath) -and -not (Busy) } 60 | Out-Null
Check ((Test-Path $allPath) -and (Get-Item $allPath).Length -gt 0) 'Save All Events As writes an .evtx' (Status)

# Find, Find Next, Esc.
Invoke-Menu 'Find...'
$d = Find-Dialog 'Find'
if ($d) {
    [W]::SetText([W]::GetDlgItem($d, 100), 'ui-walk test event')
    Press-Button $d 1 | Out-Null
    Wait-Until { (Status) -match 'Found|No (more )?events|not found' } 30 | Out-Null
    $s = Status
    Check ($s -match 'Found') 'Find selects a matching event' $s
    $first = [W]::ListSelected($script:list)
    [W]::Front($script:main); [W]::Key(0x72, $false, $false, $false)
    Wait-Until { [W]::ListSelected($script:list) -ne $first } 15 | Out-Null
    Check ([W]::ListSelected($script:list) -ne $first) 'F3 finds the next match' "row $first -> $([W]::ListSelected($script:list)); status: $(Status)"
    Check ((Row ([W]::ListSelected($script:list))) -match '10[1-4]') 'The found row is one of the test events' (Row ([W]::ListSelected($script:list)))
}
Invoke-Menu 'Find...'
$d = Find-Dialog 'Find'
if ($d) {
    [W]::SetText([W]::GetDlgItem($d, 100), 'no-such-text-anywhere-4711')
    Press-Button $d 1 | Out-Null
    Wait-Until { (Status) -match 'No |not found' -or (@(Popups).Count -gt 0) } 60 | Out-Null
    $popped = Handle-Popups 'find with no match' @(1)
    Check (((Status) -match 'No |not found') -or $popped.Count) 'Find with no match says so' "status: $(Status) $($popped -join ' | ')"
}

# Event Properties: modes, Previous / Next, Copy.
Select-Tree 'Windows Logs/Application' | Out-Null; Wait-Rows | Out-Null
Click-Window $script:list; [W]::Key(0x24, $false, $false, $false); [W]::Key(0x28, $false, $false, $false); Start-Sleep -Milliseconds 500
Invoke-Menu 'Event Properties'
$d = Find-Dialog 'Event Properties'
if ($d) {
    $edit = [W]::GetDlgItem($d, 110)
    Wait-Until { [W]::GetText($edit) -match 'Log Name:' } 10 | Out-Null
    $general = [W]::GetText($edit)
    Check ($general -match 'Log Name:' -and $general -match 'Event ID:') 'Event Properties: General shows the event' (($general -split "`n")[0])
    Check-ValueColumn $edit 'Event Properties'
    Press-Button $d 101 | Out-Null; Start-Sleep -Milliseconds 800
    $friendly = [W]::GetText($edit)
    Check ($friendly -ne $general -and $friendly.Length -gt 0) 'Event Properties: Friendly View shows something else'
    Press-Button $d 102 | Out-Null; Start-Sleep -Milliseconds 800
    $xml = [W]::GetText($edit)
    Check ($xml -match '<Event ') 'Event Properties: XML View shows the XML'
    Press-Button $d 100 | Out-Null; Start-Sleep -Milliseconds 500
    $sel = [W]::ListSelected($script:list)
    Press-Button $d 122 | Out-Null; Start-Sleep -Milliseconds 800
    Check ([W]::ListSelected($script:list) -eq $sel + 1 -and [W]::GetText($edit) -ne $general) 'Event Properties: Next moves to the next event' "row $sel -> $([W]::ListSelected($script:list))"
    Press-Button $d 121 | Out-Null; Start-Sleep -Milliseconds 800
    Check ([W]::ListSelected($script:list) -eq $sel -and [W]::GetText($edit) -eq $general) 'Event Properties: Previous goes back'
    # Previous on the first row.
    Click-Window $script:list
    Set-Clipboard -Value 'nothing'
    Press-Button $d 120 | Out-Null; Start-Sleep -Milliseconds 800
    Check ((Get-Clip) -match 'Log Name:') 'Event Properties: Copy copies the event'
    Close-Window $d
}
[W]::Front($script:main); Click-Window $script:list; [W]::Key(0x24, $false, $false, $false); Start-Sleep -Milliseconds 400
Invoke-Menu 'Event Properties'
$d = Find-Dialog 'Event Properties'
if ($d) {
    $edit = [W]::GetDlgItem($d, 110)
    Wait-Until { [W]::GetText($edit) -match 'Log Name:' } 10 | Out-Null
    $t = [W]::GetText($edit)
    Press-Button $d 121 | Out-Null; Start-Sleep -Milliseconds 600
    $popped = Handle-Popups 'Previous on the first event' @(1) $null 0 $d
    Watch 'Previous on the first event'
    Check (-not [W]::IsWindowEnabled([W]::GetDlgItem($d, 121)) -and [W]::IsWindowEnabled([W]::GetDlgItem($d, 122))) 'Event Properties: only Previous is greyed on the first event'
    # Previous reaches the first event and is greyed while it has the focus; the keyboard has to keep working.
    Press-Button $d 122 | Out-Null; Start-Sleep -Milliseconds 400
    Press-Button $d 121 | Out-Null; Start-Sleep -Milliseconds 400
    $at = [W]::ListSelected($script:list)
    [W]::Key(0x20, $false, $false, $false); Start-Sleep -Milliseconds 400
    Check ($at -eq 0 -and [W]::ListSelected($script:list) -eq 1) 'Event Properties: the keyboard moves on to Next when Previous is greyed' "row $at, then row $([W]::ListSelected($script:list)) after Space"
    Close-Window $d
}
[W]::Front($script:main); Click-Window $script:list; [W]::Key(0x23, $false, $false, $false); Start-Sleep -Milliseconds 400
Invoke-Menu 'Event Properties'
$d = Find-Dialog 'Event Properties'
if ($d) {
    Check ([W]::IsWindowEnabled([W]::GetDlgItem($d, 121)) -and -not [W]::IsWindowEnabled([W]::GetDlgItem($d, 122))) 'Event Properties: only Next is greyed on the last event'
    Close-Window $d
}

# Detail pane modes.
[W]::Front($script:main); Click-Window $script:list; Start-Sleep -Milliseconds 300
$texts = @{}
foreach ($mode in 'Detail pane: General', 'Detail pane: Friendly View', 'Detail pane: XML View') {
    Invoke-Menu $mode; Start-Sleep -Milliseconds 1000
    $texts[$mode] = [W]::GetText($script:detail)
    Check ((Menu-Item $mode).checked) "$mode is ticked after choosing it"
}
Check (($texts.Values | Sort-Object -Unique).Count -eq 3) 'The three detail pane modes show different text'
Check ($texts['Detail pane: XML View'] -match '<Event ') 'Detail pane: XML View shows XML'
Invoke-Menu 'Detail pane: General'; Start-Sleep -Milliseconds 500
Check-ValueColumn $script:detail 'Detail pane'

# Add/Remove Columns: all on, then defaults.
Invoke-Menu 'Add/Remove Columns...'
$d = Find-Dialog 'Add/Remove Columns'
if ($d) {
    $boxes = @([W]::Children($d) | Where-Object { [W]::ClassName($_) -eq 'Button' -and ([W]::Style($_) -band 0xF) -in 2, 3 })
    foreach ($b in $boxes) { if ([W]::Checked($b) -ne 1) { Click-Window $b } }
    Press-Button $d 1 | Out-Null
    Start-Sleep -Milliseconds 800
    Check ([W]::HeaderCount($script:header) -eq $boxes.Count) 'Add/Remove Columns: all columns on shows every column' "$([W]::HeaderCount($script:header)) of $($boxes.Count)"
    Shot 'all-columns' | Out-Null
    $hfont = Font-For $script:main $false
    for ($i = 0; $i -lt [W]::HeaderCount($script:header); $i++) {
        $t = [W]::HeaderText($script:header, $i); $r = [W]::HeaderItemRect($script:header, $i)
        $need = (Measure-Text $t $hfont).Width + [int](16 * (Scale $script:main))
        if ($need -gt $r.Right - $r.Left) { Finding glitch "Column header '$t' is cut off when added ($($r.Right - $r.Left) px, needs about $need)" (Shot 'header-clipped-all') }
        $v = [W]::ItemText($script:list, 0, $i)
        if (-not $v -and $t -notmatch 'Keywords|User|Op|Correlation|Task|Relat|Activity') { Finding info "Column '$t' is empty for the first row" }
    }
    # None ticked is refused.
    Invoke-Menu 'Add/Remove Columns...'
    $d = Find-Dialog 'Add/Remove Columns'
    if ($d) {
        foreach ($b in @([W]::Children($d) | Where-Object { [W]::ClassName($_) -eq 'Button' -and ([W]::Style($_) -band 0xF) -in 2, 3 })) { if ([W]::Checked($b) -eq 1) { Click-Window $b } }
        Press-Button $d 1 | Out-Null; Start-Sleep -Milliseconds 500
        $popped = Handle-Popups 'columns with none ticked' @(1) $null 0 $d
        Check (@($popped | Where-Object { $_ -match 'message' }).Count -and [W]::IsWindow($d)) 'Add/Remove Columns refuses no columns' ($popped -join ' | ')
        Close-Window $d
    }
    Set-Columns-Default
    Check ([W]::HeaderCount($script:header) -eq $script:defaultCols) 'Restore Defaults brings back the default columns'
}

# Custom views: create, edit, export, import, delete.
} catch { Section-Failed $_ }
$script:currentArea = 'custom views'
try {
Enter-Section
Invoke-Menu 'Create Custom View...'
$d = Find-Dialog 'Custom View'
if ($d) {
    Press-Button $d 1 | Out-Null; Start-Sleep -Milliseconds 500
    $popped = Handle-Popups 'custom view with no name' @(1) $null 0 $d
    Check (@($popped | Where-Object { $_ -match 'name' }).Count) 'Create Custom View asks for a name' ($popped -join ' | ')
    [W]::SetText([W]::GetDlgItem($d, 150), 'UI Walk View')
    [W]::SetText([W]::GetDlgItem($d, 151), 'made by ui-walk')
    [W]::SetText([W]::GetDlgItem($d, 152), 'Application')
    [W]::SetText([W]::GetDlgItem($d, 121), '101-104')
    Press-Button $d 1 | Out-Null
}
Wait-Until { @(Tree-Items | Where-Object { $_.text -eq 'UI Walk View' }).Count -gt 0 } 10 | Out-Null
Check (@(Tree-Items | Where-Object { $_.text -eq 'UI Walk View' }).Count) 'The new custom view appears in the tree'
Select-Tree 'Custom Views/UI Walk View' | Out-Null
Wait-Rows 20 | Out-Null; Wait-Quiet | Out-Null
$ids = @((0..([math]::Min([W]::ListCount($script:list), 20) - 1)) | ForEach-Object { [W]::ItemText($script:list, $_, 3) } | Sort-Object -Unique)
Check ($ids.Count -ge 1 -and -not ($ids | Where-Object { $_ -notin '101', '102', '103', '104' })) 'The custom view shows only its events' "ids: $($ids -join ',')"
Shot 'custom-view' | Out-Null
# An XML filter narrows the open view, and Clear Filter brings the view's events back.
$viewRows = [W]::ListCount($script:list)
Invoke-Menu 'Filter Current Log...'
$d = Find-Dialog 'Filter Current Log'
if ($d) {
    Press-Button $d 130 | Out-Null; Start-Sleep -Milliseconds 300   # Edit query manually
    [W]::SetText([W]::GetDlgItem($d, 131), '*[System[(EventID=102)]]')
    Press-Button $d 1 | Out-Null
}
Handle-Popups 'XML filter on a custom view' @(1) | Out-Null
Wait-Until { (Status) -match 'Filtered' } 10 | Out-Null; Wait-Quiet | Out-Null
$ids = @((0..([math]::Min([W]::ListCount($script:list), 20) - 1)) | ForEach-Object { [W]::ItemText($script:list, $_, 3) } | Sort-Object -Unique)
Check (($ids -join ',') -eq '102') 'An XML filter narrows a custom view' "ids: $($ids -join ',')"
Invoke-Menu 'Clear Filter'; Wait-Quiet | Out-Null
Check ([W]::ListCount($script:list) -eq $viewRows) 'Clear Filter brings back every event of the custom view' "$([W]::ListCount($script:list)) of $viewRows"
Walk-Menus 'custom view open' ($skip + 'Delete Custom View')

Select-Tree 'Custom Views/UI Walk View' | Out-Null; Wait-Quiet | Out-Null
Invoke-Menu 'Edit Custom View...'
$d = Find-Dialog 'Custom View'
if ($d) {
    Check ([W]::GetText([W]::GetDlgItem($d, 150)) -eq 'UI Walk View') 'Edit Custom View shows the saved name'
    # A view made with the fields comes back in the fields.
    $idBox = [W]::GetDlgItem($d, 121)
    $shown = "logs '$([W]::GetText([W]::GetDlgItem($d, 152)))', IDs '$([W]::GetText($idBox))'"
    Shot 'edit-view' $d | Out-Null
    Check ([W]::IsWindowEnabled($idBox) -and $shown -eq "logs 'Application', IDs '101-104'") 'Edit Custom View shows the fields the view was made with' $shown
    [W]::SetText($idBox, '102'); Press-Button $d 1 | Out-Null
    Wait-Quiet | Out-Null; Start-Sleep -Seconds 1
    $ids = @((0..([math]::Min([W]::ListCount($script:list), 20) - 1)) | ForEach-Object { [W]::ItemText($script:list, $_, 3) } | Sort-Object -Unique)
    Check (($ids -join ',') -eq '102') 'Editing the custom view in the fields applies the new filter' "ids: $($ids -join ',')"
}
Invoke-Menu 'Edit Custom View...'
$d = Find-Dialog 'Custom View'
if ($d) {
    Press-Button $d 130 | Out-Null; Start-Sleep -Milliseconds 300   # Edit query manually
    $xml = [W]::GetText([W]::GetDlgItem($d, 131))
    Check ($xml -match 'EventID=102') 'Edit Custom View shows the saved query as XML when asked' $xml.Substring(0, [math]::Min(120, $xml.Length))
    $new = $xml -replace '\*\[System\[.*?\]\]', '*[System[(EventID=103)]]'
    [W]::SetText([W]::GetDlgItem($d, 131), $new)
    Press-Button $d 1 | Out-Null
    Wait-Quiet | Out-Null; Start-Sleep -Seconds 1
    $ids = @((0..([math]::Min([W]::ListCount($script:list), 20) - 1)) | ForEach-Object { [W]::ItemText($script:list, $_, 3) } | Sort-Object -Unique)
    Check (($ids -join ',') -eq '103') 'Editing the custom view as XML applies the new filter' "ids: $($ids -join ',')"
}
$viewXml = Join-Path $files 'ui-walk-view.xml'
Invoke-Menu 'Export Custom View...'
$fd = Find-FileDialog
if ($fd) { Fill-FileDialog $fd $viewXml | Out-Null; Start-Sleep -Milliseconds 500 }
Check ((Test-Path $viewXml) -and (Get-Content $viewXml -Raw) -match '<ViewerConfig') 'Export Custom View writes the view XML'
Invoke-Menu 'Delete Custom View'
Start-Sleep -Milliseconds 500
$box = Popups | Where-Object { (Kind $_) -eq 'message' } | Select-Object -First 1
Check ($box -and (MessageText $box) -match 'UI Walk View') 'Delete Custom View asks first, naming the view'
if ($box) { Answer $box @(6) }
Wait-Until { -not @(Tree-Items | Where-Object { $_.text -eq 'UI Walk View' }).Count } 10 | Out-Null
Check (-not @(Tree-Items | Where-Object { $_.text -eq 'UI Walk View' }).Count) 'Delete Custom View removes it from the tree'
if (Test-Path $viewXml) {
    Invoke-Menu 'Import Custom View...'
    $fd = Find-FileDialog
    if ($fd) { Fill-FileDialog $fd $viewXml | Out-Null }
    Wait-Until { @(Tree-Items | Where-Object { $_.text -eq 'UI Walk View' }).Count -gt 0 } 10 | Out-Null
    Handle-Popups 'import custom view' @(1) | Out-Null
    Check (@(Tree-Items | Where-Object { $_.text -eq 'UI Walk View' }).Count) 'Import Custom View brings it back'
    # Leave nothing behind, so the walk can run again on the same machine.
    Select-Tree 'Custom Views/UI Walk View' | Out-Null; Wait-Quiet | Out-Null
    Invoke-Menu 'Delete Custom View'; Start-Sleep -Milliseconds 500
    $box = Popups | Where-Object { (Kind $_) -eq 'message' } | Select-Object -First 1
    if ($box) { Answer $box @(6) }
    Check (Wait-Until { -not @(Tree-Items | Where-Object { $_.text -eq 'UI Walk View' }).Count } 10) 'The imported view can be deleted too'
}
$bad = Join-Path $files 'not-a-view.xml'; Set-Content $bad '<nope/>'
Invoke-Menu 'Import Custom View...'
$fd = Find-FileDialog
if ($fd) { Fill-FileDialog $fd $bad | Out-Null }
# The message can come some seconds after the file dialog on a slow machine.
if (-not $script:fileDialogSaid) { Wait-Until { @(Popups | Where-Object { (Kind $_) -eq 'message' }).Count } 15 | Out-Null }
$popped = @($script:fileDialogSaid) + @(Handle-Popups 'import a file that is not a view' @(1))
Check (@($popped | Where-Object { $_ -match 'message' }).Count) 'Importing a file that is not a view says so' ($popped -join ' | ')

# A view made with a user name and a task category name keeps both conditions in its query.
$ev = Get-WinEvent -LogName Application -FilterXPath "*[System[Provider[@Name='EvUiWalk']]]" -MaxEvents 1 -ErrorAction SilentlyContinue
if ($ev -and $ev.UserId) {
    $sid = $ev.UserId.Value; $who = $ev.UserId.Translate([Security.Principal.NTAccount]).Value
    Select-Tree 'Windows Logs/Application' | Out-Null; Wait-Rows | Out-Null; Wait-Quiet | Out-Null
    Invoke-Menu 'Create Custom View...'; $d = Find-Dialog 'Custom View'
    if ($d) {
        Press-Button $d 140 | Out-Null; Start-Sleep -Milliseconds 200
        [W]::SetText([W]::GetDlgItem($d, 150), 'UI Walk Names')
        [W]::SetText([W]::GetDlgItem($d, 152), 'Application')
        [W]::SetText([W]::GetDlgItem($d, 122), 'No Such Category')
        Press-Button $d 1 | Out-Null; Start-Sleep -Milliseconds 500
        $popped = Handle-Popups 'custom view with an unknown task category' @(1) $null 0 $d
        Check (@($popped | Where-Object { $_ -match 'No Such Category' }).Count -and [W]::IsWindow($d)) 'Create Custom View refuses a task category name it cannot find' ($popped -join ' | ')
        [W]::SetText([W]::GetDlgItem($d, 122), 'None')
        [W]::SetText([W]::GetDlgItem($d, 124), $who)
        Press-Button $d 1 | Out-Null
    }
    Wait-Until { @(Tree-Items | Where-Object { $_.text -eq 'UI Walk Names' }).Count -gt 0 } 10 | Out-Null
    Select-Tree 'Custom Views/UI Walk Names' | Out-Null; Wait-Rows 20 | Out-Null; Wait-Quiet | Out-Null
    # Earlier sections may have moved the columns.
    $col = @(0..([W]::HeaderCount($script:header) - 1) | Where-Object { [W]::HeaderText($script:header, $_) -eq 'Source' })[0]
    $sources = @((0..([math]::Min([W]::ListCount($script:list), 20) - 1)) | ForEach-Object { [W]::ItemText($script:list, $_, $col) } | Sort-Object -Unique)
    Check ($sources -contains 'EvUiWalk') 'A custom view by user and task category name shows their events' "sources: $($sources -join ',')"
    Invoke-Menu 'Edit Custom View...'; $d = Find-Dialog 'Custom View'
    if ($d) {
        if ([W]::Checked([W]::GetDlgItem($d, 130)) -ne 1) { Press-Button $d 130 | Out-Null; Start-Sleep -Milliseconds 300 }
        $xml = [W]::GetText([W]::GetDlgItem($d, 131))
        Check ($xml -match [regex]::Escape("@UserID='$sid'") -and $xml -match 'and Task=0\)') 'The custom view query keeps the user (as a SID) and the task category (as a number)' $xml.Substring(0, [math]::Min(300, $xml.Length))
        Close-Window $d
    }
    Invoke-Menu 'Delete Custom View'; Start-Sleep -Milliseconds 500
    $box = Popups | Where-Object { (Kind $_) -eq 'message' } | Select-Object -First 1
    if ($box) { Answer $box @(6) }
}

# Saved log.
} catch { Section-Failed $_ }
$script:currentArea = 'saved log'
try {
Enter-Section
if (-not (Test-Path $allPath)) { & wevtutil.exe epl Application $allPath }   # when the scenarios section did not save it
if (Test-Path $allPath) {
    Invoke-Menu 'Open Saved Log...'
    $fd = Find-FileDialog
    if ($fd) { Fill-FileDialog $fd $allPath | Out-Null }
    Wait-Rows 30 | Out-Null; Wait-Quiet | Out-Null
    $items = Tree-Items
    Check (@($items | Where-Object { $_.path -match 'Saved Logs/' }).Count) 'Open Saved Log adds it under Saved Logs' (($items | Where-Object { $_.path -match 'Saved Logs' }).path -join ', ')
    Check ([W]::ListCount($script:list) -gt 0) 'The saved log shows rows' (Status)
    Shot 'saved-log' | Out-Null
    Walk-Menus 'saved log open' $skip
}

# Log Properties and Clear Log on Application.
} catch { Section-Failed $_ }
$script:currentArea = 'log properties'
try {
Enter-Section
Select-Tree 'Windows Logs/Application' | Out-Null; Wait-Rows | Out-Null
Invoke-Menu 'Log Properties'
$d = Find-Dialog 'Log Properties' 15
if ($d) {
    Check ([W]::GetText([W]::GetDlgItem($d, 100)) -eq 'Application') 'Log Properties shows the log name' ([W]::GetText([W]::GetDlgItem($d, 100)))
    Check ([W]::GetText([W]::GetDlgItem($d, 102)) -match 'Events:\s*\d') 'Log Properties shows the event count' (([W]::GetText([W]::GetDlgItem($d, 102))) -replace "`r?`n", ' / ')
    Check-ValueColumn ([W]::GetDlgItem($d, 102)) 'Log Properties'
    $max = [W]::GetDlgItem($d, 111)
    [W]::SetText($max, 'abc'); Press-Button $d 1 | Out-Null; Start-Sleep -Milliseconds 500
    $popped = Handle-Popups 'log size abc' @(1) $null 0 $d
    Check (@($popped | Where-Object { $_ -match 'message' }).Count -and [W]::IsWindow($d)) 'Log Properties refuses a size that is not a number' ($popped -join ' | ')
    if ($Safe) { Close-Window $d } else {
        Check (-not [W]::IsWindowEnabled([W]::GetDlgItem($d, 110))) 'Enable logging is greyed for a classic log, which Windows never turns off'
        $popped = @(); [W]::SetText($max, '30720'); Press-Button $d 113 | Out-Null; Press-Button $d 1 | Out-Null
        Wait-Quiet | Out-Null; Start-Sleep -Milliseconds 800
        $popped = @(Handle-Popups 'saving log properties' @(1))
        $maxKb = (Get-WinEvent -ListLog Application).MaximumSizeInBytes / 1KB
        Check ($maxKb -eq 30720 -and -not $popped.Count) 'Log Properties OK saves a new maximum size' "$maxKb KB (wanted 30720); $($popped -join ' | ')"
        $mode = (Get-WinEvent -ListLog Application).LogMode
        Check ("$mode" -eq 'AutoBackup') 'Log Properties OK saves what to do when the log is full' "$mode (wanted AutoBackup)"
        # A log that can be turned off.
        $opLog = 'Microsoft-Windows-AppReadiness/Admin'
        $was = (Get-WinEvent -ListLog $opLog).IsEnabled
        Select-Tree 'Microsoft/Windows/AppReadiness/Admin' | Out-Null; Wait-Quiet | Out-Null
        Invoke-Menu 'Log Properties'
        $d2 = Find-Dialog 'Log Properties' 15
        if ($d2) {
            Press-Button $d2 110 | Out-Null; Press-Button $d2 1 | Out-Null
            Wait-Quiet | Out-Null; Start-Sleep -Milliseconds 800
            $popped = @(Handle-Popups 'turning a log off' @(1))
        }
        $now = (Get-WinEvent -ListLog $opLog).IsEnabled
        Check ($d2 -and $now -eq (-not $was) -and -not $popped.Count) 'Log Properties turns a log on or off' "$opLog $was -> $now; $($popped -join ' | ')"
    }
}
$backup = Join-Path $files 'before-clear.evtx'
if (-not $Safe) {
    $script:currentArea = 'clear log'
    Select-Tree 'Windows Logs/Application' | Out-Null; Wait-Rows | Out-Null
    Invoke-Menu 'Clear Log...'
    Start-Sleep -Milliseconds 500
    $box = Popups | Where-Object { (Kind $_) -eq 'message' } | Select-Object -First 1
    Check ($box -and (MessageText $box) -match 'Application') 'Clear Log asks whether to save first'
    if ($box) {
        Answer $box @(6)   # Yes: save first.
        $fd = Find-FileDialog
        if ($fd) { Fill-FileDialog $fd $backup | Out-Null }
    }
    Wait-Until { (Status) -match '^0 events' } 15 | Out-Null
    $popped = @(Handle-Popups 'clear log' @(1))
    Check ((Status) -match '^0 events' -and -not $popped.Count) 'Clear Log clears the log without an error' "$(Status) $($popped -join ' | ')"
    Check ((Test-Path $backup) -and (Get-Item $backup).Length -gt 0) 'Clear Log saved the backup first'
    Wait-Until { [W]::ListCount($script:list) -le 1 } 10 | Out-Null
    Check ([W]::ListCount($script:list) -le 1) 'The list empties after Clear Log' "$([W]::ListCount($script:list)) rows"
    Shot 'cleared' | Out-Null
    Walk-Menus 'empty log' $skip
}

# New events while the log is open.
} catch { Section-Failed $_ }
$script:currentArea = 'new events'
try {
Enter-Section
Select-Tree 'Windows Logs/Application' | Out-Null; Wait-Quiet | Out-Null
# Two events to select from (the log may just have been cleared), and one of them selected.
foreach ($id in 106, 107) { & eventcreate.exe /l Application /t warning /so EvUiWalk /id $id /d 'ui-walk event to select' 2>&1 | Out-Null }
[W]::Front($script:main); [W]::Key(0x74, $false, $false, $false)
Wait-Until { (Row 1) -match '106' } 15 | Out-Null
Select-Row 1; $selText = Row 1
$before = [W]::ListCount($script:list)
& eventcreate.exe /l Application /t information /so EvUiWalk /id 105 /d 'ui-walk new event' 2>&1 | Out-Null
Wait-Until { (Status) -match 'new event' } 15 | Out-Null
Check ((Status) -match 'new event') 'The status bar reports a new event' (Status)
[W]::Front($script:main); [W]::Key(0x74, $false, $false, $false)
Wait-Until { [W]::ListCount($script:list) -gt $before } 15 | Out-Null
Check ([W]::ListCount($script:list) -gt $before -and (Row 0) -match '105') 'F5 shows the new event at the top' (Row 0)
Wait-Until { [W]::ListSelected($script:list) -ge 0 } 5 | Out-Null
$sel = [W]::ListSelected($script:list)
Check ($sel -gt 1 -and (Row $sel) -eq $selText -and [W]::GetText($script:detail) -match 'event to select|106') 'F5 keeps the selected event when new ones arrive above it' "row 1 -> $sel; '$selText'"
# Empty-state polish: a log with no events.
$empty = Tree-Items | Where-Object { $_.path -match 'Windows Logs/Setup$' } | Select-Object -First 1

} catch { Section-Failed $_ }
$script:currentArea = 'attach task'
try {
Enter-Section
if (-not $Safe) {
    # A real task, for one of our own events: it writes a file when the event is logged again.
    & eventcreate.exe /l Application /t warning /so EvUiWalk /id 108 /d 'ui-walk event with a task' 2>&1 | Out-Null
    $mark = Join-Path $files 'task-ran.txt'
    Select-Tree 'Windows Logs/Application' | Out-Null; Wait-Rows | Out-Null
    [W]::Front($script:main); [W]::Key(0x74, $false, $false, $false)
    Wait-Until { (Row 0) -match '108' } 15 | Out-Null
    Select-Row 0
    Invoke-Menu 'Attach Task To This Event...'
    $d = Find-Dialog 'Attach Task To This Event'
    if (-not $d) { Finding fail 'Attach Task To This Event opened no dialog' } else {
        $name = [W]::GetText([W]::GetDlgItem($d, 100))
        Check ($name -match 'EvUiWalk_108') 'Attach Task suggests a name from the event' $name
        Press-Button $d 1 | Out-Null; Start-Sleep -Milliseconds 500
        $popped = @(Handle-Popups 'attaching a task with no program' @(1) $null 0 $d)
        Check ($popped.Count -and [W]::IsWindow($d)) 'Attach Task asks for a program' ($popped -join ' | ')
        [W]::SetText([W]::GetDlgItem($d, 100), 'UI Walk Task')
        [W]::SetText([W]::GetDlgItem($d, 102), "$env:SystemRoot\System32\cmd.exe")
        [W]::SetText([W]::GetDlgItem($d, 104), "/c echo ran> `"$mark`"")
        Shot 'attach-task-filled' $d | Out-Null
        Press-Button $d 1 | Out-Null
        Wait-Until { (Status) -match 'Created the task' -or @(Popups).Count } 20 | Out-Null
        $popped = @(Handle-Popups 'creating the task' @(1))
        Check ((Status) -match 'Created the task "UI Walk Task"' -and -not $popped.Count) 'Attach Task creates the task' "$(Status) $($popped -join ' | ')"
        $task = Get-ScheduledTask -TaskPath '\Event Viewer Tasks\' -TaskName 'UI Walk Task' -ErrorAction SilentlyContinue
        Check ([bool]$task) 'The task is in Task Scheduler, under Event Viewer Tasks'
        if ($task) {
            & eventcreate.exe /l Application /t warning /so EvUiWalk /id 108 /d 'ui-walk event with a task' 2>&1 | Out-Null
            Check (Wait-Until { Test-Path $mark } 30) 'The task runs when its event is logged again'
            Unregister-ScheduledTask -TaskPath '\Event Viewer Tasks\' -TaskName 'UI Walk Task' -Confirm:$false
        }
    }
}

# --- Overview: the top item of the tree --------------------------------------------------------------------------
} catch { Section-Failed $_ }
$script:currentArea = 'overview'
try {
Enter-Section
Select-Tree 'Windows Logs/Application' | Out-Null; Wait-Rows | Out-Null
Click-TreeItem ([W]::TreeNext($script:tree, [IntPtr]::Zero, 0))
$script:ov = [IntPtr]::Zero
Wait-Until { ($script:ov = [W]::GetDlgItem($script:main, 104)) -ne [IntPtr]::Zero -and [W]::ListCount($script:ov) -ge 6 } 60 | Out-Null
Check ($script:ov -ne [IntPtr]::Zero -and [W]::ListCount($script:ov) -ge 6) 'The top tree item shows the overview' (Status)
Check (-not [W]::IsWindowVisible($script:list) -and -not [W]::IsWindowVisible($script:detail)) 'The overview takes the place of the event list and the detail pane'
Check-Layout $script:main 'Overview'
Check-Paint $script:main 'Overview'
Shot 'overview' | Out-Null
$off = @('Filter Current Log...', 'Find...', 'Save All Events As...', 'Event Properties', 'Attach Task To This Event...' | Where-Object { (Menu-Item $_).enabled })
Check (-not $off.Count) 'The commands that need a log are greyed on the overview' "still enabled: $($off -join ', ')"
function Open-OverviewRow([int]$i) {
    $rr = [W]::ListItemRect($script:ov, $i); $c = [W]::ClientScreenRect($script:ov)
    $x = $c.Left + 60; $y = $c.Top + [int](($rr.Top + $rr.Bottom) / 2)
    [W]::Front($script:main)
    [W]::Click($x, $y, $false); Start-Sleep -Milliseconds 40; [W]::Click($x, $y, $false); Start-Sleep -Milliseconds 700
}
# Our own warnings are among the events of this hour.
$rows = [W]::ListCount($script:ov)
Open-OverviewRow 2
Watch 'opening a level in the overview'
Check ([W]::ListCount($script:ov) -gt $rows) 'Double-clicking a level lists its events' "$rows -> $([W]::ListCount($script:ov)) rows"
Shot 'overview-level-open' | Out-Null
$row = @(3..([W]::ListCount($script:ov) - 1) | Where-Object { [W]::ItemText($script:ov, $_, 2) -eq 'EvUiWalk' }) | Select-Object -First 1
Check ([bool]$row) 'The overview lists the test events'
if ($row) {
    $id = [W]::ItemText($script:ov, $row, 1)
    [W]::ListEnsureVisible($script:ov, $row)
    Open-OverviewRow $row
    Wait-Until { (Status) -match 'Filtered' } 20 | Out-Null; Wait-Rows | Out-Null
    Check ([W]::GetDlgItem($script:main, 104) -eq [IntPtr]::Zero -and [W]::IsWindowVisible($script:list)) 'Double-clicking an event in the overview opens its log'
    Check ((Row 0) -match "\b$id\b" -and (Status) -match 'Filtered') 'The log shows only that event' "$(Row 0); $(Status)"
    Shot 'overview-event-open' | Out-Null
    if ((Menu-Item 'Clear Filter').enabled) { Invoke-Menu 'Clear Filter'; Wait-Quiet | Out-Null }
}

# --- Stop Search while a search runs -------------------------------------------------------------------------------
} catch { Section-Failed $_ }
$script:currentArea = 'stop search'
try {
Enter-Section
if (-not $Safe) {
    # A search reads every message, so it needs a big log to last long enough to be stopped.
    & (Join-Path $PSScriptRoot 'make-bench-log.ps1') -Count 100000 | Out-Null
    $big = Join-Path $files 'big.evtx'
    & wevtutil.exe epl EvBench $big
    Remove-EventLog -LogName EvBench
    Invoke-Menu 'Open Saved Log...'
    $fd = Find-FileDialog
    if ($fd) { Fill-FileDialog $fd $big | Out-Null }
    Wait-Until { (Status) -match '100,?000' -and -not (Busy) } 60 | Out-Null
    foreach ($way in 'menu', 'Esc') {
        Invoke-Menu 'Find...'
        $d = Find-Dialog 'Find'
        if (-not $d) { Finding fail 'Find opened no dialog'; break }
        [W]::SetText([W]::GetDlgItem($d, 100), 'no-such-text-anywhere-4711')
        Press-Button $d 1 | Out-Null
        $ran = Wait-Until { (Status) -match 'events checked' } 20 50
        Check $ran "The status bar counts the events while a search runs ($way)" (Status)
        if ($way -eq 'menu') { Invoke-Menu 'Stop Search or Save' } else { [W]::Front($script:main); [W]::Key(0x1B, $false, $false, $false) }
        $stopped = Wait-Until { (Status) -match 'Search stopped' } 5 50
        Check $stopped "Stop Search stops a running search ($way)" (Status)
        Start-Sleep -Seconds 1
        Check ((Status) -match 'Search stopped') "Nothing more comes from the stopped search ($way)" (Status)
    }
}

# --- Every tree node ------------------------------------------------------------------------------------------------
} catch { Section-Failed $_ }
$script:currentArea = 'tree'
try {
Enter-Section
Wait-Until { @(Tree-Items).Count -gt 100 } 20 | Out-Null   # the list of logs loads in the background
$items = @(Tree-Items)
Check ($items.Count -gt 100) 'The tree lists the logs of this computer' "$($items.Count) nodes"
Log "clicking $([math]::Min($items.Count, $MaxTreeItems)) of $($items.Count) tree nodes"
$slow = @()
$i = 0
foreach ($it in $items) {
    if ($i++ -ge $MaxTreeItems) { break }
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    Click-TreeItem $it.h
    Start-Sleep -Milliseconds 150
    Watch "clicking tree node $($it.path)"
    $ms = [W]::Ping($script:main, 5000)
    $popped = @(Handle-Popups "clicking tree node $($it.path)" @(1))
    if ($popped.Count) { Finding info "Clicking '$($it.path)' shows: $($popped -join ' | ')" }
    Wait-Until { -not (Busy) } 10 | Out-Null
    if ($sw.ElapsedMilliseconds -gt 9000) { $slow += $it.path }
    $s = Status
    if ($s -match 'error|failed|denied' -and $s -notmatch '\b0 error') { Finding info "Tree node '$($it.path)': status bar says '$s'" }
    if ([W]::TreeNext($script:tree, [IntPtr]::Zero, 9) -ne $it.h) {
        $sel = [W]::TreeNext($script:tree, [IntPtr]::Zero, 9)
        if ($sel -ne [IntPtr]::Zero) { Finding glitch "Clicking tree node '$($it.path)' selected '$([W]::TreeText($script:tree, $sel))' instead" }
    }
}
# A folder has no events of its own, so nothing of the log before it may stay on screen.
Select-Tree 'Windows Logs/Application' | Out-Null; Wait-Rows | Out-Null; Select-Row 0
Select-Tree 'Applications and Services Logs' | Out-Null; Wait-Quiet | Out-Null; Start-Sleep -Milliseconds 500
Shot 'folder-selected' | Out-Null
Check ([W]::ListCount($script:list) -eq 0 -and -not [W]::GetText($script:detail) -and (Status) -match 'Select a log') 'Selecting a folder empties the list and the detail pane' "$([W]::ListCount($script:list)) rows; $(Status)"
$off = @('Refresh', 'Filter Current Log...', 'Find...', 'Save All Events As...', 'Event Properties' | Where-Object { (Menu-Item $_).enabled })
Check (-not $off.Count) 'The commands that need a log are greyed for a folder' "still enabled: $($off -join ', ')"
Select-Tree 'Windows Logs/Application' | Out-Null
Check ((Wait-Rows) -and [W]::ListCount($script:list) -gt 0) 'Going back to the log shows its events again' (Status)
if ($slow.Count) { Finding polish "These logs took over 9 s to settle: $($slow[0..([math]::Min(9, $slow.Count - 1))] -join ', ')" }
Pass "clicked $([math]::Min($items.Count, $MaxTreeItems)) tree nodes"
Shot 'tree-walked' | Out-Null
# Keyboard in the tree.
Click-TreeItem $items[0].h
foreach ($k in 0x28, 0x28, 0x27, 0x28, 0x25, 0x26) { [W]::Key([byte]$k, $false, $false, $false); Start-Sleep -Milliseconds 300 }
Watch 'tree keys'

# View toggles: analytic and debug logs, classic reader.
} catch { Section-Failed $_ }
$script:currentArea = 'view toggles'
try {
Enter-Section
$n0 = (Main-State).treeCount
Invoke-Menu 'Show Analytic and Debug Logs'; Start-Sleep -Seconds 2; Wait-Quiet 30 | Out-Null
$n1 = (Main-State).treeCount
Check ((Menu-Item 'Show Analytic and Debug Logs').checked) 'Show Analytic and Debug Logs is ticked after choosing it'
Check ($n1 -gt $n0) 'Show Analytic and Debug Logs lists more logs' "$n0 -> $n1 tree nodes"
Check ((Status) -notmatch 'Listing logs') 'The status bar stops saying "Listing logs" once they are listed' (Status)
$an = Tree-Items | Where-Object { $_.text -match '/(Analytic|Debug)$' } | Select-Object -First 3
foreach ($it in $an) {
    Click-TreeItem $it.h; Start-Sleep -Milliseconds 800
    Watch "opening $($it.path)"
    $popped = Handle-Popups "opening $($it.path)" @(1)
    Wait-Quiet | Out-Null
    Pass "opened analytic/debug log $($it.path): $(Status) $($popped -join ' | ')"
}
Invoke-Menu 'Show Analytic and Debug Logs'; Start-Sleep -Seconds 2; Wait-Quiet 30 | Out-Null
Check ((Main-State).treeCount -eq $n0) 'Turning Analytic and Debug Logs off restores the list' "$((Main-State).treeCount) nodes"
Select-Tree 'Windows Logs/System' | Out-Null; Wait-Rows | Out-Null
$rowModern = Row 0
Invoke-Menu 'Use the classic reader for classic logs'; Wait-Rows | Out-Null; Wait-Quiet | Out-Null
Check ((Menu-Item 'Use the classic reader for classic logs').checked) 'The classic reader is ticked after choosing it'
Check ([W]::ListCount($script:list) -gt 0) 'The classic reader shows rows for System' "row 0: $(Row 0)"
Invoke-Menu 'Use the classic reader for classic logs'; Wait-Rows | Out-Null

# --- Restart as administrator and Exit ------------------------------------------------------------------------------
} catch { Section-Failed $_ }
$script:currentArea = 'exit'
try {
Enter-Section
if (-not $Safe) {
    $old = $script:proc
    Invoke-Menu 'Restart as administrator'
    $ok = Wait-Until { $old.HasExited } 15
    if ($ok) {
        $new = Get-Process event-viewer-rs -ErrorAction SilentlyContinue | Where-Object { $_.Id -ne $old.Id } | Select-Object -First 1
        Check ([bool]$new) 'Restart as administrator starts a new instance' "old exit code $($old.ExitCode)"
        if ($new) {
            $script:proc = $new
            Wait-Until { ($script:main = [W]::FindWindowEx([IntPtr]::Zero, [IntPtr]::Zero, 'EventViewerRsMain', [NullString]::Value)) -ne [IntPtr]::Zero -and [W]::Pid($script:main) -eq $new.Id } 20 | Out-Null
            Bind-Main; Wait-Rows | Out-Null
            Invoke-Menu 'Exit'
            Check (Wait-Until { $new.HasExited } 10) 'File > Exit closes the restarted instance'
        }
    } else {
        Finding info 'Restart as administrator did not restart the app (a UAC prompt may have been refused)'
    }
}
foreach ($p in Get-Process event-viewer-rs -ErrorAction SilentlyContinue) { Stop-Process -Id $p.Id -Force }
Start-App
Invoke-Menu 'Exit'
$exited = Wait-Until { $script:proc.HasExited } 10
Check $exited 'File > Exit closes the app'
if ($exited) { Check ($script:proc.ExitCode -eq 0) 'The app exits with code 0' "code $($script:proc.ExitCode)" }
# Closing with the close box too.
Start-App
[W]::PostMessage($script:main, 0x0112, [IntPtr]0xF060, [IntPtr]::Zero) | Out-Null
Check (Wait-Until { $script:proc.HasExited } 10) 'The close box closes the app'
if ($script:proc.HasExited) { Check ($script:proc.ExitCode -eq 0) 'The app exits with code 0 from the close box' "code $($script:proc.ExitCode)" }

} catch { Section-Failed $_ }
# ---------------------------------------------------------------------------------------------------------------
# Wrap-up: dead and never-enabled menu items, crashes in the event log, the report

$script:currentArea = 'menus (all states)'
foreach ($rec in $script:menuSeen.Values) {
    if ($Only) { break }   # a partial run does not visit every state
    if ($rec.name -match 'Exit|Restart as administrator|Delete Custom View|Clear Log') { continue }
    if ($rec.effects -eq 0 -and $rec.name -match 'Refresh|Stop Search') { Finding info "Menu item '$($rec.name)' showed no visible change (expected when nothing is running or new)"; continue }
    if ($rec.enabled -eq 0) { Finding polish "Menu item '$($rec.name)' was greyed in every state tried (unused?)" }
    elseif ($rec.effects -eq 0) { Finding fail "Menu item '$($rec.name)' did nothing visible in any state tried" }
}
$errs = @(Get-WinEvent -FilterHashtable @{ LogName = 'Application'; Id = 1000, 1002; StartTime = $startTime } -ErrorAction SilentlyContinue | Where-Object { $_.Message -match 'event-viewer-rs' })
foreach ($e in $errs) { Finding fail "Application Error event $($e.Id): $(($e.Message -split "`n")[0])" }
if (Test-Path $crashLog) { Finding fail "Crash log written: $((Get-Content $crashLog -TotalCount 2) -join ' ')" }
for ($i = 0; $i -lt 3 -and -not $Only; $i++) { if (-not $script:statusUsed.ContainsKey($i)) { Finding polish "Status bar part $i stayed empty in every state (unused element)" } }
Log "slowest UI response seen: $script:maxLatency ms"
if ($script:maxLatency -gt 500) { Finding polish "The UI thread once took $script:maxLatency ms to answer (non-blocking goal)" }

Write-Report
$bad = @($script:findings | Where-Object { $_.severity -in 'fail', 'glitch' -or ($Strict -and $_.severity -eq 'polish') })
if ($bad.Count) { exit 1 }
exit 0
