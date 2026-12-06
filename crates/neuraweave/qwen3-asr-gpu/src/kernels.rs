//! The kernels ASR adds to the TTS core's (qwen3_tts_gpu::kernels / gemm): the conv stem's im2col,
//! LayerNorm with bias, the encoder's bidirectional windowed attention (head_dim 64), the decoder's
//! token embedding, a lm_head matvec wider than one dispatch dimension, and the greedy pick over the
//! 151,936-token vocabulary with the decode state on the device.
//!
//! Barriers only in uniform control flow (WGSL's rule, as in the TTS kernels): reductions unroll at
//! comptime, guards depend on the cube position only or sit after the last barrier.

// The reductions write `sh[t] = sh[t] + ...` as the TTS kernels do (the #[cube] expansion of a
// compound assignment on a shared-memory index is not what these kernels were checked with).
#![allow(clippy::assign_op_pattern)]

use cubecl::prelude::*;
use half::f16;
use qwen3_tts_gpu::kernels::{elem, unit_dot};

/// THE DECODE STATE (`st`, u32), on the device so one recorded step replays for every token:
/// st[ST_POS] = the decoder position of the next input, st[ST_COUNT] = tokens chosen,
/// st[ST_DONE] = the decode ended, st[ST_MAX] = the token budget, st[ST_EOS_A/B] = the stop ids.
pub const ST_POS: usize = 0;
pub const ST_COUNT: usize = 1;
pub const ST_DONE: usize = 2;
pub const ST_MAX: usize = 3;
pub const ST_EOS_A: usize = 4;
pub const ST_EOS_B: usize = 5;
pub const ST_LEN: usize = 8;

const NEG: f32 = f32::MIN;

#[cube]
fn sum128(sh: &mut Shared<[f32]>, v: f32) -> f32 {
    let t = UNIT_POS as usize;
    sh[t] = v;
    sync_cube();
    #[unroll]
    for i in 0..7usize {
        let stride = comptime!(64usize >> i);
        if t < stride {
            sh[t] = sh[t] + sh[t + stride];
        }
        sync_cube();
    }
    let r = sh[0];
    sync_cube();
    r
}

#[cube]
fn sum64(sh: &mut Shared<[f32]>, v: f32) -> f32 {
    let t = UNIT_POS as usize;
    sh[t] = v;
    sync_cube();
    #[unroll]
    for i in 0..6usize {
        let stride = comptime!(32usize >> i);
        if t < stride {
            sh[t] = sh[t] + sh[t + stride];
        }
        sync_cube();
    }
    let r = sh[0];
    sync_cube();
    r
}

#[cube]
fn max64(sh: &mut Shared<[f32]>, v: f32) -> f32 {
    let t = UNIT_POS as usize;
    sh[t] = v;
    sync_cube();
    #[unroll]
    for i in 0..6usize {
        let stride = comptime!(32usize >> i);
        if t < stride {
            sh[t] = f32::max(sh[t], sh[t + stride]);
        }
        sync_cube();
    }
    let r = sh[0];
    sync_cube();
    r
}

/// Argmax over 128 units: the smallest index on ties (torch.argmax).
#[cube]
fn argmax128(shv: &mut Shared<[f32]>, shi: &mut Shared<[u32]>, v: f32, idx: u32) -> u32 {
    let t = UNIT_POS as usize;
    shv[t] = v;
    shi[t] = idx;
    sync_cube();
    #[unroll]
    for i in 0..7usize {
        let stride = comptime!(64usize >> i);
        if t < stride {
            let ov = shv[t + stride];
            let oi = shi[t + stride];
            let mv = shv[t];
            let mi = shi[t];
            if ov > mv || (ov == mv && oi < mi) {
                shv[t] = ov;
                shi[t] = oi;
            }
        }
        sync_cube();
    }
    let r = shi[0];
    sync_cube();
    r
}

