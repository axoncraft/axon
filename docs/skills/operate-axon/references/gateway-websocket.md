# Axon WebSocket 接口

本文件只描述已安装 Axon 在运行态暴露的 WebSocket 面：监听地址、握手鉴权、帧协议与排障口径。所有结论以当前实例的实际回帧为准。

## 面概览

```text
ws://<remote.gateway.http_bind>/gateway/v1/ws
```

- HTTP 入口 `remote.gateway.http_bind` 直接挂载 `/gateway/v1/ws`，单端口即可接入。
- 由 Daemon 提供，随 Daemon 启动；先用 `axon daemon status` 确认 `running` 再连接。
- 一条连接可并存多路订阅，各自用 `subscribeId` 标识；断开连接即整体释放全部订阅。

## 握手与鉴权

| 情况 | 结果 |
|---|---|
| 路径不是 `/gateway/v1/ws` | 握手返回 `404`，体为 `{"error":"not_found"}` |
| 缺少或不匹配 `Authorization: Bearer <token>` | 握手返回 `401`，体为 `{"error":"unauthorized"}` |
| 鉴权通过 | `101` 升级成功，服务端不发送任何欢迎帧，直接等待客户端帧 |

- WS 面**只接受握手头**携带 token；HTTP 面的 `?api_token=` 查询串通道在这里不适用。
- 凭据取值与 HTTP 面一致：超管 token（`AXON_GATEWAY_API_TOKEN`）或任意一把普通 Key，都以 `Authorization: Bearer` 放在握手头里；普通 Key 在 WS 面上与 HTTP 业务面同权限，不能调管理面。
- 并发连接数达到 Gateway 上限（默认 256）时，握手仍会升级成功，随后立即回 `{"type":"error","error":"gateway_busy"}` 并关闭连接。

## 报文上限

- 文本帧上限 16 MiB、整条消息上限 64 MiB；超过时回 `{"type":"error","error":"message_too_large"}`，连接保持。
- 二进制帧一律拒绝，回 `{"type":"error","error":"text_message_required"}`。
- 协议级 `Ping` 帧由服务端回 `Pong`，不计入业务帧。
- 所有客户端帧都不接受未知字段；字段拼写错误会被拒为 `invalid_json`，不会静默忽略。

## 客户端帧

```json
{"type":"ping"}
{"type":"subscribe","subscribeId":"interaction:<interaction-id>","workspaceId":"<workspace-id>","interactionId":"<interaction-id>","resumeCursor":"<cursor>"}
{"type":"subscribe","subscribeId":"session-turns:<session-id>","workspaceId":"<workspace-id>"}
{"type":"subscribe","subscribeId":"session-notifications:<session-id>","workspaceId":"<workspace-id>"}
{"type":"unsubscribe","subscribeId":"<subscribe-id>"}
{"type":"submit","sourceChannel":"jira","eventId":"AX-1024","workspaceId":"<workspace-id>","sessionId":"<session-id>","observedAtMs":1730000000000,"expiresAtMs":1730086400000,"content":"事件正文","replyChannel":"jira","replyDestination":"AX-1024","localFiles":[],"model":"","reasoningEffort":""}
```

| 帧 | 必填字段 | 可选字段 | 回执 |
|---|---|---|---|
| `ping` | 无 | 无 | `{"type":"pong"}` |
| `subscribe` | `subscribeId`、`workspaceId`，正文订阅另需 `interactionId` | `resumeCursor` | `{"type":"subscribed","subscribeId":"..."}`；durable 回放有缺口时追加 `skippedArchivedFrames`、`replayTruncated` 与 `resumeCursor` |
| `unsubscribe` | `subscribeId` | 无 | `{"type":"unsubscribed","subscribeId":"..."}` |
| `submit` | `sourceChannel`、`eventId`、`observedAtMs`、`expiresAtMs`、`content`、`replyChannel`、`replyDestination` | `workspaceId`、`sessionId`、`localFiles`、`model`、`reasoningEffort` | `{"type":"accepted","receipt":{"interactionId":"...","accepted":true,"deduplicated":false}}` |

订阅目标语义：

