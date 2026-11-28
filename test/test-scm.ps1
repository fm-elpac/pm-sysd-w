# pm-sysd-w Windows 服务 (SCM) 测试脚本 (手动运行).
#
# 把 pm-sysd-init 安装为 机器级 (非 per-user) Windows 服务,
# 做一组服务安装 / 启动 / 停止 / 管理 unit 等测试, 最后删除此服务.
#
# 需管理员运行. 需先编译 release 三个二进制:
#   cargo build --release --features cli_init
#   cargo build --release --features cli_ctl
#   cargo build --release --features cli_log
#
# 运行:
#   powershell -ExecutionPolicy Bypass -File test\test-scm.ps1

$ErrorActionPreference = 'Continue'
Set-StrictMode -Version Latest

# 测试专用服务名. pm-sysd-init 的 SCM 分发名硬编码为 pm_sysd_w_user,
# 但 own-process 服务下 SCM 会忽略此名字, 所以这里使用独立名字,
# 避免影响 install/setup.ps1 安装的 per-user 服务.
$script:ServiceName = 'pm_sysd_w_test_svc'
$script:SimpleUnit = 'test-simple.service'
$script:OneshotUnit = 'test-oneshot.service'

$script:InitExe = $null
$script:CtlExe = $null
$script:LogExe = $null

$script:PassCount = 0
$script:FailCount = 0

function Test-Admin {
    $id = [System.Security.Principal.WindowsIdentity]::GetCurrent()
    $p = New-Object System.Security.Principal.WindowsPrincipal($id)
    return $p.IsInRole([System.Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Find-Bin {
    param([string]$Name)

    $repoRoot = Split-Path -Parent $PSScriptRoot
    $candidates = @(
        (Join-Path $repoRoot "target\release\$Name"),
        (Join-Path $repoRoot "target\debug\$Name")
    )
    foreach ($c in $candidates) {
        if (Test-Path -LiteralPath $c -PathType Leaf) {
            return $c
        }
    }
    return $null
}

function Run-Exe {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][string[]]$Arguments
    )

    $raw = & $Path @Arguments 2>&1
    $code = $LASTEXITCODE
    $text = (($raw | ForEach-Object { "$_" }) -join "`n")
    return [pscustomobject]@{ Code = $code; Text = $text }
}

function Invoke-Ctl {
    param([string[]]$Arguments)
    return Run-Exe -Path $script:CtlExe -Arguments $Arguments
}

function Invoke-Log {
    param([string[]]$Arguments)
    return Run-Exe -Path $script:LogExe -Arguments $Arguments
}

function Get-FirstLine {
    param([string]$Text)
    return (($Text -split "`r?`n")[0]).Trim()
}

function Check {
    param(
        [Parameter(Mandatory = $true)][string]$Name,
        [Parameter(Mandatory = $true)][bool]$Ok,
        [string]$Detail = ''
    )

    if ($Ok) {
        $script:PassCount++
        Write-Output ("PASS  {0}" -f $Name)
    } else {
        $script:FailCount++
        Write-Output ("FAIL  {0}  {1}" -f $Name, $Detail)
    }
}

function Service-Exists {
    param([string]$Name)
    return ($null -ne (Get-Service -Name $Name -ErrorAction SilentlyContinue))
}

function Get-ServiceStateText {
    param([string]$Name)
    $svc = Get-Service -Name $Name -ErrorAction SilentlyContinue
    if ($null -eq $svc) { return $null }
    return $svc.Status.ToString()
}

function Wait-ServiceStatus {
    param([string]$Name, [string]$Want, [int]$TimeoutSec = 30)

    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        $st = Get-ServiceStateText $Name
        if ($st -eq $Want) { return $true }
        Start-Sleep -Milliseconds 250
    }
    return $false
}

function Wait-SystemRunning {
    param([int]$TimeoutSec = 30)

    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        $r = Invoke-Ctl @('--system', 'is-system-running')
        if ($r.Code -eq 0 -and $r.Text.Trim() -eq 'running') { return $true }
        Start-Sleep -Milliseconds 250
    }
    return $false
}

