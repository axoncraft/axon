# 贡献指南
**Read this in other languages:** [English](./CONTRIBUTING.en.md)


感谢你关注并参与 Axon 的开源建设。Axon 是基于 Rust 构建的专属助理（Personal Agent）与多端战术协同平台。

---

## 1. 项目架构与 Crate 布局

Axon 是基于 Rust 2024 Edition 构建的 Cargo Workspace，包含 41 个 `axon-*` crate。系统严格遵循**洋葱架构（Onion Architecture）**设计范式；核心领域层 `axon-domain` 不依赖 CLI、TUI、Provider、数据库、异步 Runtime 或文件系统等基础设施实现，边界由 Cargo manifest 与架构守卫共同约束。

按依赖方向由外向内分层，完整清单以根 `Cargo.toml` 的 `[workspace].members` 为准：

```text
入口与宿主层
  axon-cli                 CLI 命令解析、子命令编排与多端入口
  axon-desktop             基于 Tauri 2 的跨平台桌面工作台
  axon-tui-runtime         基于 Ratatui 的全屏终端交互
  axon-launcher            稳定入口与不可变版本树切换
  axon-daemon              后台常驻宿主、网关与排他调度

应用与运行时层
  axon-agent-runtime       Agent 循环、工具分发与子代理委派
  axon-session-runtime     Session 运行时引擎与状态分发
  axon-session             Interaction、Goal、Turn 持久化与领域服务
  axon-eventlog            分帧压缩的会话事件日志
  axon-memory              Memory 权威存储与 Schema
  axon-memory-read         Memory 召回与检索投影
  axon-memory-write        Memory 准入与显式写入
  axon-memory-ops          Memory 治理与自愈流水线
  axon-apply               文件编辑应用执行与安全审计
  axon-output-filter       工具输出过滤与 Token 节省
  axon-patch-model         补丁数据模型与纯计算

协议与领域层
  axon-protocol            跨 crate 共享协议与 Wire DTO
  axon-prompts             系统提示词模板与装配
  axon-context-fragments   动态上下文 Fragment 投影
  axon-domain              核心领域模型与契约（洋葱内层）
  axon-config              配置 Schema、加载、校验与 Setup 事务
  axon-env                 运行环境探测
  axon-persona             人格内核、状态机与表达策略

接入适配层
  axon-provider-transport  Provider HTTP / WebSocket 通信与流式处理
  axon-rustls-provider     进程级 Rustls TLS 证书与 Provider
  axon-mcp-runtime         外部 MCP 客户端适配与工具注册
  axon-voice / axon-voice-bridge / axon-voice-protocol
                           语音领域模型、桥状态机与管道帧协议

通用基础设施
  axon-jsonl               JSONL 读写底座
  axon-time                时间戳与时钟抽象
  axon-process             子进程平台隔离与管道保护
  axon-shell-assoc         系统文件关联
  axon-fs-walk             高性能文件遍历
  axon-crypto              加密、哈希与签名
  axon-display             终端与前端共享的显示格式化
  axon-client-identity     客户端身份
  axon-turn-view           轮次视图模型
  axon-webview2-failure    WebView2 失败诊断

测试支持
  axon-fixtures            测试 Fixture 与确定性样例
  axon-test-support        测试临时产物隔离设施（仅 dev-dependencies）
```

---

## 2. 核心架构设计原则

1. **洋葱架构 (Onion Architecture)**：领域模型位于洋葱最内层，严禁依赖外部框架、数据库或 UI。
2. **SOLID 原则**：单一职责、开闭原则、里氏替换、接口隔离与依赖倒置。
3. **二态权限裁决**：所有工具调用在执行前统一裁决，仅产生 `Allowed`（直接放行并审计）与 `Forbidden`（携带结构化错误拒绝）。
4. **单写边界**：后台守护进程独占主执行流与持久状态写入；桌面端与前端仅做增量状态投影与指令派发。
5. **路径无关性 (Path-Agnostic)**：**严禁**在源码、脚本、配置、文档与命令示例中写死任何本机绝对路径（用户目录、盘符、某台机器特有路径）。一律使用相对路径或环境变量（`$HOME` / `%USERPROFILE%`）表达。

