# Daemon 后台运行

Daemon（守护进程）是 Axon 的后台长驻服务。桌面端、移动端、终端与命令行都把任务交给它执行，所以关掉界面不会中断正在跑的工作。

---

## 1. 它负责什么

- **接收并排队**：把来自桌面、终端、命令行与外部系统的事件收成同一条输入队列，按工作区与渠道排队、同队列串行执行。
- **执行与托管**：普通问答当场跑完；需要跨轮次推进的工作登记为后台工作，由它持续推进到终态。
- **定时自动化**：按计划触发周期性任务，例如用量聚合与你自己配置的定时任务（长期记忆索引在写入与检索时自动维护，后台每 6 小时整理一次：清理回收目录、归档极低活性卡、自动合并同主题碎片卡并压实索引，也可由 `axon memory consolidate` 手动触发）。
- **投递结果**：把后台工作与定时任务的结果送回发起它的渠道，不广播到其他在线客户端。
- **提供网关**：对客户端暴露 HTTP 接口与事件推送，会话、任务、指标、配置都从这里读。

客户端不自己跑推理：命令行与终端只提交输入并订阅事件流，Provider 调用与任务领取都发生在 Daemon 内。

![定时自动化任务与关联自动化会话看板](./images/axon-automation-cron.png)

---

## 2. 服务管理

```text
axon daemon install     安装为当前用户的后台服务
axon daemon status      查看是否已安装、是否正在运行
axon daemon start       启动
axon daemon stop        请求优雅停机
axon daemon restart     重启
axon daemon uninstall   卸载服务
axon daemon health      读取当前健康快照
```

`install` 与 `uninstall` 需要管理员权限，安装器通过系统提权弹窗请求授权，不会关闭系统 UAC，且拒绝切换到其他账号执行。`stop` 不需要提权：它会写一个停止请求让 Daemon 自行收尾退出（默认等待 15 秒），只有进程无响应、必须强制结束进程树时才需要管理员权限。

**平台行为**

| 平台 | 安装形态 | 行为 |
| --- | --- | --- |
| Windows | 当前用户的任务计划任务 `AxonDaemon` | 登录时以当前用户身份启动；失败后每 5 分钟重试，最多 3 次；手动停止不触发失败恢复；允许电池供电下继续运行 |
| Linux | 用户级 systemd 单元 | 始终自动重启 |
| macOS | LaunchAgent | 保活，异常退出自动拉起 |

用户未登录时服务不会运行，网关端口也不可用，外部系统需要自行重试或缓存事件。

---

## 3. 权限边界

- Daemon 以安装时的用户身份运行，继承该用户的 PATH、环境变量与权限；管理员用户的 Daemon 与其工具具有管理员权限。
- 同一用户下的普通权限命令行与终端可以连接管理员权限的 Daemon，因此**本机同一用户属于可信边界**；如果机器上有其他用户，请限制网关端口的可达范围。
- 高风险操作仍需你在客户端确认；权限裁决在服务端完成，客户端无法绕过。

---

## 4. 外部事件接入

外部系统（工单、告警、审阅等）可以把自己的事件投递给 Axon，转成一次正常的输入：

| 路由 | 用途 |
| --- | --- |
| `POST /gateway/v1/events` | 通用信封，由报文声明来源渠道 |
| `POST /gateway/v1/events/{provider}` | 发送方已完成归一化，报文体即约定结构 |
| `POST /gateway/v1/events/{provider}/raw` | 发送方原样投递，由 Axel 侧的解析脚本归一化 |

凭据有两种通道，命中任意一种即通过：`Authorization: Bearer <token>` 请求头，或 URL 查询串 `?api_token=<token>`。查询串通道是为只能填 URL 的发送方准备的（典型是 Jira Server 的 WebHook 配置界面）；由于 token 会出现在 URL 里，它只应在受信内网或反向代理之后使用，并避免在中间层记录完整 URL。密钥管理接口只认请求头，不接受查询串。

