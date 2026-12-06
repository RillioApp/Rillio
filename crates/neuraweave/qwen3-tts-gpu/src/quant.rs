//! Block-quantised weights: the formats, the host quantiser, the recipe that picks a format per
//! tensor kind, and the safetensors layout a quantised checkpoint is stored in.
//!
//! Formats (a weight matrix is [n][k] row-major, blocks run along k inside a row):
//! - `q8_0`: GGML's q8_0. Blocks of 32: one f16 scale d, 32 signed 8-bit q; w = d * q. 8.5 bits per
//!   weight. GPU layout: `qs` u32 [n][k/4] (byte j of a word = element 4i+j, stored as q + 128, so the
//!   kernel needs no sign extension), `d` f16 [n][k/32].
//! - `q4k`: GGML's q4_K structure: super-blocks of 256 = 8 sub-blocks of 32, each sub-block its own
//!   scale and min, w = d * sc * q - dmin * m, q in 0..15, d and dmin f16 per super-block. ONE
//!   difference: sc and m are 8-bit here (q4_K packs them in 6 bits), so 4.625 bits per weight
//!   instead of 4.5, with finer sub-scales and a plain byte decode. GPU layout: `qs` u32 [n][k/8]
//!   (nibble j = element 8i+j), `sm` u32 [n][k/256*4] (bytes 0..7 the sub-scales, 8..15 the mins),
//!   `d` f16 [n][k/256*2] = (d, dmin).
//! - `f16`: the unquantised path (the checkpoint's bf16 is exact in f16 for normal values).
//!
//! The quantiser is the plain (no importance matrix) least-squares fit GGML's make_qkx2_quants does
//! for q4_K: candidate inverse scales around 15 / (max - min), each followed by a least-squares
//! solve for (scale, min) given the rounded q, the lowest squared error kept.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use half::f16;
use safetensors::{Dtype, SafeTensors};

use crate::gpu::tensor_f32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Fmt {
    F16,
    Q8_0,
    Q4K,
}

/// Comptime format codes the kernels branch on.
pub const FMT_F16: u32 = 0;
pub const FMT_Q8: u32 = 1;
pub const FMT_Q4K: u32 = 2;

impl Fmt {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "f16" => Self::F16,
            "q8_0" | "q8" => Self::Q8_0,
            "q4k" | "q4" | "q4_k" => Self::Q4K,
            other => bail!("format {other}: f16 | q8_0 | q4k"),
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::F16 => "f16",
            Self::Q8_0 => "q8_0",
            Self::Q4K => "q4k",
        }
    }
    pub fn code(self) -> u32 {
        match self {
            Self::F16 => FMT_F16,
            Self::Q8_0 => FMT_Q8,
            Self::Q4K => FMT_Q4K,
        }
    }
    /// Stored bits per weight.
    pub fn bits(self) -> f64 {
        match self {
            Self::F16 => 16.0,
            Self::Q8_0 => 8.5,
            Self::Q4K => 4.625,
        }
    }
    /// The block length along k a row must be a multiple of.
    pub fn block(self) -> usize {
        match self {
            Self::F16 => 1,
            Self::Q8_0 => 32,
            Self::Q4K => 256,
        }
    }
}

/// A weight matrix on the host in its storage format. Rows concatenate (blocks never cross a row).
#[derive(Clone, Debug)]
pub struct QTensor {
    pub fmt: Fmt,
    pub n: usize,
    pub k: usize,
    pub f16: Vec<f16>,
    pub qs: Vec<u32>,
    pub sm: Vec<u32>,
    pub d: Vec<f16>,
}

