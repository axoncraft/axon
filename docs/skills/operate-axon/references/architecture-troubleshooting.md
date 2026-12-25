# Axon 运行时诊断

只对已安装 Axon 实例进行诊断。先收集只读信息，不要用删除配置、会话或 Memory 的方式掩盖问题。

## 基础检查

```text
axon --version
axon config path
axon config env-path
axon config validate
axon doctor --check preflight
axon daemon status
axon config get remote.gateway.http_bind
```

## 按问题定位

| 现象 | 先检查 |
|---|---|
| 模型无响应或请求失败 | `axon providers test <provider-name>`、`axon doctor --check provider` |
| 配置或认证异常 | `axon config validate`、`axon auth status` |
| MCP 或 Skill 不可用 | `axon mcp list`、`axon skills --summary` |
| 文件语义查询异常 | `axon lsp servers`、`axon doctor --check lsp` |
| Memory 结果异常或怀疑索引损坏 | `axon memory stats`、`axon memory doctor`、`axon memory search <query>`；确认 `.index` 损坏可运行 `axon memory doctor --repair`（只重建加速索引，不改 `.md` 卡片）；仍异常再检查对应库 `cards/` 下 `.md` 是否被外部删改或写坏 YAML |
| 人设不生效或人格状态异常 | `axon persona validate`、`axon persona status`、`axon doctor --check persona`；人设格式无效时该轮不装配人格，回合照常继续 |
| 会话读取或恢复异常 | `axon debug session show <session-id>`、`axon debug session read <session-id>`、`axon debug session doctor` |
| Daemon、Cron 或网关异常 | `axon daemon status`、`axon daemon health`、`axon cron list`、`axon config get remote.gateway.http_bind` |
| 界面一直停在「正在准备本轮」「正在连接供应商」或「生成中」 | 这多半是一轮已经死掉的僵尸态：`axon doctor --check daemon` 读租约，0 表示进程在跑但后台 Worker 已停；再对 `axon daemon health` 看 `host.leaseRemainingMs`（0 即已失效）与 `executions.byStatus.uncertain`。恢复用 `axon daemon restart`；该轮已按中断落库，恢复后需要重发 |
| 桌面端提示「本轮被后端拒绝」 | 这条结论不指向模型或凭据：先看 `axon daemon health` 的 `host.leaseRemainingMs` 是否为正（为负或缺失表示 Worker 已停），再在 `data/logs/axon-<日期>.log` 检索 `database is locked`、`Daemon Host 续租失败` 与 `Daemon Primary Turn 拒绝 Interaction`（拒绝原因按 error 级留痕，含 `layer` 与 `message`）；需要恢复时 `axon daemon restart` 后重发 |
| 停服或升级前需要优雅收口 | 先 `axon daemon drain`，用 `axon daemon health` 看 `executionBacklog.pending` 与 `deliveries.backlog.pending` 是否归零；`stop|restart` 等待窗口 10 秒，超时会强制结束进程树 |
| 事件订阅数不回落 | `axon daemon health` 的 `streamSubscribers`；再用 `scripts/gateway-ws.ps1 -Action subscribe` 对照订阅与退订是否成对 |
| 桌面工作台无窗口或行为异常 | `axon desktop` 启动入口、`axon --version`、`current.json` 指向版本目录内是否存在 `axon-desktop.exe`，以及 `axon-desktop.exe --self-check` 的单行 JSON 与退出码 |
| 需要驱动或抓取界面状态 | `--serve <端口>` 调试桥（`GET /events`、`POST /rpc`）或 CDP（`WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`），细节见 [desktop-app.md](desktop-app.md) |
| HTTP 接口返回 401 | `AXON_GATEWAY_API_TOKEN` 环境变量或配置相邻 env 文件中是否已配置一致凭据；用的是普通 Key 时确认该 Key 未吊销、且没把 `axon_key_...` 明文抄错；token 与 `data/gateway/auth-keys.json` 都为空时除配对兑换外其余路由一律 401 |
| HTTP 接口 404 且路径含 provider | 运行根下 `events/<provider>/` 与解析脚本是否已配置 |
| HTTP 接口 411 或 415 | 补 `Content-Length`，并把 `Content-Type` 设为 `application/json` |
| HTTP 接口 429 或 503 | 连接或处理队列已满、准备失败；稍后重试并读取回执正文的错误码 |
| WS 握手 401 或 404 | token 是否与 Daemon 一致（WS 不支持查询串 token）、路径是否为 `/gateway/v1/ws` |
| WS 回 `invalid_json` | 订阅帧漏了 `workspaceId`，或字段名不是 camelCase |
| WS 回 `subscription_rejected` | 目标 Interaction 不存在，或所属会话与请求工作区不匹配 |
| WS 已 `subscribed` 但无事件帧 | 先用 `GET /gateway/v1/interactions/<id>` 确认目标状态，再区分「已结束无历史帧」与「未订阅成功」 |

## 处理原则

- 保存非敏感错误、request ID、session ID 和命令回执，便于后续核验。
- 不展示 API key、token、OAuth 凭据或外部服务密钥。
- 先从错误直接涉及的 provider、配置、Skill、MCP 或服务状态开始；只有在用户要求修复时才修改设置或重启服务。
- 写入或重启后，重新执行对应的只读检查，确认状态而不是只根据自然语言输出判断。
