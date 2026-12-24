# Axon HTTP 接口

本文件只描述已安装 Axon 在运行态暴露的 HTTP 接口：监听地址、鉴权、路由、报文体与错误码。所有取值以当前实例的实际响应为准：先 `axon config get <key>` 读取监听与凭据名，再用真实请求核对状态码与响应体。

## 两个 HTTP 面

| 面 | 监听地址 | 由谁提供 | 方法 |
|---|---|---|---|
| Gateway HTTP | `remote.gateway.http_bind`（`axon config get remote.gateway.http_bind`） | Daemon 常驻，随 Daemon 启动 | `GET` / `POST` / `DELETE` |
| headless server | `axon serve --host <host> --port <port>`（默认 `127.0.0.1:3000`） | 手动启动的前台进程 | 仅 `GET` |

- 两个面互相独立：Gateway 属于 Daemon，Daemon 停止时该面不可达；`axon serve` 是独立进程，不依赖 Daemon。
- Gateway 的 WebSocket `/gateway/v1/ws` 直接挂在 `remote.gateway.http_bind` 同端口运行，HTTP 与 WS 使用同一个监听地址。

## 鉴权

Gateway 统一使用 API token，两条通道任一命中即通过：

```text
Authorization: Bearer <token>
<path>?api_token=<token>      # 供无法配置 HTTP header 的发送方使用
```

- token 环境变量固定为 `AXON_GATEWAY_API_TOKEN`；Daemon 先读进程环境，再读配置相邻的 env 文件（`axon config env-path`）。
- **两档凭据独立启用**：没配 `AXON_GATEWAY_API_TOKEN` 时，只要 `data/gateway/auth-keys.json` 里有可用 Key，鉴权器照样成立（此时超管身份不可获得，管理面只回 401/403）；两者都没有才按「无凭据」处理，除 `POST /gateway/v1/pair/redeem` 凭一次性配对令牌兑换外，Gateway 路由一律返回 401（fail-closed）。
- 普通 Key 与超管 token 走同一条 Bearer 校验入口。CLI（`axon gateway key create` / `revoke`）在另一个进程里改写同一个存储文件，Daemon 在下一次请求前比对文件指纹（修改时间 + 长度）后就地重载，签发与吊销都无需重启。
- 查询串通道不做百分号解码：token 必须由 URL 安全字符构成，否则视为未提供。
- `axon serve` 用 `--auth-token-file <path>` 指定 token 文件，文件内容为 token 原文，长度 16 到 4096 字节；绑定非 loopback 地址时必须提供该文件；`GET /v1/health` 免鉴权。
- 只读取认证状态，不打印、不记录 token 原文。

## Gateway 路由

| 方法与路径 | 用途 |
|---|---|
| `POST /gateway/v1/events` | 通用外部事件，`sourceChannel` 由报文体指定，不调用 provider 解析脚本 |
| `POST /gateway/v1/events/<provider>` | 已完成归一化的 provider 信封，报文体即解析脚本的输出契约 |
| `POST /gateway/v1/events/<provider>/raw` | provider 原生报文，交给该 provider 的解析脚本归一化 |
| `POST /gateway/v1/notifications` | 提交一条通知；`wake=false` 只落库并发布 `wire_event`，不创建回合；`wake=true` 额外派生一轮独立的系统唤醒回合 |
| `GET /gateway/v1/notifications?sessionId=<id>&limit=<n>` | 按会话列出未撤回、未过期的通知，按到达时间倒序；`limit` 缺省 50、上限 200 |
| `DELETE /gateway/v1/notifications/<notificationId>?sessionId=<id>` | 撤回一条通知；幂等，重复撤回不报错 |
| `GET /gateway/v1/interactions/<interactionId>` | 查询指定交互的处理结果 |
| `POST /gateway/v1/pair/redeem` | 凭一次性 `pairToken`（可选 `deviceName`、`deviceTag`、`deviceModel`、`requestId`、`platform`、`osVersion`、`appVersion`）兑换普通 Key（`id`、`label`、`plaintext`、`createdAtMs`），免预先 Bearer Token，单次核销即失效；`requestId` 为客户端生成的幂等键（1–64 位字母、数字、`-`、`_`），同一兑换动作在配对码有效期内重试时回放同一签发结果、不再新签 Key，缺省则保持一次性语义；`label` 取 `deviceName`（未上报时回落会话预设标签，不加前缀），`deviceTag` 与 `deviceModel` 分别作为设备标签与型号随 Key 落盘（`deviceTag` 独立上报，不取 `deviceName` 的值；超过 64 字符或含控制字符时按未上报处理），客户端信息随 Key 落盘 |
| `/api/v1/...` | 扩展路由族，见下节 |

`POST` 的硬性要求：

- 必须带 `Content-Type: application/json`，否则 415；
- 必须带 `Content-Length`，否则 411；
- 请求头上限 16 KiB，报文体上限 300 MiB；大内容不在传输层裁剪，而是在进入事件流之前按预算落归档（见 `docs/tool-schema.md`）；
- 受理成功返回 `202` 与回执 JSON，字段为 `interactionId`、`accepted`、`deduplicated`。

### 通知入口

`POST /gateway/v1/notifications` 的报文体同样使用 camelCase 且拒绝未知字段：

```json
{
  "notificationId": "codex-task-20261205-3",
  "sessionId": "<session-id>",
  "workspaceId": "<workspace-id>",
  "source": { "channel": "cli-delegation", "tool": "codex", "taskId": "20261205-..." },
  "title": "Codex 进度",
  "summary": "Rust release 编译完成",
  "status": "running",
  "icon": "tool/codex",
  "wake": false,
  "observedAtMs": 1796467943361,
  "expiresAtMs": 1796554343361,
  "correlationKey": "task:20261205-184246",
  "progress": { "current": 3, "total": 6, "label": "替换版本目录" },
  "links": [{ "label": "安装日志", "href": "file:///..." }]
}
```

