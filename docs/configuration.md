# 配置指南

`axon setup` 通过交互式向导收集配置，并在确认后以受锁事务写入本机配置文件。

![Axon Setup 交互与配置提交](./images/axon-setup-flow.png)

本章介绍 Axon 的配置系统，覆盖 Provider、模型、环境变量、MCP、Skills、网关与 Memory 等配置项。

完整配置示例见仓库根目录的 [`config.example.toml`](../config.example.toml)、[`.env.example`](../.env.example)、[`mcp_stdio.example.json`](../mcp_stdio.example.json) 与 [`mcp_streamable_http.example.json`](../mcp_streamable_http.example.json)。

## 配置文件结构

Axon 使用以下用户级目录布局：

```text
~/.axon/
├── config.toml          # 用户级配置
├── SOUL.md              # 主代理的用户级角色与表达风格
├── AGENTS.md            # 跨工作地点生效的用户级规则
├── skills/              # 用户级 Skill
├── .mcp.json            # 用户级 MCP server 配置
├── .env                 # API Key 与 Secrets（不提交到 Git）
├── cache/               # 用户级缓存
├── data/                # Memory 与运行时数据
└── sessions/            # 用户级会话历史

.axon/                   # 项目级资产（可选）
└── config.toml          # 仅在显式 --config 时作为配置入口
```

`cache/`、`data/`、`sessions/` 等运行态数据默认始终写入用户级 `~/.axon/`，避免污染项目工作区。

## 配置项参考

以下字段均来自当前配置 schema；配置结构使用 TOML 的表（`[section]`）和数组表（`[[providers]]`、`[[models]]`）。

### Agent 与运行策略

| 配置项 | 类型 | 可选值/范围 | 默认值 |
| --- | --- | --- | --- |
| `agent.default_model` | 字符串 | 已配置模型的 `name` 或 `id`；有模型时不能为空 | `""` |
| `agent.fast_model` | 字符串 | 已配置模型的 `name` 或 `id`；有模型时不能为空 | `""` |
| `agent.reasoning_effort` | 字符串 | `none`、`minimal`、`low`、`medium`、`high`、`xhigh`、`max` | `"medium"` |
| `agent.max_subagent_threads` | 无符号整数 | `>= 1` | `16` |
| `agent.max_subagent_active_turns` | 无符号整数 | `>= 1` | `16` |
| `agent.primary_turn_max_concurrency` | 无符号整数 | `>= 1`；Daemon 主 turn 同时处理的会话上限，桌面保存配置后热生效 | `8` |
| `agent.auto_compaction_threshold` | 浮点数 | `0.0..=1.0` | `0.8` |
| `agent.post_turn_compact_threshold_percent` | 无符号整数（可省略） | `0..=100`；省略或 `0` 表示关闭 | 省略（关闭） |
| `agent.log_level` | 字符串 | `trace`、`debug`、`info`、`warn`、`error` | `"warn"` |

`agent.default_model` 是**没有更高优先级来源时**的兜底模型：优先级从高到低是「本轮显式模型」→「会话仍在运行时，最近一轮使用的模型」→ `agent.default_model`。本轮显式模型由入口在用户明确选择时随该轮下传（TUI 的 `/model`、桌面输入坞的模型选择器），优先级最高；桌面端还会把输入坞里选过的模型名称与思考强度记进客户端状态文件，新开会话时优先沿用它作为本轮显式模型，模型名称已不在 `[[models]]` 里时整份记录作废、回到配置默认值。未显式选择时，只有**会话仍在运行**（上一轮还没收口）才沿用最近一轮的模型，按模型**名称**匹配启用模型，同名的多条渠道交给渠道均衡重新选择；会话已完成、中断或失败之后再继续，一律从 `agent.default_model` 起步，不再继承历史模型。思考强度同一口径：本轮显式 → 运行中沿用最近一轮 → `agent.reasoning_effort`。

`[tui]` 当前为空配置段；视觉 MIME 与本地确认开关属于内部固定策略，不接受用户配置。

### Provider 目录

每个 `[[providers]]` 必须使用唯一的 `name`。`api_key` 与 `api_key_env` 二选一即可，直接配置的 `api_key` 优先级更高，生产环境建议只使用环境变量。

| 配置项 | 类型 | 可选值/范围 | 默认值 |
| --- | --- | --- | --- |
| `providers[].name` | 字符串 | 非空且全局唯一 | `""` |
| `providers[].enabled` | 布尔值 | `true`、`false` | `true` |
| `providers[].protocol` | 字符串 | `openai`、`openai-chatcompletions`、`anthropic`、`dashscope`、`volcengine-ark-multimodal` | `"openai"` |
| `providers[].base_url` | 字符串 | `http://` 或 `https://` URL | `""`；setup 会按协议推导 |
| `providers[].api_key_env` | 字符串 | 环境变量名或省略 | 无 |
| `providers[].api_key` | 字符串 | 非空密钥或省略 | 无 |
| `providers[].wire_transport` | 字符串 | `http`、`websocket` | `"http"` |
| `providers[].websocket_url` | 字符串 | `ws`、`wss`、`http`、`https` URL 或省略 | 省略；由 `base_url` 推导 |
| `providers[].enable_request_compression` | 布尔值 | `true`、`false` | `false` |
| `providers[].priority` | 32 位整数 | 数值越大越优先 | `0` |

`base_url` 的协议推导默认值为：`openai`/`openai-chatcompletions` 使用 `https://api.openai.com/v1`，`anthropic` 使用 `https://api.anthropic.com/v1`，`dashscope` 使用 `https://dashscope.aliyuncs.com/api/v1`，`volcengine-ark-multimodal` 使用 `https://ark.cn-beijing.volces.com/api/v3`。

