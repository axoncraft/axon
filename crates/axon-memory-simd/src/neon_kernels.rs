//! aarch64 NEON 内积与 4-row 分块 SQ8 Top-K 内核。

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
pub(crate) unsafe fn dot_i8_neon(a: &[i8], b: &[i8]) -> i32 {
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

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
pub(crate) unsafe fn topk_sq8_words_neon(
    query: &[i8],
    rows: &[i8],
    stride: usize,
    row_count: usize,
    words: &[u64],
    top_k: usize,
) -> Vec<(u32, i32)> {
    use std::arch::aarch64::{
        vaddvq_s32, vdupq_n_s32, vget_high_s8, vget_low_s8, vld1q_s8, vmull_s8, vpadalq_s16,
    };
    let dim = query.len();
    let word_count = row_count.div_ceil(64);
    let limit_words = words.len().min(word_count);
    let q_ptr = query.as_ptr();
    let rows_ptr = rows.as_ptr();
    let mut scored: Vec<(u32, i32)> = Vec::with_capacity(top_k.min(row_count));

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

    let mut batch = [0_usize; 4];
    let mut batch_len = 0_usize;

    let flush_batch = |batch: &[usize; 4], len: usize, scored: &mut Vec<(u32, i32)>| {
        if len == 4 {
            let p0 = rows_ptr.wrapping_add(batch[0] * stride);
            let p1 = rows_ptr.wrapping_add(batch[1] * stride);
            let p2 = rows_ptr.wrapping_add(batch[2] * stride);
            let p3 = rows_ptr.wrapping_add(batch[3] * stride);
            let mut a0 = vdupq_n_s32(0);
            let mut a1 = vdupq_n_s32(0);
            let mut a2 = vdupq_n_s32(0);
            let mut a3 = vdupq_n_s32(0);
            let mut col = 0_usize;
            while col + 16 <= dim {
                // SAFETY: col + 16 <= dim <= stride 且 4 行号均 < row_count。
                let vq = unsafe { vld1q_s8(q_ptr.wrapping_add(col)) };
                let q_lo = vget_low_s8(vq);
                let q_hi = vget_high_s8(vq);
                let r0 = unsafe { vld1q_s8(p0.wrapping_add(col)) };
                let r1 = unsafe { vld1q_s8(p1.wrapping_add(col)) };
                let r2 = unsafe { vld1q_s8(p2.wrapping_add(col)) };
                let r3 = unsafe { vld1q_s8(p3.wrapping_add(col)) };
                a0 = vpadalq_s16(a0, vmull_s8(q_lo, vget_low_s8(r0)));
                a0 = vpadalq_s16(a0, vmull_s8(q_hi, vget_high_s8(r0)));
                a1 = vpadalq_s16(a1, vmull_s8(q_lo, vget_low_s8(r1)));
                a1 = vpadalq_s16(a1, vmull_s8(q_hi, vget_high_s8(r1)));
                a2 = vpadalq_s16(a2, vmull_s8(q_lo, vget_low_s8(r2)));
                a2 = vpadalq_s16(a2, vmull_s8(q_hi, vget_high_s8(r2)));
                a3 = vpadalq_s16(a3, vmull_s8(q_lo, vget_low_s8(r3)));
                a3 = vpadalq_s16(a3, vmull_s8(q_hi, vget_high_s8(r3)));
                col += 16;
            }
            let mut t0 = i64::from(vaddvq_s32(a0));
            let mut t1 = i64::from(vaddvq_s32(a1));
            let mut t2 = i64::from(vaddvq_s32(a2));
            let mut t3 = i64::from(vaddvq_s32(a3));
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
            let mut acc = vdupq_n_s32(0);
            let mut col = 0_usize;
            while col + 16 <= dim {
                let va = unsafe { vld1q_s8(q_ptr.wrapping_add(col)) };
                let vb = unsafe { vld1q_s8(r_ptr.wrapping_add(col)) };
                acc = vpadalq_s16(acc, vmull_s8(vget_low_s8(va), vget_low_s8(vb)));
                acc = vpadalq_s16(acc, vmull_s8(vget_high_s8(va), vget_high_s8(vb)));
                col += 16;
            }
            let mut total = i64::from(vaddvq_s32(acc));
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