- `notificationId`、`sessionId`、`source.channel`、`title`、`summary`、`observedAtMs` 必填；`workspaceId` 为空时按会话归属补齐，非空时必须是该会话所属 Workspace。
- `status` 取 `info` / `running` / `success` / `warning` / `error`，缺省 `info`；`icon` 支持三种形态：`tool/<名字>`（名字只允许小写字母、数字、下划线、连字符，≤32 字符；端侧按名字查注册表，未登记回退通用工具图标）、`check` / `alert` / `clock` / `info`，或图片来源（`http(s)` 地址 ≤2048 字符、本机绝对路径 ≤1024 字符；`data:`、`file://` 与相对路径拒绝），缺省 `info`。
- `wake` 缺省 `false`。`false` 只落库并发布 `wire_event`；`true` 额外派生一轮 `notification-wake:` 来源的独立回合，回合正文以「系统通知：」开头。
- `links[].href` 只接受 `http://`、`https://`、`file://`、`axon://` 前缀。
- 同一会话 `notificationId` 重复提交会覆盖摘要、状态、进度与链接，不新增记录；提交成功返回 `202 {"notificationId":"...","accepted":true}`。
- 列表返回 `{"notifications":[...]}`，每项在通知字段之外带 `sessionId`、`workspaceId`、`source` 与可选 `expiresAtMs`。撤回返回 `{"notificationId":"...","dismissed":true}`。

通知入口的稳定错误码：`invalid_json`（400，JSON 或字段形状错误）、`invalid_event`（400，字段取值不合规）、`session_missing`（404，目标会话不存在）、`workspace_mismatch`（409，会话不属于该 Workspace）、`event_expired`（410，已过期）、`rate_limited`（429，同一会话提交过于频繁，默认每 60 秒 60 条）、`gateway_unavailable`（503，通知服务未装配或持久化失败）。

### 通用事件报文体

字段为 camelCase，未知字段被拒（`400`）。

```json
{
  "sourceChannel": "jira",
  "eventId": "AX-1024",
  "workspaceId": "<workspace-id>",
  "sessionId": "<session-id>",
  "observedAtMs": 1730000000000,
  "expiresAtMs": 1730086400000,
  "content": "事件正文",
  "replyChannel": "jira",
  "replyDestination": "AX-1024",
  "localFiles": [],
  "model": "",
  "reasoningEffort": ""
}
```

- `sourceChannel`、`eventId`、`observedAtMs`、`expiresAtMs`、`content`、`replyChannel`、`replyDestination` 必填；时间戳为毫秒。
- `workspaceId` 省略或仅空白时由服务端解析默认 Workspace；显式给出时必须已注册，否则整条事件被拒。
- `sessionId` 可省略；给出时表示这一轮落进该已登记会话，其归属必须与 `workspaceId` 一致。桌面工作台提交时携带当前打开的会话；省略时服务端按 `workspaceId` 新建一条主会话；外部 webhook 两者都不给，落到服务端固定会话。
- `client` 可省略；给出时表示按下发送的一端（`cli`、`desktop`、`tui`、`app`、`cron`、`webhook` 或自定入口名）。省略时按 `sourceChannel` 标注：会话历史逐轮显示的就是这个值，因此第三方 webhook 的事件显示为它自己的渠道名，不会冒充桌面或 CLI。
- `localFiles` 为本地附件的绝对路径数组，可省略；单条事件最多 15 个，每个路径必须是真实存在的文件。超限或路径不可读时整条事件被拒（`403 event_rejected`，`reason` 分别为 `attachments_too_many` 与 `attachment_unreadable`）。
- `model` 可省略；给出时表示这一轮显式使用该模型（引用已配置模型的 `name` 或 `id`）。它优先于「运行中会话最近一轮的模型」与 `agent.default_model`，空白值按未指定处理。桌面工作台在输入坞改过模型时才填它。
- `reasoningEffort` 可省略；给出时表示这一轮显式使用该思考强度（`none`、`minimal`、`low`、`medium`、`high`、`xhigh`、`max`），优先于「运行中会话最近一轮的强度」与 `agent.reasoning_effort`，空白值按未指定处理。它与 `model` 同源同生命周期：只作用于该轮，不写回配置，桌面工作台与 TUI 在会话内改过档位时才填它。
- `clientLocation` 可省略；客户端按需上报硬件地理位置，必填 `latitude`、`longitude`、`source`（`satellite` / `wifi` / `cellular` / `unknown`）、`capturedAtMs`，可选 `accuracyMeters`、`cachedAddress`、`cachedProvider`、`clientKind`（`desktop` / `app`）。其中的 `localLoopback` 标记一律由网关入站层根据连接回环状态覆写，不信任客户端自报。
- `sourceChannel` 为 `desktop` 时提交方同时给出显式 `workspaceId`。

### provider 路由的前置条件

`/gateway/v1/events/<provider>` 与 `/gateway/v1/events/<provider>/raw` 要求该 provider 已在运行根的 `events/<provider>/` 目录中配置（目录名即 provider 名，其中解析脚本 `parser.py` 必填、`sop.md` 可选）。未配置时返回 `404`。

解析脚本的进程退出码即判定：`0` 放行；`2` 表示按业务纪律主动丢弃该事件，网关以 `400 event_filtered` 回执并在运行日志按 `WARNING` 记 `[gateway-events] provider=<名> 事件被丢弃：<原因>`（默认 `warn` 级别可见，便于排查「请求到了但没入账」），调用方不得重试；其余非零一律视为脚本故障，按 `502 event_script_failed` 处理。

### 扩展路由族（`/api/v1`，全部需要鉴权）

本前缀下**不存在免鉴权面**：鉴权在路由层无条件执行，adapter 拿不到豁免权。凭据有两个通道，`/api/v1` 业务路由任一命中即通过：`Authorization: Bearer <token>`，或 `?api_token=<token>`。管理面（`/api/v1/keys` 与 `/api/v1/keys/pair`）只认 `Authorization` 头，不接受查询串，且只接受超管凭据（普通 Key 返回 403）。

连接与运行态（桌面端的连接档案经此判定可用能力）：

