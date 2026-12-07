# 通知机制接口契约 v1

> 2026-12-05 定稿。三路并行开发的唯一对齐依据；实现可以改内部，契约字段不得擅改。

## 1. 领域类型（axon-domain）

```rust
pub enum InteractionKind {
    UserInput,
    SystemNotice,
    Notification,
}

pub enum NotificationStatus {
    Info,
    Running,
    Success,
    Warning,
    Error,
}
```

`InteractionRecord` 新增字段（全部 `#[serde(default)]`，序列化时 None 省略）：

| 字段 | 类型 | 约束 |
|---|---|---|
| `kind` | `InteractionKind` | 默认 `UserInput` |
| `title` | `Option<String>` | 通知标题，≤200 字符 |
| `notify_status` | `Option<NotificationStatus>` | 仅通知使用 |
| `icon` | `Option<String>` | 枚举字符串，见 §5 |
| `wake` | `bool` | `UserInput` 恒 true；通知默认 false |
| `correlation_key` | `Option<String>` | 聚合键，≤256 字符 |
| `expires_at_ms` | `Option<u64>` | 通知过期时间 |
| `payload` | `Option<serde_json::Value>` | `progress` / `links` 等扩展 |

语义：

- `UserInput`：现有行为完全不变；新增字段为 None / true。
- `Notification`：`content` 存 summary；`attachments/model/reasoning_effort` 保持 None。
- `SystemNotice`：系统提示，不可领取，不进入模型上下文。

**硬约束**：`SELECT_CLAIMABLE_INTERACTIONS` 必须只领取 `kind = 'user_input'` 的记录。

## 2. wire 协议（axon-protocol）

schema 升为 `axon.wire.v4`。

```rust
WireEventKind::Notification(WireNotificationEvent)

pub struct WireNotificationEvent {
    pub notification_id: String,
    /// "notification" | "system_notice"
    pub kind: String,
    pub title: String,
    pub summary: String,
    /// "info" | "running" | "success" | "warning" | "error"
    pub status: String,
    pub icon: String,
    pub wake: bool,
    pub at_ms: i64,
    pub correlation_key: Option<String>,
    pub progress: Option<WireNotificationProgress>,
    pub links: Vec<WireNotificationLink>,
}

pub struct WireNotificationProgress {
    pub current: u64,
    pub total: Option<u64>,
    pub label: Option<String>,
}

pub struct WireNotificationLink {
    pub label: String,
    pub href: String,
}
```

序列化：`#[serde(rename_all = "camelCase")]`，可选字段 `skip_serializing_if`。

## 3. HTTP 入口

```
POST /gateway/v1/notifications
Authorization: Bearer <token>
Content-Type: application/json
```

请求体：

```json
{
  "notificationId": "codex-task-20261205-3",
  "sessionId": "01M92...",
  "workspaceId": "workspace-...",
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
  "links": [{ "label": "安装日志", "href": "https://example.test/build.log" }]
}
```

响应：`202 {"notificationId":"...","accepted":true}`。

错误码（稳定字符串）：`invalid_json` / `invalid_event` / `session_missing` / `workspace_mismatch` / `event_expired` / `rate_limited`。

- `links[].href` 只接受 `http://` 与 `https://`。端侧只会用系统浏览器打开链接，`file://`、`axon://` 一类 scheme 在两端的 WebView 里都打不开，进到卡片上只会变成「点了没反应」，因此在入口直接判 `invalid_event`，不做端侧兜底。

## 4. CLI 入口

```
axon notify send --session <id> --title <t> --summary <s>
                 [--status info|running|success|warning|error]
                 [--icon <icon>] [--task-id <id>] [--correlation-key <k>]
                 [--wake | --passive] [--expires-in 1h] [--json]

axon notify list --session <id> [--limit 50] [--json]
axon notify dismiss --session <id> --notification <id>
```

- 默认 `passive`。
- `--json` 输出稳定结构，供脚本消费。
- 网络地址与 token 复用现有 `axon` 客户端配置。

## 5. 图标与状态

`icon` 是一个字符串，三种形态（协议只传字符串，不传图片字节）：

| 形态 | 取值 | 端侧处理 |
|---|---|---|
| 工具标识 | `tool/<名字>`；名字只允许小写字母、数字、下划线、连字符，≤32 字符 | 按名字查工具图标注册表：已登记显示品牌图标，未登记回退通用工具图标。新增 CLI 不需要改协议 |
| 内置图标 | `check`、`alert`、`clock`、`info` | 映射到端侧内置图形 |
| 图片来源 | `http://` / `https://` 地址（≤2048 字符，不允许空白），或本机绝对路径（Windows 盘符、UNC、POSIX 根路径，≤1024 字符） | 远程地址直接加载（带 `referrer-policy: no-referrer`）；本地路径走附件字节通道读取；加载失败都回退到内置图标 |

- 图片来源中的 `data:`、`file://`、自定义 scheme 与相对路径一律拒绝；本地路径是否存在由端侧读取时决定。
- 通知机制不认识任何具体 CLI，也不内置任何品牌图形：品牌 logo 由派发方以图片来源（本机路径或远程地址）传入；只拿到 `tool/<名字>` 时端侧显示通用工具图标。
- TUI 不渲染图片：`tool/<名字>` 显示工具名短标签，其余形态不额外占位。

状态映射（三端统一）：

| status | 语义 | 建议色 |
|---|---|---|
| `info` | 普通信息 | 中性 |
| `running` | 进行中 | 主题色/蓝 |
| `success` | 成功 | 绿 |
| `warning` | 警告 | 黄 |
| `error` | 失败 | 红 |

