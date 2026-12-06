//! THE QWEN3 DECODER STACK on the GPU, shared by the TTS talker and code predictor (talker.rs) and
//! the ASR text decoder (qwen3-asr-gpu): q/k RMSNorm, GQA attention over heads of 128, SwiGLU, RoPE,
//! each net's widths its checkpoint config's ([`Dims`]: 0.6B hidden 1024 / SwiGLU 3072, 1.7B 2048 /
//! 6144, 16 q / 8 kv heads both). Weights in any of quant.rs's formats (f16, q8_0, q4k), one per tensor.
//!
//! A layer over one or two rows (a decode step) runs as norm-fused matvecs, over many rows (a
//! prefill) as RMSNorm + tiled GEMMs. Every buffer a launch reads or writes is the caller's
//! ([`Bufs`]): the talker and the ASR decoder each keep their own scratch and decode state.

use std::collections::HashMap;

use anyhow::Result;
use cubecl::prelude::*;

use crate::gemm::{self, Gemm, Weights};
use crate::gpu::{Buf, Gpu, tensor_f32};
use crate::kernels::{self, BLOCK};
use crate::quant::{Fmt, QTensor, Recipe, read_weight};
use crate::rotate::{Rot, folded_norm, rotated};

/// The attention kernels' head width: one cube of BLOCK units a head (kernels.rs qk_norm_rope, attention).
pub const HEAD_DIM: usize = BLOCK;
/// Vector width of the matvec loads (4 x f16 = 8 bytes; WGSL caps vectors at 4).
pub const VEC: usize = 4;

/// One decoder net's widths, read from its checkpoint's config (the one source of every dimension).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dims {
    pub hidden: usize,
    pub inter: usize,
    pub heads: usize,
    pub kv_heads: usize,
    pub eps: f32,
}

impl Dims {
    /// The config's values, checked against what the kernels assume: heads of HEAD_DIM, whole kv groups, widths the
    /// vector loads and the 256-wide row kernels divide.
    pub fn new(hidden: usize, inter: usize, heads: usize, kv_heads: usize, head_dim: usize, eps: f64) -> Result<Self> {
        if head_dim != HEAD_DIM {
            anyhow::bail!("heads of {head_dim}: the attention kernels run heads of {HEAD_DIM}");
        }
        if kv_heads == 0 || heads % kv_heads != 0 {
            anyhow::bail!("{heads} q heads over {kv_heads} kv heads");
        }
        if hidden % 256 != 0 || inter % 256 != 0 {
            anyhow::bail!("hidden {hidden} / intermediate {inter}: multiples of 256 only");
        }
        Ok(Self { hidden, inter, heads, kv_heads, eps: eps as f32 })
    }

    /// Width of the attention output (q heads x HEAD_DIM).
    pub fn attn(&self) -> usize {
        self.heads * HEAD_DIM
    }

    /// Width of the fused q | k | v row.
    pub fn qkv(&self) -> usize {
        (self.heads + 2 * self.kv_heads) * HEAD_DIM
    }
}

/// Host tables quantised so far, by (tensor name, format): a process loading many recipes
/// quantises each tensor once per format.
pub type QCache = std::sync::Mutex<HashMap<(String, Fmt), QTensor>>;

/// Rows [row0, row0 + rows) of a fused matrix, in one format.
pub struct Seg {
    pub w: Weights,
    pub row0: usize,
    pub rows: usize,
}

pub struct Layer {
    /// q | k | v rows (one segment when they share a format: the fused launch).
    pub qkv: Vec<Seg>,
    pub o: Weights,
    pub gate: Weights,
    pub up: Weights,
    pub down: Weights,
    pub g_in: Buf,
    pub g_post: Buf,
    pub qn: Buf,
    pub kn: Buf,
    pub kc: Buf,
    pub vc: Buf,
}

pub struct Net {
    pub layers: Vec<Layer>,
    pub norm: Buf,
    pub max_pos: usize,
    pub dims: Dims,
}

/// The caller's buffers a layer runs on: the residual stream `x` (rows of dims.hidden), its scratch,
/// the RoPE tables and the device state whose ST_POS (kernels.rs) is the first row's position.
pub struct Bufs<'a> {
    pub x: &'a Buf,
    pub xn: &'a Buf,
    pub qkv: &'a Buf,
    pub q: &'a Buf,
    pub attn: &'a Buf,
    pub gate: &'a Buf,
    pub up: &'a Buf,
    pub act: &'a Buf,
    pub cos: &'a Buf,
    pub sin: &'a Buf,
    pub st: &'a Buf,
}