impl QTensor {
    pub fn quantize(v: &[f32], n: usize, k: usize, fmt: Fmt) -> Result<Self> {
        if v.len() != n * k {
            bail!("{} values for [{n}][{k}]", v.len());
        }
        if k % fmt.block() != 0 {
            bail!(
                "row length {k} is not a multiple of {}'s block {}",
                fmt.name(),
                fmt.block()
            );
        }
        let mut t = Self {
            fmt,
            n,
            k,
            f16: Vec::new(),
            qs: Vec::new(),
            sm: Vec::new(),
            d: Vec::new(),
        };
        match fmt {
            Fmt::F16 => t.f16 = v.iter().map(|&x| f16::from_f32(x)).collect(),
            Fmt::Q8_0 => {
                let blocks = v.len() / 32;
                t.qs = vec![0; v.len() / 4];
                t.d = vec![f16::ZERO; blocks];
                par_chunks(
                    blocks,
                    |b0, b1, qs: &mut [u32], d: &mut [f16]| {
                        for b in b0..b1 {
                            let x = &v[b * 32..b * 32 + 32];
                            let (dq, q) = q8_block(x);
                            d[b - b0] = dq;
                            for w in 0..8 {
                                let mut word = 0u32;
                                for j in 0..4 {
                                    word |= ((q[w * 4 + j] as i32 + 128) as u32) << (8 * j);
                                }
                                qs[(b - b0) * 8 + w] = word;
                            }
                        }
                    },
                    &mut t.qs,
                    8,
                    &mut t.d,
                    1,
                );
            }
            Fmt::Q4K => {
                let supers = v.len() / 256;
                t.qs = vec![0; v.len() / 8];
                t.sm = vec![0; supers * 4];
                t.d = vec![f16::ZERO; supers * 2];
                let mut packed = vec![0u32; supers * 32 + supers * 4];
                // One buffer per super-block for the parallel pass: 32 words of nibbles + 4 of sm.
                par_chunks(
                    supers,
                    |s0, s1, out: &mut [u32], dd: &mut [f16]| {
                        for s in s0..s1 {
                            let x = &v[s * 256..s * 256 + 256];
                            let (d, dmin, sc, mn, q) = q4k_super(x);
                            let o = (s - s0) * 36;
                            for w in 0..32 {
                                let mut word = 0u32;
                                for j in 0..8 {
                                    word |= (q[w * 8 + j] as u32) << (4 * j);
                                }
                                out[o + w] = word;
                            }
                            for w in 0..2 {
                                out[o + 32 + w] =
                                    u32::from_le_bytes(sc[w * 4..w * 4 + 4].try_into().unwrap());
                                out[o + 34 + w] =
                                    u32::from_le_bytes(mn[w * 4..w * 4 + 4].try_into().unwrap());
                            }
                            dd[(s - s0) * 2] = d;
                            dd[(s - s0) * 2 + 1] = dmin;
                        }
                    },
                    &mut packed,
                    36,
                    &mut t.d,
                    2,
                );
                for s in 0..supers {
                    t.qs[s * 32..s * 32 + 32].copy_from_slice(&packed[s * 36..s * 36 + 32]);
                    t.sm[s * 4..s * 4 + 4].copy_from_slice(&packed[s * 36 + 32..s * 36 + 36]);
                }
            }
        }
        Ok(t)
    }

    /// Element `i` (flat index into [n][k]) as f32: the decode every kernel does.
    pub fn get(&self, i: usize) -> f32 {
        match self.fmt {
            Fmt::F16 => self.f16[i].to_f32(),
            Fmt::Q8_0 => {
                let b = (self.qs[i / 4] >> (8 * (i % 4))) & 0xff;
                self.d[i / 32].to_f32() * (b as f32 - 128.0)
            }
            Fmt::Q4K => {
                let q = (self.qs[i / 8] >> (4 * (i % 8))) & 0xf;
                let s = i / 256;
                let j = (i / 32) % 8;
                let sc = (self.sm[s * 4 + j / 4] >> (8 * (j % 4))) & 0xff;
                let mn = (self.sm[s * 4 + 2 + j / 4] >> (8 * (j % 4))) & 0xff;
                self.d[s * 2].to_f32() * sc as f32 * q as f32
                    - self.d[s * 2 + 1].to_f32() * mn as f32
            }
        }
    }

    pub fn dequant_rows(&self, rows: &[u32]) -> Vec<f32> {
        let mut out = Vec::with_capacity(rows.len() * self.k);
        for &r in rows {
            let r = r as usize * self.k;
            out.extend((r..r + self.k).map(|i| self.get(i)));
        }
        out
    }

    pub fn dequant(&self) -> Vec<f32> {
        (0..self.n * self.k).map(|i| self.get(i)).collect()
    }

    /// Rows of `other` appended (same format and row length).
    pub fn append(&mut self, other: &QTensor) -> Result<()> {
        if other.fmt != self.fmt || other.k != self.k {
            bail!(
                "append: {:?}/{} onto {:?}/{}",
                other.fmt,
                other.k,
                self.fmt,
                self.k
            );
        }
        self.n += other.n;
        self.f16.extend_from_slice(&other.f16);
        self.qs.extend_from_slice(&other.qs);
        self.sm.extend_from_slice(&other.sm);
        self.d.extend_from_slice(&other.d);
        Ok(())
    }

