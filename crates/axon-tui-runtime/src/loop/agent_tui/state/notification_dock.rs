//! 通知坞状态：会话通知固定在输入坞上方展示。
//!
//! 折叠只留最新一条；展开固定列出最新 3 条，不提供滚动，更早的只报条数。
//! 通知是提示不是正文，因此不进 transcript，也不随时间线滚走。

use axon_protocol::wire::WireNotificationEvent;

/// 坞内保留的历史上限：超出后丢弃最旧的一条。
const NOTIFICATION_DOCK_CAPACITY: usize = 64;
/// 展开态固定列出的条数：不滚动，只给最近这几条。
pub(in crate::r#loop::agent_tui) const NOTIFICATION_DOCK_VISIBLE_ROWS: usize = 3;

/// 坞内单条通知的展示投影。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::r#loop::agent_tui) struct NotificationDockItem {
    /// 通知稳定标识：同 ID 再次到达时就地更新，不新增一条。
    pub(in crate::r#loop::agent_tui) notification_id: String,
    /// 聚合键：同键通知在端侧折叠为一条并保留最新状态。
    pub(in crate::r#loop::agent_tui) correlation_key: Option<String>,
    pub(in crate::r#loop::agent_tui) title: String,
    pub(in crate::r#loop::agent_tui) summary: String,
    pub(in crate::r#loop::agent_tui) status: String,
    pub(in crate::r#loop::agent_tui) icon: String,
    pub(in crate::r#loop::agent_tui) at_ms: i64,
}

impl NotificationDockItem {
    fn from_event(event: &WireNotificationEvent) -> Self {
        Self {
            notification_id: event.notification_id.clone(),
            correlation_key: event.correlation_key.clone(),
            title: event.title.clone(),
            summary: event.summary.clone(),
            status: event.status.clone(),
            icon: event.icon.clone(),
            at_ms: event.at_ms,
        }
    }

    /// 同一条通知的判定：先看稳定 ID，再看聚合键。
    fn matches(&self, event: &WireNotificationEvent) -> bool {
        self.notification_id == event.notification_id
            || (event.correlation_key.is_some()
                && self.correlation_key.is_some()
                && self.correlation_key == event.correlation_key)
    }
}

/// 通知坞状态。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::r#loop::agent_tui) struct NotificationDockState {
    /// 按到达顺序保存（新在后）。
    items: Vec<NotificationDockItem>,
    /// 展开态：用户显式切换，不随会话重置。
    expanded: bool,
}

impl NotificationDockState {
    /// 写入一条通知：同 ID 或同聚合键就地更新，否则追加；新通知把滚动位置归零。
    pub(in crate::r#loop::agent_tui) fn apply(&mut self, event: &WireNotificationEvent) {
        let next = NotificationDockItem::from_event(event);
        if let Some(existing) = self.items.iter_mut().find(|item| item.matches(event)) {
            *existing = next;
        } else {
            self.items.push(next);
            if self.items.len() > NOTIFICATION_DOCK_CAPACITY {
                let overflow = self.items.len() - NOTIFICATION_DOCK_CAPACITY;
                self.items.drain(0..overflow);
            }
        }
    }

    /// 切换展开态。展开后固定停在最新 3 条，没有滚动位置需要复位。
    ///
    /// 与坞的点击/快捷键入口同批接入；在入口落地前只由测试驱动。
    pub(in crate::r#loop::agent_tui) fn toggle_expanded(&mut self) {
        self.expanded = !self.expanded;
    }

    pub(in crate::r#loop::agent_tui) const fn is_expanded(&self) -> bool {
        self.expanded
    }

    /// 坞里是否一条通知都没有：没有时整段高度为 0，点击也不应命中。
    pub(in crate::r#loop::agent_tui) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 折叠行要显示的投影：标题、摘要、状态、图标、累计条数。
    ///
    /// 只给渲染层递借用，条目结构本身不越出本模块的可见性。
    pub(in crate::r#loop::agent_tui) fn latest_row(
        &self,
    ) -> Option<(&str, &str, &str, &str, usize)> {
        self.items.last().map(|item| {
            (
                item.title.as_str(),
                // 一行只放得下一行摘要；完整内容留在卡片与日志。
                item.summary.lines().next().unwrap_or(""),
                item.status.as_str(),
                item.icon.as_str(),
                self.items.len(),
            )
        })
    }

    /// 展开态列出的条目：最新在前，最多 3 条。
    pub(in crate::r#loop::agent_tui) fn visible_items(&self) -> Vec<&NotificationDockItem> {
        self.items
            .iter()
            .rev()
            .take(NOTIFICATION_DOCK_VISIBLE_ROWS)
            .collect()
    }

    /// 展开态要渲染的 (标题, 摘要, 状态, 图标) 行，新在前。
    pub(in crate::r#loop::agent_tui) fn visible_rows(&self) -> Vec<(&str, &str, &str, &str)> {
        self.visible_items()
            .into_iter()
            .map(|item| {
                (
                    item.title.as_str(),
                    item.summary.lines().next().unwrap_or(""),
                    item.status.as_str(),
                    item.icon.as_str(),
                )
            })
            .collect()
    }

    /// 坞占用的物理行数：空 0；折叠 1；展开为 1 行头 + 可见条目。
    pub(in crate::r#loop::agent_tui) fn height(&self) -> u16 {
        if self.items.is_empty() {
            return 0;
        }
        if !self.expanded {
            return 1;
        }
        let rows = self.items.len().min(NOTIFICATION_DOCK_VISIBLE_ROWS);
        u16::try_from(rows).unwrap_or(u16::MAX).saturating_add(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: &str, at_ms: i64) -> WireNotificationEvent {
        WireNotificationEvent {
            notification_id: id.to_owned(),
            kind: "notification".to_owned(),
            title: format!("标题 {id}"),
            summary: String::new(),
            status: "info".to_owned(),
            icon: "info".to_owned(),
            wake: false,
            at_ms,
            correlation_key: None,
            progress: None,
            links: Vec::new(),
        }
    }

    #[test]
    fn collapsed_dock_keeps_latest_and_height_one() {
        let mut dock = NotificationDockState::default();
        dock.apply(&event("a", 1));
        dock.apply(&event("b", 2));

        assert_eq!(dock.height(), 1);
        assert_eq!(dock.latest_row().map(|row| row.0), Some("标题 b"));
    }

    #[test]
    fn expanded_dock_shows_latest_three_rows_plus_header() {
        let mut dock = NotificationDockState::default();
        for index in 0..8 {
            dock.apply(&event(&format!("n{index}"), index));
        }
        dock.toggle_expanded();

        assert_eq!(dock.height(), 1 + 3);
        let ids: Vec<&str> = dock
            .visible_items()
            .iter()
            .map(|item| item.notification_id.as_str())
            .collect();
        assert_eq!(ids, vec!["n7", "n6", "n5"]);
        // 头行用总条数表达「还有更早的没列出」，不再单独报一个 hidden 数字。
        assert_eq!(dock.latest_row().map(|row| row.4), Some(8));
    }

    #[test]
    fn same_id_updates_in_place() {
        let mut dock = NotificationDockState::default();
        dock.apply(&event("a", 1));
        dock.apply(&event("b", 2));
        dock.toggle_expanded();
        assert_eq!(dock.visible_items().len(), 2);

        dock.apply(&event("a", 3));
        assert_eq!(dock.visible_items().len(), 2);
        assert_eq!(dock.latest_row().map(|row| row.0), Some("标题 b"));
    }
}
