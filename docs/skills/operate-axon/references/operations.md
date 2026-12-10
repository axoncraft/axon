# Axon 运行操作

## 执行 Agent 任务

```text
axon --cwd <path> run --model <model> --tool <qualified-name> <prompt>
axon run --format json <prompt>
axon stop --session <session-id>
axon run --continue <prompt>
```

- 先用 `axon run --help` 确认当前版本支持的选项。
- 有界验证时限制 `--tool`，并用精确、单一的任务描述要求 Agent 只调用该工具一次。
- 自动化 run 读取 JSONL 直至终态；之后用 `axon debug session read <thread-id>` 检查工具调用、回执和后续模型响应（`show|delete` 收 session_id，`read|resume` 收 thread_id，两者不可互换）。

## 运行时工具

- `builtin.invoke_skill` 只传 `skill_name`，用于加载 Skill 操作说明。加载后再调用其中说明的实际工具。
- `builtin.shell_command` 的 `command` 与 `intent` 都必填：`intent` 是一句话说明这次命令要达成什么目的（写目标、不复述命令原文、40 字以内），它是这次执行面向用户的说明。`workdir` 按需提供；`run_in_background` 缺省 `false`，预计运行超过数秒或主线无需立即依赖结果时应主动设为 `true`；只有命令需要交互终端时才传 `tty: true`。`yield_time_ms` 上界为 10000 毫秒（10 秒）。`command` 自身是脚本内容，不再包一层 shell；JSON 字符串内的双引号要转义。简单 Python 检查优先使用单行 `python -c`，多行脚本直接用当前 shell 的承载形式（POSIX 的 heredoc、PowerShell 的 here-string），运行时不预检脚本内容，语法与方言错误由 shell 自身回报。TTY 会立即返回 `session_id`；普通命令超过首次等待窗口后也返回 `session_id`，且进程继续运行。存在未完成的后台任务时，禁止发纯休眠占位命令空等。
- 交互终端或仍在运行的前台会话可通过 `builtin.write_stdin` 使用仍在运行的 `session_id` 续接，`intent` 与 `shell_command` 同为必填，`yield_time_ms` 上界为 10000 毫秒（10 秒）。提供 `chars` 可输入，设置 `ctrl_c: true` 可中断；仅查询输出时，`tty: true` 会话可用 `yield_time_ms` 等待响应（缺省 250 毫秒），非 TTY 运行中会话只传 `session_id` 纯等待时不得传正的 `yield_time_ms` 阻塞（省略或传 `0` 立即返回当前增量快照）。前台会话有 10 分钟空闲回收窗口：距创建或最后一次 `write_stdin` 触碰满 10 分钟会被终止（退出码 `130`）并注入 `shell-session-reclaimed` 通知；预计耗时较长的命令应改用 `run_in_background: true`，不要靠前台轮询维持。
- 后台作业由 `builtin.shell_command` 的 `run_in_background: true` 启动，回执只给 `job_id`；作业留在后台继续跑，跑完会自动通知你（原回合仍在运行则实时注入，原回合已结束则作为一条新消息送到当前会话）。`builtin.job_output` 的单次等待上界是 10000 毫秒（10 秒），超限在参数层被拒绝；刚启动且仍在运行的作业（已运行不足 10 秒）带正等待时长会被运行时驳回，省略 `yield_time_ms` 取即时快照。等待窗口结束不等于作业结束，可用同一个 `job_id` 继续读取；`builtin.job_kill` 才是终止。
- 文件查找、读取与编辑操作分别使用当前可见的 `glob`、`search`、`read_file` 和 `edit` 工具（`read_file` 支持单文件 `path` 与最多 8 项的批量 `files` 数组，两者同时给出时以 `path` 为准、不报错；批量 `files` 共享内联返回预算，超限时在换行边界截断并通过 `page.nextOffset` 标明续读起始行）；需要看图时同样使用 `read_file`（PNG/JPEG/WebP/GIF 走图片分支，只用 `path`，图片随回执交给模型，并自动归一化为单帧 8-bit sRGB、按像素与字节预算降采样；源图上限 50 MiB / 6400 万像素 / 长边 65535 px，超限时要求先缩小）。`glob` 与 `search` 的 `intent` 必填（写法与长度同 `shell_command`）。`edit` 有两种直接输入：精确修改已读取文件时，用回执的 `[path#TAG]` 加 Hashline 操作；新建文件或整文件重写时，用 `*** Add File:`（目标已存在即按整文件重写处理，不要再配 `*** Delete File:`）；删除、移动/重命名与必须原子的跨文件修改时，用 `*** Begin Patch` 包裹 PathDiff 的 `*** Delete File:`、`*** Update File:` 和可选 `*** Move to:`（以及新建场景的 `*** Add File:`）。两种格式都不使用 JSON；修改后用测试、读取或编辑回执诊断验证。
- 复杂或多阶段任务用 `builtin.update_plan` 提交 3 到 7 个可验证结果的完整计划快照：`intent` 必填（写法与长度同 `shell_command`），最多一个 `in_progress`，`completed` 必须附验证证据，不做单步骤增量修改。
- 在关键决策或缺失必要输入时调用 `builtin.ask_user_question` 向用户提问，该工具为主 turn 专属，子代理不装配。预算内等待用户答复，超时自动挂起任务并释放输入坞；用户答复后作为新输入继续任务。
- 需要在本会话既往归档窗口中回查细节时使用 history 四件套：`builtin.history_list_windows` 可按 `limit`、`recent_first` 列举归档窗口；`builtin.history_list_items` 可按 `window_id`、`role`、`tool_namespace`、`tool_name` 筛选条目，并用 `limit`、`recent_first`、`max_chars_per_item` 控制回执；`builtin.history_read_item` 必须同时提供历史工具返回的 `window_id` 与 `item_id`，可用 `offset_chars`、`limit_chars` 分段读取；`builtin.history_search_contents` 使用非空、区分大小写的字面量 `query` 检索，可用 `window_id`、`role`、`tool_namespace`、`tool_name`、`limit`、`recent_first` 筛选。其他筛选字段省略或传 `null` 表示不限，`role` 区分大小写；正整数限制不能传 0，未知窗口的列表与检索返回空结果。
- 需要 MCP 外部上下文但不确定 URI 时，先用 `builtin.list_mcp_resources` 列出可用资源，再用 `builtin.read_mcp_resource` 读取；两者都是只读能力。
- 记忆窗口由运行时自动管理：`builtin.get_context_remaining` 查询距自动换窗的剩余 token、数值来源（Provider 实测或本地估算）与按最近 Provider 实测步幅折算的剩余步数（采样不足时 `stepsLeft` 为 `null`；步均只按 Provider 实测采样，与运行时预算提醒同源，同一读数两侧剩步数一致）。临近换窗时，先用 `builtin.notes_write_file(path, text, intent)` 整文件替换或用 `builtin.notes_append_to_file(path, text, intent)` 原样追加，两者 `intent` 必填（写法与长度同 `shell_command`）；用 `builtin.notes_read_file(path, start_line, stop_line)` 按全部或 1-based 行范围读取，行号为负时从文件末尾回数；用 `builtin.notes_list_files_by_prefix(prefix, max_results, file_order_by, file_order)` 按虚拟路径前缀列举文件，其中排序字段为 `name`、`created_at`、`updated_at`，方向为 `ascending` 或 `descending`；用 `builtin.notes_search_contents(query, max_matches_per_file, max_files, path_prefix, recent_file_first)` 按非空、区分大小写的字面量检索。除 `path`、`text` 外的字段均可省略；只有 `prefix`、`start_line`、`stop_line`、`path_prefix` 按 schema 支持显式 `null`，`max_results`、`max_files` 最大为 1000，正整数限制不能传 0。便签路径只能是当前会话便签目录内的相对虚拟路径，单文件最多 1,000,000 UTF-8 字节，接近上限时新建文件。两个写入工具的回执在正文 ≤ 4 KiB 时原样带回这次写进去的原文（回执行在前，正文以空行分隔），超过只给路径与体量并提示改用 `builtin.notes_read_file` 按行回读；桌面端展开这一行读到的就是这段正文。确认写入回执成功后再调用 `builtin.new_context`；该工具在调用边界校验保存代际，未保存时只拒绝本次调用并返回可执行指令，不会开启新窗口，可在同一 turn 内先补写便签再重试。写入失败时换窗 fail-closed，必须先修复保存再重试。换窗后先回读 notes 五件套，再按需使用 history 四件套补齐旧窗口细节。
- 换窗交接只维护一份便签 `checkpoint.md`：会话中用它做增量记录，换窗前用 `builtin.notes_write_file` 覆盖写入交接摘要。运行态交接提示采用 `# Task State` 10 节结构（当前目标、用户明确要求、已确认事实、关键决策、已完成工作、当前状态、未解决问题、关键细节、下一步、原始记录索引），要求严格区分事实与推测（未验证假设标注「推测/待验证」）、原样保留配置/路径/行号/版本号/报错/API 参数/数据库字段/ID 等精确数据，并附带 `[id: <window_id>:<ordinal>]`、日志或文档位置以保留可追溯性（运行时只校验总预算，不因格式差异 fail-closed）。便签不超过 4 KiB 时正文直接进摘要，超过只带「路径 + 字节数 + 行数」；总预算 4096 tokens 与 32 KiB 字节硬上限，超限直接拒绝并要求重写，不截断。换窗后固定收到一条运行时说明：它写明这条摘要的来源（便签原文已带回时不必再整份重读，只是运行时投影时才先 `builtin.notes_read_file` 回读），列出换窗前最近的动作（最多四条，同一动作合并计数，便签写入与换窗请求本身不占位），附带最近两个已完成轮次的骨架（每轮一段：用户诉求、assistant 结论与已访问工具定位符，合计不超过 3000 字符，更早的轮次不带），再附带其余最近的已访问工具定位符，并给出回读路线（`builtin.notes_list_files_by_prefix`、`builtin.notes_read_file` 与 history 四件套）；最后几步全是便签写入时动作段为空，这条说明照常下发。模型没写便签时运行时按目标锚点与便签投影出摘要兜底（目标、约束、便签事实、进行中的工具调用，回读路线不重复写进摘要），换窗本身不会被拒绝。运行时在剩余预算逼近自动换窗线时注入一条预算提醒（步数与 `builtin.get_context_remaining` 同源、同为 Provider 实测步均；文案给出的是预警线覆盖的步数，不是余量见底），并在距上次便签写入满 8 步或窗口占用超过自动换窗线 55% 时注入一次记忆保值提示；两条提示每窗口各发一次。
- Goal 操作使用语义明确的工具：`builtin.goal_create` 建立跨轮承诺，`builtin.goal_list` 分页检索可见 Goal，`builtin.goal_get` 查看指定 Goal 的进度、Execution 和 Result，`builtin.goal_start` 启动尚未执行或继续等待、暂停的目标，`builtin.goal_update` 携带 `expectedRevision` 更新，`builtin.goal_cancel` 携带 `expectedRevision` 与非空原因持久取消。创建时 `writePolicy` 决定执行期能否改动文件：`allow`（缺省）允许，`read_only` 只做核验。Goal 无审批等待状态；高风险操作的执行边界由工具自身的二元执行权限（`Allowed` / `Forbidden`）与远端会话能力门裁决。普通回答、澄清和本轮内即可收尾的工作不必调用。不要把所有 Goal 无界注入上下文；用户明确询问时才分页读取，并按当前 Workspace 和 disclosure policy 解释结果。