| 方法与路径 | 用途 |
|---|---|
| `GET /api/v1/meta` | 协议版本与能力位。顶层恰好五个字段：`protocolVersion`（未识别时客户端应提示升级客户端）、`capabilities`（固定 12 个键：`files`、`dirs`、`attachments`、`config`、`secrets`、`providers`、`mcp`、`skills`、`documents`、`system_status`、`service_control`、`terminal`，缺键或多键都视为协议不合规）、`serverTimeMs`、`uploadLimitBytes`（文件本身上限，64 MiB）、`superAdmin`（本次请求所用凭据是否为全局 token）。不返回构建版本、主机名与路径 |
| `GET /api/v1/system/status` | 运行态只读快照：`serverTimeMs`（与 `/meta` 同源，二者相差超过 1 秒即判 `/meta` 不可信）、`buildVersion`、`httpPort` 与 `webSocketPort`（单端口模式下两者同值，解析不出时为 `null`）、`lease`（`active` / `expiresInMs` / `owner`，取不到时为 `null`）、`queueDepth`、`remoteAdapters`、`uptimeMs` |
| `GET /api/v1/sessions?workspace=<id>&include_archived=<bool>` | 运行态会话清单，按置顶优先、再按最近活动倒序。字段：`sessionId`、`title`（优先取服务端已生成的会话标题；尚未生成时回落到该会话首条入站消息的首个非空行）、`status`、`pinned`、`archived`、`workspaceId`、`lastActivityAtMs`、`turnCount`、`totalActiveMs`、`ttftP50Ms`、`ttftMaxMs`、`openJobCount`、`pendingQuestionCount`（该会话处于 pending 或 suspended 的待答提问数）。`include_archived` 默认 `false` |
| `POST /api/v1/sessions` | 新建空会话。报文体 `{"workspaceId":"<id>","cwd":"<dir>","title":"<标题>"}`（后两项可省），返回 `{"sessionId":"session-<uuid>","workspaceId":...,"createdAtMs":...}`。只登记运行态行，第一条消息到来才产生事件 |
| `PATCH /api/v1/sessions/<sessionId>` | 更新置顶与归档。报文体 `{"pinned":<bool>,"archived":<bool>}`，字段均可省但不可全空（全空 400 `empty_patch`）；会话不存在 404 `session_not_found` |

配置类（桌面端的设置页经此读写，不再直连本机文件）：

| 方法与路径 | 用途 |
|---|---|
| `GET /api/v1/config` | 配置聚合视图：配置文本、键规格、扁平取值与供应商 / 模型清单。桌面的 `config_read` 与 `config_apply_values` 都从这里取当前真值 |
| `GET /api/v1/config/schema` | `specs`：配置键的权威规格 |
| `PUT /api/v1/config` | 联合写入，按 `mode` 分派：`{"mode":"text","tomlContent":"..."}` 全文写入（服务端校验后落盘）、`{"mode":"values","values":{...}}` 逐键应用、`{"mode":"resetKey","key":"..."}` 恢复默认、`{"mode":"validate","tomlContent":"..."}` 只校验不落盘。未知 `mode` 返回 400 `invalid_mode` |
| `GET /api/v1/secrets/status?name=<变量名>` | `{"name":..., "configured":bool}`；缺 `name` 返回 400 |
| `PUT /api/v1/secrets` | `{"name":"...","value":"..."}` 写入配置相邻 `.env`；`value` 为空表示清空。响应与日志都不回显明文 |
| `POST /api/v1/providers/discover` | 上游模型发现，报文体与桌面端「探查模型」入参同构 |
| `GET /api/v1/mcp/config` / `PUT /api/v1/mcp/config` | `.mcp.json` 的文本与解析结果；写入体为 `{"raw":"<全文>"}` |
| `GET /api/v1/skills` | 技能清单：`skills` 数组，每项 `id`（目录名）、`name`、`description`、`path`、`entry_path`；只回元数据，不回技能正文 |
| `DELETE /api/v1/skills/{id}` | 移除技能：删除运行时根下 `skills/{id}` 整个目录，回执 `{"removed":"<id>"}`，**不可撤销**。`{id}` 只接受单层目录名：点开头目录、含路径分隔符或首尾空白的标识、软链接与技能根之外的目的一律 400 `invalid_skill_id`；目录不存在 404 `skill_not_found`；删除失败 500 `remove_failed`。请求不带正文 |
| `GET /api/v1/documents/soul`、`GET /api/v1/documents/agents` | `SOUL.md` 与全局 `AGENTS.md` 原文；文件不存在时返回空串而不是 404 |
| `PUT /api/v1/documents/soul`、`PUT /api/v1/documents/agents` | 写入体 `{"text":"..."}` |

地理位置管理面：

| 方法与路径 | 用途 |
|---|---|
| `GET /api/v1/location/status` | 查询网关地理位置总开关、`provider`、`apiKeyEnv`、`apiKeyConfigured`、网关当前地址与 L2 缓存条目数 |
| `POST /api/v1/location/refresh` | 立即采集网关所在机器硬件定位并解析街道文本，更新并返回状态 |
| `POST /api/v1/location/test` | 测试地图服务商逆地理连通性与密钥有效性；请求体可选 `{"provider":"tencent"\|"amap"}` |
| `POST /api/v1/location/resolve` | 按当前配置厂商与 L2 网格解析坐标，请求体为 `{"latitude":<f64>,"longitude":<f64>,"accuracyMeters":<f64?>,"source":"...","background":<bool?>}` |

正文上限按路由分别判定，未登记的路径统一按 4 MiB 收体：声明了 `Content-Length` 且超限的，在读体之前直接 413；只有 `Transfer-Encoding: chunked` 而无长度的返回 411；两者都没有的视为无正文。

文件与附件：

| 方法与路径 | 用途 |
|---|---|
| `GET /api/v1/files?root=<工作区>&path=<相对路径>` | 服务端目录列表，一次一层，单层上限 500 条；回执 `entries`（`name` / `path` / `isDir` / `size` / `modifiedMs`）与 `truncated` |
| `GET /api/v1/files/content?root=<工作区>&path=<相对路径>&encoding=text\|base64` | 文件内容；文本上限 2 MiB、二进制上限 12 MiB，超限 413 |
| `GET /api/v1/fs/dirs?path=<绝对路径>` | 目录浏览：回执 `path`、`parent`、`dirs`、`truncated`，只列子目录；附件目录及其子目录一律 403 |
| `POST /api/v1/attachments` | multipart 上传（字段 `file`），回执 `path`、`name`、`bytes`、`image`；文件本体上限 64 MiB，超限在读体过程中 413 且不落盘 |
| `GET /api/v1/media?root=<目录>&path=<文件名>&token=<查询串凭据>` | 附件媒体的 Range 流式读取：`Range: bytes=...` 返回 206 + `Content-Range`，单次最多 4 MiB；无 Range 返回首段 206；带 `ETag: "<size>-<mtime>"` 与 `If-Range`，`Cache-Control: private, max-age=3600`；CORS 只回显 Tauri 自身 origin；只接受媒体后缀且内容魔数一致 |
| `GET /api/v1/media/chunk?root=<目录>&path=<文件名>&offset=<字节>&limit=<字节>` | 媒体分块：回执 `offset`、`length`、`totalBytes`、`mime`、`eof`、`dataBase64`；单块上限 1 MiB，供隧道与本机回环代理拆 Range |

