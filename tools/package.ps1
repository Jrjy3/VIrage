# SPDX-License-Identifier: GPL-3.0-or-later
<#
.SYNOPSIS
  Builds the BenchFlight release files and checks them before they are shared.

.DESCRIPTION
  1. Release build of BenchFlight.asi (and BenchFlightRunner.exe unless
     -SkipRunner) with the static C runtime, in its own target folder
     (target\package) so the normal build cache stays untouched.
  2. Source paths compiled into the binaries (panic locations of crates from
     the Cargo registry) are rewritten with --remap-path-prefix: without it
     they would carry the builder's Windows profile path and account name.
  3. Every binary is scanned for the profile path, the account name, the
     Cargo home and the repository path (as ASCII and UTF-16); any hit stops
     the script.
  4. The imports and exports of BenchFlight.asi are read from its PE headers:
     no C runtime DLL (static CRT), no graphics DLL (DXGI is loaded at run
     time, nothing is hooked), exactly the exports DllMain and InitializeASI.
  5. dist\BenchFlight-<version>\ gets mods\BenchFlight.asi, mods\BenchFlight.ini,
     mods\routes\*.flight, the runner, LICENSE, README.md and SHA256SUMS.txt.

  Nothing outside the repository is written. The game is not touched.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File tools\package.ps1
