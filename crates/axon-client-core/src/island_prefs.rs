//! 桌面灵动岛浮窗与唤醒词的客户端偏好模型。
//!
//! 这些字段属于桌面外壳级体验偏好（与后端 Agent 运行配置 `config.toml` 无关），
//! 随 [`crate::connection::store::ClientLayer`] 落盘在 `~/.axon-desktop/desktop-state.v2.json`。
//! 生动度恒为 L2 并随形象资产自动无感降级，因此不对外暴露档位开关。

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// 沿停靠边缘偏移万分比的下限（对应 10%）。
pub const MIN_OFFSET_PERMILLE: u16 = 1_000;
/// 沿停靠边缘偏移万分比的上限（对应 90%）。
pub const MAX_OFFSET_PERMILLE: u16 = 9_000;
/// 沿停靠边缘偏移万分比的默认值（居中 50%）。
pub const CENTER_OFFSET_PERMILLE: u16 = 5_000;
/// 单条唤醒词的字符上限，防止误粘贴整段文本。
pub const MAX_WAKE_WORD_CHARS: usize = 32;
/// 唤醒词总条数上限。
pub const MAX_WAKE_WORDS: usize = 20;

/// 桌面灵动岛停靠的屏幕边缘。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IslandEdge {
    /// 停靠在屏幕上边缘（默认）。
    #[default]
    Top,
    /// 停靠在屏幕下边缘（任务栏 / Dock 上方）。
    Bottom,
    /// 停靠在屏幕左边缘（自动转为竖向窄条）。
    Left,
    /// 停靠在屏幕右边缘（自动转为竖向窄条）。
    Right,
}

impl IslandEdge {
    /// 是否属于横向水平边缘（`top` / `bottom`）。
    #[must_use]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }

    /// 归一化外部字符串；未知值安全回落为 `Top`。
    #[must_use]
    pub fn from_token(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bottom" => Self::Bottom,
            "left" => Self::Left,
            "right" => Self::Right,
            _ => Self::Top,
        }
    }
}

/// 桌面灵动岛接收消息时的本地提示音风格。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IslandNotificationSound {
    /// 水滴气泡（轻快上扬水滴音，默认）。
    #[default]
    Bubble,
    /// 轻叩双响（类似经典即时通讯提示）。
    Knock,
    /// 清脆双音（现代桌面上升五度清音）。
    Chime,
    /// 柔铃提醒（温和玻璃铃声）。
    Bell,
    /// 静音（仅展示灵动岛接收微动画）。
    Off,
}

impl IslandNotificationSound {
    /// 归一化外部字符串；未知值安全回落为 `Bubble`。
    #[must_use]
    pub fn from_token(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "knock" => Self::Knock,
            "chime" => Self::Chime,
            "bell" => Self::Bell,
            "off" => Self::Off,
            _ => Self::Bubble,
        }
    }
}

/// 桌面灵动岛与唤醒词偏好。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IslandPreferences {
    /// 是否启用独立系统级桌面灵动岛浮窗。
    pub enabled: bool,
    /// 停靠边缘：`top` / `bottom` / `left` / `right`。
    pub edge: IslandEdge,
    /// 沿停靠边缘的相对位置（万分比 `1000..=9000`，默认 `5000` 居中）。
    pub offset_permille: u16,
    /// 是否允许通过鼠标拖拽灵动岛切换边缘与位置。
    pub draggable: bool,
    /// 待机静息时是否自动贴边微缩隐身。
    pub auto_sleep: bool,
    /// 灵动岛接收消息时的本地提示音风格。
    pub notification_sound: IslandNotificationSound,
    /// 是否开启语音唤醒词直通灵动岛通话。
    pub wake_word_enabled: bool,
    /// 唤醒词列表（系统设置中一行一个，已去空白与去重）。
    pub wake_words: Vec<String>,
}

impl Default for IslandPreferences {
    fn default() -> Self {
        Self {
            enabled: true,
            edge: IslandEdge::Top,
            offset_permille: CENTER_OFFSET_PERMILLE,
            draggable: true,
            auto_sleep: false,
            notification_sound: IslandNotificationSound::Bubble,
            wake_word_enabled: false,
            wake_words: default_wake_words(),
        }
    }
}

impl IslandPreferences {
    /// 返回合法化后的副本：夹取偏移范围并归一化唤醒词清单。
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.offset_permille = clamp_offset_permille(self.offset_permille);
        self.wake_words = normalize_wake_words(&self.wake_words);
        self
    }

    /// 以 `0.1..=0.9` 浮点比例读取沿边偏移。
    #[must_use]
    pub fn offset_ratio(&self) -> f64 {
        f64::from(clamp_offset_permille(self.offset_permille)) / 10_000.0
    }
}

