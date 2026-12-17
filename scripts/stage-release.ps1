#Requires -Version 5.1
<#
.SYNOPSIS
    Builds and stages the Warp Scribe Windows release.

.DESCRIPTION
    Builds the package's binaries with `cargo build --release --locked --bins`
    (warp-scribe.exe for the GUI and warp-scribe-cli.exe for the console),
    stamps the WARP_SUITE_* version facts from scripts/version.py, and stages
    the portable layout under <out>\warp-scribe-<version>-windows-x64\:

      warp-scribe.exe, warp-scribe-cli.exe, LICENSE, NOTICE,
      warp-scribe.ico, README.txt

    It writes <out>\warp-scribe-<version>-windows-x64.zip and
    <out>\SHA256SUMS (lowercase hex, basenames, LF, ASCII). When Inno Setup
    (iscc) is on PATH and packaging\windows\warp-scribe.iss exists, it also
    compiles the per-user installer warp-scribe-<version>-setup-x64.exe and
    covers it in SHA256SUMS; without iscc the portable ZIP is still complete.
    No admin rights are needed, nothing is installed and nothing is published.
    Output defaults to dist\.

.PARAMETER OutDir
    Output directory. Defaults to <app>\dist.

.PARAMETER BinDir
    Packaging-only mode: stage the bin targets from this directory instead of
    running cargo. Intended for local dry tests with placeholder exes.

.PARAMETER NoInstaller
    Do not compile the optional Inno Setup installer, even if iscc exists.
#>
param(
    [string]$OutDir,
    [string]$BinDir,
    [switch]$NoInstaller
)
$ErrorActionPreference = 'Stop'

$here = $PSScriptRoot
$appDir = (Resolve-Path (Join-Path $here '..')).Path
$out = if ($OutDir) { $OutDir } else { Join-Path $appDir 'dist' }
if (-not [System.IO.Path]::IsPathRooted($out)) {
    $out = Join-Path (Get-Location).Path $out
}
$out = [System.IO.Path]::GetFullPath($out)

# Windows installs Python as `python`, `python3` or the `py` launcher depending
# on how it was set up. Resolve one that can import tomllib (3.11+).
$python = $null
foreach ($candidate in @(
        [pscustomobject]@{ Exe = 'python3'; Args = @() },
        [pscustomobject]@{ Exe = 'python'; Args = @() },
        [pscustomobject]@{ Exe = 'py'; Args = @('-3') })) {
    $command = Get-Command $candidate.Exe -ErrorAction SilentlyContinue
    if (-not $command) { continue }
    $probe = @($candidate.Args) + @('-c', 'import tomllib')
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $command.Source @probe 2>$null | Out-Null
        $ok = $LASTEXITCODE -eq 0
    } catch {
        $ok = $false
    } finally {
        $ErrorActionPreference = $previous
    }
    if ($ok) {
        $python = [pscustomobject]@{ Exe = $command.Source; Args = @($candidate.Args) }
        break
    }
}
if (-not $python) {
    throw 'python 3.11+ is required (scripts/version.py, app.toml facts) and was not found on PATH'
}

# A native command writing to stderr is a terminating error under
# $ErrorActionPreference = 'Stop' in Windows PowerShell 5.1. Capture stderr as
# text and report the exit code ourselves.
function Invoke-Captured {
    param([string]$Exe, [string[]]$Arguments)
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $lines = @(& $Exe @Arguments 2>&1 | ForEach-Object { "$_" })
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
    [pscustomobject]@{ Code = $code; Lines = $lines }
}

function Invoke-Python {
    param([string[]]$Arguments)
    Invoke-Captured -Exe $python.Exe -Arguments (@($python.Args) + @($Arguments))
}

function Get-AppField {
    param([string]$Field)
    $code = "import sys,tomllib; d=tomllib.load(open(sys.argv[1],'rb')).get('app',{}); v=d.get(sys.argv[2],''); print('true' if v is True else 'false' if v is False else v)"
    $result = Invoke-Python @('-c', $code, (Join-Path $appDir 'app.toml'), $Field)
    if ($result.Code -ne 0) {
        throw "reading app.toml field '$Field' failed (exit $($result.Code)): $($result.Lines -join ' ')"
    }
    "$($result.Lines | Select-Object -Last 1)".Trim()
}

