[CmdletBinding()]
param(
    [string] $RuntimeExe,
    [string] $DesktopDirectory,
    [string] $ParityEvidence,
    [string] $OutputDirectory,
    [string] $Makensis
)

$ErrorActionPreference = 'Stop'

$repositoryRoot = Split-Path -Parent $PSScriptRoot
$legacyDesktopDirectory = Join-Path $repositoryRoot 'apps\desktop'
$installerDirectory = Join-Path $legacyDesktopDirectory 'dist\installers'
$rootPackage = Get-Content -LiteralPath (Join-Path $repositoryRoot 'package.json') -Raw | ConvertFrom-Json
if ([int]($rootPackage.version -split '\.', 2)[0] -ge 6) {
    if (-not $RuntimeExe -or -not $DesktopDirectory -or -not $ParityEvidence) {
        throw 'Windows 6.x packaging requires the Rust runtime, the native desktop directory, and parity evidence for those binaries.'
    }
    if (-not $OutputDirectory) { $OutputDirectory = $installerDirectory }
    & (Join-Path $PSScriptRoot 'build-native-windows-setup.ps1') -RuntimeExe $RuntimeExe `
        -DesktopDirectory $DesktopDirectory -ParityEvidence $ParityEvidence -OutputDirectory $OutputDirectory -Makensis $Makensis
    & (Join-Path $PSScriptRoot 'build-native-windows-setup.ps1') -RuntimeExe $RuntimeExe `
        -DesktopDirectory $DesktopDirectory -ParityEvidence $ParityEvidence -OutputDirectory $OutputDirectory -Makensis $Makensis -PortableOnly
    $setupReceipt = Get-Content -LiteralPath (Join-Path $OutputDirectory 'native-windows-setup.json') -Raw | ConvertFrom-Json
    $portableReceipt = Get-Content -LiteralPath (Join-Path $OutputDirectory 'native-windows-portable.json') -Raw | ConvertFrom-Json
    if ($setupReceipt.releaseId -cne $portableReceipt.releaseId -or $setupReceipt.mode -cne 'release' -or $portableReceipt.mode -cne 'release') {
        throw 'Setup and Portable must contain the same verified release.'
    }
    $assets = @(
        "$($setupReceipt.setupSha256)  $(Split-Path $setupReceipt.setup -Leaf)",
        "$($portableReceipt.portableSha256)  $(Split-Path $portableReceipt.portable -Leaf)"
    )
    Set-Content -LiteralPath (Join-Path $OutputDirectory 'SHA256SUMS') -Value $assets -Encoding ascii
    return
}
$expectedArtifacts = @(
    "lnwjud-Setup-$($rootPackage.version).exe",
    "lnwjud-Setup-$($rootPackage.version).exe.blockmap",
    "lnwjud-Portable-$($rootPackage.version).exe",
    'latest.yml',
    'portable.yml',
    'SHA256SUMS.txt',
    'PROVENANCE.json'
)
$capturedSourceDirtyAtStart = $false

Push-Location $repositoryRoot
try {
    if ([string]::IsNullOrWhiteSpace($env:LNWJUD_SOURCE_DIRTY_AT_START)) {
        $sourceStatusAtStart = @(git status --porcelain=v1 --untracked-files=normal)
        if ($LASTEXITCODE -ne 0) {
            throw "Unable to inspect repository status before Windows packaging"
        }
        $sourceDirtyAtStart = (($sourceStatusAtStart -join "`n").Trim().Length -gt 0)
        $env:LNWJUD_SOURCE_DIRTY_AT_START = if ($sourceDirtyAtStart) { '1' } else { '0' }
        $capturedSourceDirtyAtStart = $true
    }
    & corepack pnpm@10.15.0 --filter @lnwjud/desktop package:windows
    if ($LASTEXITCODE -ne 0) {
        throw "Windows packaging failed with exit code $LASTEXITCODE"
    }

    if (-not (Test-Path -LiteralPath $installerDirectory -PathType Container)) {
        throw "Installer directory was not created: $installerDirectory"
    }

    $produced = foreach ($artifactName in $expectedArtifacts) {
        $artifactPath = Join-Path $installerDirectory $artifactName
        if (-not (Test-Path -LiteralPath $artifactPath -PathType Leaf)) {
            throw "Required Windows artifact was not produced: $artifactPath"
        }
        Get-Item -LiteralPath $artifactPath
    }

    $produced | Select-Object -ExpandProperty FullName
}
finally {
    if ($capturedSourceDirtyAtStart) {
        Remove-Item Env:LNWJUD_SOURCE_DIRTY_AT_START -ErrorAction SilentlyContinue
    }
    Pop-Location
}
