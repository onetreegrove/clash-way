# Use the inbox .NET Framework compiler on Windows 10/11 x64.
$ErrorActionPreference = 'Stop'
$compiler = Join-Path $env:SystemRoot 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$target = Join-Path $PSScriptRoot '../src-tauri/bin/ClashWayTun.exe'
$source = Join-Path $PSScriptRoot '../src-tauri/windows-service/ClashWayTun.cs'
& $compiler /nologo /optimize+ /target:exe /platform:x64 /warnaserror+ /reference:System.ServiceProcess.dll "/out:$target" $source
if ($LASTEXITCODE -ne 0) { throw 'Windows service build failed' }
