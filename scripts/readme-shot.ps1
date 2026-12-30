<#
.SYNOPSIS
  Takes the README's screenshot of the main window (docs\images\main-window.png).
.DESCRIPTION
  Run it in Windows Sandbox, so the picture shows no real computer name, user or events:
    .\scripts\sandbox-ui-test.ps1 -Script readme-shot.ps1 -OutDir target\readme-shot
  Opens the System log, selects the first error or warning, and saves main-window.png.
#>
param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$OutDir,
    [string]$Log = 'System',
    [int]$Width = 1200,
    [int]$Height = 720
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type -Path (Join-Path $PSScriptRoot 'ui-walk\Win32.cs') -ReferencedAssemblies System.Drawing
[W]::SetProcessDpiAwarenessContext([IntPtr](-4)) | Out-Null
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$none = [IntPtr]::Zero
$any = [NullString]::Value
$p = Start-Process -FilePath $Exe -ArgumentList '--log', $Log -PassThru
try {
    $main = $none
    for ($i = 0; $i -lt 100 -and $main -eq $none; $i++) {
        Start-Sleep -Milliseconds 200
        $main = [W]::FindWindowEx($none, $none, 'EventViewerRsMain', $any)
    }
    if ($main -eq $none) { throw 'The main window did not appear' }
    [W]::MoveWindow($main, 20, 20, $Width, $Height, $true) | Out-Null
    [W]::Front($main)
    $list = [W]::FindWindowEx($main, $none, 'SysListView32', $any)
    $status = [W]::FindWindowEx($main, $none, 'msctls_statusbar32', $any)
    # Let the log list, the index and the descriptions finish.
    Start-Sleep -Seconds 8

    $rows = [math]::Min([W]::ListCount($list), [W]::ListPerPage($list))
    if ($rows -lt 1) { throw "The $Log log shows no events" }
    $levels = @(0..($rows - 1) | ForEach-Object { [W]::ItemText($list, $_, 0) })
    $row = 0
    foreach ($want in 'Error', 'Critical', 'Warning') {
        $at = [array]::IndexOf($levels, $want)
        if ($at -ge 0) { $row = $at; break }
    }
    $r = [W]::ListItemRect($list, $row)
    $lc = [W]::ClientScreenRect($list)
    [W]::Click($lc.Left + 60, $lc.Top + [int](($r.Top + $r.Bottom) / 2), $false)
    Start-Sleep -Seconds 2
    [W]::SetCursorPos(0, 0) | Out-Null
    Start-Sleep -Milliseconds 500

    $bmp = [W]::Capture($main)
    $bmp.Save((Join-Path $OutDir 'main-window.png'), [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    $parts = 0..([W]::StatusParts($status) - 1) | ForEach-Object { [W]::StatusPart($status, $_) }
    Write-Host "Saved main-window.png. Row $row ($($levels[$row])), status: $($parts -join ' | ')"
} finally {
    Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
}
