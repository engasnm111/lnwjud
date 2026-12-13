[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $RuntimeExe,
    [string] $ContainmentDirectory,
    [Parameter(Mandatory, ParameterSetName='Preview')][string] $DesktopExe,
    [Parameter(Mandatory, ParameterSetName='Desktop')][string] $DesktopDirectory,
    [switch] $ExerciseDesktop,
    [ValidatePattern('^\d+\.\d+\.\d+$')][string] $LegacyVersion = '5.9.7',
    [switch] $FlatLegacy,
    [switch] $CleanInstall,
    [ValidateSet('CurrentUser', 'AllUsers')][string] $InstallScope = 'CurrentUser',
    [switch] $ExerciseRunningGuard,
    [switch] $ExerciseLegacyUpdater,
    [string] $ReceiptFile
)

$ErrorActionPreference = 'Stop'
if ($ExerciseLegacyUpdater -and (-not $DesktopDirectory -or -not $ExerciseDesktop -or $CleanInstall)) {
    throw 'The legacy updater fixture requires a native Desktop upgrade and renderer observation.'
}
$repository = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runtime = (Resolve-Path -LiteralPath $RuntimeExe).Path
$desktopArguments = if ($DesktopDirectory) { @{ DesktopDirectory = $DesktopDirectory } } else { @{ DesktopExe = $DesktopExe } }
$desktopEntry = if ($DesktopDirectory) { 'desktop/lnwjud.exe' } else { 'lnwjud-native.exe' }
$id = [guid]::NewGuid().ToString('N')
$fixtureId = "lnwjud-native-fixture-$id"
$evidence = Join-Path $repository "apps/desktop/dist/native-build/setup-upgrade-$id"
$install = Join-Path $evidence 'existing install'
$programs = Join-Path $install 'Fixture Programs'
$desktopFolder = Join-Path $install 'Fixture Desktop'
$legacyProfile = Join-Path $evidence 'legacy profile'
$nativeRoot = Join-Path $evidence 'native profile'
$project = Join-Path $evidence 'legacy workspace'
$output = Join-Path $evidence 'package'
$environmentKey = 'LNWJUD_SETUP_TEST_ROOT'
New-Item -ItemType Directory -Path $install,$programs,$desktopFolder,$legacyProfile,$project,$output -Force | Out-Null

if ($InstallScope -eq 'AllUsers') {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'The isolated AllUsers fixture requires an already elevated test runner.'
    }
}
$registryHive = if ($InstallScope -eq 'AllUsers') { 'LocalMachine' } else { 'CurrentUser' }
$registry = [Microsoft.Win32.RegistryKey]::OpenBaseKey($registryHive, 'Registry64')
$uninstallKey = "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$fixtureId"
$locationKey = "SOFTWARE\$fixtureId"
$legacyLauncher = Join-Path $install 'lnwjud.exe'
$stdioLauncher = Join-Path $install 'lnwjud-mcp-stdio.cmd'
$sourceDb = Join-Path $legacyProfile 'lnwjud.sqlite'
$legacyUninstall = '"' + (Join-Path $install 'uninstall.exe') + '" /currentuser'
$shortcut = Join-Path $programs 'lnwjud.lnk'
$desktopShortcut = Join-Path $desktopFolder 'lnwjud.lnk'

function Require([bool] $Condition, [string] $Reason) {
    if (-not $Condition) { throw $Reason }
}

function Run-Installer([string] $Executable, [string] $Arguments = '/S') {
    $run = Start-Process -FilePath $Executable -WindowStyle Hidden -ArgumentList $Arguments -Wait -PassThru
    Require ($run.ExitCode -eq 0) "Installer exited $($run.ExitCode): $Executable"
}


function Run-Uninstaller([int] $ExpectedExitCode = 0) {
    # NSIS normally starts a temporary copy and the initial process can report
    # success before that copy fails. Use our own fixture-local copy plus _?=
    # to wait for the actual uninstall and observe its real exit code.
    $original = Join-Path $install 'uninstall-native.exe'
    $copy = Join-Path $evidence ("uninstall-observer-" + [guid]::NewGuid().ToString('N') + '.exe')
    Copy-Item -LiteralPath $original -Destination $copy
    $run = $null
    try {
        # _?= must be last and unquoted, including a fixture path with spaces.
        $run = Start-Process -FilePath $copy -WindowStyle Hidden -ArgumentList "/S _?=$install" -Wait -PassThru
        Require ($run.ExitCode -eq $ExpectedExitCode) "Uninstaller exited $($run.ExitCode), expected ${ExpectedExitCode}: $original"
    } finally {
        if ($run) { $run.Dispose() }
        Remove-Item -LiteralPath $copy -ErrorAction SilentlyContinue
    }
}

