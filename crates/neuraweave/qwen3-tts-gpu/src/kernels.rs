//! The probe's kernels, CubeCL (`#[cube]`), compiled per backend at first launch.
//!
//! Precision: weights f16 (the checkpoint's bf16 is exact in f16 for every value in f16's normal
//! range), activations, KV cache and every accumulator f32. Barriers are only in uniform control
//! flow (WGSL's uniformity rule): reductions unroll at comptime and no barrier sits under a guard.
//!
//! THE STATE BUFFER (`st`, u32): everything that changes from one frame to the next lives on the
//! device, so one recorded frame replays for every frame (a launch's scalars are baked at capture).
//! st[ST_POS] = the talker position of the next step, st[ST_FRAME] = the frame the predictor fills
//! next (= complete frames), st[ST_DONE] = the utterance ended, st[ST_MAX] = the frame cap,
//! st[ST_SEED] = the draw seed, st[ST_EOS] = codebook 0 picked end-of-speech.

use cubecl::prelude::*;
use half::f16;

use crate::gemm::q_elem;
use crate::quant::{FMT_F16, FMT_Q8};

pub const ST_POS: usize = 0;
pub const ST_FRAME: usize = 1;
pub const ST_DONE: usize = 2;
pub const ST_MAX: usize = 3;
pub const ST_SEED: usize = 4;
pub const ST_EOS: usize = 5;
/// THE TEXT TRACK's length (dual-track streaming, qwen_tts modeling_qwen3_tts.py:1689-1692): the decode input after frame f
/// adds row min(f, st[ST_TRAIL]) of the trail buffer, whose rows are the text still to be read (one token a frame, then
/// tts_eos) and, at row st[ST_TRAIL], text_pad. 0 (one pad row) = the text all in the prefill, as before.
pub const ST_TRAIL: usize = 6;
pub const ST_LEN: usize = 8;

/// Sets the state for a new utterance (pos 0 for the prefill), outside any graph.
#[cube(launch_unchecked)]
pub fn init_state(st: &mut [u32], max_frames: u32, seed: u32) {
    if UNIT_POS == 0 {
        st[ST_POS] = 0;
        st[ST_FRAME] = 0;
        st[ST_DONE] = 0;
        st[ST_MAX] = max_frames;
        st[ST_SEED] = seed;
        st[ST_EOS] = 0;
        st[ST_TRAIL] = 0;
    }
}

/// st[ST_TRAIL] = rows (the text track's length), outside any graph.
#[cube(launch_unchecked)]
pub fn set_trail(st: &mut [u32], rows: u32) {
    if UNIT_POS == 0 {
        st[ST_TRAIL] = rows;
    }
}

/// st[ST_POS] = pos (after the prefill), outside any graph.
#[cube(launch_unchecked)]
pub fn set_pos(st: &mut [u32], pos: u32) {
    if UNIT_POS == 0 {
        st[ST_POS] = pos;
    }
}

/// The last launch of a frame: the frame is complete, the next talker step is one further on; the
/// utterance ends after this frame when codebook 0 just picked end-of-speech or the cap is reached.
/// A replay after the end changes nothing here (and so nothing a reader of st/codes sees).
#[cube(launch_unchecked)]
pub fn advance(st: &mut [u32]) {
    if UNIT_POS == 0 && st[ST_DONE] == 0 {
        let f = st[ST_FRAME] + 1;
        st[ST_FRAME] = f;
        st[ST_POS] += 1;
        if st[ST_EOS] != 0 || f >= st[ST_MAX] {
            st[ST_DONE] = 1;
        }
    }
}

/// -inf stand-in: cubecl 0.11.4's WGSL backend prints an infinite literal as `-Inf`, which naga
/// rejects (probe finding), so masked logits use the lowest finite f32 instead.
const NEG: f32 = f32::MIN;

/// Threads of every reduction cube.
pub const BLOCK: usize = 128;
/// Halving steps of a BLOCK-wide tree reduction.
const LOG_BLOCK: usize = 7;

/// Sum of `v` over the cube (BLOCK units). Every unit gets the total.
#[cube]
fn block_sum(sh: &mut Shared<[f32]>, v: f32) -> f32 {
    let t = UNIT_POS as usize;
    sh[t] = v;
    sync_cube();
    #[unroll]
    for i in 0..LOG_BLOCK {
        let stride = comptime!(BLOCK >> (i + 1));
        if t < stride {
            sh[t] = sh[t] + sh[t + stride];
        }
        sync_cube();
    }
    let r = sh[0];
    sync_cube();
    r
}