# Stream a native tool's output to the console and return only its exit code.
function Invoke-Streamed {
    param([string]$Exe, [string[]]$Arguments)
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $Exe @Arguments | Out-Host
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
    return $code
}

# Capture only stdout (used for `cargo metadata` JSON); stderr stays visible.
function Invoke-Stdout {
    param([string]$Exe, [string[]]$Arguments)
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $lines = @(& $Exe @Arguments)
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
    [pscustomobject]@{ Code = $code; Lines = $lines }
}

$factsResult = Invoke-Python @((Join-Path $here 'version.py'), 'show', '--json')
if ($factsResult.Code -ne 0) {
    throw "scripts/version.py show --json failed (exit $($factsResult.Code)): $($factsResult.Lines -join ' ')"
}
try {
    $facts = ($factsResult.Lines -join "`n") | ConvertFrom-Json
} catch {
    throw "scripts/version.py show --json returned invalid JSON: $($_.Exception.Message)"
}
$version = [string]$facts.version
if (-not $version) { throw 'version.py reported no version' }

# Same facts the suite build exports; kits/warpui-kit-build bakes them into the
# binaries (About, --version and the Windows resource block).
$env:WARP_SUITE_VERSION = $version
$env:WARP_SUITE_COMMIT = [string]$facts.commit
$env:WARP_SUITE_CHANNEL = [string]$facts.channel
$env:WARP_SUITE_RELEASED = [string]$facts.released

$package = Get-AppField 'package'
if (-not $package) { $package = 'warp-scribe' }
$guiBin = Get-AppField 'gui_bin'
if (-not $guiBin) { $guiBin = $package }

$license = Join-Path $appDir 'LICENSE'
$notice = Join-Path $appDir 'NOTICE'
$icon = Join-Path $appDir "packaging\windows\$package.ico"
$readme = Join-Path $appDir 'packaging\windows\README.txt'
foreach ($required in @($license, $notice, $icon, $readme)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "missing packaging payload: $required"
    }
}

$cargoCommand = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargoCommand) { throw 'cargo is required to discover the package binaries' }
$cargo = $cargoCommand.Source
$manifest = Join-Path $appDir 'Cargo.toml'

$metaResult = Invoke-Stdout -Exe $cargo -Arguments @('metadata', '--no-deps', '--format-version', '1', '--manifest-path', $manifest)
$metadata = $null
if ($metaResult.Code -eq 0) {
    try {
        $metadata = (@($metaResult.Lines) -join "`n") | ConvertFrom-Json
    } catch {
        throw "cargo metadata returned invalid JSON: $($_.Exception.Message)"
    }
} else {
    throw "cargo metadata failed (exit $($metaResult.Code)): $($metaResult.Lines -join ' ')"
}

$pkg = @($metadata.packages | Where-Object { $_.name -eq $package }) | Select-Object -First 1
if (-not $pkg) { throw "cargo metadata has no package $package" }
$bins = @($pkg.targets | Where-Object { $_.kind -contains 'bin' } | ForEach-Object { $_.name })
if ($bins.Count -eq 0) { throw "package $package has no bin targets" }
if ($bins -notcontains $guiBin) {
    throw "gui_bin '$guiBin' is not a bin target of $package ($($bins -join ', '))"
}

if ($BinDir) {
    if (-not (Test-Path -LiteralPath $BinDir -PathType Container)) {
        throw "-BinDir is not a directory: $BinDir"
    }
    $binSource = (Resolve-Path -LiteralPath $BinDir).Path
    Write-Host "using staged binaries from $binSource (cargo build skipped)"
} else {
    Write-Host "cargo build --release --locked --bins (at $appDir)"
    Push-Location -LiteralPath $appDir
    try {
        $buildCode = Invoke-Streamed -Exe $cargo -Arguments @('build', '--release', '--locked', '--bins')
    } finally {
        Pop-Location
    }
    if ($buildCode -ne 0) { throw "cargo build --release --locked --bins failed (exit $buildCode)" }
    $binSource = Join-Path ([string]$metadata.target_directory) 'release'
}

$exes = @()
foreach ($bin in $bins) {
    $exe = Join-Path $binSource "$bin.exe"
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
        throw "missing release binary $exe"
    }
    $exes += Get-Item -LiteralPath $exe
}

$bundleName = "$package-$version-windows-x64"
New-Item -ItemType Directory -Force -Path $out | Out-Null
$stage = Join-Path $out $bundleName
if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

