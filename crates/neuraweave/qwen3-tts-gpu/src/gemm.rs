//! The one tiled matrix kernel every many-row product goes through: Linear layers, causal and
//! dilated convolutions and transposed convolutions are all "implicit GEMMs" here.
//!
//! out[m, n] = epilogue( sum_{k < taps, c < ci} a(x[x_off + (m + k*dil)*ci + c]) * w[n, k*ci + c] )
//!
//! `x` is time-major (row = one time step, `ci` wide). A causal convolution's left context is the
//! `(taps - 1) * dil` rows before row 0, which the caller keeps in the buffer (zeros at the start of
//! an utterance, the previous chunk's tail after it): no padding, no copy. A transposed convolution
//! (kernel 2s, stride s, causal right trim) is the same product with taps 2 over (x[t-1], x[t]) and
//! s*co outputs per row (its weights rearranged at load), whose row-major output IS the time-major
//! upsampled signal. Each output sums over r = k*ci + c in a fixed order whatever m or the chunk
//! is, so a streamed decode equals the whole one bit for bit.
//!
//! Weights `W` are f16 or f32 (the codec runs both, see step1 tolerances), accumulation f32.

use cubecl::prelude::*;

/// Output tile (rows x cols), reduction step, threads per cube (16 x 16, 4 x 4 outputs each).
pub const TM: usize = 64;
pub const TN: usize = 64;
pub const TK: usize = 16;
pub const THREADS: usize = 256;

/// Activation applied after the bias.
pub const ACT_NONE: u32 = 0;
pub const ACT_GELU: u32 = 1;
pub const ACT_SILU: u32 = 2;

/// Element `i` (flat index into [n][k]) of a block-quantised matrix (quant.rs has the layouts and
/// the host twin, QTensor::get). `fmt` FMT_Q8 or FMT_Q4K.
#[allow(unused_assignments)]
#[cube]
pub fn q_elem(qs: &[u32], sm: &[u32], qd: &[f16], i: usize, #[comptime] fmt: u32) -> f32 {
    let mut v = 0.0f32;
    if comptime!(fmt == crate::quant::FMT_Q8) {
        let b = (qs[i / 4] >> (8 * (i % 4) as u32)) & 0xffu32;
        v = f32::cast_from(qd[i / 32]) * (f32::cast_from(b) - 128.0);
    } else {
        let q = (qs[i / 8] >> (4 * (i % 8) as u32)) & 0xfu32;
        let s = i / 256;
        let j = (i / 32) % 8;
        let sh = (8 * (j % 4)) as u32;
        let sc = (sm[s * 4 + j / 4] >> sh) & 0xffu32;
        let mn = (sm[s * 4 + 2 + j / 4] >> sh) & 0xffu32;
        v = f32::cast_from(qd[s * 2]) * f32::cast_from(sc) * f32::cast_from(q)
            - f32::cast_from(qd[s * 2 + 1]) * f32::cast_from(mn);
    }
    v
}