/// The conv stem's patches: x is one chunk, time-major [t_in][f_in][ci]; col row (to, fo) holds the
/// 3 x 3 neighbourhood at stride 2, padding 1, ordered [kt][kf][ci] (zeros outside the chunk).
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn im2col_s2(
    x: &[f32],
    col: &mut [f32],
    ci: u32,
    t_in: u32,
    f_in: u32,
    t_out: u32,
    f_out: u32,
    x_off: u32,
    stride: u32,
) {
    let ci = ci as usize;
    let k = 9 * ci;
    let total = t_out as usize * f_out as usize * k;
    let mut i = ABSOLUTE_POS;
    while i < total {
        let row = i / k;
        let r = i % k;
        let to = row / f_out as usize;
        let fo = row % f_out as usize;
        let kt = r / (3 * ci);
        let kf = (r / ci) % 3;
        let c = r % ci;
        let ti = (2 * to + kt) as i32 - 1;
        let fi = (2 * fo + kf) as i32 - 1;
        let mut v = 0.0f32;
        if ti >= 0 && ti < t_in as i32 && fi >= 0 && fi < f_in as i32 {
            v = x[x_off as usize + (ti as usize * f_in as usize + fi as usize) * ci + c];
        }
        col[i] = v;
        i += stride as usize;
    }
}

/// LayerNorm of each row (one cube per row, 128 units): (x - mean) / sqrt(var + eps) * g + b.
#[cube(launch_unchecked)]
pub fn layer_norm_rows(x: &[f32], g: &[f32], b: &[f32], out: &mut [f32], dim: u32, eps: f32) {
    let m = CUBE_POS_X as usize;
    let t = UNIT_POS as usize;
    let dim = dim as usize;
    let mut sh = Shared::<[f32]>::new_slice(128usize);
    let mut s = 0.0f32;
    let mut i = t;
    while i < dim {
        s += x[m * dim + i];
        i += 128;
    }
    let mean = sum128(&mut sh, s) / dim as f32;
    let mut sq = 0.0f32;
    let mut j = t;
    while j < dim {
        let d = x[m * dim + j] - mean;
        sq += d * d;
        j += 128;
    }
    let var = sum128(&mut sh, sq) / dim as f32;
    let inv = f32::inverse_sqrt(var + eps);
    let mut k = t;
    while k < dim {
        out[m * dim + k] = (x[m * dim + k] - mean) * inv * g[k] + b[k];
        k += 128;
    }
}

/// The encoder's attention: row r sees every row of its window [w0, min(w0 + window, rows)),
/// w0 = (r / window) * window, both directions. One cube per (head, row), 64 units = head_dim.
/// qkv row layout [q (H*64) | k (H*64) | v (H*64)]; out [row][H*64]. window <= 128.
#[cube(launch_unchecked)]
pub fn window_attention_bidir(qkv: &[f32], out: &mut [f32], heads: u32, rows: u32, window: u32) {
    let h = CUBE_POS_X as usize;
    let r = CUBE_POS_Y as usize;
    let u = UNIT_POS as usize;
    let heads = heads as usize;
    let width = 3 * heads * 64;
    let w = window as usize;
    let w0 = (r / w) * w;
    let w1 = select(w0 + w < rows as usize, w0 + w, rows as usize);
    let keys = w1 - w0;
    let mut qs = Shared::<[f32]>::new_slice(64usize);
    let mut scores = Shared::<[f32]>::new_slice(128usize);
    let mut sh = Shared::<[f32]>::new_slice(64usize);
    qs[u] = qkv[r * width + h * 64 + u];
    sync_cube();
    let mut local_max = NEG.runtime();
    let mut j = u;
    while j < keys {
        let row = (w0 + j) * width + (heads + h) * 64;
        let mut s = 0.0f32;
        for e in 0..64usize {
            s += qs[e] * qkv[row + e];
        }
        s *= 0.125;
        scores[j] = s;
        local_max = f32::max(local_max, s);
        j += 64;
    }
    let mx = max64(&mut sh, local_max);
    let mut local_sum = 0.0f32;
    let mut j2 = u;
    while j2 < keys {
        let p = f32::exp(scores[j2] - mx);
        scores[j2] = p;
        local_sum += p;
        j2 += 64;
    }
    let total = sum64(&mut sh, local_sum);
    let mut acc = 0.0f32;
    for k in 0..keys {
        acc += scores[k] * qkv[(w0 + k) * width + (2 * heads + h) * 64 + u];
    }
    out[(r * heads + h) * 64 + u] = acc / total;
}

