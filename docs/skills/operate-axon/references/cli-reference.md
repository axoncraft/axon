# Axon CLI 参考

此文件给出常见运行入口，不替代实时帮助。每次操作已安装 Axon 时先运行：

```text
axon --version
axon --help
axon <command> --help
```

参数名与位置参数一律以该命令的 `--help` 输出为准；下方只列运行态可用的入口与关键必填项。

## 常用命令

```text
axon [--cwd <path>] run [--model <model>] [--tool <qualified-name>] <prompt>
axon run [--model <model>] [--reasoning-effort <effort>] [--format text|json] [--continue|--session <id>] [--file <path>] [--timeout <seconds>] [--tool <qualified-name>] <prompt>
axon stop [--session <session-id>]

axon exec [--timeout-ms <ms>] [--kind command|test] <command...>    # --kind test 的回执带 testPassed
axon config path|env-path|validate|show|edit|set|get ...
axon providers add|remove|test <NAME>       # add: --name --protocol --base-url --api-key-env [--wire-transport --websocket-url]
axon models [--provider <name>] [--format text|json]
axon auth status [--provider <name>]
axon setup ...                    # 交互向导；关闭思考：--thinking-off-wire protocol-default|thinking-type（DeepSeek、豆包用 thinking-type）/ --clear-thinking-off-wire
axon setup voice [--front-model <model|none>] [--uplink-denoise true|false] [--asr-correction true|false] [--end-silence-ms <400..3000>] [--hot-words <words|none>] [--channel <name> [--rename-channel <new>] [--channel-enabled true|false] [--protocol volcengine-ark-multimodal|dashscope] [--base-url <url>] [--api-key-env <env>] [--api-key <secret>|--clear-api-key] [--channel-priority <n>] [--channel-weight <n>]] [--remove-channel <name>] [--model <name> [--id <id>] [--role asr|tts] [--speaker <voice>] [--rate <-50..100>] [--model-priority <n>] [--model-weight <n>] [--boosting-table-id <id|none>] [--correct-table-id <id|none>] [--vocabulary-id <id|none>] [--tone-tags <tags|none>]] [--remove-model <name>] [--reset] [--format text|json]    # 读写独立 [voice] 段与 .env 密钥（含前脑模型、识别优化参数、热词/替换表、`标签：含义` 形式 TTS 语气标签与火山/百炼双向流式 ASR / TTS）
axon setup location [--enabled true|false] [--provider tencent|amap] [--api-key-env <env>] [--api-key <secret>|--clear-api-key] [--secret-key-env <env|none>] [--secret-key <secret>|--clear-secret-key] [--test] [--reset] [--format text|json]    # 读写 [location] 段与 .env 密钥（含腾讯签名 SK）
axon skills [--summary]
axon mcp list [--limit <n>] | get <SERVER_ID> | add --url <url> [--bearer-token-env-var <ENV>] [--working-dir <dir>] | remove <SERVER_ID> | login [--browser] [--scope <scope>] [--client-id <id>] [--resource <uri>] <SERVER_ID> | logout <SERVER_ID>

axon memory stats|doctor|list|search <QUERY>|inspect <MEMORY_ID> ...
axon memory conflicts|compare <LEFT_MEMORY_ID> <RIGHT_MEMORY_ID>|review|quality|sync-audit ...
axon --format json memory quality
axon memory consolidate|consistency|recover-conflict [MEMORY_IDS]...|approve|approve-pending|archive-pending|quarantine <MEMORY_ID>|forget <MEMORY_ID> ...
axon memory export --output <path> [--limit <n>] [--signing-key-id --signing-seed-hex --encryption-key-id --encryption-key-hex]
axon memory import --input <path> [--yes] [--trusted-public-key-hex --decryption-key-hex]

axon daemon install|uninstall|start|stop|restart
axon daemon status                                  # 只输出 installed / running
axon daemon health [--endpoint <name>]              # 内部健康快照：host、积压、订阅数
axon daemon drain [--endpoint <name>] [--reason <text>]
axon daemon run --root <dir> --config-path <file> [--endpoint <name>]
axon daemon attach [--endpoint <name>] [--sequence <n>] [--generation <id>]
axon daemon schedule [--session-id <id>] --kind <kind> --prompt <text> --workspace-id <id> --interval-ms <ms> [--delivery-mode <mode>] <schedule-id>   # 省略 --session-id 时由定义侧落定一条定时任务会话

axon persona validate [--file <path>]|status [--json]
axon persona style list [--all]|retire <style-id>
axon persona reset [--yes]

axon doctor [--check <area>] [--verbose] [--fix]
axon cron list [--limit <n>] [--include-removed] | create --name <NAME> --schedule <SCHEDULE> [--prompt <text>] [--skill <name>] [--workdir <dir>] [--no-agent --script <path>] [--wake session:<session-id>] | update <JOB_ID> [--schedule <SCHEDULE>|--wake ...|--clear-wake] ... | pause|resume|remove|run <JOB_ID> | tick [--limit <n>] | holiday sync [--year <年份>]...|status
                               # --schedule 三类写法，字段自由组合：
                               #   interval:30m
                               #   once:2026-11-01T09:00:00
                               #   [workday:|weekday:|holiday:|weekend:]分 时 日 月 星期
                               # 字段支持 * ? 单值 区间 1-9 步长 */5 范围步长 9-18/2 单值步长 9/2 逗号 9,12-14
                               # 例：workday:0 8-20 * * *、workday:*/30 9-18 * * *、holiday:0 10 * * *
                               # 别名 @hourly @daily @midnight @weekly @monthly @yearly @annually
                               # 别名只压缩时间、不带日历语义、可叠前缀、不接受时刻后缀
axon lsp servers|workspace-symbol|definition|references|diagnostics ...    # 通用参数：--workspace-root <dir>、--plan-only

axon sessions [list [--limit <n>] [--all] | show|delete <SESSION_ID> | read|resume <THREAD_ID> | replay [--provider-call-id <id>] | output [--max-chars <n>] | export [--output <path>] | fork [--new-thread-id <id>] [--cwd <dir>] | doctor [--repair]]    # list 读运行态会话清单（title、最近活动、轮次），--all 含归档
axon debug session list [--limit <n>] [--cursor <c>] [--cwd <dir>] [--archived]
axon debug session show|delete <SESSION_ID> | read|resume <THREAD_ID> | replay [--provider-call-id <id>] | output [--max-chars <n>] | export [--output <path>] | fork [--new-thread-id <id>] [--cwd <dir>] | doctor [--repair] | repair (--reorder | --attribute) [--session <SESSION_ID>] [--apply]
axon debug builtin list
axon debug builtin run --args <json> [--timeout-secs <sec>] <TOOL>
axon debug channel-metrics [--since-hours <HOURS>] [--model <MODEL>] [--provider <PROVIDER>] [--limit <COUNT>]
axon debug mailbox [--owner <id>] [--recipient <id>] [--state <state>] [--limit <n>]
axon debug realtime-metrics [--window <w>] [--minute-limit <n>]

axon gateway key list|create --label <LABEL>|revoke <KEY_ID>
axon gateway pair [--label <LABEL>] [--ttl-secs <TTL_SECS>] [--endpoint <ENDPOINTS>] [--relay <RELAYS>] [--host-name <HOST_NAME>] [--format text|json]
axon gateway tunnel status [--format text|json]
axon gateway push devices [--format text|json]
axon notify send --session <id> --title <t> --summary <s> [--status info|running|success|warning|error] [--icon <icon>] [--task-id <id>] [--correlation-key <k>] [--wake | --passive] [--expires-in 1h] [--json]
axon notify list --session <id> [--limit 50] [--json]
axon notify dismiss --session <id> --notification <id> [--json]
axon serve [--host <host>] [--port <port>] [--auth-token-file <path>]    # 默认 127.0.0.1:3000，仅接受 GET
axon usage [--period today|7d|30d|all] [--provider <name>] [--model <name>] [--source all|axon-cli|subagent] [--session <id>] [--run <id>] [--limit <n>] [--refresh] [--format text|json]
axon usage diagnostics [--period <period>]
axon usage audit [--model <name>] [--source <source>] [--status <status>] [--from-ms <ms>] [--to-ms <ms>] [--cursor <c>] [--limit <n>]
axon usage export [--format csv|json] [--output <path>] [--model <name>] [--source <source>] [--status <status>] [--from-ms <ms>] [--to-ms <ms>]
axon pricing list|add|delete --id <ID>|sync|recalculate ...
axon export [--output <path>] [--limit <n>]
axon completion power-shell|bash|zsh|fish
axon package [--target <triple>] [--binary <path>] [--output-dir <dir>] [--archive] [--verify-manifest <path>] [--no-smoke] [--format text|json]
axon upgrade [--manifest-url <url>] [--download] [--apply] [--rollback] [--output-dir <dir>] [--asset <name>] [--format text|json]
```