    pub fn bytes(&self) -> usize {
        self.f16.len() * 2 + self.qs.len() * 4 + self.sm.len() * 4 + self.d.len() * 2
    }
}

/// Splits `blocks` work items over the machine's threads; `a` holds `aw` and `b` holds `bw`
/// elements per item.
fn par_chunks<A: Send, B: Send>(
    blocks: usize,
    f: impl Fn(usize, usize, &mut [A], &mut [B]) + Sync,
    a: &mut [A],
    aw: usize,
    b: &mut [B],
    bw: usize,
) {
    let threads = std::thread::available_parallelism().map_or(8, |n| n.get());
    let per = blocks.div_ceil(threads).max(1);
    std::thread::scope(|sc| {
        let mut ar = a;
        let mut br = b;
        let mut s0 = 0;
        while s0 < blocks {
            let s1 = (s0 + per).min(blocks);
            let (ah, at) = std::mem::take(&mut ar).split_at_mut((s1 - s0) * aw);
            let (bh, bt) = std::mem::take(&mut br).split_at_mut((s1 - s0) * bw);
            ar = at;
            br = bt;
            let f = &f;
            sc.spawn(move || f(s0, s1, ah, bh));
            s0 = s1;
        }
    });
}

fn q8_block(x: &[f32]) -> (f16, [i8; 32]) {
    let amax = x.iter().fold(0f32, |m, v| m.max(v.abs()));
    let d = f16::from_f32(amax / 127.0);
    let df = d.to_f32();
    let id = if df > 0.0 { 1.0 / df } else { 0.0 };
    let mut q = [0i8; 32];
    for (o, &v) in q.iter_mut().zip(x) {
        *o = (v * id).round().clamp(-127.0, 127.0) as i8;
    }
    (d, q)
}

/// Least-squares (scale, min) of one 32-value sub-block for q in 0..=15: x ~ scale * q - min.
fn fit_sub(x: &[f32]) -> (f32, f32) {
    let mut lo = x.iter().fold(f32::INFINITY, |m, &v| m.min(v));
    let hi = x.iter().fold(f32::NEG_INFINITY, |m, &v| m.max(v));
    if lo > 0.0 {
        lo = 0.0;
    }
    if hi <= lo {
        return (0.0, -lo);
    }
    let n = x.len() as f32;
    let err_of = |a: f32, b: f32| -> f32 {
        let inv = if a > 0.0 { 1.0 / a } else { 0.0 };
        x.iter()
            .map(|&v| {
                let q = ((v - b) * inv).round().clamp(0.0, 15.0);
                (a * q + b - v).powi(2)
            })
            .sum()
    };
    let mut best = ((hi - lo) / 15.0, lo);
    let mut best_err = err_of(best.0, best.1);
    for is in 0..=20 {
        let iscale = (15.0 - 1.0 + 0.1 * is as f32) / (hi - lo);
        let (mut sl, mut sl2, mut sxl, mut sx) = (0f32, 0f32, 0f32, 0f32);
        for &v in x {
            let l = (iscale * (v - lo)).round().clamp(0.0, 15.0);
            sl += l;
            sl2 += l * l;
            sxl += v * l;
            sx += v;
        }
        let det = n * sl2 - sl * sl;
        if det <= 0.0 {
            continue;
        }
        let mut a = (n * sxl - sl * sx) / det;
        let mut b = (sl2 * sx - sl * sxl) / det;
        if b > 0.0 {
            b = 0.0;
            a = sxl / sl2;
        }
        if a <= 0.0 {
            continue;
        }
        let e = err_of(a, b);
        if e < best_err {
            best_err = e;
            best = (a, b);
        }
    }
    (best.0, -best.1)
}