## HTTP 与 WebSocket 接口

HTTP 与 WebSocket 共用一个端口随 Daemon 提供，写入 config 的 `remote.gateway.http_bind` 决定监听地址，凭据由环境变量 `AXON_GATEWAY_API_TOKEN` 或配置相邻 env 文件提供。

```text
axon config get remote.gateway.http_bind         # Gateway 单端口监听地址（HTTP + /gateway/v1/ws）
axon daemon status                               # 要求 Daemon 处于 running
```

- 单个接口调用：本 Skill 目录下的 `scripts/gateway-http.ps1` 与 `scripts/gateway-ws.ps1`，两者都会按运行态配置解析监听地址与 token，并打印原始回执。
- 只读优先：先用 GET 路由或 `ping` 确认链路，再考虑 `submit`、`pause`、`interrupt`、`stop`、费率写入等状态变更。
- 完整路由表、帧协议、错误码与排障对照见 [gateway-http.md](gateway-http.md) 与 [gateway-websocket.md](gateway-websocket.md)。

## Session 和 Memory

```text
axon debug session list
axon debug session show <session-id>
axon debug session read <session-id>
axon debug session replay <session-id>
axon memory stats
axon memory search <query> [--image <URL_OR_PATH>]
axon memory inspect <memory-id>
```

