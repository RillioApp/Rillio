//! NEURAEDIT N2 (step 2b, this COPY only; an experiment, nothing shipped): the decode matvec family under search.
//!
//! One kernel family, every shape the old `matvec_q` / `matvec_swiglu_q` serve (any format: f16, q8_0, q4k, quant.rs
//! layouts), comptime-parameterised:
//! - `R` output rows per workgroup: the vector (and its norm's sum of squares) is loaded once and used for R rows;
//! - `W` threads per workgroup;
//! - `RED` the reduction: 0 a shared-memory tree (the old kernel's), 1 subgroupAdd then shared memory across subgroups
//!   (ggml-vulkan's HYBRID mode, mul_mat_vec_base.glsl), 2 a shuffle-xor butterfly (a fixed order) then shared;
//! - `U` contiguous 8-element units a thread takes per step (1 = neighbouring threads read neighbouring words).
//!
//! The arithmetic of one 8-element unit is the old `unit_dot`'s, in the same order; what changes is how the partial sums
//! are grouped (class B: not bit-identical). Selected by env NEURAWEAVE_MV ("old", "R,W,RED,U" or a per-shape mix);
//! unset, [`DEFAULT_VARIANT`] where it is bit-identical to the old kernel and the old kernels everywhere else.

use std::sync::OnceLock;

use cubecl::prelude::*;
use half::f16;

use crate::quant::{FMT_F16, FMT_Q8};

/// A variant of the family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Variant {
    pub r: usize,
    pub w: usize,
    pub red: u32,
    pub u: usize,
}

impl Variant {
    pub fn parse(s: &str) -> Option<Self> {
        let p: Vec<usize> = s.split(',').filter_map(|v| v.trim().parse().ok()).collect();
        if p.len() != 4 {
            return None;
        }
        let v = Self { r: p[0], w: p[1], red: p[2] as u32, u: p[3] };
        let ok = [1, 2, 4, 8].contains(&v.r) && [32, 64, 128, 256].contains(&v.w) && v.red <= 2 && [1, 2, 4].contains(&v.u);
        ok.then_some(v)
    }
    pub fn label(&self) -> String {
        format!("{},{},{},{}", self.r, self.w, self.red, self.u)
    }
}

/// The process's selection, per shape: NEURAWEAVE_MV = "old" (default) | "R,W,RED,U" (every shape) | a mix
/// "qkv=R,W,RED,U;o=..;down=..;head=..;gate_up=.." (a shape not named keeps the old kernel).
fn selection() -> &'static std::collections::HashMap<String, Variant> {
    static V: OnceLock<std::collections::HashMap<String, Variant>> = OnceLock::new();
    V.get_or_init(|| {
        let s = std::env::var("NEURAWEAVE_MV").unwrap_or_default();
        let mut m = std::collections::HashMap::new();
        if s.is_empty() || s == "old" {
            return m;
        }
        if s.contains('=') {
            for part in s.split(';').filter(|p| !p.is_empty()) {
                let (k, v) = part.split_once('=').unwrap_or_else(|| panic!("NEURAWEAVE_MV part {part}"));
                m.insert(k.to_string(), Variant::parse(v).unwrap_or_else(|| panic!("NEURAWEAVE_MV {part}")));
            }
        } else {
            let v = Variant::parse(&s).unwrap_or_else(|| panic!("NEURAWEAVE_MV={s}: expected old | R,W,RED,U | shape=..;.."));
            for k in ["qkv", "o", "down", "head", "gate_up"] {
                m.insert(k.to_string(), v);
            }
        }
        eprintln!("NEURAWEAVE_MV {s}");
        m
    })
}

