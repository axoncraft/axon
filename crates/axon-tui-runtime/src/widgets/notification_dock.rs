//! NotificationDock - 输入坞上方的通知坞（折叠一行 / 展开固定最新 3 条）。
//!
//! 与正文里的执行行同一套交互语义：整块是一个可展开行，点一下切换展开，
//! 行尾的「点击展开 / 点击收起」与工具行的「点击查看详情 / 点击收起」逐字同源。
//! 展开不滚动：固定列出最新 3 条，头行的总条数表明还有多少更早的通知没列出。
//! 这里只接调用方投影好的文本，不反向依赖 `loop::agent_tui` 的状态类型。

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Widget,
};

use crate::app_shell::style_tokens::{
    ACCENT_GREEN, ACCENT_MINT, ACCENT_RED, ACCENT_WARNING, TEXT_MUTED, TEXT_SECONDARY,
};

/// 行首标签：与正文里的「执行 / 思考」同属一条标签列语义。
const LABEL: &str = "通知";
/// 展开态条目行的前缀；圆点取该条的 status 色，状态一眼可见。
const ROW_PREFIX: &str = "  · ";
/// 折叠与展开的动作提示，措辞与工具行一致。
const EXPAND_HINT: &str = "点击展开";
const COLLAPSE_HINT: &str = "点击收起";

pub(crate) struct NotificationDock<'a> {
    pub(crate) title: &'a str,
    pub(crate) summary: &'a str,
    /// `info` / `running` / `success` / `warning` / `error`，决定标签与圆点的颜色。
    pub(crate) status: &'a str,
    /// 图标值：`tool/<名字>` 显示工具短标签，其余形态不额外占位。
    pub(crate) icon: &'a str,
    /// 会话里累计的通知条数；1 表示只有当前这一条，不再报数。
    pub(crate) count: usize,
    pub(crate) expanded: bool,
    /// 展开态要列出的最新 3 条（新在前）；空切片表示折叠。
    pub(crate) rows: &'a [(&'a str, &'a str, &'a str, &'a str)],
}

impl Widget for NotificationDock<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.height == 0 || area.width == 0 {
            return;
        }
        buf.set_line(area.x, area.y, &Line::from(self.header_spans()), area.width);

        for (index, (title, summary, status, icon)) in self.rows.iter().enumerate() {
            let y = area.y.saturating_add(1).saturating_add(index as u16);
            if y >= area.bottom() {
                return;
            }
            let mut spans = vec![Span::styled(
                ROW_PREFIX,
                Style::new().fg(status_color(status)),
            )];
            if let Some(tool) = tool_label(icon) {
                spans.push(Span::styled(
                    format!("{tool} "),
                    Style::new().fg(TEXT_MUTED),
                ));
            }
            spans.push(Span::styled(*title, Style::new().fg(TEXT_SECONDARY)));
            if !summary.is_empty() {
                spans.push(Span::styled(" ", Style::new().fg(TEXT_MUTED)));
                spans.push(Span::styled(*summary, Style::new().fg(TEXT_MUTED)));
            }
            buf.set_line(area.x, y, &Line::from(spans), area.width);
        }
    }
}

impl NotificationDock<'_> {
    fn header_spans(&self) -> Vec<Span<'static>> {
        let mut spans = vec![
            Span::styled(
                LABEL.to_owned(),
                Style::new()
                    .fg(status_color(self.status))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" · ".to_owned(), Style::new().fg(TEXT_MUTED)),
        ];
        if let Some(tool) = tool_label(self.icon) {
            spans.push(Span::styled(
                format!("{tool} · "),
                Style::new().fg(TEXT_SECONDARY),
            ));
        }
        spans.push(Span::styled(
            self.title.to_owned(),
            Style::new().fg(TEXT_SECONDARY),
        ));
        if !self.summary.is_empty() {
            spans.push(Span::styled(" ".to_owned(), Style::new().fg(TEXT_MUTED)));
            spans.push(Span::styled(
                self.summary.to_owned(),
                Style::new().fg(TEXT_MUTED),
            ));
        }
        if self.count > 1 {
            spans.push(Span::styled(
                format!(" · 共 {} 条", self.count),
                Style::new().fg(TEXT_MUTED),
            ));
        }
        let hint = if self.expanded {
            COLLAPSE_HINT
        } else {
            EXPAND_HINT
        };
        spans.push(Span::styled(
            format!(" · {hint}"),
            Style::new().fg(TEXT_MUTED),
        ));
        spans
    }
}

