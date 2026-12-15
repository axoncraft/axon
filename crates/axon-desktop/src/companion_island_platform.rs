//! 桌面灵动岛的跨平台能力探测与逻辑坐标几何引擎（纯计算，无 GUI 依赖）。
//!
//! Windows、macOS 与 Linux X11 支持独立透明置顶浮窗的精确定位；
//! Linux Wayland 合成器禁止客户端自行定位顶层浮窗，本模块在运行期探测并显式汇报，
//! 由设置页向用户诚实展示原因并安全关闭浮窗开关，绝不静默失效。

use axon_client_core::island_prefs::{
    CENTER_OFFSET_PERMILLE, IslandEdge, offset_permille_from_ratio,
};
use serde::{Deserialize, Serialize};

/// 透明窗口四周预留的阴影安全边距（逻辑像素），与 `.shadow-island` 扩散半径匹配避免裁切。
pub const WINDOW_SHADOW_PAD: f64 = 18.0;
/// 灵动岛边缘与屏幕工作区边缘的视觉呼吸间距（逻辑像素）。
pub const EDGE_MARGIN: f64 = 10.0;
/// 极限吸边隐身态紧贴屏幕物理边沿（0 像素外距，彻底消融在屏边）。
pub const TUCKED_EDGE_MARGIN: f64 = 0.0;

/// 折叠态横向胶囊内容尺寸（逻辑像素）。
pub const COLLAPSED_H_WIDTH: f64 = 232.0;
/// 折叠态横向胶囊内容高度（逻辑像素，与设计系统 §17.4 对齐）。
pub const COLLAPSED_H_HEIGHT: f64 = 48.0;

/// 折叠态纵向窄条内容宽度（逻辑像素）。
pub const COLLAPSED_V_WIDTH: f64 = 58.0;
/// 折叠态纵向窄条内容高度（逻辑像素）。
pub const COLLAPSED_V_HEIGHT: f64 = 168.0;

/// 极限吸边隐身态横向透明鼠标感应区尺寸（可见部分仅 3px 细线，16px 纵深保易触发）。
pub const TUCKED_H_WIDTH: f64 = 104.0;
/// 极限吸边隐身态横向感应区纵深（逻辑像素）。
pub const TUCKED_H_HEIGHT: f64 = 16.0;

/// 极限吸边隐身态纵向透明鼠标感应区纵深（逻辑像素）。
pub const TUCKED_V_WIDTH: f64 = 16.0;
/// 极限吸边隐身态纵向透明鼠标感应区长度（逻辑像素）。
pub const TUCKED_V_HEIGHT: f64 = 112.0;

/// 展开态抽屉固定内容宽度（逻辑像素）。
pub const EXPANDED_WIDTH: f64 = 356.0;
/// 展开态抽屉最小内容高度（逻辑像素）。
pub const EXPANDED_MIN_HEIGHT: f64 = 220.0;
/// 展开态抽屉默认内容高度（逻辑像素）。
pub const EXPANDED_DEFAULT_HEIGHT: f64 = 368.0;
/// 展开态抽屉最大内容高度（逻辑像素）。
pub const EXPANDED_MAX_HEIGHT: f64 = 540.0;

/// 灵动岛消息横幅固定内容宽度（逻辑像素）。
pub const ALERT_WIDTH: f64 = 316.0;
/// 灵动岛消息横幅最小内容高度（逻辑像素）。
pub const ALERT_MIN_HEIGHT: f64 = 68.0;
/// 灵动岛消息横幅默认内容高度（逻辑像素）。
pub const ALERT_DEFAULT_HEIGHT: f64 = 80.0;
/// 灵动岛消息横幅最大内容高度（逻辑像素）。
pub const ALERT_MAX_HEIGHT: f64 = 132.0;

