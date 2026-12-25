# Axon 配置与扩展

## 配置和模型

先定位并验证正在使用的配置：

```text
axon config path
axon config env-path
axon config validate
axon providers --help
axon models --help
```

- 用户指定 `--config`、provider 或 model 时，原样使用并在执行前检查帮助。
- 凭据使用环境变量或配置相邻的环境文件保存；只读取认证状态，不显示实际密钥。
- 改写配置前确认目标文件、变更内容和预期影响；写入后再次运行 `config validate`。

## 运行期开关（环境变量）

- `AXON_FILTER_STRATEGY`：`auto` / `minimal` / `aggressive`，控制 `read_file` 的结构化省略强度；启用省略时对应页面不产生 Hashline 快照（折叠区不可编辑，需按完整页重读）。
- **生效范围（实测）**：`axon run` 的回合由守护进程执行，因此运行期环境变量只设在当前 shell 里对 `axon run` **不生效**；需要写入 `~/.axon/.env`（守护进程的启动环境）并 `axon daemon restart`，才会随新一轮的工具 schema 与上下文下发。
- `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY`：出站 HTTP(S) 与 WebSocket 代理；环境变量按上述生效范围加载，Windows 未设置环境变量时自动读取系统代理（Internet Settings，500ms 进程内缓存，约半秒内生效），系统代理开关或端口变化无需重启 daemon；WebSocket 经 HTTP CONNECT 走 `http://` 代理，回环地址始终直连。

## Skill 与 MCP

```text
axon skills --summary
axon mcp list
axon mcp get <server-id>
```

- `axon skills --summary` 中的有效 Skill 才是可调用集合。Skill 是操作说明，不是远程动作接口。
- 需要外部能力时，Agent 直接在已下发的工具清单中确认可调用的 MCP 工具并调用该具体工具。
- 添加或移除 MCP，或进行 OAuth 登录和退出，都会改变运行环境，必须在用户要求范围内操作并随后检查状态。

### MCP OAuth（Streamable HTTP）

```text
axon mcp login <server-id>            # 生成授权 URL，不启动本地回调
axon mcp login <server-id> --browser  # 拉起浏览器并等待本地回调，成功后保存 token
axon mcp logout <server-id>           # 清除本地 token 与待完成会话
```

- 握手协商的 MCP 协议版本是 `2025-11-25`；授权元数据按 `401/403 challenge → endpoint 子路径 PRM → 站点根 PRM` 的顺序解析，实现参考 `2026-07-28` 草案的授权章节。
- 需要授权时 CLI 与 TUI `/mcp` 会直接给出登录引导；TUI 内用 `/mcp login <server-id>`，不会自动弹浏览器。
- 动态客户端注册结果按「授权服务器 + redirect URI」缓存在 `~/.axon/mcp-oauth/clients/`，同一授权服务器只注册一次。
- 凭据保存在 `~/.axon/mcp-oauth/`，只读取状态，不显示 token 值。

## 配置键全表

`axon config keys` 列出全部可编辑键及其类型；`axon config get <键>` 读取当前生效值，`axon config set <键> <值>` 写入，改写后运行 `axon config validate`。

### Agent 与子代理

| 键 | 作用 |
|---|---|
| `agent.default_model` | 主 Agent 默认模型，引用已配置 model 的 name 或 id |
| `agent.fast_model` | 快速委托模型，被子代理与快速委派使用 |
| `agent.reasoning_effort` | 主 Agent 默认模型的推理强度，仅作用于 `default_model` |
| `agent.log_level` | 日志级别：`trace`、`debug`、`info`、`warn`、`error` |
| `agent.max_subagent_threads` | 每个 run session 允许的最大子代理线程数 |
| `agent.max_subagent_active_turns` | 每个 run session 允许同时运行的子代理 turn 数 |
| `agent.primary_turn_max_concurrency` | Daemon 主 turn 同时处理的最大会话数（多会话并发上限） |

并发委派超过 `max_subagent_threads` 或活跃 turn 超过 `max_subagent_active_turns` 时，超额请求会当场被拒绝并在回执里直接写明原因，而不是排队等待。

### 渠道、记忆与网关

