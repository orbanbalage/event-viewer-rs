<#
.SYNOPSIS
  Times how long each viewer takes from launch until the first events are shown.
.DESCRIPTION
  Compares event-viewer-rs with the built-in Event Viewer (eventvwr.msc) on the same log.
  Run it in Windows PowerShell 5.1 (it uses UI Automation), from the repository root, after
  `cargo build --release`. Each viewer is started and closed automatically, -Runs times, and the median is shown.
  The built-in viewer is timed by polling its window with UI Automation every 50 ms until the first event row
  exists, so its numbers include up to ~50 ms of polling overhead.

  The Classic Event Viewer (els.dll) can't be told which log to open from the command line, so time it by hand:
  open it, click the log, and note when rows appear.
.EXAMPLE
  .\scripts\compare-viewers.ps1 -Log System
.EXAMPLE
  .\scripts\make-bench-log.ps1 -Count 300000   # as administrator, once
  .\scripts\compare-viewers.ps1 -Log EvBench
#>
param(
    [string]$Log = 'System',
    [int]$Runs = 3,
    [int]$TimeoutSeconds = 300
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes

$exe = Join-Path $PSScriptRoot '..\target\release\event-viewer-rs.exe'
if (-not (Test-Path $exe)) { throw "Build first: cargo build --release ($exe not found)" }
$timingFile = Join-Path $env:TEMP 'event-viewer-rs-timing.txt'

function Measure-Ours {
    Remove-Item $timingFile -ErrorAction SilentlyContinue
    $p = Start-Process -FilePath $exe -ArgumentList '--log', $Log, '--timing', '--smoke-test' -PassThru
    $p.WaitForExit($TimeoutSeconds * 1000) | Out-Null
    if (-not $p.HasExited) { $p.Kill(); return $null }
    if (-not (Test-Path $timingFile)) { return $null }
    if ((Get-Content $timingFile) -match 'first_rows_ms=([\d.]+)') { return [double]$Matches[1] }
    return $null
}

function Measure-BuiltIn {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process -FilePath mmc.exe -ArgumentList 'eventvwr.msc', "/c:$Log" -PassThru
    $result = $null
    $cond = New-Object System.Windows.Automation.PropertyCondition(
        [System.Windows.Automation.AutomationElement]::ProcessIdProperty, $p.Id)
    $rowCond = New-Object System.Windows.Automation.PropertyCondition(
        [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
        [System.Windows.Automation.ControlType]::DataItem)
    while ($sw.Elapsed.TotalSeconds -lt $TimeoutSeconds) {
        $win = [System.Windows.Automation.AutomationElement]::RootElement.FindFirst(
            [System.Windows.Automation.TreeScope]::Children, $cond)
        if ($win) {
            $row = $win.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $rowCond)
            if ($row) { $result = $sw.Elapsed.TotalMilliseconds; break }
        }
        Start-Sleep -Milliseconds 50
    }
    Stop-Process -Id $p.Id -ErrorAction SilentlyContinue
    Start-Sleep -Seconds 1
    return $result
}

function Median($xs) {
    $s = @($xs | Where-Object { $_ -ne $null } | Sort-Object)
    if ($s.Count -eq 0) { return $null }
    return $s[[int][math]::Floor(($s.Count - 1) / 2)]
}

$ours = @(); $builtin = @()
for ($i = 1; $i -le $Runs; $i++) {
    Write-Host "Run $i of $Runs..."
    $ours += Measure-Ours
    $builtin += Measure-BuiltIn
}

"`nTime from launch to first events shown, log '$Log' (median of $Runs runs, ms):"
"  event-viewer-rs      : {0:N0}   (runs: {1})" -f (Median $ours), (($ours | ForEach-Object { '{0:N0}' -f $_ }) -join ', ')
"  built-in Event Viewer: {0:N0}   (runs: {1})" -f (Median $builtin), (($builtin | ForEach-Object { '{0:N0}' -f $_ }) -join ', ')