/// 当前桌面平台的独立灵动岛浮窗支持结论。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IslandCapability {
    /// 是否支持独立系统级浮窗精确定位。
    pub supported: bool,
    /// 当前操作系统或显示协议标识（`windows` / `macos` / `linux-x11` / `linux-wayland`）。
    pub platform: String,
    /// 不支持时的中文原因说明；支持时为 `None`。
    pub reason: Option<String>,
}

/// 逻辑像素坐标系下的屏幕工作区（已扣除任务栏 / 菜单栏 / Dock）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkAreaRect {
    /// 左上角 X（逻辑像素）。
    pub x: f64,
    /// 左上角 Y（逻辑像素）。
    pub y: f64,
    /// 工作区宽度（逻辑像素）。
    pub width: f64,
    /// 工作区高度（逻辑像素）。
    pub height: f64,
}

/// 独立灵动岛窗口的目标逻辑几何。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IslandWindowFrame {
    /// 窗口外框左上角 X（逻辑像素）。
    pub x: f64,
    /// 窗口外框左上角 Y（逻辑像素）。
    pub y: f64,
    /// 窗口内容总宽（含阴影安全边距，逻辑像素）。
    pub width: f64,
    /// 窗口内容总高（含阴影安全边距，逻辑像素）。
    pub height: f64,
}

/// 灵动岛当前的视觉形态。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IslandSurfaceMode {
    /// 折叠态胶囊或侧边窄条。
    Collapsed,
    /// 贴边自动隐身态（微缩条）。
    Tucked,
    /// 紧凑消息横幅态（接管系统通知时弹出，不抢焦点）。
    Alert {
        /// 请求的消息横幅内容高度（会被夹取到安全范围）。
        content_height: f64,
    },
    /// 展开态面板，附带请求的内容高度（逻辑像素）。
    Expanded {
        /// 请求的抽屉内容高度（会被夹取到安全范围）。
        content_height: f64,
    },
}

