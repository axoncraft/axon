//! Markdown 记忆卡片模型与序列化。

pub mod codec;
pub mod record_view;
pub mod types;

pub use codec::{parse_card_markdown, read_card_file, serialize_card_markdown};
pub use record_view::{
    CardLiveStats, MemoryCardRecord, half_life_days_for_kind, is_personal_kind, memory_origin_code,
    origin_for_kind,
};
pub use types::{
    CARD_BODY_MAX_CHARS, CARD_FILE_MAX_BYTES, CARD_FRONTMATTER_MAX_BYTES, CardDiagnostic,
    CardEmbeddingStatus, CardWriteDraft, CardWriteOutcome, MEMORY_SIMILAR_BLOCK_BASIS_POINTS,
    MEMORY_SIMILAR_HINT_BASIS_POINTS, MEMORY_SUMMARY_MAX_TOKENS, MemoryCard, SimilarExistingCard,
    card_content_hash, estimate_l1_tokens,
};
