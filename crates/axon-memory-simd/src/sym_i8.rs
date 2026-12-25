//! 对称 i8 量化与掩码 Top-K 安全接口（纯安全代码，unsafe 内核位于 `arch_dispatch.rs`）。

/// 显式指定的 i8 内积指令档位（用于跨档位整数严格等价验证）。
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum I8KernelTier {
    /// 纯标量参考实现。
    Scalar,
    /// x86_64 AVX2。
    Avx2,
    /// x86_64 AVX-512BW + VL。
    Avx512Bw,
    /// aarch64 NEON。
    Neon,
}

/// 按指定指令档位计算 i8 内积；当前 CPU 不支持该档位时返回 `None`。
#[must_use]
pub fn dot_i8_with_tier(a: &[i8], b: &[i8], tier: I8KernelTier) -> Option<i32> {
    assert_eq!(a.len(), b.len(), "i8 向量维度必须一致");
    super::arch_dispatch::dot_i8_for_tier(a, b, tier)
}

/// 对称 i8 量化：归一化向量 `v` 映射为 `round(clamp(v * 127, -127, 127))`。
#[must_use]
pub fn quantize_sym_i8(vector: &[f32]) -> Vec<i8> {
    vector
        .iter()
        .map(|value| {
            if value.is_finite() {
                (value * 127.0).round().clamp(-127.0, 127.0) as i8
            } else {
                0
            }
        })
        .collect()
}

/// 标量参考内积（用于单测严格等价断言）。
#[must_use]
pub fn dot_i8_reference(a: &[i8], b: &[i8]) -> i32 {
    assert_eq!(a.len(), b.len(), "i8 向量维度必须一致");
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| i32::from(*x) * i32::from(*y))
        .sum()
}

/// i8 内积：AVX2 / NEON 分派，整数结果与标量参考完全相等。
#[must_use]
pub fn dot_i8(a: &[i8], b: &[i8]) -> i32 {
    assert_eq!(a.len(), b.len(), "i8 向量维度必须一致");
    if a.is_empty() {
        return 0;
    }
    super::arch_dispatch::dot_i8_dispatch(a, b)
}

/// 对 `rows` 矩阵按 `mask`（u64 位图，bit=1 表示候选）筛选并返回 Top-K。
///
/// `rows` 为行主序连续存储，每行字节步长为 `stride`（`stride >= query.len()`，尾部补零字节）。
/// 返回值 `(row_index, dot)` 按 `dot` 降序、同分按 `row_index` 升序排列。
#[must_use]
pub fn topk_sq8(
    query: &[i8],
    rows: &[i8],
    stride: usize,
    row_count: usize,
    mask: Option<&[u64]>,
    top_k: usize,
) -> Vec<(u32, i32)> {
    topk_sq8_masked(query, rows, stride, row_count, mask, None, top_k)
}

/// 带附加候选行列表的 Top-K：当 `candidate_rows`（已从位图枚举出的候选行号列表）长度明显小于总行数时，
/// 直接只遍历候选行，避免每行重复测试位图与无效内积分派。
#[must_use]
pub fn topk_sq8_masked(
    query: &[i8],
    rows: &[i8],
    stride: usize,
    row_count: usize,
    mask: Option<&[u64]>,
    candidate_rows: Option<&[u32]>,
    top_k: usize,
) -> Vec<(u32, i32)> {
    assert!(stride >= query.len(), "行步长不能小于查询维度");
    assert!(
        rows.len() >= stride.saturating_mul(row_count),
        "矩阵缓冲区长度不足以覆盖 row_count * stride"
    );
    if top_k == 0 || row_count == 0 || query.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(u32, i32)> = Vec::with_capacity(top_k.min(row_count));
    static KERNEL: std::sync::OnceLock<super::arch_dispatch::RowDotFn> = std::sync::OnceLock::new();
    let dot_kernel = *KERNEL.get_or_init(super::arch_dispatch::row_dot_kernel);
    if let Some(cands) = candidate_rows {
        for &r in cands {
            let row = r as usize;
            if row >= row_count {
                continue;
            }
            let dot = dot_kernel(query, &rows[row * stride..row * stride + query.len()]);
            if scored.len() >= top_k
                && let Some(&(last_row, min_kept)) = scored.last()
                && (dot < min_kept || (dot == min_kept && r >= last_row))
            {
                continue;
            }
            push_topk(&mut scored, top_k, r, dot);
        }
        return scored;
    }
    for row in 0..row_count {
        if let Some(words) = mask {
            let word_idx = row >> 6;
            let Some(word) = words.get(word_idx) else {
                continue;
            };
            if word & (1_u64 << (row & 63)) == 0 {
                continue;
            }
        }
        let dot = dot_kernel(query, &rows[row * stride..row * stride + query.len()]);
        if scored.len() >= top_k
            && let Some(&(last_row, min_kept)) = scored.last()
            && (dot < min_kept || (dot == min_kept && (row as u32) >= last_row))
        {
            continue;
        }
        push_topk(&mut scored, top_k, row as u32, dot);
    }
    scored
}

/// 直接接收预构建 `u64` 位字切片的掩码 Top-K，避免重复构造位图。
#[must_use]
pub fn topk_sq8_words(
    query: &[i8],
    rows: &[i8],
    stride: usize,
    row_count: usize,
    words: &[u64],
    top_k: usize,
) -> Vec<(u32, i32)> {
    assert!(stride >= query.len(), "行步长不能小于查询维度");
    assert!(
        rows.len() >= stride.saturating_mul(row_count),
        "矩阵缓冲区长度不足以覆盖 row_count * stride"
    );
    if top_k == 0 || row_count == 0 || query.is_empty() {
        return Vec::new();
    }
    if let Some(res) =
        super::arch_dispatch::topk_sq8_words_dispatch(query, rows, stride, row_count, words, top_k)
    {
        return res;
    }
    topk_sq8_masked(query, rows, stride, row_count, Some(words), None, top_k)
}

