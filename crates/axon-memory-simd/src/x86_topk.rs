//! x86_64 4-row 分块 SQ8 Top-K 批处理内核（AVX2 + BMI1 与 AVX-512BW/VL + BMI1）。
//!
//! 所有 unsafe 严格受 `target_feature` 与调用方运行时 CPU 特性检测保护；
//! 整数内积与 `(dot desc, row asc)` tie-break 与标量参考逐位等价。

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi1")]
pub(crate) unsafe fn topk_sq8_words_avx2(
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

    let mut batch = [0_usize; 4];
    let mut batch_len = 0_usize;

    let hsum_avx2 = |acc: __m256i| -> i64 {
        let sum4 = _mm_add_epi32(
            _mm256_castsi256_si128(acc),
            _mm256_extracti128_si256(acc, 1),
        );
        let sum2 = _mm_hadd_epi32(sum4, sum4);
        let sum1 = _mm_hadd_epi32(sum2, sum2);
        i64::from(_mm_cvtsi128_si32(sum1))
    };

    let push_row = |scored: &mut Vec<(u32, i32)>, row: usize, dot: i32| {
        let row_u32 = row as u32;
        if scored.len() >= top_k
            && let Some(&(last_row, min_kept)) = scored.last()
            && (dot < min_kept || (dot == min_kept && row_u32 >= last_row))
        {
            return;
        }
        crate::sym_i8::push_topk(scored, top_k, row_u32, dot);
    };

    let flush_batch = |batch: &[usize; 4], len: usize, scored: &mut Vec<(u32, i32)>| {
        if len == 4 {
            let p0 = rows_ptr.wrapping_add(batch[0] * stride);
            let p1 = rows_ptr.wrapping_add(batch[1] * stride);
            let p2 = rows_ptr.wrapping_add(batch[2] * stride);
            let p3 = rows_ptr.wrapping_add(batch[3] * stride);
            let mut a0: __m256i = _mm256_setzero_si256();
            let mut a1: __m256i = _mm256_setzero_si256();
            let mut a2: __m256i = _mm256_setzero_si256();
            let mut a3: __m256i = _mm256_setzero_si256();
            let mut col = 0_usize;
            while col + 32 <= dim {
                // SAFETY: col + 32 <= dim <= stride 且 4 个行号均 < row_count，读取 32 字节安全。
                let vq = unsafe { _mm256_loadu_si256(q_ptr.wrapping_add(col) as *const __m256i) };
                let q_lo = _mm256_cvtepi8_epi16(_mm256_castsi256_si128(vq));
                let q_hi = _mm256_cvtepi8_epi16(_mm256_extracti128_si256(vq, 1));
                let r0 = unsafe { _mm256_loadu_si256(p0.wrapping_add(col) as *const __m256i) };
                let r1 = unsafe { _mm256_loadu_si256(p1.wrapping_add(col) as *const __m256i) };
                let r2 = unsafe { _mm256_loadu_si256(p2.wrapping_add(col) as *const __m256i) };
                let r3 = unsafe { _mm256_loadu_si256(p3.wrapping_add(col) as *const __m256i) };
                a0 = _mm256_add_epi32(
                    a0,
                    _mm256_madd_epi16(q_lo, _mm256_cvtepi8_epi16(_mm256_castsi256_si128(r0))),
                );
                a0 = _mm256_add_epi32(
                    a0,
                    _mm256_madd_epi16(q_hi, _mm256_cvtepi8_epi16(_mm256_extracti128_si256(r0, 1))),
                );
                a1 = _mm256_add_epi32(
                    a1,
                    _mm256_madd_epi16(q_lo, _mm256_cvtepi8_epi16(_mm256_castsi256_si128(r1))),
                );
                a1 = _mm256_add_epi32(
                    a1,
                    _mm256_madd_epi16(q_hi, _mm256_cvtepi8_epi16(_mm256_extracti128_si256(r1, 1))),
                );
                a2 = _mm256_add_epi32(
                    a2,
                    _mm256_madd_epi16(q_lo, _mm256_cvtepi8_epi16(_mm256_castsi256_si128(r2))),
                );
                a2 = _mm256_add_epi32(
                    a2,
                    _mm256_madd_epi16(q_hi, _mm256_cvtepi8_epi16(_mm256_extracti128_si256(r2, 1))),
                );
                a3 = _mm256_add_epi32(
                    a3,
                    _mm256_madd_epi16(q_lo, _mm256_cvtepi8_epi16(_mm256_castsi256_si128(r3))),
                );
                a3 = _mm256_add_epi32(
                    a3,
                    _mm256_madd_epi16(q_hi, _mm256_cvtepi8_epi16(_mm256_extracti128_si256(r3, 1))),
                );
                col += 32;
            }
            let mut t0 = hsum_avx2(a0);
            let mut t1 = hsum_avx2(a1);
            let mut t2 = hsum_avx2(a2);
            let mut t3 = hsum_avx2(a3);
            while col < dim {
                // SAFETY: col < dim <= stride 且 4 行号均 < row_count。
                let qv = i64::from(unsafe { *q_ptr.wrapping_add(col) });
                t0 += qv * i64::from(unsafe { *p0.wrapping_add(col) });
                t1 += qv * i64::from(unsafe { *p1.wrapping_add(col) });
                t2 += qv * i64::from(unsafe { *p2.wrapping_add(col) });
                t3 += qv * i64::from(unsafe { *p3.wrapping_add(col) });
                col += 1;
            }
            push_row(scored, batch[0], t0 as i32);
            push_row(scored, batch[1], t1 as i32);
            push_row(scored, batch[2], t2 as i32);
            push_row(scored, batch[3], t3 as i32);
            return;
        }
        for &row in batch.iter().take(len) {
            let r_ptr = rows_ptr.wrapping_add(row * stride);
            let mut acc: __m256i = _mm256_setzero_si256();
            let mut col = 0_usize;
            while col + 32 <= dim {
                // SAFETY: col + 32 <= dim <= stride 且 row < row_count。
                let va = unsafe { _mm256_loadu_si256(q_ptr.wrapping_add(col) as *const __m256i) };
                let vb = unsafe { _mm256_loadu_si256(r_ptr.wrapping_add(col) as *const __m256i) };
                acc = _mm256_add_epi32(
                    acc,
                    _mm256_madd_epi16(
                        _mm256_cvtepi8_epi16(_mm256_castsi256_si128(va)),
                        _mm256_cvtepi8_epi16(_mm256_castsi256_si128(vb)),
                    ),
                );
                acc = _mm256_add_epi32(
                    acc,
                    _mm256_madd_epi16(
                        _mm256_cvtepi8_epi16(_mm256_extracti128_si256(va, 1)),
                        _mm256_cvtepi8_epi16(_mm256_extracti128_si256(vb, 1)),
                    ),
                );
                col += 32;
            }
            let mut total = hsum_avx2(acc);
            while col < dim {
                let qa = unsafe { *q_ptr.wrapping_add(col) };
                let rb = unsafe { *r_ptr.wrapping_add(col) };
                total += i64::from(qa) * i64::from(rb);
                col += 1;
            }
            push_row(scored, row, total as i32);
        }
    };

    for (wi, &raw_word) in words.iter().take(limit_words).enumerate() {
        let mut w = raw_word;
        while w != 0 {
            let bit = w.trailing_zeros() as usize;
            w &= w - 1;
            let row = (wi << 6) + bit;
            if row >= row_count {
                break;
            }
            batch[batch_len] = row;
            batch_len += 1;
            if batch_len == 4 {
                flush_batch(&batch, 4, &mut scored);
                batch_len = 0;
            }
        }
    }
    if batch_len > 0 {
        flush_batch(&batch, batch_len, &mut scored);
    }
    scored
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx512f,avx512bw,avx512vl,bmi1")]
pub(crate) unsafe fn topk_sq8_words_avx512bw(
    query: &[i8],
    rows: &[i8],
    stride: usize,
    row_count: usize,
    words: &[u64],
    top_k: usize,
) -> Vec<(u32, i32)> {
    use std::arch::x86_64::{
        __m256i, __m512i, _mm256_loadu_si256, _mm512_add_epi32, _mm512_cvtepi8_epi16,
        _mm512_madd_epi16, _mm512_reduce_add_epi32, _mm512_setzero_si512,
    };
    let dim = query.len();
    let word_count = row_count.div_ceil(64);
    let limit_words = words.len().min(word_count);
    let q_ptr = query.as_ptr();
    let rows_ptr = rows.as_ptr();
    let mut scored: Vec<(u32, i32)> = Vec::with_capacity(top_k.min(row_count));

    let mut batch = [0_usize; 4];
    let mut batch_len = 0_usize;

    let push_row = |scored: &mut Vec<(u32, i32)>, row: usize, dot: i32| {
        let row_u32 = row as u32;
        if scored.len() >= top_k
            && let Some(&(last_row, min_kept)) = scored.last()
            && (dot < min_kept || (dot == min_kept && row_u32 >= last_row))
        {
            return;
        }
        crate::sym_i8::push_topk(scored, top_k, row_u32, dot);
    };

    let flush_batch = |batch: &[usize; 4], len: usize, scored: &mut Vec<(u32, i32)>| {
        if len == 4 {
            let p0 = rows_ptr.wrapping_add(batch[0] * stride);
            let p1 = rows_ptr.wrapping_add(batch[1] * stride);
            let p2 = rows_ptr.wrapping_add(batch[2] * stride);
            let p3 = rows_ptr.wrapping_add(batch[3] * stride);
            let mut a0: __m512i = _mm512_setzero_si512();
            let mut a1: __m512i = _mm512_setzero_si512();
            let mut a2: __m512i = _mm512_setzero_si512();
            let mut a3: __m512i = _mm512_setzero_si512();
            let mut col = 0_usize;
            while col + 32 <= dim {
                // SAFETY: col + 32 <= dim <= stride 且 4 行号均 < row_count。
                let vq = _mm512_cvtepi8_epi16(unsafe {
                    _mm256_loadu_si256(q_ptr.wrapping_add(col) as *const __m256i)
                });
                let r0 = _mm512_cvtepi8_epi16(unsafe {
                    _mm256_loadu_si256(p0.wrapping_add(col) as *const __m256i)
                });
                let r1 = _mm512_cvtepi8_epi16(unsafe {
                    _mm256_loadu_si256(p1.wrapping_add(col) as *const __m256i)
                });
                let r2 = _mm512_cvtepi8_epi16(unsafe {
                    _mm256_loadu_si256(p2.wrapping_add(col) as *const __m256i)
                });
                let r3 = _mm512_cvtepi8_epi16(unsafe {
                    _mm256_loadu_si256(p3.wrapping_add(col) as *const __m256i)
                });
                a0 = _mm512_add_epi32(a0, _mm512_madd_epi16(vq, r0));
                a1 = _mm512_add_epi32(a1, _mm512_madd_epi16(vq, r1));
                a2 = _mm512_add_epi32(a2, _mm512_madd_epi16(vq, r2));
                a3 = _mm512_add_epi32(a3, _mm512_madd_epi16(vq, r3));
                col += 32;
            }
            let mut t0 = i64::from(_mm512_reduce_add_epi32(a0));
            let mut t1 = i64::from(_mm512_reduce_add_epi32(a1));
            let mut t2 = i64::from(_mm512_reduce_add_epi32(a2));
            let mut t3 = i64::from(_mm512_reduce_add_epi32(a3));
            while col < dim {
                let qv = i64::from(unsafe { *q_ptr.wrapping_add(col) });
                t0 += qv * i64::from(unsafe { *p0.wrapping_add(col) });
                t1 += qv * i64::from(unsafe { *p1.wrapping_add(col) });
                t2 += qv * i64::from(unsafe { *p2.wrapping_add(col) });
                t3 += qv * i64::from(unsafe { *p3.wrapping_add(col) });
                col += 1;
            }
            push_row(scored, batch[0], t0 as i32);
            push_row(scored, batch[1], t1 as i32);
            push_row(scored, batch[2], t2 as i32);
            push_row(scored, batch[3], t3 as i32);
            return;
        }
        for &row in batch.iter().take(len) {
            let r_ptr = rows_ptr.wrapping_add(row * stride);
            let mut acc: __m512i = _mm512_setzero_si512();
            let mut col = 0_usize;
            while col + 32 <= dim {
                let va = _mm512_cvtepi8_epi16(unsafe {
                    _mm256_loadu_si256(q_ptr.wrapping_add(col) as *const __m256i)
                });
                let vb = _mm512_cvtepi8_epi16(unsafe {
                    _mm256_loadu_si256(r_ptr.wrapping_add(col) as *const __m256i)
                });
                acc = _mm512_add_epi32(acc, _mm512_madd_epi16(va, vb));
                col += 32;
            }
            let mut total = i64::from(_mm512_reduce_add_epi32(acc));
            while col < dim {
                let qa = unsafe { *q_ptr.wrapping_add(col) };
                let rb = unsafe { *r_ptr.wrapping_add(col) };
                total += i64::from(qa) * i64::from(rb);
                col += 1;
            }
            push_row(scored, row, total as i32);
        }
    };

    for (wi, &raw_word) in words.iter().take(limit_words).enumerate() {
        let mut w = raw_word;
        while w != 0 {
            let bit = w.trailing_zeros() as usize;
            w &= w - 1;
            let row = (wi << 6) + bit;
            if row >= row_count {
                break;
            }
            batch[batch_len] = row;
            batch_len += 1;
            if batch_len == 4 {
                flush_batch(&batch, 4, &mut scored);
                batch_len = 0;
            }
        }
    }
    if batch_len > 0 {
        flush_batch(&batch, batch_len, &mut scored);
    }
    scored
}
