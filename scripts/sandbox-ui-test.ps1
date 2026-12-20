<#
.SYNOPSIS
  Runs the UI walk (scripts\ui-walk.ps1) inside a fresh Windows Sandbox, so your own desktop stays free.
.DESCRIPTION
  Uses sandbox-mcp's `sbx` command line (https://github.com/shanselman/sandbox-mcp): boots a throwaway Windows
  Sandbox, copies the release build and the test scripts in, runs the walk there (it moves the sandbox's mouse,
  not yours), copies the report and screenshots out to -OutDir, and destroys the sandbox.

  Needs Windows 11 Pro/Enterprise 24H2 or later with Windows Sandbox turned on, and sbx (`sbx doctor` checks the
  rest). Set -Sbx or $env:SBX to sbx.cmd if it is not on PATH or in %USERPROFILE%\tools\sandbox-mcp.

  Exit code: the walk's (0 = no fail or glitch findings), or 2 if the sandbox could not run it.
.EXAMPLE
  .\scripts\sandbox-ui-test.ps1
.EXAMPLE
  .\scripts\sandbox-ui-test.ps1 -NoBuild -Keep -WalkArgs '-MaxTreeItems 50'
#>
param(
    [string]$Sbx = $env:SBX,
    [string]$OutDir = (Join-Path $PSScriptRoot '..\target\ui-walk'),
    # Extra arguments for ui-walk.ps1, e.g. '-Strict' or '-MaxTreeItems 50'.
    [string]$WalkArgs = '',
    [int]$TimeoutMinutes = 60,
    [switch]$NoBuild,
    # Leave the sandbox running afterwards (stop it with `sbx stop`).
    [switch]$Keep,
    # Use the sandbox that is already running instead of booting a new one.
    [switch]$Reuse
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

if (-not $Sbx) {
    $cmd = Get-Command sbx -ErrorAction SilentlyContinue
    $Sbx = if ($cmd) { $cmd.Source } else { Join-Path $env:USERPROFILE 'tools\sandbox-mcp\sbx.cmd' }
}
if (-not (Test-Path $Sbx)) { throw "sbx not found at '$Sbx'. Install sandbox-mcp (https://github.com/shanselman/sandbox-mcp) and pass -Sbx." }

function Sbx {
    $out = & $Sbx @args 2>&1
    $code = $LASTEXITCODE
    $out | ForEach-Object { Write-Host "  sbx> $_" }
    $global:LASTEXITCODE = $code
    return ($out | Out-String)
}

if (-not $NoBuild) {
    Write-Host 'Building the release exe...'
    Push-Location $root
    try { cargo build --release; if ($LASTEXITCODE) { throw 'cargo build failed' } } finally { Pop-Location }
}

# What goes into the sandbox: the exe and the test scripts.
$stage = Join-Path ([IO.Path]::GetTempPath()) "event-viewer-rs-sbx-$PID"
Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path (Join-Path $stage 'scripts\ui-walk') | Out-Null
Copy-Item (Join-Path $root 'target\release\event-viewer-rs.exe') $stage
Copy-Item (Join-Path $root 'scripts\ui-walk.ps1'), (Join-Path $root 'scripts\ui-test.ps1') (Join-Path $stage 'scripts')
Copy-Item (Join-Path $root 'scripts\ui-walk\Win32.cs') (Join-Path $stage 'scripts\ui-walk')

$guest = 'C:\apps\event-viewer-rs'
$guestOut = 'C:\sbx\out\ui-walk'
$code = 2
try {
    if (-not $Reuse) {
        Write-Host 'Booting a fresh Windows Sandbox...'
        # firewall: no outbound traffic is needed, and Smart App Control is off so the unsigned build can run.
        Sbx start --network firewall --memory 4096 | Out-Null
        if ($LASTEXITCODE) { throw 'sbx start failed' }
    }
    # A copy left running by an earlier walk would lock the exe.
    if ($Reuse) { Sbx exec 'Get-Process event-viewer-rs -ErrorAction SilentlyContinue | Stop-Process -Force' | Out-Null }
    Sbx push $stage $guest | Out-Null
    if ($LASTEXITCODE) { throw 'sbx push failed' }

    Write-Host "Running the UI walk in the sandbox (up to $TimeoutMinutes min)..."
    $run = "powershell.exe -STA -NoProfile -ExecutionPolicy Bypass -File $guest\scripts\ui-walk.ps1 -Exe $guest\event-viewer-rs.exe -OutDir $guestOut $WalkArgs"
    & $Sbx exec --timeout ($TimeoutMinutes * 60) $run
    $code = $LASTEXITCODE

    # The sandbox's C:\sbx\out is a host folder (shared read-write), so the results are already on this side.
    $hostOut = $null
    try { $hostOut = (& $Sbx --json status 2>$null | Out-String | ConvertFrom-Json).outDir } catch { }
    $results = if ($hostOut) { Join-Path $hostOut 'ui-walk' } else { $null }
    if ($results -and (Test-Path $results)) {
        Remove-Item $OutDir -Recurse -Force -ErrorAction SilentlyContinue
        New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
        Copy-Item (Join-Path $results '*') $OutDir -Recurse -Force
        $OutDir = (Resolve-Path $OutDir).Path
        Write-Host "Report: $(Join-Path $OutDir 'report.md')"
    } else {
        Write-Warning 'Could not find the results of the walk.'
    }
} finally {
    if (-not $Keep) { Sbx stop | Out-Null }
    Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
}
exit $code