## TUI 交互命令

在 `axon` 交互界面内可直接执行（输入 `/` 会给出命令与参数提示）。首屏收尾行 `入口已就绪 · MCP <台数> · Skill <条数>` 里，MCP 是已连上的 server 台数（有失败时追加 `失败 <数量>`），具体是哪几台、各带哪些工具看 `/mcp`。

```text
/help                             查看 TUI 能力与常用命令
/clear                            清空当前会话视图，保留顶部状态栏
/sessions [--all]                 打开会话弹窗，↑↓ 选择、Enter 载入该会话历史；只列当前工作区的会话，--all 含归档会话
/new                              开启新会话，下一轮使用新的会话标识
/reset                            重置当前会话的运行实例，保留会话标识与历史
/model [<model>]                   不带参数列出当前可用模型；带参数切换模型：只作用于本会话，随每次提交下发给运行侧，不写回配置
/think [<effort>]                  不带参数读出当前推理强度；带参数调整本轮推理强度（只作用于本会话，不写配置）
/status                           查看当前 TUI 运行状态
/mcp [list|login|logout <server>]  查看 MCP server 与工具清单、登录或登出
/skills [list|toggle]             管理 skills
/exit                             退出 Axon Agent TUI
```

- `/clear`、`/model`、`/think` 在任务运行中不可用；`/exit` 的别名是 `/quit`、`:q`、`exit`、`quit`。
- `/model` 的候选与 `/think` 的当前值都读当前 `config.toml`：停用 Provider、增删 `[[models]]` 或改 `agent.reasoning_effort` 之后不必重启 TUI，两者会自己跟上。本进程里显式选过的模型与强度优先于配置默认值；显式选过的模型不可用时退回配置默认模型，配置里一个可用模型都没有时保留最后一次成功读到的清单。
- 顶部读数是整条会话的累计事实（耗时、累计 Token、命中率、上下文、剩余、首字、速率），有值之后一直显示，不会因为某一轮结束或 `/clear` 消失；只有切到另一条会话（`/sessions` 选中别的会话、`/new`）才随会话归零。每轮结束在正文下方另有一条该轮自己的分割线。上下文段给「已用/窗口」，其后的剩余段给「窗口 − 已用」，两者都取 Provider 实测；剩余段在占用或窗口任一未知时不显示，上下文段在窗口未知时仍显示已用值。
- MCP server 需要 OAuth 时，首屏加载完成后只提示一次并给出 `/mcp login <server>`；Axon 不会自动打开浏览器。
- `/mcp login` 在后台线程执行，不阻塞渲染与输入；失败时回退提示使用 `axon mcp login <server>`。

