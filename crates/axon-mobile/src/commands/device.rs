//! 移动端设备三事实的 IPC 命令：读取本机设备名、设备标签与设备型号，并维护用户覆盖值。
//!
//! 采集与落盘逻辑集中在 [`crate::device_facts`]，本模块只负责 Tauri 命令边界，
//! 保证界面读到的是与配对上报完全相同的一份事实。

use crate::device_facts::{self, MobileDeviceFacts};

/// 读取本机当前生效的设备名、设备标签与设备型号。
///
/// 三项各自独立：设备名取「用户覆盖优先、系统设备名兜底」，设备标签只取用户填写值，
/// 设备型号直接读硬件。任一项缺省即表示本机没有这项事实。
#[tauri::command(async)]
#[must_use]
pub fn mobile_device_facts() -> MobileDeviceFacts {
    device_facts::facts()
}

/// 更新用户覆盖的设备名与设备标签，返回更新后的完整设备事实。
///
/// 每个参数传 `null` 表示保持现状；传空串或纯空白表示清除覆盖，回落到系统事实。
/// 设备型号是硬件事实，不参与覆盖。
///
/// # Errors
///
/// 名称或标签超出长度上限、包含控制字符，或覆盖值写入失败时返回中文原因。
#[tauri::command(async)]
pub fn mobile_set_device_facts(
    name: Option<String>,
    tag: Option<String>,
) -> Result<MobileDeviceFacts, String> {
    device_facts::set(name, tag)
}