/// THE DEFAULT (int78, with NEURAWEAVE_MV unset): the tree variant R4 W128, the old kernel's own reduction and
/// arithmetic order on 4 rows a workgroup, where it was MEASURED bit-identical to the old kernel (E:\ml-tools\neural-
/// editor\ledger.md N2 RESULT; int78 re-check): every table of the call q8_0, on an NVIDIA adapter (RTX 3090 Ti, Vulkan
/// and DX12), n_out a multiple of 4. Everything else keeps the old kernels: f16 tables (their old path is the vectorised
/// kernel: not bit-identical), q4k (not measured), every other vendor (not measured). NEURAWEAVE_MV=old turns it off;
/// a variant named there overrides it everywhere, as before.
pub const DEFAULT_VARIANT: Variant = Variant { r: 4, w: 128, red: 0, u: 1 };

/// Whether NEURAWEAVE_MV is set at all ("old" included): then the selection alone decides.
fn named() -> bool {
    static V: OnceLock<bool> = OnceLock::new();
    *V.get_or_init(|| std::env::var("NEURAWEAVE_MV").is_ok_and(|s| !s.is_empty()))
}

/// The default's condition (see [`DEFAULT_VARIANT`]).
fn default_applies(gpu: &crate::gpu::Gpu, fmts: &[crate::quant::Fmt], n_out: usize) -> bool {
    let nvidia = gpu.client.properties().identity.physical.as_ref().and_then(|p| p.vendor) == Some(cubecl::ir::PciVendor::Nvidia);
    nvidia && n_out % DEFAULT_VARIANT.r == 0 && fmts.iter().all(|f| f.code() == FMT_Q8)
}

/// The variant for a matvec at launch site `site` (qkv, o, down, head: named by the caller, whatever the model's
/// widths) of n_out rows over a table in `fmt`, None = the old kernel.
pub fn selected(gpu: &crate::gpu::Gpu, site: &str, n_out: usize, fmt: crate::quant::Fmt) -> Option<Variant> {
    if named() {
        return selection().get(site).copied();
    }
    default_applies(gpu, &[fmt], n_out).then_some(DEFAULT_VARIANT)
}

/// The variant for the swiglu matvec (n_out rows over gate and up tables), None = the old kernel.
pub fn selected_swiglu(gpu: &crate::gpu::Gpu, n_out: usize, gate: crate::quant::Fmt, up: crate::quant::Fmt) -> Option<Variant> {
    if named() {
        return selection().get("gate_up").copied();
    }
    default_applies(gpu, &[gate, up], n_out).then_some(DEFAULT_VARIANT)
}

/// The host check the subgroup reductions rest on: plane ops available and the subgroup exactly 32 wide.
pub fn check(client: &cubecl::client::Client, v: Variant) {
    if v.red == 0 {
        return;
    }
    let p = client.properties();
    let ops = format!("{:?}", p.features.plane).contains("Ops");
    let (lo, hi) = (p.hardware.plane_size_min, p.hardware.plane_size_max);
    assert!(ops && lo == 32 && hi == 32, "variant {} needs subgroup ops of size 32 (ops {ops}, size {lo}..{hi})", v.label());
}

/// Formats met at capture, logged once per (fmt, k, n_out, norm, acc, swiglu) when NEURAWEAVE_MVLOG is set.
fn log_shape(s: String) {
    use std::sync::Mutex;
    static SEEN: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    if std::env::var("NEURAWEAVE_MVLOG").is_err() {
        return;
    }
    let mut seen = SEEN.get_or_init(Default::default).lock().unwrap();
    if seen.insert(s.clone()) {
        eprintln!("MVSHAPE {s}");
    }
}

fn checked(gpu: &crate::gpu::Gpu, v: Variant) {
    // The check depends only on whether the variant reduces through subgroups, so it is made once, on the first such
    // variant met: a tree variant met first (a per-shape mix) must not mark it done.
    if v.red == 0 {
        return;
    }
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| check(&gpu.client, v));
}