以 Jira Server 为例，WebHook 地址填 `http://<axon 主机>:3143/gateway/v1/events/jira/raw?api_token=<token>` 即可，Jira 侧不需要配置任何请求头。

![外部事件 Webhook 受理后自动进入工作台完成排查与归档](./images/axon-external-events.png)

**监听地址与远控参数**

| 配置项 | 默认值 | 说明 |
| --- | --- | --- |
| `remote.gateway.http_bind` | `127.0.0.1:3143` | HTTP、外部事件、`POST /gateway/v1/pair/redeem` 扫码兑换与同口 `/gateway/v1/ws` 共用入口；绑到可路由局域网地址时自动启用 `_axon._tcp.local.` mDNS 广播 |
| `remote.tunnel.enabled` | `false` | 启用后 Daemon 主动向 `remote.tunnel.relay_urls` 注册上线，以端到端加密隧道转发至本机网关并默认并行探测 UDP P2P 直连升级 |
| `remote.push.enabled` | `false` | 启用后当会话无活跃在线订阅者时，向已登记的移动设备异步推送回合终态与待答提问提醒 |
| `remote.push.relay_url` | `""` | 可选无状态 `axon-push-relay` 服务地址，供 APNs 与 FCM 推送转发使用（鉴权令牌固定读取 `AXON_PUSH_RELAY_TOKEN`） |
| `remote.push.default_privacy_mode` | `"redacted"` | 推送默认隐私策略：`redacted` 隐藏正文内容，`summary` 附带简短安全摘要 |

**零配置内网穿透与无状态中继**：启用 `remote.tunnel.enabled` 并配置 `remote.tunnel.relay_urls` 后，Daemon 会在本地数据目录自动生成静态 X25519 身份并主动出站长连 `axon-relay` 中继服务，无需路由器端口映射或公网域名。客户端先经中继完成 1-RTT 握手立即收发 HTTP/WebSocket 与语音帧，同时默认异步尝试 UDP P2P 升级。运维可通过 `GET /api/v1/tunnel/status`、`axon gateway tunnel status` 或桌面端设置「连接」区查看节点短指纹与实时会话数；独立中继服务可执行 `axon-relay --bind 0.0.0.0:8443 [--udp-reflect-bind 0.0.0.0:3478]` 运行（提供 `/health` 与 `/relay/v1/ws`）。

**移动端离线系统推送与无状态推送中继**：启用 `remote.push.enabled` 后，客户端可通过 `/api/v1/mobile/push/{register,unregister,devices,test}` 管理推送设备（支持 APNs、FCM、UnifiedPush 与 Webhook），运维可通过 `axon gateway push devices` 查看脱敏设备摘要。当会话已有活跃实时订阅者时，Daemon 自动抑制离线系统推送，避免前后台重复提醒；需要 APNs/FCM 转发时可自建无状态 `axon-push-relay`（提供 `GET /health` 与 `POST /push/v1/send`，不落盘设备令牌与消息正文）。

需要跨网段投递时，把 HTTP 入口改为 `0.0.0.0:3143` 并在主机防火墙放行该端口；客户端通过同一端口即可同时建立 HTTP 与 `/gateway/v1/ws` WebSocket 连接，`/api/v1/system/status` 的 `webSocketPort` 也会自动指向该端口。当绑定到可路由局域网地址且 5353 多播端口被占用时，Daemon 会记录告警并局部停用 mDNS 广播，不会阻塞启动；仅监听回环地址时自动跳过广播。端口一旦暴露到网络上，token 与签发的 Key 就是唯一门槛，务必使用高强度随机值。是否启用 TLS、对外开放到哪一层，由部署方的网络策略决定。

桌面端只需要填一个 HTTP 地址：它先用该地址询问服务信息，再从状态接口拿到事件流端口，因此两个协议面绑在不同端口时客户端不需要额外配置。

