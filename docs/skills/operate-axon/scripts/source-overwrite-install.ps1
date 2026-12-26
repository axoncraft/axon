# Axon 源码覆盖安装与唤醒助手（Windows）。
# 启动模式（默认）：写作业配置并复制 Worker，注册并启动一次性计划任务后立即返回。
# Worker 模式（-Worker，由计划任务调用）：等待缓冲后运行源码安装脚本，写结果并经 launcher 唤醒目标会话。
[CmdletBinding()]
param(
    [string]$SessionId,
    [string]$Repo,
    [string]$Components = 'all',
    [int]$BufferSeconds = 90,
    [string]$TaskName = 'AxonSourceOverwriteInstall',
    [string]$AxonHome = (Join-Path $HOME '.axon'),
    [switch]$Worker,
    [string]$JobFile
)

$ErrorActionPreference = 'Continue'
$pwsh = Join-Path $PSHOME 'pwsh.exe'
if (-not (Test-Path -LiteralPath $pwsh -PathType Leaf)) { $pwsh = (Get-Process -Id $PID).Path }

if ($Worker) {
    if (-not $JobFile -or -not (Test-Path -LiteralPath $JobFile -PathType Leaf)) { exit 2 }
    $job = Get-Content -LiteralPath $JobFile -Raw | ConvertFrom-Json
    $logFile = $job.logFile
    $resultFile = $job.resultFile
    $startedAt = (Get-Date).ToString('o')
    $exitCode = $null
    $status = 'error'
    $summary = ''
    $woke = $false
    $notifyExit = $null
    try {
        Start-Sleep -Seconds ([int]$job.bufferSeconds)
        $webDist = Join-Path $job.repo 'crates\axon-desktop\ui\dist\index.html'
        if (Test-Path -LiteralPath $webDist -PathType Leaf) { $env:AXON_SKIP_WEB_BUILD = '1' }
        & $pwsh -NoProfile -NonInteractive -File $job.installer -Components $job.components *> $logFile
        $exitCode = $LASTEXITCODE
        if ($null -eq $exitCode) { $exitCode = 0 }
    } catch {
        $status = 'error'
        $summary = '源码覆盖安装异常：' + $_.Exception.Message + '。日志：' + $logFile
    }
    if ($status -ne 'error' -and $exitCode -eq 0) {
        $status = 'success'
        $summary = '源码覆盖安装完成（Components ' + $job.components + '，退出码 0）。请读取 ' + $resultFile + '，按 operate-axon Skill 的 references/source-overwrite-install.md 验收：axon --version、目标命令帮助、安装态与构建产物 SHA-256、axon daemon status 与进程，并注销计划任务 ' + $job.taskName + '。日志：' + $logFile
    } elseif ($status -ne 'error') {
        $summary = '源码覆盖安装失败（退出码 ' + $exitCode + '）。请检查日志后决定重试：' + $logFile
    }
    $notifyStatus = if ($status -eq 'success') { 'success' } else { 'error' }
    $title = if ($status -eq 'success') { '源码覆盖安装完成，请检查' } else { '源码覆盖安装失败，请检查' }
    for ($attempt = 1; $attempt -le 8 -and -not $woke; $attempt++) {
        try {
            $out = & $job.launcher notify send --session $job.sessionId --title $title --summary $summary --status $notifyStatus --wake --json 2>&1 | Out-String
            $notifyExit = $LASTEXITCODE
            Add-Content -LiteralPath $logFile -Value ("[wake] attempt=$attempt exit=$notifyExit out=" + $out.Trim()) -Encoding utf8
            if ($notifyExit -eq 0) { $woke = $true; break }
        } catch {
            Add-Content -LiteralPath $logFile -Value ("[wake] attempt=$attempt error=" + $_.Exception.Message) -Encoding utf8
        }
        Start-Sleep -Seconds 5
    }
    $record = [ordered]@{
        status = $status
        installExit = $exitCode
        woke = $woke
        notifyExit = $notifyExit
        startedAt = $startedAt
        finishedAt = (Get-Date).ToString('o')
        log = $logFile
        sessionId = $job.sessionId
        summary = $summary
    }
    [IO.File]::WriteAllText($resultFile, ($record | ConvertTo-Json -Depth 4), [Text.UTF8Encoding]::new($false))
    exit 0
}

if (-not $SessionId) { Write-Error '缺少 -SessionId（要唤醒的会话 ID）'; exit 1 }
if (-not $Repo) { Write-Error '缺少 -Repo（源码仓库根目录）'; exit 1 }
if (-not (Test-Path -LiteralPath $Repo -PathType Container)) { Write-Error "未找到源码仓库目录：$Repo"; exit 1 }
$repoPath = (Resolve-Path -LiteralPath $Repo).Path
$installer = Join-Path $repoPath 'scripts\install-from-source.ps1'
if (-not (Test-Path -LiteralPath $installer -PathType Leaf)) { Write-Error "未找到源码安装脚本：$installer"; exit 1 }

$axonRoot = if ($env:AXON_RUNTIME_ROOT) { $env:AXON_RUNTIME_ROOT } else { $AxonHome }
$installRoot = if ($env:AXON_INSTALL_ROOT) { $env:AXON_INSTALL_ROOT } else { Join-Path $AxonHome 'bin' }
$launcher = Join-Path $installRoot 'launcher\axon-launcher.exe'
if (-not (Test-Path -LiteralPath $launcher -PathType Leaf)) { Write-Error "未找到 launcher：$launcher"; exit 1 }

$tmpDir = Join-Path $axonRoot 'data\tmp'
New-Item -ItemType Directory -Path $tmpDir -Force | Out-Null
$jobFile = Join-Path $tmpDir 'source-overwrite-install.job.json'
$workerFile = Join-Path $tmpDir 'source-overwrite-install.worker.ps1'
$logFile = Join-Path $tmpDir 'source-overwrite-install.log'
$resultFile = Join-Path $tmpDir 'source-overwrite-install.result.json'
Copy-Item -LiteralPath $PSCommandPath -Destination $workerFile -Force
$job = [ordered]@{
    sessionId = $SessionId
    repo = $repoPath
    components = $Components
    bufferSeconds = $BufferSeconds
    taskName = $TaskName
    installer = $installer
    launcher = $launcher
    logFile = $logFile
    resultFile = $resultFile
    createdAt = (Get-Date).ToString('o')
}
[IO.File]::WriteAllText($jobFile, ($job | ConvertTo-Json -Depth 4), [Text.UTF8Encoding]::new($false))

$arguments = '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "{0}" -Worker -JobFile "{1}"' -f $workerFile, $jobFile
$action = New-ScheduledTaskAction -Execute $pwsh -Argument $arguments
$principal = New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType Interactive -RunLevel Highest
$trigger = New-ScheduledTaskTrigger -Once -At (Get-Date).AddYears(1)
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -ExecutionTimeLimit (New-TimeSpan -Hours 2) -MultipleInstances IgnoreNew
try {
    Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force -ErrorAction Stop | Out-Null
    Start-ScheduledTask -TaskName $TaskName -ErrorAction Stop
} catch {
    Write-Error ('注册或启动计划任务失败：' + $_.Exception.Message)
    exit 1
}

[ordered]@{
    taskName = $TaskName
    sessionId = $SessionId
    bufferSeconds = $BufferSeconds
    jobFile = $jobFile
    logFile = $logFile
    resultFile = $resultFile
} | ConvertTo-Json -Depth 4
