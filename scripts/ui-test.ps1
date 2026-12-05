<#
.SYNOPSIS
  Drives event-viewer-rs like a person would and checks the visible results.
.DESCRIPTION
  Run in Windows PowerShell 5.1 from the repository root, after `cargo build --release`. Writing the test event
  needs administrator rights. Checks:
    1. rows appear;
    2. clicking the Date and Time header reverses the order;
    3. dragging the gap between the tree and the list moves the list;
    4. dragging the gap between the list and the detail pane moves the detail pane;
    5. a new event in the open log shows "new event" in the status bar within 15 s.
  Saves a screenshot after each step to -OutDir. Exits 1 if any check fails.
#>
param(
    [string]$Log = 'Application',
    [string]$OutDir = (Join-Path $env:TEMP 'event-viewer-rs-ui-test')
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class Input {
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, int dx, int dy, uint data, UIntPtr extra);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    public const uint DOWN = 0x0002, UP = 0x0004;
}
'@

$UIA = [System.Windows.Automation.AutomationElement]
$Scope = [System.Windows.Automation.TreeScope]
$CT = [System.Windows.Automation.ControlType]
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$failures = @()

function Check($name, $ok, $detail) {
    if ($ok) { Write-Host "PASS  $name  $detail" } else { Write-Host "FAIL  $name  $detail"; $script:failures += $name }
}

