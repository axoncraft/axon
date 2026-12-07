# 门禁并发预算：按「逻辑核上限」与「当前可用内存」两个约束取小值。
#
# 为什么不能只看核数：2026-12-07 的饥饿不是 CPU 打满（实测 68%），而是可用内存被压穿
# —— 多个 clippy-driver 单进程峰值 300 到 1340MB，物理内存 31.7GB、commit 30.6GB、可用仅
# 7.7GB。固定 2/3 核（16 核 -> 10 路）按峰值估算要 9GB，会立刻触发分页，把运行态库的单
# 事务拖到 10934ms、单次 fsync 2371ms，真实 daemon 因租约到期在 15:58:56 与 16:29:16
# 两次停摆。
#
# 为什么只能「启动前算一次」：cargo 只在进程启动时读 CARGO_BUILD_JOBS，运行中改环境
# 变量不影响已启动的进程；要运行中调整只能重启编译，代价远大于收益。
#
# 为什么不用瞬时 CPU 或磁盘队列当主判据：编译一开始 CPU 必然接近满、计数器抖动大，用它
# 会「越忙越降」并收敛到 1 路；可用内存更稳定，也更贴近本次真实瓶颈。

function Get-GateConcurrency {
    [CmdletBinding()]
    param(
        # 单个编译进程的峰值内存估算（MB）。实测 clippy-driver 300 到 1340MB，取偏保守值。
        [int]$PerJobMB = 900,
        # 留给真实 daemon、桌面端与系统的余量（MB）。
        [int]$ReserveMB = 4096,
        # 逻辑核上限的比例：默认 2/3。
        [int]$CpuNumerator = 2,
        [int]$CpuDenominator = 3
    )

    $logical = [Environment]::ProcessorCount
    $cpuCap = [Math]::Max(1, [Math]::Floor($logical * $CpuNumerator / $CpuDenominator))

    # AvailableMBytes 含可回收的 standby 页，比 FreePhysicalMemory 更接近「真的能拿来
    # 编译」的量；两个都取不到时退化成保守的 2 路，绝不让门禁因取不到指标而中断。
    $availableMB = 0
    $source = 'Win32_PerfFormattedData_PerfOS_Memory'
    try {
        $memory = Get-CimInstance Win32_PerfFormattedData_PerfOS_Memory -ErrorAction Stop
        $availableMB = [int]$memory.AvailableMBytes
    } catch {
        try {
            $source = 'Win32_OperatingSystem.FreePhysicalMemory'
            $os = Get-CimInstance Win32_OperatingSystem -ErrorAction Stop
            $availableMB = [int][Math]::Floor($os.FreePhysicalMemory / 1KB)
        } catch {
            $source = 'fallback'
            $availableMB = $ReserveMB + ($PerJobMB * 2)
        }
    }

    $memCap = [Math]::Max(1, [Math]::Floor(($availableMB - $ReserveMB) / $PerJobMB))
    $jobs = [Math]::Max(1, [Math]::Min($cpuCap, $memCap))

    [pscustomobject]@{
        Jobs           = $jobs
        LogicalCpus    = $logical
        CpuCap         = $cpuCap
        AvailableMB    = $availableMB
        MemCap         = $memCap
        PerJobMB       = $PerJobMB
        ReserveMB      = $ReserveMB
        MemorySource   = $source
    }
}