#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn conv_gemm<W: Float>(
    x: &[f32],
    w: &[W],
    qs: &[u32],
    qsm: &[u32],
    qd: &[f16],
    bias: &[f32],
    alpha: &[f32],
    inv_beta: &[f32],
    gamma: &[f32],
    res: &[f32],
    out: &mut [f32],
    m_rows: u32,
    n_cols: u32,
    ci: u32,
    taps: u32,
    dil: u32,
    x_off: u32,
    out_off: u32,
    out_ld: u32,
    res_off: u32,
    #[comptime] wfmt: u32,
    #[comptime] snake: bool,
    #[comptime] has_bias: bool,
    #[comptime] act: u32,
    #[comptime] scale: bool,
    #[comptime] residual: bool,
    #[comptime] accumulate: bool,
    #[comptime] clamp: bool,
) {
    let t = UNIT_POS as usize;
    let tx = t % 16;
    let ty = t / 16;
    let m0 = CUBE_POS_X as usize * TM;
    let n0 = CUBE_POS_Y as usize * TN;
    let ci = ci as usize;
    let r_total = taps as usize * ci;
    let m_rows = m_rows as usize;
    let n_cols = n_cols as usize;
    let dil = dil as usize;
    let x_off = x_off as usize;
    let mut a_s = Shared::<[f32]>::new_slice(TK * TM);
    let mut b_s = Shared::<[f32]>::new_slice(TK * TN);
    let mut acc = Array::<f32>::new(16usize);
    #[unroll]
    for i in 0..16usize {
        acc[i] = 0.0;
    }
    let mut av = Array::<f32>::new(4usize);
    let mut bv = Array::<f32>::new(4usize);
    let mut r0 = 0usize;
    while r0 < r_total {
        #[unroll]
        for p in 0..4usize {
            let e = t + p * THREADS;
            let rl = e % TK;
            let ml = e / TK;
            let r = r0 + rl;
            let m = m0 + ml;
            let mut v = 0.0f32;
            if r < r_total && m < m_rows {
                let k = r / ci;
                let c = r % ci;
                v = x[x_off + (m + k * dil) * ci + c];
                if comptime!(snake) {
                    let s = f32::sin(v * alpha[c]);
                    v += inv_beta[c] * s * s;
                }
            }
            a_s[rl * TM + ml] = v;
            let n = n0 + ml;
            let mut wv = 0.0f32;
            if r < r_total && n < n_cols {
                if comptime!(wfmt == crate::quant::FMT_F16) {
                    wv = f32::cast_from(w[n * r_total + r]);
                } else {
                    wv = q_elem(qs, qsm, qd, n * r_total + r, wfmt);
                }
            }
            b_s[rl * TN + ml] = wv;
        }
        sync_cube();
        #[unroll]
        for kk in 0..TK {
            #[unroll]
            for i in 0..4usize {
                av[i] = a_s[kk * TM + ty * 4 + i];
                bv[i] = b_s[kk * TN + tx * 4 + i];
            }
            #[unroll]
            for i in 0..4usize {
                #[unroll]
                for j in 0..4usize {
                    acc[i * 4 + j] += av[i] * bv[j];
                }
            }
        }
        sync_cube();
        r0 += TK;
    }
    #[unroll]
    for i in 0..4usize {
        #[unroll]
        for j in 0..4usize {
            let m = m0 + ty * 4 + i;
            let n = n0 + tx * 4 + j;
            if m < m_rows && n < n_cols {
                let mut v = acc[i * 4 + j];
                if comptime!(has_bias) {
                    v += bias[n];
                }
                if comptime!(act == ACT_GELU) {
                    v = 0.5 * v * (1.0 + Erf::erf(v * 0.707_106_77));
                }
                if comptime!(act == ACT_SILU) {
                    v = v / (1.0 + f32::exp(-v));
                }
                if comptime!(scale) {
                    v *= gamma[n];
                }
                if comptime!(residual) {
                    v += res[res_off as usize + m * n_cols + n];
                }
                let o = out_off as usize + m * out_ld as usize + n;
                if comptime!(accumulate) {
                    v += out[o];
                }
                if comptime!(clamp) {
                    v = f32::max(f32::min(v, 1.0), -1.0);
                }
                out[o] = v;
            }
        }
    }
}

/// RMSNorm of `rows` rows (one cube per row, 128 units): out = x * rsqrt(mean(x^2) + eps) * g.
#[cube(launch_unchecked)]
pub fn rmsnorm_rows(
    x: &[f32],
    g: &[f32],
    out: &mut [f32],
    dim: u32,
    x_off: u32,
    out_off: u32,
    eps: f32,
) {
    let m = CUBE_POS_X as usize;
    let t = UNIT_POS as usize;
    let dim = dim as usize;
    let xo = x_off as usize + m * dim;
    let oo = out_off as usize + m * dim;
    let mut sh = Shared::<[f32]>::new_slice(128usize);
    let mut ss = 0.0f32;
    let mut i = t;
    while i < dim {
        let v = x[xo + i];
        ss += v * v;
        i += 128;
    }
    sh[t] = ss;
    sync_cube();
    #[unroll]
    for s in 0..7usize {
        let stride = comptime!(64usize >> s);
        if t < stride {
            sh[t] = sh[t] + sh[t + stride];
        }
        sync_cube();
    }
    let r = f32::inverse_sqrt(sh[0] / dim as f32 + eps);
    let mut j = t;
    while j < dim {
        out[oo + j] = x[xo + j] * r * g[j];
        j += 128;
    }
}

