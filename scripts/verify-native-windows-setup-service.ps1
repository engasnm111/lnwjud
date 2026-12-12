[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$SetupReceipt,
    [Parameter(Mandatory)][string]$ReceiptFile
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or
    $env:RUNNER_OS -cne 'Windows' -or ![Environment]::Is64BitProcess) {
    throw 'Setup service acceptance requires a disposable GitHub-hosted Windows runner.'
}
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Setup service acceptance requires an elevated runner.'
}

$receipt = Get-Content -LiteralPath $SetupReceipt -Raw | ConvertFrom-Json
$setup = Get-Item -LiteralPath $receipt.setup
if ($receipt.mode -cne 'release' -or $setup.Name -cne "lnwjud-Setup-$($receipt.version).exe" -or
    $setup.Directory.FullName -ne (Get-Item -LiteralPath $SetupReceipt).Directory.FullName -or
    $setup.Length -ne $receipt.sizeBytes -or (Get-FileHash -LiteralPath $setup.FullName).Hash -ne $receipt.setupSha256) {
    throw 'The production Setup does not match its build receipt.'
}
$pin = $receipt.protectedContainment
foreach ($field in 'sha256', 'pinSha256', 'manifestSha256') {
    if ($pin.$field -cnotmatch '^[0-9a-f]{64}$' -or $pin.$field -cne $receipt.desktopBuild.windowsContainment.$field) {
        throw "Invalid Windows service pin $field."
    }
}

$root = Join-Path $env:ProgramFiles 'lnwjud-containment'
$key = 'HKLM:\SOFTWARE\lnwjud\SharedContainment'
$slot = Join-Path $root "resources\native-containment-v6-$($pin.sha256.Substring(0,12))"
$image = Join-Path $slot 'lnwjud-containment.exe'
$command = '"' + $image + '" service'

function Get-ContainmentRegistration {
    Get-CimInstance -ClassName Win32_Service -Filter "Name='LnwjudContainment'"
}

function Assert-NoDesktopRegistration {
    $app = 'c598442a-a91e-53a9-b4b0-5546c99d3bbf'
    foreach ($hive in 'HKCU:', 'HKLM:') {
        foreach ($view in 'SOFTWARE', 'SOFTWARE\WOW6432Node') {
            if ((Test-Path -LiteralPath "$hive\$view\$app") -or
                (Test-Path -LiteralPath "$hive\$view\Microsoft\Windows\CurrentVersion\Uninstall\$app")) {
                throw 'The service-only command must run independently of an application installation.'
            }
        }
    }
}

function Invoke-ServiceSetup([string]$Action, [int]$ExpectedExit = 0) {
    $child = Start-Process -FilePath $setup.FullName -ArgumentList @('/S', $Action) -WindowStyle Hidden -PassThru
    try {
        if (!$child.WaitForExit(180000)) { throw "Timed out waiting for Setup $Action." }
        if ($child.ExitCode -ne $ExpectedExit) {
            throw "Setup $Action returned $($child.ExitCode), expected $ExpectedExit."
        }
    } finally {
        $child.Dispose()
    }
}

function Assert-VerifiedService {
    $service = Get-ContainmentRegistration
    if (!$service -or $service.State -ne 'Running' -or $service.StartName -ne 'LocalSystem' -or
        $service.StartMode -ne 'Auto' -or $service.PathName -ne $command -or
        (Get-ItemPropertyValue -LiteralPath $key -Name InstallRoot) -ne $root) {
        throw 'The shared machine service did not register and start at the expected protected path.'
    }
    if ((Get-Item -LiteralPath $image).Length -ne $pin.sizeBytes) { throw 'Wrong containment executable size.' }
    $files = @{
        'lnwjud-containment.exe' = $pin.sha256
        'lnwjud-containment-pin.node' = $pin.pinSha256
        'manifest.json' = $pin.manifestSha256
    }
    foreach ($file in $files.Keys) {
        if ((Get-FileHash -LiteralPath (Join-Path $slot $file)).Hash -ne $files[$file]) {
            throw "Installed service file did not match its runtime pin $file."
        }
    }
    Assert-NoDesktopRegistration
    return $service.ProcessId
}

Assert-NoDesktopRegistration
if ((Get-ContainmentRegistration) -or (Test-Path -LiteralPath $root) -or (Test-Path -LiteralPath $key)) {
    throw 'Refusing to replace a pre-existing service, directory or ownership record.'
}
try {
    Invoke-ServiceSetup '/install-shared-containment'
    $initialProcess = Assert-VerifiedService
    Invoke-ServiceSetup '/install-shared-containment'
    if ((Assert-VerifiedService) -ne $initialProcess) { throw 'Reinstall restarted an already verified service.' }

    $marker = Join-Path $root "resources\previous-$([guid]::NewGuid()).txt"
    $markerValue = [guid]::NewGuid().ToString()
    New-Item -ItemType File -Path $marker -Value $markerValue | Out-Null
    Invoke-ServiceSetup '/remove-shared-containment' -ExpectedExit 145
    if ((Get-ContainmentRegistration) -or (Get-ItemPropertyValue -LiteralPath $key -Name InstallRoot) -ne $root) {
        throw 'Partial cleanup must leave ownership available for a subsequent installation.'
    }
    Invoke-ServiceSetup '/install-shared-containment'
    $null = Assert-VerifiedService
    if ((Get-Content -Raw -LiteralPath $marker) -cne $markerValue) { throw 'Setup changed an unrelated file.' }
    Remove-Item -LiteralPath $marker
} finally {
    $installed = Get-ContainmentRegistration
    if ($installed -and $installed.PathName -eq $command -and
        (Get-ItemPropertyValue -LiteralPath $key -Name InstallRoot) -eq $root) {
        Invoke-ServiceSetup '/remove-shared-containment'
    }
}
if ((Get-ContainmentRegistration) -or (Test-Path -LiteralPath $root) -or (Test-Path -LiteralPath $key)) {
    throw 'Setup left behind its service or ownership record after removal.'
}
Assert-NoDesktopRegistration
@{
    passed = $true
    setupSha256 = $receipt.setupSha256
    serviceSha256 = $pin.sha256
    verified = @('install', 'running', 'pinned', 'idempotent', 'retained-files', 'removed', 'no-desktop-registration')
} | ConvertTo-Json | Set-Content -LiteralPath $ReceiptFile -Encoding utf8
Write-Host 'Verified shared service install, same-image reinstall and removal using the production Setup.'
