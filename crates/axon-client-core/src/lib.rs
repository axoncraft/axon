//! Axon 跨端纯 Rust 客户端核心库。
//!
//! 承载与界面宿主（桌面 Tauri、移动 Tauri）无关的共享能力：
//! 连接档案、探活与 TLS 信任校验、网关 HTTP/WS 协议客户端、
//! 会话流订阅与断点续订、通知判定引擎、工作区与会话投影、语音会话协议，
//! 以及配置、用量、定价、记忆、自动化、目标、MCP/技能等网关客户端。
//!
//! 本 crate 严格禁止依赖 `tauri` 或任何运行态数据库。

/// 自动化任务：Cron 与记忆管理经网关读写。
pub mod automation;
/// 供应商档案与模型目录增删改。
pub mod catalog;
/// 基础配置校验、读写与语音状态网关封装。
pub mod config;
/// 配置类能力经网关的共用客户端。
pub mod config_gateway;
/// 连接档案：端点解析、状态分层、凭据端口与探活。
pub mod connection;
/// 会话：提交、订阅、历史、问答与附件处理。
pub mod conversation;
/// 客户端通知点击直达深链生成与解析。
pub mod deep_link;
/// 上游供应商模型列表发现。
pub mod discovery;
/// 设置内的 MCP 配置、技能清单与人设/准则文档网关读写。
pub mod documents;
/// 网关客户端：HTTP 动词层与失败分类。
pub mod gateway;
/// 语音网关接口封装。
pub mod gateway_voice;
/// 目标看板只读接口。
pub mod goals;
/// 客户端入口身份注入（桌面 / 移动端）。
pub mod identity;
/// 输入历史（与 TUI 共用 composer draft 历史或云档案本地隔离）。
pub mod input_history;
/// 桌面灵动岛浮窗与唤醒词的客户端偏好模型。
pub mod island_prefs;
/// 地理位置协议 DTO、网关调用与 L1 缓存辅助逻辑。
pub mod location;
/// MCP 运行态状态查询与重载。
pub mod mcp_runtime;
/// 移动端系统推送网关管理客户端。
pub mod mobile_push;
/// 移动端通知游标与跨通道去重状态持久化。
pub mod mobile_push_state;
/// 移动端全局实时通知流消费者与增量补偿同步器。
pub mod mobile_push_stream;
/// 跨端共享的纯通知资格判定与摘要文案引擎。
pub mod notifications;
/// 人格状态与形象只读透传。
pub mod persona;
/// 模型定价规则经网关读写。
pub mod pricing;
/// 密钥可视化管理经网关读写。
pub mod secrets;
/// 当前会话上下文归属。
pub mod session_context;
/// 会话置顶、归档与标题清单经网关读写。
pub mod session_menu;
/// 车道数据源与表现层端口。
pub mod session_source;
/// 客户端自身持久化状态视图。
pub mod state;
/// 网关传输抽象端口与直连实现。
pub mod transport;
/// 用量统计经网关读取。
pub mod usage;
/// 实时双向语音会话状态机与宿主流抽象。
pub mod voice;
/// 独立 `[voice]` 段的脱敏整段读写。
pub mod voice_config;
mod voice_transport;
/// 语音 WebSocket 帧编解码。
pub mod voice_wire;
/// 工作区与车道的投影与维护。
pub mod workspace;
/// 工作区文件与附件经网关的共用客户端。
pub mod workspace_files_gateway;
/// 云档案媒体地址、分块拉取与本地代理目标。
pub mod workspace_media;
