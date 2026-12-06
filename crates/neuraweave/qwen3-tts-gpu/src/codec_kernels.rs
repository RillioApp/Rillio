//! The codec decoder's own kernels (everything else is gemm.rs): the RVQ table gather, the
//! ConvNeXt depthwise conv + LayerNorm, and the sliding-window transformer's RoPE + ring cache and
//! attention. Time-major activations throughout; f32 activations, weights `W` f16 or f32.

use cubecl::prelude::*;

/// out[out_off + t*dim + d] = sum_q tab[(q*size + codes[t*quant + q])*dim + d]: the 16 codebooks'
/// projected vectors summed (the RVQ decode with each output projection folded into its table).
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn rvq_gather<W: Float>(
    tab: &[W],
    codes: &[u32],
    out: &mut [f32],
    rows: u32,
    dim: u32,
    quant: u32,
    size: u32,
    out_off: u32,
) {
    let i = ABSOLUTE_POS;
    let dim = dim as usize;
    if i < rows as usize * dim {
        let t = i / dim;
        let d = i % dim;
        let mut acc = 0.0f32;
        for q in 0..quant as usize {
            let c = codes[t * quant as usize + q] as usize;
            acc += f32::cast_from(tab[(q * size as usize + c) * dim + d]);
        }
        out[out_off as usize + i] = acc;
    }
}

/// ConvNeXt's first half for one time row per cube (256 units over `dim` channels): causal depthwise
/// conv (kernel 7, the 6 rows before row 0 kept in `x`) then LayerNorm over channels.
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn dw_layernorm(
    x: &[f32],
    w: &[f32],
    b: &[f32],
    ln_w: &[f32],
    ln_b: &[f32],
    out: &mut [f32],
    dim: u32,
    x_off: u32,
    eps: f32,
) {
    let t = CUBE_POS_X as usize;
    let u = UNIT_POS as usize;
    let dim = dim as usize;
    let x_off = x_off as usize;
    let mut sh = Shared::<[f32]>::new_slice(256usize);
    let mut vals = Array::<f32>::new(4usize);
    let mut sum = 0.0f32;
    #[unroll]
    for r in 0..4usize {
        let c = u + r * 256;
        let mut v = 0.0f32;
        if c < dim {
            v = b[c];
            for k in 0..7usize {
                v += w[c * 7 + k] * x[x_off + (t + k) * dim + c];
            }
        }
        vals[r] = v;
        sum += v;
    }
    let mean = block_sum256(&mut sh, sum) / dim as f32;
    let mut sq = 0.0f32;
    #[unroll]
    for r in 0..4usize {
        let c = u + r * 256;
        if c < dim {
            let d = vals[r] - mean;
            sq += d * d;
        }
    }
    let var = block_sum256(&mut sh, sq) / dim as f32;
    let inv = f32::inverse_sqrt(var + eps);
    #[unroll]
    for r in 0..4usize {
        let c = u + r * 256;
        if c < dim {
            out[t * dim + c] = (vals[r] - mean) * inv * ln_w[c] + ln_b[c];
        }
    }
}

#[cube]
fn block_sum256(sh: &mut Shared<[f32]>, v: f32) -> f32 {
    let t = UNIT_POS as usize;
    sh[t] = v;
    sync_cube();
    #[unroll]
    for i in 0..8usize {
        let stride = comptime!(128usize >> i);
        if t < stride {
            sh[t] = sh[t] + sh[t + stride];
        }
        sync_cube();
    }
    let r = sh[0];
    sync_cube();
    r
}

/// RoPE (rotate-half) on q and k of rows t at positions pos0 + t, k and v written into the ring
/// caches at pos % ring. Cube (head, row): heads 0..H are q, H..2H are k (whose cube copies v too);
/// 64 units = head_dim. qkv row: [q (H*64) | k (H*64) | v (H*64)]; cache [head][ring][64].
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn rope_ring(
    qkv: &[f32],
    cos: &[f32],
    sin: &[f32],
    q: &mut [f32],
    kc: &mut [f32],
    vc: &mut [f32],
    heads: u32,
    pos0: u32,
    ring: u32,
) {
    let h = CUBE_POS_X as usize;
    let t = CUBE_POS_Y as usize;
    let d = UNIT_POS as usize;
    let heads = heads as usize;
    let width = 3 * heads * 64;
    let pos = pos0 as usize + t;
    let mut rot = Shared::<[f32]>::new_slice(64usize);
    let v = qkv[t * width + h * 64 + d];
    rot[d] = v;
    sync_cube();
    let fi = d % 32;
    let c = cos[pos * 32 + fi];
    let s = sin[pos * 32 + fi];
    let partner = rot[(d + 32) % 64];
    let o = select(d < 32, v * c - partner * s, v * c + partner * s);
    if h < heads {
        q[(t * heads + h) * 64 + d] = o;
    } else {
        let kh = h - heads;
        let at = (kh * ring as usize + pos % ring as usize) * 64 + d;
        kc[at] = o;
        vc[at] = qkv[t * width + (2 * heads + kh) * 64 + d];
    }
}

/// Sliding-window attention: row t (position pos0 + t) sees positions max(0, pos - window + 1)..=pos
/// from the ring caches. One cube per (head, row), 64 units. Scores in shared memory (window <= 128).
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn window_attention(
    q: &[f32],
    kc: &[f32],
    vc: &[f32],
    out: &mut [f32],
    heads: u32,
    pos0: u32,
    ring: u32,
    window: u32,
) {
    let h = CUBE_POS_X as usize;
    let t = CUBE_POS_Y as usize;
    let u = UNIT_POS as usize;
    let heads = heads as usize;
    let ring = ring as usize;
    let pos = pos0 as usize + t;
    let w = window as usize;
    let start = select(pos + 1 > w, pos + 1 - w, 0usize);
    let keys = pos + 1 - start;
    let mut qs = Shared::<[f32]>::new_slice(64usize);
    let mut scores = Shared::<[f32]>::new_slice(128usize);
    let mut sh = Shared::<[f32]>::new_slice(64usize);
    qs[u] = q[(t * heads + h) * 64 + u];
    sync_cube();
    let base = h * ring * 64;
    let mut local_max = f32::MIN.runtime();
    let mut j = u;
    while j < keys {
        let row = base + ((start + j) % ring) * 64;
        let mut s = 0.0f32;
        for e in 0..64usize {
            s += qs[e] * kc[row + e];
        }
        s *= 0.125;
        scores[j] = s;
        local_max = f32::max(local_max, s);
        j += 64;
    }
    let mx = block_max64(&mut sh, local_max);
    let mut local_sum = 0.0f32;
    let mut j2 = u;
    while j2 < keys {
        let p = f32::exp(scores[j2] - mx);
        scores[j2] = p;
        local_sum += p;
        j2 += 64;
    }
    let total = block_sum64(&mut sh, local_sum);
    let mut acc = 0.0f32;
    for k in 0..keys {
        acc += scores[k] * vc[base + ((start + k) % ring) * 64 + u];
    }
    out[(t * heads + h) * 64 + u] = acc / total;
}

#[cube]
fn block_sum64(sh: &mut Shared<[f32]>, v: f32) -> f32 {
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
fn block_max64(sh: &mut Shared<[f32]>, v: f32) -> f32 {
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
