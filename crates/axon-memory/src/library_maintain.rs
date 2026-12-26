//! 单库后台维护：基于 `now_ms` 清理超期 `.trash/` 文件并执行非锚点自然归档。

use std::path::Path;

use crate::aging::{CardAgingView, should_auto_archive_view};
use crate::library::LibraryRuntime;

const MS_PER_DAY: u64 = 86_400_000;
const TRASH_TTL_MS: u64 = 30 * MS_PER_DAY;

fn trash_file_timestamp_ms(path: &Path, now_ms: u64) -> Option<u64> {
    let stem = path.file_stem()?.to_str()?;
    if let Some((ts_part, _)) = stem.split_once('-')
        && let Ok(ts) = ts_part.parse::<u64>()
    {
        return Some(ts);
    }
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let elapsed_ms = modified.elapsed().ok()?.as_millis() as u64;
    Some(now_ms.saturating_sub(elapsed_ms))
}

impl LibraryRuntime {
    /// 清理超过 30 天的 `.trash/` 文件，并自然归档长期未访问且低置信的非锚点活跃卡。
    ///
    /// 返回 `(trash_cleaned, auto_archived)`。
    pub fn maintain(&self, now_ms: u64) -> (usize, usize) {
        let mut trash_cleaned = 0usize;
        if let Ok(entries) = std::fs::read_dir(self.library_root.join(".trash")) {
            for entry in entries.flatten() {
                let path = entry.path();
                if trash_file_timestamp_ms(&path, now_ms)
                    .is_some_and(|ts| now_ms.saturating_sub(ts) > TRASH_TTL_MS)
                    && std::fs::remove_file(&path).is_ok()
                {
                    trash_cleaned += 1;
                }
            }
        }

        let mut to_archive = Vec::new();
        {
            let snap = self.read_snapshot();
            let sidecar = self.sidecar.load_full();
            for entry in snap.cards_by_path.values() {
                let card = &entry.0;
                if card.archived || card.palace_anchor || snap.is_superseded(card) {
                    continue;
                }
                let stats = self.card_stats_with_snapshot(card, sidecar.as_deref());
                let view = CardAgingView {
                    kind: card.kind,
                    updated_at_ms: card.updated_at_ms,
                    last_active_at_ms: stats.last_active_ms.max(card.updated_at_ms),
                    confidence_bp: card.confidence_bp,
                    importance_bp: card.importance_bp,
                    archived: card.archived,
                    palace_anchor: card.palace_anchor,
                    success_count: stats.success_count,
                    fail_count: stats.fail_count,
                };
                let activity = stats
                    .recall_count
                    .saturating_add(stats.success_count)
                    .saturating_add(stats.fail_count);
                if should_auto_archive_view(&view, activity, now_ms) {
                    to_archive.push(card.card_id);
                }
            }
        }
        let mut auto_archived = 0usize;
        for card_id in to_archive {
            if self.set_archived(card_id, true, now_ms).is_ok() {
                auto_archived += 1;
            }
        }
        (trash_cleaned, auto_archived)
    }
}