---

## 3. 本地开发与质量门禁

提交代码或发起 Pull Request 之前，必须在本地完整跑通以下质量校验链：

| 校验项 | 命令 | 说明 |
|---|---|---|
| **代码格式** | `cargo fmt --all --check` | 验证 Rust 源码风格 |
| **静态分析（含类型检查）** | `cargo clippy --workspace --all-targets -- -D warnings` | 全工作区零警告。不再单跑 `cargo check`：clippy 内部就是用 clippy-driver 跑一遍 check 再叠加 lint，两者产物因编译器不同无法复用，单跑 check 只会多编一遍 |
| **单元与集成测试** | `cargo test --workspace` | 全模块自动化功能测试。本地门禁只跑变更 crate；CI 的 Linux 腿跑全量，Windows / macOS 腿只跑含平台条件编译的 15 个 crate |
| **架构合规性** | `python tools/check-architecture.py` | 校验洋葱分层、命名一致性、单文件 ≤ 700 行 |
| **文档与链接** | `python tools/check-docs.py` | 校验全仓 Markdown 零坏链、UTF-8 without BOM 与产品文档清洁度 |
| **版本一致性** | `python tools/check-versions.py` | 各 crate 版本与 Android versionCode 同源 |
| **桌面 UI 契约** | `python tools/check-ui-contract.py` | 校验无破折号、无全局滚动监听、动效与令牌合规 |
| **编译期 lint 豁免** | `python tools/check-lint-allows.py` | 未登记的 `#[allow(...)]` 与 `#![allow(...)]` 一律失败，白名单见 `tools/lint-allowlist.txt` |
| **门禁隔离运行** | `pwsh -File tools/run-gates.ps1` | 在临时 `USERPROFILE`/`HOME` 与临时运行态根里执行测试与性能测量，并校验真实 daemon 存活；凡是会执行代码的门禁一律走这个入口，直接裸跑 `cargo test` 会与运行中的 daemon 抢租约。脚本固定用 6 路编译与测试并发（内存约束下的经验值：实测 8 路 release 编译会把可用内存压到 1333MB 并进入换页区），避免压穿内存反而拖停真实 daemon。性能契约默认不跑（需确定性构建，用 `-Perf` 显式触发） |
| **Prompt Cache 诊断** | `python tools/prompt-cache-report.py --since-hours 24` | 不是门禁，用于按会话汇总运行时落盘的缓存样本：累计命中率、首调命中也、前缀稳定率、断点覆盖占比、平均静态前缀与对话 token、静态块漂移定位、断裂原因分布；`--dir` 可指向任意样本目录，缺省读运行态根下的 `data/prompt-cache-metrics` |

**UI 门禁的触发范围**：`crates/axon-desktop/ui/**` 与 `crates/axon-mobile/ui/**` 各自只点亮本端；
`packages/axon-ui-core/**` 是两端共同消费的共享源码（两端 `tsconfig.json` 均把 `packages/axon-ui-core/src` 纳入 `include`，并用 `@axon/ui-core/*` 路径映射直取源码），
因此它的改动会同时点亮桌面端与移动端的 `build`、`lint + test`，以及 `check-ui-contract.py`。
只改共享包而两端一次都不构建，等于这次改动没有经过任何一份 tsconfig 检查。

### 桌面端开发与构建（`crates/axon-desktop/ui`）

桌面端构建必须遵守前端先于后端的构建时序：

```bash
# 1. 切换至前端工程目录
cd crates/axon-desktop/ui

# 2. 依赖还原
npm ci

# 3. 运行代码检查与测试
npm run lint
npm test

# 4. 构建前端生产产物 (输出至 dist)
npm run build

# 5. 回到仓库根目录编译桌面二进制
cd ../../..
cargo build -p axon-desktop --release --locked
```

---

## 4. 测试隔离规范

`cargo test` 执行后工作区必须保持 100% 干净，测试不得在仓库或系统中遗留未回收的数据：