**请求体上限**：普通接口按路由判定，未登记的路径统一按 4 MiB 收体；声明了长度且超限直接返回 413，分块传输但未声明长度的返回 411。附件上传的文件本体上限 64 MiB（另有少量 multipart 固定开销）。并发入口打满时返回 429 与 `gateway_busy`，不会排队到无限等待。

---

## 5. 健康检查

```text
axon daemon health
```

输出当前聚合指标：后台工作积压、投递积压与实时事件流订阅数。其中 `streamSubscribers` 是「此刻正在为几路订阅投递事件」，在桌面端切换会话、关闭子代理视图之后应当回落，它是订阅是否真正释放的唯一可观测判据。

---

## 6. 数据位置与保留

- 运行数据统一位于用户级运行根目录（Windows 为 `%USERPROFILE%\.axon\data`），安装目录只放版本目录、稳定入口与指针文件，不承载数据与日志。
- 事件保留按会话状态区分：仍在推进的会话保留最近 200 条作为续跑锚点，其余按 7 天窗口回收；已终结的会话按时间窗全量回收。回收前先归档，归档成功才删除。
- 事件正文超过单条阈值时外置到归档目录，主记录只留引用，因此历史会话的整段正文仍可重建，不为逐帧打字过程付存储代价。
- 磁盘水位淘汰在时间清理之后执行：硬上限 4 GiB，高水位 3.2 GiB，低水位 2 GiB，只淘汰一小时以前且不属于运行中会话的事件。
- Daemon 每 30 秒采样一次自身内存与 CPU，样本按天写入 `data/resource-metrics/` 下，保留 3 天；连续多次越过高水位才输出一条告警日志，避免抖动刷屏。样本同时记录回合活性：`activeTurns`（当前活跃回合数）、`lastTurnToolRounds`（最近一回合工具轮次）、`lastTurnTotalMs`（最近一回合耗时毫秒）、`lastTurnToolResultBytes`（最近一回合工具结果字节数），热路径只做 Relaxed 原子累加，回合结束时写回。
- Thread 读写与 Provider prompt cache 两类样本按天分片写入 `data/` 下的同名目录，与日志同族按 3 天保留期回收；渠道性能样本走会话保留期，由渠道遥测自己回收。三类样本都只为事后还原曲线，写盘失败只留一条告警，不影响主流程。
- 附件归档（`data/attachments`）是会话正文而不是缓存：历史按内容寻址引用它，图片在每次请求时按引用现读。3 天文件期只覆盖 `logs`、`tmp`、`archive` 三类可从别处重建的数据，不覆盖附件。附件按引用回收：被任一存活会话历史引用着的 blob 一律保留，每轮收口时登记引用、会话族删除时释放引用；每日清扫一次，引用账本里没有且写入超过 24 小时的 blob 先移入 `trash/`，隔日再物理删除。登记与释放只碰一个极小的引用账本，不扫描历史；全量回填只在首次启用时做一次。

---

## 7. 升级与恢复

- 版本切换是原子的，升级前会先停止受管 Daemon 与桌面端，再替换版本目录，因此同一版本不会装出随机目录。
- 进程崩溃后由系统服务自动拉起；被中断的后台工作在重启后自动收敛，能续的继续，状态不可判定的显式收敛为「状态未知」，不会对非幂等操作做盲目重放。
- 网络断开时按指数退避重连，待投递事件排队等恢复后补投，并做幂等去重。
- 关闭命令行或终端不影响已提交的后台工作，重新接入后从上次的位置继续读。

---

## 8. 相关文档

- [系统概览](./overview.md) - 产品定位与能力边界
- [核心概念](./concepts.md) - 会话、轮次与后台工作
- [配置参考指南](./configuration.md) - 网关与监听地址配置
- [安全基线](./security-baseline.md) - 凭据、传输与访问边界
- [故障诊断与自愈](./troubleshooting.md) - 服务异常时先做什么
- [Axon Mobile 移动端](./mobile.md) - 扫码配对、穿透接入与离线推送
- [语音能力](./voice.md) - 语音运行态、会话租约与排障入口