function Verify-LegacyUpdaterLaunch([string] $Setup, [string] $Desktop) {
    $ready = Join-Path $evidence 'legacy-updater-ready'
    # Hold a real installation-owned MCP runtime until the fixture Setup
    # has observed the busy installation and entered its silent idle-wait loop.
    # A fixed child-exit delay can expire before Setup unpacks its payload.
    $raceRuntime = Join-Path $install 'lnwjud-mcp-stdio.exe'
    $raceProfile = Join-Path $evidence 'legacy-race-profile'
    $raceToken = Join-Path $evidence 'legacy-race.token'
    $raceLog = Join-Path $evidence 'legacy-race.stderr'
    $raceArm = Join-Path $install 'fixture-idle-wait-arm'
    $raceObserved = Join-Path $install 'fixture-idle-wait-ready'
    New-Item -ItemType Directory -Path $raceProfile -Force | Out-Null
    Copy-Item -LiteralPath $runtime -Destination $raceRuntime -Force
    Set-Content -LiteralPath $raceToken -Value ([guid]::NewGuid().ToString('N') + [guid]::NewGuid().ToString('N')) -Encoding ascii
    $raceArgs = @(
        '--listen', '127.0.0.1:0',
        '--data-path', ('"' + $raceProfile + '"'),
        '--workspace', ('"' + $project + '"'),
        '--http-token-file', ('"' + $raceToken + '"')
    )
    $raceHolder = $null
    $setupRun = $null
    $setupCode = $null
    try {
        # Use the same direct, file-backed process observation as the running
        # installation guard. Do not depend on Node's stderr chunk boundaries.
        $raceHolder = Start-Process -FilePath $raceRuntime -ArgumentList $raceArgs -WindowStyle Hidden -RedirectStandardError $raceLog -PassThru
        $holderDeadline = [DateTimeOffset]::UtcNow.AddSeconds(15)
        $holderReady = $false
        do {
            $raceHolder.Refresh()
            if ($raceHolder.HasExited) {
                throw "Legacy-updater race holder exited $($raceHolder.ExitCode)."
            }
            # A live redirected file can yield chunks. Array -match returns matching items instead of a Boolean.
            $holderReady = (-join (Get-Content -LiteralPath $raceLog -ErrorAction SilentlyContinue -Raw)) -match 'lnwjud MCP listening at http://127\.0\.0\.1:\d+/mcp'
            if ($holderReady) { break }
            Start-Sleep -Milliseconds 50
        } until ([DateTimeOffset]::UtcNow -ge $holderDeadline)
        Require $holderReady 'The legacy-updater race holder did not reach listener readiness.'

        Set-Content -LiteralPath $raceArm -Value 'observe' -Encoding ascii
        # Keep the exact legacy updater argument shape. The fixture-only file
        # arms observation; production Setup does not contain this hook.
        $setupRun = Start-Process -FilePath $Setup -WindowStyle Hidden -ArgumentList '--updated /S --force-run' -PassThru
        $waitDeadline = [DateTimeOffset]::UtcNow.AddSeconds(60)
        do {
            $raceHolder.Refresh()
            Require (-not $raceHolder.HasExited) 'The race holder exited before Setup observed the running installation.'
            $setupRun.Refresh()
            Require (-not $setupRun.HasExited) 'Legacy updater Setup exited before observing the busy installation.'
            if (Test-Path -LiteralPath $raceObserved -PathType Leaf) { break }
            Start-Sleep -Milliseconds 50
        } until ([DateTimeOffset]::UtcNow -ge $waitDeadline)
        Require (Test-Path -LiteralPath $raceObserved -PathType Leaf) 'Legacy updater Setup did not enter its idle-wait loop.'

        # Release exactly this fixture-owned process only after the idle probe.
        $raceHolder.Kill()
        Require ($raceHolder.WaitForExit(5000)) 'The legacy-updater race holder did not terminate.'
        Require ($setupRun.WaitForExit(120000)) 'Legacy updater Setup did not finish within its deadline.'
        $setupCode = $setupRun.ExitCode
    } catch {
        $holderDiagnostic = if (Test-Path -LiteralPath $raceLog -PathType Leaf) {
            ([string](Get-Content -LiteralPath $raceLog -Raw -ErrorAction SilentlyContinue)).Trim()
        } else { 'the runtime left no stderr log' }
        throw "$($_.Exception.Message) Holder diagnostic: $holderDiagnostic"
    } finally {
        if ($raceHolder) {
            $raceHolder.Refresh()
            if (-not $raceHolder.HasExited) {
                $raceHolder.Kill()
                $null = $raceHolder.WaitForExit(5000)
            }
            $raceHolder.Dispose()
        }
        if ($setupRun) {
            $setupRun.Refresh()
            if (-not $setupRun.HasExited) {
                $setupRun.Kill()
                $null = $setupRun.WaitForExit(5000)
            }
            $setupRun.Dispose()
        }
        Remove-Item -LiteralPath $raceRuntime, $raceToken, $raceArm, $raceObserved -ErrorAction SilentlyContinue
    }
    $desktopRun = $null
    try {
        Require ($setupCode -eq 0) "Legacy updater Setup returned $setupCode."
        $deadline = [DateTimeOffset]::UtcNow.AddSeconds(60)
        do {
            $desktopRun = Get-Process -Name lnwjud -ErrorAction SilentlyContinue |
                Where-Object { $_.Path -ieq $Desktop } | Select-Object -First 1
            if ($desktopRun -and (Test-Path -LiteralPath $ready -PathType Leaf)) { break }
            Start-Sleep -Milliseconds 150
        } until ([DateTimeOffset]::UtcNow -gt $deadline)
        Require ($desktopRun -and (Test-Path -LiteralPath $ready -PathType Leaf)) 'Legacy Setup did not restart the installed Desktop and reach renderer readiness.'
        Require ((Get-Content -LiteralPath $ready -Raw) -ceq 'ready') 'The Desktop launcher did not produce a valid readiness receipt.'
    } catch {
        $errorFile = Join-Path $evidence 'legacy-updater-ready.error'
        $desktopError = if (Test-Path -LiteralPath $errorFile -PathType Leaf) {
            (Get-Content -LiteralPath $errorFile -Raw).Trim()
        } else {
            'the Desktop left no error marker'
        }
        throw "$($_.Exception.Message) Desktop diagnostic: $desktopError"
    } finally {
        # The executable is under this fixture's unique installation root.
        Get-Process -Name lnwjud -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -ieq $Desktop } | ForEach-Object {
                $fixtureProcess = $_
                if ($fixtureProcess.CloseMainWindow() -and $fixtureProcess.WaitForExit(10000)) { return }
                if (-not $fixtureProcess.HasExited) { $fixtureProcess.Kill(); $fixtureProcess.WaitForExit() }
            }
    }
}