/// Max of `v` over the cube.
#[cube]
fn block_max(sh: &mut Shared<[f32]>, v: f32) -> f32 {
    let t = UNIT_POS as usize;
    sh[t] = v;
    sync_cube();
    #[unroll]
    for i in 0..LOG_BLOCK {
        let stride = comptime!(BLOCK >> (i + 1));
        if t < stride {
            sh[t] = f32::max(sh[t], sh[t + stride]);
        }
        sync_cube();
    }
    let r = sh[0];
    sync_cube();
    r
}

/// Argmax over the cube: (value, index), the smallest index on ties (torch.argmax).
#[cube]
fn block_argmax(shv: &mut Shared<[f32]>, shi: &mut Shared<[u32]>, v: f32, idx: u32) -> u32 {
    let t = UNIT_POS as usize;
    shv[t] = v;
    shi[t] = idx;
    sync_cube();
    #[unroll]
    for i in 0..LOG_BLOCK {
        let stride = comptime!(BLOCK >> (i + 1));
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

/// out[m, n] (+)= sum_k xn[m, k] * w[n, k] for every row m; xn = rmsnorm(x) * g when `norm`.
/// One cube per output n (CUBE_POS_X), BLOCK units over k. `kv` = K / vector size.
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn matvec<N: Size>(
    x: &[Vector<f32, N>],
    w: &[Vector<f16, N>],
    g: &[Vector<f32, N>],
    out: &mut [f32],
    kv: u32,
    n_out: u32,
    rows: u32,
    w_off: u32,
    eps: f32,
    #[comptime] norm: bool,
    #[comptime] accumulate: bool,
) {
    let n = CUBE_POS_X as usize;
    let t = UNIT_POS as usize;
    let kv = kv as usize;
    let mut sh = Shared::<[f32]>::new_slice(BLOCK);
    let wrow = w_off as usize + n * kv;
    for m in 0..rows as usize {
        let mut acc = 0.0f32;
        let mut ss = 0.0f32;
        let mut i = t;
        while i < kv {
            let xv = x[m * kv + i];
            let wv = Vector::<f32, N>::cast_from(w[wrow + i]);
            if comptime!(norm) {
                acc += (xv * g[i]).dot(wv);
                ss += xv.dot(xv);
            } else {
                acc += xv.dot(wv);
            }
            i += BLOCK;
        }
        let mut total = block_sum(&mut sh, acc);
        if comptime!(norm) {
            let sumsq = block_sum(&mut sh, ss);
            let k = (kv * N::value()) as f32;
            total *= f32::inverse_sqrt(sumsq / k + eps);
        }
        if t == 0 {
            let o = m * n_out as usize + n;
            if comptime!(accumulate) {
                out[o] += total;
            } else {
                out[o] = total;
            }
        }
    }
}

/// act[m, n] = silu(gate . xn) * (up . xn), xn = rmsnorm(x) * g: the MLP's first half, fused.
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn matvec_swiglu<N: Size>(
    x: &[Vector<f32, N>],
    wg: &[Vector<f16, N>],
    wu: &[Vector<f16, N>],
    g: &[Vector<f32, N>],
    out: &mut [f32],
    kv: u32,
    n_out: u32,
    rows: u32,
    eps: f32,
) {
    let n = CUBE_POS_X as usize;
    let t = UNIT_POS as usize;
    let kv = kv as usize;
    let mut sh = Shared::<[f32]>::new_slice(BLOCK);
    let wrow = n * kv;
    for m in 0..rows as usize {
        let mut ag = 0.0f32;
        let mut au = 0.0f32;
        let mut ss = 0.0f32;
        let mut i = t;
        while i < kv {
            let xv = x[m * kv + i];
            let xg = xv * g[i];
            ag += xg.dot(Vector::<f32, N>::cast_from(wg[wrow + i]));
            au += xg.dot(Vector::<f32, N>::cast_from(wu[wrow + i]));
            ss += xv.dot(xv);
            i += BLOCK;
        }
        let tg = block_sum(&mut sh, ag);
        let tu = block_sum(&mut sh, au);
        let sumsq = block_sum(&mut sh, ss);
        let k = (kv * N::value()) as f32;
        let r = f32::inverse_sqrt(sumsq / k + eps);
        let gate = tg * r;
        let up = tu * r;
        if t == 0 {
            let silu = gate / (1.0 + f32::exp(-gate));
            out[m * n_out as usize + n] = silu * up;
        }
    }
}

/// Plain RMSNorm of each row: out[m] = x[m] * rsqrt(mean(x^2) + eps) * g. One cube per row.
#[cube(launch_unchecked)]
pub fn rmsnorm(x: &[f32], g: &[f32], out: &mut [f32], dim: u32, eps: f32) {
    let m = CUBE_POS_X as usize;
    let t = UNIT_POS as usize;
    let dim = dim as usize;
    let mut sh = Shared::<[f32]>::new_slice(BLOCK);
    let mut ss = 0.0f32;
    let mut i = t;
    while i < dim {
        let v = x[m * dim + i];
        ss += v * v;
        i += BLOCK;
    }
    let sumsq = block_sum(&mut sh, ss);
    let r = f32::inverse_sqrt(sumsq / dim as f32 + eps);
    let mut j = t;
    while j < dim {
        out[m * dim + j] = x[m * dim + j] * r * g[j];
        j += BLOCK;
    }
}

/// Per-head q/k RMSNorm + rotate-half RoPE, and the KV cache write. Cube (head, row): heads
/// 0..H are q heads (written to `q`), H..H+KV are k heads (normed, roped, written to the k cache)
/// whose cube also copies that head's v into the v cache. BLOCK = head_dim = 128 units.
/// qkv row layout: [q (H*128) | k (KV*128) | v (KV*128)]. Cache layout [kv_head][max_pos][128].
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn qk_norm_rope(
    qkv: &[f32],
    qn: &[f32],
    kn: &[f32],
    cos: &[f32],
    sin: &[f32],
    q: &mut [f32],
    kc: &mut [f32],
    vc: &mut [f32],
    st: &[u32],
    heads: u32,
    kv_heads: u32,
    pos0: u32,
    max_pos: u32,
    eps: f32,
    #[comptime] dynamic: bool,
) {
    let h = CUBE_POS_X as usize;
    let m = CUBE_POS_Y as usize;
    let d = UNIT_POS as usize;
    let heads = heads as usize;
    let kv_heads = kv_heads as usize;
    let width = (heads + 2 * kv_heads) * BLOCK;
    let mut pos = pos0 as usize + m;
    if comptime!(dynamic) {
        pos += st[ST_POS] as usize;
    }
    let mut sh = Shared::<[f32]>::new_slice(BLOCK);
    let mut rot = Shared::<[f32]>::new_slice(BLOCK);
    let is_q = h < heads;
    let src = m * width + h * BLOCK + d;
    let v = qkv[src];
    let sumsq = block_sum(&mut sh, v * v);
    let r = f32::inverse_sqrt(sumsq / BLOCK as f32 + eps);
    let wn = select(is_q, qn[d], kn[d]);
    let xn = v * r * wn;
    rot[d] = xn;
    sync_cube();
    let half = BLOCK / 2;
    let fi = d % half;
    let c = cos[pos * half + fi];
    let s = sin[pos * half + fi];
    let partner = rot[(d + half) % BLOCK];
    let out = select(d < half, xn * c - partner * s, xn * c + partner * s);
    if is_q {
        q[(m * heads + h) * BLOCK + d] = out;
    } else {
        let kh = h - heads;
        let at = (kh * max_pos as usize + pos) * BLOCK + d;
        kc[at] = out;
        vc[at] = qkv[m * width + (heads + kv_heads + kh) * BLOCK + d];
    }
}

/// Causal GQA attention for rows m (positions pos0 + m), one cube per (q head, row), BLOCK = 128
/// units = head_dim. Scores live in shared memory, so a row sees at most MAX_KEYS keys.
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn attention(
    q: &[f32],
    kc: &[f32],
    vc: &[f32],
    out: &mut [f32],
    st: &[u32],
    heads: u32,
    kv_heads: u32,
    pos0: u32,
    max_pos: u32,
    #[comptime] max_keys: usize,
    #[comptime] dynamic: bool,
) {
    let h = CUBE_POS_X as usize;
    let m = CUBE_POS_Y as usize;
    let t = UNIT_POS as usize;
    let heads = heads as usize;
    let rep = heads / kv_heads as usize;
    let kh = h / rep;
    let mut keys = pos0 as usize + m + 1;
    if comptime!(dynamic) {
        keys += st[ST_POS] as usize;
    }
    let mut qs = Shared::<[f32]>::new_slice(BLOCK);
    let mut scores = Shared::<[f32]>::new_slice(max_keys);
    let mut sh = Shared::<[f32]>::new_slice(BLOCK);
    qs[t] = q[(m * heads + h) * BLOCK + t];
    sync_cube();
    let scale = f32::inverse_sqrt(BLOCK as f32);
    let base = kh * max_pos as usize * BLOCK;
    let mut local_max = NEG.runtime();
    let mut j = t;
    while j < keys {
        let row = base + j * BLOCK;
        let mut s = 0.0f32;
        for e in 0..BLOCK {
            s += qs[e] * kc[row + e];
        }
        s *= scale;
        scores[j] = s;
        local_max = f32::max(local_max, s);
        j += BLOCK;
    }
    let mx = block_max(&mut sh, local_max);
    let mut local_sum = 0.0f32;
    let mut j2 = t;
    while j2 < keys {
        let p = f32::exp(scores[j2] - mx);
        scores[j2] = p;
        local_sum += p;
        j2 += BLOCK;
    }
    let total = block_sum(&mut sh, local_sum);
    let mut acc = 0.0f32;
    for k in 0..keys {
        acc += scores[k] * vc[base + k * BLOCK + t];
    }
    out[(m * heads + h) * BLOCK + t] = acc / total;
}

/// THE ATTENTION PROBE (analysis; the one-take probe's alignment question): for the decode row of one layer, per q head
/// (one cube each), the softmax over the keys the attention just used, reduced to its expected key position and its
/// argmax, written to log[((frame * layers + layer) * heads + h) * 2 + {0, 1}].
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn attention_probe(
    q: &[f32],
    kc: &[f32],
    log: &mut [f32],
    st: &[u32],
    heads: u32,
    kv_heads: u32,
    max_pos: u32,
    layer: u32,
    layers: u32,
    #[comptime] max_keys: usize,
) {
    let h = CUBE_POS_X as usize;
    let t = UNIT_POS as usize;
    let heads = heads as usize;
    let rep = heads / kv_heads as usize;
    let kh = h / rep;
    let keys = st[ST_POS] as usize + 1;
    let mut qs = Shared::<[f32]>::new_slice(BLOCK);
    let mut scores = Shared::<[f32]>::new_slice(max_keys);
    let mut sh = Shared::<[f32]>::new_slice(BLOCK);
    qs[t] = q[h * BLOCK + t];
    sync_cube();
    let scale = f32::inverse_sqrt(BLOCK as f32);
    let base = kh * max_pos as usize * BLOCK;
    let mut local_max = NEG.runtime();
    let mut j = t;
    while j < keys {
        let row = base + j * BLOCK;
        let mut s = 0.0f32;
        for e in 0..BLOCK {
            s += qs[e] * kc[row + e];
        }
        s *= scale;
        scores[j] = s;
        local_max = f32::max(local_max, s);
        j += BLOCK;
    }
    let mx = block_max(&mut sh, local_max);
    let mut local_sum = 0.0f32;
    let mut local_pos = 0.0f32;
    let mut arg = 0.0f32;
    let mut j2 = t;
    while j2 < keys {
        let s = scores[j2];
        let p = f32::exp(s - mx);
        local_sum += p;
        local_pos += p * j2 as f32;
        if s == mx {
            arg = j2 as f32;
        }
        j2 += BLOCK;
    }
    let total = block_sum(&mut sh, local_sum);
    let pos = block_sum(&mut sh, local_pos);
    let am = block_max(&mut sh, arg);
    if t == 0 {
        let at = ((st[ST_FRAME] as usize * layers as usize + layer as usize) * heads + h) * 2;
        log[at] = pos / total;
        log[at + 1] = am;
    }
}

/// THE ALIGNMENT READOUT (dual-track reads; the one-take probe found it): the key position the decode row's q head `head`
/// attends to most, written to align[st[ST_FRAME]] (one cube). On the talker's layer 6, head 0 that position walks the
/// text track in step with the speech (talker.rs ALIGN_LAYER / ALIGN_HEAD).
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn attention_argmax(
    q: &[f32],
    kc: &[f32],
    align: &mut [u32],
    st: &[u32],
    head: u32,
    rep: u32,
    max_pos: u32,
    #[comptime] max_keys: usize,
) {
    let t = UNIT_POS as usize;
    let h = head as usize;
    let kh = h / rep as usize;
    let keys = st[ST_POS] as usize + 1;
    let mut qs = Shared::<[f32]>::new_slice(BLOCK);
    let mut scores = Shared::<[f32]>::new_slice(max_keys);
    let mut sh = Shared::<[f32]>::new_slice(BLOCK);
    qs[t] = q[h * BLOCK + t];
    sync_cube();
    let base = kh * max_pos as usize * BLOCK;
    let mut local_max = NEG.runtime();
    let mut j = t;
    while j < keys {
        let row = base + j * BLOCK;
        let mut s = 0.0f32;
        for e in 0..BLOCK {
            s += qs[e] * kc[row + e];
        }
        scores[j] = s;
        local_max = f32::max(local_max, s);
        j += BLOCK;
    }
    let mx = block_max(&mut sh, local_max);
    let mut arg = 0.0f32;
    let mut j2 = t;
    while j2 < keys {
        if scores[j2] == mx {
            arg = j2 as f32;
        }
        j2 += BLOCK;
    }
    let am = block_max(&mut sh, arg);
    if t == 0 && st[ST_DONE] == 0 {
        align[st[ST_FRAME] as usize] = am as u32;
    }
}

/// Picks a token from `logits` (one cube): codebook-0 rules when `talker` (repetition penalty
/// over `seen`, the control tail suppressed but EOS, EOS refused before `min_tokens` picks), then
/// greedy argmax or top-k + temperature with an on-device counter-based draw. Writes the token to
/// codes[slot] and, for the talker, marks seen[token].
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn select_token(
    logits: &[f32],
    seen: &mut [u32],
    codes: &mut [u32],
    st: &mut [u32],
    forced: &[u32],
    vocab: u32,
    frame_add: u32,
    slot_add: u32,
    penalty: f32,
    eos: u32,
    suppress_from: u32,
    min_tokens: u32,
    temperature: f32,
    top_k: u32,
    #[comptime] talker: bool,
    #[comptime] sample: bool,
    #[comptime] force: bool,
) {
    let t = UNIT_POS as usize;
    let vocab = vocab as usize;
    // The frame this pick belongs to, the codes slot and the draw counter come from the state.
    let picks = st[ST_FRAME] + frame_add;
    let slot = picks * 16 + slot_add;
    let seed = st[ST_SEED];
    let mut shv = Shared::<[f32]>::new_slice(BLOCK);
    let mut shi = Shared::<[u32]>::new_slice(BLOCK);
    let mut shf = Shared::<[f32]>::new_slice(BLOCK);
    // Each unit holds its strided values in registers (vocab <= PER_UNIT * BLOCK).
    let mut vals = Array::<f32>::new(PER_UNIT);
    let mut best = NEG.runtime();
    let mut best_i = 0u32.runtime();
    #[unroll]
    for r in 0..PER_UNIT {
        let i = t + r * BLOCK;
        let mut l = NEG.runtime();
        if i < vocab {
            l = logits[i];
            if comptime!(talker) {
                if seen[i] != 0 {
                    l = select(l < 0.0, l * penalty, l / penalty);
                }
                let iu = i as u32;
                if iu >= suppress_from && iu != eos {
                    l = NEG;
                }
                if iu == eos && picks < min_tokens {
                    l = NEG;
                }
            }
        }
        vals[r] = l;
        if l > best {
            best = l;
            best_i = i as u32;
        }
    }
    let arg = block_argmax(&mut shv, &mut shi, best, best_i);
    let mut token = arg;
    if comptime!(sample) {
        // Threshold = the top_k-th largest value: bisect over the order-preserving u32 image of
        // the floats (32 steps, exact), counting values >= the candidate.
        let mut lo = 0u32.runtime();
        let mut hi = u32::MAX.runtime();
        for _ in 0..32u32 {
            let mid = lo + (hi - lo) / 2 + (hi - lo) % 2;
            let mut cnt = 0.0f32;
            #[unroll]
            for r in 0..PER_UNIT {
                if order_key(vals[r]) >= mid {
                    cnt += 1.0;
                }
            }
            let total = block_sum(&mut shf, cnt);
            if total >= top_k as f32 {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        // Mass of each unit's candidates, then an exclusive scan to place the draw.
        let mx = logits_max(&mut shf, best);
        let mut mass = 0.0f32;
        #[unroll]
        for r in 0..PER_UNIT {
            if order_key(vals[r]) >= lo {
                mass += f32::exp((vals[r] - mx) / temperature);
            }
        }
        let total = block_sum(&mut shf, mass);
        shf[t] = mass;
        sync_cube();
        // Hillis-Steele inclusive scan.
        #[unroll]
        for i in 0..LOG_BLOCK {
            let stride = comptime!(1usize << i);
            let mut add = 0.0f32;
            if t >= stride {
                add = shf[t - stride];
            }
            sync_cube();
            shf[t] += add;
            sync_cube();
        }
        let inclusive = shf[t];
        let exclusive = inclusive - mass;
        let u = uniform(seed, slot) * total;
        if u >= exclusive && u < inclusive {
            let mut run = exclusive;
            let mut chosen = 0u32.runtime();
            let mut found = false.runtime();
            #[unroll]
            for r in 0..PER_UNIT {
                if !found && order_key(vals[r]) >= lo {
                    run += f32::exp((vals[r] - mx) / temperature);
                    chosen = (t + r * BLOCK) as u32;
                    if u < run {
                        found = true;
                    }
                }
            }
            shi[0] = chosen;
        }
        sync_cube();
        token = shi[0];
    }
    if comptime!(force) {
        token = forced[slot as usize];
    }
    if t == 0 {
        codes[slot as usize] = token;
        if comptime!(talker) {
            seen[token as usize] = 1;
            if token == eos {
                st[ST_EOS] = 1;
            }
        }
    }
}

/// Strided values per unit in `select_token`: vocab 3072 = 24 * 128.
pub const PER_UNIT: usize = 24;

#[cube]
fn logits_max(sh: &mut Shared<[f32]>, v: f32) -> f32 {
    block_max(sh, v)
}

/// Order-preserving map of an f32 to u32 (negatives flipped, positives offset): a >= b iff
/// key(a) >= key(b). -inf maps to the bottom.
#[cube]
fn order_key(v: f32) -> u32 {
    let b = u32::reinterpret(v);
    select((b >> 31) == 1, !b, b | 0x8000_0000u32)
}

/// A uniform draw in [0, 1) from (seed, counter): PCG-style hash, no state.
#[cube]
fn uniform(seed: u32, counter: u32) -> f32 {
    let mut x = seed * 747796405u32 + counter * 2891336453u32 + 1u32;
    x = ((x >> ((x >> 28) + 4)) ^ x) * 277803737u32;
    x = (x >> 22) ^ x;
    (x >> 8) as f32 / 16777216.0
}

/// The talker's next input: codec_emb[c0] + pred_emb[g-1][c_g] (g = 1..15) + the text track's row for this frame
/// (`trail` row min(frame, st[ST_TRAIL]): a text token still to be read, else text_pad). 1024 units over 8 cubes.
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn talker_next_input(
    codec_emb: &[f16],
    cq: &[u32],
    csm: &[u32],
    cd: &[f16],
    pred_emb: &[f16],
    pq: &[u32],
    psm: &[u32],
    pd: &[f16],
    track: &[f32],
    codes: &[u32],
    out: &mut [f32],
    st: &[u32],
    hidden: u32,
    pred_vocab: u32,
    groups: u32,
    #[comptime] cfmt: u32,
    #[comptime] pfmt: u32,
) {
    let d = ABSOLUTE_POS;
    let hidden = hidden as usize;
    let frame = st[ST_FRAME];
    let trail = st[ST_TRAIL];
    let row = select(frame < trail, frame, trail) as usize;
    let f = frame as usize * (groups as usize + 1);
    let c0 = codes[f] as usize;
    let mut acc = track[row * hidden + d] + elem(codec_emb, cq, csm, cd, c0 * hidden + d, cfmt);
    for g in 0..groups as usize {
        let c = codes[f + 1 + g] as usize;
        acc += elem(
            pred_emb,
            pq,
            psm,
            pd,
            (g * pred_vocab as usize + c) * hidden + d,
            pfmt,
        );
    }
    out[d] = acc;
}

/// The predictor's first input: [h, codec_emb[c0]] (2 rows).
#[cube(launch_unchecked)]
pub fn predictor_first_input(
    h: &[f32],
    codec_emb: &[f16],
    cq: &[u32],
    csm: &[u32],
    cd: &[f16],
    codes: &[u32],
    out: &mut [f32],
    st: &[u32],
    hidden: u32,
    groups: u32,
    #[comptime] cfmt: u32,
) {
    let d = ABSOLUTE_POS;
    let hidden = hidden as usize;
    let c0 = codes[st[ST_FRAME] as usize * (groups as usize + 1)] as usize;
    out[d] = h[d];
    out[hidden + d] = elem(codec_emb, cq, csm, cd, c0 * hidden + d, cfmt);
}

/// The predictor's input after group g: pred_emb[g-1][c_g] (1 row).
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn predictor_embed(
    pred_emb: &[f16],
    pq: &[u32],
    psm: &[u32],
    pd: &[f16],
    codes: &[u32],
    out: &mut [f32],
    st: &[u32],
    group: u32,
    hidden: u32,
    pred_vocab: u32,
    groups: u32,
    #[comptime] pfmt: u32,
) {
    let d = ABSOLUTE_POS;
    let hidden = hidden as usize;
    let c = codes[st[ST_FRAME] as usize * (groups as usize + 1) + group as usize] as usize;
    let table = group as usize - 1;
    out[d] = elem(
        pred_emb,
        pq,
        psm,
        pd,
        (table * pred_vocab as usize + c) * hidden + d,
        pfmt,
    );
}

/// Copies one row of `src` (row `row`) into `dst` (for the talker's last prefill position).
#[cube(launch_unchecked)]
pub fn copy_row(src: &[f32], dst: &mut [f32], row: u32, width: u32) {
    let d = ABSOLUTE_POS;
    dst[d] = src[row as usize * width as usize + d];
}

/// buf[i] = 0 for i < len.
#[cube(launch_unchecked)]
pub fn zero_u32(buf: &mut [u32], len: u32) {
    if ABSOLUTE_POS < len as usize {
        buf[ABSOLUTE_POS] = 0u32;
    }
}

// ---- block-quantised weights (quant.rs layouts) ----------------------------------------------

/// Element `i` of a weight table in format `fmt`: f16 from `wf`, else block-decoded.
#[allow(unused_assignments)]
#[cube]
pub fn elem(wf: &[f16], qs: &[u32], sm: &[u32], qd: &[f16], i: usize, #[comptime] fmt: u32) -> f32 {
    let mut v = 0.0f32;
    if comptime!(fmt == FMT_F16) {
        v = f32::cast_from(wf[i]);
    } else {
        v = q_elem(qs, sm, qd, i, fmt);
    }
    v
}

#[cube]
fn xg(x: &[f32], g: &[f32], xo: usize, go: usize, #[comptime] norm: bool) -> f32 {
    let mut v = x[xo];
    if comptime!(norm) {
        v *= g[go];
    }
    v
}

/// Dot of 8 consecutive x values (from xo; times g from go when `norm`) with the 8 weights at flat
/// element e (a multiple of 8) of a table in format `fmt`.
#[cube]
#[allow(clippy::too_many_arguments)]
pub fn unit_dot(
    x: &[f32],
    g: &[f32],
    xo: usize,
    go: usize,
    wf: &[f16],
    qs: &[u32],
    sm: &[u32],
    qd: &[f16],
    e: usize,
    #[comptime] fmt: u32,
    #[comptime] norm: bool,
) -> f32 {
    let mut r = 0.0f32;
    if comptime!(fmt == FMT_F16) {
        #[unroll]
        for j in 0..8usize {
            r += xg(x, g, xo + j, go + j, norm) * f32::cast_from(wf[e + j]);
        }
    } else if comptime!(fmt == FMT_Q8) {
        let w0 = qs[e / 4];
        let w1 = qs[e / 4 + 1];
        let mut a = 0.0f32;
        #[unroll]
        for j in 0..4usize {
            let sh = comptime!((8 * j) as u32);
            a += xg(x, g, xo + j, go + j, norm) * (f32::cast_from((w0 >> sh) & 0xffu32) - 128.0);
            a += xg(x, g, xo + 4 + j, go + 4 + j, norm)
                * (f32::cast_from((w1 >> sh) & 0xffu32) - 128.0);
        }
        r = a * f32::cast_from(qd[e / 32]);
    } else {
        let w = qs[e / 8];
        let s = e / 256;
        let j = (e / 32) % 8;
        let sh = (8 * (j % 4)) as u32;
        let sc = (sm[s * 4 + j / 4] >> sh) & 0xffu32;
        let mn = (sm[s * 4 + 2 + j / 4] >> sh) & 0xffu32;
        let mut sxq = 0.0f32;
        let mut sx = 0.0f32;
        #[unroll]
        for i in 0..8usize {
            let sh4 = comptime!((4 * i) as u32);
            let v = xg(x, g, xo + i, go + i, norm);
            sxq += v * f32::cast_from((w >> sh4) & 0xfu32);
            sx += v;
        }
        r = f32::cast_from(qd[s * 2]) * f32::cast_from(sc) * sxq
            - f32::cast_from(qd[s * 2 + 1]) * f32::cast_from(mn) * sx;
    }
    r
}

/// The matvec over a table in any format (`matvec`'s twin; one cube per output n, BLOCK units over
/// k in units of 8): out[m * out_ld + out_off + n] (+)= sum_k xn[m, k] * w[e_off + n*k + k'].
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn matvec_q(
    x: &[f32],
    wf: &[f16],
    qs: &[u32],
    sm: &[u32],
    qd: &[f16],
    g: &[f32],
    out: &mut [f32],
    k: u32,
    rows: u32,
    e_off: u32,
    out_ld: u32,
    out_off: u32,
    eps: f32,
    #[comptime] fmt: u32,
    #[comptime] norm: bool,
    #[comptime] accumulate: bool,
) {
    let n = CUBE_POS_X as usize;
    let t = UNIT_POS as usize;
    let k = k as usize;
    let units = k / 8;
    let base = e_off as usize + n * k;
    let mut sh = Shared::<[f32]>::new_slice(BLOCK);
    for m in 0..rows as usize {
        let mut acc = 0.0f32;
        let mut ss = 0.0f32;
        let mut i = t;
        while i < units {
            let xo = m * k + i * 8;
            acc += unit_dot(x, g, xo, i * 8, wf, qs, sm, qd, base + i * 8, fmt, norm);
            if comptime!(norm) {
                #[unroll]
                for j in 0..8usize {
                    let v = x[xo + j];
                    ss += v * v;
                }
            }
            i += BLOCK;
        }
        let mut total = block_sum(&mut sh, acc);
        if comptime!(norm) {
            let sumsq = block_sum(&mut sh, ss);
            total *= f32::inverse_sqrt(sumsq / k as f32 + eps);
        }
        if t == 0 {
            let o = m * out_ld as usize + out_off as usize + n;
            if comptime!(accumulate) {
                out[o] += total;
            } else {
                out[o] = total;
            }
        }
    }
}

/// `matvec_swiglu` over gate and up tables in any formats.
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn matvec_swiglu_q(
    x: &[f32],
    gf: &[f16],
    gq: &[u32],
    gsm: &[u32],
    gd: &[f16],
    uf: &[f16],
    uq: &[u32],
    usm: &[u32],
    ud: &[f16],
    g: &[f32],
    out: &mut [f32],
    k: u32,
    n_out: u32,
    rows: u32,
    eps: f32,
    #[comptime] gfmt: u32,
    #[comptime] ufmt: u32,
) {
    let n = CUBE_POS_X as usize;
    let t = UNIT_POS as usize;
    let k = k as usize;
    let units = k / 8;
    let base = n * k;
    let mut sh = Shared::<[f32]>::new_slice(BLOCK);
    for m in 0..rows as usize {
        let mut ag = 0.0f32;
        let mut au = 0.0f32;
        let mut ss = 0.0f32;
        let mut i = t;
        while i < units {
            let xo = m * k + i * 8;
            ag += unit_dot(x, g, xo, i * 8, gf, gq, gsm, gd, base + i * 8, gfmt, true);
            au += unit_dot(x, g, xo, i * 8, uf, uq, usm, ud, base + i * 8, ufmt, true);
            #[unroll]
            for j in 0..8usize {
                let v = x[xo + j];
                ss += v * v;
            }
            i += BLOCK;
        }
        let tg = block_sum(&mut sh, ag);
        let tu = block_sum(&mut sh, au);
        let sumsq = block_sum(&mut sh, ss);
        let r = f32::inverse_sqrt(sumsq / k as f32 + eps);
        let gate = tg * r;
        let up = tu * r;
        if t == 0 {
            let silu = gate / (1.0 + f32::exp(-gate));
            out[m * n_out as usize + n] = silu * up;
        }
    }
}

/// Analysis: log[(pick * 16 + slot_add) * LOG_VOCAB + i] = logits[i], pick = st[FRAME] + frame_add.
#[cube(launch_unchecked)]
pub fn log_logits(
    logits: &[f32],
    log: &mut [f32],
    st: &[u32],
    frame_add: u32,
    slot_add: u32,
    vocab: u32,
) {
    let i = ABSOLUTE_POS;
    if i < vocab as usize {
        let pick = (st[ST_FRAME] + frame_add) as usize;
        log[(pick * 16 + slot_add as usize) * LOG_VOCAB + i] = logits[i];
    }
}

/// Row width of the analysis logits log (the talker's vocab; predictor rows use the first 2048).
pub const LOG_VOCAB: usize = 3072;

/// Analysis: hid[(pick * TAP_SLOTS + slot) * width + i] = x[i] (a residual-stream tap).
#[cube(launch_unchecked)]
pub fn log_hidden(
    x: &[f32],
    hid: &mut [f32],
    st: &[u32],
    slot: u32,
    slots: u32,
    width: u32,
    row: u32,
) {
    let i = ABSOLUTE_POS;
    if i < width as usize {
        let pick = st[ST_FRAME] as usize;
        hid[(pick * slots as usize + slot as usize) * width as usize + i] =
            x[row as usize * width as usize + i];
    }
}
/// dst[i] = src[i] for i < len (u32: codes are never round-tripped through floats).
#[cube(launch_unchecked)]
pub fn copy_u32(src: &[u32], dst: &mut [u32], len: u32) {
    if ABSOLUTE_POS < len as usize {
        dst[ABSOLUTE_POS] = src[ABSOLUTE_POS];
    }
}
