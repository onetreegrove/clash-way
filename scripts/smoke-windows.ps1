# Exercise a fresh user profile only on the disposable Windows build runner.
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted') { throw 'Requires a GitHub-hosted runner' }
$release = Join-Path $PSScriptRoot '../src-tauri/target/release'
$installer = @(Get-ChildItem "$release/bundle/nsis/*-setup.exe")
if ($installer.Count -ne 1) { throw 'Expected one NSIS installer' }
$dest = Join-Path $env:RUNNER_TEMP 'Clash Way Smoke'
$install = Start-Process -FilePath $installer[0].FullName -ArgumentList '/S', "/D=$dest" -PassThru -Wait
if ($install.ExitCode -ne 0) { throw "Install failed: $($install.ExitCode)" }
$core = Join-Path $dest 'mihomo.exe'
$expected = (Get-FileHash "$PSScriptRoot/../src-tauri/bin/mihomo-x86_64-pc-windows-msvc.exe").Hash
if ((Get-FileHash -LiteralPath $core).Hash -ne $expected) { throw 'Installed sidecar mismatch' }
# Validate a classical inline provider with the installed binary, including
# elevated runners where /version is intentionally inaccessible without auth.
$fixture = New-Item -ItemType Directory -Path "$env:RUNNER_TEMP/inline-provider"
$candidate = Join-Path $fixture.FullName 'config.yaml'
@'
rule-providers:
  local-test:
    type: inline
    behavior: classical
    payload:
      - DOMAIN,example.test
rules:
  - RULE-SET,local-test,DIRECT
  - MATCH,DIRECT
'@ | Set-Content -LiteralPath $candidate -Encoding ascii
& $core -t -d $fixture.FullName -f $candidate
if ($LASTEXITCODE -ne 0) { throw 'Installed Mihomo rejected the inline provider' }
$helper = Join-Path $dest 'ClashWayTun.exe'
if ((Get-FileHash $helper).Hash -ne (Get-FileHash "$PSScriptRoot/../src-tauri/bin/ClashWayTun.exe").Hash) { throw 'Installed TUN helper mismatch' }
$gui = @(Get-ChildItem -LiteralPath $dest -Filter '*.exe' | Where-Object { $_.Name -notmatch '^(mihomo|uninstall|ClashWayTun)\.exe$' })
if ($gui.Count -ne 1) { throw 'Expected one desktop executable' }
$data = Join-Path $env:APPDATA 'com.clash-way.app'
$runtime = Join-Path $data 'data/runtime/config.yaml'
if (Test-Path -LiteralPath $data) { throw 'Expected a clean application data directory' }
$app = Start-Process -FilePath $gui[0].FullName -PassThru
try {
    for ($i = 0; $i -lt 90; $i++) {
        if ($app.HasExited) { throw 'Clash Way exited during startup' }
        if (Test-Path -LiteralPath $runtime) { break }
        Start-Sleep -Seconds 1
    }
    $yaml = Get-Content -LiteralPath $runtime -Raw
    if ($yaml -notmatch '(?m)^tun:\s*\r?\n\s+enable: false') { throw 'TUN must be disabled' }
    if ($yaml -notmatch '(?m)^external-controller: 127\.0\.0\.1:(\d+)') { throw 'No local controller' }
    $api = "http://127.0.0.1:$($Matches[1])"
    $admin = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    $response = Invoke-WebRequest "$api/version" -NoProxy -TimeoutSec 5 -SkipHttpErrorCheck
    if ($admin) {
        if ($response.StatusCode -ne 401) { throw 'Elevated controller must require authentication' }
        if ($yaml -notmatch '(?m)^mixed-port: 7890\s*$') { throw 'Unexpected mixed port' }
    } else {
        $version = $response.Content | ConvertFrom-Json
        if ($version.version -notmatch '^v?1\.19\.35$') { throw 'Unexpected controller version' }
        $config = Invoke-RestMethod "$api/configs" -NoProxy -TimeoutSec 5
        if ($config.'mixed-port' -ne 7890 -or $config.tun.enable) { throw 'Unexpected active port or TUN state' }
    }
    foreach ($scheme in 'http', 'socks5') {
        # Check the actual TCP peer so a localhost bypass cannot pass the test.
        $reply = @(curl.exe --silent --show-error --max-time 10 --noproxy bypass.invalid --proxy "${scheme}://127.0.0.1:7890" --write-out '\n%{remote_port}-%{http_code}' "$api/version")
        if ($LASTEXITCODE -ne 0 -or $reply[-1] -ne "7890-$($response.StatusCode)") { throw "$scheme proxy did not accept the request" }
        $body = $reply[0..($reply.Count - 2)] -join "`n" | ConvertFrom-Json
        if (($body | ConvertTo-Json -Compress) -ne ($response.Content | ConvertFrom-Json | ConvertTo-Json -Compress)) { throw "$scheme proxy returned the wrong response" }
        Write-Output "Verified $scheme forwarding through port 7890"
    }
    $child = @(Get-Process -Name mihomo | Where-Object { $_.Path -eq $core })
    if ($child.Count -ne 1) { throw 'Expected exactly one installed core process' }
    $null = $child[0].Handle
} finally {
    if (-not $app.HasExited) { $app.Kill(); $app.WaitForExit() }
}
if (-not $child[0].WaitForExit(10000)) { throw 'Orphaned Mihomo process' }