### 模型目录

| 配置项 | 类型 | 可选值/范围 | 默认值 |
| --- | --- | --- | --- |
| `models[].name` | 字符串 | 任意字符串；为空时按 `id` 路由 | `""` |
| `models[].id` | 字符串 | 非空字符串 | `""` |
| `models[].provider` | 字符串 | 已配置 Provider 的 `name` | `""` |
| `models[].context_window` | 无符号整数 | 非 embedding 模型必须 `> 0`；embedding 模型可为 `0` | `128000` |
| `models[].max_output_tokens` | 无符号整数 | `> 0` 或省略 | `32768` |
| `models[].supports_vision` | 布尔值 | `true`、`false` | `true` |
| `models[].supports_embedding` | 布尔值 | `true`、`false` | `false` |
| `models[].embedding_dimension` | 无符号整数 | embedding 模型必须 `> 0`，其他模型必须为 `0` | `0` |
| `models[].requires_reasoning_content_on_assistant_messages` | 布尔值 | `true`、`false` | `false` |
| `models[].thinking_off_wire` | 字符串 | `protocol_default`、`thinking_type` | `"protocol_default"` |

`supports_embedding = true` 的模型只能使用支持 embedding 的 Provider 协议（`openai`、`openai-chatcompletions`、`dashscope` 或 `volcengine-ark-multimodal`）。

### 语音

语音配置独立成 `[voice]` 段，一期支持火山引擎（`volcengine-ark-multimodal`）与阿里百炼（`dashscope`）两家供应商，统一走双向流式 WebSocket，配好供应商与名下 ASR / TTS 语音产品即可用，保存配置或密钥后即时热生效，没有总开关也没有默认模型。同一角色的多个候选按「渠道优先级 → 模型优先级 → 渠道权重 × 模型权重 → 声明顺序」排序，运行时取第一个凭据齐全的候选。

| 配置项 | 类型 | 可选值/范围 | 默认值 |
| --- | --- | --- | --- |
| `voice.front_model` | 字符串或省略 | 已配置的启用非 embedding 模型名或模型 ID；作为语音前脑快答模型，省略时自动回退 `agent.default_model` | 无 |
| `voice.hot_words` | 字符串数组 | 最多 200 条、单条 `1..=64` 字符的自定义热词；建连时自动与工作区术语合并送往识别与前脑上下文 | `[]` |
| `voice.uplink_denoise` | 布尔值 | `true`、`false`（服务端是否叠加本地神经降噪） | `false` |
| `voice.asr_correction` | 布尔值 | `true`、`false`（在听写与无前脑直投模式下启用轻量文本模型纠错，跳过低歧义超短口语；双脑对话由前脑直接结合术语还原意图） | `true` |
| `voice.end_silence_ms` | 整数 | `400..=3000`，单位毫秒（云端 ASR 句末静音判停窗口） | `1100` |
| `voice.channels[].name` | 字符串 | 段内唯一，产品 `channel` 引用它 | `""` |
| `voice.channels[].enabled` | 布尔值 | `true`、`false` | `true` |
| `voice.channels[].protocol` | 字符串 | `volcengine-ark-multimodal`、`dashscope` | `"volcengine-ark-multimodal"` |
| `voice.channels[].base_url` | 字符串 | `ws://` 或 `wss://` 地址；火山引擎填 `wss://openspeech.bytedance.com` 自动补齐双向流式 ASR/TTS 端点（请勿使用 `https://ark.cn-beijing.volces.com/api/v3`） | `""` |
| `voice.channels[].api_key_env` | 字符串或省略 | 环境变量名，密钥只放 `.env`（默认 `ARK_KEY` / `DASHSCOPE_API_KEY`） | 无 |
| `voice.channels[].api_key` | 字符串或省略 | 直接密钥，优先级高于 `api_key_env` | 无 |
| `voice.channels[].priority` | 整数 | 数值越大越优先 | `0` |
| `voice.channels[].weight` | 无符号整数 | 同优先级组内权重 | `1` |
| `voice.models[].name` | 字符串 | 段内唯一 | `""` |
| `voice.models[].channel` | 字符串 | 必须引用已配置的 `voice.channels[].name` | `""` |
| `voice.models[].id` | 字符串 | 语音产品 ID 或上游 Resource-Id | `""` |
| `voice.models[].role` | 字符串 | `asr`、`tts` | `"asr"` |
| `voice.models[].voice` | 字符串 | 音色标识；`role` 为 `tts` 时必填，`asr` 留空 | `""` |
| `voice.models[].speech_rate` | 整数 | `-50..=100`，`0` 为默认（仅 `tts` 使用） | `0` |
| `voice.models[].priority` | 整数 | 数值越大越优先 | `0` |
| `voice.models[].weight` | 无符号整数 | 同优先级内权重，与渠道权重相乘后参与排序 | `1` |
| `voice.models[].boosting_table_id` | 字符串或省略 | 火山引擎自学习热词表 ID（仅 `asr` 使用） | 无 |
| `voice.models[].correct_table_id` | 字符串或省略 | 火山引擎云端替换纠错表 ID（仅 `asr` 使用） | 无 |
| `voice.models[].vocabulary_id` | 字符串或省略 | 阿里百炼定制热词 `vocabulary_id`（仅 `asr` 使用） | 无 |
| `voice.models[].tone_tags` | 字符串数组 | TTS 支持的语气标签清单（支持 `标签：含义` 如 `[sad]：悲伤` 或裸标签，最多 32 条、单条 `1..=64` 字符，仅 `tts` 使用；运行时由当前生效 TTS 模型固定拼接到前脑上下文并按对应含义映射合成指令，留空不启用） | `[]` |

完整可复制样例见 [`config.example.toml`](../config.example.toml) 的 `[voice]` 段。