function Wait-UnitActive {
    param([string]$Unit, [bool]$Active, [int]$TimeoutSec = 15)

    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        $r = Invoke-Ctl @('--system', 'is-active', $Unit)
        $isActive = ($r.Code -eq 0)
        if ($isActive -eq $Active) { return $true }
        Start-Sleep -Milliseconds 250
    }
    return $false
}

function Wait-LogContains {
    param([string]$Unit, [string]$Needle, [int]$TimeoutSec = 15)

    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        $r = Invoke-Log @('--system', '-eu', $Unit)
        if ($r.Code -eq 0 -and $r.Text.ToLower().Contains($Needle.ToLower())) {
            return $true
        }
        Start-Sleep -Milliseconds 250
    }
    return $false
}

function Install-TestService {
    param([string]$Name, [string]$Exe, [string]$Conf)

    if (Service-Exists $Name) {
        throw "服务已存在: $Name (请先清理)"
    }

    # 与 install/setup.ps1 相同: 用 cmd 转调 sc.exe, 避免 PowerShell 对
    # 内嵌引号的 binPath 参数处理不一致.
    $binArg = '"\"' + $Exe + '\" --system --conf=\"' + $Conf + '\""'
    $display = 'pm-sysd-w system service test'
    $cmd = 'sc.exe create ' + $Name + ' type= own start= demand binPath= ' + $binArg + ' DisplayName= "' + $display + '"'
    cmd.exe /c $cmd
    if ($LASTEXITCODE -ne 0) {
        throw "sc.exe create 失败, 退出码 $LASTEXITCODE"
    }
}

function Remove-TestService {
    param([string]$Name)

    if (-not (Service-Exists $Name)) { return }

    $svc = Get-Service -Name $Name
    if ($svc.Status -ne 'Stopped') {
        sc.exe stop $Name | Out-Null
        if (-not (Wait-ServiceStatus $Name 'Stopped' 30)) {
            Write-Warning "停止服务 $Name 超时, 仍尝试删除."
        }
    }
    sc.exe delete $Name | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "sc.exe delete $Name 失败, 退出码 $LASTEXITCODE"
    } else {
        Write-Output "已删除服务 $Name"
    }
}

# --- 前置检查 ---

if (-not (Test-Admin)) {
    Write-Error '请以管理员运行本脚本.'
    exit 1
}

$script:InitExe = Find-Bin 'pm-sysd-init.exe'
$script:CtlExe = Find-Bin 'pm-sysd-ctl.exe'
$script:LogExe = Find-Bin 'pm-sysd-log.exe'
if (-not $script:InitExe -or -not $script:CtlExe -or -not $script:LogExe) {
    Write-Error '未找到 pm-sysd-init.exe / pm-sysd-ctl.exe / pm-sysd-log.exe, 请先编译 release 三个二进制.'
    exit 1
}

$WorkDir = Join-Path $env:ProgramData 'pm_sysd_w_service_test'
$confPath = Join-Path $WorkDir 'pm_sysd_w.conf.toml'

# --- 清理上次残留 ---
Remove-TestService $script:ServiceName
if (Test-Path -LiteralPath $WorkDir) {
    Remove-Item -LiteralPath $WorkDir -Recurse -Force -ErrorAction SilentlyContinue
}