以上路由的入参都经服务端路径归一化：越界、NTFS 数据流、设备命名空间、UNC、驱动器相对路径、尾随点与空格、8.3 短名回退组合一律 403，路径不合法 400。附件目录自成一类根，不会被当成工作区或可浏览目录。

凭据管理面（只接受超管凭据，普通 Key 一律 403；只认 `Authorization` 头，不接受查询串）：

| 方法与路径 | 用途 |
|---|---|
| `GET /api/v1/keys` | `keys`：`id`、`label`、`createdAtMs`、`lastUsedAtMs`、`fingerprint`（前 6 位）、`client`（配对签发时含 `platform`/`osVersion`/`appVersion`）、`deviceTag` 与 `deviceModel`（配对签发时记录设备标签与型号，未上报时不出现），不含明文与哈希 |
| `POST /api/v1/keys` | 体 `{"label":"..."}`，回执 `id`、`label`、`plaintext`、`createdAtMs`；明文只出现一次 |
| `PATCH /api/v1/keys/{id}` | 原地改名，体 `{"label":"..."}`，回执 `id`、`label`、`renamed:true`；`id`、指纹、创建时间与鉴权摘要原样保留，在用设备不必重新配对；已吊销或不存在 404 `key_not_found` |
| `POST /api/v1/keys/pair` | 创建一次性扫码配对会话（可选 `label`、`ttlSecs`、`endpoints`、`hostName`），返回 `pairId`、`pairToken`、`expiresAtMs`、`endpoints`、`qrUri`；启用穿透时另含 `tunnel` |
| `DELETE /api/v1/keys/{id}` | 吊销该 Key；不存在 404 `key_not_found` |

内网穿透运行态只读接口（适用业务路由鉴权）：

| 方法与路径 | 用途 |
|---|---|
| `GET /api/v1/tunnel/status` | 返回零配置内网穿透只读快照：`enabled`、`state`、`nodeId`、`publicKey`、`fingerprint`、`shortFingerprint`、`relayUrls`、`activeRelayUrl`、`p2pEnabled`、`activeSessions`、`p2pSessions`、`lastError` |

移动端系统推送管理面（接受超管与普通 Key；普通 Key 严格按自身 Key ID 隔离，跨 Key 写/删/测返回 403；列表与注册回执均脱敏）：

| 方法与路径 | 用途 |
|---|---|
| `GET /api/v1/mobile/push/devices` | 返回当前身份可见的脱敏推送设备摘要列表（`devices`、`pushEnabled`、`defaultPrivacyMode`），不含原始令牌与 Webhook 密钥 |
| `GET /api/v1/mobile/push/inbox?afterSeq=<n>&limit=<n>` | 按单调序号游标增量拉取全局通知信箱（`afterSeq` 缺省 0、`limit` 缺省 20/上限 200；信箱最多保留最近 200 条/24 小时，严格按 Key 隔离）；`remote.push.enabled` 关闭时返回 409 `push_disabled`，开启时返回 `{"pushEnabled":true,"latestSeq":<n>,"items":[...]}` |
| `POST /api/v1/mobile/push/register` | 登记或更新推送设备（`deviceId`、`deviceName`、`platform`、`provider`: `apns`/`fcm`/`unifiedpush`/`webhook`，后两者 `token` 须为公网 HTTPS URL、`webhookSecret` 与 `privacyMode` 可选），设备数量超限返回 409，正常返回脱敏 `device` |
| `POST /api/v1/mobile/push/unregister` | 按 `deviceId` 注销已登记设备，返回 `{"removed":true,"deviceId":"..."}` |
| `POST /api/v1/mobile/push/test` | 同步发送测试推送并写入全局通知信箱（可选 `deviceId`、`title`、`body`），返回 `{"noticeId":"...","results":[...],"inboxSeq":<n>}` |

工作区与会话：

