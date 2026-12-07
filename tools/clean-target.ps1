# target 目录清理器：回收陈旧编译产物，默认只碰绝对安全的部分。
#
# 为什么需要它：2026-12-07 实测本仓 target\debug\incremental 堆到 266.2 GB / 5781 个目录。
# 每换一次编译参数（profile、feature、环境变量）cargo 就新建一个 incremental 目录且永不回收；
# 单看一次构建每目录只占几十 MB，累积起来却让 cargo 每次启动都在海量目录上做 I/O。
#
# 分级策略（默认最安全，-Deep 才动产物）：
#   1. incremental\        —— 无条件安全：cargo 不依赖它的正确性，删了会重建。
#   2. deps 的调试卷宗     —— *.pdb / *.d 可由下一次编译重建，但删了会触发对应 crate 重编。
#   3. deps 的元数据       —— *.rmeta，同上；只在 -Deep 时按天数清。
#
# 安全前置：检测到 cargo / rustc / clippy-driver 正在运行就直接退出，避免删掉活跃构建正在写的文件。

[CmdletBinding(SupportsShouldProcess)]
param(
    # 仓库根目录；缺省取本脚本上一级目录。
    [string]$RepoRoot = (Split-Path -Parent $PSScriptRoot),
    # incremental 目录超过这个天数未修改就清理。
    [int]$IncrementalKeepDays = 7,
    # 产物文件（pdb / d / rmeta）超过这个天数未修改才清理，避免影响近期构建。
    [int]$ArtifactKeepDays = 30,
    # incremental 总体积超过这个 GB 时，无视天数直接按最旧优先清到阈值以下。
    [int]$IncrementalMaxGB = 20,
    # 深度清理：额外清 deps 里超过天数的 pdb / d / rmeta。
    [switch]$Deep,
    # 只统计不删除。
    [switch]$ReportOnly
)

