[CmdletBinding()]
param(
    [switch]$SkipWindowsPackaging,
    [switch]$SkipWorkspaceTests
)

$ErrorActionPreference = 'Stop'
$repositoryRoot = Split-Path -Parent $PSScriptRoot
$previousSourceDirtyAtStart = $env:LNWJUD_SOURCE_DIRTY_AT_START
$previousPath = $env:PATH
$previousTemp = $env:TEMP
$previousTmp = $env:TMP
$previousTmpdir = $env:TMPDIR
$verificationTemp = $null
$verificationTempCreated = $false

function Invoke-ReleaseStage {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Name,
        [Parameter(Mandatory = $true)]
        [string[]]$Arguments
    )

    Write-Host "==> $Name"
    & corepack pnpm@10.15.0 @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "Release stage '$Name' failed with exit code $LASTEXITCODE"
    }
}

function Assert-RepositoryChecks {
    Write-Host '==> git diff --check'
    & git diff --check
    if ($LASTEXITCODE -ne 0) {
        throw "git diff --check failed with exit code $LASTEXITCODE"
    }

    $trackedFiles = @(git ls-files)
    $requiredTrackedFiles = @(
        'docs/architecture/MUTATION_SAFETY_MATRIX.md'
    )
    $missingRequiredTrackedFiles = @($requiredTrackedFiles | Where-Object { $_ -notin $trackedFiles })
    if ($missingRequiredTrackedFiles.Count -gt 0) {
        throw "Required release files are not tracked: $($missingRequiredTrackedFiles -join ', ')"
    }

    $forbiddenTrackedFiles = @($trackedFiles | Where-Object {
        $normalized = $_.Replace('\', '/')
        (($normalized -match '(^|/)(\.env|\.env\..+)$') -and ($normalized -notmatch '(^|/)\.env\.example$')) -or
        ($normalized -match '(^|/)(.+\.(pem|key)|id_rsa.*|id_ed25519.*|\.ssh/.*|\.aws/.*|credentials\.json)$')
    })
    if ($forbiddenTrackedFiles.Count -gt 0) {
        throw "Forbidden secret-like tracked paths found: $($forbiddenTrackedFiles -join ', ')"
    }
}

Push-Location $repositoryRoot
try {
    $sourceStatusAtStart = @(git status --porcelain=v1 --untracked-files=normal)
    if ($LASTEXITCODE -ne 0) {
        throw "Unable to inspect repository status before release verification"
    }
    $sourceDirtyAtStart = (($sourceStatusAtStart -join "`n").Trim().Length -gt 0)
    $env:LNWJUD_SOURCE_DIRTY_AT_START = if ($sourceDirtyAtStart) { '1' } else { '0' }
    if ($env:GITHUB_ACTIONS -eq 'true' -and $sourceDirtyAtStart) {
        throw "GitHub release verification requires a clean source tree before verification begins"
    }

    Assert-RepositoryChecks
    Invoke-ReleaseStage 'install --frozen-lockfile' @('install', '--frozen-lockfile')
    Invoke-ReleaseStage 'test:version' @('test:version')
    Write-Host '==> prepare pinned ripgrep for real search-provider tests'
    & node (Join-Path $repositoryRoot 'apps/desktop/scripts/prepare-runtime-tools.mjs') --ripgrep-only
    if ($LASTEXITCODE -ne 0) { throw 'Pinned ripgrep preparation failed.' }
    $env:PATH = (Join-Path $repositoryRoot 'apps/desktop/build/runtime-tools/ripgrep') + [IO.Path]::PathSeparator + $previousPath
    # Isolate Vitest's transient module cache from shared OS temp cleanup.
    # Keep the root short: nested native Git import fixtures must fit Windows path limits.
    $verificationTemp = Join-Path ([Environment]::GetFolderPath('UserProfile')) ('l6v-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Path $verificationTemp -ErrorAction Stop | Out-Null
    $verificationTempCreated = $true
    $env:TEMP = $verificationTemp
    $env:TMP = $verificationTemp
    $env:TMPDIR = $verificationTemp
    Invoke-ReleaseStage 'prepare:containment' @('prepare:containment')
    Invoke-ReleaseStage 'prepare:update-worker' @('prepare:update-worker')
    Invoke-ReleaseStage 'test:update-release-metadata' @('test:update-release-metadata')
    Invoke-ReleaseStage 'test:update-worker' @('test:update-worker')
    if ($env:GITHUB_ACTIONS -eq 'true' -and $env:RUNNER_OS -eq 'Windows') {
        Write-Host '==> provision hash-attested protected Windows containment CI service'
        & (Join-Path $PSScriptRoot 'prepare-windows-containment-ci.ps1')
        if ($LASTEXITCODE -ne 0) { throw 'CI_CONTAINMENT_SERVICE_BOOTSTRAP_FAILED' }
    }
    Invoke-ReleaseStage 'lint' @('lint')
    Invoke-ReleaseStage 'typecheck' @('typecheck')
    if ($SkipWorkspaceTests) {
        Write-Host '==> test:release (omitted here for the separate Windows Workspace Release Tests job)'
    }
    else {
        Invoke-ReleaseStage 'test:release' @('test:release')
    }
    Invoke-ReleaseStage 'test:acceptance' @('test:acceptance')
    Invoke-ReleaseStage 'test:integration' @('test:integration')
    Invoke-ReleaseStage 'test:e2e' @('test:e2e')
    Invoke-ReleaseStage 'build' @('build')
    Invoke-ReleaseStage 'test:update-worker-trust' @('test:update-worker-trust')
    Invoke-ReleaseStage 'docs:tools:check' @('docs:tools:check')
    Invoke-ReleaseStage 'test:packaging' @('test:packaging')
    Invoke-ReleaseStage 'test:release-gate' @('test:release-gate')

    if ($SkipWindowsPackaging) {
        Write-Host '==> package:windows (omitted by -SkipWindowsPackaging)'
    }
    else {
        Invoke-ReleaseStage 'package:windows' @('package:windows')

        $installerDirectory = Join-Path $repositoryRoot 'apps\desktop\dist\installers'
        if (-not (Test-Path -LiteralPath $installerDirectory -PathType Container)) {
            throw "Packaged-app smoke could not find installer directory: $installerDirectory"
        }
        $rootPackage = Get-Content -LiteralPath (Join-Path $repositoryRoot 'package.json') -Raw | ConvertFrom-Json
        $requiredWindowsArtifacts = @(
            "lnwjud-Setup-$($rootPackage.version).exe",
            "lnwjud-Setup-$($rootPackage.version).exe.blockmap",
            "lnwjud-Portable-$($rootPackage.version).exe",
            'latest.yml',
            'portable.yml',
            'SHA256SUMS.txt',
            'PROVENANCE.json'
        )
        foreach ($artifactName in $requiredWindowsArtifacts) {
            $artifactPath = Join-Path $installerDirectory $artifactName
            if (-not (Test-Path -LiteralPath $artifactPath -PathType Leaf)) {
                throw "Packaged-app smoke could not find required Windows artifact '$artifactName' in: $installerDirectory"
            }
            Write-Host "Packaged-app smoke artifact: $artifactPath"
        }
    }
    Assert-RepositoryChecks
    if ($SkipWindowsPackaging) {
        Write-Host 'Source and test verification completed. Windows packaging was omitted.'
    }
    else {
        Write-Host 'Release verification completed, including Windows packaging.'
    }
}
finally {
    $env:PATH = $previousPath
    $env:TEMP = $previousTemp
    $env:TMP = $previousTmp
    $env:TMPDIR = $previousTmpdir
    if ($null -eq $previousSourceDirtyAtStart) {
        Remove-Item Env:LNWJUD_SOURCE_DIRTY_AT_START -ErrorAction SilentlyContinue
    }
    else {
        $env:LNWJUD_SOURCE_DIRTY_AT_START = $previousSourceDirtyAtStart
    }
    if ($verificationTempCreated -and (Test-Path -LiteralPath $verificationTemp -PathType Container)) {
        Remove-Item -LiteralPath $verificationTemp -Recurse -Force -ErrorAction SilentlyContinue
    }
    Pop-Location
}