#[allow(clippy::type_complexity)]
fn q4k_super(x: &[f32]) -> (f16, f16, [u8; 8], [u8; 8], [u8; 256]) {
    let mut scales = [0f32; 8];
    let mut mins = [0f32; 8];
    for j in 0..8 {
        let (s, m) = fit_sub(&x[j * 32..j * 32 + 32]);
        scales[j] = s;
        mins[j] = m.max(0.0);
    }
    let smax = scales.iter().fold(0f32, |a, &b| a.max(b));
    let mmax = mins.iter().fold(0f32, |a, &b| a.max(b));
    let d = f16::from_f32(smax / 255.0);
    let dmin = f16::from_f32(mmax / 255.0);
    let (df, dmf) = (d.to_f32(), dmin.to_f32());
    let mut sc = [0u8; 8];
    let mut mn = [0u8; 8];
    let mut q = [0u8; 256];
    for j in 0..8 {
        sc[j] = if df > 0.0 {
            (scales[j] / df).round().clamp(0.0, 255.0) as u8
        } else {
            0
        };
        mn[j] = if dmf > 0.0 {
            (mins[j] / dmf).round().clamp(0.0, 255.0) as u8
        } else {
            0
        };
        let a = df * sc[j] as f32;
        let b = dmf * mn[j] as f32;
        let inv = if a > 0.0 { 1.0 / a } else { 0.0 };
        for i in 0..32 {
            let v = x[j * 32 + i];
            q[j * 32 + i] = ((v + b) * inv).round().clamp(0.0, 15.0) as u8;
        }
    }
    (d, dmin, sc, mn, q)
}

// ---- tensor kinds and the recipe ----------------------------------------------------------------

/// Every quantisable tensor kind of the talker checkpoint (the codec decoder is not in here: it
/// stays f16).
pub const KINDS: &[&str] = &[
    "talker.attn_q",
    "talker.attn_k",
    "talker.attn_v",
    "talker.attn_o",
    "talker.mlp_gate",
    "talker.mlp_up",
    "talker.mlp_down",
    "pred.attn_q",
    "pred.attn_k",
    "pred.attn_v",
    "pred.attn_o",
    "pred.mlp_gate",
    "pred.mlp_up",
    "pred.mlp_down",
    "codec_head",
    "pred_heads",
    "codec_emb",
    "pred_emb",
    "text_emb",
    "text_proj",
];

/// Every quantisable tensor kind of the Qwen3-ASR checkpoint (qwen3-asr-gpu): the text decoder's
/// layers (`dec.*`, the TTS talker's shapes), its lm_head (tied to the input embedding: one table),
/// the audio encoder's layers (`enc.*`; q, k and v are one kind: they run as one fused GEMM with one
/// bias) and its output projections. The conv stem and conv_out stay f16 (their weights are
/// reordered at load, across quantisation blocks).
pub const ASR_KINDS: &[&str] = &[
    "dec.attn_q",
    "dec.attn_k",
    "dec.attn_v",
    "dec.attn_o",
    "dec.mlp_gate",
    "dec.mlp_up",
    "dec.mlp_down",
    "lm_head",
    "enc.attn_qkv",
    "enc.attn_o",
    "enc.fc1",
    "enc.fc2",
    "enc_proj",
];

fn known_kind(k: &str) -> bool {
    KINDS.contains(&k) || ASR_KINDS.contains(&k)
}

/// The ASR kind of a checkpoint tensor name (`thinker.*`), None for the rest.
fn asr_kind_of(name: &str) -> Option<&'static str> {
    let pick = |k: String| ASR_KINDS.iter().copied().find(|c| *c == k);
    if let Some(r) = name.strip_prefix("thinker.model.layers.") {
        let rest = r.split_once('.')?.1;
        let k = match rest {
            "self_attn.q_proj.weight" => "attn_q",
            "self_attn.k_proj.weight" => "attn_k",
            "self_attn.v_proj.weight" => "attn_v",
            "self_attn.o_proj.weight" => "attn_o",
            "mlp.gate_proj.weight" => "mlp_gate",
            "mlp.up_proj.weight" => "mlp_up",
            "mlp.down_proj.weight" => "mlp_down",
            _ => return None,
        };
        return pick(format!("dec.{k}"));
    }
    if let Some(r) = name.strip_prefix("thinker.audio_tower.layers.") {
        let rest = r.split_once('.')?.1;
        let k = match rest {
            "self_attn.q_proj.weight" | "self_attn.k_proj.weight" | "self_attn.v_proj.weight" => {
                "attn_qkv"
            }
            "self_attn.out_proj.weight" => "attn_o",
            "fc1.weight" => "fc1",
            "fc2.weight" => "fc2",
            _ => return None,
        };
        return pick(format!("enc.{k}"));
    }
    Some(match name {
        "thinker.lm_head.weight" | "thinker.model.embed_tokens.weight" => "lm_head",
        "thinker.audio_tower.proj1.weight" | "thinker.audio_tower.proj2.weight" => "enc_proj",
        _ => return None,
    })
}