/// 探测当前运行环境的独立浮窗能力。
#[must_use]
pub fn detect_capability() -> IslandCapability {
    #[cfg(target_os = "windows")]
    {
        IslandCapability {
            supported: true,
            platform: "windows".to_owned(),
            reason: None,
        }
    }
    #[cfg(target_os = "macos")]
    {
        IslandCapability {
            supported: true,
            platform: "macos".to_owned(),
            reason: None,
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        detect_linux_capability(
            std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
            std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
            std::env::var("DISPLAY").ok().as_deref(),
        )
    }
}

/// Linux 会话类型能力判定（纯函数，便于跨平台单测）。
#[must_use]
pub fn detect_linux_capability(
    xdg_session_type: Option<&str>,
    wayland_display: Option<&str>,
    x11_display: Option<&str>,
) -> IslandCapability {
    let session = xdg_session_type
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let has_wayland = wayland_display.is_some_and(|value| !value.trim().is_empty());
    let has_x11 = x11_display.is_some_and(|value| !value.trim().is_empty());
    let is_wayland = session == "wayland" || (session.is_empty() && has_wayland && !has_x11);
    if is_wayland {
        return IslandCapability {
            supported: false,
            platform: "linux-wayland".to_owned(),
            reason: Some(
                "当前 Linux Wayland 合成器不允许应用精确定位独立置顶浮窗，已自动关闭灵动岛（切换到 X11 会话即可启用）".to_owned(),
            ),
        };
    }
    IslandCapability {
        supported: true,
        platform: "linux-x11".to_owned(),
        reason: None,
    }
}

/// 计算指定停靠边、沿边比例与形态下的窗口逻辑像素外框。
///
/// 窗口始终完全留在工作区之内，且沿停靠边朝屏幕内侧展开：
/// - `Top` 向下展开；
/// - `Bottom` 向上展开；
/// - `Left` 向右展开；
/// - `Right` 向左展开。
#[must_use]
pub fn compute_window_frame(
    work_area: WorkAreaRect,
    edge: IslandEdge,
    offset_ratio: f64,
    mode: IslandSurfaceMode,
) -> IslandWindowFrame {
    let (content_w, content_h) = match mode {
        IslandSurfaceMode::Collapsed => {
            if edge.is_horizontal() {
                (COLLAPSED_H_WIDTH, COLLAPSED_H_HEIGHT)
            } else {
                (COLLAPSED_V_WIDTH, COLLAPSED_V_HEIGHT)
            }
        }
        IslandSurfaceMode::Tucked => {
            if edge.is_horizontal() {
                (TUCKED_H_WIDTH, TUCKED_H_HEIGHT)
            } else {
                (TUCKED_V_WIDTH, TUCKED_V_HEIGHT)
            }
        }
        IslandSurfaceMode::Alert { content_height } => {
            let clamped_h = if content_height.is_finite() {
                content_height.clamp(ALERT_MIN_HEIGHT, ALERT_MAX_HEIGHT)
            } else {
                ALERT_DEFAULT_HEIGHT
            };
            (ALERT_WIDTH, clamped_h)
        }
        IslandSurfaceMode::Expanded { content_height } => {
            let max_h = (work_area.height - EDGE_MARGIN * 2.0 - WINDOW_SHADOW_PAD * 2.0)
                .clamp(EXPANDED_MIN_HEIGHT, EXPANDED_MAX_HEIGHT);
            let clamped_h = if content_height.is_finite() {
                content_height.clamp(EXPANDED_MIN_HEIGHT, max_h)
            } else {
                EXPANDED_DEFAULT_HEIGHT.min(max_h)
            };
            (EXPANDED_WIDTH, clamped_h)
        }
    };

    let shadow_pad = match mode {
        IslandSurfaceMode::Tucked => 0.0,
        IslandSurfaceMode::Collapsed
        | IslandSurfaceMode::Alert { .. }
        | IslandSurfaceMode::Expanded { .. } => WINDOW_SHADOW_PAD,
    };

    let width = content_w + shadow_pad * 2.0;
    let height = content_h + shadow_pad * 2.0;
    let ratio = if offset_ratio.is_finite() {
        offset_ratio.clamp(0.1, 0.9)
    } else {
        0.5
    };

    let edge_margin = match mode {
        IslandSurfaceMode::Tucked => TUCKED_EDGE_MARGIN,
        IslandSurfaceMode::Collapsed
        | IslandSurfaceMode::Alert { .. }
        | IslandSurfaceMode::Expanded { .. } => EDGE_MARGIN,
    };

    let min_x = work_area.x + edge_margin - shadow_pad;
    let max_x = (work_area.x + work_area.width - edge_margin - content_w - shadow_pad).max(min_x);
    let min_y = work_area.y + edge_margin - shadow_pad;
    let max_y = (work_area.y + work_area.height - edge_margin - content_h - shadow_pad).max(min_y);

    let centered_x = (work_area.x + work_area.width * ratio - width * 0.5).clamp(min_x, max_x);
    let centered_y = (work_area.y + work_area.height * ratio - height * 0.5).clamp(min_y, max_y);

    let (x, y) = match edge {
        IslandEdge::Top => (centered_x, min_y),
        IslandEdge::Bottom => (centered_x, max_y),
        IslandEdge::Left => (min_x, centered_y),
        IslandEdge::Right => (max_x, centered_y),
    };

    IslandWindowFrame {
        x: x.round(),
        y: y.round(),
        width: width.round(),
        height: height.round(),
    }
}

/// 根据拖拽结束时窗口中心点坐标，按真实逻辑像素距离吸附到当前工作区最近边缘。
#[must_use]
pub fn snap_center_to_edge(
    center_x: f64,
    center_y: f64,
    work_area: WorkAreaRect,
) -> (IslandEdge, u16) {
    if !center_x.is_finite()
        || !center_y.is_finite()
        || work_area.width <= 1.0
        || work_area.height <= 1.0
    {
        return (IslandEdge::Top, CENTER_OFFSET_PERMILLE);
    }
    let rx = ((center_x - work_area.x) / work_area.width).clamp(0.0, 1.0);
    let ry = ((center_y - work_area.y) / work_area.height).clamp(0.0, 1.0);

    // 使用逻辑像素绝对距离而非宽高归一化比例，避免宽屏/超宽屏把靠近顶底边的落点误吸到左右边。
    let dist_top = (center_y - work_area.y).max(0.0);
    let dist_bottom = (work_area.y + work_area.height - center_y).max(0.0);
    let dist_left = (center_x - work_area.x).max(0.0);
    let dist_right = (work_area.x + work_area.width - center_x).max(0.0);

    let min_dist = dist_top.min(dist_bottom).min(dist_left).min(dist_right);
    if (min_dist - dist_top).abs() <= f64::EPSILON {
        (IslandEdge::Top, offset_permille_from_ratio(rx))
    } else if (min_dist - dist_bottom).abs() <= f64::EPSILON {
        (IslandEdge::Bottom, offset_permille_from_ratio(rx))
    } else if (min_dist - dist_left).abs() <= f64::EPSILON {
        (IslandEdge::Left, offset_permille_from_ratio(ry))
    } else {
        (IslandEdge::Right, offset_permille_from_ratio(ry))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen() -> WorkAreaRect {
        WorkAreaRect {
            x: 0.0,
            y: 28.0,
            width: 1440.0,
            height: 872.0,
        }
    }

    #[test]
    fn linux_wayland_reports_unsupported_with_clear_reason() {
        let wayland = detect_linux_capability(Some("wayland"), Some("wayland-0"), Some(":0"));
        assert!(!wayland.supported);
        assert_eq!(wayland.platform, "linux-wayland");
        assert!(
            wayland
                .reason
                .as_deref()
                .is_some_and(|text| text.contains("Wayland"))
        );

        let x11 = detect_linux_capability(Some("x11"), None, Some(":0"));
        assert!(x11.supported);
        assert_eq!(x11.platform, "linux-x11");
        assert!(x11.reason.is_none());
    }

    #[test]
    fn four_edges_anchor_and_expand_inward_without_crossing_work_area() {
        let area = screen();

        let top_c = compute_window_frame(area, IslandEdge::Top, 0.5, IslandSurfaceMode::Collapsed);
        let top_e = compute_window_frame(
            area,
            IslandEdge::Top,
            0.5,
            IslandSurfaceMode::Expanded {
                content_height: 360.0,
            },
        );
        assert_eq!(top_c.y, top_e.y, "顶边展开时上沿必须固定不动");
        assert!(top_e.height > top_c.height);

        let bottom_c =
            compute_window_frame(area, IslandEdge::Bottom, 0.5, IslandSurfaceMode::Collapsed);
        let bottom_e = compute_window_frame(
            area,
            IslandEdge::Bottom,
            0.5,
            IslandSurfaceMode::Expanded {
                content_height: 360.0,
            },
        );
        assert_eq!(
            (bottom_c.y + bottom_c.height).round(),
            (bottom_e.y + bottom_e.height).round(),
            "底边展开时下沿必须固定不动，向上展开"
        );

        let left_c =
            compute_window_frame(area, IslandEdge::Left, 0.5, IslandSurfaceMode::Collapsed);
        assert_eq!(left_c.width, COLLAPSED_V_WIDTH + WINDOW_SHADOW_PAD * 2.0);
        let right_c =
            compute_window_frame(area, IslandEdge::Right, 0.5, IslandSurfaceMode::Collapsed);
        let right_e = compute_window_frame(
            area,
            IslandEdge::Right,
            0.5,
            IslandSurfaceMode::Expanded {
                content_height: 360.0,
            },
        );
        assert_eq!(
            (right_c.x + right_c.width).round(),
            (right_e.x + right_e.width).round(),
            "右边展开时右沿必须固定不动，向左展开"
        );
    }

    #[test]
    fn snap_selects_nearest_edge_and_clamps_ratio() {
        let area = screen();
        assert_eq!(
            snap_center_to_edge(720.0, 40.0, area),
            (IslandEdge::Top, 5_000)
        );
        assert_eq!(
            snap_center_to_edge(720.0, 880.0, area),
            (IslandEdge::Bottom, 5_000)
        );
        assert_eq!(
            snap_center_to_edge(30.0, 464.0, area),
            (IslandEdge::Left, 5_000)
        );
        assert_eq!(
            snap_center_to_edge(1410.0, 246.0, area),
            (IslandEdge::Right, 2_500)
        );
    }

    #[test]
    fn snap_uses_pixel_distance_on_ultrawide_screens() {
        let ultrawide = WorkAreaRect {
            x: 0.0,
            y: 0.0,
            width: 2560.0,
            height: 1080.0,
        };
        // 距顶边 180px，距左边 300px：按真实像素距离应吸附顶边，而不是被宽高比扭曲吸向左边。
        let (edge, _) = snap_center_to_edge(300.0, 180.0, ultrawide);
        assert_eq!(edge, IslandEdge::Top);
    }

    #[test]
    fn tucked_mode_hugs_screen_edge_flush_on_all_four_edges() {
        let area = screen();
        let top_t = compute_window_frame(area, IslandEdge::Top, 0.5, IslandSurfaceMode::Tucked);
        assert_eq!(top_t.y, area.y, "顶边极限吸边应紧贴工作区上沿");
        assert_eq!(top_t.width, TUCKED_H_WIDTH);
        assert_eq!(top_t.height, TUCKED_H_HEIGHT);

        let bottom_t =
            compute_window_frame(area, IslandEdge::Bottom, 0.5, IslandSurfaceMode::Tucked);
        assert_eq!(
            bottom_t.y + bottom_t.height,
            area.y + area.height,
            "底边极限吸边应紧贴工作区下沿"
        );

        let left_t = compute_window_frame(area, IslandEdge::Left, 0.5, IslandSurfaceMode::Tucked);
        assert_eq!(left_t.x, area.x, "左边极限吸边应紧贴工作区左沿");
        assert_eq!(left_t.width, TUCKED_V_WIDTH);
        assert_eq!(left_t.height, TUCKED_V_HEIGHT);

        let right_t = compute_window_frame(area, IslandEdge::Right, 0.5, IslandSurfaceMode::Tucked);
        assert_eq!(
            right_t.x + right_t.width,
            area.x + area.width,
            "右边极限吸边应紧贴工作区右沿"
        );
    }

    #[test]
    fn alert_mode_expands_inward_on_all_four_edges() {
        let area = screen();
        let mode = IslandSurfaceMode::Alert {
            content_height: 82.0,
        };
        let top_c = compute_window_frame(area, IslandEdge::Top, 0.5, IslandSurfaceMode::Collapsed);
        let top_a = compute_window_frame(area, IslandEdge::Top, 0.5, mode);
        assert_eq!(top_a.width, ALERT_WIDTH + WINDOW_SHADOW_PAD * 2.0);
        assert_eq!(top_a.height, 82.0 + WINDOW_SHADOW_PAD * 2.0);
        assert_eq!(top_a.y, top_c.y, "顶边消息横幅应固定上沿向下弹出");

        let right_c =
            compute_window_frame(area, IslandEdge::Right, 0.5, IslandSurfaceMode::Collapsed);
        let right_a = compute_window_frame(area, IslandEdge::Right, 0.5, mode);
        assert_eq!(
            (right_c.x + right_c.width).round(),
            (right_a.x + right_a.width).round(),
            "右边消息横幅应固定右沿向左弹出"
        );
    }
}