| 方法与路径 | 用途 |
|---|---|
| `GET /api/v1/workspaces` | 工作区注册表 |
| `POST /api/v1/workspaces` | 注册工作区 |
| `GET /api/v1/sessions` | 会话清单，可用 `?workspace=<id>` 过滤（字段与排序见上文会话族） |
| `POST /api/v1/sessions` | 新建会话：服务端生成会话标识，请求体可带 `workspaceId`、`title`、`cwd` |
| `GET /api/v1/sessions/<sessionId>/subagents` | 该会话的子代理清单 |
| `POST /api/v1/sessions/<sessionId>/interrupt` | 请求取消该会话正在运行的主 turn（进程内取消令牌）。`primary` 与 `cron` 会话都可中断：两者的轮次在同一份主 turn 注册表里；目标执行不走这里，只能用 `builtin.goal_cancel` 取消；子代理没有独立中断入口（它的取消令牌挂在父轮执行器内部，父轮取消会连带收口）。响应 `interrupted` / `cancellationRequested` 表示**已请求取消**：本轮在下一个安全检查点收口，不是已停止，界面文案不要写成「已停止」 |
| `POST /api/v1/sessions/<sessionId>/tool-calls/<partId>/cancel` | 手动终止该会话当前正在执行的一项工具调用（前台 shell 或检索；`partId` 按 URL 规则整段百分号编码）。只置位该工具调用的子取消令牌，本轮与同轮其它工具不受影响；响应 `{"sessionId","partId","cancelled":<bool>}`，调用已结束或当前不可终止时 `cancelled=false`，界面不得据此假装停成功。被终止的调用以 `status=cancelled`、`metadata.cancelledByUser=true` 与中文提示回到模型，并向当前轮次投一条 `tool-cancelled-by-user` 低权威运行时注记，模型不会自动重试 |
| `GET /api/v1/sessions/<sessionId>/interactions` | 该会话的交互记录；响应另带 `session` 块：`kind`、`origin`（human/goal/cron/subagent）、`writable`、`canAnswerQuestions`、`canInterrupt`、`provider`、`model`、`modelName`、`interactionCount`、`latestInteractionId`；能力位由服务端按会话类型给出，客户端只读字段、不按 channel 推断（主会话与 cron 的 `canInterrupt=true`：两者都由主 turn 调度器驱动，停止本次运行走会话级中断；子代理 `canInterrupt=false` 是产品口径：它不是独立主 turn，没有独立入口，但父轮取消会连带它一起收口；目标执行同样为 false，取消只能由来源会话调用 Goal 工具发起）；`?limit=<n>` 限制条数，`?before_ms=<毫秒>&before_id=<交互标识>` 向前翻页（取该条之前的一页，两个参数必须成对给出），翻页时可加 `?brief=1` 只取该页 `interactions`、`totalRecords`、`hasMore` 与 `nextCursor`（会话能力块、作业清单、累计读数与 `effectiveModel` 都省略，因为它们与页码无关）；服务端按游标向前过度扫描并跳过已注入父回合的记录后补齐请求条数，并在载荷返回权威的 `hasMore`（是否仍有更早可见记录）与 `nextCursor`（`{receivedAtMs, interactionId}`，仅在 `hasMore=true` 时给出）；首页（非 `brief` 且无 `before_*`）可带 `?include_latest_tail=1` 顺带内联最新一轮尾页到 `latestTailPage`（256 KiB 体积预算内返回，超出或未传参数时省略该键）。响应带 `sessionUsage`、`sessionElapsedMs`（投影落后于事件水位时按日志补齐尚未投影的轮次，跨度超界或读不全时保持投影值）、`sessionPlan` 与 `effectiveModel`（该会话**最新一轮**的 `provider`、`model`、`name` 与 `reasoningEffort`，只读一条记录，不遍历历史；`name` 是用户当时选择的模型别名，同一 `provider` 与 `model` 可能对应多条别名，旧记录没有该字段时为 null；整段读不到时为 null）。`sessionPlan` 是日志尾部最近一次 `update_plan` 的投影（`title`、`steps[{step,status}]`），步骤按 64 条截断；从日志尾部倒序定向取，命中最近一条即停，最多回看两万帧，找不到时为 null。同一响应的 `jobs` 是会话级后台作业清单（`jobId`、`kind`、`startedAtMs`、`status`、`elapsedMs`、`exitCode`）：`job_started` 与 `job_completed` 按作业标识合并成一行，收口与启动各取最近 64 条，因此很久以前启动、最近才收口的作业也带启动事实。**首页（不带 `before_*`）有进程内缓存**：键是「会话 + 事件水位 + 交互条数 + 逐轮事实、累计读数与工作项终态的更新时间 + `limit` + `brief` + `include_latest_tail`」，其中任一项变化即重新组装；翻页请求不进缓存 |
| `GET /api/v1/interactions/<interactionId>/events` | 该交互的历史帧页；`?after=<序号>` 从该序号之后续读（缺省从头），`?limit=<n>` 为本页帧数（缺省 800，上限 2000，越界按 1 与 2000 夹取），`?tail=1` 直接取该交互自身的尾窗（首屏一次往返拿到可渲染的尾部窗口）。返回 `events`、`nextAfter`、`hasMore`、`hasEarlier`、`tailSequence`、`tailCursor`、`skippedArchivedFrames`：`hasMore` 为真时按 `nextAfter` 继续翻页，`?tail=1` 下连续 `usageUpdate` 帧按每段连续序列保留最后一条，由 `hasEarlier` 指示返回窗口之前是否仍有更早帧；读完用 `tailCursor` 订阅 WebSocket 即可只收增量。交互标识非法返回 400 `invalid_interaction_id`，记录不存在或已被清理返回 404 `interaction_not_found`，其余读取失败返回 500 `gateway_error`。外置正文缺失的帧由存储层降级为 `eventType=archive_missing` 的占位记录；网关读取时跳过这些占位帧，不返回给客户端，整页照常返回，跳过条数写进 `skippedArchivedFrames`（客户端据此说明「部分过程已回收」），扫描路径另记一条 warning 日志。旧交互的大载荷正文由清理任务分级到归档，这一页读取时按需回源，客户端拿到的仍是原始帧；归档已被回收时该轮这些帧不入页，索引列表里的 `answerText`、`toolNames` 与 `metrics` 仍然可用。归属只走两级：先按归属列取帧，取不到再按「同一条派发 join」定位（子会话 `inbox` 行里 `source_message_id` 以 `agent-dispatch:` 开头的派发行）；两级都取不到时返回空页并在 `unattributedReason` 里给出中文原因（例如派发轮次不唯一、窗口已满无法证明唯一），客户端据实说明「该轮次没有归属」，不得读成「这一轮本来就没有过程」 |
| `GET /api/v1/sessions/<sessionId>/jobs` | 该会话还在运行的后台作业名册：`jobIds` 是后端此刻仍持有的作业（按会话身份与运行窗口两个归属口径查，去重升序），`epoch` 是进程代际。`?settled=<id,id>` 顺带取回点名作业的**收口事实** `settled[{jobId,status,elapsedMs,exitCode}]`：事实源与会话历史页同一份事件日志（`job_started` / `job_completed`），倒序扫描且命中即停，`elapsedMs` 是后端实测的作业耗时（不是启动回执的工具耗时）；仍在名册里的作业不会被报成收口，一次最多接受 64 个标识；收口事实只回尾部窗口（2000 帧）内的记录，窗口外的作业不下发，调用方按「没有实测」呈现且不必重试（作业事件按 owner 的会话标识落盘，只被运行窗口命中的作业没有收口事实可回） |
| `GET /api/v1/sessions/<sessionId>/jobs/<jobId>/output?offset=<字节>&max=<字节>` | 按字节游标读取该作业输出的增量：回 `text`、`offset`、`nextOffset`、`eof`、`running`、`status`、`exitCode`、`elapsedMs`、`fullOutputAvailable`；作业已回收时 `unavailable` 给出原因，`text` 为空。`max` 缺省 65536、上限 262144。`text` 只含命令正文：归档头部（`command=` / `cwd=` / `tty=`）与分片标记（`----- stdout seq=N -----`）都已剥离，连续空行已压缩，游标始终停在整行边界 |
| `POST /api/v1/sessions/<sessionId>/jobs/<jobId>/stop` | 停止指定作业 |
| `POST /api/v1/sessions/<sessionId>/subagents/<agent>/messages` | 给指定子代理追加消息 |
| `GET /api/v1/sessions/<sessionId>/questions` | 该会话的提问记录，可用 `?state=<pending\|suspended\|answered\|cancelled\|expired>` 过滤 |
| `POST /api/v1/sessions/<sessionId>/questions/<callId>/answer` | 提交待决提问的结构化回答，先到先得；已结算返回 409 |
| `GET /api/v1/sessions/<sessionId>/context-snapshot` | 会话级上下文快照，界面占用与剩余量都读这一份。返回 `{"sessionId":...,"snapshot":{...}\|null}`；`snapshot` 含 `currentContextTokens`、`contextWindow`、`composition`（`systemPromptTokens`/`toolDefinitionTokens`/`conversationTokens`，只含帧里真实出现的字段）、`updatedAtMs`、`source`（目前只有 `usage_frame`）。只发原始读数，剩余量由客户端按「窗口 − 占用」派生。没有可用读数时 `snapshot` 为 `null`，与会话不存在（404）严格区分；未知字段一律 `null`，**不是 0**，客户端不要用旧值顶替。投影落后于事件水位时，服务端按事件日志尾部补最近一条用量帧（有界倒扫，命中即停），`updatedAtMs` 是这条帧的记录时刻；回源结果不写回投影表 |
| `POST /api/v1/sessions/<sessionId>/settle-silent-turn` | 显式收口一条没有执行者的在途轮次（租约已失效，或租约仍活但首字期限内没有任何事件帧）。请求体 `{"interactionId":"<交互标识>"}`；响应 `{"settled":<bool>,"verdict":"<判据>"}`，`verdict` 取 `lease_expired` / `first_token_deadline_exceeded` / `still_running` / `no_in_flight_turn` / `already_settled`。只写服务端终态，重复调用幂等；桌面端在运行证据判过期时自动调用一次（按 ESC 与回车前的核对也走这里），按回执给出的判据落终态：`still_running` 表示上一份读数过期、界面继续显示在跑，其余判据表示这一轮已经不归任何人执行，界面据此收口并留一条结论行。判据只能由服务端给出，界面不得自己判死一轮 |

