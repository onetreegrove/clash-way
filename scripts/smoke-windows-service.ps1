$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted') { throw 'Requires a GitHub-hosted runner' }
if (Get-Service ClashWayTun -ErrorAction SilentlyContinue) { throw 'Unexpected existing service' }
$path = Join-Path $env:RUNNER_TEMP 'Clash Way Service Smoke'
New-Item -ItemType Directory -Path $path | Out-Null
$helper = Join-Path $path 'ClashWayTun.exe'
Copy-Item "$PSScriptRoot/../src-tauri/bin/ClashWayTun.exe" $helper
Copy-Item "$PSScriptRoot/../src-tauri/bin/mihomo-x86_64-pc-windows-msvc.exe" "$path/mihomo.exe"
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
& $helper install $sid
if ($LASTEXITCODE -ne 0) { throw 'Service installation failed' }
try {
    $env:CW_TEST_SERVICE = '1'
    cargo test --locked --manifest-path src-tauri/Cargo.toml windows_tun_roundtrip -- --ignored --test-threads=1
    if ($LASTEXITCODE -ne 0) { throw 'Service lifecycle test failed' }
} finally {
    if (Test-Path "$env:ProgramFiles/Clash Way TUN/startup-error.txt") {
        Get-Content "$env:ProgramFiles/Clash Way TUN/startup-error.txt"
    }
    & $helper remove $sid
    if ($LASTEXITCODE -ne 0) { throw 'Service removal failed' }
}
if ((Get-Service ClashWayTun -ErrorAction SilentlyContinue) -or (Test-Path "$env:ProgramFiles/Clash Way TUN")) {
    throw 'Service installation left behind'
}