/// Where the weights come from: a checkpoint (plain or quantised) and, for a plain one, the recipe
/// that quantises it now.
pub struct Source<'a> {
    pub st: &'a safetensors::SafeTensors<'a>,
    pub recipe: Option<&'a Recipe>,
    pub cache: Option<&'a QCache>,
    pub rot: Option<&'a Rot>,
}

impl Source<'_> {
    /// A plain f32 vector (norm gain, bias): a folded norm gain is ones, a rotated bias rotated.
    pub fn vector(&self, name: &str) -> Result<Vec<f32>> {
        let v = tensor_f32(self.st, name)?;
        Ok(match self.rot {
            Some(_) if folded_norm(name) => vec![1.0; v.len()],
            Some(rot) => rotated(self.st, name, rot)?.unwrap_or(v),
            None => v,
        })
    }

    pub fn get(&self, name: &str) -> Result<QTensor> {
        let q = match self.rot {
            Some(rot) if self.st.tensor(name).is_ok() => match rotated(self.st, name, rot)? {
                Some(v) => {
                    let fmt = self.recipe.and_then(|r| r.fmt_of(name)).unwrap_or(Fmt::F16);
                    let key = (
                        format!(
                            "rot{}:{name}",
                            self.recipe.and_then(|r| r.rotate).unwrap_or(0)
                        ),
                        fmt,
                    );
                    let hit = self
                        .cache
                        .and_then(|c| c.lock().unwrap().get(&key).cloned());
                    match hit {
                        Some(q) => q,
                        None => {
                            let shape = self.st.tensor(name)?.shape().to_vec();
                            let q = QTensor::quantize(&v, shape[0], shape[1], fmt)?;
                            if let Some(c) = self.cache {
                                c.lock().unwrap().insert(key, q.clone());
                            }
                            q
                        }
                    }
                }
                None => read_weight(self.st, name, self.recipe, self.cache)?,
            },
            _ => read_weight(self.st, name, self.recipe, self.cache)?,
        };
        // QWEN_TTS_FAKEQUANT=1: the quantised values decoded on the host and run as f16, the check
        // that the GPU's block decode computes exactly what the host format holds.
        if q.fmt != Fmt::F16 && std::env::var("QWEN_TTS_FAKEQUANT").is_ok_and(|v| v == "1") {
            return QTensor::quantize(&q.dequant(), q.n, q.k, Fmt::F16);
        }
        Ok(q)
    }
}

/// `layers` decoder layers under `prefix` ("<prefix>.layers.<i>.*", "<prefix>.norm.weight"), each
/// with a KV cache of `max_pos` positions, of widths `dims`. `bytes` grows by the matrices' stored size.
pub fn load_net(
    gpu: &Gpu,
    src: &Source,
    prefix: &str,
    layers: usize,
    max_pos: usize,
    dims: Dims,
    bytes: &mut usize,
) -> Result<Net> {
    let st = src.st;
    let mut out = Vec::with_capacity(layers);
    for i in 0..layers {
        let p = format!("{prefix}.layers.{i}");
        let mut up = |n: &str| -> Result<QTensor> {
            let q = src.get(&format!("{p}.{n}.weight"))?;
            *bytes += q.bytes();
            Ok(q)
        };
        let (q, k, v) = (
            up("self_attn.q_proj")?,
            up("self_attn.k_proj")?,
            up("self_attn.v_proj")?,
        );
        let mut qkv = Vec::new();
        if q.fmt == k.fmt && k.fmt == v.fmt {
            let mut all = q;
            all.append(&k)?;
            all.append(&v)?;
            qkv.push(Seg {
                rows: all.n,
                w: Weights::from_q(gpu, &all),
                row0: 0,
            });
        } else {
            let mut row0 = 0;
            for t in [&q, &k, &v] {
                qkv.push(Seg {
                    w: Weights::from_q(gpu, t),
                    row0,
                    rows: t.n,
                });
                row0 += t.n;
            }
        }
        let qkv_rows: usize = qkv.iter().map(|s| s.rows).sum();
        if qkv_rows != dims.qkv() {
            anyhow::bail!("{p}: q|k|v of {qkv_rows} rows; the config's heads make {}", dims.qkv());
        }
        let cache = dims.kv_heads * max_pos * HEAD_DIM;
        let o = Weights::from_q(gpu, &up("self_attn.o_proj")?);
        let gate = Weights::from_q(gpu, &up("mlp.gate_proj")?);
        let upw = Weights::from_q(gpu, &up("mlp.up_proj")?);
        let down = Weights::from_q(gpu, &up("mlp.down_proj")?);
        out.push(Layer {
            qkv,
            o,
            gate,
            up: upw,
            down,
            g_in: gpu.f32s(&src.vector(&format!("{p}.input_layernorm.weight"))?),
            g_post: gpu.f32s(&src.vector(&format!("{p}.post_attention_layernorm.weight"))?),
            qn: gpu.f32s(&tensor_f32(st, &format!("{p}.self_attn.q_norm.weight"))?),
            kn: gpu.f32s(&tensor_f32(st, &format!("{p}.self_attn.k_norm.weight"))?),
            kc: gpu.zeros(cache),
            vc: gpu.zeros(cache),
        });
    }
    Ok(Net {
        layers: out,
        norm: gpu.f32s(&src.vector(&format!("{prefix}.norm.weight"))?),
        max_pos,
        dims,
    })
}

