//! 跨平台向量距离计算：自动分派 AVX2 / NEON，回退到纯安全标量实现。

#[path = "arch_dispatch.rs"]
mod arch_dispatch;
mod neon_kernels;
mod sym_i8;
mod x86_topk;

pub use sym_i8::{
    I8KernelTier, dot_i8, dot_i8_reference, dot_i8_with_tier, quantize_sym_i8, topk_sq8,
    topk_sq8_masked, topk_sq8_words,
};

/// SQ8 非对称量化结果：u8 编码、零点偏移与步长。
///
/// 还原公式：`value = encoded as f32 * scale + offset`。
#[derive(Debug, Clone, PartialEq)]
pub struct Sq8Vector {
    /// 量化字节，每维一个 u8。
    pub encoded: Vec<u8>,
    /// 量化零点偏移。
    pub offset: f32,
    /// 量化步长。
    pub scale: f32,
}

/// 余弦相似度；任一向量为零向量时返回 0。
#[must_use]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len(), "向量维度必须一致");
    arch_dispatch::cosine_f32(a, b)
}

/// 内积（对归一化向量即余弦相似度）。
#[must_use]
pub fn normalized_dot(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len(), "向量维度必须一致");
    arch_dispatch::dot_f32(a, b)
}

/// 计算 f16 位模式向量与 f32 查询向量的点积（逐块解码 f16，避免整行分配）。
#[must_use]
pub fn dot_f16_f32(bits: &[u16], query: &[f32]) -> f32 {
    assert_eq!(bits.len(), query.len(), "向量维度必须一致");
    arch_dispatch::dot_f16_f32(bits, query)
}

/// 把 f32 向量量化为 SQ8。
#[must_use]
pub fn quantize_sq8(vector: &[f32]) -> Sq8Vector {
    if vector.is_empty() {
        return Sq8Vector {
            encoded: Vec::new(),
            offset: 0.0,
            scale: 1.0,
        };
    }
    let min = vector.iter().copied().fold(f32::INFINITY, f32::min);
    let max = vector.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let range = max - min;
    let scale = if range > 1e-12 { range / 255.0 } else { 1.0 };
    let offset = if range > 1e-12 { min } else { 0.0 };
    let encoded = vector
        .iter()
        .map(|value| {
            if range > 1e-12 {
                ((value - offset) / scale).round().clamp(0.0, 255.0) as u8
            } else {
                0
            }
        })
        .collect();
    Sq8Vector {
        encoded,
        offset,
        scale,
    }
}

/// 批量计算 f32 查询向量与多行 SQ8 量化向量的点积。
///
/// `quantized` 长度必须为 `dim * rows`；`row_offsets` / `row_scales` 为每行的偏移与步长（长度 `rows`）。
/// 返回长度为 `rows` 的点积近似值（仅含量化误差，整数展开无乘法舍入漂移）。
#[must_use]
pub fn sq8_dot_rows(
    query: &[f32],
    quantized: &[u8],
    dim: usize,
    row_offsets: &[f32],
    row_scales: &[f32],
) -> Vec<f32> {
    let rows = row_offsets.len();
    assert_eq!(row_scales.len(), rows, "行步长数量与行偏移数量不一致");
    assert_eq!(
        quantized.len(),
        dim.saturating_mul(rows),
        "量化矩阵尺寸不匹配"
    );
    assert_eq!(query.len(), dim, "查询向量维度与矩阵列数不一致");
    let q = quantize_sq8(query);
    arch_dispatch::sq8_matvec(&q, quantized, dim, row_offsets, row_scales)
}

#[cfg(test)]
mod tests {
    #[test]
    fn simd_dot_matches_scalar_reference() {
        let a: Vec<f32> = (0..384).map(|i| (i as f32 * 0.013).sin()).collect();
        let b: Vec<f32> = (0..384).map(|i| (i as f32 * 0.021).cos()).collect();
        let expected: f32 = a.iter().zip(&b).map(|(x, y)| x * y).sum();
        let got = super::normalized_dot(&a, &b);
        assert!(
            (got - expected).abs() < 1e-4,
            "got={got} expected={expected}"
        );
        let cos = super::cosine_similarity(&a, &b);
        assert!(cos > -1.0 && cos < 1.0);
    }

    #[test]
    fn sq8_batch_dot_is_close_to_exact_dot() {
        let dim = 256;
        let query: Vec<f32> = (0..dim).map(|i| (i as f32 * 0.07).sin()).collect();
        let mut matrix = Vec::new();
        let mut offsets = Vec::new();
        let mut scales = Vec::new();
        let mut expected = Vec::new();
        for row in 0..5 {
            let v: Vec<f32> = (0..dim)
                .map(|i| ((i + row * 3) as f32 * 0.031).cos() * 2.0)
                .collect();
            let exact: f32 = v.iter().zip(&query).map(|(x, y)| x * y).sum();
            let q = super::quantize_sq8(&v);
            matrix.extend_from_slice(&q.encoded);
            offsets.push(q.offset);
            scales.push(q.scale);
            expected.push(exact);
        }
        let got = super::sq8_dot_rows(&query, &matrix, dim, &offsets, &scales);
        for (approx, exact) in got.iter().zip(&expected) {
            assert!(
                (approx - exact).abs() < 0.6,
                "approx={approx} exact={exact}"
            );
        }
    }

    #[test]
    fn unsafe_code_is_confined_to_simd_kernel_modules() {
        let src_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let needle_block = concat!("unsafe", " {");
        let needle_fn = concat!("unsafe", " fn");
        let allowed = ["arch_dispatch.rs", "x86_topk.rs", "neon_kernels.rs"];
        for entry in std::fs::read_dir(&src_dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !name.ends_with(".rs") || allowed.contains(&name) {
                continue;
            }
            let body = std::fs::read_to_string(&path).unwrap();
            for line in body.lines() {
                let trimmed = line.trim_start();
                if trimmed.starts_with("//") || trimmed.starts_with("assert!(") {
                    continue;
                }
                assert!(
                    !trimmed.contains(needle_block) && !trimmed.contains(needle_fn),
                    "unsafe 只允许出现在 SIMD 内核模块: {path:?}: {trimmed}"
                );
            }
        }
    }

    #[test]
    fn f16_dot_matches_f32_reference() {
        let raw: Vec<half::f16> = (0..260)
            .map(|i| half::f16::from_f32(((i as f32 * 0.037).sin()) * 2.0))
            .collect();
        let q: Vec<f32> = (0..260).map(|i| (i as f32 * 0.051).cos()).collect();
        let bits: Vec<u16> = raw.iter().map(|v| v.to_bits()).collect();
        let expected: f32 = raw.iter().zip(&q).map(|(a, b)| a.to_f32() * b).sum();
        let got = super::dot_f16_f32(&bits, &q);
        assert!(
            (got - expected).abs() < 1e-2,
            "got={got} expected={expected}"
        );
    }
}
