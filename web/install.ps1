# SuperDesk 一键安装（Windows）。兼容 Windows 7 自带的 PowerShell 2.0。
# 用法（在“命令提示符”或 PowerShell 里粘贴整行；把地址换成下载页所在的地址）：
#   powershell -NoProfile -ExecutionPolicy Bypass -Command "$b='http://地址:端口';$w=New-Object Net.WebClient;$w.Encoding=[Text.Encoding]::UTF8;iex $w.DownloadString($b+'/install.ps1')"
# 做的事：看系统版本和位数 → 从清单里选对应的安装包 → 下载并核对 SHA-256 → 运行安装（会弹一次管理员确认）。
$ErrorActionPreference = 'Stop'
try {
    if (-not $b) { throw '没有指定下载地址：请从下载页复制完整的命令再运行。' }
    $b = $b.TrimEnd('/')

    $os = [Environment]::OSVersion.Version
    $x64 = ([IntPtr]::Size -eq 8) -or ($env:PROCESSOR_ARCHITEW6432 -eq 'AMD64') -or ($env:PROCESSOR_ARCHITECTURE -eq 'AMD64')
    $bits = '32'; if ($x64) { $bits = '64' }
    if ($os.Major -ge 10) {
        $plat = 'windows-x86_64'; $what = 'Windows 10 / 11'
        if (-not $x64) { throw '这台电脑是 32 位的 Windows 10，目前没有对应的安装包。' }
    } elseif ($os.Major -eq 6 -and $os.Minor -ge 1) {
        $what = 'Windows 7 / 8（兼容版，只能被控）'
        if ($x64) { $plat = 'windows7-x86_64' } else { $plat = 'windows7-x86' }
    } else {
        throw ('不支持这个系统版本：' + $os.ToString())
    }
    Write-Host ('系统：' + $os.ToString() + '，' + $bits + ' 位 → ' + $what)

    $wc = New-Object Net.WebClient
    $wc.Encoding = [Text.Encoding]::UTF8
    $json = $wc.DownloadString($b + '/releases/latest.json')
    $ver = [regex]::Match($json, '"version"\s*:\s*"([^"]+)"').Groups[1].Value
    $blk = [regex]::Match($json, '"' + [regex]::Escape($plat) + '"\s*:\s*\{[^}]*\}').Value
    if (-not $blk) { throw ('服务器上的 ' + $ver + ' 版没有适用于这台电脑的安装包（' + $plat + '）。') }
    $file = [regex]::Match($blk, '"install"\s*:\s*"([^"]+)"').Groups[1].Value
    $sha = [regex]::Match($blk, '"sha256"\s*:\s*"([0-9a-fA-F]+)"').Groups[1].Value
    # 文件名只认最后一段，而且必须是 SuperDesk 的 exe：不让清单把下载指到别处
    $file = $file.Split('/')[-1]
    if ($file -notmatch '^SuperDesk-[0-9A-Za-z.\-]+\.exe$') { throw ('清单里的文件名不对：' + $file) }

    $dst = Join-Path $env:TEMP $file
    Write-Host ('下载 ' + $file + ' …')
    $wc.DownloadFile($b + '/releases/' + $file, $dst)

    $algo = [Security.Cryptography.SHA256]::Create()
    $fs = [IO.File]::OpenRead($dst)
    try { $got = ([BitConverter]::ToString($algo.ComputeHash($fs))).Replace('-', '') } finally { $fs.Close() }
    if ($got -ne $sha.ToUpper()) {
        Remove-Item $dst -Force
        throw '下载的文件和清单对不上（下载不完整或被改动），已删除。请重试。'
    }
    Write-Host '校验通过，开始安装（系统会弹一次“是否允许”，请选“是”）…'
    $p = Start-Process -FilePath $dst -PassThru
    $p.WaitForExit()
    $exe = Join-Path $env:ProgramFiles 'SuperDesk\SuperDesk.exe'
    if (Test-Path $exe) {
        Write-Host ('安装完成：SuperDesk ' + $ver)
    } else {
        throw '安装没有完成（可能在管理员确认时选了“否”）。'
    }
} catch {
    Write-Host ('安装失败：' + $_.Exception.Message) -ForegroundColor Red
}