/// act[m, c] = silu(g[g_off + m*stride + c]) * u[u_off + m*stride + c], act `width` wide.
#[cube(launch_unchecked)]
#[allow(clippy::too_many_arguments)]
pub fn swiglu_rows(
    g: &[f32],
    u: &[f32],
    out: &mut [f32],
    width: u32,
    stride: u32,
    g_off: u32,
    u_off: u32,
    total: u32,
) {
    let i = ABSOLUTE_POS;
    if i < total as usize {
        let w = width as usize;
        let m = i / w;
        let c = i % w;
        let gv = g[g_off as usize + m * stride as usize + c];
        let uv = u[u_off as usize + m * stride as usize + c];
        out[i] = gv / (1.0 + f32::exp(-gv)) * uv;
    }
}

/// Cubes of the element-wise kernels below: a grid-stride loop covers any length (a dispatch
/// dimension is capped at 65535).
pub const ELEM_CUBES: usize = 4096;
const ELEM_STRIDE: usize = ELEM_CUBES * 256;

/// dst[dst_off + i] = src[src_off + i] for i < len.
#[cube(launch_unchecked)]
pub fn copy_f32(src: &[f32], dst: &mut [f32], src_off: u32, dst_off: u32, len: u32) {
    let mut i = ABSOLUTE_POS;
    while i < len as usize {
        dst[dst_off as usize + i] = src[src_off as usize + i];
        i += ELEM_STRIDE;
    }
}

/// buf[off + i] = 0 for i < len.
#[cube(launch_unchecked)]
pub fn zero_f32(buf: &mut [f32], off: u32, len: u32) {
    let mut i = ABSOLUTE_POS;
    while i < len as usize {
        buf[off as usize + i] = 0.0;
        i += ELEM_STRIDE;
    }
}

/// dst[i] = W(src[i]) (a weight table computed on the device, stored in the weight type).
#[cube(launch_unchecked)]
pub fn cast_weights<W: Float>(src: &[f32], dst: &mut [W], len: u32) {
    let mut i = ABSOLUTE_POS;
    while i < len as usize {
        dst[i] = W::cast_from(src[i]);
        i += ELEM_STRIDE;
    }
}

fn elem_cubes(len: usize) -> CubeCount {
    CubeCount::Static(len.div_ceil(256).clamp(1, ELEM_CUBES) as u32, 1, 1)
}

// ---- host side -------------------------------------------------------------------------------

use crate::gpu::{Buf, Gpu};
use crate::quant::{Fmt, QTensor};
use half::f16;

/// The weight element type of a device table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WType {
    F16,
    F32,
}

/// The parts of a block-quantised matrix on the device (quant.rs layouts).
#[derive(Clone)]
pub struct QBufs {
    pub fmt: Fmt,
    pub qs: Buf,
    pub sm: Buf,
    pub d: Buf,
}

/// A weight matrix on the device: [n][r] row-major in its element type, or block-quantised (`q`,
/// then `buf` is a one-element f16 placeholder).
#[derive(Clone)]
pub struct Weights {
    pub buf: Buf,
    pub ty: WType,
    pub q: Option<QBufs>,
}