- `submit` 帧支持显式 `client`（如 `app`、`desktop`、`cli`）；省略时按 `sourceChannel` 标注，会话历史里逐轮显示的就是它，因此外部入口不会冒充桌面或 CLI。
- 正文订阅一律以 `interactionId` 为目标；订阅帧不再接受 `sessionId` 字段（旧帧按未知字段拒为 `invalid_json`），完全不带 `interactionId` 且标识不以 `session-turns:` 开头时回 `subscribe_missing_interaction`，不再按会话整条回放。
- 子代理会话与目标执行会话的正文也走各自的 Interaction 订阅：`interactionId` 从 `GET /api/v1/sessions/<sessionId>/interactions` 取得。它们不在侧栏清单里，入口是子代理区域与目标看板；发现新轮用 `session-turns:` 订阅，不重放正文。
- `subscribeId` 由客户端生成，必须在同一连接内唯一；建议直接由目标推导（`interaction:<id>` 或 `session-turns:<id>`）。`session-turns:<id>` 只推 `interaction.created` 与 `interaction.settled` 两类轻帧（`interactionId` 与 `status`），不推正文、不回放历史，用于发现不在侧栏清单里的独立会话新轮与收口。
- `session-turns:` 的 `subscribed` 回执带 `baseline`：`latestInteractionId` / `latestInteractionStatus` / `latestInteractionReceivedAtMs`，表示订阅建立那一刻这条流已经知道的最新一轮。**正确顺序是「先订阅、收到 subscribed、再读索引」**；如果实现只能先读索引，则必须在收到 `subscribed` 后拿 `baseline.latestInteractionId` 与索引里的最新一轮比对，不一致就再读一次索引。否则两次动作之间新建的那一轮会被折进基线，`interaction.created` 永不播报。
- 正文订阅的 `subscribed` 可能带 `replayTruncated` 与 `resumeCursor`：前者为真表示这次 durable 回放**是残缺的**，后者是**真正读到的位置**（不是会话尾游标）。两者必须一起读：当作完整历史渲染会永久漏掉中间段，续订时拿会话尾游标又会把缺口跳过。正确做法是按 `resumeCursor` 续订，并在界面上说明「历史仅显示到第 N 帧」。截断时实时帧可能与已重放的帧重叠，按序号去重即可，**重复可以接受，丢帧不行**。
- `resumeCursor` 用于从既有游标续读；省略时从头回放。
- `session-notifications:<id>` 是**会话级通知**订阅，与正文、轮次头并存。通知不归属任何用户轮次：首帧把该会话当前未撤回、未过期的最多 200 条补一遍（客户端因此重开会话也能看到历史），之后只推新增与状态变化；撤回与过期在最多 2 秒的后一拍以 `notification.dismissed` 告知。这条流不推进 `resumeCursor`，`cursor` 恒为空，`replay` 恒为 `false`——断线重连靠重新订阅补齐，不要拿它当 durable 回放。服务端按到达时间**升序**推送，客户端仍应按 `atMs` 判定新旧，防止乱序覆盖。

## 服务端帧

```json
{"type":"pong"}
{"type":"subscribed","subscribeId":"interaction:<interaction-id>"}
{"type":"unsubscribed","subscribeId":"interaction:<interaction-id>"}
{"type":"accepted","receipt":{"interactionId":"...","accepted":true,"deduplicated":false}}
{"type":"event","subscribeId":"interaction:<interaction-id>","event_type":"wire_event","payload":{...},"cursor":"<cursor>","replay":true}
{"type":"event","subscribeId":"session-notifications:<session-id>","event_type":"notification","payload":{"notificationId":"...","kind":"notification","title":"Codex 进度","summary":"Rust release 编译完成","status":"running","icon":"tool/codex","wake":false,"atMs":1730000000000,"correlationKey":"task:1","links":[],"progress":{"current":3,"total":6}},"cursor":null,"replay":false}
{"type":"event","subscribeId":"session-notifications:<session-id>","event_type":"notification.dismissed","payload":{"notificationId":"..."},"cursor":null,"replay":false}
{"type":"error","error":"<code>"}
{"type":"error","error":"<code>","subscribeId":"<subscribe-id>"}
{"type":"error","error":"event_rejected","reason":"<原因码>","message":"<中文原因>"}
```

事件帧的字段命名是混合的，解析时不要按单一风格推断：`type` 与 `subscribeId` 为 camelCase，`event_type`、`payload`、`cursor`、`replay` 为 snake_case；`payload` 是**内嵌的 JSON 对象**，不再套一层字符串转义。`replay` 为 `true` 表示历史回放帧。