也可用 `axon setup voice` 或交互式 `axon setup` 读写该段：省略写入参数时读取当前脱敏配置，指定 `--front-model`、`--channel`、`--protocol`、`--api-key`、`--model`、`--id`、`--role`、`--speaker`、`--remove-channel`、`--remove-model` 等参数时原子写入配置与 `.env` 密钥。详见 [`cli.md`](./cli.md)。

### 渠道负载均衡

| 配置项 | 类型 | 可选值/范围 | 默认值 |
| --- | --- | --- | --- |
| `channel_balancer.failure_threshold` | 无符号整数 | `>= 1` | `3` |
| `channel_balancer.cooldown_ms` | 无符号整数 | `>= 1`，单位毫秒 | `30000` |
| `channel_balancer.affinity_ttl_ms` | 无符号整数 | `>= 1`，单位毫秒 | `300000` |

渠道性能与连接遥测无独立开关，始终按 UTC 日期分片写入运行态 `data/channel-metrics/` 并由内置 Cron 自动清理，常规日志行输出由 `agent.log_level` 控制。

### 桌面通信网关

| 配置项 | 类型 | 可选值/范围 | 默认值 |
| --- | --- | --- | --- |
| `remote.gateway.http_bind` | 字符串 | 有效的 IP:端口地址（同时挂载 `/gateway/v1/ws` 与全部网关 HTTP 接口） | `"127.0.0.1:3143"` |

网关超管凭据环境变量固定为 `AXON_GATEWAY_API_TOKEN`（存放在配置相邻的 `.env`），多 Key 哈希文件固定落在运行目录下的 `data/gateway/auth-keys.json`。

### 零配置内网穿透

| 配置项 | 类型 | 可选值/范围 | 默认值 |
| --- | --- | --- | --- |
| `remote.tunnel.enabled` | 布尔值 | `true`、`false`；启用后 Daemon 主动向中继上线并受理加密穿透流量 | `false` |
| `remote.tunnel.relay_urls` | 字符串 | 一个或多个 `axon-relay` 地址（`ws://` 或 `wss://`，支持逗号、换行或分号分隔） | `""` |

穿透握手后默认自动并行探测 UDP P2P 直连升级，失败时无感保留中继隧道。

### 移动端离线系统推送

| 配置项 | 类型 | 可选值/范围 | 默认值 |
| --- | --- | --- | --- |
| `remote.push.enabled` | 布尔值 | `true`、`false`；开启后移动端无活跃订阅时触发后台离线系统推送 | `false` |
| `remote.push.relay_url` | 字符串 | 可选无状态 `axon-push-relay` HTTP/HTTPS 地址（APNs 与 FCM 转发使用；UnifiedPush 与 Webhook 可留空直投） | `""` |
| `remote.push.default_privacy_mode` | 字符串 | `redacted`（默认，隐藏正文，仅提示可用事件）或 `summary`（简短摘要） | `"redacted"` |

推送中继 Bearer 鉴权令牌固定从 `AXON_PUSH_RELAY_TOKEN` 读取；该项与 `remote.push.relay_url` 当前通过 `.env`、`config.toml` 或命令行配置，暂不在图形设置页展示。

Gateway 默认仅监听本机回环地址；对外提供服务时将 `remote.gateway.http_bind` 改到目标网卡（例如 `0.0.0.0:3143`）并放行端口，同 port 同时提供 HTTP 与 `/gateway/v1/ws` 接入，且自动按绑定网卡启用 `_axon._tcp.local.` mDNS 局域网发现（仅公开主机名、端口与协议版本，不包含任何密钥或令牌；回环地址会自动跳过广播）。

#### 网关凭据分两级

`AXON_GATEWAY_API_TOKEN` 是**超管凭据**：它既能访问全部业务路由，也能访问 `/api/v1/keys` 管理面。由超管签发出来的每把 Key 只能访问业务路由，调管理面一律 403。两级判定由鉴权层返回身份而不是布尔值，路由据此分级。

- 全局超管凭据只存在配置相邻的 `.env` 里，绝不落进客户端档案或系统凭据库副本；它一旦泄漏等于后端完全失守，应立即轮换。
- 多 Key 存储固定位于运行目录 `data/gateway/auth-keys.json`，只保存每把 Key 的独立盐与强哈希，带 label 与创建、最后使用时间；明文只在签发回执里出现一次。文件权限在 Unix 上为 0600。CLI 与 Daemon 共享这一份文件，Daemon 在每次鉴权、列表与写入前比对文件指纹后就地重载，因此 `axon gateway key create|revoke` 对下一次请求立即生效，不需要重启守护进程。
- 管理面只认 `Authorization` 头，不接受 `?api_token=` 查询串，否则超管凭据会留在各级访问日志与浏览器历史里。
- 本机连接档案与全局超管凭据共享同一环境变量通道；业务日常多端接入优先通过 `/api/v1/keys` 或 `axon gateway key create` 签发独立普通 Key。
- 吊销一把 Key 只影响该 Key 本身；长连接上的 401 会在下一次请求时暴露，届时客户端的连接胶囊会跟着变成凭据无效。

细节见 [安全基线](./security-baseline.md)。

### 图像、Memory 与 Skills

| 配置项 | 类型 | 可选值/范围 | 默认值 |
| --- | --- | --- | --- |
| `memory.embedding.enabled` | 布尔值 | `true`、`false` | `false` |
| `memory.embedding.model` | 字符串 | `supports_embedding = true` 模型的 `name` 或 `id`；启用时不能为空 | `""` |
| `skills.disabled` | 字符串数组 | 任意 Skill name | `[]` |