`<agent>` 是单个路径段，其中的 `/` 与 `:` 必须先做百分号转义；转义非法按未命中处理。

目标看板（只读；桌面侧栏「目标看板」经此读取，不写账本）：

| 方法与路径 | 用途 |
|---|---|
| `GET /api/v1/goals` | 可见目标列表。`?limit=<1-256>`，缺省 256，越界返回 400 `invalid_query`；`?workspaceId=<id>` 只返回该工作区的目标。返回 `goals`、`returned`、`truncated`。每个目标带 `goalId`、`title`、`status`、`revision`、`objectivePreview`（按 160 字符截断）、`stepCount`、`nextStep`、`waitingReason`、`priority`、`deadlineMs`、`scopeKind`（`workspace` 或 `global`）、`workspaceId`、`workspaceName`、`workspacePath`、`createdAtMs`、`updatedAtMs`、`lastActivityAtMs`、`latestExecution`、`latestResult`。`latestExecution.sessionId` 指向这一轮逐字稿真正所在的会话（统一到主 turn 后就是目标会话 `kind=goal`；历史执行若落在子会话则指向子会话）；`hasTranscript` 只有当该会话真的有内容（写过事件或有过轮次行）时才为真，否则给 `unavailableReason`（`execution-not-started` 表示还没起跑，`transcript-empty` 表示起跑前就失败、会话里空无一物），界面据此不显示「进入会话」入口；`lastActivityAtMs` 取更新时间、最近执行更新时间与最近结果时间三者最大；`truncated` 为真表示本次读取达到上限且仍有更多目标 |
| `GET /api/v1/goals/<goalId>` | 单个目标详情。在列表同构的 `goal` 之上追加 `objective`（最多 20000 字符）、`steps`、`acceptance`（各最多 64 条、单条最多 2000 字符）、`cancellationReason`、`objectiveTruncated`、`listsTruncated`、`recentExecutions`（最多 8 条，按 `createdAtMs` 降序）与 `latestResult`。目标不存在或不可见返回 404 `goal_not_found` |

目标执行会话的逐字稿不另立路由：`GET /api/v1/sessions/<id>/interactions` 与别处同一套索引，逐轮帧走 `/interactions/<interactionId>/events`，实时尾走 WS 的 `interaction:<interactionId>` 订阅（新轮发现见 `gateway-websocket.md` 的 `session-turns:`）。

历史帧页读取口径：

- `GET /api/v1/interactions/<interactionId>/events` 的单页帧数同时受请求 `limit` 与响应体字节预算（4 MiB）约束：达到预算即提前封页，`nextAfter` 停在最后一条已下发帧的序号、`hasMore` 为真；按 `nextAfter` 续读即可读全，不会漏帧。
- 历史页按界面重放口径下发：连续 `usageUpdate` 只保留每段最后一条；同一 `partId` 的运行中 `toolResult` 进度快照（`status=running`）被后续帧覆盖时只保留最后一条，完成/失败回执原样保留。`tail=1` 的 `hasEarlier` 与 `tailCursor` 语义不变。
- 扩展路由的 JSON 响应支持 gzip 协商：请求带 `Accept-Encoding: gzip` 且响应体达到阈值时返回 `Content-Encoding: gzip` 与 `Vary: Accept-Encoding`；未声明时原样返回明文。

人格状态（只读；桌面设置 › 人设 的状态面板经此读取）：

| 方法与路径 | 用途 |
|---|---|
| `GET /api/v1/persona/summary` | 返回 `soul`（内核解析结论）、`owner`、`state`（无状态时为 null）、`transitions`（最近 10 条）、`style`（已发布习得风格）与 `database`（库状态与体积）。人格库不存在时如实报告未创建，不创建文件 |
| `GET /api/v1/persona/assets` | 返回 `{"files":[...]}`，列出 `~/.axon/persona/` 下按字母排序的一级 `.png` / `.webp` 形象与差分图层文件名；目录不存在时返回空数组 |
| `GET /api/v1/persona/portrait/<file>` | 读取 `~/.axon/persona/` 下的形象资产，返回 `{"file","mime","base64"}`；只接受单段 `.png` 或 `.webp` 文件名，越界、嵌套路径或缺失一律 404 |

MCP 运行态（报文体为 `{"cwd": "<工作区路径>"}`，`cwd` 缺省时用 daemon 声明的工作区）：

| 方法与路径 | 用途 |
|---|---|
| `POST /api/v1/mcp/status` | 当前工作区已加载的 MCP 服务器：`servers`（每台带 `serverId`、`toolCount`、`tools`、`failed`、`failure`、`disposition`）、`totalCount`、`loadedCount`、`failedCount`；读不到结论时带 `error` |
| `POST /api/v1/mcp/refresh` | 清 MCP 健康负缓存并强制重建启动快照，返回同一份载荷外加 `refreshed` 与 `healthCacheCleared` |

