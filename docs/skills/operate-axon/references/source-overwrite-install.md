# 源码覆盖安装与唤醒

把已改动的源码构建覆盖到本机安装（`$HOME/.axon/bin/versions/<version-id>/`），并让当前会话在安装结束后自动继续验收。安装会停止旧 Daemon 与桌面端；不要在本会话内直接运行 `scripts/install-from-source.ps1`：调用方位于 Axon 进程树内会被拒绝，且停机与替换会中断本会话。本页用一次性 Windows 计划任务在独立进程树中运行安装脚本，结束后经 `notify send --wake` 唤醒原会话。

## 启动

```powershell
pwsh -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$HOME\.axon\skills\operate-axon\scripts\source-overwrite-install.ps1" `
  -SessionId <当前会话ID> -Repo <源码仓库根目录>
```

- `-SessionId`（必填）：安装结束后要唤醒的会话 ID，填执行本命令的当前会话。
- `-Repo`（必填）：源码仓库根目录，需包含 `scripts\install-from-source.ps1`。
- 可选：`-Components`（默认 `all`）、`-BufferSeconds`（默认 `90`，留出当前轮回复落盘时间）、`-TaskName`（默认 `AxonSourceOverwriteInstall`）、`-AxonHome`（默认 `$HOME\.axon`）。
- 前提：当前用户为管理员，且在交互式桌面会话中运行（计划任务以 `Interactive` / `Highest` 注册）。
- 仓库内 `crates\axon-desktop\ui\dist\index.html` 存在时，Worker 设置 `AXON_SKIP_WEB_BUILD=1` 复用现有前端产物；不存在时由安装脚本照常构建前端。
- 输出 JSON：`taskName`、`sessionId`、`bufferSeconds`、`jobFile`、`logFile`、`resultFile`。

启动后立即把 `taskName`、`sessionId`、`resultFile`、`logFile` 与验收项写入会话便签，再回复用户等待唤醒。安装期间当前会话会被停掉，由唤醒回合接续。

## 执行流程

1. 启动脚本在 `data\tmp` 写 `source-overwrite-install.job.json`，把自身复制为 `source-overwrite-install.worker.ps1`，注册并启动一次性计划任务（触发器为一年后的单次时间，仅本次手动启动）。
2. 计划任务以 `pwsh -Worker -JobFile <job.json>` 运行 Worker：`Start-Sleep` 缓冲后调用 `pwsh -NoProfile -NonInteractive -File <repo>\scripts\install-from-source.ps1 -Components <components>`，输出重定向到 `source-overwrite-install.log`。
3. 安装结束后 Worker 写 `source-overwrite-install.result.json`（`status`、`installExit`、`woke`、`notifyExit`、`startedAt`、`finishedAt`、`log`、`sessionId`、`summary`），并调用 `axon-launcher.exe notify send --session <sessionId> --title <标题> --summary <摘要> --status success|error --wake --json`（最多 8 次，间隔 5 秒）。
4. 唤醒通知在目标会话生成新回合；此时安装脚本已停止旧 Daemon 与桌面端并启动新版本。

## 唤醒后验收

1. 读取 `source-overwrite-install.result.json`：`status` 为 `success`、`installExit` 为 `0`、`woke` 为 `true`、`notifyExit` 为 `0`。
2. `axon --version` 与本次安装版本一致；目标命令的 `--help` 含预期子命令与参数。
3. 安装态二进制与构建产物 SHA-256 一致：按 `$HOME/.axon/bin/current.json` 的 `versionId` 定位 `axon.exe`，与 `<repo>\target\release\axon.exe` 比对 `Get-FileHash -Algorithm SHA256`。
4. `axon daemon status` 返回 `running=true` 且 `ipcOk=true`；`Get-Process axon,axon-desktop` 为新 PID，路径在 `versions\<version-id>`。
5. 若改了 Skill：`docs\skills\operate-axon` 与 `$HOME/.axon/skills/operate-axon` 同名文件 SHA-256 一致。
6. 注销计划任务：`Unregister-ScheduledTask -TaskName <taskName> -Confirm:$false`。

## 失败排查

- `installExit` 非 0：读 `source-overwrite-install.log` 末尾与 `(Get-ScheduledTaskInfo -TaskName <taskName>).LastTaskResult`，修复后重新执行启动命令。
- `woke` 为 `false`：确认 Gateway 与通知凭据可用（`axon-launcher.exe notify list --session <sessionId> --json`），再手动补发通知或直接检查安装态。
- 日志出现旧版本目录被占用（如 `Access to the path ... is denied`）：安装脚本会自动停止占用进程后重试，重试成功可继续按上节验收。
- 安装脚本拒绝执行并提示存在 Axon 祖先进程：说明不是经计划任务独立进程树启动，改用本页脚本。