启用后向量维度直接取所选模型的 `embedding_dimension`，没有单独的全局维度配置；未启用或未匹配到模型维度时回落 `1024`；旧配置中残留的 `memory.embedding.dimension` 会被忽略。

### 地理位置上下文

| 配置项 | 类型 | 可选值/范围 | 默认值 |
| --- | --- | --- | --- |
| `location.enabled` | 布尔值 | `true`、`false`；开启后仅在发送消息时按需解析客户端与网关所在街道位置 | `false` |
| `location.provider` | 字符串 | `tencent`（腾讯位置服务）或 `amap`（高德开放平台） | `"tencent"` |
| `location.tencent_api_key_env` | 字符串 | 存放腾讯位置服务密钥的环境变量名（密钥放配置相邻 `.env`） | `"TENCENT_MAP_API_KEY"` |
| `location.tencent_secret_key_env` | 字符串 | 存放腾讯位置服务签名密钥（SK）的环境变量名（密钥放配置相邻 `.env`）；Key 在控制台选择「签名校验」时必填，留空则请求不带签名 | `"TENCENT_MAP_SECRET_KEY"` |
| `location.amap_api_key_env` | 字符串 | 存放高德开放平台密钥的环境变量名（密钥放配置相邻 `.env`） | `"AMAP_API_KEY"` |

开启后仅采信卫星、Wi-Fi 与蜂窝基站定位（自动过滤代理 IP 定位及误差大于 500 米的结果），在配置相邻 `.env` 中存入对应 API 密钥即可使用，默认关闭时不采集也不发送位置信息。也可用 `axon setup location` 或交互式 `axon setup` 读写 `[location]` 配置与相邻 `.env` 密钥（含腾讯签名 SK）。

完整可复制模板见仓库根目录的 [`config.example.toml`](../config.example.toml)。其中 `[channel_balancer]` 与 `[remote.*]` 配置段采用严格字段校验，出现未知或已移除字段时会直接拒绝加载；其余部分未声明字段保持忽略并在下次保存时丢弃。

### 子进程资源围栏

Axon 为 shell 工具启动的子进程设置 OS 级资源上限：Unix 用 `setrlimit`，Windows 用 Job Object。围栏是**内核硬边界**，不依赖静态命令黑名单；即使工具可直接执行，失控命令仍会被内核拒绝或终止。

| 环境变量 | 维度 | 默认值 | 单位 |
| --- | --- | --- | --- |
| `AXON_PROCESS_RLIMIT_FSIZE_BYTES` | 单个文件大小（Unix `RLIMIT_FSIZE`） | `4294967296` | 字节 |
| `AXON_PROCESS_RLIMIT_NPROC` | 进程数（Unix `RLIMIT_NPROC` / Windows `ACTIVE_PROCESS`） | `4096` | 个 |
| `AXON_PROCESS_RLIMIT_NOFILE` | 打开文件描述符（Unix `RLIMIT_NOFILE`） | `4096` | 个 |
| `AXON_PROCESS_RLIMIT_AS_BYTES` | 地址空间（Unix `RLIMIT_AS` / Windows `PROCESS_MEMORY`） | 不限制 | 字节 |

每个维度独立覆盖，取值为 `off` 或 `0` 时该维度不限制；非法取值回落到默认值而不是静默取消围栏。变量必须在启动 Axon 的 shell 中设置（`~/.axon/.env` 只用于 provider 凭据，其中的围栏变量不会被读取）：

```bash
# 临时关闭全部围栏，用于排查围栏本身导致的故障
AXON_PROCESS_RLIMIT_FSIZE_BYTES=off \
AXON_PROCESS_RLIMIT_NPROC=off \
AXON_PROCESS_RLIMIT_NOFILE=off \
axon run "…"
```

默认值的选取原则是「宽到不影响正常构建，紧到能阻断失控写入与进程爆炸」：`RLIMIT_FSIZE` 远高于单次构建产物量级；地址空间默认不限制，因为编译器在个别 crate 上会用到数 GiB。交互式终端会话（`tty: true`）使用单独一组更宽的限额（文件 8 GiB、进程数 16384、打开文件数 8192），因为它会自建并行作业编排。

`setrlimit` 只能**降低**硬限制，因此当容器或宿主已经给了更低的硬限制时，Axon 静默取两者的较小值而不是报错。各维度的平台落点如下：

| 维度 | Unix | Windows |
| --- | --- | --- |
| 单文件大小 | `RLIMIT_FSIZE`，超限进程被 `SIGXFSZ` 终止 | 无等价物，依赖输出归档上限 |
| 进程数 | `RLIMIT_NPROC`（对 root 不生效） | `JOB_OBJECT_LIMIT_ACTIVE_PROCESS` |
| 打开文件数 | `RLIMIT_NOFILE` | 无等价物 |
| 地址空间 | `RLIMIT_AS` | `JOB_OBJECT_LIMIT_PROCESS_MEMORY` |

交互式终端会话（`tty: true`）使用更宽的限额（文件 8 GiB、进程数 16384、打开文件数 8192），因为它会自建并行作业编排。Windows 的 ConPTY 会话无法绑定 Job Object，因此不做进程数与内存围栏。

### Soul

产品安装器会在 `~/.axon/SOUL.md` 不存在时从发行包的单一默认模板创建该文件。重复安装与升级只补齐缺失文件，不覆盖用户已经编辑的内容；程序本体统一安装在 `~/.axon/bin`（Windows 为 `%USERPROFILE%\\.axon\\bin`），配置与运行数据不由安装包接管。

主代理在每次模型请求前重新读取 `SOUL.md`，因此保存后的内容从下一次请求开始生效，无需重启会话。子代理不加载 Soul。文件不存在或内容为空时直接跳过，不影响请求执行。