两台入口的加载结论都来自 daemon 的启动快照（与 turn 用的是同一份），不是另起一次探测；`refresh` 才会真的重连一遍 MCP 服务器。

Cron：

| 方法与路径 | 用途 |
|---|---|
| `GET /api/v1/crons` | 列表，支持查询参数 |
| `GET /api/v1/crons/sessions` | 关联会话列表，支持 `page`、`pageSize`、`search`、`jobId`、`filter`（`all`、`running`、`attention`）与 `includeEmpty` |
| `POST /api/v1/crons` | 创建 |
| `GET /api/v1/crons/config` | 读取 Cron 配置，含 `defaultNotificationChatId`（用户未指明目标时的默认 `wake` 建议值） |
| `GET /api/v1/crons/<id>` | 读取单个 Cron |
| `POST /api/v1/crons/<id>` | 更新 |
| `DELETE /api/v1/crons/<id>` | 移除 |
| `GET /api/v1/crons/<id>/runs` | 运行历史 |
| `POST /api/v1/crons/<id>/pause`、`/resume`、`/run` | 暂停、恢复、立即运行 |

可观测性：

| 方法与路径 | 用途 |
|---|---|
| `GET /api/v1/observability/overview` | 看板概览，支持 `period`、`provider`、`model`、`source` |
| `GET /api/v1/observability/realtime` | 实时监控滑动窗口 |
| `GET /api/v1/observability/distribution` | 用量分布与排行 |
| `GET /api/v1/observability/diagnostics` | 延迟分位数与效率诊断 |
| `GET /api/v1/observability/audit/logs` | 审计日志检索 |
| `GET /api/v1/observability/audit/export` | 审计日志导出（CSV 或 JSON） |
| `GET /api/v1/observability/pricing/rules` | 费率规则列表 |
| `POST /api/v1/observability/pricing/rules` | 新增费率规则（规则 ID 由服务端生成） |
| `DELETE /api/v1/observability/pricing/rules/<id>` | 删除费率规则 |
| `POST /api/v1/observability/pricing/sync` | 同步官方模型价格；只收录与本机配置同名供应商的条目（跳过全零条目、按匹配式与单价去重，写入规则优先级为 -1，手工规则优先）；返回 `outcome`（`success`、`debounced`、`rate_limited`、`fallback`）与 `detail` |
| `POST /api/v1/observability/pricing/recalculate` | 重新核算历史用量 |
| `GET /api/v1/observability/pricing/auto-sync` | 每日自动同步任务的状态（`enabled`、`status`、`lastRunAtMs`、`nextRunAtMs`） |
| `POST /api/v1/observability/pricing/auto-sync` | 报文 `{"enabled":true|false}`：创建或启用、暂停每日同步任务 |
| `GET /api/v1/observability/auth/probe` | 固定返回 401，用于确认鉴权链路已生效 |
| `GET /api/v1/update/check` | 发布渠道升级检测，支持 `?channel=mobile|desktop|cli&current=<版本>`；返回版本对比、发布说明、目标资产名、体积、`SHA256SUMS` 摘要与 `proxy_available` |
| `GET /api/v1/update/asset` | 服务端按 `?channel=mobile`（可选 `&version=<版本>` 锁定目标版本）缓存并校验官方发布资产，支持标准 HTTP `Range` 断点续传与流式回传（携带 `ETag`、`X-Axon-Sha256`、`X-Axon-Asset-Name`、`X-Axon-Version`），不接收外部 URL；仅允许 `GET`，鉴权失败返回统一 `UNAUTHORIZED` 错误模型 |
| `GET /api/v1/update/asset/chunk` | 面向加密穿透隧道的分块代理下载，支持 `?channel=mobile&offset=<字节>&limit=<字节>`（可选 `&version=<版本>`，上限 1 MiB），返回 Base64 分块与总字节数、校验和、版本及 `ETag` |

### 错误码

错误体有两种形态：网关自身拒绝返回 `{"error":"<code>"}`；鉴权失败与可观测性等扩展路由族返回统一错误模型 `{"error":{"code":"...","message":"...","details":...}}`，工作台族的 `error` 为消息字符串。事件提交被入口策略拒绝时，`error` 之外另带 `reason` 与 `message` 两个字段，见下表 `event_rejected` 一行。

| 状态 | `error` | 含义与处置 |
|---|---|---|
| 401 | `UNAUTHORIZED` | token 缺失或不匹配，或实例未配置 token；先核对 token 名与取值 |
| 400 | `invalid_json`、`invalid_event` | 报文不合法；核对 JSON、字段拼写与取值 |
| 400 | `event_filtered` | provider 解析脚本按业务纪律主动丢弃该事件（非受理事件类型、自身回声、未带触发前缀等）；属确定性结果，不要重试。逐条原因按 INFO 记运行日志，需要追溯时先把 `agent.log_level` 调到 `info`，再按 `[gateway-events]` 检索 `data/logs/axon-<日期>.log` |
| 403 | `event_rejected` | 事件被入口策略拒绝，事件未入账。回执另带 `reason`（稳定原因码）与 `message`（可直接展示的中文原因），并按 WARNING 记一行 `[gateway-events] 事件被拒绝 <身份> reason=<原因码> 原因：<原因>` 到 `data/logs/axon-<日期>.log`。原因码：`attachments_too_many`（附件超过 15 个）、`attachment_unreadable`（附件路径不存在或不是文件）、`event_expired`（已过期）、`clock_skew`（与网关时钟偏差超过 5 分钟）、`session_missing`（未携带会话标识）、`workspace_mismatch`（会话不属于该 Workspace）、`event_field_invalid`（字段为空、超长或取值非法）、`ingress_store_failed`（durable 存储写入失败）、`ingress_failed`（其它入口失败） |
| 404 | `not_found`、`provider_not_configured`、`interaction_not_found` | 路由未命中，或 provider 未在 `events/<provider>/` 配置 |
| 405 | `method_not_allowed` | 方法不被该路由接受 |
| 431 | `headers_too_large` | 请求头总长超过 16 KiB |
| 411、415 | `content_length_required`、`content_type_required` | 补 `Content-Length` 或改为 `application/json` |
| 413 | `body_too_large` | 报文体超过上限 |
| 429 | `gateway_busy` | 连接许可或阻塞池排队预算已满，稍后重试 |
| 502、504 | `event_script_failed`、`event_script_timeout` | provider 解析脚本失败或超时，事件未入账 |
| 503 | `gateway_unavailable`、`event_prepare_failed` | 生命周期或准备失败，稍后重试 |