/// out[m * out_ld + out_off + n] (+)= xn[m] . w[w_off + n*k ..] for n < n_out (xn = rmsnorm(x) * g
/// when `norm`, with `eps`). An f16 table written densely takes the original vector kernel (bit-identical to
/// the stack before quantisation); every other case the format-generic one. `site` names the launch site for the
/// variant selection (mv2::selected: qkv, o, down, head).
#[allow(clippy::too_many_arguments)]
pub fn mv(
    gpu: &Gpu,
    x: &Buf,
    w: &Weights,
    g: &Buf,
    out: &Buf,
    k: usize,
    n_out: usize,
    rows: usize,
    w_off: usize,
    norm: bool,
    acc: bool,
    out_ld: usize,
    out_off: usize,
    site: &str,
    eps: f32,
) {
    let c = &gpu.client;
    // NEURAEDIT N2: the variant family when NEURAWEAVE_MV names one, or the default where it is bit-identical
    // (mv2::DEFAULT_VARIANT); the old kernels otherwise.
    if let Some(v) = crate::mv2::selected(gpu, site, n_out, w.fmt()) {
        crate::mv2::mv(gpu, v, x, w, g, out, k, n_out, rows, w_off, norm, acc, out_ld, out_off, eps);
        return;
    }
    if w.q.is_none() && out_ld == n_out && out_off == 0 {
        unsafe {
            kernels::matvec::launch_unchecked(
                c,
                CubeCount::Static(n_out as u32, 1, 1),
                CubeDim::new_1d(BLOCK as u32),
                VEC,
                x.arg(),
                w.buf.arg(),
                g.arg(),
                out.arg(),
                (k / VEC) as u32,
                n_out as u32,
                rows as u32,
                (w_off / VEC) as u32,
                eps,
                norm,
                acc,
            )
        }
        return;
    }
    let (wf, qs, sm, qd) = w.parts(&gpu.du, &gpu.dh);
    unsafe {
        kernels::matvec_q::launch_unchecked(
            c,
            CubeCount::Static(n_out as u32, 1, 1),
            CubeDim::new_1d(BLOCK as u32),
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
        )
    }
}

/// q/k norm + RoPE + cache write, then attention, for `rows` rows at positions
/// (st[POS] if `dynamic`) + pos0 + m.
pub fn attend(gpu: &Gpu, b: &Bufs, net: &Net, l: &Layer, rows: usize, pos0: usize, dynamic: bool) {
    let c = &gpu.client;
    let d = &net.dims;
    unsafe {
        kernels::qk_norm_rope::launch_unchecked(
            c,
            CubeCount::Static((d.heads + d.kv_heads) as u32, rows as u32, 1),
            CubeDim::new_1d(BLOCK as u32),
            b.qkv.arg(),
            l.qn.arg(),
            l.kn.arg(),
            b.cos.arg(),
            b.sin.arg(),
            b.q.arg(),
            l.kc.arg(),
            l.vc.arg(),
            b.st.arg(),
            d.heads as u32,
            d.kv_heads as u32,
            pos0 as u32,
            net.max_pos as u32,
            d.eps,
            dynamic,
        );
        kernels::attention::launch_unchecked(
            c,
            CubeCount::Static(d.heads as u32, rows as u32, 1),
            CubeDim::new_1d(BLOCK as u32),
            b.q.arg(),
            l.kc.arg(),
            l.vc.arg(),
            b.attn.arg(),
            b.st.arg(),
            d.heads as u32,
            d.kv_heads as u32,
            pos0 as u32,
            net.max_pos as u32,
            net.max_pos,
            dynamic,
        );
    }
}

