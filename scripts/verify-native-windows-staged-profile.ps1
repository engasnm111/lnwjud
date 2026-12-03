param(
    [Parameter(Mandatory)][string] $DesktopDirectory
)

$ErrorActionPreference = 'Stop'

if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted') {
    throw 'The standard-account fixture requires a disposable GitHub-hosted runner.'
}

$testName = 'desktop_profile::update::tests::packaged_desktop_reaches_readiness_without_selecting_its_candidate'
$messages = cargo test --locked --release --manifest-path native/runtime/Cargo.toml --lib --no-run --message-format=json
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
$testBinary = @($messages | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
    $_.reason -eq 'compiler-artifact' -and $_.profile.test -and $_.target.name -eq 'lnwjud_runtime' -and $_.executable
} | Select-Object -ExpandProperty executable)
if ($testBinary.Count -ne 1) { throw 'Could not identify the exact native runtime test executable.' }

$id = [Guid]::NewGuid().ToString('N')
$account = 'lnwjud-' + $id.Substring(0, 10)
$fixture = Join-Path (Resolve-Path -LiteralPath $env:RUNNER_TEMP).ProviderPath "lnwjud-standard-$id"
New-Item -ItemType Directory -Path $fixture | Out-Null
New-Item -ItemType Directory -Path (Join-Path $fixture 'temp') | Out-Null
Copy-Item -LiteralPath (Resolve-Path -LiteralPath $DesktopDirectory).ProviderPath -Destination (Join-Path $fixture 'desktop') -Recurse
Copy-Item -LiteralPath $testBinary[0] -Destination (Join-Path $fixture 'native-test.exe')

$entry = Join-Path $fixture 'run-test.ps1'
@'
param([string] $TestName)
$ErrorActionPreference = 'Stop'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
try {
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'The staged Desktop fixture must run without administrator privileges.'
    }
} finally { $identity.Dispose() }
$env:TEMP = Join-Path $PSScriptRoot 'temp'
$env:TMP = $env:TEMP
$env:LNWJUD_STAGED_PROFILE_TEST_DESKTOP = Join-Path $PSScriptRoot 'desktop/lnwjud.exe'
& (Join-Path $PSScriptRoot 'native-test.exe') $TestName --ignored --exact
exit $LASTEXITCODE
'@ | Set-Content -LiteralPath $entry -Encoding utf8

$user = $null
$child = $null
$stdout = Join-Path $fixture 'stdout.log'
$stderr = Join-Path $fixture 'stderr.log'
try {
    $password = ConvertTo-SecureString -String ('Qa1!' + ([Guid]::NewGuid().ToString('N')) + ([Guid]::NewGuid().ToString('N'))) -AsPlainText -Force
    $user = New-LocalUser -Name $account -Password $password -AccountNeverExpires -Description 'Temporary lnwjud isolated hosted CI test account'
    $sid = $user.SID.Value
    & icacls.exe $fixture /grant ("*{0}:(OI)(CI)RX" -f $sid) | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not grant the fixture account read access to the package and test binary.' }
    & icacls.exe (Join-Path $fixture 'temp') /grant ("*{0}:(OI)(CI)M" -f $sid) | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not grant the fixture account write access to its isolated application data.' }
    $credential = [pscredential]::new(".\$account", $password)
    $child = Start-Process -FilePath (Join-Path $PSHOME 'pwsh.exe') -ArgumentList @(
        '-NoProfile', '-NonInteractive', '-File', ('"' + $entry + '"'), $testName
    ) -WorkingDirectory $fixture -Credential $credential -LoadUserProfile -WindowStyle Hidden -PassThru `
        -RedirectStandardOutput $stdout -RedirectStandardError $stderr
    if (-not $child.WaitForExit(120000)) {
        throw 'The standard-account fixture did not finish within its deadline.'
    }
    if ($child.ExitCode -ne 0) { throw "The standard-account fixture exited with code $($child.ExitCode)." }
} finally {
    if ($child) {
        if (-not $child.HasExited) { $child.Kill($true); $child.WaitForExit() }
        $child.Dispose()
    }
    if ($user) { Remove-LocalUser -SID $user.SID }
    foreach ($log in @($stdout, $stderr)) {
        if (Test-Path -LiteralPath $log -PathType Leaf) { Get-Content -LiteralPath $log }
    }
}
