[CmdletBinding()]
param(
    [Parameter(Mandatory)][string] $RuntimeExe,
    [Parameter(Mandatory)][string] $DesktopDirectory,
    [int] $TimeoutSeconds = 1800,
    [string] $ReceiptFile
)

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'The standard-user setup fixture requires Windows.' }
$repository = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runtime = (Resolve-Path -LiteralPath $RuntimeExe).Path
$desktop = (Resolve-Path -LiteralPath $DesktopDirectory).Path

$id = [guid]::NewGuid().ToString('N')
$work = Join-Path ([IO.Path]::GetTempPath()) "lnwjud-standard-setup-$id"
New-Item -ItemType Directory -Path $work | Out-Null
$child = Join-Path $work 'verify.ps1'
$log = Join-Path $work 'output.log'
$receipt = Join-Path $work 'exit.json'
$verifiedReceipt = Join-Path $work 'verified.json'
$pathFile = Join-Path $work 'path.txt'
Set-Content -LiteralPath $pathFile -Value $env:PATH -Encoding utf8

# The restricted token keeps the user SID but drops the Administrators group.
# Make sure the fixture evidence directory is writable through that SID.
$fixtureRoot = Join-Path $repository 'apps/desktop/dist/native-build'
New-Item -ItemType Directory -Path $fixtureRoot -Force | Out-Null
& (Join-Path $env:SystemRoot 'System32\icacls.exe') $fixtureRoot /grant ("{0}:(OI)(CI)M" -f $env:USERNAME) | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'Could not grant the standard-user fixture access to its evidence directory.' }

@'
param(
    [string] $Repository,
    [string] $Runtime,
    [string] $Desktop,
    [string] $Log,
    [string] $Receipt,
    [string] $VerifiedReceipt,
    [string] $PathFile
)
$ErrorActionPreference = 'Stop'
$env:PATH = (Get-Content -LiteralPath $PathFile -Raw).Trim() + ';' + $env:PATH
# runas can carry the caller's PowerShell 7 module path into Windows
# PowerShell 5.1. Restore the standard 5.1 module locations so cmdlets such as
# Get-FileHash auto-load.
$env:PSModulePath = @(
    (Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\Modules')
    (Join-Path $env:ProgramFiles 'WindowsPowerShell\Modules')
    (Join-Path $env:USERPROFILE 'Documents\WindowsPowerShell\Modules')
) -join ';'
$code = 0
try {
    & (Join-Path $Repository 'scripts/verify-native-windows-setup.ps1') -RuntimeExe $Runtime `
        -DesktopDirectory $Desktop -FlatLegacy -ExerciseDesktop -ExerciseLegacyUpdater -ReceiptFile $VerifiedReceipt *>> $Log
} catch {
    ($_ | Out-String) | Add-Content -LiteralPath $Log
    $code = 1
}
@{ exitCode = $code } | ConvertTo-Json | Set-Content -LiteralPath $Receipt -Encoding utf8
exit $code
'@ | Set-Content -LiteralPath $child -Encoding utf8

# The GitHub runner is elevated. A restricted basic-user token exercises the
# same non-elevated updater relaunch that a normal interactive user gets.
# /env is not compatible with /trustlevel on every Windows host, so the child
# restores the runner PATH explicitly.
$secondaryLogon = Get-Service -Name seclogon -ErrorAction SilentlyContinue
if ($secondaryLogon -and $secondaryLogon.Status -ne 'Running') {
    Start-Service -Name seclogon
}
$command = 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File ' +
    '"' + $child + '" "' + $repository + '" "' + $runtime + '" "' + $desktop + '" "' + $log + '" "' + $receipt + '" "' + $verifiedReceipt + '" "' + $pathFile + '"'
& (Join-Path $env:SystemRoot 'System32\runas.exe') /trustlevel:0x20000 $command
$launch = $LASTEXITCODE
if ($launch -ne 0) { throw "Could not start the standard-user setup fixture (runas exit $launch)." }

$deadline = [DateTimeOffset]::UtcNow.AddSeconds($TimeoutSeconds)
while (-not (Test-Path -LiteralPath $receipt -PathType Leaf)) {
    if ([DateTimeOffset]::UtcNow -ge $deadline) {
        throw "The standard-user setup fixture did not finish within $TimeoutSeconds seconds."
    }
    Start-Sleep -Milliseconds 250
}
if (Test-Path -LiteralPath $log) { Get-Content -LiteralPath $log }
$result = Get-Content -LiteralPath $receipt -Raw | ConvertFrom-Json
if ($result.exitCode -ne 0) {
    throw "The standard-user setup fixture failed (exit $($result.exitCode))."
}
if ($ReceiptFile) {
    if (-not (Test-Path -LiteralPath $verifiedReceipt -PathType Leaf)) {
        throw 'The standard-user setup fixture did not produce a verification receipt.'
    }
    $receiptParent = Split-Path -Parent $ReceiptFile
    if ($receiptParent) { New-Item -ItemType Directory -Path $receiptParent -Force | Out-Null }
    Copy-Item -LiteralPath $verifiedReceipt -Destination $ReceiptFile -Force
}