通知帧的 `payload` 是 `WireNotificationEvent`（`kind` 恒为 `notification`），字段与 `POST /gateway/v1/notifications` 的报文体一致；`atMs` 为服务端到达时间，客户端按它判新旧。同一条连接上通知帧与正文帧交错到达，按 `subscribeId` 前缀（`session-notifications:` / `interaction:` / `session-turns:`）分流即可，互不干扰。

订阅一个**已经终态**的 Interaction 时，这次回放以一条终态帧收口，且排在全部 durable 事件之后：

```json
{"type":"event","subscribeId":"interaction:<interaction-id>","event_type":"interaction.status","payload":"interrupted","cursor":null,"replay":true}
```

`payload` 是状态字符串（`"understood"`、`"rejected"`、`"interrupted"`），`cursor` 为空。终态平时只由实时通道在状态跃迁时发出；早已结束、甚至从未产生过事件的回合不会再跃迁，客户端只有靠这条补帧才能收口当前轮次。`received` 与 `processing` 不补这条帧：那一轮还在跑，由实时状态跃迁给出。

轮次进行中的正文与推理增量走瞬态帧，`event_type` 与 durable 帧同名（`wire_event`），但 `cursor` 为空且 `replay` 为 `false`：

```json
{"type":"event","subscribeId":"interaction:<interaction-id>","event_type":"wire_event","payload":{"kind":{"type":"reasoningDelta",...}},"cursor":null,"replay":false}
```

瞬态帧不推进 `resumeCursor`，也不写进 durable 日志：断线重连后不回放它们，改由下一次边界快照补齐（同样是一条 `wire_event`，`payload` 里带该 part 的整段正文）。客户端可以按到达顺序直接渲染，但不得把它们当作可续读的进度；需要权威进度时只认 `cursor` 非空的事件帧。

## 错误码

| `error` | 触发条件与处置 |
|---|---|
| `invalid_json` | 帧不是合法 JSON、字段拼写错误或缺少必填字段（含 `subscribe` 缺 `workspaceId`）；按上面的帧表逐字段核对 |
| `message_too_large` | 文本帧超过 16 MiB（或整条消息超过 64 MiB）；拆分或改用 HTTP 面提交 |
| `text_message_required` | 发送了二进制帧；改发文本帧 |
| `gateway_busy` | 连接数达上限；稍后重试 |
| `event_rejected` | 提交的事件被入口策略拒绝，未入账。错误帧另带 `reason`（稳定原因码）与 `message`（可直接展示的中文原因），与 HTTP 面同一套取值：`attachments_too_many`（附件超过 15 个）、`attachment_unreadable`（附件路径不存在或不是文件）、`event_expired`（已过期）、`clock_skew`（与网关时钟偏差超过 5 分钟）、`session_missing`（未携带会话标识）、`workspace_mismatch`（会话不属于该 Workspace）、`event_field_invalid`（字段为空、超长或取值非法）、`ingress_store_failed`（durable 存储写入失败）、`ingress_failed`（其它入口失败）、`ingress_internal`（阻塞池任务未返回）。Daemon 侧按 WARNING 记 `[gateway-ws] 事件被拒绝 <身份> reason=<原因码>` |
| `subscribe_missing_id` | `subscribe` 未带 `subscribeId`；该帧不回显标识 |
| `subscribe_duplicate_id` | 同一连接复用了 `subscribeId`；只拒这一次，连接保持 |
| `subscription_rejected` | 目标 Interaction 不存在、所属会话与请求工作区不匹配，或受众边界受限；回显 `subscribeId`，Daemon 侧日志留有具体原因 |
| `event_projection_failed` | 事件投影失败；服务端以错误帧显式回执，不静默丢帧 |

## 排障对照

