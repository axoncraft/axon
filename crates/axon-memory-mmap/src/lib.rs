//! 只读内存映射的安全宿主模块。

pub mod layout;
mod mmap_region;

pub use mmap_region::MappedBytes;