function Shot($name) {
    $r = $script:win.Current.BoundingRectangle
    $bmp = New-Object System.Drawing.Bitmap ([int]$r.Width), ([int]$r.Height)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen([int]$r.X, [int]$r.Y, 0, 0, $bmp.Size)
    $bmp.Save((Join-Path $OutDir "$name.png"), [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
}

function Find($root, $type, $name) {
    $c = New-Object System.Windows.Automation.PropertyCondition($UIA::ControlTypeProperty, $type)
    if ($name) {
        $n = New-Object System.Windows.Automation.PropertyCondition($UIA::NameProperty, $name)
        $c = New-Object System.Windows.Automation.AndCondition($c, $n)
    }
    return $root.FindFirst($Scope::Descendants, $c)
}

function RowTexts($row) {
    $all = $row.FindAll($Scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    return (@($row.Current.Name) + @($all | ForEach-Object { $_.Current.Name })) -join ' | '
}

function FirstRow {
    $list = Find $script:win $CT::List $null
    if (-not $list) { return $null }
    $c = New-Object System.Windows.Automation.PropertyCondition($UIA::ControlTypeProperty, $CT::DataItem)
    return $list.FindFirst($Scope::Children, $c)
}

function StatusText {
    $sb = Find $script:win $CT::StatusBar $null
    if (-not $sb) { return '' }
    $all = $sb.FindAll($Scope::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
    return (@($sb.Current.Name) + @($all | ForEach-Object { $_.Current.Name })) -join ' | '
}

function Drag($x, $y, $dx, $dy) {
    [Input]::SetCursorPos([int]$x, [int]$y) | Out-Null; Start-Sleep -Milliseconds 150
    [Input]::mouse_event([Input]::DOWN, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 150
    for ($i = 1; $i -le 10; $i++) {
        [Input]::SetCursorPos([int]($x + $dx * $i / 10), [int]($y + $dy * $i / 10)) | Out-Null
        Start-Sleep -Milliseconds 30
    }
    [Input]::mouse_event([Input]::UP, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 300
}

function Click($x, $y) {
    [Input]::SetCursorPos([int]$x, [int]$y) | Out-Null; Start-Sleep -Milliseconds 100
    [Input]::mouse_event([Input]::DOWN, 0, 0, 0, [UIntPtr]::Zero)
    [Input]::mouse_event([Input]::UP, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 500
}

$exe = Join-Path $PSScriptRoot '..\target\release\event-viewer-rs.exe'
$p = Start-Process -FilePath $exe -ArgumentList '--log', $Log -PassThru
try {
    $cond = New-Object System.Windows.Automation.PropertyCondition($UIA::ProcessIdProperty, $p.Id)
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $script:win = $null
    while (-not $script:win -and $sw.Elapsed.TotalSeconds -lt 20) {
        $script:win = $UIA::RootElement.FindFirst($Scope::Children, $cond); Start-Sleep -Milliseconds 200
    }
    if (-not $script:win) { throw 'main window did not appear' }
    [Input]::SetForegroundWindow([IntPtr]$script:win.Current.NativeWindowHandle) | Out-Null

    Write-Host ("window: '{0}' class={1} hwnd={2}" -f $script:win.Current.Name, $script:win.Current.ClassName, $script:win.Current.NativeWindowHandle)

    # 1. Rows appear.
    $row = $null
    while (-not $row -and $sw.Elapsed.TotalSeconds -lt 30) { $row = FirstRow; Start-Sleep -Milliseconds 200 }
    Start-Sleep -Seconds 1
    $before = if ($row) { RowTexts (FirstRow) } else { '' }
    Check 'rows appear' ([bool]$row) $before
    Write-Host 'UI Automation tree (3 levels):'
    $walker = [System.Windows.Automation.TreeWalker]::ControlViewWalker
    function Dump($e, $depth) {
        if ($depth -gt 3 -or -not $e) { return }
        Write-Host (('  ' * $depth) + $e.Current.ControlType.ProgrammaticName + " '" + $e.Current.Name + "' class=" + $e.Current.ClassName)
        $c = $walker.GetFirstChild($e); $n = 0
        while ($c -and $n -lt 8) { Dump $c ($depth + 1); $c = $walker.GetNextSibling($c); $n++ }
    }
    Dump $script:win 0
    Shot '1-opened'

    # 2. Sort by date.
    $header = Find $script:win $CT::HeaderItem 'Date and Time'
    if ($header) {
        $r = $header.Current.BoundingRectangle
        Click ($r.X + $r.Width / 2) ($r.Y + $r.Height / 2)
        Start-Sleep -Seconds 1
        $after = RowTexts (FirstRow)
        Check 'date sort reverses the order' ($after -ne $before) "first row now: $after"
        Shot '2-oldest-first'
        Click ($r.X + $r.Width / 2) ($r.Y + $r.Height / 2)
        Start-Sleep -Seconds 1
        $back = RowTexts (FirstRow)
        Check 'second click restores newest first' ($back -eq $before) "first row now: $back"
    } else {
        Check 'date sort reverses the order' $false 'no "Date and Time" header item found'
    }

    # 3/4. Splitters.
    $list = Find $script:win $CT::List $null
    $tree = Find $script:win $CT::Tree $null
    $lr = $list.Current.BoundingRectangle
    $tr = $tree.Current.BoundingRectangle
    $gapX = ($tr.Right + $lr.Left) / 2
    Drag $gapX ($lr.Y + 100) 120 0
    $lr2 = (Find $script:win $CT::List $null).Current.BoundingRectangle
    Check 'vertical splitter moves the list' ([math]::Abs($lr2.Left - $lr.Left) -gt 60) "list left $($lr.Left) -> $($lr2.Left)"
    Shot '3-tree-wider'

    $edit = Find $script:win $CT::Document $null
    if (-not $edit) { $edit = Find $script:win $CT::Edit $null }
    $er = $edit.Current.BoundingRectangle
    $gapY = ($lr2.Bottom + $er.Top) / 2
    Drag ($lr2.X + 200) $gapY 0 (-120)
    $er2 = $edit.Current.BoundingRectangle
    Check 'horizontal splitter moves the detail pane' ([math]::Abs($er2.Top - $er.Top) -gt 60) "detail top $($er.Top) -> $($er2.Top)"
    Shot '4-list-shorter'

    # 5. New-event notice.
    & eventcreate.exe /l $Log /t information /so EvUiTest /id 1 /d "ui-test event" | Out-Null
    $status = ''
    $t = [System.Diagnostics.Stopwatch]::StartNew()
    while ($t.Elapsed.TotalSeconds -lt 15 -and $status -notmatch 'new event') {
        Start-Sleep -Milliseconds 500; $status = StatusText
    }
    Check 'status bar reports the new event' ($status -match 'new event') "status: $status"
    Shot '5-new-event'
}
finally {
    Stop-Process -Id $p.Id -ErrorAction SilentlyContinue
}

if ($failures.Count) { Write-Host "`n$($failures.Count) check(s) failed: $($failures -join ', ')"; exit 1 }
Write-Host "`nAll UI checks passed."