| 现象 | 先检查 |
|---|---|
| 连接直接失败并报 401 | token 是否与 Daemon 一致；WS 不走查询串 token |
| 连接直接失败并报 404 | 路径必须精确为 `/gateway/v1/ws` |
| 连上后无任何回帧 | 这是正常行为：服务端不发欢迎帧，先发 `ping` 或 `subscribe` |
| `subscribe` 回 `invalid_json` | 漏了 `workspaceId`，或字段名不是 camelCase |
| `subscribe` 回 `subscription_rejected` | 目标 Interaction 不存在、所属会话与请求工作区不匹配，或会话从未登记 |
| `subscribe` 回 `subscribe_missing_interaction` | 正文订阅没有 `interactionId`；按 Interaction 重新订阅，轮次头改用 `session-turns:` 标识 |
| 有 `subscribed` 但长时间没有事件帧 | 目标 Interaction 已结束且无历史帧；先用 `GET /gateway/v1/interactions/<id>` 确认状态 |
| 事件帧解析失败 | `payload_json` 是字符串化 JSON，且同帧内命名风格混合 |
| 界面报「连接被重置」（`WebSocket protocol error: Connection reset without closing handshake`） | `data/logs/axon-<日期>.log` 的 `[gateway-ws] 连接级失败 peer=... 原因=...`：默认级别（`[agent] log_level` 缺省 `warn`）只记服务端自身故障；对端主动走人（桌面端刷新、进程退出、端口探测）记在 `debug` 级别，要逐条追溯就把 `[agent] log_level` 设为 `debug`，或临时用 `AXON_LOG_LEVEL=debug` 启动。两种级别都没有该行，说明断在链路层 |

## 调用脚本

与 `SKILL.md` 同级的 `scripts/gateway-ws.ps1` 完成握手、发送一帧、按窗口收帧并打印，结束时自动退订并正常关闭。

```powershell
# 连通性与鉴权
pwsh -File scripts/gateway-ws.ps1 -Action ping

# 订阅交互（interaction 级）
pwsh -File scripts/gateway-ws.ps1 -Action subscribe -WorkspaceId <workspace-id> `
  -InteractionId <interaction-id> -SubscribeId "interaction:<interaction-id>" -ListenMs 5000

# 订阅子代理会话的轮次头（session-turns 级）
pwsh -File scripts/gateway-ws.ps1 -Action subscribe -WorkspaceId <workspace-id> `
  -SubscribeId "session-turns:<session-id>"

# 经 WS 提交一条外部事件
pwsh -File scripts/gateway-ws.ps1 -Action submit -SourceChannel jira -EventId AX-1024 `
  -Content "事件正文" -ReplyChannel jira -ReplyDestination AX-1024
```

判定口径：输出以 `OK:ws` 或 `ERR:ws` 开头，收帧逐行打印为 `FRAME <原始帧>`；退出码 0 表示握手成功且订阅时收到了 `subscribed`，1 表示其他情况。

## 相关面：移动端全局通知流

```text
ws://<remote.gateway.http_bind>/api/v1/mobile/push/ws?afterSeq=<n>
```

- 仅接收 `Authorization: Bearer <token>` 握手头（不支持 `?api_token=` 查询串），超管可收全量通知，普通 Key 仅收公共会话事件及自身发起的测试通知；`afterSeq` 缺省 `0`，非法整数返回 `400 invalid_query`。
- `remote.push.enabled` 为 `false` 时握手直接返回 `409` JSON `{"error":"push_disabled","message":"..."}`；运行期间若配置被关闭，服务端主动下发 `{"type":"error","code":"push_disabled","error":"..."}` 后关闭连接；若所用普通 Key 在连接期间被吊销，服务端主动下发 `{"type":"error","code":"unauthorized","error":"..."}` 后关闭连接。
- 建连后先按 `afterSeq` 顺序补发信箱中的未过期条目，随后实时推送：`{"type":"notice","notice":{"seq":...,"noticeId":"...","kind":"...","title":"...","body":"...","deepLink":"...","privacyMode":"...","sessionId":"...","createdAtMs":...}}`。
- 客户端可发文本控制帧 `{"type":"ping","atMs":<可选毫秒>}`，服务端回 `{"type":"pong","latestSeq":<n>,"serverAtMs":<毫秒>,"echoAtMs":<原值或null>}`；非法控制帧回 `{"type":"error","code":"invalid_frame","error":"..."}` 并保持连接。

## 相关面：桌面调试桥

桌面端在显式传入 `--serve` 时才监听 `127.0.0.1:<port>`（不传参不监听任何端口），只绑 loopback、无鉴权，用于在浏览器中验证与驱动界面：

| 方法与路径 | 用途 |
|---|---|
| `GET /events` | 与桌面窗口同一批会话帧的 SSE 流 |
| `POST /rpc` | 体为 `{"cmd":"<命令>","args":{...}}`，回执为 `{"ok":true,"data":...}` 或 `{"ok":false,"error":"..."}` |
| `GET /attachment/<encoded>` | 读取附件 |

它与 Gateway 的两个面消费同一批会话帧，因此可用来对照排查「界面没刷新」还是「订阅没收到帧」。
