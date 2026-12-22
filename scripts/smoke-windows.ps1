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
$gui = @(Get-ChildItem -LiteralPath $dest -Filter '*.exe' | Where-Object { $_.Name -notmatch '^(mihomo|uninstall)\.exe$' })
if ($gui.Count -ne 1) { throw 'Expected one desktop executable' }
$runtime = Join-Path $env:APPDATA 'com.clash-way.app/data/runtime/config.yaml'
if (Test-Path -LiteralPath $runtime) { throw 'Expected a clean application data directory' }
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
    $version = Invoke-RestMethod "$api/version" -NoProxy -TimeoutSec 5
    if ($version.version -notmatch '1\.18\.9') { throw 'Unexpected controller version' }
    $config = Invoke-RestMethod "$api/configs" -NoProxy -TimeoutSec 5
    if ($config.'mixed-port' -ne 7890 -or $config.tun.enable) { throw 'Unexpected active port or TUN state' }
    foreach ($scheme in 'http', 'socks5') {
        # Check the actual TCP peer so a localhost bypass cannot pass the test.
        $reply = @(curl.exe --silent --show-error --fail --max-time 10 --noproxy bypass.invalid --proxy "${scheme}://127.0.0.1:7890" --write-out '\n%{remote_port}' "$api/version")
        if ($LASTEXITCODE -ne 0 -or $reply[-1] -ne '7890') { throw "$scheme proxy did not accept the request" }
        $body = $reply[0..($reply.Count - 2)] -join "`n" | ConvertFrom-Json
        if ($body.version -ne $version.version) { throw "$scheme proxy returned the wrong response" }
        Write-Output "Verified $scheme forwarding through port 7890"
    }
    $child = @(Get-Process -Name mihomo | Where-Object { $_.Path -eq $core })
    if ($child.Count -ne 1) { throw 'Expected exactly one installed core process' }
    $null = $child[0].Handle
} finally {
    if (-not $app.HasExited) { $app.Kill(); $app.WaitForExit() }
}
if (-not $child[0].WaitForExit(10000)) { throw 'Orphaned Mihomo process' }