/// 通知状态到颜色的收敛：与正文的完成/失败/警告同色，不新造一套色。
fn status_color(status: &str) -> Color {
    match status {
        "success" => ACCENT_GREEN,
        "warning" => ACCENT_WARNING,
        "error" => ACCENT_RED,
        "running" => ACCENT_MINT,
        _ => TEXT_MUTED,
    }
}

/// 工具图标位到短标签：只认 `tool/<名字>`，格式与协议校验同源。
///
/// 通知坞本身不认识任何具体 CLI；图片地址等其余形态不追加标签，避免把长路径塞进一行。
fn tool_label(icon: &str) -> Option<&str> {
    let name = icon.strip_prefix("tool/")?;
    let valid = !name.is_empty()
        && name.chars().count() <= 32
        && name
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_');
    valid.then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::surface::display_width::DisplayWidthText;
    use ratatui::buffer::Buffer;

    fn rendered(dock: NotificationDock<'_>, width: u16, height: u16) -> Buffer {
        let mut buffer = Buffer::empty(Rect::new(0, 0, width, height));
        dock.render(buffer.area, &mut buffer);
        buffer
    }

    /// 按显示宽度取样：宽字符占两列，跳过它的续列，拼出的才是屏上真正读到的文本。
    fn row_text(buffer: &Buffer, y: u16) -> String {
        let mut text = String::new();
        let mut x = 0u16;
        while x < buffer.area.width {
            let symbol = buffer[(x, y)].symbol();
            text.push_str(symbol);
            let width = DisplayWidthText::width(symbol).max(1) as u16;
            x = x.saturating_add(width);
        }
        text.trim_end().to_owned()
    }

    #[test]
    fn collapsed_dock_renders_one_header_line_with_expand_hint() {
        let buffer = rendered(
            NotificationDock {
                title: "构建完成",
                summary: "exit 0",
                status: "success",
                icon: "tool/codex",
                count: 1,
                expanded: false,
                rows: &[],
            },
            48,
            4,
        );

        assert_eq!(
            row_text(&buffer, 0),
            "通知 · codex · 构建完成 exit 0 · 点击展开"
        );
        assert_eq!(row_text(&buffer, 1), "");
    }

    #[test]
    fn expanded_dock_renders_latest_rows_under_header_with_collapse_hint() {
        let rows = [
            ("b", "第二条", "success", "tool/codex"),
            ("a", "第一条", "error", "tool/opencode"),
            ("z", "第零条", "info", "info"),
        ];
        let buffer = rendered(
            NotificationDock {
                title: "b",
                summary: "第二条",
                status: "success",
                icon: "tool/codex",
                count: 4,
                expanded: true,
                rows: &rows,
            },
            48,
            4,
        );

        assert_eq!(
            row_text(&buffer, 0),
            "通知 · codex · b 第二条 · 共 4 条 · 点击收起"
        );
        assert_eq!(row_text(&buffer, 1), "  · codex b 第二条");
        assert_eq!(row_text(&buffer, 2), "  · opencode a 第一条");
        assert_eq!(row_text(&buffer, 3), "  · z 第零条");
    }

    #[test]
    fn label_and_row_dot_carry_notification_status_color() {
        let rows = [("b", "", "error", "tool/codex")];
        let buffer = rendered(
            NotificationDock {
                title: "b",
                summary: "",
                status: "error",
                icon: "tool/codex",
                count: 2,
                expanded: true,
                rows: &rows,
            },
            40,
            2,
        );

        assert_eq!(buffer[(0, 0)].fg, ACCENT_RED);
        assert_eq!(buffer[(2, 1)].fg, ACCENT_RED);
    }
}
