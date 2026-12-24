# Disposable CI workspace only. No signing secrets, service hooks or production
# app data. The production updater rejects the distinct signed lab filenames.
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or !$env:CLASH_WAY_UPDATER_PUBKEY) {
    throw 'Requires a hosted Windows runner and the release public key'
}
$out = (New-Item -ItemType Directory "$env:RUNNER_TEMP/upgrade-pair").FullName
$source = 'src-tauri/src/windows/update.rs'
$config = 'src-tauri/tauri.conf.json'
$windows = 'src-tauri/tauri.windows.conf.json'
$entry = 'src/renderer/src/main.tsx'
$original = @{}
foreach ($file in $source,$config,$windows,$entry) { $original[$file] = Get-Content $file -Raw }
try {
    $lab = $original[$source]
    foreach ($pair in @(
        @('https://github.com/onetreegrove/clash-way/releases','http://127.0.0.1:51438/releases'),
        @('.https_only(true)', '.no_proxy().redirect(reqwest::redirect::Policy::none())'),
        @('clash-way-{}-windows-x86_64-setup.exe','clash-way-lab-{}-windows-x86_64-setup.exe')
    )) {
        if (!$lab.Contains($pair[0])) { throw 'Updater changed. Review the lab build.' }
        $lab = $lab.Replace($pair[0], $pair[1])
    }
    Set-Content $source $lab -Encoding utf8NoBOM
    $nsis = $original[$windows] | ConvertFrom-Json
    $nsis.bundle.windows.nsis.PSObject.Properties.Remove('installerHooks')
    Set-Content $windows ($nsis | ConvertTo-Json -Depth 20) -Encoding utf8NoBOM
    $app = $original[$config] | ConvertFrom-Json
    $app.productName = 'Clash Way Upgrade Lab'
    $app.identifier = 'com.clash-way.upgrade-lab'
    $app | Add-Member -NotePropertyName mainBinaryName -NotePropertyValue 'ClashWayUpgradeLab'
    foreach ($version in '1.9.6','1.9.7') {
        $app.version = $version
        Set-Content $config ($app | ConvertTo-Json -Depth 20) -Encoding utf8NoBOM
        Set-Content $entry $original[$entry] -Encoding utf8NoBOM
        if ($version -eq '1.9.6') {
            # Only the old lab build simulates the two user clicks. No direct IPC.
            Add-Content $entry @'
const upgradeLab = window.setInterval(() => {
  const buttons = Array.from(document.querySelectorAll('button'))
  const confirm = buttons.find(button => button.textContent?.trim() === 'Download, install and restart' || button.textContent?.trim() === '下载、安装并重启')
  if (confirm && document.querySelector('[role="dialog"]')?.textContent?.includes('v1.9.7')) {
    window.clearInterval(upgradeLab)
    confirm.click()
  } else if (!document.querySelector('[role="dialog"]')) {
    buttons.find(button => button.textContent?.trim() === 'v1.9.7')?.click()
  }
}, 500)
window.setTimeout(() => window.clearInterval(upgradeLab), 120000)
'@ -Encoding utf8NoBOM
        }
        pnpm tauri build --bundles nsis --ci
        if ($LASTEXITCODE) { throw "Failed to build $version" }
        $installer = @(Get-ChildItem "src-tauri/target/release/bundle/nsis/Clash Way Upgrade Lab_$($version)_x64-setup.exe")
        if ($installer.Count -ne 1) { throw "Missing $version installer" }
        Copy-Item $installer[0].FullName "$out/clash-way-lab-$version-windows-x86_64-setup.exe"
        Write-Host "$version SHA256 $((Get-FileHash $installer[0].FullName).Hash)"
    }
} finally {
    foreach ($file in $original.Keys) { Set-Content $file $original[$file] -NoNewline -Encoding utf8NoBOM }
}
