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

pub(crate) fn dot_f32(a: &[f32], b: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: 已检测 AVX2；a 与 b 长度由公开入口断言一致。
        return unsafe { dot_f32_avx2(a, b) };
    }
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("neon") {
        // SAFETY: 已检测 NEON。
        return unsafe { dot_f32_neon(a, b) };
    }
    scalar_dot(a, b)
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