/// stack::mv through the variant `v`.
#[allow(clippy::too_many_arguments)]
pub fn mv(
    gpu: &crate::gpu::Gpu,
    v: Variant,
    x: &crate::gpu::Buf,
    w: &crate::gemm::Weights,
    g: &crate::gpu::Buf,
    out: &crate::gpu::Buf,
    k: usize,
    n_out: usize,
    rows: usize,
    w_off: usize,
    norm: bool,
    acc: bool,
    out_ld: usize,
    out_off: usize,
    eps: f32,
) {
    checked(gpu, v);
    assert!(n_out % v.r == 0 && k % 8 == 0, "mv2: n_out {n_out} k {k} for R {}", v.r);
    log_shape(format!("mv fmt={} k={k} n={n_out} norm={norm} acc={acc} rows={rows}", w.fmt().name()));
    let (wf, qs, sm, qd) = w.parts(&gpu.du, &gpu.dh);
    unsafe {
        matvec_v2::launch_unchecked(
            &gpu.client,
            CubeCount::Static((n_out / v.r) as u32, 1, 1),
            CubeDim::new_1d(v.w as u32),
            x.arg(),
            wf.arg(),
            qs.arg(),
            sm.arg(),
            qd.arg(),
            g.arg(),
            out.arg(),
            k as u32,
            rows as u32,
            w_off as u32,
            out_ld as u32,
            out_off as u32,
            eps,
            w.fmt().code(),
            norm,
            acc,
            v.r,
            v.w,
            v.red,
            v.u,
        )
    }
}

/// The swiglu matvec through the variant `v` (out = act, n_out = INTER).
#[allow(clippy::too_many_arguments)]
pub fn swiglu(
    gpu: &crate::gpu::Gpu,
    v: Variant,
    x: &crate::gpu::Buf,
    gate: &crate::gemm::Weights,
    up: &crate::gemm::Weights,
    g: &crate::gpu::Buf,
    out: &crate::gpu::Buf,
    k: usize,
    n_out: usize,
    rows: usize,
    eps: f32,
) {
    checked(gpu, v);
    assert!(n_out % v.r == 0 && k % 8 == 0);
    log_shape(format!("swiglu fmt={}/{} k={k} n={n_out} rows={rows}", gate.fmt().name(), up.fmt().name()));
    let (gf, gq, gsm, gd) = gate.parts(&gpu.du, &gpu.dh);
    let (uf, uq, usm, ud) = up.parts(&gpu.du, &gpu.dh);
    unsafe {
        matvec_swiglu_v2::launch_unchecked(
            &gpu.client,
            CubeCount::Static((n_out / v.r) as u32, 1, 1),
            CubeDim::new_1d(v.w as u32),
            x.arg(),
            gf.arg(),
            gq.arg(),
            gsm.arg(),
            gd.arg(),
            uf.arg(),
            uq.arg(),
            usm.arg(),
            ud.arg(),
            g.arg(),
            out.arg(),
            k as u32,
            n_out as u32,
            rows as u32,
            eps,
            gate.fmt().code(),
            up.fmt().code(),
            v.r,
            v.w,
            v.red,
            v.u,
        )
    }
}

