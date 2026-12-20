<#
.SYNOPSIS
  One benchmark run the way a port launcher does it, without Python
  (docs/launcher.md). An example to copy, not a tool VIrage depends on.

.DESCRIPTION
  1. Makes a new run folder under -RunRoot.
  2. Fills an empty mods folder for the port with the VIrage DLL, its INI,
     routes and tracks only (no other mod loads).
  3. Starts the port with BENCHFLIGHT_* / BENCHMARK_* set, and waits.
  4. Reads the exit code (0, 21, 22, other), checks virage-loaded.txt, runs
     BenchFlightRunner verify, and checks that every run document is the
     track that was asked for (track_sha256).
  Exits 0 only if all of that passes.

.PARAMETER Package
  The unpacked headless zip (mods\BenchFlight.asi, BenchFlightRunner.exe, ...).
.PARAMETER Track
  Relative to the DLL folder: routes\city_60s.flight or tracks\virage-reference.toml.
.PARAMETER Port
  The port's executable.
.PARAMETER PortArgs
  Its command line after the executable, as one string (the game executable and so on).
.PARAMETER ModsEnv
  The variable the port reads its mods folder from (VODKA: LARP_MODS_DIR).
.PARAMETER DllName
  The file name the port loads from its mods folder (VODKA: any *.dll).

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File tools\launcher-example.ps1 `
    -Package .\virage-headless -Track tracks\zones\jason-house.toml `
    -Port C:\vodka\vodka.exe -PortArgs 'run "D:\game\game_scarlett_master.exe" --execute' `
    -ModsEnv LARP_MODS_DIR
#>
param(
    [Parameter(Mandatory)] [string]$Package,
    [Parameter(Mandatory)] [string]$Track,
    [Parameter(Mandatory)] [string]$Port,
    [string]$PortArgs = '',
    [string]$ModsEnv = 'LARP_MODS_DIR',
    [string]$DllName = 'VIrage.dll',
    [string]$RunRoot = (Join-Path $env:LOCALAPPDATA 'VIrage\benchmarks'),
    [int]$Runs = 1,
    [int]$WarmupRuns = 1,
    [int]$TimeoutMinutes = 60
)
$ErrorActionPreference = 'Stop'
$Package = (Resolve-Path $Package).Path
$Port = (Resolve-Path $Port).Path
$runner = Join-Path $Package 'BenchFlightRunner.exe'
$rel = $Track -replace '/', '\'
if ([IO.Path]::IsPathRooted($rel) -or $rel -match '(^|\\)\.\.(\\|$)') { throw '-Track must be relative, without ..' }

# 1. A new run folder, and an empty mods folder next to it.
$stamp = (Get-Date).ToUniversalTime().ToString('yyyyMMddTHHmmssZ')
$run = Join-Path $RunRoot $stamp
$mods = Join-Path $run 'mods'
$series = Join-Path $run 'series'
New-Item -ItemType Directory -Force $mods, $series | Out-Null

# 2. Only VIrage in it: the DLL, its INI, routes and tracks.
Copy-Item (Join-Path $Package 'mods\BenchFlight.asi') (Join-Path $mods $DllName)
Copy-Item (Join-Path $Package 'mods\BenchFlight.ini') $mods
Copy-Item (Join-Path $Package 'mods\routes') $mods -Recurse
Copy-Item (Join-Path $Package 'mods\tracks') $mods -Recurse
if (-not (Test-Path (Join-Path $mods $rel))) { throw "no $rel in the package" }

# 3. Start the port with the DLL's settings, then wait for the game to end.
$environment = @{
    BENCHFLIGHT_AUTO        = '1'
    BENCHFLIGHT_EXIT        = '1'
    BENCHFLIGHT_ROUTE       = $rel
    BENCHFLIGHT_SERIES_DIR  = $series
    BENCHFLIGHT_RUNS        = "$Runs"
    BENCHFLIGHT_WARMUP_RUNS = "$WarmupRuns"
    BENCHMARK_RUN_DIR       = $run
    $ModsEnv                = $mods
}
foreach ($k in $environment.Keys) { [Environment]::SetEnvironmentVariable($k, $environment[$k], 'Process') }
Write-Host "Run folder: $run"
$startParams = @{ FilePath = $Port; WorkingDirectory = (Split-Path $Port); PassThru = $true; NoNewWindow = $true }
if ($PortArgs -ne '') { $startParams.ArgumentList = $PortArgs }
$process = Start-Process @startParams
$null = $process.Handle  # keeps the handle, so ExitCode is readable after the exit
if (-not $process.WaitForExit($TimeoutMinutes * 60 * 1000)) {
    Stop-Process -Id $process.Id -Force
    Write-Host 'FAIL: timed out; the game was stopped'
    exit 1
}
$code = $process.ExitCode

# 4. Read the results.
$failures = @()
if (-not (Test-Path (Join-Path $run 'virage-loaded.txt'))) { $failures += 'the VIrage DLL never loaded' }
switch ($code) {
    0 { }
    21 { $failures += 'game exit 21: run_invalid (a run was rejected or not written)' }
    22 { $failures += 'game exit 22: setup_failed (the DLL could not start; see mods\BenchFlight\BenchFlight.log)' }
    default { $failures += "game exit $code`: the game crashed or was closed" }
}
$documents = @(Get-ChildItem $series -Filter 'run_*.json' -Recurse)
if ($documents.Count -eq 0) {
    $failures += 'no run document'
} else {
    & $runner verify $series | Write-Host
    if ($LASTEXITCODE -ne 0) { $failures += "BenchFlightRunner verify exit $LASTEXITCODE" }
    if ($rel -like '*.toml') {
        $resolved = & $runner resolve-track (Join-Path $mods $rel) --json
        if ($LASTEXITCODE -ne 0) { throw "BenchFlightRunner resolve-track exit $LASTEXITCODE" }
        $expected = ($resolved | Out-String | ConvertFrom-Json).track_sha256
        foreach ($doc in $documents) {
            $notes = (Get-Content $doc.FullName -Raw | ConvertFrom-Json).notes
            if (-not ($notes | Where-Object { $_ -like "*(track_sha256 $expected)*" })) {
                $failures += "$($doc.Name) is not the track asked for"
            }
        }
    }
}
$report = Get-ChildItem $series -Filter 'report.html' -Recurse | Select-Object -First 1
if ($report) { Write-Host "Report: $($report.FullName)" }
if ($failures) {
    $failures | ForEach-Object { Write-Host "FAIL: $_" }
    exit 1
}
Write-Host "PASS: $($documents.Count) run document(s), all verified"
exit 0
