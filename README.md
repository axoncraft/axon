# Axon
**Read this in other languages:** [English](./README.en.md)


<p align="center">
  <img src="docs/images/axon-logo.png" alt="Axon Logo" width="220">
</p>

<p align="center">
  <strong>知你所想，办你所托。</strong><br>
  <sub>一个住进你工作区与生活节奏的专属助理：桌面、手机、终端与脚本，共用同一个大脑。</sub><br>
  <sub><em>Knowing Your Intent, Delivering Your Outcome.</em></sub>
</p>

<p align="center">
  <code>MIT License</code> · <code>Rust 2024</code> · <code>Windows / macOS / Linux</code> · <code>CI</code>
</p>

---

Axon 不是又一个聊天窗口。它把**会话、记忆、人格、工具与语音**收进同一套运行时：你在书房开的头，可以在通勤路上接着说；你在手机上说出的一句话，会回到电脑里继续执行。

它也不把你锁在某一块屏幕上。桌面工作台、手机与平板、终端全屏界面、无头命令行，只是四个入口，背后是同一个助理、同一份上下文、同一套权限边界。

<p align="center">
  <img src="docs/images/axon-desktop-paper.png" alt="Axon Desktop 桌面工作台（纸白主题）" width="920">
  <br>
  <sub>Axon Desktop 纸白工作台：流式代码改动、记忆写入提示、倒计时交互式问答卡与右侧资源面板同屏协同。</sub>
</p>

**2 分半完整真机演示（1080p）**

https://github.com/user-attachments/assets/5aa50dc5-9d90-4b3f-badc-4721c914ffcc

<sub>若所在网络无法加载在线播放器，可直接下载原画：<a href="https://github.com/axoncraft/axon/releases/download/v0.0.13/axon-promo-1080p.mp4">axon-promo-1080p.mp4（GitHub Release）</a></sub>

## 为什么值得深入了解

| 常见的割裂 | Axon 的做法 |
| --- | --- |
| 换一个设备，就换一个「脑子」 | 会话、记忆、技能与人格跨端同源；换端只换入口，不切割历史 |
| 语音只能问一句、答一句 | 前台即时口语回应，复杂任务口头接单后转后台执行，回聆听继续聊 |
| 关掉窗口，任务就断在半路 | 后台守护进程托管执行；界面关了工作继续，回来从上次的位置接着读 |

