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
  3. Every binary is scanned byte for byte for the profile path, the account
     name, the Cargo home, the repository path and any Windows profile path
     (":\Users\"), each as UTF-8 and as UTF-16LE (non-ASCII names included)
     and with either slash; any hit stops the script.
  4. The imports and exports of BenchFlight.asi are read from its PE headers:
     no C runtime DLL (static CRT), no graphics DLL and no pdh.dll (DXGI and
     PDH are loaded at run time from System32 only, nothing is hooked); under
     -Headless also no user32.dll or gdi32.dll; exactly the exports DllMain,
     InitializeASI, kelvaroq_on_title_mapped, victory_on_title_mapped,
     virage_expect_title_mapped, virage_on_title_mapped and
     virage_set_pre_exit_callback,
     compared case-sensitively, from the whole export address table (no
     ordinal-only export, no forwarder). Both binaries must be x64 (COFF
     machine 0x8664), with every section inside the file and every address
     read from bytes the file stores. The runner imports no C runtime DLL and
     exports nothing.
  5. dist\BenchFlight-<version>[-headless]\ gets mods\BenchFlight.asi,
     mods\BenchFlight.ini, mods\routes\*.flight, the runner (unless
     -SkipRunner), LICENSE, README.md, SOURCE.txt (where the source code of
     exactly these binaries is, GPL-3.0 section 6) and SHA256SUMS.txt.

  Nothing outside the repository is written. The game is not touched.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File tools\package.ps1
  powershell -ExecutionPolicy Bypass -File tools\package.ps1 -Headless
#>
[CmdletBinding()]
param(
    # Build and package the mod only.
    [switch]$SkipRunner,
    # Build the headless variant of BenchFlight.asi (--no-default-features, no Win32 UI imports).
    [switch]$Headless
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

$targetSubdir = if ($Headless) { 'target\package-headless' } else { 'target\package' }
$targetDir = Join-Path $repo $targetSubdir
try {
    $asiArgs = @('-p', 'benchflight-asi')
    if ($Headless) { $asiArgs += '--no-default-features' }
    Write-Host "building release ($($asiArgs -join ' ')) into $targetDir"
    & cargo build --release --locked --target-dir $targetDir @asiArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
    if (-not $SkipRunner) {
        Write-Host "building release (-p benchflight-gui) into $targetDir"
        & cargo build --release --locked --target-dir $targetDir -p benchflight-gui
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
    }
} finally {
    Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
}

$release = Join-Path $targetDir 'release'
$binaries = @(Join-Path $release 'benchflight.dll')
if (-not $SkipRunner) { $binaries += Join-Path $release 'BenchFlightRunner.exe' }

# --- 3: no personal path in any binary --------------------------------------

# Bytes are compared as Latin-1 text: one character per byte, so a needle's
# UTF-8 and UTF-16LE bytes can be searched for directly. ASCII letters match
# in any case; for other letters the needle is also tried in lower and upper
# case (their UTF-8 bytes differ in more than case).
$latin1 = [Text.Encoding]::GetEncoding(28591)
function Get-ByteForms([string]$needle) {
    foreach ($c in @($needle, $needle.ToLowerInvariant(), $needle.ToUpperInvariant())) {
        foreach ($t in @($c, $c.Replace('\', '/'))) {
            foreach ($enc in @([Text.Encoding]::UTF8, [Text.Encoding]::Unicode)) {
                $latin1.GetString($enc.GetBytes($t))
            }
        }
    }
}
function Find-Needle([string]$bytes, [string]$needle) {
    if ($needle.Length -lt 3) { return $false }
    foreach ($form in (Get-ByteForms $needle)) {
        if ($bytes.IndexOf($form, [StringComparison]::OrdinalIgnoreCase) -ge 0) { return $true }
    }
    return $false
}
# The account name alone counts only as a whole word: "zoe" must not match a
# public handle such as "zoedev" in the credits. Letters and digits on
# either side (in UTF-8, or in UTF-16LE with its zero byte) make it a part.
function Find-Word([string]$bytes, [string]$word) {
    foreach ($form in (Get-ByteForms $word)) {
        $wide = $form.Length -ge 2 -and $form[1] -eq [char]0
        $edge = if ($wide) { '[A-Za-z0-9]\x00' } else { '[A-Za-z0-9]' }
        $rx = '(?<!' + $edge + ')' + [regex]::Escape($form) + '(?!' + $edge + ')'
        if ([regex]::IsMatch($bytes, $rx, 'IgnoreCase')) { return $true }
    }
    return $false
}
# Self-check of the search: a non-ASCII account name in UTF-8 and in UTF-16LE.
foreach ($enc in @([Text.Encoding]::UTF8, [Text.Encoding]::Unicode)) {
    $probe = $latin1.GetString($enc.GetBytes("x C:/Users/Zo$([char]0xEB)/y"))
    if (-not (Find-Needle $probe "C:\Users\ZO$([char]0xCB)") -or -not (Find-Needle $probe ':\Users\')) {
        throw 'privacy scan self-check failed'
    }
}
# Any Windows profile path counts, whoever's it is.
$needles = @($cargoHome, $repo, ':\Users\')
$words = @()
if ($env:USERPROFILE) { $needles += [IO.Path]::GetFullPath($env:USERPROFILE).TrimEnd('\') }
# The account name alone only when it cannot be an ordinary word of a binary
# ("user" is part of user32.dll); the profile path above always counts.
$generic = @('admin', 'administrator', 'owner', 'guest', 'public', 'default', 'users')
if ($env:USERNAME -and $env:USERNAME.Length -ge 5 -and $generic -notcontains $env:USERNAME.ToLowerInvariant()) {
    $words += $env:USERNAME
}
foreach ($bin in $binaries) {
    $bytes = $latin1.GetString([IO.File]::ReadAllBytes($bin))
    foreach ($n in $needles) {
        if (Find-Needle $bytes $n) {
            throw "$([IO.Path]::GetFileName($bin)) contains a personal path, a profile path or the account name: not packaged"
        }
    }
    foreach ($w in $words) {
        if (Find-Word $bytes $w) {
            throw "$([IO.Path]::GetFileName($bin)) contains a personal path, a profile path or the account name: not packaged"
        }
    }
    Write-Host "privacy scan ok: $([IO.Path]::GetFileName($bin))"
}

# --- 4: imports and exports of the mod --------------------------------------

function Read-PeDirectories([byte[]]$b) {
    # Every read is checked against the file's length first: a truncated or
    # malformed image is refused with a reason, never read past its end.
    $need = {
        param([int64]$at, [int64]$len, [string]$what)
        if ($at -lt 0 -or $at + $len -gt $b.Length) { throw ('{0} runs past the end of the file' -f $what) }
    }
    if ($b.Length -lt 0x40 -or [BitConverter]::ToUInt16($b, 0) -ne 0x5A4D) { throw 'not a PE file (no MZ header)' }
    $pe = [BitConverter]::ToInt32($b, 0x3C)
    & $need $pe 24 'the PE header'
    if ([BitConverter]::ToUInt32($b, $pe) -ne 0x4550) { throw 'not a PE file' }
    if ([BitConverter]::ToUInt16($b, $pe + 4) -ne 0x8664) { throw 'COFF machine is not x64 (0x8664)' }
    $sections = [BitConverter]::ToUInt16($b, $pe + 6)
    $optSize = [BitConverter]::ToUInt16($b, $pe + 20)
    $opt = $pe + 24
    if ($optSize -lt 112) { throw 'optional header too small for PE32+' }
    & $need $opt $optSize 'the optional header'
    if ([BitConverter]::ToUInt16($b, $opt) -ne 0x20B) { throw 'not a PE32+ (x64) image' }
    $dirCount = [BitConverter]::ToUInt32($b, $opt + 108)
    if (112 + 8 * [int64]$dirCount -gt $optSize) { throw 'data directories run past the optional header' }
    $table = $opt + $optSize
    & $need $table (40 * $sections) 'the section table'
    $secs = for ($i = 0; $i -lt $sections; $i++) {
        $s = $table + 40 * $i
        $sec = [pscustomobject]@{
            Va      = [BitConverter]::ToUInt32($b, $s + 12)
            Virtual = [BitConverter]::ToUInt32($b, $s + 8)
            RawSize = [BitConverter]::ToUInt32($b, $s + 16)
            Raw     = [BitConverter]::ToUInt32($b, $s + 20)
        }
        if ([uint64]$sec.Raw + $sec.RawSize -gt $b.Length) { throw ('section {0} runs past the end of the file' -f $i) }
        $sec
    }
    $toOffset = {
        param([uint32]$rva)
        # Only bytes stored in the file: inside the section's virtual size and
        # its raw data. Anything else is zero-filled memory, not file content.
        # A virtual size of 0 means the raw size (PE/COFF).
        foreach ($s in $secs) {
            $size = if ($s.Virtual -gt 0) { [Math]::Min($s.Virtual, $s.RawSize) } else { $s.RawSize }
            if ($rva -ge $s.Va -and $rva -lt [uint64]$s.Va + $size) { return [int]($rva - $s.Va + $s.Raw) }
        }
        throw ('RVA 0x{0:X} outside every section' -f $rva)
    }
    $cString = {
        param([int]$at)
        $end = $at
        while ($end -lt $b.Length -and $b[$end] -ne 0) { $end++ }
        if ($end -ge $b.Length) { throw 'unterminated string' }
        return [Text.Encoding]::ASCII.GetString($b, $at, $end - $at)
    }
    $dir = $opt + 112 # PE32+: data directories
    $dirRva = { param([int]$n) if ($n -lt $dirCount) { [BitConverter]::ToUInt32($b, $dir + 8 * $n) } else { [uint32]0 } }
    $imports = @()
    $impRva = & $dirRva 1
    if ($impRva -ne 0) {
        $d = & $toOffset $impRva
        & $need $d 20 'the import directory'
        while ([BitConverter]::ToUInt32($b, $d + 12) -ne 0) {
            $imports += (& $cString (& $toOffset ([BitConverter]::ToUInt32($b, $d + 12)))).ToLowerInvariant()
            $d += 20
            & $need $d 20 'the import directory'
        }
    }
    # Delay-load imports count as imports too (RVA-based descriptors only:
    # attribute bit 0 set; an old VA-based one is refused).
    $delayRva = & $dirRva 13
    if ($delayRva -ne 0) {
        $d = & $toOffset $delayRva
        & $need $d 32 'the delay-import directory'
        while ([BitConverter]::ToUInt32($b, $d + 4) -ne 0) {
            if (([BitConverter]::ToUInt32($b, $d) -band 1) -ne 1) { throw 'delay-import descriptor is not RVA-based' }
            $imports += (& $cString (& $toOffset ([BitConverter]::ToUInt32($b, $d + 4)))).ToLowerInvariant()
            $d += 32
            & $need $d 32 'the delay-import directory'
        }
    }
    $exports = @()
    $expRva = & $dirRva 0
    if ($expRva -ne 0) {
        $expSize = [BitConverter]::ToUInt32($b, $dir + 4)
        $e = & $toOffset $expRva
        & $need $e 40 'the export directory'
        $base = [BitConverter]::ToUInt32($b, $e + 16)
        $functions = [BitConverter]::ToUInt32($b, $e + 20)
        $count = [BitConverter]::ToUInt32($b, $e + 24)
        # The whole export address table: an entry no name points to is an
        # ordinal-only export, and an address inside the export directory is
        # a forwarder to another DLL. The mod has neither.
        $named = @{}
        if ($count -gt 0) {
            $names = & $toOffset ([BitConverter]::ToUInt32($b, $e + 32))
            $ordinals = & $toOffset ([BitConverter]::ToUInt32($b, $e + 36))
            & $need $names (4 * [int64]$count) 'the export name table'
            & $need $ordinals (2 * [int64]$count) 'the export ordinal table'
            for ($i = 0; $i -lt $count; $i++) {
                $exports += & $cString (& $toOffset ([BitConverter]::ToUInt32($b, $names + 4 * $i)))
                $index = [int][BitConverter]::ToUInt16($b, $ordinals + 2 * $i)
                if ($index -ge $functions) { throw ('export name {0} points past the export address table' -f $i) }
                $named[$index] = $true
            }
        }
        if ($functions -gt 0) {
            $eat = & $toOffset ([BitConverter]::ToUInt32($b, $e + 28))
            & $need $eat (4 * [int64]$functions) 'the export address table'
            for ($i = 0; $i -lt $functions; $i++) {
                $fn = [BitConverter]::ToUInt32($b, $eat + 4 * $i)
                if ($fn -eq 0) { continue }
                if (-not $named.ContainsKey($i)) { $exports += ('#ordinal{0}' -f ($base + $i)) }
                if ($fn -ge $expRva -and $fn -lt $expRva + $expSize) { $exports += ('#forwarder{0}' -f ($base + $i)) }
            }
        }
    }
    return [pscustomobject]@{ Imports = $imports; Exports = $exports }
}

$mod = Read-PeDirectories ([IO.File]::ReadAllBytes($binaries[0]))
Write-Host "BenchFlight.asi imports: $($mod.Imports -join ', ')"
Write-Host "BenchFlight.asi exports: $($mod.Exports -join ', ')"
$forbidden = $mod.Imports | Where-Object {
    $_ -match '^(vcruntime|msvcp|ucrtbase|concrt|vcomp|api-ms-win-crt-)' -or
    $_ -match '^(dxgi|d3d1[012]|d3d9|dcomp|gameinput|dbghelp|pdh)\.dll$' -or
    ($Headless -and $_ -match '^(user32|gdi32)\.dll$')
}
if ($forbidden) { throw "BenchFlight.asi must not import: $($forbidden -join ', ')" }
$expected = @('DllMain', 'InitializeASI', 'kelvaroq_on_title_mapped', 'victory_on_title_mapped', 'virage_expect_title_mapped', 'virage_on_title_mapped', 'virage_set_pre_exit_callback')
if (-not $mod.Exports -or (Compare-Object -CaseSensitive @($mod.Exports | Sort-Object) @($expected | Sort-Object))) {
    throw "BenchFlight.asi exports $($mod.Exports -join ', '); expected exactly $($expected -join ', ')"
}
# The runner (the companion app and its command line): statically linked to
# the C runtime, and exports nothing.
if (-not $SkipRunner) {
    $runner = Read-PeDirectories ([IO.File]::ReadAllBytes($binaries[1]))
    Write-Host "BenchFlightRunner.exe imports: $($runner.Imports -join ', ')"
    $forbidden = $runner.Imports | Where-Object { $_ -match '^(vcruntime|msvcp|ucrtbase|concrt|vcomp|api-ms-win-crt-)' }
    if ($forbidden) { throw "BenchFlightRunner.exe must not import: $($forbidden -join ', ')" }
    if ($runner.Exports) { throw "BenchFlightRunner.exe must export nothing: $($runner.Exports -join ', ')" }
}

# --- 5: the distribution folder ---------------------------------------------

$version = Get-WorkspaceVersion
$suffix = if ($Headless) { '-headless' } else { '' }
$dist = Join-Path $repo "dist\BenchFlight-$version$suffix"
if (Test-Path $dist) { Remove-Item $dist -Recurse -Force }
$mods = Join-Path $dist 'mods'
New-Item -ItemType Directory -Force (Join-Path $mods 'routes') | Out-Null
Copy-Item $binaries[0] (Join-Path $mods 'BenchFlight.asi')
$iniSource = if ($Headless) { 'BenchFlight.headless.ini' } else { 'BenchFlight.ini' }
Copy-Item (Join-Path $repo $iniSource) (Join-Path $mods 'BenchFlight.ini')
Copy-Item (Join-Path $repo 'routes\*.flight') (Join-Path $mods 'routes')
# Tracks, with the zones they include: a launcher flies them by relative path (docs/launcher.md).
Copy-Item (Join-Path $repo 'tracks') (Join-Path $mods 'tracks') -Recurse
if (-not $SkipRunner) { Copy-Item $binaries[1] $dist }
Copy-Item (Join-Path $repo 'LICENSE') $dist
# For port developers: the hand-off header and the title ranges the DLL writes.
Copy-Item (Join-Path $repo 'sdk') (Join-Path $dist 'sdk') -Recurse
Copy-Item (Join-Path $repo 'THIRD_PARTY_LICENSES.txt') $dist
if (Test-Path (Join-Path $repo 'README.md')) { Copy-Item (Join-Path $repo 'README.md') $dist }

# GPL-3.0 section 6: the binaries name where their source code is. A build
# from uncommitted changes says so, because no public commit matches it.
$commit = $null
$dirty = $false
try {
    $commit = (& git -C $repo rev-parse HEAD) | Select-Object -First 1
    if ($LASTEXITCODE -ne 0) { throw 'git rev-parse failed' }
    # Tracked changes anywhere, and untracked routes or tracks: both are copied
    # into the package, and no public commit holds them.
    $changes = @(& git -C $repo status --porcelain --untracked-files=no) + @(& git -C $repo status --porcelain --untracked-files=all -- routes tracks)
    if ($LASTEXITCODE -ne 0) { throw 'git status failed' }
    $dirty = [bool]($changes | Where-Object { $_ } | Select-Object -First 1)
} catch {
    $commit = $null
}
$label = if ($Headless) { "BenchFlight $version (headless)" } else { "BenchFlight $version" }
$source = @(
    $label,
    '',
    'These files are free software under the GNU General Public License,',
    'version 3 or (at your option) any later version; see LICENSE.',
    '',
    'The complete source code is at https://github.com/VIrage-bench/VIrage'
)
if ($commit -match '^[0-9a-f]{40}$') {
    if ($dirty) {
        $source += "Built from commit $commit WITH LOCAL CHANGES that are not in the"
        $source += 'repository: do not share this build; commit and push first.'
        Write-Warning 'the working tree has uncommitted changes: SOURCE.txt says so; do not share this build'
    } else {
        $source += "Built from commit $commit."
    }
} else {
    $source += 'Built outside a git checkout: the commit is unknown.'
}
[IO.File]::WriteAllLines((Join-Path $dist 'SOURCE.txt'), [string[]]$source)

$sums = Get-ChildItem $dist -Recurse -File | Sort-Object FullName | ForEach-Object {
    $rel = $_.FullName.Substring($dist.Length + 1).Replace('\', '/')
    '{0}  {1}' -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant(), $rel
}
[IO.File]::WriteAllLines((Join-Path $dist 'SHA256SUMS.txt'), [string[]]$sums)
Write-Host "packaged $dist"
$sums | ForEach-Object { Write-Host "  $_" }