#>
[CmdletBinding()]
param(
    # Build and package the mod only.
    [switch]$SkipRunner
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3

$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $repo

function Get-WorkspaceVersion {
    $inPackage = $false
    foreach ($line in Get-Content (Join-Path $repo 'Cargo.toml')) {
        if ($line -match '^\s*\[workspace\.package\]') { $inPackage = $true; continue }
        if ($line -match '^\s*\[') { $inPackage = $false }
        if ($inPackage -and $line -match '^\s*version\s*=\s*"([^"]+)"') { return $Matches[1] }
    }
    throw 'workspace.package.version not found in Cargo.toml'
}

# --- 1 + 2: build with remapped source paths --------------------------------

$cargoHome = $env:CARGO_HOME
if (-not $cargoHome) { $cargoHome = Join-Path $HOME '.cargo' }
$cargoHome = [IO.Path]::GetFullPath($cargoHome).TrimEnd('\')

# Replaces the rustflags of .cargo\config.toml, so the static CRT is repeated.
$flags = @(
    '-C', 'target-feature=+crt-static',
    "--remap-path-prefix=$cargoHome=cargo-home",
    "--remap-path-prefix=$repo=benchflight"
)
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue

$targetDir = Join-Path $repo 'target\package'
$packages = @('-p', 'benchflight-asi')
if (-not $SkipRunner) { $packages += @('-p', 'benchflight-gui') }
Write-Host "building release ($($packages -join ' ')) into $targetDir"
& cargo build --release --locked --target-dir $targetDir @packages
if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
Remove-Item Env:CARGO_ENCODED_RUSTFLAGS

$release = Join-Path $targetDir 'release'
$binaries = @(Join-Path $release 'benchflight.dll')
if (-not $SkipRunner) { $binaries += Join-Path $release 'BenchFlightRunner.exe' }

# --- 3: no personal path in any binary --------------------------------------

$latin1 = [Text.Encoding]::GetEncoding(28591)
function Find-Needle([string]$text, [string]$needle) {
    if ($needle.Length -lt 3) { return $false }
    if ($text.IndexOf($needle, [StringComparison]::OrdinalIgnoreCase) -ge 0) { return $true }
    # UTF-16LE: every character followed by a zero byte.
    $wide = -join ($needle.ToCharArray() | ForEach-Object { "$_" + [char]0 })
    return $text.IndexOf($wide, [StringComparison]::OrdinalIgnoreCase) -ge 0
}
$needles = @($cargoHome, $repo)
if ($env:USERPROFILE) { $needles += [IO.Path]::GetFullPath($env:USERPROFILE).TrimEnd('\') }
# The account name alone only when it cannot be an ordinary word of a binary
# ("user" is part of user32.dll); the profile path above always counts.
$generic = @('admin', 'administrator', 'owner', 'guest', 'public', 'default', 'users')
if ($env:USERNAME -and $env:USERNAME.Length -ge 5 -and $generic -notcontains $env:USERNAME.ToLowerInvariant()) {
    $needles += $env:USERNAME
}
foreach ($bin in $binaries) {
    $text = $latin1.GetString([IO.File]::ReadAllBytes($bin))
    foreach ($n in $needles) {
        foreach ($form in @($n, $n.Replace('\', '/'))) {
            if (Find-Needle $text $form) {
                throw "$([IO.Path]::GetFileName($bin)) contains a personal path or the account name: not packaged"
            }
        }
    }
    Write-Host "privacy scan ok: $([IO.Path]::GetFileName($bin))"
}

# --- 4: imports and exports of the mod --------------------------------------

function Read-PeDirectories([byte[]]$b) {
    $pe = [BitConverter]::ToInt32($b, 0x3C)
    if ([BitConverter]::ToUInt32($b, $pe) -ne 0x4550) { throw 'not a PE file' }
    $sections = [BitConverter]::ToUInt16($b, $pe + 6)
    $optSize = [BitConverter]::ToUInt16($b, $pe + 20)
    $opt = $pe + 24
    if ([BitConverter]::ToUInt16($b, $opt) -ne 0x20B) { throw 'not a PE32+ (x64) image' }
    $table = $opt + $optSize
    $secs = for ($i = 0; $i -lt $sections; $i++) {
        $s = $table + 40 * $i
        [pscustomobject]@{
            Va  = [BitConverter]::ToUInt32($b, $s + 12)
            Size = [Math]::Max([BitConverter]::ToUInt32($b, $s + 8), [BitConverter]::ToUInt32($b, $s + 16))
            Raw = [BitConverter]::ToUInt32($b, $s + 20)
        }
    }
    $toOffset = {
        param([uint32]$rva)
        foreach ($s in $secs) {
            if ($rva -ge $s.Va -and $rva -lt $s.Va + $s.Size) { return [int]($rva - $s.Va + $s.Raw) }
        }
        throw ('RVA 0x{0:X} outside every section' -f $rva)
    }
    $cString = {
        param([int]$at)
        $end = $at
        while ($b[$end] -ne 0) { $end++ }
        return [Text.Encoding]::ASCII.GetString($b, $at, $end - $at)
    }
    $dir = $opt + 112 # PE32+: data directories
    $imports = @()
    $impRva = [BitConverter]::ToUInt32($b, $dir + 8)
    if ($impRva -ne 0) {
        $d = & $toOffset $impRva
        while ([BitConverter]::ToUInt32($b, $d + 12) -ne 0) {
            $imports += (& $cString (& $toOffset ([BitConverter]::ToUInt32($b, $d + 12)))).ToLowerInvariant()
            $d += 20
        }
    }
    # Delay-load imports count as imports too.
    $delayRva = [BitConverter]::ToUInt32($b, $dir + 13 * 8)
    if ($delayRva -ne 0) {
        $d = & $toOffset $delayRva
        while ([BitConverter]::ToUInt32($b, $d + 4) -ne 0) {
            $imports += (& $cString (& $toOffset ([BitConverter]::ToUInt32($b, $d + 4)))).ToLowerInvariant()
            $d += 32
        }
    }
    $exports = @()
    $expRva = [BitConverter]::ToUInt32($b, $dir)
    if ($expRva -ne 0) {
        $e = & $toOffset $expRva
        $count = [BitConverter]::ToUInt32($b, $e + 24)
        $names = & $toOffset ([BitConverter]::ToUInt32($b, $e + 32))
        for ($i = 0; $i -lt $count; $i++) {
            $exports += & $cString (& $toOffset ([BitConverter]::ToUInt32($b, $names + 4 * $i)))
        }
    }
    return [pscustomobject]@{ Imports = $imports; Exports = $exports }
}

$mod = Read-PeDirectories ([IO.File]::ReadAllBytes($binaries[0]))
Write-Host "BenchFlight.asi imports: $($mod.Imports -join ', ')"
Write-Host "BenchFlight.asi exports: $($mod.Exports -join ', ')"
$forbidden = $mod.Imports | Where-Object {
    $_ -match '^(vcruntime|msvcp|ucrtbase|api-ms-win-crt-)' -or
    $_ -match '^(dxgi|d3d1[012]|d3d9|dcomp|gameinput|dbghelp)\.dll$'
}
if ($forbidden) { throw "BenchFlight.asi must not import: $($forbidden -join ', ')" }
$expected = @('DllMain', 'InitializeASI')
if (Compare-Object ($mod.Exports | Sort-Object) ($expected | Sort-Object)) {
    throw "BenchFlight.asi exports $($mod.Exports -join ', '); expected exactly $($expected -join ', ')"
}

# --- 5: the distribution folder ---------------------------------------------

$version = Get-WorkspaceVersion
$dist = Join-Path $repo "dist\BenchFlight-$version"
if (Test-Path $dist) { Remove-Item $dist -Recurse -Force }
$mods = Join-Path $dist 'mods'
New-Item -ItemType Directory -Force (Join-Path $mods 'routes') | Out-Null
Copy-Item $binaries[0] (Join-Path $mods 'BenchFlight.asi')
Copy-Item (Join-Path $repo 'BenchFlight.ini') $mods
Copy-Item (Join-Path $repo 'routes\*.flight') (Join-Path $mods 'routes')
if (-not $SkipRunner) { Copy-Item $binaries[1] $dist }
Copy-Item (Join-Path $repo 'LICENSE') $dist
if (Test-Path (Join-Path $repo 'README.md')) { Copy-Item (Join-Path $repo 'README.md') $dist }

$sums = Get-ChildItem $dist -Recurse -File | Sort-Object FullName | ForEach-Object {
    $rel = $_.FullName.Substring($dist.Length + 1).Replace('\', '/')
    '{0}  {1}' -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant(), $rel
}
[IO.File]::WriteAllLines((Join-Path $dist 'SHA256SUMS.txt'), [string[]]$sums)
Write-Host "packaged $dist"
$sums | ForEach-Object { Write-Host "  $_" }
