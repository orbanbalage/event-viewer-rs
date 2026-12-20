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
# Write one event so the log file exists, then grow it with wevtutil. Setting MaximumKilobytes through .NET only
# changes the registry, and the service keeps the 1 MB default until restarted, so the log would wrap.
# Right after CreateEventSource the event log service may not have picked up the new log yet, and WriteEntry fails
# with "Cannot open log for source". Retry for up to ~10 s.
for ($try = 1; ; $try++) {
    try { [System.Diagnostics.EventLog]::WriteEntry($source, 'EvBench created.'); break }
    catch { if ($try -ge 20) { throw }; Start-Sleep -Milliseconds 500 }
}
& wevtutil.exe sl $log /ms:1073741824 /rt:false /ab:false
if ($LASTEXITCODE -ne 0) { throw "wevtutil sl failed with $LASTEXITCODE" }
& wevtutil.exe cl $log

$writer = New-Object System.Diagnostics.EventLog($log)
$writer.Source = $source
$types = [System.Diagnostics.EventLogEntryType]::Information, [System.Diagnostics.EventLogEntryType]::Warning, [System.Diagnostics.EventLogEntryType]::Error
$sw = [System.Diagnostics.Stopwatch]::StartNew()
for ($i = 1; $i -le $Count; $i++) {
    $writer.WriteEntry("Benchmark event $i of $Count. Some text so the record has a realistic size: lorem ipsum dolor sit amet.", $types[$i % 3], ($i % 1000) + 1, [int16]($i % 5 + 1))
    if ($i % 10000 -eq 0) { Write-Host "$i events written ($([int]$sw.Elapsed.TotalSeconds) s)" }
}
Write-Host "Done: $Count events in $([int]$sw.Elapsed.TotalSeconds) s"
$have = (Get-WinEvent -ListLog $log).RecordCount
Write-Host "EvBench now holds $have events"
if ($have -lt $Count) { throw "EvBench holds $have events, expected $Count. The log wrapped." }
