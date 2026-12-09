[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $RuntimeExe,
    [Parameter(Mandatory)][string] $DesktopDirectory,
    [Parameter(Mandatory)][string] $EvidenceDirectory,
    [string] $ParityEvidence,
    [string] $ProductionPackageDirectory
)
$ErrorActionPreference = 'Stop'
$repository = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$base = Join-Path $repository 'apps/desktop/dist/native-build'
$fixture = Join-Path $base ('portable-fixture-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $fixture -Force | Out-Null
$desktopProcess = $null

function Invoke-Portable([string] $Exe, [switch] $ExtractOnly, [bool] $ExpectSuccess = $true) {
    $arguments = @{ FilePath = $Exe; PassThru = $true }
    if ($ExtractOnly) { $arguments.ArgumentList = '/extract-only' }
    $process = Start-Process @arguments
    if (-not $process.WaitForExit(120000)) {
        $process.Kill()
        throw 'Portable extractor exceeded its deadline.'
    }
    if (($process.ExitCode -eq 0) -ne $ExpectSuccess) {
        throw "Unexpected portable exit code $($process.ExitCode)"
    }
}

try {
    if ($ParityEvidence) {
        & (Join-Path $PSScriptRoot 'build-native-windows-setup.ps1') -RuntimeExe $RuntimeExe -DesktopDirectory $DesktopDirectory -OutputDirectory $fixture -ParityEvidence $ParityEvidence -PortableOnly
    } else {
        & (Join-Path $PSScriptRoot 'build-native-windows-setup.ps1') -RuntimeExe $RuntimeExe -DesktopDirectory $DesktopDirectory -OutputDirectory $fixture -LocalDevelopment -PortableOnly
    }
    if ($LASTEXITCODE -ne 0) { throw 'Failed to build native Windows Portable package.' }
    $receipt = Get-Content (Join-Path $fixture 'native-windows-portable.json') -Raw | ConvertFrom-Json
    $exe = $receipt.portable
    if ((Get-FileHash -LiteralPath $exe).Hash.ToLowerInvariant() -cne $receipt.portableSha256) { throw 'Portable digest mismatch.' }
    Invoke-Portable $exe -ExtractOnly
    $root = Join-Path $fixture 'lnwjud-portable'
    $slot = Join-Path $root ('native/releases/' + $receipt.releaseId)
    $data = Join-Path $root 'data'
    foreach ($item in $receipt.installedExecutables) {
        $file = Get-Item -LiteralPath (Join-Path $slot $item.path)
        if ($file.Length -ne $item.bytes -or (Get-FileHash -LiteralPath $file.FullName).Hash.ToLowerInvariant() -cne $item.sha256) {
            throw "Portable payload digest mismatch: $($item.path)"
        }
    }
    $launcher = Join-Path $root 'lnwjud-mcp-stdio.cmd'
    $sentinel = Join-Path $data 'fixture-data.txt'
    Set-Content -LiteralPath $sentinel -Value 'preserve portable profile'
    Invoke-Portable $exe -ExtractOnly
    if ((Get-Content -LiteralPath $sentinel) -cne 'preserve portable profile') { throw 'Portable extraction did not preserve user data.' }

    # Use the actual package executable and the isolated profile, with quit on close.
    $runtime = Join-Path $slot 'lnwjud-runtime.exe'
    $desktop = Join-Path $slot 'desktop/lnwjud.exe'
    & node -e "const {spawnSync}=require('node:child_process');const r=spawnSync(process.argv[1],['--desktop-ipc','--data-path',process.argv[2]],{input:JSON.stringify({command:'snapshot',requestId:1})+'\n',encoding:'utf8',windowsHide:true,timeout:30000});if(r.status!==0||!JSON.parse(r.stdout).value){console.error(r.stderr);process.exit(1)}" $runtime $data
    if ($LASTEXITCODE -ne 0) { throw 'Portable profile initialization failed.' }
    & node -e "const {DatabaseSync}=require('node:sqlite');const db=new DatabaseSync(process.argv[1]);db.prepare('INSERT INTO settings (key,value) VALUES (?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value').run('close_behavior','quit');db.close()" (Join-Path $data 'lnwjud.sqlite')
    if ($LASTEXITCODE -ne 0) { throw 'Could not configure isolated portable fixture.' }
    $originalDatabase = (Get-FileHash -LiteralPath (Join-Path $data 'lnwjud.sqlite') -Algorithm SHA256).Hash
    $ready = Join-Path $fixture 'portable-desktop-ready'
    $previousReady = $env:LNWJUD_DESKTOP_READY
    try {
        $env:LNWJUD_DESKTOP_READY = $ready
        Invoke-Portable $exe
    } finally {
        $env:LNWJUD_DESKTOP_READY = $previousReady
    }
    $deadline = (Get-Date).AddSeconds(60)
    do {
        $desktopProcess = Get-Process -Name lnwjud -ErrorAction SilentlyContinue | Where-Object { $_.Path -ieq $desktop } | Select-Object -First 1
        if ($desktopProcess -and $desktopProcess.MainWindowHandle -ne 0 -and (Test-Path -LiteralPath $ready -PathType Leaf)) { break }
        Start-Sleep -Milliseconds 200
    } while ((Get-Date) -lt $deadline)
    if (-not $desktopProcess -or $desktopProcess.MainWindowHandle -eq 0 -or -not (Test-Path -LiteralPath $ready -PathType Leaf)) { throw 'Portable executable did not initialize its own renderer.' }
    if ((Get-Content -LiteralPath $ready -Raw).Trim() -cne 'ready') { throw 'Portable readiness marker is invalid.' }
    $profiles = (Resolve-Path -LiteralPath (Join-Path $root 'profiles')).Path
    $selected = Get-Content -LiteralPath (Join-Path $profiles 'active-profile.json') -Raw | ConvertFrom-Json
    if (-not $selected.dataPath.StartsWith($profiles + '\', [StringComparison]::OrdinalIgnoreCase) -or
        (Get-Content -LiteralPath (Join-Path $selected.dataPath 'fixture-data.txt')) -cne 'preserve portable profile') {
        throw 'Portable did not select a local generation containing its prior user data.'
    }
    if ((Get-FileHash -LiteralPath (Join-Path $data 'lnwjud.sqlite') -Algorithm SHA256).Hash -cne $originalDatabase) {
        throw 'Portable initial migration changed the original user database.'
    }
    # The installed release is immutable, so extracting the same Portable while
    # its Desktop runs is a verified no-op: it must not stop the app or change
    # the selected profile, and it lets a second launch activate the window.
    $activeProfile = Get-Content -LiteralPath (Join-Path $profiles 'active-profile.json') -Raw
    Invoke-Portable $exe -ExtractOnly
    if ((Get-Content -LiteralPath (Join-Path $profiles 'active-profile.json') -Raw) -cne $activeProfile) {
        throw 'Re-extracting the running Portable release changed the selected profile.'
    }
    if ((Get-Content -LiteralPath (Join-Path $selected.dataPath 'fixture-data.txt')) -cne 'preserve portable profile') {
        throw 'Re-extracting the running Portable release changed the selected profile data.'
    }
    $desktopProcess.Refresh()
    if ($desktopProcess.HasExited -or $desktopProcess.MainWindowHandle -eq 0) {
        throw 'Re-extracting the running Portable release stopped its Desktop.'
    }
    # A release that is not installed yet still waits for the application to
    # close, so the extractor must refuse to stage one over a running Desktop.
    $probeRelease = "$($receipt.releaseId)-next"
    $probeSlot = Join-Path $root ('native/releases/' + $probeRelease)
    $probeRuntimeSha = ($receipt.installedExecutables | Where-Object { $_.path -ceq 'lnwjud-runtime.exe' }).sha256
    # Windows PowerShell 5.1 turns a native command's stderr into a terminating
    # error under $ErrorActionPreference, so capture the refusal through
    # Start-Process instead of the pipeline.
    $probeStdout = Join-Path $fixture 'probe-stdout.txt'
    $probeStderr = Join-Path $fixture 'probe-stderr.txt'
    $probeArguments = @(
        '--install-windows-payload', $slot,
        '--install-root', $root,
        '--release-id', $probeRelease,
        '--runtime-sha', $probeRuntimeSha,
        '--desktop-sha', $receipt.desktopManifestSha256
    ) | ForEach-Object { '"{0}"' -f $_ }
    $probeProcess = Start-Process -FilePath $runtime -ArgumentList $probeArguments -PassThru -RedirectStandardOutput $probeStdout -RedirectStandardError $probeStderr
    if (-not $probeProcess.WaitForExit(120000)) {
        $probeProcess.Kill()
        throw 'The Portable running guard exceeded its deadline.'
    }
    if ($probeProcess.ExitCode -eq 0) {
        throw 'A new release was staged while the Portable Desktop was running.'
    }
    $probeOutput = Get-Content -LiteralPath $probeStderr -Raw
    if ($probeOutput -notmatch 'Close the existing lnwjud application') {
        throw "The Portable running guard refused for an unexpected reason: $probeOutput"
    }
    if (Test-Path -LiteralPath $probeSlot) {
        throw 'A refused Portable release left a staged slot behind.'
    }
    $desktopProcess.Refresh()
    # Get-Process does not retain a process handle by default. Open it while
    # the process is still alive so ExitCode is available after it exits.
    $null = $desktopProcess.Handle
    $closeSent = $desktopProcess.CloseMainWindow()
    if (-not $closeSent) { throw 'Could not send a close request to the portable Desktop window.' }
    if (-not $desktopProcess.WaitForExit(30000)) { throw 'Portable Desktop did not exit after close request.' }
    if ($desktopProcess.ExitCode -ne 0) { throw "Portable Desktop exit code: $($desktopProcess.ExitCode)" }
    $desktopProcess = $null
    Invoke-Portable $exe -ExtractOnly

    $project = Join-Path $fixture 'portable workspace'
    New-Item -ItemType Directory -Path $project | Out-Null
    $foreignProfile = Join-Path $fixture 'unrelated profile'
    $verifyStdio = @'
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const { existsSync } = require('node:fs');
const [runtime, profile, project, launcher, unrelated] = process.argv.slice(2);
const options = { encoding: 'utf8', windowsHide: true, timeout: 30000 };
const registered = spawnSync(runtime, ['--desktop-ipc', '--data-path', profile], {
    ...options, input: JSON.stringify({ command: 'addProject', requestId: 1, path: project }) + '\n',
});
assert.equal(registered.status, 0, registered.stderr);
const id = JSON.parse(registered.stdout).value?.id;
assert.ok(id, 'The selected portable profile did not register the isolated project.');
const requests = [
    { id: 1, method: 'initialize', params: { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'portable-profile', version: '1' } } },
    { method: 'notifications/initialized' },
    { id: 2, method: 'tools/call', params: { name: 'workspace_list', arguments: {} } },
];
const input = requests.map(request => JSON.stringify({ jsonrpc: '2.0', ...request })).join('\n') + '\n';
const stdio = spawnSync(process.env.ComSpec, ['/d', '/s', '/c', `""${launcher}""`], {
    ...options, windowsVerbatimArguments: true, input, env: { ...process.env, LNWJUD_DATA_PATH: unrelated },
});
assert.equal(stdio.status, 0, stdio.error?.message ?? stdio.stderr);
const replies = stdio.stdout.trim().split(/\r?\n/).map(line => JSON.parse(line));
const projects = replies.find(reply => reply.id === 2)?.result?.structuredContent?.value;
assert.ok(Array.isArray(projects) && projects.some(item => item.id === id), 'STDIO did not use the same portable profile as Desktop.');
assert.ok(!existsSync(unrelated), 'Portable STDIO tried to open a profile inherited from its environment.');
'@
    $verifyStdio | & node - $runtime $selected.dataPath $project $launcher $foreignProfile
    if ($LASTEXITCODE -ne 0) { throw 'The extracted MCP launcher could not use the selected Portable profile.' }

    # Reject pre-existing unrelated directories, and refuse damaged release bytes.
    $unrelated = Join-Path $fixture 'unrelated'
    New-Item -ItemType Directory -Path (Join-Path $unrelated 'lnwjud-portable') -Force | Out-Null
    $unrelatedExe = Join-Path $unrelated (Split-Path $exe -Leaf)
    Copy-Item -LiteralPath $exe -Destination $unrelatedExe
    $unrelatedMarker = Join-Path $unrelated 'lnwjud-portable/keep.txt'
    Set-Content -LiteralPath $unrelatedMarker -Value 'do not change'
    Invoke-Portable $unrelatedExe -ExtractOnly -ExpectSuccess $false
    if ((Get-Content -LiteralPath $unrelatedMarker) -cne 'do not change') { throw 'An unrelated directory was altered.' }
    [IO.File]::WriteAllBytes($runtime, [byte[]](1,2,3))
    Invoke-Portable $exe -ExtractOnly -ExpectSuccess $false
    if ((Get-Item -LiteralPath $runtime).Length -ne 3) { throw 'A damaged immutable release was overwritten.' }

    New-Item -ItemType Directory -Path $EvidenceDirectory -Force | Out-Null
    if ($ProductionPackageDirectory) {
        if (-not $ParityEvidence) { throw '-ProductionPackageDirectory requires -ParityEvidence.' }
        New-Item -ItemType Directory -Path $ProductionPackageDirectory -Force | Out-Null
        $productionPath = Join-Path $ProductionPackageDirectory ("lnwjud-Portable-$($receipt.version).exe")
        Copy-Item -LiteralPath $exe -Destination $productionPath -Force
        if ((Get-FileHash -LiteralPath $productionPath).Hash.ToLowerInvariant() -cne $receipt.portableSha256) {
            throw 'The copied production Portable digest changed.'
        }
        Copy-Item -LiteralPath (Join-Path $fixture 'native-windows-portable.json') -Destination (Join-Path $EvidenceDirectory 'native-windows-portable.json') -Force
    }
    # Publish only the already-exercised Portable bytes as an explicitly
    # non-production candidate. Do not overwrite an earlier QA artifact.
    $candidateDirectory = Join-Path $EvidenceDirectory 'package-assets'
    New-Item -ItemType Directory -Path $candidateDirectory -Force | Out-Null
    $candidateName = "lnwjud-Portable-$($receipt.version)-candidate.exe"
    $candidatePath = Join-Path $candidateDirectory $candidateName
    if (Test-Path -LiteralPath $candidatePath) { throw 'A candidate Portable artifact already exists.' }
    Copy-Item -LiteralPath $exe -Destination $candidatePath -ErrorAction Stop
    if ((Get-FileHash -LiteralPath $candidatePath).Hash.ToLowerInvariant() -cne $receipt.portableSha256) {
        throw 'The copied candidate Portable digest changed.'
    }
    [ordered]@{
        schemaVersion = 1
        mode = if ($ParityEvidence) { 'native-portable-production' } else { 'native-portable-fixture' }
        sourceCommit = (git rev-parse HEAD)
        artifactSha256 = $receipt.portableSha256
        candidateArtifactName = $candidateName
        releaseId = $receipt.releaseId
        desktopBuild = $receipt.desktopBuild
        extractedVerified = $true
        profilePreserved = $true
        stdioProfileIsolated = $true
        desktopLaunched = $true
        runningGuard = $true
        unrelatedFolderRejected = $true
        tamperedReleaseRejected = $true
        releaseParityVerified = [bool]$ParityEvidence
    } | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $EvidenceDirectory 'windows-portable.json') -Encoding utf8
    Write-Output 'Native Windows portable verified.'
} catch {
    Write-Warning ("Portable verification failed: " + $_.Exception.Message)
    throw
} finally {
    if ($desktopProcess -and -not $desktopProcess.HasExited) {
        $desktopProcess.Kill()
        $desktopProcess.WaitForExit()
    }
    # WebView2 can retain a fixture handle briefly after the parent exits.
    # Never obscure the original assertion failure with cleanup noise.
    for ($attempt = 0; $attempt -lt 10 -and (Test-Path -LiteralPath $fixture); $attempt++) {
        try {
            Remove-Item -LiteralPath $fixture -Recurse -Force -ErrorAction Stop
        } catch {
            if ($attempt -eq 9) { Write-Warning "Fixture cleanup deferred: $fixture" }
            else { Start-Sleep -Milliseconds 500 }
        }
    }
}
