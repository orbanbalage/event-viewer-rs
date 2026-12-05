<#
.SYNOPSIS
  Creates a classic event log "EvBench" filled with test events, for benchmarking.
.DESCRIPTION
  Needs Windows PowerShell 5.1 or PowerShell 7 with the Microsoft.PowerShell.Management module, and administrator
  rights (creating a log source needs them). Remove it afterwards with:  Remove-EventLog -LogName EvBench
.PARAMETER Count
  Number of events to write. Default 100000.
#>
param([int]$Count = 100000)

$ErrorActionPreference = 'Stop'
$log = 'EvBench'
$source = 'EvBenchSource'

if (-not [System.Diagnostics.EventLog]::SourceExists($source)) {
    [System.Diagnostics.EventLog]::CreateEventSource($source, $log)
}
$el = New-Object System.Diagnostics.EventLog($log)
$el.MaximumKilobytes = 4194240   # ~4 GB, so nothing is overwritten
$el.ModifyOverflowPolicy([System.Diagnostics.OverflowAction]::OverwriteAsNeeded, 0)

$writer = New-Object System.Diagnostics.EventLog($log)
$writer.Source = $source
$types = [System.Diagnostics.EventLogEntryType]::Information, [System.Diagnostics.EventLogEntryType]::Warning, [System.Diagnostics.EventLogEntryType]::Error
$sw = [System.Diagnostics.Stopwatch]::StartNew()
for ($i = 1; $i -le $Count; $i++) {
    $writer.WriteEntry("Benchmark event $i of $Count. Some text so the record has a realistic size: lorem ipsum dolor sit amet.", $types[$i % 3], ($i % 1000) + 1, [int16]($i % 5 + 1))
    if ($i % 10000 -eq 0) { Write-Host "$i events written ($([int]$sw.Elapsed.TotalSeconds) s)" }
}
Write-Host "Done: $Count events in $([int]$sw.Elapsed.TotalSeconds) s"