- Session 的删除、修复和 fork 会改变数据或执行上下文，须先取得用户授权；`axon debug session` 是只读优先的运维诊断面，用户不需要也不应管理 session_id。
- `axon debug session replay <session-id>` 输出的三项都来自 thread 事件面：`chain` 是沿 parent 回溯的 resume 链（含每段末轮的 prompt/response 字符数），`turns` 是该会话的轮次摘要（`status`、`recordedAtMs`、`turnEventCount`、`toolReceiptCount`、`reflectionNotice`），`toolOutput` 只在显式传入 `--provider-call-id` 时出现，读取的是该回执关联的归档正文。
- 只有明确、可复用且有证据的结论才写入 Memory。归档、隔离、遗忘、导入或其他治理动作前，先确认范围并获得授权。
- Memory 的 JSON 记录包含稳定的 `memoryKind` 字段，取值为 `profile`、`preference`、`experience`、`knowledge` 或 `procedure`；Personal 只允许前两类，Workspace 只允许后三类。
- 打开旧版本写入的 Memory 库时，缺少 `memoryKind` 列的 `memory_records` 会被整体重命名为 `memory_records_legacy_<毫秒时间戳>` 并释放其索引名，随后建出目标态新表；旧行不删除也不猜测类型。`GET /api/v1/memory/stats` 的 `legacyRecordTables` 会列出这些归档表，界面以告警条呈现。
- `axon memory consistency` 同时核对两个方向：记录到投影的缺口，以及投影到记录的残留（`orphan: projections=… text_documents=…`）。后者覆盖「记录已不存在但向量投影、Tantivy 文档或 HNSW 向量仍在」的历史残留；`--repair` 会清理这类残留并用完整投影集整体替换物理向量索引。
- 静态前缀（系统提示、`AGENTS.md`、个人记忆、技能目录、MCP 工具表）在同一会话、同一工作区、同一上下文窗口内复用第一份启动快照：对它们的改动不在会话中途进入前缀，而在新会话或换窗后生效；MCP 工具表还可用显式刷新立即生效，入口是 TUI `/mcp` 与网关 MCP 重探（两者都会释放该配置下所有窗口的冻结）。冻结是进程内能力：Daemon 长驻进程跨轮复用同一份快照，`axon run` 每次都是新进程，因而每次运行都会重建快照、改动立刻生效。
- 桌面记忆管理通过 Gateway `/api/v1/memory` 使用 `memoryKind`、`scope`、有界游标分页和当前作用域统计；`scope` 取值为 `all`、`personal`、`workspace` 或 `workspace:<namespace>`，实际存在的 scope 由 `/memory/scopes` 列出。`POST /memory/{memoryId}` 以 `supersedesMemoryIds` 形成修改关系，`POST /memory/{memoryId}/forget` 写入 tombstone，`DELETE /memory/{memoryId}` 执行物理删除。仓库类型（`experience`、`knowledge`、`procedure`）写入时必须提供 `workspacePath` 文件夹绝对路径，请求体可以是单条对象、数组或 `{"records": [...]}` 包装体。客户端不得提交 `userRef` 或 `namespaceRef`，回执中的 `needsRepair` 表示索引投影清理状态。