`SOUL.md` 使用 `axon-soul/v1` 结构化格式（必填 YAML frontmatter 加可选正文），字段与校验规则见 [人格系统](./persona.md)。不符合该格式的文件不会被装配，回合继续并留下带字段路径的告警；可用 `axon persona validate` 就地校验。

Soul 以独立、可缓存的 session-stable user context 发送，不写入基础 system prompt。修改 Soul 只会更新该 session-stable 段的缓存标识，基础 system prefix 及其缓存命名空间保持稳定。轮后的人格状态保存在运行数据里，不影响该缓存段。

## 面向新用户的最小设置

大多数人只需要在 `axon setup` 中完成下面几项；协议、传输方式、上下文窗口、模型能力和路由权重由 Axon 根据供应商目录自动决定，不需要手工填写。

| 设置 | 作用 | 不设置时 |
| --- | --- | --- |
| 默认模型 | 决定 Personal Agent 的默认执行模型 | 使用配置中的第一个可用模型 |
| 模型密钥 | 让 Axon 能调用该模型 | 启动时提示缺少密钥 |
| 网络搜索密钥（可选） | 允许 Axon 查最新网页资料 | 不影响普通对话，只是不启用搜索 |

密钥只保存为环境变量引用或写入相邻 `.env`，不会出现在对话或常规状态报告中。首次运行 setup 自动生成的 Gateway API token 例外：仅在本次保存完成页明文展示，JSON 输出不会包含 token，后续重复运行不会轮换已有 token。只有确实需要更换供应商、模型或密钥时，才需要再次运行 setup。

### 配置加载顺序

未传全局参数 `--config` 时，所有 CLI 入口统一读取用户级 `~/.axon/config.toml`；当前目录中的 `.axon/config.toml` 不会隐式遮蔽用户配置。需要使用项目配置或测试配置时，必须显式传入 `--config <path>`。`--model`、`--reasoning-effort` 等命令参数只覆盖本轮对应值，其余未传参数继续使用所选配置文件中的默认值。

### 手工修改后的生效方式

`config.toml` 和相邻 `.env` 是本机配置事实来源。手工编辑后，后续 Axon 命令会重新读取并验证配置；修改失败时不会覆盖已经写入的文件。

## Provider 配置

Axon 支持 OpenAI-compatible、Anthropic、OpenRouter、本地模型（如 Ollama）以及多模型聚合平台。`enabled` 可省略，默认值为 `true`；设为 `false` 后，该 Provider 及其关联模型不会进入 CLI、TUI、图像生成或 Memory embedding 的运行时模型路由与模型目录。禁用只暂停使用，不删除 Provider、模型或密钥配置。

Provider 的 prompt cache、显式 cache breakpoint 和服务端会话状态能力由运行时根据 `protocol` 统一推导，不属于 `config.toml` 配置契约。用户配置中出现 `[providers.capabilities]` 或对应的 `supports_*` 字段属于未声明字段，会被忽略，不会改变运行时能力推导。

### OpenAI

```toml
[[providers]]
name = "openai"
enabled = true
protocol = "openai"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"

[[models]]
name = "gpt-4o"
id = "gpt-4o"
provider = "openai"
context_window = 128000
supports_vision = true
```

### Anthropic

```toml
[[providers]]
name = "anthropic"
enabled = true
protocol = "anthropic"
base_url = "https://api.anthropic.com/v1"
api_key_env = "ANTHROPIC_API_KEY"

[[models]]
name = "claude-sonnet-4-5"
id = "claude-sonnet-4-5"
provider = "anthropic"
context_window = 200000
supports_vision = true
```

### Structured Outputs 能力

普通 coding turn 的可选结构化输出契约（`structured_output`）由 wire adapter 映射为 OpenAI Responses `text.format`、OpenAI-compatible Chat Completions `response_format` 或 Anthropic Messages `output_config.format`。这不是独立 Provider 配置项，也不会创建另一条请求链。

具体模型和上游渠道必须实际支持对应协议的原生 Structured Outputs。Anthropic 官方支持范围从 Claude 4.5 及后续指定模型开始；OpenAI-compatible 聚合渠道即使接受普通 Chat/Responses，也可能拒绝 `response_format`。需要原生结构化输出的模型没有可用渠道时，请启用支持该能力的 Provider；`enabled=false` 的 Provider 不会作为隐式 fallback。

Provider 拒绝原生 `json_schema` 时，Axon 默认降级为 `PromptOnly`：把 JSON Schema 契约并入 system prompt 后按普通文本请求重试一次，不再发送任何原生结构化输出字段，并按 provider/协议/模型缓存降级结果，避免重复触发同样的拒绝。降级只改变格式约束的承载方式，返回内容仍由调用方按同一 schema 独立校验；能力错误本身会保留 provider、HTTP 状态、request id 与结构化错误。

### OpenRouter

```toml
[[providers]]
name = "openrouter"
protocol = "openai"
base_url = "https://openrouter.ai/api/v1"
api_key_env = "OPENROUTER_API_KEY"

[[models]]
name = "openrouter-auto"
id = "openrouter/auto"
provider = "openrouter"
context_window = 128000
supports_vision = false
```

### 本地模型（Ollama）

```toml
[[providers]]
name = "ollama"
protocol = "openai"
base_url = "http://localhost:11434/v1"
api_key_env = "OLLAMA_API_KEY"

[[models]]
name = "llama3.1-70b"
id = "llama3.1:70b"
provider = "ollama"
context_window = 128000
supports_vision = false
```

### DashScope 与火山方舟

DashScope 与火山方舟多模态接入分别使用 `protocol = "dashscope"` 与 `protocol = "volcengine-ark-multimodal"`。传输方式默认 HTTP；明确支持 WebSocket 的 Provider 可在配置中显式指定。