function Build-FixturePackage {
    $containmentArgs = @{}
    if ($ContainmentDirectory) { $containmentArgs.ContainmentDirectory = $ContainmentDirectory }
    & (Join-Path $PSScriptRoot 'build-native-windows-setup.ps1') -RuntimeExe $runtime `
        -OutputDirectory $output -FixtureId $fixtureId -FixtureInstallFolder $install -FixtureScope $InstallScope @containmentArgs @desktopArguments | Out-Null
    Get-Content -LiteralPath (Join-Path $output 'native-windows-setup.json') -Raw | ConvertFrom-Json
}

function Verify-InstalledPayload($Package, [string] $Release) {
    foreach ($file in $Package.installedExecutables) {
        Require ((Get-FileHash -LiteralPath (Join-Path $Release $file.path) -Algorithm SHA256).Hash -ieq $file.sha256) "Wrong digest for $($file.path)"
    }
    if ($DesktopDirectory) {
        $manifest = Join-Path $Release 'desktop-manifest.json'
        Require ((Get-FileHash -LiteralPath $manifest -Algorithm SHA256).Hash -ieq $Package.desktopManifestSha256) 'The installed native manifest changed.'
        $build = Get-Content -LiteralPath (Join-Path $Release 'desktop/lnwjud-build.json') -Raw | ConvertFrom-Json
        Require ($build.host -ceq 'tauri' -and $build.rendererSha256 -ceq $Package.desktopBuild.rendererSha256) 'The installed desktop build receipt does not match.'
    }
}

function New-SupersededReleaseFixture([string] $Release, [string] $ReleaseId) {
    $slot = Join-Path (Split-Path -Parent $Release) $ReleaseId
    New-Item -ItemType Directory -Path $slot | Out-Null
    Copy-Item -LiteralPath (Join-Path $Release 'desktop-manifest.json') -Destination $slot
    Copy-Item -LiteralPath (Join-Path $Release 'desktop') -Destination $slot -Recurse
    Require (Test-Path -LiteralPath (Join-Path $slot 'desktop/lnwjud.exe') -PathType Leaf) 'Missing superseded desktop fixture.'
    Set-Content -LiteralPath (Join-Path $slot 'desktop/local-user-note.txt') -Value 'Keep this note' -Encoding ascii
    return $slot
}

function Assert-SupersededReleaseCleanup([string] $Slot) {
    Require (-not (Test-Path -LiteralPath (Join-Path $Slot 'desktop/lnwjud.exe'))) "Superseded desktop executable survived in $Slot."
    Require (-not (Test-Path -LiteralPath (Join-Path $Slot 'desktop-manifest.json'))) "Superseded manifest survived in $Slot."
    Require ((Get-Content -LiteralPath (Join-Path $Slot 'desktop/local-user-note.txt')) -ceq 'Keep this note') "Cleanup changed a user file in $Slot."
}

function Verify-RunningInstallationGuard([string] $Setup, [switch] $Late) {
    $heldRuntime = Join-Path $install 'lnwjud-mcp-stdio.exe'
    $guardProfile = Join-Path $evidence 'running guard profile'
    $guardToken = Join-Path $evidence 'runtime-guard.token'
    $guardLog = Join-Path $evidence $(if ($Late) { 'runtime-guard-late.stderr' } else { 'runtime-guard.stderr' })
    Copy-Item -LiteralPath $runtime -Destination $heldRuntime
    Set-Content -LiteralPath $guardToken -Value ([guid]::NewGuid().ToString('N') + [guid]::NewGuid().ToString('N')) -Encoding ascii
    $arguments = @(
        '--listen', '127.0.0.1:0',
        '--data-path', ('"' + $guardProfile + '"'),
        '--workspace', ('"' + $project + '"'),
        '--http-token-file', ('"' + $guardToken + '"')
    )
    $activationReady = Join-Path $install 'fixture-activation-ready'
    $activationContinue = Join-Path $install 'fixture-activation-continue'
    $attempt = $null
    $held = $null
    $priorStdio = (Get-FileHash -LiteralPath $stdioLauncher -Algorithm SHA256).Hash
    $prior = $registry.OpenSubKey($uninstallKey)
    $priorVersion = $prior.GetValue('DisplayVersion')
    $prior.Dispose()
    try {
        if ($Late) {
            $attempt = Start-Process -FilePath $Setup -WindowStyle Hidden -ArgumentList '/S /fixture-pause-activation' -PassThru
            $deadline = [DateTimeOffset]::UtcNow.AddSeconds(60)
            do {
                $attempt.Refresh()
                Require (-not $attempt.HasExited) 'Setup exited before the activation barrier.'
                Start-Sleep -Milliseconds 100
            } until ((Test-Path -LiteralPath $activationReady -PathType Leaf) -or [DateTimeOffset]::UtcNow -gt $deadline)
            Require (Test-Path -LiteralPath $activationReady -PathType Leaf) 'Setup did not reach the activation barrier.'
        }
        $held = Start-Process -FilePath $heldRuntime -ArgumentList $arguments -PassThru -WindowStyle Hidden -RedirectStandardError $guardLog
        $deadline = [DateTimeOffset]::UtcNow.AddSeconds(10)
        do {
            $held.Refresh()
            Require (-not $held.HasExited) 'The running installation fixture exited too early.'
            Start-Sleep -Milliseconds 100
            $ready = (-join (Get-Content -LiteralPath $guardLog -ErrorAction SilentlyContinue -Raw)) -match 'lnwjud MCP listening at http://127\.0\.0\.1:\d+/mcp'
        } until ($ready -or [DateTimeOffset]::UtcNow -gt $deadline)
        Require $ready 'The running installation fixture did not reach readiness.'
        if ($Late) {
            Set-Content -LiteralPath $activationContinue -Value 'continue' -Encoding ascii
            Require ($attempt.WaitForExit(30000)) 'Setup did not exit after the activation barrier.'
        } else {
            $attempt = Start-Process -FilePath $Setup -WindowStyle Hidden -ArgumentList '/S' -Wait -PassThru
        }
        Require ($attempt.ExitCode -eq 5) 'Setup did not defer while an installation-owned MCP process was still running.'
        $held.Refresh()
        Require (-not $held.HasExited) 'Setup stopped the running installation-owned MCP process.'
        if (-not $Late) {
            Require (-not (Test-Path -LiteralPath (Join-Path $install 'native/releases'))) 'A blocked Setup started activating a release.'
        }
        Require ((Get-FileHash -LiteralPath $stdioLauncher -Algorithm SHA256).Hash -eq $priorStdio) 'A blocked Setup replaced the MCP launcher.'
        $restored = $registry.OpenSubKey($uninstallKey)
        try { Require ($restored.GetValue('DisplayVersion') -ceq $priorVersion) 'A blocked Setup changed the registered version.' }
        finally { $restored.Dispose() }
    } finally {
        if ($attempt) {
            $attempt.Refresh()
            if (-not $attempt.HasExited) {
                Stop-Process -InputObject $attempt
                $null = $attempt.WaitForExit(4000)
            }
            $attempt.Dispose()
        }
        if ($held) {
            $held.Refresh()
            if (-not $held.HasExited) {
                Stop-Process -InputObject $held
                $null = $held.WaitForExit(4000)
            }
            $held.Dispose()
        }
        Remove-Item -LiteralPath $activationReady,$activationContinue -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $heldRuntime -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $guardToken -ErrorAction SilentlyContinue
    }
}

function Run-DesktopUntil([string] $Executable, [string[]] $Arguments, [string] $Marker) {
    $launched = Start-Process -FilePath $Executable -ArgumentList $Arguments -WindowStyle Hidden -PassThru
    try {
        $deadline = [DateTimeOffset]::UtcNow.AddSeconds(15)
        do {
            $launched.Refresh()
            Require (-not $launched.HasExited) 'The installed Desktop exited during first launch.'
            Start-Sleep -Milliseconds 120
        } until ((Test-Path -LiteralPath $Marker -PathType Leaf) -or [DateTimeOffset]::UtcNow -gt $deadline)
        Require (Test-Path -LiteralPath $Marker -PathType Leaf) 'The Desktop launcher did not initialize the profile.'
    } finally {
        $launched.Refresh()
        if (-not $launched.HasExited) {
            $null = $launched.CloseMainWindow()
            if (-not $launched.WaitForExit(4000)) {
                Stop-Process -InputObject $launched
                $null = $launched.WaitForExit(4000)
            }
        }
        $launched.Dispose()
    }
}

try {
    if ($CleanInstall) {
        $package = Build-FixturePackage
        Run-Installer $package.setup
        Require ((Get-Content -LiteralPath (Join-Path $install 'native/setup-last.log') -Raw) -match 'Activation completed:') 'Successful activation was not logged.'
        $release = Join-Path $install "native/releases/$($package.releaseId)"
        $installedRuntime = Join-Path $release 'lnwjud-runtime.exe'
        $installedDesktop = Join-Path $release $desktopEntry
        Verify-InstalledPayload $package $release
        $shell = New-Object -ComObject WScript.Shell
        Require (Test-Path -LiteralPath $desktopShortcut -PathType Leaf) 'Fresh install omitted the default Desktop shortcut.'
        Require (Test-Path -LiteralPath $shortcut -PathType Leaf) 'Fresh install omitted the default Start Menu shortcut.'
        foreach ($path in @($desktopShortcut, $shortcut)) {
            $link = $shell.CreateShortcut($path)
            Require ($link.TargetPath -ieq $installedDesktop) "Fresh shortcut targets the wrong executable: $path"
            Require ($link.WorkingDirectory -ieq $release) "Fresh shortcut has the wrong working directory: $path"
        }
        $selected = $registry.OpenSubKey($uninstallKey)
        Require ($selected.GetValue('CreateDesktopShortcut') -ceq '1') 'Desktop shortcut preference was not registered.'
        Require ($selected.GetValue('CreateStartMenuShortcut') -ceq '1') 'Start Menu shortcut preference was not registered.'
        $selected.Dispose()
        $receiptScope = Get-Content -LiteralPath (Join-Path $install 'native/rollback.ini') -Raw
        $expectedScope = if ($InstallScope -eq 'AllUsers') { 'all' } else { 'user' }
        Require ($receiptScope -match "(?m)^Scope=$expectedScope\s*$") 'Setup saved the wrong installation scope.'

        # The same installer must preserve an explicit opt-out on later silent
        # updates, even when an earlier interrupted attempt left staging links.
        if ($DesktopDirectory) {
            $upgradeSlot = New-SupersededReleaseFixture $release '6.0.6-111111111111-222222222222'
        }
        Run-Installer $package.setup '/S /desktopshortcut=0 /startmenushortcut=0'
        if ($DesktopDirectory) { Assert-SupersededReleaseCleanup $upgradeSlot }
        Require (-not (Test-Path -LiteralPath $desktopShortcut)) 'Desktop opt-out did not remove its installed shortcut.'
        Require (-not (Test-Path -LiteralPath $shortcut)) 'Start Menu opt-out did not remove its installed shortcut.'
        Set-Content -LiteralPath (Join-Path $desktopFolder 'lnwjud-native-pending.lnk') -Value 'stale Setup staging link' -Encoding ascii
        Set-Content -LiteralPath (Join-Path $programs 'lnwjud-native-pending.lnk') -Value 'stale Setup staging link' -Encoding ascii
        Run-Installer $package.setup
        Require (-not (Test-Path -LiteralPath $desktopShortcut)) 'A silent update forgot the Desktop opt-out.'
        Require (-not (Test-Path -LiteralPath $shortcut)) 'A silent update forgot the Start Menu opt-out.'
        Require (-not (Test-Path -LiteralPath (Join-Path $desktopFolder 'lnwjud-native-pending.lnk'))) 'Setup left an old Desktop staging link.'

        # Failure after activation must restore both absent shortcuts and the
        # previous intent, not silently turn a failed repair into an opt-in.
        $failed = Start-Process -FilePath $package.setup -WindowStyle Hidden -ArgumentList '/S /desktopshortcut=1 /startmenushortcut=1 /fixture-fail-activation' -Wait -PassThru
        Require ($failed.ExitCode -eq 5) "Injected shortcut activation failure returned $($failed.ExitCode)."
        Require (-not (Test-Path -LiteralPath $desktopShortcut)) 'Failed repair retained a new Desktop shortcut.'
        Require (-not (Test-Path -LiteralPath $shortcut)) 'Failed repair retained a new Start Menu shortcut.'
        $selected = $registry.OpenSubKey($uninstallKey)
        Require ($selected.GetValue('CreateDesktopShortcut') -ceq '0') 'Failed repair changed the Desktop preference.'
        Require ($selected.GetValue('CreateStartMenuShortcut') -ceq '0') 'Failed repair changed the Start Menu preference.'
        $selected.Dispose()

        Run-Installer $package.setup '/S /desktopshortcut=1 /startmenushortcut=1'
        Remove-Item -LiteralPath $desktopShortcut
        Run-Installer $package.setup
        Require ($shell.CreateShortcut($desktopShortcut).TargetPath -ieq $installedDesktop) 'Reinstall did not repair the missing Desktop shortcut.'
        Require ($shell.CreateShortcut($shortcut).TargetPath -ieq $installedDesktop) 'Reinstall did not preserve the Start Menu shortcut.'
        $fresh = Join-Path $evidence 'fresh user profile'
        Require (Test-Path -LiteralPath $stdioLauncher -PathType Leaf) 'The clean installer omitted the stable MCP launcher.'
        Require ((Get-ChildItem -LiteralPath $release -File -Filter '*.exe').Count -eq $package.installedExecutables.Where({ $_.path -notmatch '/' }).Count) 'Setup included unexpected executable files.'
        Require ((Get-Item -LiteralPath $package.setup).VersionInfo.ProductVersion -ceq $package.version) 'Setup version metadata does not match.'
        if ($ExerciseDesktop) {
            if ($DesktopDirectory) {
                $ready = Join-Path $evidence 'clean-desktop-ready'
                $arguments = @('--data-path', ('"' + $fresh + '"'), '--ready-file', ('"' + $ready + '"'))
                Run-DesktopUntil $installedDesktop $arguments $ready
                Require ((Get-Content -LiteralPath $ready -Raw).Trim() -ceq 'ready') 'The original renderer did not report readiness.'
            } else {
                $arguments = @('--runtime', ('"' + $installedRuntime + '"'), '--data-path', ('"' + $fresh + '"'))
                Run-DesktopUntil $installedDesktop $arguments (Join-Path $fresh 'lnwjud.sqlite')
            }
        }
        $env:LNWJUD_SETUP_TEST_EXE = $installedRuntime
        $env:LNWJUD_SETUP_TEST_PROFILE = $fresh
        $snapshot = @'
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
const result = spawnSync(process.env.LNWJUD_SETUP_TEST_EXE,
  ['--desktop-ipc', '--data-path', process.env.LNWJUD_SETUP_TEST_PROFILE], {
  input: JSON.stringify({ command: 'snapshot', requestId: 1 }) + '\n',
  windowsHide: true, encoding: 'utf8', timeout: 15000,
});
assert.equal(result.status, 0, result.stderr);
process.stdout.write(result.stdout);
'@ | node --input-type=module | ConvertFrom-Json
        Require ($LASTEXITCODE -eq 0 -and $snapshot.value.version -ceq $package.version) 'The clean runtime version does not match.'
        Require ($snapshot.value.workspaces.Count -eq 0) 'A clean launch imported a workspace without selecting a profile.'
        Require (@($snapshot.value.optionalProviders | Where-Object enabled).Count -eq 0) 'Fresh setup enabled an optional provider.'
        if ($DesktopDirectory) {
            $uninstallSlot = New-SupersededReleaseFixture $release '6.0.7-333333333333-444444444444'
            $lock = [IO.File]::OpenRead((Join-Path $uninstallSlot 'desktop/lnwjud.exe'))
            try {
                Run-Uninstaller -ExpectedExitCode 5
                Verify-InstalledPayload $package $release
                Require (Test-Path -LiteralPath (Join-Path $uninstallSlot 'desktop-manifest.json') -PathType Leaf) 'Blocked uninstall lost the inventory required for retry.'
                Require (Test-Path -LiteralPath $stdioLauncher) 'Blocked uninstall removed the active MCP launcher.'
                $registered = $registry.OpenSubKey($uninstallKey)
                Require ($null -ne $registered) 'Blocked uninstall removed the Windows registration.'
                $registered.Dispose()
            } finally {
                $lock.Dispose()
            }
        }
        Run-Uninstaller
        if ($DesktopDirectory) {
            Assert-SupersededReleaseCleanup $upgradeSlot
            Assert-SupersededReleaseCleanup $uninstallSlot
        }
        $staleRegistration = $registry.OpenSubKey($uninstallKey)
        Require ($null -eq $staleRegistration) 'Clean uninstall left a Windows registration.'
        Require (-not (Test-Path -LiteralPath $stdioLauncher)) 'Clean uninstall left the MCP launcher.'
        Require (-not (Test-Path -LiteralPath $desktopShortcut)) 'Clean uninstall left the Desktop shortcut.'
        Require (-not (Test-Path -LiteralPath $shortcut)) 'Clean uninstall left the Start Menu shortcut.'
        Require (Test-Path -LiteralPath (Join-Path $fresh 'lnwjud.sqlite')) 'Clean uninstall deleted the user profile.'
        # A fresh install opting out must not remove a same-named shortcut
        # that existed independently of this installation.
        New-Item -ItemType Directory -Path $desktopFolder,$programs -Force | Out-Null
        $externalHashes = @{}
        foreach ($path in @($desktopShortcut, $shortcut)) {
            $external = $shell.CreateShortcut($path)
            $external.TargetPath = Join-Path $env:SystemRoot 'System32/notepad.exe'
            $external.Arguments = 'unrelated shortcut fixture'
            $external.Save()
            $externalHashes[$path] = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
        }
        Run-Installer $package.setup '/S /desktopshortcut=0 /startmenushortcut=0'
        foreach ($path in @($desktopShortcut, $shortcut)) {
            Require ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -eq $externalHashes[$path]) 'Fresh opt-out changed a pre-existing shortcut.'
        }
        Run-Uninstaller
        foreach ($path in @($desktopShortcut, $shortcut)) {
            Require ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -eq $externalHashes[$path]) 'Opt-out uninstall changed a pre-existing shortcut.'
        }
        $verifiedJson = [ordered]@{
            fixture = $evidence
            releaseId = $package.releaseId
            sizeBytes = $package.sizeBytes
            setupSha256 = $package.setupSha256
            desktopSha256 = $package.desktopBuild.desktopSha256
            runtimeSha256 = ($package.installedExecutables | Where-Object { $_.path -ceq 'lnwjud-runtime.exe' } | Select-Object -First 1).sha256
            desktopManifestSha256 = $package.desktopManifestSha256
            cleanInstall = $true
            installScope = $InstallScope
            defaultShortcutsCreated = $true
            shortcutOptOutPreserved = $true
            shortcutRepairVerified = $true
            shortcutRollbackVerified = $true
            separateUserProfile = $true
            optionalProvidersOff = $true
            cleanUninstall = $true
            exercisedDesktopFirstLaunch = [bool]$ExerciseDesktop
        } | ConvertTo-Json
        [IO.File]::WriteAllText((Join-Path $evidence 'verified.json'), "$verifiedJson`n", (New-Object Text.UTF8Encoding($false)))
        if ($ReceiptFile) {
            $receiptParent = Split-Path -Parent $ReceiptFile
            if ($receiptParent) { New-Item -ItemType Directory -Path $receiptParent -Force | Out-Null }
            Copy-Item -LiteralPath (Join-Path $evidence 'verified.json') -Destination $ReceiptFile -Force
        }
        Get-Content -LiteralPath (Join-Path $evidence 'verified.json')
        return
    }

    Set-Content -LiteralPath $legacyLauncher -Value 'legacy launcher fixture' -Encoding ascii
    Set-Content -LiteralPath $stdioLauncher -Value '@echo legacy STDIO fixture' -Encoding ascii
    if ($FlatLegacy) {
        New-Item -ItemType Directory -Path (Join-Path $install 'resources') -Force | Out-Null
        Set-Content -LiteralPath (Join-Path $install 'resources/app.asar') -Value 'flat legacy layout fixture' -Encoding ascii
    } else {
        New-Item -ItemType Directory -Path (Join-Path $install 'slots') -Force | Out-Null
    }
    $shell = New-Object -ComObject WScript.Shell
    $link = $shell.CreateShortcut($shortcut)
    $link.TargetPath = $legacyLauncher
    $link.Arguments = '--preserve-legacy-argument'
    $link.Save()
    $desktopLink = $shell.CreateShortcut($desktopShortcut)
    $desktopLink.TargetPath = $legacyLauncher
    $desktopLink.Arguments = '--preserve-desktop-argument'
    $desktopLink.Save()
    $oldLink = (Get-FileHash -LiteralPath $shortcut -Algorithm SHA256).Hash
    $oldDesktopLink = (Get-FileHash -LiteralPath $desktopShortcut -Algorithm SHA256).Hash
    $oldLauncher = (Get-FileHash -LiteralPath $legacyLauncher -Algorithm SHA256).Hash
    $oldStdio = (Get-FileHash -LiteralPath $stdioLauncher -Algorithm SHA256).Hash
    $installed = $registry.CreateSubKey($uninstallKey)
    $installed.SetValue('DisplayName', 'Legacy lnwjud fixture')
    $installed.SetValue('DisplayVersion', $LegacyVersion)
    $installed.SetValue('UninstallString', $legacyUninstall)
    $installed.Dispose()
    if (-not $FlatLegacy) {
        $location = $registry.CreateSubKey($locationKey)
        $location.SetValue('InstallLocation', $install)
        $location.Dispose()
    }

    [Environment]::SetEnvironmentVariable($environmentKey, $evidence, 'Process')
    Push-Location $repository
    try {
        @'
import { realpath } from 'node:fs/promises';
import { join } from 'node:path';
import { openTaggedLegacyProfile } from './scripts/verify-native-legacy-profiles.mjs';
const root = process.env.LNWJUD_SETUP_TEST_ROOT;
const database = await openTaggedLegacyProfile(`v${process.argv[2]}`, join(root, 'legacy profile'), join(root, 'migration-source'));
try {
  const workspace = await realpath(join(root, 'legacy workspace'));
  const id = 'windows-upgrade-workspace';
  database.connection.prepare(`INSERT INTO workspaces
    (id, display_name, root_path, real_root_path, created_at) VALUES (?, ?, ?, ?, ?)`)
    .run(id, 'Upgrade fixture', workspace, workspace, new Date().toISOString());
  const settings = database.connection.prepare('INSERT INTO settings (key, value) VALUES (?, ?)');
  settings.run('selected_workspace_id', id);
  settings.run('active_workspace_ids', JSON.stringify([id]));
  settings.run('ui_locale', 'en');
  settings.run('close_behavior', 'quit');
  settings.run('update_auto_check', 'false');
  settings.run('tunnel_client_path', join(root, 'Manual legacy tools', 'tunnel-client.exe'));
  settings.run('cloudflared_path', join(root, 'Manual legacy tools', 'cloudflared.exe'));
} finally {
  database.close();
}
'@ | node --input-type=module - $LegacyVersion
        Require ($LASTEXITCODE -eq 0) 'Could not create the legacy database fixture.'
    } finally {
        Pop-Location
    }
    $original = (Get-FileHash -LiteralPath $sourceDb -Algorithm SHA256).Hash

    $package = Build-FixturePackage
    if ($ExerciseRunningGuard) {
        Verify-RunningInstallationGuard $package.setup
        Verify-RunningInstallationGuard $package.setup -Late
    }
    $release = Join-Path $install "native/releases/$($package.releaseId)"
    $desktopPath = Join-Path $release $desktopEntry
    if ($ExerciseLegacyUpdater) { Verify-LegacyUpdaterLaunch $package.setup $desktopPath }
    else { Run-Installer $package.setup }
    $installedRuntime = Join-Path $release 'lnwjud-runtime.exe'
    $installedDesktop = (Resolve-Path -LiteralPath $desktopPath).Path
    Verify-InstalledPayload $package $release
    if ($ExerciseLegacyUpdater) {
        $unexpectedLegacy = Start-Process -FilePath $package.setup -WindowStyle Hidden -ArgumentList '--updated /S --force-run' -Wait -PassThru
        Require ($unexpectedLegacy.ExitCode -eq 5) "A legacy updater invocation accepted the already-native install (exit $($unexpectedLegacy.ExitCode))."
    }
    Require ($shell.CreateShortcut($shortcut).TargetPath -ieq $installedDesktop) 'The Start menu did not switch to the native application.'
    Require ($shell.CreateShortcut($desktopShortcut).TargetPath -ieq $installedDesktop) 'The Desktop shortcut did not switch to the native application.'
    Run-Installer $package.setup
    Require ((Get-FileHash -LiteralPath $legacyLauncher -Algorithm SHA256).Hash -eq $oldLauncher) 'Setup changed the legacy launch image.'

    # Exercise the exact silent one-click argument shape on a registered
    # installation with spaces in its path. A mismatched root must fail closed.
    $wrongRoot = Join-Path $evidence 'unrelated install'
    $wrong = Start-Process -FilePath $package.setup -WindowStyle Hidden -ArgumentList "/S /oneclick-update /D=$wrongRoot" -Wait -PassThru
    Require ($wrong.ExitCode -eq 5) "Wrong one-click target returned $($wrong.ExitCode)."
    Require (-not (Test-Path -LiteralPath $wrongRoot)) 'One-click created an unrelated installation.'
    $silent = Start-Process -FilePath $package.setup -WindowStyle Hidden -ArgumentList "/S /oneclick-update /D=$install" -Wait -PassThru
    Require ($silent.ExitCode -eq 0) "One-click silent Setup returned $($silent.ExitCode)."
    Require ((Get-Content -LiteralPath (Join-Path $install 'native/setup-last.log') -Raw) -match 'Activation completed:') 'One-click activation was not logged.'

    # Simulate failure after a native-to-native activation has changed the registration.
    $trackedActivation = @($shortcut, $desktopShortcut, $stdioLauncher, (Join-Path $install 'uninstall-native.exe'))
    $priorHashes = @{}
    foreach ($file in $trackedActivation) {
        $priorHashes[$file] = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash
    }
    $priorRegistration = $registry.OpenSubKey($uninstallKey)
    $priorVersion = $priorRegistration.GetValue('DisplayVersion')
    $priorIcon = $priorRegistration.GetValue('DisplayIcon')
    $priorRegistration.Dispose()
    $failed = Start-Process -FilePath $package.setup -WindowStyle Hidden -ArgumentList '/S /fixture-fail-activation' -Wait -PassThru
    Require ($failed.ExitCode -eq 5) "Injected activation failure returned $($failed.ExitCode)."
    foreach ($file in $trackedActivation) {
        Require ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -eq $priorHashes[$file]) "Failed native upgrade changed $file"
    }
    $restored = $registry.OpenSubKey($uninstallKey)
    Require ($restored.GetValue('DisplayVersion') -ceq $priorVersion -and $restored.GetValue('DisplayIcon') -ceq $priorIcon) 'Failed native upgrade restored the wrong version.'
    $restored.Dispose()
    Require ((Get-Content -LiteralPath (Join-Path $install 'native/setup-last.log') -Raw) -match 'Previous activation restored') 'Failed activation was not logged.'
    Run-Installer $package.setup

    Require ((Get-FileHash -LiteralPath $sourceDb -Algorithm SHA256).Hash -eq $original) 'Setup changed the original database before the application started.'
    if ($ExerciseDesktop) {
        $pointer = Join-Path $nativeRoot 'active-profile.json'
        if ($DesktopDirectory) {
            $ready = Join-Path $evidence 'upgraded-desktop-ready'
            $arguments = @('--data-root', ('"' + $nativeRoot + '"'), '--legacy-profile', ('"' + $legacyProfile + '"'), '--ready-file', ('"' + $ready + '"'))
            Run-DesktopUntil $installedDesktop $arguments $ready
            Require ((Get-Content -LiteralPath $ready -Raw).Trim() -ceq 'ready') 'The original renderer did not report readiness after migration.'
        } else {
            $arguments = @('--native-profile-root', ('"' + $nativeRoot + '"'), '--legacy-profile', ('"' + $legacyProfile + '"'))
            Run-DesktopUntil $installedDesktop $arguments $pointer
        }
        $firstLaunch = Get-Content -LiteralPath $pointer -Raw | ConvertFrom-Json
        Require ($firstLaunch.source -ieq $legacyProfile) 'The Desktop selected a different source profile.'
    }

    $profile = (& $installedRuntime --initialize-desktop-profile --native-profile-root $nativeRoot --legacy-profile-source $legacyProfile) | ConvertFrom-Json
    Require ($LASTEXITCODE -eq 0) 'The installed runtime could not initialize the upgrade profile.'
    $second = (& $installedRuntime --initialize-desktop-profile --native-profile-root $nativeRoot --legacy-profile-source $legacyProfile) | ConvertFrom-Json
    Require ($LASTEXITCODE -eq 0 -and $profile.dataPath -eq $second.dataPath) 'A retry changed the active profile.'
    $receipt = Get-Content -LiteralPath $profile.upgradeReceipt -Raw | ConvertFrom-Json
    Require ((Get-FileHash -LiteralPath $receipt.backupDatabase -Algorithm SHA256).Hash -ieq $receipt.backupSha256) 'The rollback database digest is wrong.'
    $env:LNWJUD_SETUP_TEST_EXE = $installedRuntime
    $env:LNWJUD_SETUP_TEST_PROFILE = $profile.dataPath
    @'
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { join } from 'node:path';
const result = spawnSync(process.env.LNWJUD_SETUP_TEST_EXE, ['--desktop-ipc', '--data-path', process.env.LNWJUD_SETUP_TEST_PROFILE], {
  input: [
    { command: 'snapshot', requestId: 1 },
    { command: 'desktopView', page: 'tools', requestId: 2 },
    { command: 'desktopView', page: 'doctor', requestId: 3 },
  ].map((frame) => JSON.stringify(frame)).join('\n') + '\n',
  windowsHide: true, encoding: 'utf8', timeout: 15000,
});
assert.equal(result.status, 0, result.stderr);
const [{ value }, { value: tools }, { value: doctor }] = result.stdout.trim().split('\n').map(JSON.parse);
assert.equal(value.workspaces[0].displayName, 'Upgrade fixture');
assert.equal(value.locale, 'en');
assert.deepEqual(value.activeWorkspaces, [value.workspaces[0].id]);
assert.deepEqual(value.dependencySettings.tunnel_client, {
  mode: 'manual', path: join(process.env.LNWJUD_SETUP_TEST_ROOT, 'Manual legacy tools', 'tunnel-client.exe'), present: false,
});
assert.ok(tools.rows.some((row) => row.title === 'read_files'));
assert.ok(tools.rows.some((row) => row.title === 'read_many_files'));
assert.ok(!tools.rows.some((row) => row.title.startsWith('workspace_writer_lease_')));
assert.ok(doctor.rows.some((row) => row.title === 'SQLite' && row.status === 'passed'));
'@ | node --input-type=module
    Require ($LASTEXITCODE -eq 0) 'The installed MCP host lost the legacy workspace or Manual path.'

    Require ((Get-Content -LiteralPath $stdioLauncher -Raw).Contains('lnwjud-runtime.exe" --mcp-stdio')) 'The stable MCP launcher did not select the Rust runtime.'
    @'
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { createInterface } from 'node:readline';
import { join } from 'node:path';
const evidence = process.env.LNWJUD_SETUP_TEST_ROOT;
const launcher = join(evidence, 'existing install', 'lnwjud-mcp-stdio.cmd');
const nativeRoot = join(evidence, 'native profile');
const workspace = join(evidence, 'legacy workspace');
const command = `""${launcher}" --native-profile-root "${nativeRoot}" --workspace "${workspace}""`;
const client = spawn(process.env.ComSpec, ['/D', '/S', '/C', command], {
  windowsVerbatimArguments: true, windowsHide: true,
  env: { ...process.env, LNWJUD_DATA_PATH: join(evidence, 'legacy profile') },
});
const closed = once(client, 'close');
const timeout = setTimeout(() => client.kill(), 15000);
const responses = createInterface({ input: client.stdout })[Symbol.asyncIterator]();
client.stderr.on('data', (chunk) => process.stderr.write(chunk));
try {
  client.stdin.write(JSON.stringify({
    jsonrpc: '2.0', id: 1, method: 'initialize',
    params: { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'lnwjud-setup-fixture', version: '1' } },
  }) + '\n');
  const initialized = await responses.next();
  assert.equal(initialized.done, false, 'The stable MCP launcher closed during initialization');
  assert.equal(JSON.parse(initialized.value).result.serverInfo.name, 'lnwjud');
  client.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n');
  client.stdin.write('{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}\n');
  const tools = await responses.next();
  assert.equal(tools.done, false);
  assert.ok(JSON.parse(tools.value).result.tools.some((tool) => tool.name === 'workspace_info'));
} finally {
  client.stdin.end();
  assert.deepEqual(await closed, [0, null]);
  clearTimeout(timeout);
}
'@ | node --input-type=module
    Require ($LASTEXITCODE -eq 0) 'The existing MCP launcher did not connect to the migrated profile.'

    $unknownFile = Join-Path (Split-Path -Parent $installedDesktop) 'local-user-note.txt'
    Set-Content -LiteralPath $unknownFile -Value 'Preserve locally added file' -Encoding ascii
    Run-Uninstaller
    $restored = $registry.OpenSubKey($uninstallKey)
    Require ($restored.GetValue('DisplayVersion') -ceq $LegacyVersion) 'Rollback did not restore the legacy registry version.'
    Require ($restored.GetValue('UninstallString') -ceq $legacyUninstall) 'Rollback did not restore the legacy uninstaller.'
    Require ($null -eq $restored.GetValue('InstallLocation')) 'Rollback left a registry value added by the native installer.'
    $restored.Dispose()
    Require ((Get-FileHash -LiteralPath $shortcut -Algorithm SHA256).Hash -eq $oldLink) 'Rollback did not restore the original shortcut.'
    Require ((Get-FileHash -LiteralPath $desktopShortcut -Algorithm SHA256).Hash -eq $oldDesktopLink) 'Rollback did not restore the original Desktop shortcut.'
    Require ((Get-FileHash -LiteralPath $stdioLauncher -Algorithm SHA256).Hash -eq $oldStdio) 'Rollback did not restore the original MCP launcher.'
    Require (-not (Test-Path -LiteralPath $installedDesktop)) 'Rollback left the active native image in place.'
    Require (Test-Path -LiteralPath $unknownFile -PathType Leaf) 'Rollback deleted a file outside the package inventory.'
    Require (Test-Path -LiteralPath $sourceDb -PathType Leaf) 'Rollback removed the original user data.'
    Require ((Get-FileHash -LiteralPath $sourceDb -Algorithm SHA256).Hash -eq $original) 'The original database changed.'
    Require (Test-Path -LiteralPath $profile.dataPath -PathType Container) 'Rollback removed the native user data.'
    $verifiedJson = [ordered]@{
        fixture = $evidence
        releaseId = $package.releaseId
        sizeBytes = $package.sizeBytes
        setupSha256 = $package.setupSha256
        desktopSha256 = $package.desktopBuild.desktopSha256
        runtimeSha256 = ($package.installedExecutables | Where-Object { $_.path -ceq 'lnwjud-runtime.exe' } | Select-Object -First 1).sha256
        desktopManifestSha256 = $package.desktopManifestSha256
        sourceVersion = $LegacyVersion
        sourceLayout = if ($FlatLegacy) { 'flat' } else { 'slots' }
        exactPayloadDigests = $true
        upgradeRetryKeptProfile = $true
        preservedManualPath = $true
        preservedUiLocale = $true
        verifiedNativeToolsAndDoctor = $true
        originalDatabaseSha256 = $original
        preservedShortcutBytes = $true
        preservedDesktopShortcutBytes = $true
        preservedMcpLauncherBytes = $true
        exercisedExistingMcpLauncher = $true
        restoredOriginalRegistry = $true
        exercisedDesktopFirstLaunch = [bool]$ExerciseDesktop
        exercisedLegacyUpdaterRelaunch = [bool]$ExerciseLegacyUpdater
        deferredWhileOwnedMcpWasRunning = [bool]$ExerciseRunningGuard
        deferredWhenOwnedMcpStartedDuringActivation = [bool]$ExerciseRunningGuard
    } | ConvertTo-Json
    [IO.File]::WriteAllText((Join-Path $evidence 'verified.json'), "$verifiedJson`n", (New-Object Text.UTF8Encoding($false)))
    if ($ReceiptFile) {
        $receiptParent = Split-Path -Parent $ReceiptFile
        if ($receiptParent) { New-Item -ItemType Directory -Path $receiptParent -Force | Out-Null }
        Copy-Item -LiteralPath (Join-Path $evidence 'verified.json') -Destination $ReceiptFile -Force
    }
    Get-Content -LiteralPath (Join-Path $evidence 'verified.json')
} finally {
    $registry.DeleteSubKeyTree($uninstallKey, $false)
    $registry.DeleteSubKeyTree($locationKey, $false)
    $registry.Dispose()
    [Environment]::SetEnvironmentVariable($environmentKey, $null, 'Process')
    Remove-Item -LiteralPath Env:LNWJUD_SETUP_TEST_EXE,Env:LNWJUD_SETUP_TEST_PROFILE -ErrorAction SilentlyContinue
}