目标看板面另有三个错误码，取统一错误模型 `{"error":{"code":"...","message":"...","details":null}}`：

| 状态 | `code` | 含义与处置 |
|---|---|---|
| 400 | `invalid_query` | `limit` 不在 1 到 256 之间，或 `workspaceId` 不是合法的 Workspace 标识；按提示改正查询串 |
| 404 | `goal_not_found` | 目标不存在或对当前可见范围不可见；不要按「后台版本过旧」处置 |
| 500 | `goal_query_failed` | 账本读取失败；把 `agent.log_level` 调到 `info`，再按 `path=/api/v1/goals` 与 `status=500` 检索 `data/logs/axon-<日期>.log` 的访问日志行。错误码只在响应体里，日志行不带 |

无错误码的 404 仍表示路由不存在。桌面端对这两种 404 给不同结论：有 `goal_not_found` 时报「目标不存在或已被清理」，没有错误码时报「网关不含该接口，后台服务版本可能过旧」。

### 并发与背压

- 传输由 axum（hyper + tokio）承载：HTTP 解析、连接管理与优雅停机都在框架内，网关自身不再持有固定数量的工作线程。
- 同步业务（运行态存储读写、provider 解析脚本、事件落库）在阻塞池执行，IO 线程始终可服务；单个慢请求不会让其后的请求排队。
- 两级准入先到先得：内核连接许可（`GatewayConnectionLimiter`，默认 256）与阻塞池并发闸门（64）。阻塞池满载时请求最多排队 5 秒，仍拿不到许可返回 `429 gateway_busy`。
- 慢发请求头不再由服务端主动断开（因此不再返回 `408 request_timeout`），连接在读头阶段只占用极少的运行时资源。

### 访问日志

- 每个请求写一条 `gateway-http method=<方法> path=<路径> status=<状态码> elapsed_ms=<耗时> slow=<true|false>` 的日志；只有状态码 >= 500 记为 `WARNING`，其余（含 4xx 与慢请求）记为 `INFO`，慢请求用 `slow=true` 检索。
- 可见级别由 `agent.log_level` 决定（`axon config get agent.log_level`）：要看全部访问日志（含 4xx 与慢请求）设为 `info`，只想看服务端错误设为 `warning`；默认的 `error` 下两者都不会落盘。
- 日志写在运行根的 `data/logs/axon-<日期>.log`（运行根即 `axon config path` 所在目录）；排查偶发卡顿时先看 `elapsed_ms`，再对照同分钟的其它错误行。

Gateway 面只在 Daemon 运行时可达：先用 `axon daemon status` 确认 `installed` 与 `running`，再发请求。扩展路由族的未命中子路径返回该族自己的 404 错误体，不要以统一的 `not_found` 判断。

## headless server 路由（`axon serve`）

| 方法与路径 | 用途 |
|---|---|
| `GET /v1/health` | 免鉴权；返回 `status`、`service`、`version`、`authRequired` 与 `capabilities` |
| `GET /v1/ready` | 已加载的 provider 与模型数量 |
| `GET /v1/models` | 已启用模型清单 |
| `GET /v1/workspaces` | 工作区视图 |
| `GET /v1/sessions` | 会话摘要，可用 `?workspace=<id>` 过滤，`?limit=<n>` 限制条数 |

非 `GET` 方法返回 405；鉴权头格式为 `Authorization: Bearer <token>`，与 `--auth-token-file` 中的原文一致。

`GET /v1/health` 的 `capabilities.protocolVersion` 是工作台协议版本，当前为 6；每新增一个扩展路由族或改动其字段语义时递增。它是服务端能力声明，桌面端不做客户端协商。

## 调用脚本

与 `SKILL.md` 同级的 `scripts/gateway-http.ps1` 封装上述调用：解析监听地址与 token、拼装报文体、输出状态码与响应体。它不打印 token 原文。

```powershell
# 只读检查：看板概览（默认走 Gateway 面，基址由配置推导）
pwsh -File scripts/gateway-http.ps1 -Action overview -Query "period=7d"

# 会话与工作区
pwsh -File scripts/gateway-http.ps1 -Action sessions -Query "workspace=<workspace-id>"
pwsh -File scripts/gateway-http.ps1 -Action workspaces

# 提交一条通用外部事件
pwsh -File scripts/gateway-http.ps1 -Action event -SourceChannel jira -EventId AX-1024 `
  -Content "事件正文" -ReplyChannel jira -ReplyDestination AX-1024 -ExpiresInMinutes 1440

# 查询交互结果
pwsh -File scripts/gateway-http.ps1 -Action interaction -InteractionId <interaction-id>

# 任意路由
pwsh -File scripts/gateway-http.ps1 -Action raw -Method GET -Path "/api/v1/crons"

# headless server：需要显式给出基址与 token 文件
pwsh -File scripts/gateway-http.ps1 -Surface serve -BaseUrl "http://127.0.0.1:3000" `
  -TokenFile <token-file> -Action health
```

判定口径：输出以 `OK:<状态码>` 或 `ERR:<状态码>` 开头，并带上目标 URL；退出码 0 表示 2xx，1 表示其他情况。核验时必须同时看前缀与退出码。

## curl 等价写法

```bash
BIND="$(axon config get remote.gateway.http_bind | awk -F'= ' '{print $2}')"
BASE="http://${BIND/0.0.0.0/127.0.0.1}"

curl -sS -H "Authorization: Bearer ${AXON_GATEWAY_API_TOKEN}" "$BASE/api/v1/observability/overview?period=7d"
```

## 核验与处置原则

- 只读优先：先 `GET`，确认目标与副作用后再发 `POST`、`DELETE`。
- 回执以状态码加响应体为准；不把自然语言结论当作调用成功。
- 出现 401 时依次核对 token 名、token 取值来源与 Daemon 是否已重新加载 env 文件。
- 出现 404 且路径含 provider 名时，先确认 `events/<provider>/` 与解析脚本是否存在。
- 修改费率、重算用量、中断会话、停止作业、投递子代理消息都属于状态变更，须先取得用户授权。
