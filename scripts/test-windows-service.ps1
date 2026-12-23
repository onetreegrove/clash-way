# Run in a disposable, isolated directory with no live user profile. The
# service ACL for this test must grant start/stop to Local Service only.
param([switch]$Full, [switch]$Crash)
$ErrorActionPreference='Stop'
$ProgressPreference='SilentlyContinue'
$work=Join-Path $PSScriptRoot 'work'
$log=Join-Path $work 'result.log'
Set-Location $work
Add-Type -AssemblyName System.ServiceProcess
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class TunProbe {
    [DllImport("iphlpapi.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    public static extern uint ConvertInterfaceAliasToLuid(string alias, out ulong luid);
}
'@
function Record-Result([string]$line) { Add-Content -LiteralPath $log -Encoding UTF8 -Value $line }
$core=$null
try {
    $identity=[Security.Principal.WindowsIdentity]::GetCurrent()
    if ($identity.User.Value -ne 'S-1-5-19' -or [Security.Principal.WindowsPrincipal]::new($identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {throw 'Expected a non-admin test token'}
    Record-Result 'Non-administrator confirmed'
    $interface=Get-NetRoute -DestinationPrefix '0.0.0.0/0' | Sort-Object RouteMetric | Select-Object -First 1 -ExpandProperty InterfaceAlias
    if (!$interface -or $interface -eq 'ClashWay') {throw 'No physical interface'}
    $alias=$interface | ConvertTo-Json -Compress
    $config=@"
mode: direct
mixed-port: 31965
external-controller: 127.0.0.1:31964
interface-name: $alias
ipv6: false
log-level: silent
dns:
  enable: true
  listen: 127.0.0.1:31966
  enhanced-mode: fake-ip
  nameserver: [https://doh.pub/dns-query, https://dns.alidns.com/dns-query]
  default-nameserver: [tls://223.5.5.5]
rules:
  - MATCH,DIRECT
"@
    [IO.File]::WriteAllText("$work\config.yaml",$config,[Text.UTF8Encoding]::new($false))
    $env:CLASH_OVERRIDE_SECRET=[guid]::NewGuid().ToString('N')
    $core=Start-Process -FilePath "$PSScriptRoot\mihomo.exe" -ArgumentList '-d .' -WorkingDirectory $work -NoNewWindow -PassThru -RedirectStandardOutput "$work\out.txt" -RedirectStandardError "$work\err.txt"
    $client=New-Object Net.WebClient
    $client.Proxy=$null
    $client.Encoding=[Text.Encoding]::UTF8
    $client.Headers.Add('Authorization','Bearer '+$env:CLASH_OVERRIDE_SECRET)
    $api='http://127.0.0.1:31964'
    for ($i=0;$i -lt 40;$i++) {
        Start-Sleep -Milliseconds 200
        if ($core.HasExited) {throw 'User core quit'}
        try { $null=$client.DownloadString("$api/version"); break } catch { if($i -eq 39){throw} }
    }
    Start-Sleep -Milliseconds 500
    foreach($endpoint in [Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners()){
        if($endpoint.Port -in 31964,31965,31966){ Record-Result "Listener $endpoint" }
    }
    $service=[System.ServiceProcess.ServiceController]::new('ClashWayTun')
    $arguments=@([string]$core.Id,'31965','31966')
    if (!$Full) { $arguments+=@('scoped','system','1400','false','true','192.0.2.0/24') }
    $service.Start([string[]]$arguments)
    $service.WaitForStatus('Running',[TimeSpan]::FromSeconds(12))
    Record-Result 'Service started'
    for($i=0;$i -lt 45;$i++) {
        Start-Sleep -Milliseconds 700
        $service.Refresh()
        if ($service.Status -ne 'Running') {throw 'Service stopped early'}
        $adapter=Get-NetAdapter -Name ClashWay -ErrorAction SilentlyContinue
        if($adapter.Status -eq 'Up'){break}
    }
    $route=Find-NetRoute -RemoteIPAddress '203.0.113.254' | Where-Object {$_.DestinationPrefix}
    if (!$adapter -or $route.InterfaceIndex -ne $adapter.InterfaceIndex) {throw 'Route not acquired'}
    Record-Result "TUN route $($route.DestinationPrefix)"
    if (!$Full) {
        $mtu=(Get-NetIPInterface -InterfaceAlias ClashWay -AddressFamily IPv4).NlMtu
        if ($mtu -ne 1400) {throw "Unexpected TUN MTU $mtu"}
        Record-Result "Configured MTU $mtu"
    }
    $test=Resolve-DnsName 'cw-svc-check.example.org' -Type A -Server 203.0.113.254 -QuickTimeout -DnsOnly -NoHostsFile
    if (!($test | Where-Object {$_.IPAddress -like '198.18.*'})) {throw 'DNS was not intercepted'}
    Record-Result 'DNS intercepted'
    if ($Full) {
        $before=($client.DownloadString("$api/connections")|ConvertFrom-Json).downloadTotal
        $code=curl.exe -4 -sS --noproxy '*' --connect-timeout 5 -m 8 -o NUL -w "%{http_code}" https://www.baidu.com/
        Start-Sleep -Seconds 1
        $after=($client.DownloadString("$api/connections")|ConvertFrom-Json).downloadTotal
        Record-Result "HTTPS $code / user core download increased $($after -gt $before)"
        if ($code -ne '200' -or $after -le $before) {throw 'No real traffic in user core'}
    }
    if ($Crash) {
        $core.Kill()
        Record-Result 'Terminated user core'
    } else {
        $service.Stop()
    }
    $service.WaitForStatus('Stopped',[TimeSpan]::FromSeconds(10))
    if (!$Crash -and $core.HasExited){throw 'Service stopped user core'}
    if (!$Crash) {
        [uint64]$luid=0
        for ($i=0;$i -lt 50;$i++) {
            if([TunProbe]::ConvertInterfaceAliasToLuid('ClashWay',[ref]$luid) -ne 0) {break}
            Start-Sleep -Milliseconds 100
        }
        Record-Result "Adapter release wait ticks $i"
        if ($i -eq 50){throw 'Adapter alias still reserved'}
        if (!$Full) {
            $service.Start([string[]]$arguments)
            $service.WaitForStatus('Running',[TimeSpan]::FromSeconds(12))
            for ($i=0;$i -lt 40;$i++){
                Start-Sleep -Milliseconds 650
                if((Get-NetAdapter -Name ClashWay -ErrorAction SilentlyContinue).Status -eq 'Up'){break}
            }
            if($i -eq 40){throw 'Immediate TUN restart failed'}
            $service.Stop()
            $service.WaitForStatus('Stopped',[TimeSpan]::FromSeconds(10))
            Record-Result 'Repeated activation passed'
        }
    }
    Record-Result 'PASS'
} catch {
    Record-Result "FAIL line $($_.InvocationInfo.ScriptLineNumber) $($_.Exception.GetBaseException().Message)"
    exit 1
} finally {
    if ($core -and !$core.HasExited) { $core.Kill(); $core.WaitForExit() }
}