foreach ($exe in $exes) {
    Copy-Item -LiteralPath $exe.FullName -Destination (Join-Path $stage $exe.Name) -Force
}
# Warp Scribe has no packaging\windows\settings seed on purpose: the app owns
# %USERPROFILE%\.warp\scribe and writes its defaults at first run, so a seed
# could only go stale or overwrite the user's own settings.
$payload = @(
    @{ Source = $license; Name = 'LICENSE' },
    @{ Source = $notice; Name = 'NOTICE' },
    @{ Source = $icon; Name = "$package.ico" },
    @{ Source = $readme; Name = 'README.txt' }
)
foreach ($item in $payload) {
    Copy-Item -LiteralPath $item.Source -Destination (Join-Path $stage $item.Name) -Force
}

$expected = @($exes | ForEach-Object { $_.Name }) + @($payload | ForEach-Object { $_.Name })
$zip = Join-Path $out "$bundleName.zip"
if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
Add-Type -AssemblyName System.IO.Compression.FileSystem
[System.IO.Compression.ZipFile]::CreateFromDirectory(
    $stage,
    $zip,
    [System.IO.Compression.CompressionLevel]::Optimal,
    $false
)

# A release is only useful if the archive really carries both binaries and the
# notices; check the written ZIP instead of trusting the staging directory.
$archive = [System.IO.Compression.ZipFile]::OpenRead($zip)
try {
    $entries = @($archive.Entries | Where-Object { $_.FullName -notmatch '/$' } | ForEach-Object { $_.FullName -replace '\\', '/' })
} finally {
    $archive.Dispose()
}
foreach ($name in $expected) {
    if ($entries -notcontains $name) { throw "portable ZIP $zip is missing $name" }
}
$unexpected = @($entries | Where-Object { $expected -notcontains $_ })
if ($unexpected.Count -gt 0) {
    throw "portable ZIP $zip has unexpected entries: $($unexpected -join ', ')"
}

$iss = Join-Path $appDir "packaging\windows\$package.iss"
$installerName = "$package-$version-setup-x64.exe"
$installer = Join-Path $out $installerName
# Never let a stale installer from an earlier run slip into SHA256SUMS.
if (Test-Path -LiteralPath $installer) { Remove-Item -LiteralPath $installer -Force }
$builtInstaller = $false
if (-not $NoInstaller -and (Test-Path -LiteralPath $iss -PathType Leaf)) {
    $isccCommand = Get-Command iscc -ErrorAction SilentlyContinue
    if (-not $isccCommand) {
        Write-Host 'installer: skipped (iscc not found on PATH; the portable ZIP is complete)'
    } else {
        Write-Host "building optional per-user installer with $($isccCommand.Source)"
        $isccCode = Invoke-Streamed -Exe $isccCommand.Source -Arguments @(
            "/DMyAppVersion=$version",
            "/DMySourceDir=$stage",
            "/DMyOutputDir=$out",
            $iss
        )
        if ($isccCode -ne 0) { throw "iscc failed (exit $isccCode) for $iss" }
        if (-not (Test-Path -LiteralPath $installer -PathType Leaf)) {
            throw "iscc succeeded but did not produce $installer"
        }
        $builtInstaller = $true
    }
}

$releaseFiles = @($zip)
if ($builtInstaller) { $releaseFiles += $installer }
$sumLines = @()
foreach ($file in $releaseFiles) {
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash.ToLowerInvariant()
    $sumLines += "$hash  $(Split-Path -Leaf $file)"
}
$sums = Join-Path $out 'SHA256SUMS'
# ASCII + LF, like the Linux stage script's sha256sum output: Linux's
# `sha256sum -c` rejects a UTF-8 BOM and treats CR as part of the file name.
[System.IO.File]::WriteAllText($sums, (($sumLines -join "`n") + "`n"), (New-Object System.Text.ASCIIEncoding))

foreach ($line in $sumLines) {
    if ($line -notmatch '^([0-9a-f]{64})  (.+)$') { throw "malformed checksum line: $line" }
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $out $Matches[2])).Hash.ToLowerInvariant()
    if ($actual -ne $Matches[1]) { throw "checksum verification failed for $($Matches[2])" }
}

Write-Host "portable: $zip"
if ($builtInstaller) {
    Write-Host "installer: $installer"
} else {
    Write-Host 'installer: not built'
}
Write-Host "checksums: $sums"