## Daemon 与 Cron

```text
axon daemon status
axon daemon health
axon cron list
```

- 运行态判据：`axon daemon status` 只回 `installed` 与 `running`；`axon daemon health` 才给出 `host.status`、`executionBacklog.pending`、`deliveries.backlog.pending` 与 `streamSubscribers`。
- 优雅收口顺序：先 `axon daemon drain [--reason <text>]`，再用 `axon daemon health` 确认两个积压字段归零，最后才 `axon daemon stop`。`stop|restart` 先写停止请求让 Daemon 自行收口（等待窗口 15 秒），未响应才禁用并结束计划任务，Windows 上再强制结束进程树并中断在跑的任务。
- 服务启停、创建或运行 Cron 和凭据变更都会产生状态变化。先检查目标状态和命令帮助，完成后重新读取状态或对应回执。

### Cron 触发规则

到期判定以运行设备的本地时钟为准，Daemon 的调度 worker 每秒推进一轮。每轮只执行「触发点仍然有效」的任务：

- 触发点落在调度器本次在线期间：无论被同批任务排队多久都会执行。
- 触发点早于调度器本次在线（停机期间到期）：只有在 5 分钟迟到容忍窗口内才执行。
- 超出容忍窗口的触发点判定为已经错过：不执行、不补跑，直接顺延到计划给出的下一次，此后按新计划继续；一次性任务没有下一次，直接转为 `completed`。
- `axon cron tick` 与 Daemon 走同一套判定，只回 `claimed`、`completed`、`failed`、`skipped` 计数；`skipped` 就是本轮错过并顺延的任务数。
- `axon cron run <JOB_ID>` 是显式手动执行，不做触发点判定，只写执行事实，不推进也不消费计划。

