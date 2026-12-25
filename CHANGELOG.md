# Changelog

本文件记录 Axon 的重要变更。格式遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，版本号遵循 [语义化版本](https://semver.org/lang/zh-CN/)。

## [Unreleased]

### Changed

- 子代理委派一律后台执行：`delegate_to_fast` 移除 `run_in_background` 参数与同步等待路径，`spawn_agent` 维持固定后台；子代理工具 schema 升到 5，旧参数按未知字段稳定拒绝。

### Removed

- 移除 `memory.embedding.dimension` 全局配置项，Memory 向量维度统一取模型目录中所选模型的 `embedding_dimension`（未配置时默认 `1024`）；旧配置中残留的 `dimension` 键会被忽略。

## [0.0.5] - 2026-12-05

供应商调用契约与上下文预算按 deepseek-harness 口径收敛：

- 有界调用：单一 300000ms 等待覆盖建连、上传、首字节与流内空闲；统一 ProviderFailure 与稳定失败码，上下文溢出与请求过大不再重试。
- 上下文预算：压缩触发线为 min(W × 0.8, W − 请求输出上限 − 65536)，工具结果按 8192/4096/1024 字符裁剪并保留归档回读。
- 溢出恢复：上游报上下文溢出时强制换窗，只有窗口真的被替换后才重发一次。
- 崩溃续跑：调用标识按交互或运行会话派生，重启后复用同一轮次，不重复投递用户消息、不重复执行工具，续跑完成后终态可覆盖为 Completed。
- 门禁：新增 provider 调用契约、多会话并发性能、启动收敛幂等三条门禁，并接入全仓门禁链。

暂无尚未发布的功能、变更或修复记录。

## 版本记录

每次发布由 GitHub Release 随发行产物一并维护，包含修复项、变更项与升级注意事项：

- 最新发行：[Releases](https://github.com/axoncraft/axon/releases/latest)
- 全部发行：[Releases](https://github.com/axoncraft/axon/releases)

升级前请阅读对应发行说明中的破坏性变更与迁移步骤；升级后确认 `axon --version` 与 Daemon 版本一致。

[Unreleased]: https://github.com/axoncraft/axon/compare/master...HEAD