/// The kind of a checkpoint tensor name, None for tensors that are never quantised (norms, biases).
pub fn kind_of(name: &str) -> Option<&'static str> {
    if name.starts_with("thinker.") {
        return asr_kind_of(name);
    }
    let layer_kind = |rest: &str| -> Option<&'static str> {
        Some(match rest {
            "self_attn.q_proj.weight" => "attn_q",
            "self_attn.k_proj.weight" => "attn_k",
            "self_attn.v_proj.weight" => "attn_v",
            "self_attn.o_proj.weight" => "attn_o",
            "mlp.gate_proj.weight" => "mlp_gate",
            "mlp.up_proj.weight" => "mlp_up",
            "mlp.down_proj.weight" => "mlp_down",
            _ => return None,
        })
    };
    let pick = |prefix: &str, k: &str| {
        KINDS
            .iter()
            .copied()
            .find(|c| *c == format!("{prefix}.{k}"))
    };
    if let Some(r) = name.strip_prefix("talker.code_predictor.model.layers.") {
        let rest = r.split_once('.')?.1;
        return pick("pred", layer_kind(rest)?);
    }
    if let Some(r) = name.strip_prefix("talker.model.layers.") {
        let rest = r.split_once('.')?.1;
        return pick("talker", layer_kind(rest)?);
    }
    Some(match name {
        "talker.codec_head.weight" => "codec_head",
        "talker.model.codec_embedding.weight" => "codec_emb",
        "talker.model.text_embedding.weight" => "text_emb",
        "talker.text_projection.linear_fc1.weight" | "talker.text_projection.linear_fc2.weight" => {
            "text_proj"
        }
        n if n.starts_with("talker.code_predictor.lm_head.") => "pred_heads",
        n if n.starts_with("talker.code_predictor.model.codec_embedding.") => "pred_emb",
        _ => return None,
    })
}

/// The layer index of a per-layer tensor name.
pub fn layer_of(name: &str) -> Option<usize> {
    let r = name
        .strip_prefix("talker.code_predictor.model.layers.")
        .or_else(|| name.strip_prefix("talker.model.layers."))
        .or_else(|| name.strip_prefix("thinker.model.layers."))
        .or_else(|| name.strip_prefix("thinker.audio_tower.layers."))?;
    r.split_once('.')?.0.parse().ok()
}

/// "<net>.<layer>.<kind>" with a layer kind of that net (talker, pred, dec, enc).
fn is_layer_key(k: &str) -> bool {
    let p: Vec<&str> = k.split('.').collect();
    p.len() == 3
        && matches!(p[0], "talker" | "pred" | "dec" | "enc")
        && p[1].parse::<usize>().is_ok()
        && known_kind(&format!("{}.{}", p[0], p[2]))
}

/// A format per kind, optionally per layer. JSON: {"default": "q8_0", "kinds": {"talker.attn_q": "q4k", ...}}.
#[derive(Clone, Debug)]
pub struct Recipe {
    pub default: Fmt,
    pub kinds: BTreeMap<String, Fmt>,
    /// The residual-stream rotation folded in before quantising (rotate.rs), by its seed.
    pub rotate: Option<u64>,
}

impl Recipe {
    pub fn uniform(f: Fmt) -> Self {
        Self {
            default: f,
            kinds: BTreeMap::new(),
            rotate: None,
        }
    }
    pub fn fmt(&self, kind: &str) -> Fmt {
        self.kinds.get(kind).copied().unwrap_or(self.default)
    }
    /// The format of checkpoint tensor `name`: a per-layer key ("talker.5.attn_q") first, then its
    /// kind ("talker.attn_q"), then the default. None for tensors that are never quantised.
    pub fn fmt_of(&self, name: &str) -> Option<Fmt> {
        let kind = kind_of(name)?;
        if let Some(l) = layer_of(name)
            && let Some((net, k)) = kind.split_once('.')
            && let Some(f) = self.kinds.get(&format!("{net}.{l}.{k}"))
        {
            return Some(*f);
        }
        Some(self.fmt(kind))
    }
    pub fn from_json(v: &serde_json::Value) -> Result<Self> {
        let default = Fmt::parse(v.get("default").and_then(|d| d.as_str()).unwrap_or("f16"))?;
        let mut kinds = BTreeMap::new();
        if let Some(m) = v.get("kinds").and_then(|k| k.as_object()) {
            for (k, f) in m {
                if !known_kind(k) && !is_layer_key(k) {
                    bail!(
                        "unknown tensor kind {k} (kinds: {}, {})",
                        KINDS.join(", "),
                        ASR_KINDS.join(", ")
                    );
                }
                kinds.insert(k.clone(), Fmt::parse(f.as_str().context("format string")?)?);
            }
        }
        let rotate = v.get("rotate").and_then(|r| r.as_u64());
        Ok(Self {
            default,
            kinds,
            rotate,
        })
    }
    pub fn load(path: &Path) -> Result<Self> {
        Self::from_json(&serde_json::from_str(&std::fs::read_to_string(path)?)?)
    }
    /// The kinds of the model this recipe names: the ASR's when any of its keys is an ASR kind.
    pub fn family(&self) -> &'static [&'static str] {
        let asr = self.kinds.keys().any(|k| {
            ASR_KINDS.contains(&k.as_str()) || k.starts_with("dec.") || k.starts_with("enc.")
        });
        if asr { ASR_KINDS } else { KINDS }
    }
    pub fn to_json(&self) -> serde_json::Value {
        let mut kinds: serde_json::Map<String, serde_json::Value> = self
            .family()
            .iter()
            .map(|k| (k.to_string(), serde_json::Value::from(self.fmt(k).name())))
            .collect();
        for (k, f) in &self.kinds {
            if is_layer_key(k) {
                kinds.insert(k.clone(), serde_json::Value::from(f.name()));
            }
        }
        let mut v = serde_json::json!({"default": self.default.name(), "kinds": kinds});
        if let Some(s) = self.rotate {
            v["rotate"] = s.into();
        }
        v
    }
}