/// 默认唤醒词清单。
#[must_use]
pub fn default_wake_words() -> Vec<String> {
    vec!["知微".to_owned(), "小知".to_owned()]
}

/// 夹取沿边偏移万分比到安全区间。
#[must_use]
pub const fn clamp_offset_permille(raw: u16) -> u16 {
    if raw < MIN_OFFSET_PERMILLE {
        MIN_OFFSET_PERMILLE
    } else if raw > MAX_OFFSET_PERMILLE {
        MAX_OFFSET_PERMILLE
    } else {
        raw
    }
}

/// 把 `0.0..=1.0` 比例转为夹取后的万分比整数；非有限数回落居中。
#[must_use]
pub fn offset_permille_from_ratio(ratio: f64) -> u16 {
    if !ratio.is_finite() {
        return CENTER_OFFSET_PERMILLE;
    }
    let clamped = ratio.clamp(0.1, 0.9);
    let rounded = (clamped * 10_000.0).round();
    let parsed = format!("{rounded:.0}")
        .parse::<u16>()
        .unwrap_or(CENTER_OFFSET_PERMILLE);
    clamp_offset_permille(parsed)
}

/// 归一化唤醒词清单：拆分多行、去首尾空白、去空行、截断超长项并大小写无关去重。
#[must_use]
pub fn normalize_wake_words(raw: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut output = Vec::new();
    for entry in raw {
        for line in entry.split(['\r', '\n']) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let bounded: String = trimmed.chars().take(MAX_WAKE_WORD_CHARS).collect();
            let dedup_key = bounded.to_lowercase();
            if seen.insert(dedup_key) {
                output.push(bounded);
                if output.len() >= MAX_WAKE_WORDS {
                    return output;
                }
            }
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_center_on_top_with_wake_disabled() {
        let prefs = IslandPreferences::default();
        assert!(prefs.enabled);
        assert_eq!(prefs.edge, IslandEdge::Top);
        assert_eq!(prefs.offset_permille, CENTER_OFFSET_PERMILLE);
        assert!(prefs.draggable);
        assert!(!prefs.auto_sleep);
        assert_eq!(prefs.notification_sound, IslandNotificationSound::Bubble);
        assert!(!prefs.wake_word_enabled);
        assert_eq!(prefs.wake_words, vec!["知微", "小知"]);
    }

    #[test]
    fn notification_sound_normalizes_known_and_unknown_tokens() {
        assert_eq!(
            IslandNotificationSound::from_token("chime"),
            IslandNotificationSound::Chime
        );
        assert_eq!(
            IslandNotificationSound::from_token("KNOCK"),
            IslandNotificationSound::Knock
        );
        assert_eq!(
            IslandNotificationSound::from_token("bell"),
            IslandNotificationSound::Bell
        );
        assert_eq!(
            IslandNotificationSound::from_token("off"),
            IslandNotificationSound::Off
        );
        assert_eq!(
            IslandNotificationSound::from_token("unknown"),
            IslandNotificationSound::Bubble
        );
    }

    #[test]
    fn normalize_splits_lines_trims_and_deduplicates() {
        let words = normalize_wake_words(&[
            "  知微 \n\n  Hey Axon  ".to_owned(),
            "hey axon".to_owned(),
            "   ".to_owned(),
            "张知微".to_owned(),
        ]);
        assert_eq!(words, vec!["知微", "Hey Axon", "张知微"]);
    }

    #[test]
    fn offset_clamping_rejects_out_of_bounds_and_nan() {
        assert_eq!(clamp_offset_permille(0), MIN_OFFSET_PERMILLE);
        assert_eq!(clamp_offset_permille(10_000), MAX_OFFSET_PERMILLE);
        assert_eq!(offset_permille_from_ratio(f64::NAN), CENTER_OFFSET_PERMILLE);
        assert_eq!(offset_permille_from_ratio(0.25), 2_500);
        assert_eq!(offset_permille_from_ratio(-1.0), MIN_OFFSET_PERMILLE);
        assert_eq!(offset_permille_from_ratio(2.0), MAX_OFFSET_PERMILLE);
    }

    #[test]
    fn deserializes_missing_fields_gracefully() {
        let parsed: IslandPreferences = serde_json::from_str("{}").expect("空对象应按默认反序列化");
        assert_eq!(parsed, IslandPreferences::default());
    }
}