/// out[n] = rmsnorm(x) . w[n] for n < n_out over a 2-D grid (n = CUBE_POS_Y * CUBE_COUNT_X +
/// CUBE_POS_X): the lm_head's 151,936 outputs pass one dispatch dimension's 65,535 cubes.
/// x is ONE row; `kv` = K / vector size.
#[cube(launch_unchecked)]
pub fn matvec_norm_wide<N: Size>(
    x: &[Vector<f32, N>],
    w: &[Vector<f16, N>],
    g: &[Vector<f32, N>],
    out: &mut [f32],
    kv: u32,
    n_out: u32,
    eps: f32,
) {
    let n_raw = CUBE_POS_Y as usize * CUBE_COUNT_X as usize + CUBE_POS_X as usize;
    let n = select(n_raw < n_out as usize, n_raw, n_out as usize - 1);
    let t = UNIT_POS as usize;
    let kv = kv as usize;
    let mut sh = Shared::<[f32]>::new_slice(128usize);
    let wrow = n * kv;
    let mut acc = 0.0f32;
    let mut ss = 0.0f32;
    let mut i = t;
    while i < kv {
        let xv = x[i];
        acc += (xv * g[i]).dot(Vector::<f32, N>::cast_from(w[wrow + i]));
        ss += xv.dot(xv);
        i += 128;
    }
    let total = sum128(&mut sh, acc);
    let sumsq = sum128(&mut sh, ss);
    let k = (kv * N::value()) as f32;
    if t == 0 && n_raw < n_out as usize {
        out[n] = total * f32::inverse_sqrt(sumsq / k + eps);
    }
}

/// `matvec_norm_wide` over a table in any format (qwen3_tts_gpu::quant: f16, q8_0, q4k), each unit
/// taking 8 consecutive weights at a time (the TTS core's `unit_dot`). `k` = K.
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn matvec_norm_wide_q(
    x: &[f32],
    wf: &[f16],
    qs: &[u32],
    sm: &[u32],
    qd: &[f16],
    g: &[f32],
    out: &mut [f32],
    k: u32,
    n_out: u32,
    eps: f32,
    #[comptime] fmt: u32,
) {
    let n_raw = CUBE_POS_Y as usize * CUBE_COUNT_X as usize + CUBE_POS_X as usize;
    let n = select(n_raw < n_out as usize, n_raw, n_out as usize - 1);
    let t = UNIT_POS as usize;
    let k = k as usize;
    let units = k / 8;
    let base = n * k;
    let mut sh = Shared::<[f32]>::new_slice(128usize);
    let mut acc = 0.0f32;
    let mut ss = 0.0f32;
    let mut i = t;
    while i < units {
        let xo = i * 8;
        acc += unit_dot(x, g, xo, xo, wf, qs, sm, qd, base + xo, fmt, true);
        #[unroll]
        for j in 0..8usize {
            let v = x[xo + j];
            ss += v * v;
        }
        i += 128;
    }
    let total = sum128(&mut sh, acc);
    let sumsq = sum128(&mut sh, ss);
    if t == 0 && n_raw < n_out as usize {
        out[n] = total * f32::inverse_sqrt(sumsq / k as f32 + eps);
    }
}

/// `embed_last` over a table in any format.
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn embed_last_q(
    wf: &[f16],
    qs: &[u32],
    sm: &[u32],
    qd: &[f16],
    tokens: &[u32],
    st: &[u32],
    x: &mut [f32],
    hidden: u32,
    #[comptime] fmt: u32,
) {
    let d = ABSOLUTE_POS;
    if d < hidden as usize {
        let tok = tokens[(st[ST_COUNT] - 1) as usize] as usize;
        x[d] = elem(wf, qs, sm, qd, tok * hidden as usize + d, fmt);
    }
}