/// Dot of the 8 values xv with the 8 weights at flat element e of a table in `fmt` (unit_dot's arithmetic).
#[cube]
#[allow(clippy::too_many_arguments)]
fn wdot8(xv: &Array<f32>, xs: f32, wf: &[f16], qs: &[u32], sm: &[u32], qd: &[f16], e: usize, #[comptime] fmt: u32) -> f32 {
    let mut r = 0.0f32;
    if comptime!(fmt == FMT_F16) {
        #[unroll]
        for j in 0..8usize {
            r += xv[j] * f32::cast_from(wf[e + j]);
        }
    } else if comptime!(fmt == FMT_Q8) {
        let w0 = qs[e / 4];
        let w1 = qs[e / 4 + 1];
        let mut a = 0.0f32;
        #[unroll]
        for j in 0..4usize {
            let sh = comptime!((8 * j) as u32);
            a += xv[j] * (f32::cast_from((w0 >> sh) & 0xffu32) - 128.0);
            a += xv[4 + j] * (f32::cast_from((w1 >> sh) & 0xffu32) - 128.0);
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
        #[unroll]
        for i in 0..8usize {
            let sh4 = comptime!((4 * i) as u32);
            sxq += xv[i] * f32::cast_from((w >> sh4) & 0xfu32);
        }
        r = f32::cast_from(qd[s * 2]) * f32::cast_from(sc) * sxq - f32::cast_from(qd[s * 2 + 1]) * f32::cast_from(mn) * xs;
    }
    r
}

/// Sum of acc[0..n] over the workgroup by method `red`; every thread gets the totals (written back into acc).
#[cube]
fn reduce(acc: &mut Array<f32>, sh: &mut Shared<[f32]>, #[comptime] n: usize, #[comptime] w: usize, #[comptime] red: u32) {
    let t = UNIT_POS as usize;
    if comptime!(red == 0) {
        #[unroll]
        for r in 0..n {
            sh[r * w + t] = acc[r];
        }
        sync_cube();
        let steps = comptime!(w.trailing_zeros() as usize);
        #[unroll]
        for s in 0..steps {
            let stride = comptime!(w >> (s + 1));
            if t < stride {
                #[unroll]
                for r in 0..n {
                    sh[r * w + t] = sh[r * w + t] + sh[r * w + t + stride];
                }
            }
            sync_cube();
        }
        #[unroll]
        for r in 0..n {
            acc[r] = sh[r * w];
        }
        sync_cube();
    } else {
        if comptime!(red == 1) {
            #[unroll]
            for r in 0..n {
                acc[r] = plane_sum(acc[r]);
            }
        } else {
            #[unroll]
            for i in 0..5u32 {
                let m = comptime!(16u32 >> i);
                #[unroll]
                for r in 0..n {
                    acc[r] += plane_shuffle_xor(acc[r], m);
                }
            }
        }
        if comptime!(w > 32) {
            let nsg = comptime!(w / 32);
            let sg = t / 32;
            if UNIT_POS_PLANE == 0 {
                #[unroll]
                for r in 0..n {
                    sh[r * nsg + sg] = acc[r];
                }
            }
            sync_cube();
            #[unroll]
            for r in 0..n {
                let mut v = 0.0f32;
                #[unroll]
                for s in 0..nsg {
                    v += sh[r * nsg + s];
                }
                acc[r] = v;
            }
            sync_cube();
        }
    }
}

/// out[m * out_ld + out_off + n] (+)= xn[m] . w[e_off + n*k ..] for the R rows n of this workgroup (xn = rmsnorm(x) * g
/// when `norm`). n_out must be a multiple of R (the host asserts).
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn matvec_v2(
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
    #[comptime] rr: usize,
    #[comptime] w: usize,
    #[comptime] red: u32,
    #[comptime] u: usize,
) {
    let n0 = CUBE_POS_X as usize * rr;
    let t = UNIT_POS as usize;
    let k = k as usize;
    let units = k / 8;
    let mut sh = Shared::<[f32]>::new_slice(comptime!(if red == 0 { (rr + 1) * w } else { (rr + 1) * (w / 32) + 1 }));
    let mut acc = Array::<f32>::new(comptime!(rr + 1));
    let mut xv = Array::<f32>::new(8usize);
    for m in 0..rows as usize {
        #[unroll]
        for r in 0..comptime!(rr + 1) {
            acc[r] = 0.0;
        }
        let mut i = t * u;
        while i < units {
            #[unroll]
            for j in 0..u {
                let ui = i + j;
                if ui < units {
                    let xo = m * k + ui * 8;
                    let mut xs = 0.0f32;
                    #[unroll]
                    for q in 0..8usize {
                        let v = x[xo + q];
                        if comptime!(norm) {
                            acc[rr] += v * v;
                            xv[q] = v * g[ui * 8 + q];
                        } else {
                            xv[q] = v;
                        }
                        xs += xv[q];
                    }
                    #[unroll]
                    for r in 0..rr {
                        let e = e_off as usize + (n0 + r) * k + ui * 8;
                        acc[r] += wdot8(&xv, xs, wf, qs, sm, qd, e, fmt);
                    }
                }
            }
            i += comptime!(w * u);
        }
        reduce(&mut acc, &mut sh, comptime!(rr + 1), w, red);
        if t == 0 {
            let mut scale = 1.0f32;
            if comptime!(norm) {
                scale = f32::inverse_sqrt(acc[rr] / k as f32 + eps);
            }
            #[unroll]
            for r in 0..rr {
                let o = m * out_ld as usize + out_off as usize + n0 + r;
                if comptime!(accumulate) {
                    out[o] += acc[r] * scale;
                } else {
                    out[o] = acc[r] * scale;
                }
            }
        }
    }
}

/// `matvec_swiglu_q`'s twin in the family: out[m * n_out + n] = silu(gate . xn) * (up . xn), R rows a workgroup.
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn matvec_swiglu_v2(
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
    #[comptime] rr: usize,
    #[comptime] w: usize,
    #[comptime] red: u32,
    #[comptime] u: usize,
) {
    let n0 = CUBE_POS_X as usize * rr;
    let t = UNIT_POS as usize;
    let k = k as usize;
    let units = k / 8;
    let mut sh = Shared::<[f32]>::new_slice(comptime!(if red == 0 { (2 * rr + 1) * w } else { (2 * rr + 1) * (w / 32) + 1 }));
    let mut acc = Array::<f32>::new(comptime!(2 * rr + 1));
    let mut xv = Array::<f32>::new(8usize);
    for m in 0..rows as usize {
        #[unroll]
        for r in 0..comptime!(2 * rr + 1) {
            acc[r] = 0.0;
        }
        let mut i = t * u;
        while i < units {
            #[unroll]
            for j in 0..u {
                let ui = i + j;
                if ui < units {
                    let xo = m * k + ui * 8;
                    let mut xs = 0.0f32;
                    #[unroll]
                    for q in 0..8usize {
                        let v = x[xo + q];
                        acc[2 * rr] += v * v;
                        xv[q] = v * g[ui * 8 + q];
                        xs += xv[q];
                    }
                    #[unroll]
                    for r in 0..rr {
                        let e = (n0 + r) * k + ui * 8;
                        acc[r] += wdot8(&xv, xs, gf, gq, gsm, gd, e, gfmt);
                        acc[rr + r] += wdot8(&xv, xs, uf, uq, usm, ud, e, ufmt);
                    }
                }
            }
            i += comptime!(w * u);
        }
        reduce(&mut acc, &mut sh, comptime!(2 * rr + 1), w, red);
        if t == 0 {
            let s = f32::inverse_sqrt(acc[2 * rr] / k as f32 + eps);
            #[unroll]
            for r in 0..rr {
                let gate = acc[r] * s;
                let up = acc[rr + r] * s;
                let silu = gate / (1.0 + f32::exp(-gate));
                out[m * n_out as usize + n0 + r] = silu * up;
            }
        }
    }
}

// ---- the microbench (stage 1) -------------------------------------------------------------------------------------

/// The microbench's norm epsilon (the Qwen3 configs' rms_norm_eps; the bench's inputs are synthetic).
const BENCH_EPS: f32 = 1e-6;

/// A decode matvec shape: (name, k, n_out, norm, acc, swiglu). The 0.6B talker's and predictor's, then the 1.7B
/// talker's (`*_17`; its predictor keeps the 0.6B shapes, its heads read 1024-wide rows).
pub const SHAPES: &[(&str, usize, usize, bool, bool, bool)] = &[
    ("qkv", 1024, 4096, true, false, false),
    ("o", 2048, 1024, false, true, false),
    ("down", 3072, 1024, false, true, false),
    ("head_cp", 1024, 2048, true, false, false),
    ("head_talker", 1024, 3072, false, false, false),
    ("gate_up", 1024, 3072, false, false, true),
    ("qkv_17", 2048, 4096, true, false, false),
    ("o_17", 2048, 2048, false, true, false),
    ("down_17", 6144, 2048, false, true, false),
    ("head_talker_17", 2048, 3072, false, false, false),
    ("gate_up_17", 2048, 6144, false, false, true),
];

fn rand_vec(seed: u64, n: usize, scale: f32) -> Vec<f32> {
    let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0) * scale
        })
        .collect()
}