## 运行与核验

- `axon run --format json` 输出 JSONL。持续读取至 `run_completed` 或 `run_failed`，不要按单个 JSON 对象解析。
- `run_failed.failure` 是结构化失败事实：`providerProtocol` 给 Provider 协议编码，`failureKind` 给失败细分，`missingField` 给程序侧缺失字段，`callIndex` 给工具调用索引，`providerErrorType` 与 `providerErrorParam` 给 Provider 原生错误类型与参数；字段缺省表示该维度未知。顶层 `providerError` 保留 `errorType`、`code`、`param` 与有界 `message`。
- 终态载荷带本轮真实取值：`provider`、`model`（upstream id）与 `reasoningEffort`（本轮实际请求的思考强度）；显示与排障以这三个字段为准，不要回读配置去猜。
- 需要限制一次任务的工具范围时重复传 `--tool <tool-name>`；只传当前可见工具列表中的完整名称。
- 使用 `--cwd <path>` 让 Agent 在指定工作区开始；单条 shell 命令的 cwd 则由 `builtin.shell_command` 的 `workdir` 提供。
- `--format` 既可作为顶层参数（`axon --format json <command> ...`），也可由支持它的子命令自己接收（如 `axon usage`、`axon models`、`axon pricing`、`axon skills`、`axon setup`、`axon setup voice`、`axon setup location`、`axon providers`、`axon auth`、`axon upgrade`、`axon package`）。子命令帮助里没有 `--format` 的命令（如 `axon config get`、`axon debug session read`）必须用顶层写法。
- 会话清单有两个入口：`axon sessions list` 列运行态会话（标题、最近活动、轮次），`axon debug session list` 列 Thread。两个入口的标识不可互换：`axon sessions` 只收会话 ID（ULID），`axon debug session` 只收 Thread ID；传错直接报错并提示对应清单命令，不互相回落。
- `axon run --session <id>` 只追加到**已存在**的会话：ID 不存在时直接报错并提示先 `axon sessions list`，不会隐式新建空会话。
- `axon sessions resume <id>` 只设置 `--continue` 的默认目标，不改变会话内容，输出 `已恢复 Thread: <thread-id>` 与 `- session: <id>`。随后 `axon run --continue` 接续该 Thread 并带入历史；指针为空时接续最近一段有内容的主会话（没有归属 Thread 的零轮会话会被跳过）。未给 `--session` 与 `--continue` 的 `axon run` 新建一条主会话，不受该默认目标影响。带 `--session` 的 run 结束后该默认目标保持运行前的值。
- `axon sessions reset <id>` 保留会话与历史，只轮换运行窗口，输出新的 `current_run_id`；之后的轮次在同一会话上从新窗口起算。
- `axon debug session prune --orphans` 清理归属已经消失的非主会话：子代理与目标会话按 `root_session_id` 判定，Cron 会话按「是否仍有 Cron 任务引用它」判定；归属仍在、仍有任务引用或仍在运行的一律跳过并在回执里给出原因。不写 `--orphans` 时命令拒绝执行。单个会话删除仍用 `axon sessions delete <id>`。

