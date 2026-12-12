[CmdletBinding(DefaultParameterSetName='Desktop')]
param(
    [Parameter(Mandatory)][string] $RuntimeExe,
    [Parameter(Mandatory, ParameterSetName='Preview')][string] $DesktopExe,
    [Parameter(Mandatory, ParameterSetName='Desktop')][string] $DesktopDirectory,
    [Parameter(ParameterSetName='Desktop')][string] $ParityEvidence,
    [Parameter(Mandatory)][string] $OutputDirectory,
    [string] $ContainmentDirectory,
    [string] $Makensis,
    [ValidatePattern('^lnwjud-native-fixture-[0-9a-f]{32}$')][string] $FixtureId,
    [string] $FixtureInstallFolder,
    [ValidateSet('CurrentUser', 'AllUsers')][string] $FixtureScope = 'CurrentUser',
    [switch] $Trial,
    [switch] $LocalDevelopment,
    [switch] $PortableOnly
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'Build the Windows setup on Windows.' }
if ([bool]$FixtureId -ne [bool]$FixtureInstallFolder) {
    throw 'A fixture ID and fixture install folder are required together.'
}
if ($PSCmdlet.ParameterSetName -eq 'Preview' -and -not $FixtureId) {
    throw 'A standalone preview executable is only accepted for an isolated setup fixture.'
}
if ($FixtureScope -eq 'AllUsers' -and -not $FixtureId) {
    throw 'FixtureScope only applies to an isolated setup fixture.'
}
if ($FixtureId -and ($Trial -or $LocalDevelopment)) {
    throw 'Choose an isolated fixture, a local trial, or a local development package.'
}
if ($Trial -and $LocalDevelopment) {
    throw 'Choose either a local trial or a local development package.'
}
if (-not $FixtureId -and -not $Trial -and -not $LocalDevelopment -and -not $ParityEvidence) {
    throw 'A Windows Setup for users requires parity evidence for the exact Rust desktop and runtime binaries.'
}
if (($Trial -or $LocalDevelopment) -and -not $DesktopDirectory) {
    throw 'A local package requires the verified Rust desktop payload directory.'
}
if ($PortableOnly -and ($FixtureId -or $Trial -or -not $DesktopDirectory)) {
    throw 'Portable requires a full native desktop payload and cannot use a setup fixture or trial.'
}
$repository = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
if ($FixtureId) {
    $install = (Resolve-Path -LiteralPath $FixtureInstallFolder).Path
    $fixtureRoot = Join-Path $repository 'apps\desktop\dist\native-build'
    if (-not $install.StartsWith($fixtureRoot + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
        throw 'The fixture install target must be inside the local build evidence directory.'
    }
    $directory = Get-Item -LiteralPath $install -Force
    while ($directory -and $directory.FullName -ine $repository) {
        if ($directory -isnot [IO.DirectoryInfo] -or ($directory.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            throw 'The fixture install target must be an ordinary directory without reparse points.'
        }
        $directory = $directory.Parent
    }
}
$runtime = (Resolve-Path -LiteralPath $RuntimeExe).Path
$desktopPayload = if ($DesktopDirectory) { (Resolve-Path -LiteralPath $DesktopDirectory).Path }
if ($desktopPayload) {
    $DesktopExe = Join-Path $desktopPayload 'lnwjud.exe'
    if (-not $ContainmentDirectory) { $ContainmentDirectory = Join-Path $desktopPayload 'resources/native-containment' }
}
$desktop = (Resolve-Path -LiteralPath $DesktopExe).Path
$version = (Get-Content -LiteralPath (Join-Path $repository 'package.json') -Raw | ConvertFrom-Json).version
$reported = & $runtime --version
$versionPattern = '^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$'
if ($LASTEXITCODE -ne 0 -or $version -notmatch $versionPattern -or $reported -cne "lnwjud-runtime $version") {
    throw "Version synchronization failed ($reported, expected $version)."
}
$windowsVersion = ($version -split '-', 2)[0] + '.0'
$runtimeSha = (Get-FileHash -LiteralPath $runtime -Algorithm SHA256).Hash.ToLowerInvariant()
$desktopExecutableSha = (Get-FileHash -LiteralPath $desktop -Algorithm SHA256).Hash.ToLowerInvariant()
$desktopSha = $desktopExecutableSha
$desktopBuildInfo = $null
if ($desktopPayload) {
    $payloadItems = @(Get-ChildItem -LiteralPath $desktopPayload -Recurse -Force)
    if (((Get-Item -LiteralPath $desktopPayload -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -or @($payloadItems | Where-Object {$_.Attributes -band [IO.FileAttributes]::ReparsePoint}).Count -gt 0) {
        throw 'The packaged desktop contains linked files or directories.'
    }
    $electronPayload = @($payloadItems | Where-Object {
        $_.Name -match '\.asar(?:\.unpacked)?$' -or $_.Name -in @('electron.exe', 'electron.dll', 'chrome_elf.dll', 'node.dll')
    })
    if ($electronPayload.Count -gt 0) {
        throw 'The Rust desktop payload contains Electron runtime files.'
    }
    if (Test-Path -LiteralPath (Join-Path $desktopPayload 'lnwjud-build.json')) {
        throw 'Provide a desktop directory without a generated lnwjud-build.json receipt.'
    }
    $buildInfoArgs = @('--desktop', $desktop, '--runtime', $runtime)
    if ($FixtureId -or $Trial -or $LocalDevelopment) { $buildInfoArgs += '--fixture' }
    else { $buildInfoArgs += @('--evidence', (Resolve-Path -LiteralPath $ParityEvidence).Path) }
    $buildInfo = & node (Join-Path $PSScriptRoot 'verify-native-desktop-package.mjs') @buildInfoArgs
    if ($LASTEXITCODE -ne 0) { throw 'The native desktop is not ready for packaging.' }
    $desktopBuildInfo = $buildInfo | ConvertFrom-Json
    if ($desktopBuildInfo.desktopSha256 -cne $desktopExecutableSha -or $desktopBuildInfo.runtimeSha256 -cne $runtimeSha) {
        throw 'The desktop or runtime binary changed during package verification.'
    }
}

$containmentPin = $null
$containment = $null
if ($ContainmentDirectory) {
    $containment = (Resolve-Path -LiteralPath $ContainmentDirectory).Path
    if ($desktopPayload -and $containment -ine (Join-Path $desktopPayload 'resources\native-containment')) {
        throw 'Setup must use the same verified Windows containment package as the desktop.'
    }
    $containmentPin = & $runtime --describe-windows-containment | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or $null -eq $containmentPin) {
        throw 'The runtime does not pin this containment package.'
    }
    & $runtime --verify-windows-containment $containment
    if ($LASTEXITCODE -ne 0) { throw 'The containment package failed verification.' }
    if ($desktopPayload -and -not $FixtureId) {
        foreach ($field in @('sha256', 'sizeBytes', 'pinSha256', 'manifestSha256')) {
            if ($desktopBuildInfo.windowsContainment.$field -cne $containmentPin.$field) {
                throw 'The linked desktop host and its sibling runtime must pin the same Windows containment package.'
            }
        }
    }
}

if (-not $Makensis) {
    $compilerCommand = Get-Command makensis.exe -CommandType Application -ErrorAction SilentlyContinue
    if ($compilerCommand) { $Makensis = $compilerCommand.Source }
    else {
        $Makensis = @(
            (Join-Path $env:LOCALAPPDATA 'electron-builder/Cache/nsis/nsis-3.0.4.1/makensis.exe'),
            (Join-Path $env:LOCALAPPDATA 'electron-builder/Cache/nsis-3.0.4.1/makensis.exe')
        ) | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    }
}
if (-not $Makensis) { throw 'Provide the NSIS compiler with -Makensis or add makensis.exe to PATH.' }
$compiler = (Resolve-Path -LiteralPath $Makensis).Path
$outputPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
if ($desktopPayload -and ($outputPath -ieq $desktopPayload -or $outputPath.StartsWith($desktopPayload + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase))) {
    throw 'Choose an output directory outside the desktop payload.'
}
New-Item -ItemType Directory -Path $outputPath -Force | Out-Null
$output = (Resolve-Path -LiteralPath $outputPath).Path
if ($desktopPayload) {
    $manifestFiles = @($payloadItems | Where-Object { !$_.PSIsContainer } | Sort-Object FullName | ForEach-Object {
        $relative = $_.FullName.Substring($desktopPayload.Length + 1).Replace('\', '/')
        [ordered]@{ path = "desktop/$relative"; bytes = $_.Length; sha256 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant() }
    })
    $buildInfoFile = Join-Path $output 'lnwjud-build.json'
    [IO.File]::WriteAllText($buildInfoFile, $buildInfo, (New-Object Text.UTF8Encoding($false)))
    $manifestFiles += [ordered]@{
        path = 'desktop/lnwjud-build.json'
        bytes = (Get-Item -LiteralPath $buildInfoFile).Length
        sha256 = (Get-FileHash -LiteralPath $buildInfoFile -Algorithm SHA256).Hash.ToLowerInvariant()
    }
    $desktopManifest = Join-Path $output 'desktop-manifest.json'
    $manifestText = [ordered]@{schemaVersion=2; files=$manifestFiles} | ConvertTo-Json -Depth 4 -Compress
    [IO.File]::WriteAllText($desktopManifest, $manifestText, (New-Object Text.UTF8Encoding($false)))
    $desktopSha = (Get-FileHash -LiteralPath $desktopManifest -Algorithm SHA256).Hash.ToLowerInvariant()
}
$releaseId = "$version-$($runtimeSha.Substring(0, 12))-$($desktopSha.Substring(0, 12))"
$name = if ($PortableOnly) { "lnwjud-Portable-$version.exe" } elseif ($FixtureId) { 'lnwjud-native-fixture.exe' } elseif ($Trial) { "lnwjud-Setup-$version-trial.exe" } else { "lnwjud-Setup-$version.exe" }
$setup = Join-Path $output $name
$arguments = @(
    '/V2', '/INPUTCHARSET', 'UTF8',
    "/DAPP_VERSION=$version", "/DRELEASE_ID=$releaseId",
    $(if ($PortableOnly) { "/DPORTABLE_EXE=$setup" } else { "/DSETUP_EXE=$setup" }),
    "/DWIN_VERSION=$windowsVersion",
    "/DRUNTIME_EXE=$runtime", "/DDESKTOP_EXE=$desktop",
    "/DRUNTIME_SHA=$runtimeSha", "/DDESKTOP_SHA=$desktopSha",
    "/DAPP_ICON=$(Join-Path $repository 'apps/desktop/build/icon.ico')",
    "/DLNWJUD_LICENSE=$(Join-Path $repository 'LICENSE')",
    "/DPROMPT_LICENSE=$(Join-Path $repository 'apps/desktop/src/renderer/fonts/prompt/OFL.txt')"
)
$shellPlugin = $null
if ($desktopPayload) {
    $arguments += @("/DDESKTOP_PAYLOAD=$desktopPayload", "/DDESKTOP_MANIFEST=$desktopManifest", "/DDESKTOP_BUILD_INFO=$buildInfoFile")
    if (-not $PortableOnly) {
        $shellPluginOutput = & node (Join-Path $repository 'apps/desktop/scripts/resolve-native-setup-plugin.mjs')
        if ($LASTEXITCODE -ne 0 -or -not $shellPluginOutput) { throw 'Could not prepare the verified native Setup shell plugin.' }
        $shellPlugin = $shellPluginOutput | Select-Object -Last 1
        $arguments += "/DSHELL_PLUGIN_DIRECTORY=$shellPlugin"
    }
}
if ($containment) {
    $serviceSlot = "native-containment-v6-$($containmentPin.sha256.Substring(0, 12))"
    $arguments += @(
        "/DCONTAINMENT_SLOT=$serviceSlot",
        "/DCONTAINMENT_REPAIR_SLOT=$serviceSlot-$($containmentPin.manifestSha256.Substring(0, 12))",
        "/DCONTAINMENT_EXE=$(Join-Path $containment 'lnwjud-containment.exe')",
        "/DCONTAINMENT_PIN=$(Join-Path $containment 'lnwjud-containment-pin.node')",
        "/DCONTAINMENT_MANIFEST=$(Join-Path $containment 'manifest.json')"
    )
}
if ($FixtureId) {
    $arguments += @("/DPRODUCT_ID=$FixtureId", "/DFIXTURE_INSTALL_DIR=$install")
    if ($FixtureScope -eq 'AllUsers') { $arguments += '/DFIXTURE_ALL_USERS=1' }
}
if ($Trial) {
    $arguments += @('/DTRIAL_BUILD=1')
}
if ($PortableOnly -and -not $containmentPin) { throw 'Portable requires the verified containment payload.' }
$arguments += (Join-Path $repository $(if ($PortableOnly) { 'native/windows-setup/portable.nsi' } else { 'native/windows-setup/setup.nsi' }))
try {
    & $compiler @arguments
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $setup -PathType Leaf)) {
        throw "NSIS failed with exit code $LASTEXITCODE."
    }
} finally {
    if ($shellPlugin) {
        Remove-Item -LiteralPath (Join-Path $shellPlugin 'StdUtils.dll') -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $shellPlugin -ErrorAction SilentlyContinue
    }
}

$setupSha = (Get-FileHash -LiteralPath $setup -Algorithm SHA256).Hash.ToLowerInvariant()
$receipt = [ordered]@{
    version = $version
    releaseId = $releaseId
    mode = if ($FixtureId) { 'isolated-fixture' } elseif ($Trial) { 'local-trial' } elseif ($LocalDevelopment) { 'local-development' } else { 'release' }
    setup = $setup
    setupSha256 = $setupSha
    sizeBytes = (Get-Item -LiteralPath $setup).Length
    authenticode = (Get-AuthenticodeSignature -LiteralPath $setup).Status.ToString()
    protectedContainment = $containmentPin
    desktopBuild = $desktopBuildInfo
    desktopManifestSha256 = if ($desktopPayload) { $desktopSha } else { $null }
    installedExecutables = @(
        @{ path = 'lnwjud-runtime.exe'; sha256 = $runtimeSha; bytes = (Get-Item -LiteralPath $runtime).Length },
        @{ path = if ($desktopPayload) { 'desktop/lnwjud.exe' } else { 'lnwjud-native.exe' }; sha256 = $desktopExecutableSha; bytes = (Get-Item -LiteralPath $desktop).Length }
    )
}
if ($PortableOnly) {
    $receipt['portable'] = $setup
    $receipt['portableSha256'] = $setupSha
    $receipt.Remove('setup')
    $receipt.Remove('setupSha256')
    $receipt | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $output 'native-windows-portable.json') -Encoding utf8
    Set-Content -LiteralPath (Join-Path $output 'SHA256SUMS.portable') -Value "$setupSha  $name" -Encoding ascii
} else {
    $receipt | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $output 'native-windows-setup.json') -Encoding utf8
    Set-Content -LiteralPath (Join-Path $output 'SHA256SUMS') -Value "$setupSha  $name" -Encoding ascii
}
$receipt | ConvertTo-Json -Depth 6