### Cron 计划表达式

`--schedule` 接受三类写法，字段层面可自由组合，没有预置组合白名单。

固定间隔：`interval:<数值><单位>`，单位取 `ms`、`s`、`m`、`h`，例如 `interval:30m`。

一次性任务：`once:YYYY-MM-DDTHH:MM:SS`，按本机时区解析，不接受时区后缀。

cron 计划：`[日历前缀:]分 时 日 月 星期`。五个字段各自支持：

| 写法 | 含义 | 例子 |
|---|---|---|
| `*` 或 `?` | 任意值 | `0 9 * * *` |
| `5` | 单值 | `30 9 * * *` |
| `1-9` | 闭区间 | `0 1-9 * * *` 每天 1 点到 9 点每个整点 |
| `*/15` | 从字段下界起按步长取值 | `*/15 * * * *` 每 15 分钟 |
| `9-18/2` | 区间内再按步长取值 | `0 9-18/2 * * *` 取 9、11、13、15、17 点 |
| `9,12-14` | 逗号组合单值与区间 | `0 9,12-14 * * *` |
| `9/2` | 单值到字段上界按步长取值 | `0 9/2 * * *` 取 9、11、13、15、17、19、21、23 点 |

以上是常用写法，不是穷举；字段解析接受任意上述写法的逗号组合。

星期取 `0` 到 `6`，`0` 表示周日。

`日` 与 `星期` 的判定规则：一侧为 `*` 或 `?` 时只按另一侧判定，`0 9 1 * *` 是每月 1 号，`0 9 * * 1` 是每周一；两侧都具体时任一满足即触发，`0 9 1 * 1` 是每月 1 号或每周一。`?` 与 `*` 等价，都表示该字段不限定。

日历前缀可选，按中国日历筛选日期，可与任意字段组合（`weekday` 只按周一到周五，不读年历）：