// ---- the weight source: a plain or quantised checkpoint, a recipe on top ------------------------

/// Suffix of a quantised tensor's parts in a safetensors file: `<name>@<fmt>.<part>`.
fn part(name: &str, fmt: Fmt, p: &str) -> String {
    format!("{name}@{}.{p}", fmt.name())
}

fn u32s(st: &SafeTensors, name: &str) -> Result<Vec<u32>> {
    let t = st.tensor(name).with_context(|| name.to_string())?;
    if t.dtype() != Dtype::U32 {
        bail!("{name}: {:?}, not U32", t.dtype());
    }
    Ok(bytemuck::pod_collect_to_vec(t.data()))
}

fn f16s(st: &SafeTensors, name: &str) -> Result<Vec<f16>> {
    let t = st.tensor(name).with_context(|| name.to_string())?;
    if t.dtype() != Dtype::F16 {
        bail!("{name}: {:?}, not F16", t.dtype());
    }
    Ok(bytemuck::pod_collect_to_vec(t.data()))
}

/// Reads weight `name` [n][k]: stored quantised (taken as it is) or plain (quantised now to the
/// recipe's format for its kind; f16 without a recipe). `cache` keeps what was quantised, keyed by
/// (name, format), so a process evaluating many recipes quantises each tensor once per format.
pub fn read_weight(
    st: &SafeTensors,
    name: &str,
    recipe: Option<&Recipe>,
    cache: Option<&std::sync::Mutex<std::collections::HashMap<(String, Fmt), QTensor>>>,
) -> Result<QTensor> {
    for fmt in [Fmt::Q8_0, Fmt::Q4K] {
        let qs = part(name, fmt, "qs");
        if st.tensor(&qs).is_ok() {
            let shape = st.tensor(&qs)?.shape().to_vec();
            let n = shape[0];
            let k = shape[1] * if fmt == Fmt::Q8_0 { 4 } else { 8 };
            return Ok(QTensor {
                fmt,
                n,
                k,
                f16: Vec::new(),
                qs: u32s(st, &qs)?,
                sm: if fmt == Fmt::Q4K {
                    u32s(st, &part(name, fmt, "sm"))?
                } else {
                    Vec::new()
                },
                d: f16s(st, &part(name, fmt, "d"))?,
            });
        }
    }
    let t = st.tensor(name).with_context(|| name.to_string())?;
    let shape = t.shape().to_vec();
    if shape.len() != 2 {
        bail!("{name}: shape {shape:?} is not a matrix");
    }
    let fmt = match recipe {
        Some(r) => r.fmt_of(name).unwrap_or(Fmt::F16),
        None => Fmt::F16,
    };
    if let Some(c) = cache
        && let Some(q) = c.lock().unwrap().get(&(name.to_string(), fmt))
    {
        return Ok(q.clone());
    }
    let q = QTensor::quantize(&tensor_f32(st, name)?, shape[0], shape[1], fmt)?;
    if let Some(c) = cache {
        c.lock().unwrap().insert((name.to_string(), fmt), q.clone());
    }
    Ok(q)
}

