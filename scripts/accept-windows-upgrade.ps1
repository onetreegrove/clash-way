# Run on the Windows test machine, alongside the isolated NSIS pair and its
# signed latest-windows.json. The only installer launched here is the old one.
param(
    [Parameter(Mandatory)][string]$OldSha256,
    [Parameter(Mandatory)][string]$NewSha256
)
$ErrorActionPreference = 'Stop'
if ((Get-Process -Id $PID).SessionId -eq 0) {
    throw 'Run in a signed-in desktop session. NSIS cannot restart the user app from service session 0.'
}
$old = Join-Path $PSScriptRoot 'clash-way-lab-1.9.6-windows-x86_64-setup.exe'
$name = 'clash-way-lab-1.9.7-windows-x86_64-setup.exe'
$new = Join-Path $PSScriptRoot $name
$manifest = Join-Path $PSScriptRoot 'latest-windows.json'
$dest = Join-Path $PSScriptRoot 'Upgrade Lab'
$exe = $null
$data = Join-Path $env:APPDATA 'com.clash-way.upgrade-lab'
$cache = Join-Path $env:LOCALAPPDATA 'com.clash-way.upgrade-lab'
$registration = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Clash Way Upgrade Lab'
foreach ($path in $dest,$data,$cache,$registration) {
    if (Test-Path -LiteralPath $path) { throw "Existing lab state: $path" }
}
if ((Get-FileHash $old).Hash -ne $OldSha256 -or (Get-FileHash $new).Hash -ne $NewSha256) {
    throw 'The installer pair does not match the build'
}
$metadata = Get-Content $manifest -Raw | ConvertFrom-Json
$asset = $metadata.platforms.'windows-x86_64'
if ($metadata.version -ne '1.9.7' -or !$asset.signature -or $asset.url -cne "http://127.0.0.1:51438/releases/download/v1.9.7/$name") {
    throw 'Unexpected upgrade fixture'
}
function Get-LabProcess {
    if ($exe) {
        Get-Process -Name ([IO.Path]::GetFileNameWithoutExtension($exe)) -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe }
    }
}
function Get-LabVersion {
    (Get-ItemProperty -LiteralPath $registration -Name DisplayVersion).DisplayVersion
}
$listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback,51438)
$listener.Start()
try {
    $setup = Start-Process -FilePath $old -ArgumentList '/S', "/D=$dest" -PassThru
    if (!$setup.WaitForExit(90000) -or $setup.ExitCode -ne 0) { throw 'Baseline setup failed' }
    if ((Get-LabVersion) -ne '1.9.6') { throw 'Expected installed baseline 1.9.6' }
    $gui = @(Get-ChildItem $dest -Filter '*.exe' -File | Where-Object { $_.Name -notmatch '^(mihomo|uninstall|ClashWayTun)\.exe$' })
    if ($gui.Count -ne 1) { throw 'Expected one lab executable' }
    $exe = $gui[0].FullName
    $oldHash = (Get-FileHash $exe).Hash
    $cfg = Join-Path $data 'config/app.yaml'
    $null = New-Item -Type Directory -Path (Split-Path $cfg) -Force
    Set-Content $cfg -Encoding ascii -Value @'
language: en-US
appTheme: dark
siderWidth: 272
autoCheckUpdate: true
sysProxy:
  enable: false
'@
    $initial = Start-Process $exe -PassThru
    Write-Output "Installed and started 1.9.6 (PID $($initial.Id))"
    $deadline = [DateTime]::UtcNow.AddSeconds(155)
    $checks = 0
    $downloads = 0
    $rechecked = $false
    while ([DateTime]::UtcNow -lt $deadline) {
        if (!$listener.Pending()) { Start-Sleep -Milliseconds 100; continue }
        $peer = $listener.AcceptTcpClient()
        try {
            $peer.ReceiveTimeout = 5000
            $peer.SendTimeout = 15000
            $stream = $peer.GetStream()
            $reader = [IO.StreamReader]::new($stream,[Text.Encoding]::ASCII)
            $request = $reader.ReadLine()
            while ($reader.ReadLine()) {}
            if ($request -ceq 'GET /releases/latest/download/latest-windows.json HTTP/1.1') {
                $checks++
                $file = $manifest
                $mime = 'application/json'
                $rechecked = $initial.HasExited -and $downloads -eq 1
            } elseif ($request -ceq "GET /releases/download/v1.9.7/$name HTTP/1.1") {
                if ($checks -lt 2 -or $downloads -gt 0) { throw 'Unexpected download sequence' }
                $downloads++
                $file = $new
                $mime = 'application/octet-stream'
            } else { throw 'Unexpected lab request' }
            $payload = [IO.File]::ReadAllBytes($file)
            $header = [Text.Encoding]::ASCII.GetBytes("HTTP/1.1 200 OK`r`nContent-Type: $mime`r`nContent-Length: $($payload.Length)`r`nConnection: close`r`n`r`n")
            $stream.Write($header,0,$header.Length)
            $stream.Write($payload,0,$payload.Length)
            Write-Output "$request -> 200 ($($payload.Length) bytes)"
        } finally { $peer.Dispose() }
        if ($rechecked) { break }
    }
    if (!$rechecked -or !$initial.HasExited -or $initial.ExitCode -ne 0) {
        throw "Could not confirm graceful restart. Checks=$checks downloads=$downloads exited=$($initial.HasExited)"
    }
    $running = @(Get-LabProcess)
    if ($running.Count -ne 1 -or $running[0].Id -eq $initial.Id -or (Get-LabVersion) -ne '1.9.7') {
        throw 'Expected 1.9.7 to restart in place'
    }
    if ((Get-FileHash $exe).Hash -eq $oldHash) { throw 'Executable was not replaced' }
    $preferences = Get-Content $cfg -Raw
    foreach ($setting in 'appTheme: dark','siderWidth: 272','autoCheckUpdate: true') {
        if (!$preferences.Contains($setting)) { throw "Setting lost: $setting" }
    }
    Write-Output "PASS: 1.9.6 -> 1.9.7, PID $($initial.Id) -> $($running[0].Id), executable replaced, preferences preserved, new version rechecked"
} finally {
    $listener.Stop()
    foreach ($process in @(Get-LabProcess)) {
        if (!$process.HasExited) { $process.Kill(); $process.WaitForExit() }
    }
    $uninstaller = Join-Path $dest 'uninstall.exe'
    if (Test-Path -LiteralPath $uninstaller) {
        $uninstall = Start-Process $uninstaller -ArgumentList '/S', "_?=$dest" -PassThru
        if (!$uninstall.WaitForExit(60000) -or $uninstall.ExitCode -ne 0) { throw 'Lab uninstall failed' }
    }
    if (Test-Path -LiteralPath $registration) { throw 'Lab uninstall left a registration' }
    foreach ($path in $dest,$data,$cache) {
        # The WebView2 browser may hold its metrics file briefly after the GUI exits.
        $until = [DateTime]::UtcNow.AddSeconds(20)
        while (Test-Path -LiteralPath $path) {
            try {
                Remove-Item -LiteralPath $path -Recurse -Force -ErrorAction Stop
            } catch {
                if ([DateTime]::UtcNow -ge $until) { throw }
                Start-Sleep -Milliseconds 500
            }
        }
    }
    Write-Output 'Removed isolated installation and lab profiles'
}