/// One layer over one or two rows (decode): norm-fused matvecs.
pub fn layer_step(
    gpu: &Gpu,
    b: &Bufs,
    net: &Net,
    l: &Layer,
    rows: usize,
    pos0: usize,
    dynamic: bool,
) {
    let d = &net.dims;
    let (hidden, inter, eps) = (d.hidden, d.inter, d.eps);
    for seg in &l.qkv {
        mv(
            gpu, b.x, &seg.w, &l.g_in, b.qkv, hidden, seg.rows, rows, 0, true, false, d.qkv(), seg.row0, "qkv", eps,
        );
    }
    attend(gpu, b, net, l, rows, pos0, dynamic);
    mv(
        gpu,
        b.attn,
        &l.o,
        &l.g_in,
        b.x,
        d.attn(),
        hidden,
        rows,
        0,
        false,
        true,
        hidden,
        0,
        "o",
        eps,
    );
    let c = &gpu.client;
    if let Some(v) = crate::mv2::selected_swiglu(gpu, inter, l.gate.fmt(), l.up.fmt()) {
        crate::mv2::swiglu(gpu, v, b.x, &l.gate, &l.up, &l.g_post, b.act, hidden, inter, rows, eps);
    } else if l.gate.q.is_none() && l.up.q.is_none() {
        unsafe {
            kernels::matvec_swiglu::launch_unchecked(
                c,
                CubeCount::Static(inter as u32, 1, 1),
                CubeDim::new_1d(BLOCK as u32),
                VEC,
                b.x.arg(),
                l.gate.buf.arg(),
                l.up.buf.arg(),
                l.g_post.arg(),
                b.act.arg(),
                (hidden / VEC) as u32,
                inter as u32,
                rows as u32,
                eps,
            );
        }
    } else {
        let (gf, gq, gsm, gd) = l.gate.parts(&gpu.du, &gpu.dh);
        let (uf, uq, usm, ud) = l.up.parts(&gpu.du, &gpu.dh);
        unsafe {
            kernels::matvec_swiglu_q::launch_unchecked(
                c,
                CubeCount::Static(inter as u32, 1, 1),
                CubeDim::new_1d(BLOCK as u32),
                b.x.arg(),
                gf.arg(),
                gq.arg(),
                gsm.arg(),
                gd.arg(),
                uf.arg(),
                uq.arg(),
                usm.arg(),
                ud.arg(),
                l.g_post.arg(),
                b.act.arg(),
                hidden as u32,
                inter as u32,
                rows as u32,
                eps,
                l.gate.fmt().code(),
                l.up.fmt().code(),
            );
        }
    }
    mv(
        gpu, b.act, &l.down, &l.g_in, b.x, inter, hidden, rows, 0, false, true, hidden, 0, "down", eps,
    );
}

/// One layer over many rows (a prefill) at positions st[POS]..: RMSNorm, then tiled GEMMs.
pub fn layer_rows(gpu: &Gpu, dummy: &Buf, b: &Bufs, net: &Net, l: &Layer, rows: usize) {
    let d = &net.dims;
    let (hidden, inter, eps) = (d.hidden, d.inter, d.eps);
    gemm::rmsnorm(gpu, b.x, &l.g_in, b.xn, rows, hidden, 0, 0, eps);
    for seg in &l.qkv {
        Gemm {
            out_off: seg.row0,
            out_ld: Some(d.qkv()),
            ..Gemm::linear(b.xn, &seg.w, b.qkv, rows, seg.rows, hidden)
        }
        .launch(gpu, dummy);
    }
    attend(gpu, b, net, l, rows, 0, true);
    Gemm {
        accumulate: true,
        ..Gemm::linear(b.attn, &l.o, b.x, rows, hidden, d.attn())
    }
    .launch(gpu, dummy);
    gemm::rmsnorm(gpu, b.x, &l.g_post, b.xn, rows, hidden, 0, 0, eps);
    Gemm::linear(b.xn, &l.gate, b.gate, rows, inter, hidden).launch(gpu, dummy);
    Gemm::linear(b.xn, &l.up, b.up, rows, inter, hidden).launch(gpu, dummy);
    gemm::swiglu(gpu, b.gate, b.up, b.act, rows, inter, inter, 0, 0);
    Gemm {
        accumulate: true,
        ..Gemm::linear(b.act, &l.down, b.x, rows, hidden, inter)
    }
    .launch(gpu, dummy);
}