想先看产品全貌，从[系统概览](./docs/overview.md)开始；想立刻用起来，直接跳[快速开始](#快速开始)。

## 四种形态，一个助理

| 形态 | 适合谁 | 你能做什么 | 进入方式 |
| --- | --- | --- | --- |
| **桌面工作台 (Axon Desktop)** | 需要长期开着、边看边改 | 多工作区、独立任务会话、问答卡片、文件预览、集成终端、目标与用量看板 | `axon desktop` |
| **移动端 (Axon Mobile)** | 在手机或平板上随时巡检与跟进 | 扫码接入、流式阅读、连续语音、图片分享、目标与记忆、通知深链 | App 内扫码配对（`axon gateway pair`） |
| **终端全屏 (TUI)** | 习惯在终端里连续作业 | 全屏对话、快捷键切会话、状态栏实时读数、斜杠命令 | `axon` 或 `axon "prompt"` |
| **无头命令 (Run)** | 脚本、自动化、CI/CD | 单次执行、结构化 JSON 输出、把 Axon 接进已有流水线 | `axon run "prompt"` |

> 会话来源只标注在轮次上，不切割会话本身：桌面先聊两轮，手机再接一轮，终端里打开同一条会话，历史都在。

<p align="center">
  <img src="docs/images/axon-tui-cli.png" alt="Axon 全屏终端 TUI 与无头命令行 CLI" width="920">
  <br>
  <sub>左侧为 Ratatui 全屏终端 TUI（实时状态读数与流式输出），右侧为无头 CLI（多模型清单、外部事件接入、JSON 管道输出与手机扫码配对）。</sub>
</p>

## 核心能力

### 桌面工作台：会话、文件与终端在同一屏

多工作区与独立任务会话，实时流式 Token 投影，交互式问答卡片（超时自动挂起，随时补答唤醒），文件预览与系统应用打开，集成终端，以及目标看板、记忆管理、用量与延迟诊断、模型与 MCP 可视化设置。支持纸白与黑曜石双主题瞬切，以及常驻屏边的独立系统级桌面灵动岛，长时间工作不吵。

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/images/axon-desktop-obsidian.png" alt="Axon Desktop 黑曜石深色主题" width="100%">
      <br>
      <sub>黑曜石深色主题与交互式问答倒计时预警</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/images/axon-desktop-island.png" alt="独立系统级桌面灵动岛" width="100%">
      <br>
      <sub>独立系统级桌面灵动岛：常驻屏边、实时进度与快捷回复</sub>
    </td>
  </tr>
</table>

### Axon Mobile：把工作台装进口袋

面向 Android 与 iOS/iPadOS 的原生遥控客户端。一次性扫码配对，可切局域网直连、公网 HTTPS 或零配置内网穿透；手机不跑模型推理，也不直连运行数据，全部读写经网关。支持流式阅读、图片分享、连续语音双脑对话、目标与记忆看板、离线系统推送与深链直达，手机、折叠屏与平板五态自适应布局。详见 [Axon Mobile 移动端](./docs/mobile.md)。

<p align="center">
  <img src="docs/images/axon-mobile-adaptive.png" alt="Axon Mobile 手机与平板自适应布局" width="920">
  <br>
  <sub>Axon Mobile 手机与平板自适应布局：跨端同步待答确认卡、App 内随身微岛与 3D 记忆时间轮。</sub>
</p>

### 语音双脑：嘴里说着，后台办着

连续语音对话，16 kHz 双向流式识别、云端合成朗读，内置轻量降噪。前台语音模型只负责即时口语回应与调度，遇到文件读写、命令执行、检索或复杂推理时，先口头接单，再把活交给后台主会话执行；后台进度可追问、可取消，等待作答的提问卡片可以直接嘴上回答。播报时一键打断，打断只停当前播报，不会误杀已经委派的任务。识别与合成支持火山引擎与阿里百炼两家供应商，配置即热生效。详见 [语音能力](./docs/voice.md)。

### 记忆与人格：越用越懂你

记忆分五类、两个作用域（个人与工作区），写入必须同时给出结论与证据；每条记忆以可直接阅读、可用 Git 管理的 Markdown 文件保存，支持修订本条、替代演进、遗忘回收、归档与时间衰减，索引损坏自动重建，换会话不串味。人格由 `SOUL.md` 单一来源定义，文字与语音共用同一份性格、称呼与不可违背项；模式、熟悉度与习得风格随使用演进，但不会改写你手写的人设。详见 [记忆管理系统](./docs/memory-management.md) 与 [人格系统](./docs/persona.md)。

### 工具、MCP 与 Skills：能动手，也能接入你的系统

内置文件读写与精确编辑、文本与正则检索、Shell 执行与后台作业、交互式提问与任务计划。MCP 支持 stdio 与 streamable HTTP，含 OAuth 授权与凭据安全存储；Skills 用 Markdown 描述可复用工作流，按需装载，不占常驻上下文。详见 [内置工具契约](./docs/tool-schema.md)、[MCP 协议集成](./docs/mcp.md) 与 [Skill 技能系统](./docs/skills.md)。

### 模型路由与后台常驻：不把鸡蛋放在一个篮子里

支持 OpenAI、Anthropic、DeepSeek、Ollama 及兼容供应商；按优先级、权重、会话亲和与健康状态选路，失败自动切换渠道，并保留本轮已经落地的工具副作用。后台守护进程提供 HTTP 与 WebSocket 单口网关、跨工作区并发、长周期 Goal、Agent Cron 定时任务与 Token 用量审计；不可变版本树加稳定 launcher，支撑零停机覆盖升级。

## 架构全景

<p align="center">
  <img src="docs/images/axon-architecture.png" alt="Axon 架构全景" width="920">
</p>

Axon 以四端为入口、以守护进程为中枢、以同一套 Agent 运行时承接模型、工具、MCP、技能、记忆与人格。严格洋葱架构，依赖方向由外向内，领域层与基础设施彻底解耦。移动端与桌面端不在客户端跑推理：它们经网关读写会话、文件、问答与看板；公网接入走一次性配对签发的独立设备 Key，可选零配置穿透与端到端加密。各层 crate 归位见[贡献指南](./CONTRIBUTING.md#1-项目架构与-crate-布局)。

## 快速开始

### 1. 安装

**Windows (PowerShell)**：

```powershell
irm https://raw.githubusercontent.com/axoncraft/axon/master/scripts/install.ps1 | iex
```

**macOS / Linux**：

```bash
curl -fsSL https://raw.githubusercontent.com/axoncraft/axon/master/scripts/install.sh | sh
```

安装程序会部署 CLI、稳定 Launcher 与后台 Daemon，并在 `~/.axon/` 初始化用户环境。安装根可用 `AXON_INSTALL_ROOT` 覆盖，默认 `~/.axon/bin`。

### 2. 初始化

```bash
axon setup
```

向导会引导你选择模型供应商、填写 API 密钥，并生成网关通信凭据。密钥保存在 `~/.axon/.env`，不会进入对话或常规状态报告。

### 3. 跑第一个任务

```bash
axon "分析当前仓库的核心架构与主要依赖"   # 进入终端 TUI
axon desktop                               # 打开桌面工作台
axon run "检查依赖并报告潜在安全风险"       # 脚本或 CI 里单次执行
```

### 4. 把手机接上

```bash
axon gateway pair --label "我的手机"
```

用 Axon Mobile 扫描终端或桌面端「设置 › 连接」生成的二维码，即可兑换独立设备密钥并完成连通性探测。启用内网穿透后，配对载荷会带上宿主机公钥指纹与中继地址，没有公网 IP 也能加密接入。

### 5. 打开语音

桌面端在「设置 › 语音」里配置输入设备、前台模型与语音供应商，也可以直接运行：

```bash
axon setup voice
```

配好 ASR 与 TTS 产品即可使用，没有总开关。桌面端点击输入坞麦克风或长按空格 3 秒唤醒；移动端点击输入坞麦克风发起连续语音对话。

## 常用命令

| 我想… | 命令 |
| --- | --- |
| 打开桌面工作台 | `axon desktop` |
| 在终端里继续 | `axon` 或 `axon "prompt"` |
| 单次执行并拿到 JSON | `axon run --format json "prompt"` |
| 让手机接入 | `axon gateway pair --label "我的手机"` |
| 查看移动端推送设备 | `axon gateway push devices` |
| 配置或检查语音 | `axon setup voice` |
| 管理定时任务 | `axon cron --help` |
| 查看 Token 与成本 | `axon usage` |
| 全链路自检 | `axon doctor` |
| 平滑升级 | `axon upgrade` |

完整子命令与参数以 `axon --help`、`axon <COMMAND> --help` 为准，参见 [CLI 命令参考](./docs/cli.md)。

## 文档导航

完整文档请访问 [Axon 文档中心](./docs/README.md)。

**概念与架构**

- [系统概览](./docs/overview.md)：产品定位、四种形态、一次请求的全过程与能力边界
- [核心概念](./docs/concepts.md)：会话、轮次、交互、后台工作与工作区
- [记忆管理系统](./docs/memory-management.md)：Markdown 记忆卡片、混合检索与记忆治理
- [人格系统](./docs/persona.md)：人设格式、模式推导、人格状态与体积预算
- [语音能力](./docs/voice.md)：双脑协同、交互范式、供应商协议、状态机与排障契约

**使用指南**

- [快速上手](./docs/quickstart.md)：安装、配置向导与环境搭建
- [Axon Desktop 桌面工作台](./docs/desktop.md)：多会话、问答卡片、目标看板与设置中心
- [Axon Mobile 移动端](./docs/mobile.md)：扫码配对、触控交互、连续语音与系统通知
- [终端 TUI](./docs/tui.md)：Ratatui 全屏终端操作与按键绑定
- [CLI 命令参考](./docs/cli.md)：完整子命令与参数规范
- [配置指南](./docs/configuration.md)：`config.toml` 配置项深度解析

**扩展与协同**

- [大模型 Provider](./docs/providers.md)：模型路由、参数映射与 Prompt Cache
- [Daemon 守护进程](./docs/daemon.md)：网关通信、后台作业、内网穿透与平滑升级
- [MCP 协议集成](./docs/mcp.md)：Model Context Protocol 服务器接入与 OAuth
- [Skill 技能系统](./docs/skills.md)：自定义技能编写与运行态规范
- [内置工具契约](./docs/tool-schema.md)：工具参数 Schema 与行为规约

**运维与贡献**

- [使用统计与成本](./docs/usage.md)：用量查询、成本看板与未定价说明
- [故障排查](./docs/troubleshooting.md)：连接、语音、后台服务与常见异常
- [安全基线](./docs/security-baseline.md)：连接形态、传输信任、凭据与访问边界
- [界面设计规范](./docs/design/README.md)：桌面端视觉、令牌与 UI 开工契约
- [贡献指南](./CONTRIBUTING.md)：源码架构分层、规范与开发工作流

## 示例与配置样板

仓库内置可直接参照的配置样板与接入样例，避免从零手工拼写：

| 文件 | 用途 |
| --- | --- |
| [`config.example.toml`](./config.example.toml) | 带逐字段注释的完整配置样板，对应用户级配置文件 `~/.axon/config.toml` |
| [`.env.example`](./.env.example) | 环境变量与 API 密钥模板，复制到用户配置目录并填写真实值 |
| [`mcp_stdio.example.json`](./mcp_stdio.example.json) | MCP stdio 服务器注册样例 |
| [`mcp_streamable_http.example.json`](./mcp_streamable_http.example.json) | MCP streamable HTTP 服务器注册样例 |
| [`installer/windows/README.md`](./installer/windows/README.md) | Windows MSI 构建与安装说明 |
| [`homebrew/axon.rb`](./homebrew/axon.rb) | Homebrew formula |

配置项含义见 [配置指南](./docs/configuration.md)，MCP 接入方式见 [MCP 协议集成](./docs/mcp.md)。

## 本地开发与构建

本项目基于 Rust 2024 Edition 构建，桌面端前端采用 React 19 + Vite + Tailwind CSS，移动端复用同一套客户端底座。

```bash
# 1. 代码格式化校验
cargo fmt --all --check

# 2. 工作区编译检查
cargo check --workspace

# 3. 静态分析（零警告门禁）
cargo clippy --workspace --all-targets -- -D warnings

# 4. 全量自动化测试
cargo test --workspace

# 5. 架构与文档门禁验证
python tools/check-architecture.py
python tools/check-docs.py
```

改动桌面端界面时，需在 `crates/axon-desktop/ui` 目录下追加前端门禁：

```bash
npm ci
npm run build
npm run lint
npm test
```

并在仓库根执行 `python tools/check-ui-contract.py`。桌面端二进制内嵌前端产物，必须先构建前端再构建 Rust。详细规范请参阅 [贡献指南](./CONTRIBUTING.md)。

## 参与贡献

欢迎提交 Issue 与 Pull Request。参与开发前请阅读：

- [贡献指南](./CONTRIBUTING.md)：架构分层、目录职责、开发工作流与门禁要求
- [行为准则](./CODE_OF_CONDUCT.md)：社区协作的期望行为、适用范围与执行方式
- [安全策略](./SECURITY.md)：漏洞报告的私密渠道、支持范围与处理流程
- [AGENTS.md](./AGENTS.md)：仓库级开发实施准则，包含质量基线、跨平台约定与发布约束
- [界面设计规范](./docs/design/README.md)：涉及界面改动时的必读规范

提交前请确认不含本机绝对路径、凭据与运行态产物，并保证文档门禁与架构门禁全部通过。

## 许可证

本项目基于 [MIT 许可证](./LICENSE) 开源。

## 致谢

Axon 构建在众多优秀开源项目之上，感谢 Rust、Tauri、Ratatui、React、Vite 等上游项目及其维护者，也感谢所有为本项目提交 Issue、建议与代码的贡献者。

版本变更与发行说明见 [CHANGELOG](./CHANGELOG.md) 与 [Releases](https://github.com/axoncraft/axon/releases)。
