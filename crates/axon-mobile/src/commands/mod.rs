//! Axon 移动端 IPC 命令模块。

/// 自动化任务（Cron）网关转发命令。
pub mod automation;
/// 移动端系统剪贴板读写命令。
pub mod clipboard;
/// 连接档案、探活、二维码配对与移动端运行态信息命令。
pub mod connection;
/// 会话提交、流式订阅、历史翻页与交互式问答命令。
pub mod conversation;
/// 设备三事实（设备名、设备标签、设备型号）的读取与覆盖维护命令。
pub mod device;
/// 移动端对话渲染、只读看板扩展与深链网关转发命令。
pub mod gateway_extra;
/// 正文图片保存到系统相册命令。
pub mod image_save;
/// 移动端地理位置采集与状态查询命令。
pub mod location;
/// Android 原生位置权限与 LocationManager 定位桥接。
mod location_android;
/// 移动端外观与视图偏好命令。
pub mod preferences;
/// 目标看板、记忆与用量统计只读命令。
pub mod readonly;
/// 对齐桌面端设置的网关配置、模型、语音与文档命令。
pub mod settings;
/// 移动端升级检测、APK 下载与系统安装器拉起命令。
pub mod update;
/// 移动端 APK 双通道断点下载与进度通知实现。
pub mod update_download;
/// 移动端经加密穿透隧道分块代理下载与校验。
mod update_download_tunnel;
/// 移动端更新进度事件广播与 Android 通知栏进度同步。
pub mod update_notify;
/// 移动端连续语音双脑对话命令。
pub mod voice;
/// 移动端语音播报的 Android 音频焦点代办命令。
pub mod voice_focus;
/// 工作区与会话目录命令。
pub mod workspace;