$ErrorActionPreference = 'Stop'
$utf8 = [Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = $utf8

function Get-DirBytes([string]$Path) {
    if (-not (Test-Path $Path)) { return 0 }
    (Get-ChildItem $Path -Recurse -File -ErrorAction SilentlyContinue |
            Measure-Object Length -Sum).Sum
}

function Format-GB([double]$Bytes) {
    if (-not $Bytes) { $Bytes = 0 }
    '{0:N2} GB' -f ($Bytes / 1GB)
}

# 活跃构建检测：有编译进程在跑时，任何删除都可能破坏正在写入的中间产物。
$active = Get-CimInstance Win32_Process -Filter "Name='cargo.exe' OR Name='rustc.exe' OR Name='clippy-driver.exe'" -ErrorAction SilentlyContinue
if ($active) {
    Write-Host ("[clean-target] 检测到 {0} 个编译进程，跳过清理（构建结束后再跑）。" -f $active.Count) -ForegroundColor Yellow
    $active | Select-Object ProcessId, Name | Format-Table -AutoSize | Out-String | Write-Host
    exit 2
}

$targetRoot = Join-Path $RepoRoot 'target'
if (-not (Test-Path $targetRoot)) {
    Write-Host "[clean-target] 没有 target 目录：$targetRoot"
    exit 0
}

$now = Get-Date
$reclaimed = 0.0
$skipped = 0

# 1) incremental：按天数与总体积清理。整目录删除是安全的，cargo 会重建。
foreach ($profile in @('debug', 'release')) {
    $inc = Join-Path $targetRoot "$profile\incremental"
    if (-not (Test-Path $inc)) { continue }
    $before = Get-DirBytes $inc
    $dirs = Get-ChildItem $inc -Directory -ErrorAction SilentlyContinue |
        Select-Object @{n = 'Dir'; e = { $_ } },
        @{n = 'Bytes'; e = { (Get-ChildItem $_.FullName -Recurse -File -ErrorAction SilentlyContinue | Measure-Object Length -Sum).Sum } },
        @{n = 'MTime'; e = { $_.LastWriteTime } }
    if (-not $dirs) { continue }

    $stale = @($dirs | Where-Object { ($now - $_.MTime).TotalDays -gt $IncrementalKeepDays })
    # 体积超限时，把剩余的按最旧优先继续清，直到回到阈值以下。
    $remain = ($dirs | Measure-Object Bytes -Sum).Sum - (($stale | Measure-Object Bytes -Sum).Sum)
    if (($before / 1GB) -gt $IncrementalMaxGB) {
        foreach ($d in ($dirs | Where-Object { $stale -notcontains $_ } | Sort-Object MTime)) {
            if (($remain / 1GB) -le $IncrementalMaxGB) { break }
            $stale += $d
            $remain -= $d.Bytes
        }
    }

    foreach ($d in $stale) {
        $reclaimed += [double]$d.Bytes
        if (-not $ReportOnly.IsPresent -and $PSCmdlet.ShouldProcess($d.Dir.FullName, 'delete incremental dir')) {
            Remove-Item $d.Dir.FullName -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    $verb = if ($ReportOnly.IsPresent) { '预计清理' } else { '清理' }
    $reclaimVerb = if ($ReportOnly.IsPresent) { '预计回收' } else { '回收' }
    Write-Host ("[clean-target] {0}\incremental：{1} -> {2} {3} 个目录，{4} {5}" -f `
            $profile, (Format-GB $before), $verb, $stale.Count, $reclaimVerb, (Format-GB (($stale | Measure-Object Bytes -Sum).Sum))) -ForegroundColor Cyan
}

# 2) -Deep：清 deps 里的陈旧调试卷宗与元数据。会触发对应 crate 重编，因此默认不做。
if ($Deep) {
    $patterns = @('*.pdb', '*.d', '*.rmeta')
    foreach ($profile in @('debug', 'release')) {
        $deps = Join-Path $targetRoot "$profile\deps"
        if (-not (Test-Path $deps)) { continue }
        $files = @(Get-ChildItem $deps -File -Include $patterns -ErrorAction SilentlyContinue |
            Where-Object { ($now - $_.LastWriteTime).TotalDays -gt $ArtifactKeepDays })
        $bytes = [double](($files | Measure-Object Length -Sum).Sum)
        if ($files.Count -gt 0 -and -not $ReportOnly.IsPresent -and $PSCmdlet.ShouldProcess($deps, "delete $($files.Count) stale artifacts")) {
            $files | Remove-Item -Force -ErrorAction SilentlyContinue
        }
        $reclaimed += $bytes
        $verb = if ($ReportOnly.IsPresent) { '预计清理' } else { '清理' }
        $reclaimVerb = if ($ReportOnly.IsPresent) { '预计回收' } else { '回收' }
        Write-Host ("[clean-target] {0}\deps：{1} {2} 个超过 {3} 天的产物，{4} {5}" -f `
                $profile, $verb, $files.Count, $ArtifactKeepDays, $reclaimVerb, (Format-GB $bytes)) -ForegroundColor Cyan
    }
}
else {
    $skipped++
}

$total = Get-DirBytes $targetRoot
Write-Host ''
$summaryVerb = if ($ReportOnly.IsPresent) { '预计可回收' } else { '已回收' }
Write-Host ("[clean-target] {0} {1}；target 当前 {2}" -f $summaryVerb, (Format-GB $reclaimed), (Format-GB $total)) -ForegroundColor Green
if ($skipped -gt 0) {
    Write-Host '[clean-target] 提示：deps 的陈旧产物未清理，加 -Deep 可一并处理（会让对应 crate 下次重编）。' -ForegroundColor DarkGray
}
if ($ReportOnly.IsPresent) {
    Write-Host '[clean-target] -ReportOnly：本次只统计，没有删除任何文件。' -ForegroundColor Yellow
}
exit 0
