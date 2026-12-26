# Axon 运行能力地图

这是已安装 Axon 的任务路由表。它只列出 Agent 可观察和操作的运行能力；实际命令、参数和当前可用功能以 `axon --help` 与目标子命令的 `--help` 为准。

| 目标 | 入口 | 使用方式 |
|---|---|---|
| 交互式任务 | `axon` | 在终端中持续协作与审批；接续既有会话用 `axon run --continue` 或 `--session <id>`。 |
| 有界 Agent 任务 | `axon run` | 指定模型、cwd 或工具范围；自动化使用 `--format json` 并读取到终态事件。未给 `--session` 与 `--continue` 时每次调用新建一条主会话；接续既有会话用 `--continue`（接续 `axon sessions resume` 选定的会话）或 `--session <id>`（取自 `axon sessions list`，不存在直接报错；只覆盖单次并还原续接指针）。 |
| 会话诊断（运维面） | `axon debug session ...` | 先 list/show/read，再在用户授权下 resume、fork 或 delete；用户不需要也不应管理 session_id。 |
| 本地命令和文件工作 | Agent builtin tools、`axon exec` | Agent 使用 `glob`、`read_file`、`edit`、`shell_command` 等当前可见工具。`read_file` 的派生投影覆盖 Notebook、PDF、Office、压缩包清单与 SQLite（只读，对象清单 + schema + 有界数据行）；派生文档不产生快照，不能直接参与 Hashline 编辑。`read_file` 命中 PNG/JPEG/WebP/GIF 时走图片分支，把图片本身随回执交给模型，只用 `path`，并自动归一化为单帧 8-bit sRGB、按像素与字节预算降采样（源图上限 50 MiB / 6400 万像素 / 长边 65535 px）；当前模型未声明图片输入能力时该分支直接失败。 |
| 编辑契约与整文件重写 | Agent builtin tools | 改已存在的单个文件用 Hashline（`[path#TAG]` + 操作）；新建与**整文件重写**用 `*** Add File:`（目标已存在即整文件重写，回执 `operation` 为 `update` 并回传新 TAG）；删除、移动与必须原子的多文件批处理用 PathDiff。 |
| 编辑观测与恢复 | Agent builtin tools | 陈旧快照按「统一位移 + 邻域校验」重放，失败即要求重新读取；编辑把文件从可解析变为解析失败时回执 warnings 出现 `[解析回归]`（不阻断写入，需立刻修正）；编辑载荷在流式生成期有只读 diff 预览（不落盘）。 |
| 后台长任务 | Agent builtin tools | 预计长时间运行的命令用 `builtin.shell_command` 的 `run_in_background: true` 启动，回执返回 `job_id`（跑完会自动通知你，原回合已结束也会自动唤醒并把结果送到当前会话，不用等待或轮询）；需要看增量进度或收口时用 `builtin.job_output`，终止用 `builtin.job_kill`。需要交互终端时改用 `tty: true` 并用 `builtin.write_stdin` 续接；`run_in_background` 与 `tty` 互斥，`job_id` 与 `session_id` 属于不同通道，不可互传。`shell_command`、`write_stdin` 与 `job_output` 的 `yield_time_ms` 上界均为 10000（10 秒）；非 TTY 会话用 `write_stdin` 纯等待时不得传正 `yield_time_ms` 阻塞，省略或传 0 取即时快照；刚启动且仍在运行（不足 10 秒）的后台作业，带正 `yield_time_ms` 的 `job_output` 读取会被拒绝；存在后台任务时禁止用纯休眠命令占位空等。 |
| 跨窗口交接与历史恢复 | Agent builtin tools | 预算查询使用 `builtin.get_context_remaining`；主动换窗使用 `builtin.new_context`；便签使用 `builtin.notes_write_file`、`builtin.notes_append_to_file`、`builtin.notes_read_file`、`builtin.notes_list_files_by_prefix`、`builtin.notes_search_contents`；历史恢复使用 `builtin.history_list_windows`、`builtin.history_list_items`、`builtin.history_read_item`、`builtin.history_search_contents`。先成功写入便签，再请求换窗（未保存时换窗请求被拒绝并返回补写指令）；换窗后按运行时说明判断要不要回读便签（摘要已带回正文时不必重读），再按需回查历史。 |
| 配置和模型 | `axon config`、`axon providers`、`axon models`、`axon auth` | 检查或维护当前配置、连接与模型路由。 |
| Skills 与 MCP | `axon skills`、`axon mcp` | 先检查已加载项目与状态，再进行用户要求的登录或配置变更。 |
| Memory | `axon memory stats|doctor|list|search|write|inspect|consolidate|quality|export|forget|archive` | 记忆以 Markdown 文件持久化（个人库 `$HOME/.axon/memory/`、工作区库随工程），`.index/` 为可自动重建的派生加速索引。只读入口：`stats`/`doctor`/`list`/`search`/`inspect`；写入与治理：`write`/`consolidate`/`forget`（移入回收目录）/`archive`（可 `--unarchive`）/`doctor --repair`/`export`，破坏性操作需明确授权。Agent 侧用 `builtin.memory_search`（可选 `max_tokens`）、`builtin.memory_read`（读 L2 全文）与 `builtin.memory_write`（`summary` 不超过 160 tokens，`title` 与 `trigger_cue` 必填，同作用域同类型近似度达到 85% 拒写），`intent` 均必填（折叠态只显示它）。 |
| 多代理协作 | Agent builtin tools | 默认**后台**委派：模型可调用 `delegate_to_fast` 与 `spawn_agent`，两者都在后台立即返回 `jobId`，子代理跑完后结果会作为一条新消息送到你这里；相互独立的委派在同一条 assistant 消息里批量并发发起，运行期间继续做不依赖它的事（不要反复 `job_output` 空转）。`delegate_to_fast` 固定使用快速模型槽位，调用一律后台，没有 `run_in_background` 参数。`spawn_agent` 一律后台，`intent`、`task_name`、`task` 必填，`fork_turns` 决定复制最近几轮父会话；`model` 与 `reasoning_effort` 可选，省略则继承当前模型与档位（回执 `modelPolicy: inherit`），显式给出 `model` 时按模型名重新做渠道均衡选择（回执 `modelPolicy: explicit`）。`model` 只能取环境上下文 `delegatable_models` 通告的模型名，越界在参数层被拒绝并回列可用值；`reasoning_effort` 取 `none|minimal|low|medium|high|xhigh|max`，协议不支持的档位由运行时按上限收敛。已存在的子代理用 `send_message` 追加消息（`intent`、`target`、`message` 三者必填，`target` 不可寻址 root；运行中→最近 step 边界读取；空闲或已恢复→重挂会话开新轮次；不可达→降级待投递，回执 `deliveryState` 与 `wakeRequired` 如实回报）、`list_agents` 巡检（`intent` 必填）。生命周期走 `job_id`：`job_output` 读取结果与终态、`job_kill` 完整中断；协作寻址走 AgentPath，两者不可互传。 |
| 跨轮承诺与后台 Goal | Agent builtin tools | 建立、检索、查看、启动、推进或取消 Goal 分别用 `builtin.goal_create`、`builtin.goal_list`、`builtin.goal_get`、`builtin.goal_start`、`builtin.goal_update`、`builtin.goal_cancel`；六个工具均必填 `intent`（一句话目的，写法与长度同 `shell_command`，折叠态只显示它），列表按页读取，更新与取消携带 `expectedRevision`，取消还需非空原因，查询服从当前 Workspace、audience 与 disclosure policy。创建时 `writePolicy` 取 `allow`（缺省）或 `read_only`；验收只要求核验、检查或回答时传 `read_only`，该档会随目标持久化，后台执行不得改动仓库文件。每次写入都会在目标会话里留一条已收口的轮次记录；执行要求本身也是该会话的一轮，创建、启动与执行中的更新都会投递新要求（更新回执带 `dispatched`）；取消只能走 `builtin.goal_cancel`，会话中断接口对目标会话不生效。 |
| 用户问答交互 | Agent builtin tools | 决策确认与关键输入提问使用 `builtin.ask_user_question`，主 turn 专属；预算内等待回答，超时挂起并交还控制权。后续回答以新消息续接任务。 |
| 运行态 HTTP 接口 | `axon serve`、Gateway HTTP 面 | Gateway 面随 Daemon 常驻（`remote.gateway.http_bind`），路由族为 `/gateway/v1/*` 与 `/api/v1/*`；`axon serve` 提供 `/v1/*` 只读视图。全部需要 token 鉴权，细节见 [gateway-http.md](gateway-http.md)。 |
| 运行态 WebSocket 接口 | Gateway WS 面 | `ws://<remote.gateway.http_bind>/gateway/v1/ws`（与 HTTP 同端口），握手头鉴权；`ping`、`subscribe`、`unsubscribe`、`submit` 四种客户端帧，一条连接可并存多路订阅，细节见 [gateway-websocket.md](gateway-websocket.md)。 |
| 桌面工作台 | `axon desktop`、`--self-check`、`--serve <端口>` | 图形工作台，是网关的客户端：工作区与会话、会话流订阅、Cron 与指标面板都经 `/api/v1/*` 与 WS 取得，不直连运行态数据库。自检输出单行 JSON；调试桥提供 `GET /events`、`POST /rpc`、`GET /attachment/<encoded>`。细节见 [desktop-app.md](desktop-app.md)。 |
| 用量与费率 | `axon usage`、`axon pricing`、`/api/v1/observability/*` | 看板与审计走 `axon usage`（含 `diagnostics`、`audit`、`export`）或可观测性路由；费率规则用 `axon pricing list|add|delete|sync|recalculate`。重算与写入属于状态变更。 |
| 图片生成与编辑 | Agent builtin tools、已加载 Skill | 由已加载 Skill 或其脚本调用配置中的图像模型完成，可能产生费用，先确认用户意图；公网搜索统一由 MCP/Skill 连接器（如 anysearch）扩展。 |
| Daemon 与 Cron | `axon daemon`、`axon cron` | `axon daemon status` 只回答注册与运行；健康快照用 `axon daemon health`（`host.status`、`executionBacklog.pending`、`deliveries.backlog.pending`、`streamSubscribers`）。优雅收口先 `daemon drain` 再确认积压归零，最后 `daemon stop`；`stop|restart` 先写停止请求让 Daemon 自行收口（15 秒），未响应才强制结束进程树。启动、停止和执行任务属于状态变更。 |
| 诊断与升级 | `axon doctor`、`axon lsp`、`axon upgrade` | 从只读诊断开始，升级前检查候选与影响。 |

不要把 TUI 里的斜杠命令当作 CLI 子命令。MCP 工具 schema 随每轮请求全量下发，外部能力直接在工具清单中按完整 MCP 工具名调用；清单中没有对应工具即判定该能力不可用，不得臆造。

- 人格：`axon persona validate|status|style` 校验人设并查看人格状态，`axon doctor --check persona` 给出同一判定；人设格式无效时该轮不装配人格，回合照常继续，告警随终态 warnings 返回。