Provider streaming 的 WebSocket 当前只适用于 OpenAI Responses（`protocol = "openai-responses"`）。OpenAI-compatible Chat Completions 与 Anthropic Messages 即使配置了 WebSocket，也会自动降级为 HTTP；普通请求与自动压缩均遵循同一协议请求构造、缓存形状和状态清理闭环，不会发送不兼容的 Responses `previous_response_id`。

## 模型配置

`[[models]]` 只描述模型如何连接 provider，以及模型是否支持视觉或 embedding；不要在 `[[models]]` 内配置 `tier`、`reasoning_effort`、`service_tier`、`reasoning_summary` 或 `supports_tools`。

`max_output_tokens` 可省略，默认值为 `32768`；需要覆盖模型输出能力时可显式配置大于 `0` 的值。实际发送到上游以及用于自动压缩输出预留时，都会收敛到 `min(max_output_tokens, context_window / 4)`（当 `context_window` 为 `0` 时不裁剪）。

### 自动上下文压缩

`[agent].auto_compaction_threshold` 是 `0.0..=1.0` 的比例，默认值为 `0.8`。自动压缩阈值固定按当前模型的 `context_window × auto_compaction_threshold` 计算；Provider 请求不再额外建立独立的 `output_token_reserve` 发送门禁，避免出现两套口径。

自动压缩只依据 Provider 上报的当前请求上下文 usage：OpenAI Responses、Chat Completions 与 Anthropic Messages 均使用归一化后的 `current_context_tokens`。统计层的完整输入统一为 `total_input_tokens`，缓存命中率按 `cache_read_input_tokens / total_input_tokens` 计算。Provider 未返回有效 usage 时不触发自动压缩，不使用历史字符数或本地 token 估算兜底。

自动压缩在触发判断时选定的 `ChannelBalancedModel` 会贯穿整个压缩请求，阈值、摘要 Provider、输出上限和 replacement history 使用同一模型与渠道；渠道健康状态或亲和缓存变化不会在摘要阶段悄然改写上下文窗口语义。模型主动请求换窗（`builtin.new_context`）发生在同一 turn 内，沿用的仍是本轮已选定的渠道。

压缩替换历史时遵循 Codex 的保留顺序：保留稳定的 system/developer 与 session-stable 上下文，保留最近真实用户消息和压缩 checkpoint；动态工作区 Context 不会重新插入稳定缓存前缀，避免无关状态变化扩大 Prompt Cache 失配范围。压缩生命周期会展示 `0%`、`50%`、`100%` 阶段；完成摘要只报消息数与耗时，不呈现换窗前后 token 读数——这类读数只认 Provider 实测，而新窗口在换窗瞬间还没有请求。摘要和 checkpoint 输出统一限制为模型 `context_window / 8`，并取配置 `max_output_tokens` 的较小值。

换窗提交不再用本地 token 估算复查「新窗口是否仍超线」，只要求自动路径的消息数取得收敛（新窗口消息数少于旧窗口）；窗口体量以 Provider 上报的当前上下文为准。

压缩 replacement history 会先做 Provider 工具历史归一化，再按工具单元分配尾部预算。已结算的 assistant tool call 与对应 tool result 必须整组保留或整组淘汰；活动 tool call 会连同稳定的中止回执保留，并继续由 canonical checkpoint 记录其调用 ID。提交前会拒绝重复 call、孤立 result 或未配对 call，避免把结构损坏的投影发布给 Provider。

`[agent].post_turn_compact_threshold_percent` 控制 **turn 收口后的主动换窗**：本轮拿到最终答复、没有待续工具调用、也没有排队的会话输入时，如果 Provider 实测的当前上下文占模型窗口的比例达到该阈值，就直接执行一次换窗，让用户离开后下一次对话从一个很小的上下文开始。省略默认关闭，`0` 同义于关闭。它与 `auto_compaction_threshold` 分工不同：后者管「请求发出前是否必须换」，前者管「turn 已经结束、用户可能马上离开时要不要提前换掉」。与自动压缩一致，这里只认 Provider 上报的实测 usage，没有实测读数时不触发。换窗失败只记录告警，不改变已完成 turn 的结果。

摘要请求或完整性门禁失败时，Axon 会记录当前模型可见历史的指纹。同一视图不重复发起压缩；Provider 产生新消息、工具回执或其他历史变化后，下一安全 turn 才恢复尝试，避免持续产生相同失败事件。

Context Compaction timeline 使用独立锁文件串行化跨线程和跨进程 JSONL 追加，单次写入完整记录；读取时允许丢弃进程中断留下的末尾半行，不会因单条尾部损坏而丢失此前的压缩审计记录。timeline 持久化失败会向上传播，避免装配器静默报告成功。

### 思考强度

`agent.reasoning_effort` 可配置 `none`、`minimal`、`low`、`medium`、`high`、`xhigh`、`max`：

- OpenAI 协议接受 `none` 至 `max`。
- Anthropic 协议接受 `low` 至 `max`。
- 切换到能力集合更窄的协议时，协议外的合法档位会静默省略。
- 具体模型可能只支持协议集合的一部分；模型明确返回 effort 不支持时，Axon 会按该协议由高到低重试并缓存当前进程内的可用档位。

### 视觉与 Embedding

```toml
[[models]]
name = "text-embedding-3-large"
id = "text-embedding-3-large"
provider = "openai"
context_window = 8192
supports_vision = false
supports_embedding = true
embedding_dimension = 3072
```

### 模型切换

临时切换：

```bash
axon run --model gpt-4o-mini "任务"
```

持久切换：

```bash
axon setup --non-interactive --model claude-sonnet-4-5
```

模型的关闭思考写法（DeepSeek 与火山方舟需要 `thinking_type`）：