/// Writes the talker checkpoint under `recipe`: every kind's matrices quantised (or f16), every
/// other tensor (norms, biases) copied as it is. Returns (bytes written, per-format weight counts).
pub fn write_quantized(
    src: &Path,
    dst: &Path,
    recipe: &Recipe,
) -> Result<(u64, BTreeMap<String, usize>)> {
    write_quantized_except(src, dst, recipe, &[])
}

/// As `write_quantized`, the tensors named in `drop` left out (the ASR's input embedding when it is
/// byte-identical to the lm_head it is tied to: the loader shares one table).
pub fn write_quantized_except(
    src: &Path,
    dst: &Path,
    recipe: &Recipe,
    drop: &[&str],
) -> Result<(u64, BTreeMap<String, usize>)> {
    let ck = crate::gpu::Ckpt::open(src)?;
    let st = ck.st()?;
    let mut names: Vec<String> = st
        .names()
        .into_iter()
        .map(|s| s.to_string())
        .filter(|s| !drop.contains(&s.as_str()))
        .collect();
    names.sort();
    let mut owned: Vec<(String, Dtype, Vec<usize>, Vec<u8>)> = Vec::new();
    let mut counts = BTreeMap::new();
    for name in &names {
        let t = st.tensor(name)?;
        match kind_of(name) {
            Some(_) if t.shape().len() == 2 => {
                let fmt = recipe.fmt_of(name).unwrap_or(Fmt::F16);
                let q = read_weight(&st, name, Some(recipe), None)?;
                *counts.entry(fmt.name().to_string()).or_insert(0) += q.n * q.k;
                match fmt {
                    Fmt::F16 => owned.push((
                        name.clone(),
                        Dtype::F16,
                        vec![q.n, q.k],
                        bytemuck::cast_slice(&q.f16).to_vec(),
                    )),
                    Fmt::Q8_0 | Fmt::Q4K => {
                        let per = if fmt == Fmt::Q8_0 { 4 } else { 8 };
                        owned.push((
                            part(name, fmt, "qs"),
                            Dtype::U32,
                            vec![q.n, q.k / per],
                            bytemuck::cast_slice(&q.qs).to_vec(),
                        ));
                        if fmt == Fmt::Q4K {
                            owned.push((
                                part(name, fmt, "sm"),
                                Dtype::U32,
                                vec![q.n, q.k / 256 * 4],
                                bytemuck::cast_slice(&q.sm).to_vec(),
                            ));
                        }
                        let dw = if fmt == Fmt::Q8_0 {
                            q.k / 32
                        } else {
                            q.k / 256 * 2
                        };
                        owned.push((
                            part(name, fmt, "d"),
                            Dtype::F16,
                            vec![q.n, dw],
                            bytemuck::cast_slice(&q.d).to_vec(),
                        ));
                    }
                }
            }
            _ => owned.push((
                name.clone(),
                t.dtype(),
                t.shape().to_vec(),
                t.data().to_vec(),
            )),
        }
    }
    let views: Vec<(String, safetensors::tensor::TensorView)> = owned
        .iter()
        .map(|(n, d, s, b)| {
            Ok((
                n.clone(),
                safetensors::tensor::TensorView::new(*d, s.clone(), b)?,
            ))
        })
        .collect::<Result<_>>()?;
    let mut meta = std::collections::HashMap::new();
    meta.insert("recipe".to_string(), recipe.to_json().to_string());
    meta.insert(
        "format".to_string(),
        "qwen3-tts-gpu quantised talker: <name>@q8_0.{qs,d}, <name>@q4k.{qs,sm,d}; see quant.rs"
            .to_string(),
    );
    safetensors::serialize_to_file(views, Some(meta), dst)?;
    Ok((std::fs::metadata(dst)?.len(), counts))
}