唤醒徽标：`wake=true` 显示「已唤醒」，`false` 显示「进度」。

## 6. 渲染契约

### 桌面（OpenCode 负责）

- `@axon/ui-core/conversation/transcript` reducer 新增 `notification` cell：

```ts
type NotificationCell = {
  kind: 'notification';
  notificationId: string;
  title: string;
  summary: string;
  status: 'info' | 'running' | 'success' | 'warning' | 'error';
  icon: string;
  wake: boolean;
  atMs: number;
  correlationKey?: string;
  progress?: { current: number; total?: number; label?: string };
  links: { label: string; href: string }[];
};
```

- 同 `correlationKey` 折叠为一条，保留最新状态。
- 组件名 `NotificationDock`（固定在输入坞上方；折叠一行、展开列出历史）。通知不进正文时间线，因此不提供时间线卡片；共享的状态元数据与图标解析在 `notificationVisual.tsx`。组件必须遵守 `docs/design/ui-constraints.md` 与 `docs/design/workbench-design-system.md`。
- 链接按钮只走系统浏览器打开 http/https 地址；打不开时把地址复制到剪贴板并直说打不开，不允许出现静默无响应。

### TUI（第二轮，等 wire 落地）

`state.cells.transcript` 增加通知行，格式：

```
[图标] 标题 · 摘要 · HH:MM · 状态 · [已唤醒/进度]
```

### 移动（第二轮）

复用 `notifications.rs` 前后台分流；前台同会话只更新 cell，后台弹系统通知，深链 `axon://session/<id>?notification=<nid>`。

## 7. 并行写集（不得越界）

| 路 | 工具 | 写集 |
|---|---|---|
| A | Claude | `crates/axon-domain/src/model/`、`crates/axon-session/src/`、`crates/axon-daemon/src/application/` |
| B | Codex | `crates/axon-protocol/src/wire/`、`crates/axon-daemon/src/infrastructure/gateway_http*.rs`、`crates/axon-cli/src/notify_commands/` |
| C | OpenCode | `packages/axon-ui-core/src/conversation/transcript/`、`packages/axon-ui-core/src/components/conversation/`、`crates/axon-desktop/ui/src/components/conversation/` |

规则：

- 只改自己写集内的文件；需要改契约由本人记录在交付说明里，由主 Agent 统一裁决。
- 各自只跑自己 crate 的定向检查（`cargo check -p <crate>` / `npm run build`），全仓门禁由主 Agent 最后统一跑。
- 不提交 git，不切分支，不动其他路正在写的文件。
- 工作区已有未提交改动（见 `git status` 基线），不得回滚或覆盖与本次无关的改动。

## 8. 验收

1. `cargo check --workspace` 通过（整合后）。
2. passive 通知：落库、发 wire、不创建 turn、不进入 provider messages。
3. 同 `correlationKey` 连发 10 条，渲染折叠为 1 条，历史可查。
4. `wake=true` 触发一轮 turn，且能识别为系统通知。
5. 桌面、TUI 均出现通知 cell，字段与 §6 一致。
6. `cargo fmt --all --check`、`clippy`、`cargo test`、`python tools/check-architecture.py` 全绿。

## 9. 实现补充（会话级投递，2026-12-05）

第一轮实现只把通知写成 wire 事件，端侧没有订阅路径；本轮补齐为**会话级事实**：

- 订阅：WebSocket 前缀 `session-notifications:<sessionId>`，与 `interaction:`（正文）、
  `session-turns:`（轮次头）并存。首帧会补齐该会话当前未撤回、未过期的最多 200 条通知；
  因此重开会话也能看到历史。
- 事件类型：`notification`（载荷即 §2 的 `WireNotificationEvent`）与
  `notification.dismissed`（载荷 `{ "notificationId": "..." }`）。
- 归属：桌面/移动端把通知放进**会话级通知集合**，按 `correlationKey` 折叠并保留最新状态；
  不放进任何用户轮次，因此自动折叠不会吞掉卡片，跨轮同键也不会重复。
- 身份：`notificationId` 按会话命名空间隔离（来源键为 `sha256(sessionId:notificationId)`）。
  同一 id 出现在另一个会话时返回 `invalid_event` 冲突，不再静默覆盖。
- 文本：标题与摘要允许换行与制表符（构建日志可直接作为摘要）；其余控制字符仍拒绝。
- 迁移：`inbox` 18 升 19 同时建立领取队列的局部索引
  `inbox_claimable_recent(received_at_ms, interaction_id) WHERE kind='user_input' AND terminal_kind IS NULL`，
  通知风暴下领取扫描不退化。

验收补充：同 `correlationKey` 连发 10 条在桌面只保留 1 张卡；撤回帧到达即移除；
通知不产生任何 turn。

### 9.1 展示位置（2026-12-06）

通知固定展示在输入坞上方，不进入正文时间线：

- 桌面与移动端：`NotificationDock` 挂在 `PlanDock` 之后、`InputDock` 之前；折叠态只留最新一条，
  展开态列出全部历史（容器内滚动）。
- TUI：输入行上方一行，只显示最新一条与累计条数；点击该行切换展开，展开固定列出最新 3 条，
  不提供滚动，行尾提示与工具行同源（`点击展开` / `点击收起`）；标签与条目圆点按状态着色。
- 三端都读**会话级集合**而不是轮次单元，因此轮次收口折叠不会吞掉通知，跨轮同 `correlationKey`
  也只保留一条。
