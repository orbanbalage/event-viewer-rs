<#
.SYNOPSIS
  Runs the UI walk (scripts\ui-walk.ps1) inside a fresh Windows Sandbox, so your own desktop stays free.
.DESCRIPTION
  Uses sandbox-mcp's `sbx` command line (https://github.com/shanselman/sandbox-mcp): boots a throwaway Windows
  Sandbox, copies the release build and the test scripts in, runs the walk there (it moves the sandbox's mouse,
  not yours), copies the report and screenshots out to -OutDir, and destroys the sandbox.
  If another sandbox is running, it waits for that one to finish and leaves it alone.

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
    # The script in scripts\ to run in the sandbox. It gets -Exe and -OutDir, like ui-walk.ps1.
    [string]$Script = 'ui-walk.ps1',
    [int]$TimeoutMinutes = 60,
    # Windows runs one sandbox at a time. If one is already in use (by another project, say), wait this long for it.
    [int]$WaitMinutes = 120,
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

# What is using Windows Sandbox now, or an empty string when it is free.
function Sandbox-InUse {
    $st = $null
    try { $st = & $Sbx --json status 2>$null | Out-String | ConvertFrom-Json } catch { }
    if (-not $st) { return 'unknown (sbx status failed)' }
    if ($st.running) { return "sandbox $($st.id)" }
    if (@($st.otherSandboxes).Count) { return 'a sandbox started by another program' }
    if (Get-Command wsb -ErrorAction SilentlyContinue) {
        $list = (& wsb list 2>$null | Out-String).Trim()
        if ($list) { return "sandbox $list" }
    }
    return ''
}

function Wait-SandboxFree([datetime]$Until) {
    $told = $false
    while ($use = Sandbox-InUse) {
        if ((Get-Date) -gt $Until) { throw "Windows Sandbox is still in use: $use" }
        if (-not $told) { Write-Host "Windows Sandbox is in use ($use). Waiting until it is free..."; $told = $true }
        Start-Sleep -Seconds 20
    }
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
Copy-Item (Join-Path $root 'scripts\ui-walk.ps1'), (Join-Path $root 'scripts\ui-test.ps1'), (Join-Path $root 'scripts\make-bench-log.ps1'), (Join-Path $root "scripts\$Script") (Join-Path $stage 'scripts')
Copy-Item (Join-Path $root 'scripts\ui-walk\Win32.cs') (Join-Path $stage 'scripts\ui-walk')

$guest = 'C:\apps\event-viewer-rs'
$guestOut = 'C:\sbx\out\ui-walk'
$code = 2
$turn = $null
$mine = $null   # the id of the sandbox this script started; only that one is ever stopped
try {
    if (-not $Reuse) {
        Write-Host 'Booting a fresh Windows Sandbox...'
        # firewall: no outbound traffic is needed, and Smart App Control is off so the unsigned build can run.
        $until = (Get-Date).AddMinutes($WaitMinutes)
        # Runs of this script take turns, held until the sandbox is gone; two starts at once break each other.
        while (-not $turn) {
            try { $turn = [IO.File]::Open((Join-Path ([IO.Path]::GetTempPath()) 'event-viewer-rs-sandbox.lock'), 'OpenOrCreate', 'ReadWrite', 'None') }
            catch [IO.IOException] {
                if ((Get-Date) -gt $until) { throw 'Another run of this script still has its turn' }
                Start-Sleep -Seconds 5
            }
        }
        while (-not $mine) {
            Wait-SandboxFree $until
            $said = Sbx start --network firewall --memory 4096
            if (-not $LASTEXITCODE) {
                $mine = [regex]::Match($said, 'started ([0-9a-f-]{36})').Groups[1].Value
                if (-not $mine) { throw 'sbx start did not name its sandbox' }
            } elseif (-not (Sandbox-InUse)) { throw 'sbx start failed' }   # otherwise somebody else got it first
        }
    }
    # A copy left running by an earlier walk would lock the exe.
    if ($Reuse) { Sbx exec 'Get-Process event-viewer-rs -ErrorAction SilentlyContinue | Stop-Process -Force' | Out-Null }
    Sbx push $stage $guest | Out-Null
    if ($LASTEXITCODE) { throw 'sbx push failed' }

    Write-Host "Running $Script in the sandbox (up to $TimeoutMinutes min)..."
    $run = "powershell.exe -STA -NoProfile -ExecutionPolicy Bypass -File $guest\scripts\$Script -Exe $guest\event-viewer-rs.exe -OutDir $guestOut $WalkArgs"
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
        Write-Host "Results: $OutDir"
    } else {
        Write-Warning 'Could not find the results of the walk.'
    }
} finally {
    if ($mine -and -not $Keep) {
        $now = $null
        try { $now = (& $Sbx --json status 2>$null | Out-String | ConvertFrom-Json).id } catch { }
        if ($now -eq $mine) { Sbx stop | Out-Null }
    }
    Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
    if ($turn) { $turn.Dispose() }
}
exit $code