- **临时路径一律走 `axon-test-support`**：使用 `axon_test_support::test_temp_root()` 获取当前测试线程独占的隔离根目录，用完自动安全回收。
- **配置与运行态隔离**：测试中的运行态数据根必须指向临时目录，严禁指向仓库内路径。
- **连接池显式关闭**：持有 SQLite 连接池句柄的测试必须在删除临时目录前显式关闭连接，防止 Windows 平台文件锁定导致删除失败。

---

## 5. 提交与 PR 规范

1. **Commit 信息**：使用清晰的中文提交说明，直击核心改动要点。
2. **敏感信息自检**：严禁提交包含真实 API 密钥、Token、私钥证书或未脱敏配置的任何文件。
3. **相关文档同步**：核心逻辑、命令或 API 变更时，必须同步更新相关文档及 `docs/skills/operate-axon/`。

---

## 6. 社区协作与评审

- **缺陷与建议**：通过仓库 Issue 模板提交。先搜索既有 Issue，按模板补齐版本、受影响入口与复现步骤。
- **安全漏洞**：不要开公开 Issue，按 [安全策略](./SECURITY.md) 的私密渠道报告。
- **Pull Request**：按 PR 模板填写变更说明、影响面与验证证据；门禁未全绿的 PR 不进入评审。
- **评审期望**：围绕正确性、边界条件、跨平台影响与文档一致性给结论；作者负责在合并前消除未决项。
- **协作约定**：所有项目空间适用 [行为准则](./CODE_OF_CONDUCT.md)。

---

## 7. 分支模型与合并（trunk-based）

`master` 是唯一长期分支，任何时刻都应处于可发布状态。

| 分支 | 用途 | 生命周期 |
|---|---|---|
| `master` | 唯一集成分支，受保护 | 永久 |
| `feat/<slug>` | 新功能 | 短命，建议不超过 5 天 |
| `fix/<slug>` | 缺陷修复 | 短命 |
| `chore/<slug>`、`docs/<slug>`、`deps/<slug>` | 工程杂务、文档、依赖升级 | 短命 |

- 所有分支从 `master` 切出、合回 `master`，合并后立即删除，仓库长期只保留 `master`。
- `master` 受分支保护：必须走 PR，且三项必需检查（`Check (ubuntu-latest)`、`Check (windows-latest)`、`Check (macos-latest)`）全绿。
- 管理员账号当前保留绕过权限，只用于构建口径类紧急修复；常规改动一律走 PR。
- 禁止强制推送 `master`；推送被拒时先 `pull --rebase` 再重试。

## 8. 提交信息规范

squash 合并时 PR 标题即最终提交信息：

```text
<type>(<scope>): <中文摘要>

<正文：为什么改、影响面、验证方式>
```

- `type` 取值：`feat`、`fix`、`refactor`、`perf`、`docs`、`test`、`build`、`ci`、`chore`、`revert`。
- `scope` 取值：crate 名或 `ci`、`docs`、`deps`，例如 `feat(desktop)`、`fix(agent-runtime)`。
- 摘要不超过 50 字；全文不使用 en/em 破折号。
- 破坏性变更在正文首行写 `BREAKING CHANGE:` 并说明迁移方式。

## 9. 发布流程

1. 版本号遵循语义化版本；0.x 阶段 MINOR 承载功能、PATCH 承载修复。
2. 在 `master` 上打 annotated tag `vX.Y.Z`，由 `.github/workflows/release.yml` 出包。
3. tag 只允许打在 `master` 上；指向其它分支的 tag 不进入发布。
4. `CHANGELOG.md` 按 Keep a Changelog 维护，发布前补齐当次版本段落。

## 10. 依赖升级

- Dependabot 每周提一次，patch 与 minor 分组，单生态待处理上限 3。
- 大版本不自动提，需维护者显式发起，并在 PR 中说明影响面与三平台检查结果。
- 只接受稳定版；`alpha`、`beta`、`rc`、`canary`、`next` 一律不引入。
- 改动 `Cargo.lock` 的 PR 必须核对三平台检查结果。
- 功能 PR 不得夹带依赖升级。
