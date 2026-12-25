//! 只读文件映射封装：外部只接触字节切片，不接触任何 unsafe API。

use std::fs::File;
use std::io;

use memmap2::Mmap;

/// 已映射的只读文件字节。
///
/// 映射存活期间文件内容必须保持不变（调用方只映射不可变代际目录中的侧车文件）。
pub struct MappedBytes {
    mmap: Mmap,
}

impl std::fmt::Debug for MappedBytes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MappedBytes")
            .field("len", &self.len())
            .finish()
    }
}

impl MappedBytes {
    /// 把只读文件映射为字节视图。
    ///
    /// # Errors
    ///
    /// 文件打开失败、文件为空或操作系统映射失败时返回 `io::Error`。
    pub fn map_file(file: &File) -> io::Result<Self> {
        // SAFETY: 调用方约定只映射不可变代际文件，且以只读方式映射；映射不修改文件内容，
        // 生命周期由 Mmap 自持，与 File 句柄关闭无关（Windows 下映射期内文件不可删除/改名由 NTFS 保证）。
        let mmap = unsafe { Mmap::map(file)? };
        Ok(Self { mmap })
    }

    /// 映射字节切片。
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        &self.mmap[..]
    }

    /// 映射字节长度。
    #[must_use]
    pub fn len(&self) -> usize {
        self.mmap.len()
    }

    /// 是否为空映射（空文件不允许映射，正常恒为 false）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mmap.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    #[test]
    fn mapped_bytes_matches_file_content_and_survives_handle_drop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.bin");
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(b"axon-memory-mmap").unwrap();
            file.sync_all().unwrap();
        }
        let file = std::fs::File::open(&path).unwrap();
        let mapped = super::MappedBytes::map_file(&file).unwrap();
        drop(file);
        assert_eq!(mapped.as_slice(), b"axon-memory-mmap");
        assert_eq!(mapped.len(), b"axon-memory-mmap".len());
        assert!(!mapped.is_empty());
    }

    #[test]
    fn unsafe_code_is_confined_to_mmap_region() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rs(&dir, &mut files);
        assert!(files.len() >= 2, "源文件扫描不应为空");
        for path in files {
            let body = std::fs::read_to_string(&path).unwrap();
            let code_has_unsafe = body.lines().any(|line| {
                let trimmed = line.trim_start();
                !trimmed.starts_with("//") && trimmed.contains("unsafe {")
            });
            let is_fenced =
                path.file_name().and_then(|name| name.to_str()) == Some("mmap_region.rs");
            assert_eq!(code_has_unsafe, is_fenced, "unsafe 位置约束失败: {path:?}");
        }
    }

    fn collect_rs(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect_rs(&path, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }
}