| 前缀 | 含义 |
|---|---|
| `workday` | 工作日：周一到周五，排除法定节假日，包含调休上班日 |
| `weekday` | 周一到周五，不看节假日 |
| `holiday` | 法定节假日 |
| `weekend` | 周六周日，排除调休上班日 |

组合示例：

```text
workday:0 8-20 * * *       工作日 8 点到 20 点每个整点
workday:*/30 9-18 * * *    工作日 9 点到 18 点每半小时
workday:0 9 * * 1          前缀与星期字段同时生效：工作日里的周一 9 点
holiday:0 10 * * *         法定节假日 10 点
weekend:0 9 * * *          周末 9 点
0 0 1 * *                  每月 1 号零点
```

标准别名：`@hourly`、`@daily`、`@midnight`、`@weekly`、`@monthly`、`@yearly`、`@annually`。别名只压缩时间，不带日历语义，可叠前缀，例如 `workday:@daily`；别名不接受时刻后缀，需要固定时刻就直接写五段 cron。

日历按运行设备本地时区判定，年历数据取自 holiday-cn 数据集。用 `axon cron holiday sync [--year <年份>]...` 拉取年历，`--year` 可重复，省略时同步当前年与次年；`axon cron holiday status` 查看已同步年份、数据目录与数据源。未同步的年份按周末规则降级，不会凭猜测判出节假日；因此 `holiday:` 前缀需要对应年份已同步，未同步的年份该前缀不会触发。

### 定时任务的唤醒目标

运行上下文会给出会话的事实字段，直接用它们，不要自己猜或抄历史：

| 字段 | 含义 |
|---|---|
| `origin_channel` | 本轮来源渠道（客户端优先：desktop、cli、tui、cron、webhook、goal） |
| `session_id` | 当前会话标识（服务端生成的 ULID） |
| `session_destination` | 当前会话的投递目标 |
| `session_workspace` | 当前会话所属的 Workspace |

`--wake` 只有一种形态，用于让任务执行完**唤醒指定会话**继续跟进（查结果、补后续动作）：`--wake session:<session-id>`。这里给的是已经登记的既有会话标识（会话清单里可见的 `sessionId`），不是渠道与车道标识；唤醒直接注入该会话，会话标识即会话身份。目标会话必须已存在，且不能是定时任务自己的会话。

判定顺序：

1. 用户明确说了唤醒哪条会话，就按用户说的写。
2. 用户没有特意指明时，唤醒当前会话，用上面三个字段拼出目标。
3. 用户只要运行记录、不需要后续动作时，省略 `--wake`。

其他口径：

- 省略 `--wake` 时任务执行完只写运行记录，不产生任何投递。
- 改或清空已有目标用 `axon cron update <JOB_ID> --wake <目标>` 或 `--clear-wake`；`axon cron list` 的 `wake` 列可核对当前值。
- `session_channel` 只接受 `desktop`：这是当前唯一可唤醒的持久渠道，`session:tui:...` 等其它渠道会被拒绝。
- 后端没有消息直投通道：需要把结果另行发到 IM 时，在任务 prompt 里直接要求执行者自己调用 `lark-cli im +messages-send --as bot --chat-id <chat_id> --text "<摘要>"` 发送，`chat_id` 由用户在创建任务时给出。
- `axon cron tick` 与 Daemon 走同一套触发点判定：手工 tick 同步执行并回 `claimed`、`completed`、`failed`、`skipped`；Daemon 只领取与派发，回 `claimed`、`dispatched`、`skipped`、`running`，任务体在执行侧线程池推进，一个长任务不会拖住后续调度。`skipped` 就是本轮错过并顺延的任务数。
- 前台等待 Daemon Primary Turn 有固定 10 分钟整体上限：到点按失败收口，错误文案会写明「整体等待超时」，与 provider 流空闲超时区分。任务体在执行侧继续推进，不因等待方超时而重复执行同一触发点。
