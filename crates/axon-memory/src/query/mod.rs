//! 查询辅助纯函数：相对时间窗解析。

pub(crate) mod temporal;

pub use temporal::{TimeRange, parse_temporal_hint};