| 键 | 作用 |
|---|---|
| `channel_balancer.failure_threshold` | 连续失败达到该次数后熔断当前通道 |
| `channel_balancer.cooldown_ms` | 熔断后的冷却时间 |
| `channel_balancer.affinity_ttl_ms` | 同一任务复用通道亲和关系的时间 |
| `memory.embedding.enabled` | 是否启用长期记忆 embedding 检索 |
| `memory.embedding.model` | Memory 嵌入向量模型，引用顶层 model catalog 的 name 或 id |
| `memory.embedding.dimension` | 显式指定向量维度（正整数）；为 `0` 或省略时自动取模型目录的 `embedding_dimension`。维度变化后可用 `axon memory doctor --repair` 重建索引 |
| `remote.gateway.http_bind` | Gateway 单端口监听地址（同时提供 HTTP 面与 `/gateway/v1/ws`；绑定可路由局域网地址时自动启用 `_axon._tcp.local.` mDNS 发现；超管凭据环境变量固定为 `AXON_GATEWAY_API_TOKEN`，多 Key 文件固定为运行时根下 `data/gateway/auth-keys.json`） |
| `remote.tunnel.enabled` | 是否启用零配置内网穿透（默认 `false`，握手后内置并行 UDP P2P 打洞升级探测） |
| `remote.tunnel.relay_urls` | 中继节点 WebSocket 地址列表，支持逗号、换行或分号分隔 |
| `remote.push.enabled` | 是否启用移动端后台离线系统推送（默认 `false`） |
| `remote.push.relay_url` | 无状态 `axon-push-relay` HTTP/HTTPS 地址（APNs/FCM 转发用，Bearer 鉴权令牌固定读取 `AXON_PUSH_RELAY_TOKEN`） |
| `remote.push.default_privacy_mode` | 推送通知默认隐私模式：`redacted`（默认）或 `summary` |

### 语音

| 键 | 作用 |
|---|---|
| `voice.front_model` | 语音双脑前台模型，留空自动回退 `agent.default_model` |
| `voice.hot_words` | 自定义热词数组（单条 `1..=64` 字符、最多 200 条，建连时自动与工作区术语合并） |
| `voice.uplink_denoise` | 是否在服务端叠加本地神经降噪（默认 `false`） |
| `voice.asr_correction` | 是否在听写与无前脑直投模式下启用轻量纠错模型（默认 `true`，跳过低歧义超短口语；双脑对话由前脑直接结合术语还原意图） |
| `voice.end_silence_ms` | 云端 ASR 句末静音判停窗口（毫秒，`400..=3000`，默认 `1100`） |
| `voice.models[].boosting_table_id` / `correct_table_id` / `vocabulary_id` | 火山引擎热词表/替换词表 ID 与阿里百炼定制热词 ID（仅对应协议的 `asr` 模型保留） |
| `voice.models[].tone_tags` | TTS 支持的语气标签数组（支持 `标签：含义` 如 `[sad]：悲伤` 或裸标签，最多 32 条、单条 `1..=64` 字符，仅 `tts` 模型保留；运行时由当前生效 TTS 模型固定拼接到前脑上下文并按配置含义映射合成指令，留空不启用） |

### 地理位置

| 键 | 作用 |
|---|---|
| `location.enabled` | 是否启用地理位置上下文（默认 `false`；关闭时不采集硬件位置、不随消息携带位置、不发起逆地理编码请求） |
| `location.provider` | 逆地理编码地图服务商：`tencent`（默认，腾讯位置服务）或 `amap`（高德开放平台） |
| `location.tencent_api_key_env` | 腾讯位置服务 API 密钥环境变量名（默认 `TENCENT_MAP_API_KEY`，密钥存入配置相邻 `.env`） |
| `location.tencent_secret_key_env` | 腾讯位置服务签名密钥（SK）环境变量名（默认 `TENCENT_MAP_SECRET_KEY`，密钥存入配置相邻 `.env`；Key 在控制台启用签名校验时必填，留空则请求不签名） |
| `location.amap_api_key_env` | 高德开放平台 API 密钥环境变量名（默认 `AMAP_API_KEY`，密钥存入配置相邻 `.env`） |

网关位置管理面路由（均需 Bearer 鉴权）：

- `GET /api/v1/location/status`：返回当前 `enabled`、`provider`、`apiKeyEnv`、`apiKeyConfigured`、`secretKeyEnv`、`secretKeyConfigured` 及网关位置快照。
- `POST /api/v1/location/refresh`：强制重新采集并解析网关当前街道位置。
- `POST /api/v1/location/test`：按可选 `{"provider": "tencent" | "amap"}` 验证对应厂商 API 密钥连通性。
- `POST /api/v1/location/resolve`：校验硬件定位采样（拦截 IP 来源与 >500m 误差）并解析街道地址。

## 图片与外部扩展

- 图片生成、图片编辑或外部投递可能产生费用或副作用，应先取得用户明确意图；联网搜索等外部扩展能力统一通过 MCP 或 Skill 连接器（如 anysearch）处理。
- 修改 Daemon、Cron 或网关配置前，先运行对应的 `--help` 与 `status`/`list`，完成后以回执或 status 验证。