/// Weight bytes of the talker under `recipe` (quantised matrices + everything else as stored),
/// computed from shapes alone.
pub fn recipe_bytes(st: &SafeTensors, recipe: &Recipe) -> (f64, f64) {
    let (mut bytes, mut weights) = (0f64, 0f64);
    for (name, t) in st.tensors() {
        let numel: usize = t.shape().iter().product();
        match kind_of(&name) {
            Some(_) if t.shape().len() == 2 => {
                bytes += numel as f64 * recipe.fmt_of(&name).unwrap_or(Fmt::F16).bits() / 8.0;
                weights += numel as f64;
            }
            _ => bytes += t.data().len() as f64,
        }
    }
    (bytes, weights)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| ((i as f32 * 0.7311).sin() * 0.05 + (i as f32 * 0.013).cos() * 0.01))
            .collect()
    }

    #[test]
    fn q8_roundtrip_error_is_half_a_step() {
        let v = data(4 * 256);
        let q = QTensor::quantize(&v, 4, 256, Fmt::Q8_0).unwrap();
        for b in 0..v.len() / 32 {
            let amax = v[b * 32..b * 32 + 32]
                .iter()
                .fold(0f32, |m, x| m.max(x.abs()));
            for i in b * 32..b * 32 + 32 {
                assert!((q.get(i) - v[i]).abs() <= amax / 127.0 * 0.5 + 1e-6);
            }
        }
    }

    #[test]
    fn q4k_beats_naive_minmax_and_is_bounded() {
        let v = data(8 * 512);
        let q = QTensor::quantize(&v, 8, 512, Fmt::Q4K).unwrap();
        let err: f32 =
            (0..v.len()).map(|i| (q.get(i) - v[i]).powi(2)).sum::<f32>() / v.len() as f32;
        let naive: f32 = v
            .chunks(32)
            .flat_map(|c| {
                let lo = c.iter().fold(f32::INFINITY, |m, &x| m.min(x));
                let hi = c.iter().fold(f32::NEG_INFINITY, |m, &x| m.max(x));
                let s = (hi - lo) / 15.0;
                c.iter().map(move |&x| ((x - lo) / s).round() * s + lo - x)
            })
            .map(|e| e * e)
            .sum::<f32>()
            / v.len() as f32;
        let rms: f32 = (v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32).sqrt();
        assert!(
            err.sqrt() < rms * 0.1,
            "rms err {} vs signal {}",
            err.sqrt(),
            rms
        );
        assert!(err <= naive * 1.5, "fit {err} vs naive {naive}");
    }

    #[test]
    fn kinds_cover_the_checkpoint_names() {
        assert_eq!(
            kind_of("talker.model.layers.3.self_attn.k_proj.weight"),
            Some("talker.attn_k")
        );
        assert_eq!(
            kind_of("talker.code_predictor.model.layers.4.mlp.down_proj.weight"),
            Some("pred.mlp_down")
        );
        assert_eq!(
            kind_of("talker.code_predictor.lm_head.7.weight"),
            Some("pred_heads")
        );
        assert_eq!(
            kind_of("talker.model.layers.3.input_layernorm.weight"),
            None
        );
    }

    #[test]
    fn asr_kinds_and_per_layer_keys() {
        assert_eq!(
            kind_of("thinker.model.layers.27.mlp.down_proj.weight"),
            Some("dec.mlp_down")
        );
        assert_eq!(
            kind_of("thinker.audio_tower.layers.4.self_attn.k_proj.weight"),
            Some("enc.attn_qkv")
        );
        assert_eq!(
            kind_of("thinker.audio_tower.layers.4.fc2.weight"),
            Some("enc.fc2")
        );
        assert_eq!(
            kind_of("thinker.model.embed_tokens.weight"),
            Some("lm_head")
        );
        assert_eq!(kind_of("thinker.audio_tower.conv_out.weight"), None);
        assert_eq!(kind_of("thinker.audio_tower.layers.4.fc2.bias"), None);
        let r = Recipe::from_json(&serde_json::json!({
            "default": "f16",
            "kinds": {"dec.mlp_up": "q4k", "dec.3.mlp_up": "q8_0", "enc.2.fc1": "q8_0"}
        }))
        .unwrap();
        assert_eq!(
            r.fmt_of("thinker.model.layers.3.mlp.up_proj.weight"),
            Some(Fmt::Q8_0)
        );
        assert_eq!(
            r.fmt_of("thinker.model.layers.4.mlp.up_proj.weight"),
            Some(Fmt::Q4K)
        );
        assert_eq!(
            r.fmt_of("thinker.audio_tower.layers.2.fc1.weight"),
            Some(Fmt::Q8_0)
        );
        assert_eq!(
            r.fmt_of("thinker.audio_tower.layers.3.fc1.weight"),
            Some(Fmt::F16)
        );
        assert_eq!(r.family(), ASR_KINDS);
        assert!(Recipe::from_json(&serde_json::json!({"kinds": {"dec.attn_x": "q8_0"}})).is_err());
        // A TTS recipe keeps listing the TTS kinds.
        assert_eq!(Recipe::uniform(Fmt::Q8_0).family(), KINDS);
    }
}
