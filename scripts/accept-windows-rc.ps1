# Run only inside a new, disposable standard-user profile. Input directory:
# a trusted baseline and the file verified by published_windows_candidate.
param(
    [Parameter(Mandatory)][string]$TestSid,
    [Parameter(Mandatory)][ValidatePattern('^[0-9a-fA-F]{64}$')][string]$CandidateSha256,
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+-rc\.[1-9]\d*$')][string]$CandidateVersion
)
$ErrorActionPreference = 'Stop'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
if ($identity.User.Value -ne $TestSid -or [Security.Principal.WindowsPrincipal]::new($identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'A separate standard test user is required'
}
$dest = Join-Path $env:LOCALAPPDATA 'Clash Way RC Acceptance'
$data = Join-Path $env:APPDATA 'com.clash-way.app'
$registration = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Clash Way'
foreach ($path in $dest,$data,$registration,'HKLM:\SYSTEM\CurrentControlSet\Services\ClashWayTun') {
    if (Test-Path -LiteralPath $path) { throw "Refusing existing state: $path" }
}
$baseline = Join-Path $PSScriptRoot 'baseline.exe'
$version = $CandidateVersion
$candidate = Join-Path $PSScriptRoot "clash-way-$version-windows-x86_64-setup.exe"
if ((Get-FileHash $baseline).Hash -ne '25A9F04EED6B308BC40D882CD4468C087F70A0F9B859372B342D484537555611' -or
    (Get-FileHash $candidate).Hash -ne $CandidateSha256) { throw 'Unexpected installer digest' }

function Invoke-Setup([string]$Path, [string]$Expected, [switch]$Update) {
    $arguments = @('/S')
    if ($Update) { $arguments += '/UPDATE' }
    $arguments += "/D=$dest"
    $process = Start-Process -FilePath $Path -ArgumentList $arguments -PassThru
    if (!$process.WaitForExit(90000)) { throw "Installer timeout for $Expected" }
    if ($process.ExitCode -ne 0) { throw "Setup $Expected failed with $($process.ExitCode)" }
    $entry = Get-ItemProperty $registration
    if ($entry.DisplayVersion -ne $Expected -or $entry.InstallLocation.Trim('"') -ne $dest) {
        throw "Unexpected installation location or version for $Expected"
    }
    Write-Output "Installed $Expected in the same user directory"
}

function Test-Startup([string]$Expected) {
    $app = Start-Process -FilePath $exe -PassThru
    try {
        for ($i = 0; $i -lt 120; $i++) {
            if ($app.HasExited) { throw "$Expected exited during startup: $($app.ExitCode)" }
            $core = @(Get-Process -Name mihomo -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $sidecar })
            if ($core.Count -eq 1 -and (Test-Path -LiteralPath "$data\data\runtime\config.yaml")) { break }
            Start-Sleep -Milliseconds 250
        }
        if ($core.Count -ne 1 -or $app.HasExited -or $core[0].HasExited -or !(Test-Path "$data\data\runtime\config.yaml")) { throw "Startup failed for $Expected" }
        $null = $core[0].Handle
        $readback = Get-Content $config -Raw
        if (!$readback.Contains('appTheme: dark') -or !$readback.Contains('siderWidth: 272') -or !$readback.Contains('autoCheckUpdate: false')) { throw "Settings lost in $Expected" }
        Write-Output "Started $Expected, preferences intact"
    } finally {
        if (!$app.HasExited) { $app.Kill(); $app.WaitForExit() }
    }
    if (!$core[0].WaitForExit(10000)) { throw 'Application process did not release its child' }
}

try {
    Invoke-Setup $baseline '1.9.6'
    $gui = @(Get-ChildItem $dest -File -Filter '*.exe' | Where-Object { $_.Name -notmatch '^(uninstall|mihomo|ClashWayTun)\.exe$' })
    if ($gui.Count -ne 1) { throw 'Ambiguous application binary' }
    $exe = $gui[0].FullName
    $sidecar = Join-Path $dest 'mihomo.exe'
    $files = @($exe, $sidecar, "$dest\ClashWayTun.exe")
    $hashes = (Get-FileHash -LiteralPath $files).Hash
    $config = Join-Path $data 'config\app.yaml'
    $null = New-Item -ItemType Directory -Path (Split-Path $config) -Force
    Set-Content -LiteralPath $config -Encoding ascii -Value @'
appTheme: dark
siderWidth: 272
autoCheckUpdate: false
sysProxy:
  enable: false
'@
    # Hold the existing executable open without share-write or share-delete.
    # Even if the installer exits successfully, an unchanged GUI is a failed update.
    $lock = [IO.File]::Open($exe, 'Open', 'Read', 'Read')
    try {
        $attempt = Start-Process $candidate -ArgumentList '/S', '/UPDATE', "/D=$dest" -PassThru
        if (!$attempt.WaitForExit(60000)) { throw 'Blocked installer timed out' }
        if (!(Test-Path $exe) -or (Get-FileHash $exe).Hash -ne $hashes[0]) { throw 'Locked executable changed' }
        if ($attempt.ExitCode -eq 0) { throw 'The installer incorrectly reported success for a locked application' }
        if ((Get-ItemProperty $registration).DisplayVersion -ne '1.9.6' -or
            ((Get-FileHash -LiteralPath $files).Hash -join ',') -ne ($hashes -join ',')) {
            throw 'The blocked installer partially replaced the old version'
        }
        Write-Output "Blocked replacement: NSIS exit $($attempt.ExitCode), baseline intact"
    } finally { $lock.Dispose() }
    Test-Startup '1.9.6'

    Invoke-Setup $candidate $version -Update
    if ((Get-FileHash $exe).Hash -eq $hashes[0]) { throw 'Application executable was not replaced' }
    Test-Startup $version

    # Reproduce an incomplete upgrade without executing modified code or
    # touching an existing installation. The real GUI must reject a missing core.
    Move-Item -LiteralPath $sidecar -Destination "$sidecar.held"
    $failed = Start-Process -FilePath $exe -PassThru
    if (!$failed.WaitForExit(30000)) {
        $failed.Kill()
        $failed.WaitForExit()
        throw 'Expected an incomplete installation to fail at startup'
    }
    if (!$failed.ExitCode) { throw 'Incomplete application unexpectedly reported success' }
    Write-Output "Confirmed incomplete upgrade startup failure: $($failed.ExitCode)"
    Remove-Item -LiteralPath "$sidecar.held"
    # The operator recovery procedure uses a previously verified full installer.
    Invoke-Setup $baseline '1.9.6' -Update
    if (((Get-FileHash -LiteralPath $files).Hash -join ',') -ne ($hashes -join ',')) { throw 'Baseline file hashes did not match after rollback' }
    Test-Startup '1.9.6'
    Write-Output 'PASS: baseline GUI, core and TUN helper restored byte-for-byte'
} finally {
    $uninstall = Join-Path $dest 'uninstall.exe'
    if (Test-Path -LiteralPath $uninstall) {
        $remove = Start-Process $uninstall -ArgumentList '/S', "_?=$dest" -PassThru
        if (!$remove.WaitForExit(60000) -or $remove.ExitCode -or (Test-Path $registration)) { throw 'Test uninstall failed' }
    }
}