$exitCode = 1
try {
    # --- 准备测试工作目录与配置 ---
    New-Item -ItemType Directory -Path $WorkDir -Force | Out-Null

    # TOML 双引号字符串中反斜杠是转义字符, 所以这里把路径改成正斜杠.
    # Windows 的 CreateProcess 接受正斜杠路径.
    $sysRootFwd = ($env:SystemRoot -replace '\\', '/')
    $ping = "$sysRootFwd/System32/ping.exe"
    $whoami = "$sysRootFwd/System32/whoami.exe"

    $conf = @'
pm_tc = 1

[[t.sysd]]
"env:Unit" = "test-simple.service"
"env:Unit.Description" = "pm-sysd-w service test (simple)"
"env:Service.Type" = "simple"
"env:Service.ExecStart" = "__PING__ -t 127.0.0.1"
"env:Install.WantedBy" = "default.target"
"env:Win.CreateNoWindow" = "yes"

[[t.sysd]]
"env:Unit" = "test-oneshot.service"
"env:Unit.Description" = "pm-sysd-w service test (oneshot)"
"env:Service.Type" = "oneshot"
"env:Service.RemainAfterExit" = "yes"
"env:Service.ExecStart" = "__WHOAMI__"
"env:Install.WantedBy" = "default.target"
"env:Win.CreateNoWindow" = "yes"
'@
    $conf = $conf.Replace('__PING__', $ping).Replace('__WHOAMI__', $whoami)
    Set-Content -LiteralPath $confPath -Value $conf -Encoding ASCII

    # --- 安装机器级服务 ---
    Install-TestService $script:ServiceName $script:InitExe $confPath
    Check '安装服务后服务存在' (Service-Exists $script:ServiceName) '服务不存在'

    $qc = ((& sc.exe qc $script:ServiceName 2>&1 | ForEach-Object { "$_" }) -join "`n")
    Check '服务类型为 WIN32_OWN_PROCESS' ($qc.Contains('WIN32_OWN_PROCESS')) $qc
    Check '启动类型为 DEMAND_START' ($qc.Contains('DEMAND_START')) $qc
    Check 'binPath 包含 --system' ($qc.Contains('--system')) $qc
    Check 'binPath 指向 pm-sysd-init.exe' ($qc.Contains($script:InitExe)) $qc

    # --- 启动服务并等待就绪 ---
    sc.exe start $script:ServiceName | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "sc.exe start 失败, 退出码 $LASTEXITCODE"
    }
    Check '服务进入 RUNNING' (Wait-ServiceStatus $script:ServiceName 'Running' 30) '服务未运行'
    Check 'pm-sysd-init 上报 running' (Wait-SystemRunning 30) 'is-system-running 未返回 running'

    $serviceReg = "HKLM:\SYSTEM\CurrentControlSet\Services\$script:ServiceName"
    $preshutdown = Get-ItemProperty -LiteralPath $serviceReg -Name PreshutdownTimeout -ErrorAction SilentlyContinue
    Check 'SCM preshutdown 超时为 180000 ms' ($null -ne $preshutdown -and $preshutdown.PreshutdownTimeout -eq 180000) 'PreshutdownTimeout 未正确设置'

    # --- whoami (服务模式身份) ---
    $w = Invoke-Ctl @('--system', 'whoami', '--json')
    $okWhoami = ($w.Code -eq 0)
    $whoamiJson = $null
    if ($okWhoami) {
        try {
            $whoamiJson = $w.Text | ConvertFrom-Json
        } catch {
            $okWhoami = $false
        }
    }
    Check 'whoami 成功' $okWhoami $w.Text
    if ($okWhoami) {
        Check 'whoami 实例类型为 system' ($whoamiJson.InstanceType -eq 'system') $w.Text
        Check 'whoami 服务名为 pm_sysd_w_user' ($whoamiJson.ServiceName -eq 'pm_sysd_w_user') $w.Text
    }

    # --- list-units 包含测试 unit ---
    $lu = Invoke-Ctl @('--system', 'list-units')
    Check 'list-units 成功' ($lu.Code -eq 0) $lu.Text
    Check 'list-units 包含 test-simple.service' ($lu.Text.Contains($script:SimpleUnit)) $lu.Text
    Check 'list-units 包含 test-oneshot.service' ($lu.Text.Contains($script:OneshotUnit)) $lu.Text

    # --- simple service: start / active / status / stop ---
    $r = Invoke-Ctl @('--system', 'is-active', $script:SimpleUnit)
    Check 'test-simple 初始 inactive' ((Get-FirstLine $r.Text) -eq 'inactive') $r.Text

    $r = Invoke-Ctl @('--system', 'start', $script:SimpleUnit)
    Check 'start test-simple 成功' ($r.Code -eq 0) $r.Text
    Check 'test-simple 变为 active' (Wait-UnitActive $script:SimpleUnit $true 15) '未 active'

    $r = Invoke-Ctl @('--system', 'status', $script:SimpleUnit)
    Check 'status test-simple 显示 running' ($r.Text -match 'active \(running\)') $r.Text

    $r = Invoke-Ctl @('--system', 'stop', $script:SimpleUnit)
    Check 'stop test-simple 成功' ($r.Code -eq 0) $r.Text
    Check 'test-simple 变为 inactive' (Wait-UnitActive $script:SimpleUnit $false 15) '未 inactive'

    # --- oneshot service: 验证进程运行于 LocalSystem ---
    $r = Invoke-Ctl @('--system', 'start', $script:OneshotUnit)
    Check 'start test-oneshot 成功' ($r.Code -eq 0) $r.Text
    Check 'test-oneshot 变为 active' (Wait-UnitActive $script:OneshotUnit $true 15) '未 active'
    Check 'test-oneshot 日志包含 SYSTEM' (Wait-LogContains $script:OneshotUnit 'nt authority' 15) '日志未出现 whoami 输出'

    # --- enable / disable ---
    $r = Invoke-Ctl @('--system', 'enable', $script:SimpleUnit)
    Check 'enable test-simple 成功' ($r.Code -eq 0) $r.Text
    $r = Invoke-Ctl @('--system', 'is-enabled', $script:SimpleUnit)
    Check 'is-enabled 为 enabled' ((Get-FirstLine $r.Text) -eq 'enabled') $r.Text

    $r = Invoke-Ctl @('--system', 'disable', $script:SimpleUnit)
    Check 'disable test-simple 成功' ($r.Code -eq 0) $r.Text
    $r = Invoke-Ctl @('--system', 'is-enabled', $script:SimpleUnit)
    Check 'is-enabled 为 disabled' ((Get-FirstLine $r.Text) -eq 'disabled') $r.Text

    # --- SCM 停止服务 ---
    sc.exe stop $script:ServiceName | Out-Null
    Check 'SCM 停止服务' (Wait-ServiceStatus $script:ServiceName 'Stopped' 30) '服务未停止'

    $r = Invoke-Ctl @('--system', 'is-system-running')
    Check '停止后 is-system-running 为 offline' ((Get-FirstLine $r.Text) -eq 'offline') $r.Text

    # --- 重新启动后通过 ctl exit 优雅退出 ---
    sc.exe start $script:ServiceName | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "sc.exe start (第二次) 失败, 退出码 $LASTEXITCODE"
    }
    Check '服务再次进入 RUNNING' (Wait-ServiceStatus $script:ServiceName 'Running' 30) '服务未运行'
    Check '再次上报 running' (Wait-SystemRunning 30) 'is-system-running 未返回 running'

    $r = Invoke-Ctl @('--system', 'exit')
    Check 'ctl exit 成功' ($r.Code -eq 0) $r.Text
    Check 'ctl exit 后服务停止' (Wait-ServiceStatus $script:ServiceName 'Stopped' 30) '服务未停止'

    # --- 清理并校验 ---
    Remove-TestService $script:ServiceName
    Check '删除服务后服务不存在' (-not (Service-Exists $script:ServiceName)) '服务仍存在'

    if (Test-Path -LiteralPath $WorkDir) {
        Remove-Item -LiteralPath $WorkDir -Recurse -Force -ErrorAction SilentlyContinue
    }
    Check '测试工作目录已清理' (-not (Test-Path -LiteralPath $WorkDir)) '工作目录仍存在'

    if ($script:FailCount -eq 0) {
        $exitCode = 0
    }
} finally {
    # 兜底清理 (幂等), 保证任何异常下也不留下测试服务.
    Remove-TestService $script:ServiceName
    if (Test-Path -LiteralPath $WorkDir) {
        Remove-Item -LiteralPath $WorkDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Write-Output ''
Write-Output ("结果: {0} PASS, {1} FAIL" -f $script:PassCount, $script:FailCount)
if ($script:FailCount -eq 0) {
    Write-Output 'ALL PASS'
} else {
    Write-Output 'SOME FAIL'
}
exit $exitCode
