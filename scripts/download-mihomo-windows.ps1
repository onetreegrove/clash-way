# Windows x64, including CPUs without AVX. Check both the distribution and
# the exact executable that Tauri will copy alongside the desktop app.
$ErrorActionPreference = 'Stop'
$version = '1.19.35'
$asset = 'mihomo-windows-amd64-compatible'
$zipHash = 'ef7dd4dfd66a3c0f89325b6a69a946ca0962f5419c2e35df70d64647cde5dc6a'
$exeHash = 'c9fd94ddd922bbf0151d046f3b3db4f4be02da9f8bfc32cf288acde0cd507f27'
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