/// Values each unit of `argmax_partial` reads.
pub const ARG_PER_UNIT: usize = 8;
pub const ARG_SPAN: usize = 128 * ARG_PER_UNIT;

/// Stage 1 of the greedy pick: cube c writes the max and its index over logits[c*SPAN, (c+1)*SPAN).
#[cube(launch_unchecked)]
pub fn argmax_partial(logits: &[f32], pv: &mut [f32], pi: &mut [u32], vocab: u32) {
    let c = CUBE_POS_X as usize;
    let t = UNIT_POS as usize;
    let mut shv = Shared::<[f32]>::new_slice(128usize);
    let mut shi = Shared::<[u32]>::new_slice(128usize);
    let mut best = NEG.runtime();
    let mut best_i = 0u32.runtime();
    #[unroll]
    for r in 0..ARG_PER_UNIT {
        let i = c * ARG_SPAN + r * 128 + t;
        if i < vocab as usize {
            let v = logits[i];
            if v > best {
                best = v;
                best_i = i as u32;
            }
        }
    }
    let arg = argmax128(&mut shv, &mut shi, best, best_i);
    let mx = shv[0];
    if t == 0 {
        pv[c] = mx;
        pi[c] = arg;
    }
}

/// Stage 2: the winner over the partials (smallest index on ties) becomes tokens[count]; the state
/// advances (count + 1, pos + 1) and the decode ends on a stop id or at the budget. Nothing changes
/// once st[DONE] is set, so a replay past the end is harmless.
#[cube(launch_unchecked)]
pub fn argmax_commit(pv: &[f32], pi: &[u32], tokens: &mut [u32], st: &mut [u32], parts: u32) {
    let t = UNIT_POS as usize;
    let mut shv = Shared::<[f32]>::new_slice(128usize);
    let mut shi = Shared::<[u32]>::new_slice(128usize);
    let mut best = NEG.runtime();
    let mut best_i = u32::MAX.runtime();
    let mut j = t;
    while j < parts as usize {
        let v = pv[j];
        let i = pi[j];
        if v > best || (v == best && i < best_i) {
            best = v;
            best_i = i;
        }
        j += 128;
    }
    let token = argmax128(&mut shv, &mut shi, best, best_i);
    if t == 0 && st[ST_DONE] == 0 {
        let n = st[ST_COUNT];
        tokens[n as usize] = token;
        st[ST_COUNT] = n + 1;
        st[ST_POS] += 1;
        if token == st[ST_EOS_A] || token == st[ST_EOS_B] || n + 1 >= st[ST_MAX] {
            st[ST_DONE] = 1;
        }
    }
}

/// The decoder's next input: x = table[tokens[count - 1]] (f16 rows, `hidden` wide), one unit per value.
#[cube(launch_unchecked)]
pub fn embed_last(table: &[f16], tokens: &[u32], st: &[u32], x: &mut [f32], hidden: u32) {
    let d = ABSOLUTE_POS;
    if d < hidden as usize {
        let tok = tokens[(st[ST_COUNT] - 1) as usize] as usize;
        x[d] = f32::cast_from(table[tok * hidden as usize + d]);
    }
}

/// A new decode at position `pos` (0: the prefill runs at 0.., then the host sets pos = L - 1 so the
/// prefill's pick, committed like every other, leaves pos = L and count = 1).
#[cube(launch_unchecked)]
pub fn init_state(st: &mut [u32], pos: u32, max: u32, eos_a: u32, eos_b: u32) {
    if UNIT_POS == 0 {
        st[ST_POS] = pos;
        st[ST_COUNT] = 0;
        st[ST_DONE] = 0;
        st[ST_MAX] = max;
        st[ST_EOS_A] = eos_a;
        st[ST_EOS_B] = eos_b;
    }
}
