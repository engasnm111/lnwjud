[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $RuntimeExe,
    [Parameter(Mandatory)][string] $DesktopDirectory,
    [Parameter(Mandatory)][string] $EvidenceDirectory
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
    & (Join-Path $PSScriptRoot 'build-native-windows-setup.ps1') -RuntimeExe $RuntimeExe -DesktopDirectory $DesktopDirectory -OutputDirectory $fixture -LocalDevelopment -PortableOnly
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
    $launcher = Get-Content -LiteralPath (Join-Path $root 'lnwjud-mcp-stdio.cmd') -Raw
    if (-not $launcher.Contains('set "LNWJUD_DATA_PATH=%~dp0data"')) { throw 'Portable STDIO launcher does not select the local profile.' }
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
    Invoke-Portable $exe -ExtractOnly -ExpectSuccess $false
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
        mode = 'native-portable-fixture'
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
        releaseParityVerified = $false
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