impl Weights {
    pub fn plain(buf: Buf, ty: WType) -> Self {
        Self { buf, ty, q: None }
    }
    pub fn upload(gpu: &Gpu, v: &[f32], ty: WType, conv: &mut crate::gpu::Conversion) -> Self {
        let buf = match ty {
            WType::F16 => gpu.f16s(&crate::gpu::to_f16(v, conv)),
            WType::F32 => gpu.f32s(v),
        };
        Self::plain(buf, ty)
    }
    /// An f16 matrix whose values are f16 already (gpu::tensor_f16): `upload(.., WType::F16, ..)` of their f32 copy,
    /// byte for byte, with the same account kept.
    pub fn upload_f16(gpu: &Gpu, v: &[f16], conv: &mut crate::gpu::Conversion) -> Self {
        crate::gpu::count_f16(v, conv);
        Self::plain(gpu.f16s(v), WType::F16)
    }
    /// A host matrix in its storage format, as it is.
    pub fn from_q(gpu: &Gpu, t: &QTensor) -> Self {
        match t.fmt {
            Fmt::F16 => Self::plain(gpu.f16s(&t.f16), WType::F16),
            fmt => Self {
                buf: gpu.f16s(&[f16::ZERO]),
                ty: WType::F16,
                q: Some(QBufs {
                    fmt,
                    qs: gpu.u32s(&t.qs),
                    sm: if t.sm.is_empty() {
                        gpu.u32s(&[0])
                    } else {
                        gpu.u32s(&t.sm)
                    },
                    d: gpu.f16s(&t.d),
                }),
            },
        }
    }
    pub fn fmt(&self) -> Fmt {
        self.q.as_ref().map_or(Fmt::F16, |q| q.fmt)
    }
    /// (f16 data, qs, sm, d) as kernel arguments, placeholders where the format has none.
    pub fn parts<'a>(&'a self, du: &'a Buf, dh: &'a Buf) -> (&'a Buf, &'a Buf, &'a Buf, &'a Buf) {
        match &self.q {
            Some(q) => (&self.buf, &q.qs, &q.sm, &q.d),
            None => (&self.buf, du, du, dh),
        }
    }
}

/// One implicit GEMM (see the module docs). Offsets and sizes in elements and rows.
pub struct Gemm<'a> {
    pub x: &'a Buf,
    pub w: &'a Weights,
    pub out: &'a Buf,
    pub m: usize,
    pub n: usize,
    pub ci: usize,
    pub taps: usize,
    pub dil: usize,
    pub x_off: usize,
    pub out_off: usize,
    pub bias: Option<&'a Buf>,
    pub snake: Option<(&'a Buf, &'a Buf)>,
    pub act: u32,
    pub gamma: Option<&'a Buf>,
    pub res: Option<(&'a Buf, usize)>,
    pub accumulate: bool,
    pub clamp: bool,
    /// Row stride of `out` (default `n`): a GEMM writing a column range of a wider matrix.
    pub out_ld: Option<usize>,
}

impl<'a> Gemm<'a> {
    /// A plain product: out[m][n] = x[m][ci] . w[n][ci].
    pub fn linear(x: &'a Buf, w: &'a Weights, out: &'a Buf, m: usize, n: usize, ci: usize) -> Self {
        Self {
            x,
            w,
            out,
            m,
            n,
            ci,
            taps: 1,
            dil: 1,
            x_off: 0,
            out_off: 0,
            bias: None,
            snake: None,
            act: ACT_NONE,
            gamma: None,
            res: None,
            accumulate: false,
            clamp: false,
            out_ld: None,
        }
    }