/// The old kernels' launch (what the installed model's frame runs: matvec_q / matvec_swiglu_q for every format).
#[allow(clippy::too_many_arguments)]
fn launch_old(gpu: &crate::gpu::Gpu, sh: (usize, usize, bool, bool, bool), x: &crate::gpu::Buf, w: &crate::gemm::Weights, w2: &crate::gemm::Weights, g: &crate::gpu::Buf, out: &crate::gpu::Buf) {
    let (k, n, norm, acc, swiglu) = sh;
    let c = &gpu.client;
    let bd = CubeDim::new_1d(crate::kernels::BLOCK as u32);
    unsafe {
        if swiglu {
            let (gf, gq, gsm, gd) = w.parts(&gpu.du, &gpu.dh);
            let (uf, uq, usm, ud) = w2.parts(&gpu.du, &gpu.dh);
            crate::kernels::matvec_swiglu_q::launch_unchecked(
                c, CubeCount::Static(n as u32, 1, 1), bd, x.arg(), gf.arg(), gq.arg(), gsm.arg(), gd.arg(), uf.arg(), uq.arg(),
                usm.arg(), ud.arg(), g.arg(), out.arg(), k as u32, n as u32, 1, BENCH_EPS, w.fmt().code(), w2.fmt().code(),
            );
        } else {
            let (wf, qs, sm, qd) = w.parts(&gpu.du, &gpu.dh);
            crate::kernels::matvec_q::launch_unchecked(
                c, CubeCount::Static(n as u32, 1, 1), bd, x.arg(), wf.arg(), qs.arg(), sm.arg(), qd.arg(), g.arg(), out.arg(),
                k as u32, 1, 0, n as u32, 0, BENCH_EPS, w.fmt().code(), norm, acc,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn launch_any(gpu: &crate::gpu::Gpu, v: Option<Variant>, sh: (usize, usize, bool, bool, bool), x: &crate::gpu::Buf, w: &crate::gemm::Weights, w2: &crate::gemm::Weights, g: &crate::gpu::Buf, out: &crate::gpu::Buf) {
    let (k, n, norm, acc, swiglu) = sh;
    match v {
        None => launch_old(gpu, sh, x, w, w2, g, out),
        Some(v) if swiglu => swiglu_launch(gpu, v, x, w, w2, g, out, k, n, 1, BENCH_EPS),
        Some(v) => mv(gpu, v, x, w, g, out, k, n, 1, 0, norm, acc, n, 0, BENCH_EPS),
    }
}

/// swiglu without the once-per-process check repeated (the bench checks every variant itself).
#[allow(clippy::too_many_arguments)]
fn swiglu_launch(gpu: &crate::gpu::Gpu, v: Variant, x: &crate::gpu::Buf, gate: &crate::gemm::Weights, up: &crate::gemm::Weights, g: &crate::gpu::Buf, out: &crate::gpu::Buf, k: usize, n: usize, rows: usize, eps: f32) {
    swiglu(gpu, v, x, gate, up, g, out, k, n, rows, eps)
}

/// Every variant (and the old kernel) on every shape in every format: probe-off wall a launch over a replayed graph of
/// `launches` dependent launches cycling COPIES weight copies, `rounds` replays of 4; max relative error vs the old kernel.
pub fn bench(gpu: &crate::gpu::Gpu, out_path: &std::path::Path, variants: &[Option<Variant>], fmts: &[crate::quant::Fmt], shapes: &[&str], launches: usize, rounds: usize) -> anyhow::Result<()> {
    use std::io::Write;
    const COPIES: usize = 5;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(out_path)?;
    for v in variants.iter().flatten() {
        check(&gpu.client, *v);
    }
    for &fmt in fmts {
        for &(name, k, n, norm, acc, swiglu) in SHAPES.iter().filter(|s| shapes.contains(&s.0)) {
            let sh = (k, n, norm, acc, swiglu);
            let mk = |seed: u64| -> anyhow::Result<crate::gemm::Weights> {
                let q = crate::quant::QTensor::quantize(&rand_vec(seed, n * k, 0.05), n, k, fmt)?;
                Ok(crate::gemm::Weights::from_q(gpu, &q))
            };
            let mut ws = Vec::new();
            for c in 0..COPIES {
                ws.push((mk(100 + c as u64)?, mk(200 + c as u64)?));
            }
            let x = gpu.f32s(&rand_vec(7, k, 1.0));
            let g = gpu.f32s(&rand_vec(8, k, 0.2).iter().map(|v| 1.0 + v).collect::<Vec<_>>());
            let mut reference: Option<Vec<f32>> = None;
            for &v in variants {
                // correctness: one launch on copy 0 into a fresh buffer (acc: onto a known base)
                let o = gpu.f32s(&vec![0.5; n]);
                launch_any(gpu, v, sh, &x, &ws[0].0, &ws[0].1, &g, &o);
                let got = gpu.read_f32(&o);
                let err = match &reference {
                    None => {
                        reference = Some(got.clone());
                        0.0
                    }
                    Some(r) => {
                        let mx = r.iter().fold(0f32, |a, b| a.max(b.abs())).max(1e-30);
                        r.iter().zip(&got).fold(0f32, |a, (p, q)| a.max((p - q).abs())) / mx
                    }
                };
                // timing
                let out = gpu.zeros(n);
                let c = gpu.client.clone();
                for i in 0..COPIES {
                    launch_any(gpu, v, sh, &x, &ws[i].0, &ws[i].1, &g, &out);
                }
                gpu.sync();
                c.graph_prepare().map_err(|e| anyhow::anyhow!("graph_prepare: {e}"))?;
                for i in 0..launches {
                    launch_any(gpu, v, sh, &x, &ws[i % COPIES].0, &ws[i % COPIES].1, &g, &out);
                }
                gpu.sync();
                c.start_capture().map_err(|e| anyhow::anyhow!("start_capture: {e}"))?;
                for i in 0..launches {
                    launch_any(gpu, v, sh, &x, &ws[i % COPIES].0, &ws[i % COPIES].1, &g, &out);
                }
                let graph = c.stop_capture().map_err(|e| anyhow::anyhow!("stop_capture: {e}"))?;
                let mut per = Vec::new();
                for _ in 0..rounds {
                    let t = std::time::Instant::now();
                    for _ in 0..4 {
                        // SAFETY: every buffer the graph names is alive until the end of this block.
                        unsafe { graph.replay() }.map_err(|e| anyhow::anyhow!("replay: {e}"))?;
                    }
                    let _ = gpu.read_f32(&out);
                    per.push(t.elapsed().as_secs_f64() * 1e6 / (4 * launches) as f64);
                }
                drop(graph);
                let mut s = per.clone();
                s.sort_by(|a, b| a.partial_cmp(b).unwrap());
                writeln!(
                    f,
                    "{}",
                    serde_json::json!({"fmt": fmt.name(), "shape": name, "k": k, "n": n, "variant": v.map_or("old".to_string(), |v| v.label()),
                        "us_per_launch": s[s.len() / 2], "us_p10": s[s.len() / 10], "us_p90": s[9 * s.len() / 10], "max_rel_err": err, "launches": launches, "rounds": rounds})
                )?;
                f.flush()?;
            }
        }
    }
    Ok(())
}