```bash
axon setup --non-interactive --model deepseek-flash --thinking-off-wire thinking-type
axon setup --non-interactive --model deepseek-flash --clear-thinking-off-wire
```

重置与清除配置：

```bash
# 重置 Provider 及其所属模型
axon setup --non-interactive --reset-provider openai

# 重置 Agent 模型槽与推理强度
axon setup --non-interactive --reset-agent-models

# 清除指定字段
axon setup --non-interactive --clear-websocket-url --clear-api-key
```

## 工具执行策略

工具执行不需要配置审批策略，也不会等待 TUI、非交互 CLI 或 Guardian 的人工确认。每次调用只产生 `Allowed` 或 `Forbidden`：`Allowed` 直接进入执行链，`Forbidden` 拒绝执行并保留结构化原因。

## 环境变量

完整变量列表见 [`.env.example`](../.env.example)。常用变量：

| 变量 | 用途 |
|------|------|
| `OPENAI_API_KEY` | OpenAI |
| `ANTHROPIC_API_KEY` | Anthropic |
| `OPENROUTER_API_KEY` | OpenRouter |
| `ARK_KEY` | 火山引擎方舟（豆包双向流式 ASR / TTS 与多模态） |
| `DASHSCOPE_API_KEY` | 阿里百炼（DashScope 双向流式 ASR / TTS 与多模态） |
| `AXON_LOG_LEVEL` | 日志级别：`trace` / `debug` / `info` / `warn` / `error`（`trace` 等价 `debug`），优先于 `[agent].log_level` |
| `AXON_LOG_FILE` | 日志输出文件路径；设置后固定写该文件，不再按日期滚动，留空则滚动写入 `<root>/data/logs/axon-<日期>.log` |
| `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY` | 出站 HTTP(S) 代理；环境变量优先，Windows 未配置环境变量时自动读取系统代理 |
| `AXON_CONTEXT_COMPRESSION_THRESHOLD` | 上下文自动压缩阈值（0.0 到 1.0） |
| `AXON_SESSION_AUTOSAVE_INTERVAL` | 会话自动保存间隔（秒） |
| `AXON_PROCESS_RLIMIT_FSIZE_BYTES` | 子进程单文件大小上限（字节），`off` 或 `0` 表示不限制 |
| `AXON_PROCESS_RLIMIT_NPROC` | 子进程数上限，`off` 或 `0` 表示不限制 |
| `AXON_PROCESS_RLIMIT_NOFILE` | 子进程打开文件数上限，`off` 或 `0` 表示不限制 |
| `AXON_PROCESS_RLIMIT_AS_BYTES` | 子进程地址空间上限（字节），默认不限制 |
| `AXON_CLIENT_ROOT` | 桌面端客户端数据根，覆盖默认的 `$HOME/.axon-desktop`；不得指向后端运行时根之内 |
| `AXON_RUNTIME_ROOT` | 后端运行时根，覆盖默认的 `$HOME/.axon`；只影响后端与草稿历史定位 |

出站 HTTP(S) 与 WebSocket（`ws` / `wss`）请求按 `HTTP_PROXY` / `HTTPS_PROXY` → `ALL_PROXY` → Windows 系统代理的顺序选择代理；`NO_PROXY` 非空时作为绕过列表，否则沿用 Windows 的代理例外列表。Windows 系统代理以 500ms 进程内缓存按需刷新，运行中的 daemon 与桌面端无需重启即可跟随系统代理的开关与端口变化（约半秒内生效）；回环地址（`localhost` / `127.0.0.1` / `::1`）始终直连。WebSocket 经 HTTP CONNECT 隧道转发，暂仅支持 `http://` 代理地址；系统代理中的 SOCKS 项暂不启用。

### 两个根互不推导

后端运行时根（`AXON_RUNTIME_ROOT` 或默认 `$HOME/.axon`）与桌面端客户端数据根（`AXON_CLIENT_ROOT` 或默认 `$HOME/.axon-desktop`）是平级的两个目录，任一变量都不得改变另一方的解析结果：

```text
AXON_CLIENT_ROOT（桌面端数据根，最高）
  > 默认位置：Windows %USERPROFILE%\.axon-desktop
               macOS  $HOME/.axon-desktop
               Linux  $HOME/.axon-desktop
AXON_RUNTIME_ROOT（后端运行时根）
  > 后端默认 $HOME/.axon
```

客户端数据根存放桌面端自己的状态与暂存数据：`desktop-state.v2.json`（连接档案、工作区与会话投影，以及输入坞最近选过的模型名称与思考强度）、`attachments/`、`logs/desktop-ui-failure.jsonl` 与云档案的输入历史（按档案 id 分文件）。后端运行时根继续存放 `config.toml`、配置相邻的 `.env`、`data/`、`skills/`、`.mcp.json`、`SOUL.md` 与 `AGENTS.md`；本机档案的输入历史仍是后端根下的 `data/runtime/draft_history.jsonl`，与 TUI 共用同一份文件。

`AXON_CLIENT_ROOT` 指向后端运行时根之内时会被忽略并退回默认位置，因为那会把桌面端状态写进 daemon 的运行态目录。

历史版本把客户端数据放在别处（平台应用数据目录、短暂的 `~/.axon/client`，以及后端根下的 v1 状态 `~/.axon/desktop-state.json`）。代码不做自动迁移：需要保留旧数据的人由管理员手工跑一次一次性迁移脚本（不随仓库与发行包交付）。脚本语义固定为：默认只打印计划，加执行开关才复制，复制后逐字节校验，旧文件保持原样；目标已有 v2 时可显式选择「以 v1 为准」，此时先把现有 v2 改名备份，再放入 v1，由桌面端在下次启动完成 v1 到 v2 的格式迁移。

