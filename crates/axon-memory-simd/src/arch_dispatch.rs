//! SIMD intrinsic 分派实现；所有 unsafe 只出现在本文件且严格按 feature 检测调用。

use super::Sq8Vector;

pub(crate) fn cosine_f32(a: &[f32], b: &[f32]) -> f32 {
    let dot = dot_f32(a, b);
    let norm_a = dot_f32(a, a).sqrt();
    let norm_b = dot_f32(b, b).sqrt();
    if norm_a <= f32::EPSILON || norm_b <= f32::EPSILON {
        0.0
    } else {
        dot / (norm_a * norm_b)
    }
}

pub(crate) fn dot_i8_dispatch(a: &[i8], b: &[i8]) -> i32 {
    static KERNEL: std::sync::OnceLock<RowDotFn> = std::sync::OnceLock::new();
    KERNEL.get_or_init(row_dot_kernel)(a, b)
}

/// 返回一次解析后的行内积内核函数指针（供 `topk_sq8` 在循环外取一次函数指针，循环内零分派）。
pub(crate) type RowDotFn = fn(&[i8], &[i8]) -> i32;

pub(crate) fn row_dot_kernel() -> RowDotFn {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx512bw")
            && std::arch::is_x86_feature_detected!("avx512vl")
            && std::arch::is_x86_feature_detected!("avx512f")
        {
            fn wrap_avx512(a: &[i8], b: &[i8]) -> i32 {
                // SAFETY: 函数指针仅在已检测 AVX-512F/BW/VL 的 CPU 上被选取。
                unsafe { dot_i8_avx512bw(a, b) }
            }
            return wrap_avx512;
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            fn wrap_avx2(a: &[i8], b: &[i8]) -> i32 {
                // SAFETY: 函数指针仅在已检测 AVX2 的 CPU 上被选取。
                unsafe { dot_i8_avx2(a, b) }
            }
            return wrap_avx2;
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            fn wrap_neon(a: &[i8], b: &[i8]) -> i32 {
                // SAFETY: 函数指针仅在已检测 NEON 的 CPU 上被选取。
                unsafe { dot_i8_neon(a, b) }
            }
            return wrap_neon;
        }
    }
    super::dot_i8_reference
}

