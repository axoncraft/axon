<#
.SYNOPSIS
Axon 安装脚本的进程树守卫。

.DESCRIPTION
安装脚本会停止 Daemon、替换版本目录里的二进制。如果脚本本身跑在 Axon 自己的进程树里
（例如由 Axon 的 Agent shell 工具发起），停止 Daemon 就会把脚本连同调用它的那个 shell
一起结束：安装必然半途而废，机器会停在「旧二进制还在、Daemon 已停、新二进制躺在
.staging 目录」的半成品状态，事后还得再装一次才能恢复。

因此在动手之前先沿父进程链向上检查：只要祖先里出现 axon.exe / axon-desktop.exe /
axon-launcher.exe，就判定为「在自己的进程树里执行」，必须立刻拒绝，并要求在独立进程树中
重跑（另开一个终端窗口，或从任务计划程序启动一次新进程）。

本模块只做只读探测，不启动、不结束任何进程。
#>

Set-StrictMode -Version Latest

# 判定为「Axon 自身」的映像名（不含扩展名，比较时不区分大小写）。
$script:AxonImageStems = @('axon', 'axon-desktop', 'axon-launcher')

# 向上追溯的最大层数：正常终端到脚本不会超过十层，留 16 层足够且避免异常链无限循环。
$script:MaxAncestorDepth = 16

function Get-AxonAncestorProcess {
    <#
    .SYNOPSIS
    沿父进程链查找 Axon 自身的祖先进程。

    .PARAMETER StartProcessId
    起点进程号，缺省为当前进程。排查与自测时可显式指定。

    .OUTPUTS
    命中时返回含 Name、ProcessId、Depth 的对象；未命中或链断返回 $null。
    #>
    [CmdletBinding()]
    param(
        [int]$StartProcessId = $PID
    )

    $current = $StartProcessId
    for ($depth = 1; $depth -le $script:MaxAncestorDepth; $depth++) {
        $node = Get-CimInstance Win32_Process -Filter "ProcessId=$current" -ErrorAction SilentlyContinue
        if ($null -eq $node) { return $null }
        $parentId = [int]$node.ParentProcessId
        if ($parentId -le 0) { return $null }
        $parent = Get-CimInstance Win32_Process -Filter "ProcessId=$parentId" -ErrorAction SilentlyContinue
        # 父进程可能已经退出（链断），此时无法证明自己在 Axon 树内，按「不在」处理。
        if ($null -eq $parent) { return $null }
        $stem = [IO.Path]::GetFileNameWithoutExtension([string]$parent.Name)
        if ($script:AxonImageStems -contains $stem) {
            return [pscustomobject]@{
                Name      = [string]$parent.Name
                ProcessId = $parentId
                Depth     = $depth
            }
        }
        $current = $parentId
    }
    return $null
}

function Format-AxonProcessTreeRefusal {
    <#
    .SYNOPSIS
    生成「拒绝在 Axon 进程树内安装」的用户可见文案。

    .PARAMETER Ancestor
    Get-AxonAncestorProcess 返回的命中对象。

    .OUTPUTS
    单行中文说明，供调用方以红色输出并退出。
    #>
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][object]$Ancestor
    )

    return (
        "检测到安装脚本运行在 Axon 自己的进程树内（祖先进程 {0}，PID {1}）。" -f $Ancestor.Name, $Ancestor.ProcessId
    ) + (
        "安装会停止 Daemon 并替换版本目录里的二进制，等于把发起本次安装的进程一起结束，" +
        "结果必然是半途而废：旧二进制还在、Daemon 已停、新二进制留在 .staging 目录。" +
        "请在独立进程树中重新执行：另开一个 Windows Terminal 或 PowerShell 窗口再运行本脚本，" +
        "或从任务计划程序启动一次新进程后执行，不要从 Axon 的会话或内置终端里发起。"
    )
}

Export-ModuleMember -Function Get-AxonAncestorProcess, Format-AxonProcessTreeRefusal
