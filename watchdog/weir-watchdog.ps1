# weir-watchdog.ps1 -- revert a stale system proxy left behind when weir/mihomo dies.
# Runs from Task Scheduler every minute (and at logon), then exits. No resident process.
# Never touches a proxy that is not weir's own (ProxyServer must be 127.0.0.1:7890).

$ErrorActionPreference = 'Continue'
$keyPath   = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings'
$snapshot  = 'D:\tools\proxy\weir-proxy-snapshot.json'
$logPath   = 'D:\tools\proxy\weir-watchdog.log'
$weirProxy = '127.0.0.1:7890'
$procName  = 'mihomo-windows-amd64-compatible'
$port      = 7890

function Log-Line([string]$msg) {
    $line = (Get-Date -Format 'yyyy-MM-dd HH:mm:ss') + ' ' + $msg
    try { Add-Content -LiteralPath $logPath -Value $line -Encoding UTF8 -ErrorAction Stop } catch {}
    Write-Output $line
}

function Set-Reg([string]$name, $value, [string]$type) {
    try {
        Set-ItemProperty -Path $keyPath -Name $name -Value $value -Type $type -ErrorAction Stop
        Log-Line ("SET " + $name + "=" + $value)
    } catch {
        Log-Line ("ERROR set " + $name + ": " + $_.Exception.Message)
        throw
    }
}

try {
    $v = Get-ItemProperty -Path $keyPath -ErrorAction Stop
    if ([int]$v.ProxyEnable -ne 1) { exit 0 }

    $server = [string]$v.ProxyServer
    if ($server -ne $weirProxy) {
        # User's own proxy. Keep hands off.
        exit 0
    }

    $listener = @(Get-NetTCPConnection -LocalPort $port -State Listen -ErrorAction SilentlyContinue)
    $proc     = @(Get-Process -Name $procName -ErrorAction SilentlyContinue)
    if ($listener.Count -gt 0 -and $proc.Count -gt 0) { exit 0 }

    Log-Line ("STALE: proxy=1 server=" + $server + " listener=" + $listener.Count + " proc=" + $proc.Count)

    $restored = $false
    if (Test-Path -LiteralPath $snapshot) {
        try {
            $s = Get-Content -LiteralPath $snapshot -Raw -Encoding UTF8 | ConvertFrom-Json -ErrorAction Stop
            Set-Reg 'ProxyEnable'   ([int]$s.enable)         'DWord'
            Set-Reg 'ProxyServer'   ([string]$s.server)       'String'
            Set-Reg 'ProxyOverride' ([string]$s.override_list) 'String'
            Set-Reg 'AutoDetect'    ([int]$s.auto_detect)     'DWord'
            Remove-Item -LiteralPath $snapshot -Force -ErrorAction Stop
            $restored = $true
            Log-Line ("RESTORED snapshot: enable=" + $s.enable + " server=" + $s.server)
        } catch {
            Log-Line ("ERROR restore snapshot: " + $_.Exception.Message)
        }
    }

    if (-not $restored) {
        Set-Reg 'ProxyEnable' 0 'DWord'
        Log-Line 'DISABLED ProxyEnable=0 (no usable snapshot)'
    }

    try {
        $sig = @'
[DllImport("wininet.dll", SetLastError = true, CharSet = CharSet.Auto)]
public static extern bool InternetSetOption(IntPtr hInternet, int dwOption, IntPtr lpBuffer, int dwBufferLength);
'@
        $t = Add-Type -MemberDefinition $sig -Name WatchdogWinInet -Namespace Weir -PassThru -ErrorAction Stop
        [void]$t::InternetSetOption([IntPtr]::Zero, 39, [IntPtr]::Zero, 0)
        [void]$t::InternetSetOption([IntPtr]::Zero, 37, [IntPtr]::Zero, 0)
        Log-Line 'WININET refreshed'
    } catch {
        Log-Line ("ERROR wininet refresh: " + $_.Exception.Message)
    }
} catch {
    Log-Line ("ERROR watchdog: " + $_.Exception.Message)
}