- `axon debug session repair` 修复存量事件日志：`--reorder` 按序号重排（INV-1 的存量入口），`--attribute` 按派发 join 给子代理会话里没有归属的帧补写归属（INV-4 的存量入口），`--repack` 把碎片日志重排为按交互隔离的 256 KiB 帧并顺带回填逐轮事件边界（长会话历史展开变慢时对存量日志执行，重启守护进程后生效）。三个能力一次只能选一个；默认只出清单（等价 `--dry-run`），执行必须显式 `--apply`。执行前先在同目录写带时间戳的备份，重写是原子替换；日志在读取之后被追加过则本轮放弃、原文件不动。重复执行幂等。
- `axon doctor --check store-io` 读运行态库的 WAL 体量、主库体量与放大率；`--verbose` 全量检查时自动附带这一项。运行态库未创建时如实报「无法检查」。事件合并计数是进程内静态量，独立 CLI 进程读到的恒为 0，因此计数为 0 时不输出该段，只显示 WAL 读数。
- `axon doctor --check` 可取 `invariants`（三条不变式一起）、`inv-2`（结论状态必须带终态类别）、`inv-7a`（`recovering` 会话必须有在途工作项）、`inv-7b`（`recovering` 不允许超时停留）。守护进程未运行或运行态库未建时这三项如实报「无法检查」，不是零行通过。
- 接续既有会话（`--continue`、`--session` 或同一会话的后续 turn）且未传 `--model` 时：只有会话仍在运行（上一轮还没收口）才沿用最近一轮的模型与思考强度，模型按**名称**匹配启用模型，同名的多条渠道交给渠道均衡重新选择；会话已完成、中断或失败后再继续，一律从 `agent.default_model` 与 `agent.reasoning_effort` 起步。本轮显式 `--model` 与 `--reasoning-effort` 永远最高优先，TUI `/model`、`/think` 的选择随该轮下传。
- `axon debug channel-metrics` 查询已持久化的渠道性能、缓存与连接指标。`--since-hours` 默认读取最近 24 小时，设置为 `0` 取消时间过滤；可用 `--model`、`--provider` 过滤，`--limit` 控制最多输出的渠道数。运行遥测按日分片持续落盘至 `~/.axon/data/channel-metrics`（常规样本日志输出由 `agent.log_level` 控制，过期分片由内置 Cron 自动清理）。
- 修改配置、删除会话、执行 Cron、生成图片、升级或写入 Memory 前，先确认目标和副作用，并在完成后读取回执或 status。
- 命令帮助中出现的 provider、传输、存储或后台行为属于配置和系统细节；Agent 只按命令帮助提供的当前参数执行，不自行构造隐藏设置。