pub(crate) fn push_topk(scored: &mut Vec<(u32, i32)>, top_k: usize, row: u32, dot: i32) {
    let pos = scored
        .binary_search_by(|probe| dot.cmp(&probe.1).then_with(|| probe.0.cmp(&row)))
        .unwrap_or_else(|idx| idx);
    if pos >= top_k {
        return;
    }
    scored.insert(pos, (row, dot));
    scored.truncate(top_k);
}

#[cfg(test)]
mod tests {
    #[test]
    fn sym_i8_dot_and_topk_match_reference_exactly() {
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next_rand = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for trial in 0..32_usize {
            let dim: usize = 1 + (trial * 37 % 512);
            let stride = dim.div_ceil(64) * 64;
            let rows_n = 130 + trial;
            let mut matrix = vec![0_i8; stride * rows_n];
            let mut q = vec![0_i8; dim];
            for v in q.iter_mut() {
                *v = ((next_rand() % 255) as i64 - 127) as i8;
            }
            for row in 0..rows_n {
                for col in 0..dim {
                    matrix[row * stride + col] = ((next_rand() % 255) as i64 - 127) as i8;
                }
            }
            for row in [0, rows_n / 2, rows_n - 1] {
                let slice = &matrix[row * stride..row * stride + dim];
                assert_eq!(super::dot_i8(&q, slice), super::dot_i8_reference(&q, slice));
            }
            let mut mask_words = vec![0_u64; rows_n.div_ceil(64)];
            for row in 0..rows_n {
                if next_rand() % 10 < 3 {
                    mask_words[row / 64] |= 1_u64 << (row % 64);
                }
            }
            let got = super::topk_sq8(&q, &matrix, stride, rows_n, Some(&mask_words), 17);
            let mut expected: Vec<(u32, i32)> = (0..rows_n)
                .filter(|row| mask_words[row / 64] & (1_u64 << (row % 64)) != 0)
                .map(|row| {
                    (
                        row as u32,
                        super::dot_i8_reference(&q, &matrix[row * stride..row * stride + dim]),
                    )
                })
                .collect();
            expected.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            expected.truncate(17);
            assert_eq!(got, expected, "trial {trial} topk 必须与标量完全一致");
        }
    }

    #[test]
    fn all_available_simd_tiers_match_scalar_reference_exactly() {
        let mut seed = 0xD1B5_4A32_D192_ED03_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let tiers = [
            super::I8KernelTier::Avx2,
            super::I8KernelTier::Avx512Bw,
            super::I8KernelTier::Neon,
        ];
        for trial in 0..64_usize {
            let dim = 1 + (trial * 73 % 1024);
            let a: Vec<i8> = (0..dim)
                .map(|_| ((next() % 255) as i64 - 127) as i8)
                .collect();
            let b: Vec<i8> = (0..dim)
                .map(|_| ((next() % 255) as i64 - 127) as i8)
                .collect();
            let expected = super::dot_i8_reference(&a, &b);
            for tier in tiers {
                if let Some(got) = super::dot_i8_with_tier(&a, &b, tier) {
                    assert_eq!(got, expected, "档位 {tier:?} 与标量参考不相等（dim={dim}）");
                }
            }
        }
    }

    #[test]
    fn topk_words_match_scalar_reference_with_ties() {
        let mut seed = 0x243F_6A88_85A3_08D3_u64;
        let mut next_rand = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let dims = [1_usize, 7, 32, 33, 63, 256, 300];
        for (trial, &dim) in dims.iter().enumerate() {
            for &pad in &[0_usize, 5] {
                let stride = dim + pad;
                let rows_n = 137 + trial * 19;
                let mut matrix = vec![0_i8; stride * rows_n];
                let q: Vec<i8> = (0..dim).map(|_| ((next_rand() % 7) as i8) - 3).collect();
                for row in 0..rows_n {
                    // 低基数取值制造大量同分，验证 (dot 降序, row 升序) 全序 tie-break 完全一致。
                    for col in 0..dim {
                        matrix[row * stride + col] = ((next_rand() % 5) as i8) - 2;
                    }
                }
                for mode in 0..4_usize {
                    let mut words = vec![0_u64; rows_n.div_ceil(64) + mode % 2];
                    for (wi, w) in words.iter_mut().enumerate() {
                        *w = match mode {
                            0 => u64::MAX,
                            1 => {
                                if wi % 3 == 0 {
                                    0
                                } else {
                                    next_rand() | (next_rand() << 32)
                                }
                            }
                            2 => 0,
                            _ => next_rand() | (next_rand() << 32),
                        };
                    }
                    for &top_k in &[0_usize, 1, 17, 64, 300] {
                        let got = super::topk_sq8_words(&q, &matrix, stride, rows_n, &words, top_k);
                        let mut expected: Vec<(u32, i32)> = (0..rows_n)
                            .filter(|row| {
                                words
                                    .get(row / 64)
                                    .is_some_and(|w| (w & (1_u64 << (row % 64))) != 0)
                            })
                            .map(|row| {
                                (
                                    row as u32,
                                    super::dot_i8_reference(
                                        &q,
                                        &matrix[row * stride..row * stride + dim],
                                    ),
                                )
                            })
                            .collect();
                        expected.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                        expected.truncate(top_k);
                        assert_eq!(
                            got, expected,
                            "topk_sq8_words 与标量参考不一致 dim={dim} pad={pad} mode={mode} top_k={top_k}"
                        );
                    }
                }
            }
        }
    }
}
