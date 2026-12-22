# Windows x64, including CPUs without AVX. Check both the distribution and
# the exact executable that Tauri will copy alongside the desktop app.
$ErrorActionPreference = 'Stop'
$version = '1.18.9'
$asset = 'mihomo-windows-amd64-compatible'
$zipHash = '30369f99d8ccc1e5b1fbb79e4c993cd9fc879be9b56d1ca908327b8e675d0b00'
$exeHash = '2e50c1c4600730af9b6c6b580e9c549b3a112b110a53a8c23be0436b6eac04f7'
$bin = Join-Path $PSScriptRoot '../src-tauri/bin'
$target = Join-Path $bin 'mihomo-x86_64-pc-windows-msvc.exe'
if ((Test-Path -LiteralPath $target -PathType Leaf) -and (Get-FileHash -LiteralPath $target).Hash -eq $exeHash) {
    Write-Output "Verified $target"
    return
}
$temp = New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString()))
try {
    $zip = Join-Path $temp.FullName 'mihomo.zip'
    $url = "https://github.com/MetaCubeX/mihomo/releases/download/v$version/$asset-v$version.zip"
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $zip
    if ((Get-FileHash -LiteralPath $zip).Hash -ne $zipHash) { throw 'Mihomo ZIP SHA-256 mismatch' }
    Expand-Archive -LiteralPath $zip -DestinationPath $temp.FullName
    $exe = Join-Path $temp.FullName "$asset.exe"
    if ((Get-FileHash -LiteralPath $exe).Hash -ne $exeHash) { throw 'Mihomo EXE SHA-256 mismatch' }
    New-Item -ItemType Directory -Path $bin -Force | Out-Null
    Copy-Item -LiteralPath $exe -Destination $target -Force
    Write-Output "Installed $target"
} finally {
    Remove-Item -LiteralPath $temp.FullName -Recurse -Force
}
