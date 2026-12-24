# Run on a Windows CI runner after the NSIS build. Never publish the fixture key.
param([switch]$Distribute)
$ErrorActionPreference = 'Stop'
$version = (Get-Content src-tauri/tauri.conf.json -Raw | ConvertFrom-Json).version
if ($version -cnotmatch '^\d+\.\d+\.\d+(-rc\.[1-9]\d*)?$') { throw 'Expected a stable or RC update version' }
$setup = @(Get-ChildItem 'src-tauri/target/release/bundle/nsis/*-setup.exe')
if ($setup.Count -ne 1) { throw 'Expected one NSIS installer' }
$out = (New-Item -ItemType Directory -Path "$env:RUNNER_TEMP/windows-update").FullName
$fixture = (New-Item -ItemType Directory -Path "$env:RUNNER_TEMP/update-check").FullName
$name = "clash-way-$version-windows-x86_64-setup.exe"
Copy-Item $setup[0].FullName "$out/$name"
if ($Distribute) {
    if ($env:GITHUB_REF -cne "refs/tags/v$version" -or !$env:CLASH_WAY_UPDATER_PUBKEY -or !$env:TAURI_SIGNING_PRIVATE_KEY) {
        throw 'Release tag mismatch or missing update key'
    }
    $public = $env:CLASH_WAY_UPDATER_PUBKEY
    pnpm tauri signer sign "$out/$name" | Out-Null
} else {
    $testKey = Join-Path $env:RUNNER_TEMP 'ephemeral.key'
    pnpm tauri signer generate -w $testKey -p ci-test | Out-Null
    if ($LASTEXITCODE) { throw 'Cannot generate update test key' }
    $public = Get-Content "$testKey.pub" -Raw
    pnpm tauri signer sign -f $testKey -p ci-test "$out/$name" | Out-Null
}
if ($LASTEXITCODE) { throw 'Cannot sign Windows update' }
$env:TAURI_SIGNING_PRIVATE_KEY = $null
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = $null
$metadata = @{
    version = $version
    platforms = @{
        'windows-x86_64' = @{
            url = "https://github.com/onetreegrove/clash-way/releases/download/v$version/$name"
            signature = (Get-Content "$out/$name.sig" -Raw).Trim()
        }
    }
} | ConvertTo-Json -Depth 4
Set-Content "$out/latest-windows.json" $metadata -Encoding utf8NoBOM
Set-Content "$out/update.pub" $public.Trim() -Encoding utf8NoBOM
$env:CW_UPDATE_FIXTURE = $out
$build = cargo test --locked --manifest-path src-tauri/Cargo.toml --lib --no-run --message-format=json
if ($LASTEXITCODE) { throw 'Could not build the updater test' }
$test = $build | ConvertFrom-Json | Where-Object { $_.target.name -eq 'app_lib' -and $_.executable }
if (!$test.executable) { throw 'Missing Rust test executable' }
& $test.executable --exact windows::update::tests::signed_windows_update --ignored --nocapture
if ($LASTEXITCODE) { throw 'Signed Windows update check failed' }
Move-Item "$out/update.pub" $fixture
Copy-Item "$out/latest-windows.json" $fixture
Copy-Item $test.executable "$fixture/check-update.exe"
$checksums = (Get-ChildItem $out -File) | ForEach-Object {
    '{0}  {1}' -f (Get-FileHash $_.FullName).Hash.ToLowerInvariant(), $_.Name
}
# Keep newline characters out of filenames read by macOS shasum.
[IO.File]::WriteAllText("$out/SHA256SUMS-windows", ($checksums -join "`n") + "`n", [Text.Encoding]::ASCII)
