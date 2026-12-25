//! 内存倒排索引与 BM25 打分（RoaringBitmap 候选召回 + 字段加权 TF）。

use std::collections::HashMap;

use roaring::RoaringBitmap;

use super::tokenize::{tokenize_text, unique_tokens};

const BM25_K1: f32 = 1.2;
const BM25_B: f32 = 0.75;

/// 文档索引条目：文档内部序号、分词后的各字段词频。
#[derive(Debug, Clone)]
pub(crate) struct IndexedDoc {
    pub card_idx: usize,
    pub token_tf: HashMap<String, f32>,
    pub doc_len: f32,
    pub trigger_tokens: HashMap<String, f32>,
}

/// 轻量内存倒排索引（每次卡片表变化时增量或按批更新；<=5 万卡重建也在毫秒级）。
#[derive(Debug, Default, Clone)]
pub struct LexicalIndex {
    docs: Vec<IndexedDoc>,
    postings: HashMap<String, Vec<(u32, f32)>>,
    bitmaps: HashMap<String, RoaringBitmap>,
    avg_doc_len: f32,
}

impl LexicalIndex {
    /// 从一批卡片文本构建倒排索引。
    pub fn build(texts: &[(usize, String, String)]) -> Self {
        let mut index = Self::default();
        let mut total_len = 0.0_f32;
        for &(card_idx, ref body_text, ref trigger_text) in texts {
            let tokens = tokenize_text(body_text);
            let doc_len = tokens.len().max(1) as f32;
            total_len += doc_len;
            let mut tf: HashMap<String, f32> = HashMap::new();
            for token in tokens {
                *tf.entry(token).or_insert(0.0) += 1.0;
            }
            let trigger_tokens =
                tokenize_text(trigger_text)
                    .into_iter()
                    .fold(HashMap::new(), |mut acc, t| {
                        *acc.entry(t).or_insert(0.0) += 1.0;
                        acc
                    });
            let internal_id = index.docs.len() as u32;
            for (token, freq) in &tf {
                index
                    .postings
                    .entry(token.clone())
                    .or_default()
                    .push((internal_id, *freq));
                index
                    .bitmaps
                    .entry(token.clone())
                    .or_default()
                    .insert(internal_id);
            }
            for token in trigger_tokens.keys() {
                if !tf.contains_key(token) {
                    index
                        .bitmaps
                        .entry(token.clone())
                        .or_default()
                        .insert(internal_id);
                }
            }
            index.docs.push(IndexedDoc {
                card_idx,
                token_tf: tf,
                doc_len,
                trigger_tokens,
            });
        }
        index.avg_doc_len = if index.docs.is_empty() {
            1.0
        } else {
            (total_len / index.docs.len() as f32).max(1.0)
        };
        index
    }

    /// 空索引判定。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    /// 用 RoaringBitmap 先做词元并集预筛，再只对候选文档算 BM25 与触发线索加权分。
    ///
    /// 返回 `(card_idx, bm25_score, is_trigger_match)` 按分数降序排列的前 `limit` 个结果。
    #[must_use]
    pub fn search(
        &self,
        query: &str,
        limit: usize,
        bitmap_filter: Option<&RoaringBitmap>,
    ) -> Vec<(usize, f32, bool)> {
        if limit == 0 || self.docs.is_empty() {
            return Vec::new();
        }
        let query_tokens: Vec<String> = unique_tokens(query).into_iter().collect();
        if query_tokens.is_empty() {
            return Vec::new();
        }

        let mut candidate_bits = RoaringBitmap::new();
        for token in &query_tokens {
            if let Some(bits) = self.bitmaps.get(token) {
                candidate_bits |= bits;
            }
        }
        if let Some(filter) = bitmap_filter {
            candidate_bits &= filter.clone();
        }

        let total_docs = self.docs.len() as f32;
        let mut scored = Vec::with_capacity(candidate_bits.len() as usize);
        for doc_internal in candidate_bits.iter() {
            let Some(doc) = self.docs.get(doc_internal as usize) else {
                continue;
            };
            let mut score = 0.0_f32;
            let mut trigger_match = false;
            for token in &query_tokens {
                if let Some(&tf) = doc.trigger_tokens.get(token) {
                    trigger_match = true;
                    score += 3.0 * tf;
                }
                if let Some(&tf) = doc.token_tf.get(token) {
                    let df = self.postings.get(token).map_or(1, |v| v.len()) as f32;
                    let idf = ((total_docs - df + 0.5) / (df + 0.5) + 1.0).ln();
                    let norm = tf * (BM25_K1 + 1.0)
                        / (tf + BM25_K1 * (1.0 - BM25_B + BM25_B * doc.doc_len / self.avg_doc_len));
                    score += idf * norm;
                }
            }
            if score > 0.0 {
                scored.push((doc.card_idx, score, trigger_match));
            }
        }
        scored.sort_by(|left, right| {
            right
                .1
                .total_cmp(&left.1)
                .then_with(|| left.0.cmp(&right.0))
        });
        scored.truncate(limit);
        scored
    }
}