首字链路性能遥测仅在 `config.toml` 的 `[agent].log_level = "trace"` 时启用。`AXON_LOG_LEVEL=trace` 仍可临时提高日志详细度，但不会开启遥测；修改配置后需重启当前 CLI 或 Daemon 进程。

## MCP 服务器配置

MCP server 只从用户级与当前 Workspace 配置加载：

```text
~/.axon/.mcp.json
<workspace>/.mcp.json
```

### stdio

```json
{
  "mcpServers": {
    "filesystem": {
      "type": "stdio",
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "/path/to/workspace"],
      "cwd": "/path/to/workspace"
    }
  }
}
```

### Streamable HTTP

```json
{
  "mcpServers": {
    "remote": {
      "type": "streamable_http",
      "url": "https://mcp.example.com/mcp",
      "bearerTokenEnvVar": "MCP_TOKEN",
      "headers": {}
    }
  }
}
```

`bearerTokenEnvVar` 只保存环境变量名，运行时读取变量值并生成 `Authorization: Bearer <token>`；配置、CLI JSON 输出和资源投影都不会输出 token 原文。

端点返回 401，或返回 403 且声明 `error="insufficient_scope"` 时，Axon 按 MCP 授权流程（协商版本
`2025-11-25`，实现参考 `2026-07-28` 草案）进入 OAuth 闭环：CLI 与 TUI `/mcp` 会给出 `axon mcp login <server>` / `/mcp login <server>` 引导，凭据与动态注册结果保存在 `~/.axon/mcp-oauth/`。完整流程（元数据发现、客户端注册优先级、scope 选择、issuer 校验）见 [MCP 集成](./mcp.md)。

server 名会规范化为小写下划线形式的稳定 `server_id`。User 配置优先于 Workspace 配置；User 已提供同名或规范化后同 ID 的 server 时，不再加载 Workspace 项。详细说明见 [MCP 集成](./mcp.md)。

## Skills 配置

Skills 搜索路径（按优先级）：

1. `~/.axon/skills/`：用户级 Axon Skills
2. `<workspace>/.axon/skills/`：Workspace 级 Axon Skills

每个根目录只扫描直接子目录中的 `SKILL.md`。User Skill 优先于 Workspace Skill，同名项只加载 User 版本。仓库中的 `docs/skills/` 不参与运行时扫描。frontmatter 至少需要字符串 `name` 与 `description`；额外字段可用于兼容其他 Skill 生态，但 Axon 不把它们解释为权限、依赖或执行配置。详细说明见 [Skills](./skills.md)。

## 显式项目配置

项目需要独立配置时，可在项目根目录创建 `.axon/config.toml`，并在命令中显式指定：

```bash
axon --config ./.axon/config.toml run "分析当前项目"
```

显式配置文件必须是完整、可独立校验的 Axon TOML 配置，不会与用户配置隐式合并，避免仓库文件意外遮蔽用户配置。

## 网关监听与凭据

Gateway 是 Daemon 对桌面端与外部系统暴露的 HTTP 与 WebSocket 单端口入口。配置文件只保存监听地址与穿透/推送设置，凭据统一写入配置相邻 `.env` 的 `AXON_GATEWAY_API_TOKEN`（与桌面端设置的「配置管理员密钥」同一份数据）：

```toml
[remote.gateway]
http_bind = "127.0.0.1:3143"

# 需要局域网或外部网络访问时，可改为 0.0.0.0:3143 或 IPv6 的 [::]:3143；
# 暴露范围由部署方防火墙决定，单端口同时服务 HTTP 与 /gateway/v1/ws。

[remote.tunnel]
enabled = false
relay_urls = "wss://relay.example.com/relay/v1/ws"
```

完整命令与状态机见 [CLI 参考](./cli.md) 的 daemon 与 cron 部分。

## Memory

Memory 以 Markdown 文件为唯一权威来源：个人记忆位于 `$HOME/.axon/memory/cards/` 下；普通仓库的工作区记忆位于仓库主工作区根的 `.axon/memory/cards/` 下（同仓库不同分支/子目录共享）；在 `$HOME/.axon` 内写入的工作区记忆归入 `$HOME/.axon/workspace-memory/cards/`。加速索引位于各记忆目录的 `.index/` 下。检索参数与内部批次由运行时管理，不暴露线程扫描数、固定候选数、治理扫描容量或作业总 timeout 等伪配置。自动召回范围是「个人记忆 + 当前工作区记忆」（子代理与群聊等非私密场景不会带出个人记忆），召回数量由当前模型的 `context_window` 与统一 Context Budget 决定；CLI 的 `--limit` 只表示用户显式请求的展示或操作范围。

长期记忆默认不按 TTL 自动过期。时间衰减按类型区分基准半衰期：画像与偏好约 365 天、知识与流程约 180 天、经验约 60 天；半衰期会根据成功/失败反馈在 14 到 365 天内动态伸缩。`consolidate` 维护会把极低活性卡片归档、自动合并同主题碎片卡（归档结果可从「已归档」列表恢复），而 `forget` 会把指定卡片移入 `.trash/` 回收目录（30 天内可人工恢复）。旧版 `data/memory/memory.db`、`tantivy/` 与 `hnsw.idx` 不再被读取，也不会被自动删除，确认迁移完成后请手工清理。

## 配置验证

```bash
# 默认只读诊断：配置、Provider、IPC、服务和数据完整性
axon doctor

# 需要自动修复时显式开启
axon doctor --fix
```

## 下一步

- [Provider 与模型](./providers.md)：Provider 管理与连通性探测命令。
- [MCP 集成](./mcp.md)：MCP 协议与外部 server 集成。
- [Skills](./skills.md)：可复用工作流。