# Exercise the actual installed watcher, including stdin closure on forced exit.
# The Rust proxy tests also check the detailed WinINet flags and rollback paths.
function Get-ProxyPreferences {
    $key = Get-Item 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings'
    [ordered]@{
        manual = [int]$key.GetValue('ProxyEnable')
        server = [string]$key.GetValue('ProxyServer')
        bypass = [string]$key.GetValue('ProxyOverride')
        pac = [string]$key.GetValue('AutoConfigURL')
    }
}
$original = Get-ProxyPreferences | ConvertTo-Json -Compress
$journal = Join-Path $data '.windows-proxy-session.json'
foreach ($mode in 'manual', 'auto') {
    Set-Content -LiteralPath (Join-Path $data 'config/app.yaml') -Value "sysProxy:`n  enable: true`n  mode: $mode"
    $app = Start-Process -FilePath $gui[0].FullName -PassThru
    try {
        $ready = $false
        for ($i = 0; $i -lt 120; $i++) {
            if ($app.HasExited) { throw "Early exit during $mode test" }
            $state = Get-ProxyPreferences
            if (Test-Path -LiteralPath $journal) {
                if ($mode -eq 'manual') {
                    $ready = $state.manual -eq 1 -and $state.server -eq '127.0.0.1:7890'
                } else {
                    $ready = $state.manual -eq 0 -and $state.pac -match '^http://127\.0\.0\.1:\d+/pac$'
                }
            }
            if ($ready) { break }
            Start-Sleep -Milliseconds 250
        }
        if (-not $ready) { throw "Failed to enable $mode proxy" }
    } finally {
        if (-not $app.HasExited) { $app.Kill(); $app.WaitForExit() }
    }
    for ($i = 0; $i -lt 40 -and (Test-Path -LiteralPath $journal); $i++) {
        Start-Sleep -Milliseconds 250
    }
    if ((Test-Path -LiteralPath $journal) -or (Get-ProxyPreferences | ConvertTo-Json -Compress) -cne $original) {
        throw "Proxy settings not restored after forced $mode exit"
    }
}


# A locked component must stop silent replacement before any other file
# changes. The regular passive upgrade below must still work afterwards.
$locked = [IO.File]::Open($gui[0].FullName, 'Open', 'Read', 'Read')
try {
    $blocked = Start-Process -FilePath $installer[0].FullName -ArgumentList '/S', '/UPDATE', "/D=$dest" -PassThru
    if (!$blocked.WaitForExit(30000) -or $blocked.ExitCode -eq 0) {
        throw 'Expected a nonzero installer exit for a locked application'
    }
} finally {
    $locked.Dispose()
}

# Use the installed helper and actual NSIS uninstaller on the disposable host.
& $helper install
if ($LASTEXITCODE -ne 0) { throw 'Installed helper did not register the service' }
$registration = 'HKLM:\SYSTEM\CurrentControlSet\Services\ClashWayTun'
Set-ItemProperty $registration -Name ClashWayProtocol -Value 1
# Exercise the same passive upgrade and restart used by the in-app updater.
# NSIS must recover the original install directory without an explicit /D.
Set-Content -LiteralPath (Join-Path $data 'config/app.yaml') -Value "sysProxy:`n  enable: false`nautoCheckUpdate: false"
$marker = Join-Path $data 'update-preservation.txt'
Set-Content $marker 'preserved'
$upgrade = Start-Process -FilePath $installer[0].FullName -ArgumentList '/P', '/UPDATE', '/R' -PassThru
if (!$upgrade.WaitForExit(90000) -or $upgrade.ExitCode -ne 0) { throw 'Passive upgrade failed or timed out' }
for ($i = 0; $i -lt 60; $i++) {
    $restarted = @(Get-Process -Name $gui[0].BaseName -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $gui[0].FullName })
    if ($restarted.Count -eq 1) { break }
    Start-Sleep -Milliseconds 500
}
if ($restarted.Count -ne 1) { throw 'Upgrade did not restart the application in the original directory' }
try {
    if ((Get-Content $marker) -cne 'preserved') { throw 'Upgrade removed application data' }
    if ((Get-Content (Join-Path $data 'config/app.yaml') -Raw) -notmatch 'autoCheckUpdate:\s*false') { throw 'Upgrade lost the update preference' }
    if ((Get-ItemProperty $registration).ClashWayProtocol -ne 2) { throw 'The installer did not upgrade the TUN service' }
    Write-Output 'Verified passive update, restart, data preservation and TUN service upgrade'
} finally {
    if (!$restarted[0].HasExited) { $restarted[0].Kill(); $restarted[0].WaitForExit() }
}
$uninstall = Start-Process -FilePath "$dest/uninstall.exe" -ArgumentList '/S', "_?=$dest" -PassThru -Wait
if ($uninstall.ExitCode -ne 0 -or (Test-Path $registration) -or (Test-Path "$env:ProgramFiles/Clash Way TUN")) {
    throw 'The NSIS uninstaller left the TUN service installed'
}