pub(crate) fn dot_i8_for_tier(a: &[i8], b: &[i8], tier: super::I8KernelTier) -> Option<i32> {
    match tier {
        super::I8KernelTier::Scalar => Some(super::dot_i8_reference(a, b)),
        #[cfg(target_arch = "x86_64")]
        super::I8KernelTier::Avx2 => {
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: 已检测 AVX2。
                Some(unsafe { dot_i8_avx2(a, b) })
            } else {
                None
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        super::I8KernelTier::Avx2 => None,
        #[cfg(target_arch = "x86_64")]
        super::I8KernelTier::Avx512Bw => {
            if std::arch::is_x86_feature_detected!("avx512bw")
                && std::arch::is_x86_feature_detected!("avx512vl")
                && std::arch::is_x86_feature_detected!("avx512f")
            {
                // SAFETY: 已检测 AVX-512F/BW/VL。
                Some(unsafe { dot_i8_avx512bw(a, b) })
            } else {
                None
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        super::I8KernelTier::Avx512Bw => None,
        #[cfg(target_arch = "aarch64")]
        super::I8KernelTier::Neon => {
            if std::arch::is_aarch64_feature_detected!("neon") {
                // SAFETY: 已检测 NEON。
                Some(unsafe { dot_i8_neon(a, b) })
            } else {
                None
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        super::I8KernelTier::Neon => None,
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512bw,avx512vl")]
unsafe fn dot_i8_avx512bw(a: &[i8], b: &[i8]) -> i32 {
    use std::arch::x86_64::{
        __m256i, __m512i, _mm256_loadu_si256, _mm512_add_epi32, _mm512_cvtepi8_epi16,
        _mm512_madd_epi16, _mm512_reduce_add_epi32, _mm512_setzero_si512,
    };
    let len = a.len().min(b.len());
    let mut acc: __m512i = _mm512_setzero_si512();
    let mut col = 0_usize;
    while col + 32 <= len {
        // SAFETY: col + 32 <= len，读取 32 字节安全；AVX-512BW/VL 已开启。
        let va = unsafe { _mm256_loadu_si256(a.as_ptr().add(col) as *const __m256i) };
        let vb = unsafe { _mm256_loadu_si256(b.as_ptr().add(col) as *const __m256i) };
        let ea = _mm512_cvtepi8_epi16(va);
        let eb = _mm512_cvtepi8_epi16(vb);
        acc = _mm512_add_epi32(acc, _mm512_madd_epi16(ea, eb));
        col += 32;
    }
    let mut total = i64::from(_mm512_reduce_add_epi32(acc));
    while col < len {
        total += i64::from(a[col]) * i64::from(b[col]);
        col += 1;
    }
    total as i32
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn dot_i8_avx2(a: &[i8], b: &[i8]) -> i32 {
    use std::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm256_add_epi32, _mm256_castsi256_si128,
        _mm256_cvtepi8_epi16, _mm256_extracti128_si256, _mm256_loadu_si256, _mm256_madd_epi16,
        _mm256_setzero_si256, _mm256_storeu_si256,
    };
    let len = a.len().min(b.len());
    let mut acc: __m256i = _mm256_setzero_si256();
    let mut col = 0_usize;
    while col + 32 <= len {
        // SAFETY: col + 32 <= len，每次读取 32 个 i8 不越界；目标特性 avx2 已由运行时检测开启。
        let va = unsafe { _mm256_loadu_si256(a.as_ptr().add(col) as *const __m256i) };
        let vb = unsafe { _mm256_loadu_si256(b.as_ptr().add(col) as *const __m256i) };
        let lo_a = _mm256_cvtepi8_epi16(_mm256_castsi256_si128(va));
        let hi_a = _mm256_cvtepi8_epi16(_mm256_extracti128_si256(va, 1));
        let lo_b = _mm256_cvtepi8_epi16(_mm256_castsi256_si128(vb));
        let hi_b = _mm256_cvtepi8_epi16(_mm256_extracti128_si256(vb, 1));
        acc = _mm256_add_epi32(acc, _mm256_madd_epi16(lo_a, lo_b));
        acc = _mm256_add_epi32(acc, _mm256_madd_epi16(hi_a, hi_b));
        col += 32;
    }
    let mut total = 0_i64;
    let mut lanes = [0_i32; 8];
    unsafe { _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, acc) };
    for v in lanes {
        total += i64::from(v);
    }
    let mut i = col;
    while i + 16 <= len {
        // SAFETY: i + 16 <= len，读取 16 字节安全。
        let va = unsafe { _mm_loadu_si128(a.as_ptr().add(i) as *const __m128i) };
        let vb = unsafe { _mm_loadu_si128(b.as_ptr().add(i) as *const __m128i) };
        let ea = _mm256_cvtepi8_epi16(va);
        let eb = _mm256_cvtepi8_epi16(vb);
        let part = _mm256_madd_epi16(ea, eb);
        let mut pl = [0_i32; 8];
        unsafe { _mm256_storeu_si256(pl.as_mut_ptr() as *mut __m256i, part) };
        total += pl.iter().map(|v| i64::from(*v)).sum::<i64>();
        i += 16;
    }
    while i < len {
        total += i64::from(a[i]) * i64::from(b[i]);
        i += 1;
    }
    total as i32
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn dot_i8_neon(a: &[i8], b: &[i8]) -> i32 {
    use std::arch::aarch64::{
        vaddq_s32, vaddvq_s32, vdupq_n_s32, vget_high_s8, vget_low_s8, vld1q_s8, vmull_s8,
        vpadalq_s16,
    };
    let len = a.len().min(b.len());
    let mut acc = vdupq_n_s32(0);
    let mut i = 0_usize;
    while i + 16 <= len {
        // SAFETY: i + 16 <= len，NEON target_feature 已开启。
        let va = unsafe { vld1q_s8(a.as_ptr().add(i)) };
        let vb = unsafe { vld1q_s8(b.as_ptr().add(i)) };
        let prod_lo = vmull_s8(vget_low_s8(va), vget_low_s8(vb));
        let prod_hi = vmull_s8(vget_high_s8(va), vget_high_s8(vb));
        acc = vpadalq_s16(vaddq_s32(acc, vdupq_n_s32(0)), prod_lo);
        acc = vpadalq_s16(acc, prod_hi);
        i += 16;
    }
    let mut total = i64::from(vaddvq_s32(acc));
    while i < len {
        total += i64::from(a[i]) * i64::from(b[i]);
        i += 1;
    }
    total as i32
}

pub(crate) fn dot_f32(a: &[f32], b: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: 已检测 AVX2；a 与 b 长度由公开入口断言一致。
        return unsafe { dot_f32_avx2(a, b) };
    }
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("sse2") {
        // SAFETY: 已检测 SSE2（x86_64 基线保证）。
        return unsafe { dot_f32_sse2(a, b) };
    }
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("neon") {
        // SAFETY: 已检测 NEON。
        return unsafe { dot_f32_neon(a, b) };
    }
    scalar_dot(a, b)
}

pub(crate) fn dot_f16_f32(bits: &[u16], query: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("f16c") && std::arch::is_x86_feature_detected!("avx") {
        // SAFETY: 已检测 F16C 与 AVX；两切片长度由公开入口断言一致。
        return unsafe { dot_f16_f32_f16c(bits, query) };
    }
    let mut total = 0.0_f32;
    for (&b, &q) in bits.iter().zip(query.iter()) {
        total += half::f16::from_bits(b).to_f32() * q;
    }
    total
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "f16c,avx")]
unsafe fn dot_f16_f32_f16c(bits: &[u16], query: &[f32]) -> f32 {
    use std::arch::x86_64::{
        __m256, _mm_add_ps, _mm_add_ss, _mm_cvtss_f32, _mm_loadu_si128, _mm_movehl_ps,
        _mm_shuffle_ps, _mm256_add_ps, _mm256_cvtph_ps, _mm256_extractf128_ps, _mm256_loadu_ps,
        _mm256_mul_ps, _mm256_setzero_ps,
    };
    let len = bits.len().min(query.len());
    let mut acc: __m256 = _mm256_setzero_ps();
    let mut i = 0_usize;
    while i + 8 <= len {
        // SAFETY: F16C+AVX 已检测且 i + 8 <= len。
        let packed = unsafe { _mm_loadu_si128(bits.as_ptr().add(i) as *const _) };
        let vf: __m256 = _mm256_cvtph_ps(packed);
        let vq = unsafe { _mm256_loadu_ps(query.as_ptr().add(i)) };
        acc = _mm256_add_ps(acc, _mm256_mul_ps(vf, vq));
        i += 8;
    }
    let hi = _mm256_extractf128_ps(acc, 1);
    let lo = _mm256_extractf128_ps(acc, 0);
    let sum4 = _mm_add_ps(lo, hi);
    let sum2 = _mm_add_ps(sum4, _mm_movehl_ps(sum4, sum4));
    let sum1 = _mm_add_ss(sum2, _mm_shuffle_ps(sum2, sum2, 1));
    let mut total = _mm_cvtss_f32(sum1);
    while i < len {
        total += half::f16::from_bits(bits[i]).to_f32() * query[i];
        i += 1;
    }
    total
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn dot_f32_sse2(a: &[f32], b: &[f32]) -> f32 {
    use std::arch::x86_64::{
        _mm_add_ps, _mm_add_ss, _mm_cvtss_f32, _mm_loadu_ps, _mm_movehl_ps, _mm_mul_ps,
        _mm_setzero_ps, _mm_shuffle_ps,
    };
    let len = a.len().min(b.len());
    let mut acc = _mm_setzero_ps();
    let mut i = 0_usize;
    while i + 4 <= len {
        // SAFETY: SSE2 已检测且 i + 4 <= len。
        let va = unsafe { _mm_loadu_ps(a.as_ptr().add(i)) };
        let vb = unsafe { _mm_loadu_ps(b.as_ptr().add(i)) };
        acc = _mm_add_ps(acc, _mm_mul_ps(va, vb));
        i += 4;
    }
    let sum2 = _mm_add_ps(acc, _mm_movehl_ps(acc, acc));
    let sum1 = _mm_add_ss(sum2, _mm_shuffle_ps(sum2, sum2, 1));
    let mut total = _mm_cvtss_f32(sum1);
    while i < len {
        total += a[i] * b[i];
        i += 1;
    }
    total
}

pub(crate) fn sq8_matvec(
    query: &Sq8Vector,
    quantized: &[u8],
    dim: usize,
    row_offsets: &[f32],
    row_scales: &[f32],
) -> Vec<f32> {
    let rows = row_offsets.len();
    let q_u8 = &query.encoded;
    let mut out = vec![0.0_f32; rows];

    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        let mut int_sums = vec![0_i64; rows];
        let mut doc_sums = vec![0_u64; rows];
        // SAFETY: 已检测 AVX2；quantized 长度已校验为 dim * rows。
        unsafe { sq8_stats_avx2(q_u8, quantized, dim, rows, &mut int_sums, &mut doc_sums) };
        let sum_q: f32 = q_u8.iter().map(|v| f32::from(*v)).sum();
        for row in 0..rows {
            out[row] = q_u8_scale_combine(
                query.scale,
                query.offset,
                row_scales[row],
                row_offsets[row],
                int_sums[row] as f32,
                sum_q,
                doc_sums[row] as f32,
                dim as f32,
            );
        }
        return out;
    }

    for (row, dst) in out.iter_mut().enumerate() {
        let mut sum = 0.0_f32;
        for col in 0..dim {
            let v_doc = f32::from(quantized[row * dim + col]) * row_scales[row] + row_offsets[row];
            let v_q = f32::from(q_u8[col]) * query.scale + query.offset;
            sum += v_doc * v_q;
        }
        *dst = sum;
    }
    out
}

fn q_u8_scale_combine(
    q_scale: f32,
    q_offset: f32,
    r_scale: f32,
    r_offset: f32,
    int_dot: f32,
    sum_q: f32,
    sum_doc: f32,
    dim: f32,
) -> f32 {
    q_scale * r_scale * int_dot
        + r_offset * q_scale * sum_q
        + q_offset * r_scale * sum_doc
        + dim * r_offset * q_offset
}

fn scalar_dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn dot_f32_avx2(a: &[f32], b: &[f32]) -> f32 {
    use std::arch::x86_64::{
        _mm_add_ps, _mm_add_ss, _mm_cvtss_f32, _mm_movehl_ps, _mm_shuffle_ps, _mm256_add_ps,
        _mm256_extractf128_ps, _mm256_loadu_ps, _mm256_mul_ps, _mm256_setzero_ps,
    };
    let len = a.len();
    let mut i = 0;
    // SAFETY: AVX2 已检测；i + 8 <= len 保证 8 个 float 可读。
    let mut acc = _mm256_setzero_ps();
    while i + 8 <= len {
        // SAFETY: 指针偏移在切片内，loadu 不要求对齐。
        let va = unsafe { _mm256_loadu_ps(a.as_ptr().add(i)) };
        let vb = unsafe { _mm256_loadu_ps(b.as_ptr().add(i)) };
        acc = _mm256_add_ps(acc, _mm256_mul_ps(va, vb));
        i += 8;
    }
    let hi = _mm256_extractf128_ps(acc, 1);
    let lo = _mm256_extractf128_ps(acc, 0);
    let sum4 = _mm_add_ps(lo, hi);
    let sum2 = _mm_add_ps(sum4, _mm_movehl_ps(sum4, sum4));
    let sum1 = _mm_add_ss(sum2, _mm_shuffle_ps(sum2, sum2, 0x55));
    let mut total = _mm_cvtss_f32(sum1);
    while i < len {
        total += a[i] * b[i];
        i += 1;
    }
    total
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn sq8_stats_avx2(
    q_u8: &[u8],
    quantized: &[u8],
    dim: usize,
    rows: usize,
    int_sums: &mut [i64],
    doc_sums: &mut [u64],
) {
    use std::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm256_add_epi32, _mm256_cvtepu8_epi16,
        _mm256_madd_epi16, _mm256_setzero_si256, _mm256_storeu_si256,
    };
    for row in 0..rows {
        let base = row * dim;
        // SAFETY: AVX2 已检测；col + 16 <= dim 时加载 16 个 u8 均在切片内。
        let mut acc32 = _mm256_setzero_si256();
        let mut col = 0;
        while col + 16 <= dim {
            // SAFETY: col + 16 <= dim，加载 16 个 u8 并零扩展到 i16。
            let d128: __m128i =
                unsafe { _mm_loadu_si128(quantized.as_ptr().add(base + col) as *const __m128i) };
            let q128: __m128i =
                unsafe { _mm_loadu_si128(q_u8.as_ptr().add(col) as *const __m128i) };
            let d_low = _mm256_cvtepu8_epi16(d128);
            let q_low = _mm256_cvtepu8_epi16(q128);
            let dot16 = _mm256_madd_epi16(d_low, q_low);
            acc32 = _mm256_add_epi32(acc32, dot16);
            col += 16;
        }
        let mut lanes = [0_i32; 8];
        // SAFETY: lanes 是 32 字节可写缓冲。
        unsafe { _mm256_storeu_si256(lanes.as_mut_ptr() as *mut __m256i, acc32) };
        let mut dot_total: i64 = lanes.iter().map(|v| i64::from(*v)).sum();
        while col < dim {
            let d = quantized[base + col];
            dot_total += i64::from(d) * i64::from(q_u8[col]);
            col += 1;
        }
        let full_doc_sum: u64 = quantized[base..base + dim]
            .iter()
            .map(|v| u64::from(*v))
            .sum();
        int_sums[row] = dot_total;
        doc_sums[row] = full_doc_sum;
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn dot_f32_neon(a: &[f32], b: &[f32]) -> f32 {
    use std::arch::aarch64::{vaddvq_f32, vdupq_n_f32, vfmaq_f32, vld1q_f32};
    // SAFETY: 调用方已检测 neon；每次读取 4 个 float，保证 i + 4 <= len。
    unsafe {
        let mut acc = vdupq_n_f32(0.0);
        let mut i = 0;
        while i + 4 <= a.len() {
            acc = vfmaq_f32(
                acc,
                vld1q_f32(a.as_ptr().add(i)),
                vld1q_f32(b.as_ptr().add(i)),
            );
            i += 4;
        }
        let mut total = vaddvq_f32(acc);
        while i < a.len() {
            total += a[i] * b[i];
            i += 1;
        }
        total
    }
    // 末尾所有 non-unsafe 调用在 neon target_feature 下安全。
}

/// 带 `u64` 位字掩码的 SQ8 Top-K 分派：AVX2 可用时在单个 target_feature 内核内完成全部行内积，消除逐行函数指针与嵌套调用开销。
pub(crate) fn topk_sq8_words_dispatch(
    query: &[i8],
    rows: &[i8],
    stride: usize,
    row_count: usize,
    words: &[u64],
    top_k: usize,
) -> Option<Vec<(u32, i32)>> {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("bmi1") {
        // SAFETY: 已检测 AVX2 与 BMI1 支持；公开入口已断言 stride/rows 边界，行号严格小于 row_count。
        return Some(unsafe { topk_sq8_words_avx2(query, rows, stride, row_count, words, top_k) });
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (query, rows, stride, row_count, words, top_k);
    None
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1")]
unsafe fn topk_sq8_words_avx2(
    query: &[i8],
    rows: &[i8],
    stride: usize,
    row_count: usize,
    words: &[u64],
    top_k: usize,
) -> Vec<(u32, i32)> {
    use std::arch::x86_64::{
        __m256i, _mm_add_epi32, _mm_cvtsi128_si32, _mm_hadd_epi32, _mm256_add_epi32,
        _mm256_castsi256_si128, _mm256_cvtepi8_epi16, _mm256_extracti128_si256, _mm256_loadu_si256,
        _mm256_madd_epi16, _mm256_setzero_si256,
    };
    let dim = query.len();
    let word_count = row_count.div_ceil(64);
    let limit_words = words.len().min(word_count);
    let q_ptr = query.as_ptr();
    let rows_ptr = rows.as_ptr();
    let mut scored: Vec<(u32, i32)> = Vec::with_capacity(top_k.min(row_count));
    for (wi, &raw_word) in words.iter().take(limit_words).enumerate() {
        let mut w = raw_word;
        while w != 0 {
            let bit = w.trailing_zeros() as usize;
            w &= w - 1;
            let row = (wi << 6) + bit;
            if row >= row_count {
                break;
            }
            let row_u32 = row as u32;
            let r_ptr = rows_ptr.wrapping_add(row * stride);
            let mut acc: __m256i = _mm256_setzero_si256();
            let mut col = 0_usize;
            while col + 32 <= dim {
                // SAFETY: col + 32 <= dim <= stride 且 row < row_count，读取 32 字节均在切片范围内。
                let va = unsafe { _mm256_loadu_si256(q_ptr.wrapping_add(col) as *const __m256i) };
                let vb = unsafe { _mm256_loadu_si256(r_ptr.wrapping_add(col) as *const __m256i) };
                let lo_a = _mm256_cvtepi8_epi16(_mm256_castsi256_si128(va));
                let hi_a = _mm256_cvtepi8_epi16(_mm256_extracti128_si256(va, 1));
                let lo_b = _mm256_cvtepi8_epi16(_mm256_castsi256_si128(vb));
                let hi_b = _mm256_cvtepi8_epi16(_mm256_extracti128_si256(vb, 1));
                acc = _mm256_add_epi32(acc, _mm256_madd_epi16(lo_a, lo_b));
                acc = _mm256_add_epi32(acc, _mm256_madd_epi16(hi_a, hi_b));
                col += 32;
            }
            let sum4 = _mm_add_epi32(
                _mm256_castsi256_si128(acc),
                _mm256_extracti128_si256(acc, 1),
            );
            let sum2 = _mm_hadd_epi32(sum4, sum4);
            let sum1 = _mm_hadd_epi32(sum2, sum2);
            let mut total = i64::from(_mm_cvtsi128_si32(sum1));
            while col < dim {
                // SAFETY: col < dim <= stride 且 row < row_count，单字节读取不越界。
                let qa = unsafe { *q_ptr.wrapping_add(col) };
                let rb = unsafe { *r_ptr.wrapping_add(col) };
                total += i64::from(qa) * i64::from(rb);
                col += 1;
            }
            let dot = total as i32;
            if scored.len() >= top_k
                && let Some(&(last_row, min_kept)) = scored.last()
                && (dot < min_kept || (dot == min_kept && row_u32 >= last_row))
            {
                continue;
            }
            crate::sym_i8::push_topk(&mut scored, top_k, row_u32, dot);
        }
    }
    scored
}