    pub fn launch(&self, gpu: &Gpu, dummy: &Buf) {
        if self.m == 0 || self.n == 0 {
            return;
        }
        let count = CubeCount::Static(self.m.div_ceil(TM) as u32, self.n.div_ceil(TN) as u32, 1);
        let dim = CubeDim::new_1d(THREADS as u32);
        let (alpha, ibeta) = self.snake.unwrap_or((dummy, dummy));
        let (res, res_off) = self.res.unwrap_or((dummy, 0));
        let bias = self.bias.unwrap_or(dummy);
        let gamma = self.gamma.unwrap_or(dummy);
        let (_, qs, qsm, qd) = self.w.parts(&gpu.du, &gpu.dh);
        let wfmt = self.w.fmt().code();
        macro_rules! go {
            ($t:ty) => {
                unsafe {
                    conv_gemm::launch_unchecked::<$t>(
                        &gpu.client,
                        count,
                        dim,
                        self.x.arg(),
                        self.w.buf.arg(),
                        qs.arg(),
                        qsm.arg(),
                        qd.arg(),
                        bias.arg(),
                        alpha.arg(),
                        ibeta.arg(),
                        gamma.arg(),
                        res.arg(),
                        self.out.arg(),
                        self.m as u32,
                        self.n as u32,
                        self.ci as u32,
                        self.taps as u32,
                        self.dil as u32,
                        self.x_off as u32,
                        self.out_off as u32,
                        self.out_ld.unwrap_or(self.n) as u32,
                        res_off as u32,
                        wfmt,
                        self.snake.is_some(),
                        self.bias.is_some(),
                        self.act,
                        self.gamma.is_some(),
                        self.res.is_some(),
                        self.accumulate,
                        self.clamp,
                    )
                }
            };
        }
        match self.w.ty {
            WType::F16 => go!(f16),
            WType::F32 => go!(f32),
        }
    }
}

pub fn rmsnorm(
    gpu: &Gpu,
    x: &Buf,
    g: &Buf,
    out: &Buf,
    rows: usize,
    dim: usize,
    x_off: usize,
    out_off: usize,
    eps: f32,
) {
    unsafe {
        rmsnorm_rows::launch_unchecked(
            &gpu.client,
            CubeCount::Static(rows as u32, 1, 1),
            CubeDim::new_1d(128),
            x.arg(),
            g.arg(),
            out.arg(),
            dim as u32,
            x_off as u32,
            out_off as u32,
            eps,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub fn swiglu(
    gpu: &Gpu,
    g: &Buf,
    u: &Buf,
    out: &Buf,
    rows: usize,
    width: usize,
    stride: usize,
    g_off: usize,
    u_off: usize,
) {
    let total = rows * width;
    unsafe {
        swiglu_rows::launch_unchecked(
            &gpu.client,
            CubeCount::Static(total.div_ceil(256) as u32, 1, 1),
            CubeDim::new_1d(256),
            g.arg(),
            u.arg(),
            out.arg(),
            width as u32,
            stride as u32,
            g_off as u32,
            u_off as u32,
            total as u32,
        )
    }
}

pub fn copy(gpu: &Gpu, src: &Buf, dst: &Buf, src_off: usize, dst_off: usize, len: usize) {
    if len == 0 {
        return;
    }
    unsafe {
        copy_f32::launch_unchecked(
            &gpu.client,
            elem_cubes(len),
            CubeDim::new_1d(256),
            src.arg(),
            dst.arg(),
            src_off as u32,
            dst_off as u32,
            len as u32,
        )
    }
}

pub fn zero(gpu: &Gpu, buf: &Buf, off: usize, len: usize) {
    if len == 0 {
        return;
    }
    unsafe {
        zero_f32::launch_unchecked(
            &gpu.client,
            elem_cubes(len),
            CubeDim::new_1d(256),
            buf.arg(),
            off as u32,
            len as u32,
        )
    }
}

/// A device-computed f32 table stored as weights of type `ty`.
pub fn to_weights(gpu: &Gpu, src: &Buf, ty: WType) -> Weights {
    match ty {
        WType::F32 => Weights::plain(src.clone(), ty),
        WType::F16 => {
            let dst = gpu.f16s(&vec![f16::ZERO; src.len]);
            unsafe {
                cast_weights::launch_unchecked::<f16>(
                    &gpu.client,
                    elem_cubes(src.len),
                    CubeDim::new_1d(256),
                    src.arg(),
                    dst.arg(),
                    src.len as u32,
                )
            }
            Weights::plain(dst, ty)
        }
    }
}
