[CmdletBinding()]
param(
    [string]$BinaryDirectory,
    [ValidateRange(1, 50)][int]$Runs = 10,
    [ValidateRange(500, 10000)][int]$IdleMilliseconds = 1500
)

$ErrorActionPreference = 'Stop'
$workspace = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$evidence = Join-Path $workspace 'apps/desktop/dist/native-build'
if (-not $BinaryDirectory) { $BinaryDirectory = Join-Path $evidence 'desktop-preview-target/release' }
$binaryRoot = (Resolve-Path -LiteralPath $BinaryDirectory).Path

$runRoot = Join-Path $evidence ('desktop-benchmark-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $runRoot | Out-Null

function Measure-ProcessTree([int]$RootId) {
    $processes = @(Get-CimInstance -ClassName Win32_Process -Property ProcessId, ParentProcessId)
    $ids = [System.Collections.Generic.HashSet[int]]::new()
    $remaining = [System.Collections.Generic.Queue[int]]::new()
    $remaining.Enqueue($RootId)
    while ($remaining.Count) {
        $parentId = $remaining.Dequeue()
        if (-not $ids.Add($parentId)) { continue }
        foreach ($process in $processes) {
            if ($process.ParentProcessId -eq $parentId) { $remaining.Enqueue($process.ProcessId) }
        }
    }

    $live = @(Get-Process -Id @($ids) -ErrorAction SilentlyContinue)
    if (-not ($live.Id -contains $RootId)) { throw "The measured preview process exited unexpectedly." }

    @{
        processCount = $live.Count
        workingSetBytes = ($live | Measure-Object -Property WorkingSet64 -Sum).Sum
        privateBytes = ($live | Measure-Object -Property PrivateMemorySize64 -Sum).Sum
    }
}

function Measure-Preview([string]$Engine, [int]$Iteration) {
    $profile = Join-Path $runRoot "$Engine-$Iteration"
    New-Item -ItemType Directory -Path $profile | Out-Null
    $marker = Join-Path $profile 'ready'
    $exe = Join-Path $binaryRoot "lnwjud-preview-$Engine.exe"
    $configuration = [System.Diagnostics.ProcessStartInfo]::new($exe)
    $configuration.UseShellExecute = $false
    $configuration.WorkingDirectory = $profile
    $configuration.EnvironmentVariables['LNWJUD_PREVIEW_READY'] = $marker
    $configuration.EnvironmentVariables['WEBVIEW2_USER_DATA_FOLDER'] = Join-Path $profile 'webview'
    $clock = [System.Diagnostics.Stopwatch]::StartNew()
    $app = [System.Diagnostics.Process]::Start($configuration)
    try {
        while (-not [System.IO.File]::Exists($marker)) {
            if ($app.HasExited) { throw "$Engine exited with code $($app.ExitCode) before painting." }
            if ($clock.Elapsed.TotalSeconds -ge 20) { throw "$Engine did not report a first frame within 20 seconds." }
            [System.Threading.Thread]::Sleep(5)
        }
        $readyTime = $clock.Elapsed.TotalMilliseconds
        Start-Sleep -Milliseconds $IdleMilliseconds
        $memory = Measure-ProcessTree $app.Id
        [PSCustomObject]@{
            engine = $Engine
            iteration = $Iteration
            firstFrameMilliseconds = [math]::Round($readyTime, 2)
            processCount = $memory.processCount
            privateBytes = $memory.privateBytes
            workingSetBytes = $memory.workingSetBytes
            binaryBytes = (Get-Item -LiteralPath $exe).Length
        }
    } finally {
        if (-not $app.HasExited) {
            $null = $app.CloseMainWindow()
            if (-not $app.WaitForExit(2000)) {
                & taskkill.exe /pid $app.Id /t /f | Out-Null
                if (-not $app.WaitForExit(2000)) { throw "Could not stop the isolated $Engine preview." }
            }
        }
        $app.Dispose()
    }
}

$observations = @(
    for ($round = 1; $round -le $Runs; $round++) {
        $order = if ($round % 2 -eq 1) { @('tauri', 'slint') } else { @('slint', 'tauri') }
        foreach ($engine in $order) {
            Measure-Preview $engine $round
        }
    }
)

$report = [ordered]@{
    windows = (Get-CimInstance Win32_OperatingSystem | Select-Object Caption, Version, OSArchitecture)
    cpu = @(Get-CimInstance Win32_Processor | Select-Object -ExpandProperty Name)
    idleMilliseconds = $IdleMilliseconds
    runsPerEngine = $Runs
    methodology = 'Fresh processes. Unique WebView2 profile per launch. Shared OS file cache. Private bytes and sum of working sets include descendant processes.'
    observations = $observations
}

$reportFile = Join-Path $runRoot 'benchmark.json'
$report | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $reportFile -Encoding utf8
$observations | Group-Object engine | ForEach-Object {
    $ordered = @($_.Group | Sort-Object firstFrameMilliseconds)
    $p95Index = [int][math]::Ceiling($ordered.Count * 0.95) - 1
    [PSCustomObject]@{
        engine = $_.Name
        firstFrameP95Ms = $ordered[$p95Index].firstFrameMilliseconds
        meanPrivateMiB = [math]::Round((($_.Group | Measure-Object -Property privateBytes -Average).Average / 1MB), 2)
        meanWorkingSetMiB = [math]::Round((($_.Group | Measure-Object -Property workingSetBytes -Average).Average / 1MB), 2)
        binaryMiB = [math]::Round($ordered[0].binaryBytes / 1MB, 2)
    }
} | Format-Table -AutoSize
Write-Output $reportFile
