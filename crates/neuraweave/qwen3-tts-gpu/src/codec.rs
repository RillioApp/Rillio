//! The 12 Hz codec decoder on the GPU, STATEFUL between chunks: a streamed utterance decodes to
//! exactly the samples of its whole-utterance decode.
//!
//! Every convolution is causal, so a chunk's outputs need only its inputs and the tail of the inputs
//! before it. Each activation is a [`Seq`]: a time-major buffer whose first `hist` rows hold the
//! previous chunk's last rows (zeros at the start: the causal zero padding), followed by the chunk's
//! rows. After a chunk every tail is carried to the front. The transformer keeps its K/V in a ring of
//! window + chunk positions and attends over the 72-frame window by absolute position. So a chunk
//! decodes only its own frames, and every sample is the same sum in the same order as the whole
//! decode's (the law in parity.rs: streamed == whole).
//!
//! Layers as in qwen3_tts::codec (the CPU port): split RVQ -> causal conv k3 -> 8-layer transformer
//! (window 72) -> 2 x (transposed conv k2 s2 + ConvNeXt) -> causal conv k7 -> 4 x (SnakeBeta,
//! transposed conv k2r s r, 3 residual units at dilation 1/3/9) -> SnakeBeta, conv k7, clamp.

use std::path::Path;
use std::time::Instant;

use anyhow::{Result, bail};
use cubecl::Device;
use cubecl::prelude::*;
use qwen3_tts::CodecConfig;
use safetensors::SafeTensors;

use crate::codec_kernels as ck;
use crate::gemm::{self, ACT_GELU, Gemm, WType, Weights};
use crate::gpu::{Buf, Ckpt, Conversion, Gpu, rope_tables, shape, tensor_f16, tensor_f32};

const SNAKE_EPS: f32 = 1e-9;
const CODEBOOK_EPS: f32 = 1e-5;
const LN_EPS: f32 = 1e-6;
const UNIT_DILATIONS: [usize; 3] = [1, 3, 9];
/// Positions the codec's RoPE table covers (the talker's frame cap, 8192, and a chunk more).
const MAX_FRAMES: usize = 8192 + 256;

/// A time-major activation with `hist` rows of left context kept in front of the chunk's rows.
struct Seq {
    buf: Buf,
    ch: usize,
    hist: usize,
}

impl Seq {
    fn new(gpu: &Gpu, ch: usize, hist: usize, rows: usize) -> Self {
        Self {
            buf: gpu.zeros((hist + rows) * ch),
            ch,
            hist,
        }
    }
    /// Element offset of the chunk's row 0.
    fn off(&self) -> usize {
        self.hist * self.ch
    }
    /// Element offset of the first input row a causal conv (taps, dilation) reads for output 0.
    fn x_off(&self, taps: usize, dil: usize) -> usize {
        let need = (taps - 1) * dil;
        assert!(
            need <= self.hist,
            "a conv reaching {need} rows back over {} kept",
            self.hist
        );
        (self.hist - need) * self.ch
    }
}

struct Snake {
    alpha: Buf,
    inv_beta: Buf,
}

struct Conv {
    w: Weights,
    b: Buf,
    taps: usize,
    ci: usize,
    n: usize,
}

struct Unit {
    s1: Snake,
    c1: Conv,
    s2: Snake,
    c2: Conv,
    dil: usize,
}

struct Block {
    snake: Snake,
    up: Conv,
    rate: usize,
    units: Vec<Unit>,
    /// u[0] = the transposed conv's output (unit 1's input), u[i] = unit i's output.
    u: Vec<Seq>,
}

struct ConvNeXt {
    dw_w: Buf,
    dw_b: Buf,
    ln_w: Buf,
    ln_b: Buf,
    pw1: Conv,
    pw2: Conv,
    gamma: Buf,
}

struct TLayer {
    in_norm: Buf,
    post_norm: Buf,
    qkv: Weights,
    o: Weights,
    gu: Weights,
    down: Weights,
    attn_scale: Buf,
    mlp_scale: Buf,
    kc: Buf,
    vc: Buf,
}

/// What one decode kept for the parity checks: pre_conv and the transformer block's output, [T][1024].
#[derive(Default)]
pub struct Trace {
    pub pre_conv: Vec<f32>,
    pub pre_transformer: Vec<f32>,
}

pub struct GpuCodec {
    pub gpu: Gpu,
    pub ty: WType,
    /// Frames decoded per internal step at most (a longer push is split; buffers are sized by it).
    pub cmax: usize,
    dummy: Buf,
    rvq: Weights,
    pre_conv: Conv,
    in_proj: Conv,
    layers: Vec<TLayer>,
    norm: Buf,
    out_proj: Conv,
    ups: Vec<Conv>,
    cnx: Vec<ConvNeXt>,
    entry: Conv,
    blocks: Vec<Block>,
    exit_snake: Snake,
    exit: Conv,
    // activations
    s_rvq: Seq,
    s_pre: Seq,
    x_tr: Buf,
    xn: Buf,
    qkv: Buf,
    q: Buf,
    att: Buf,
    gu: Buf,
    act: Buf,
    s_post: Seq,
    s_up: Vec<Seq>,
    s_cnx: Vec<Seq>,
    dwn: Buf,
    mlp: Buf,
    s_entry: Seq,
    h: Buf,
    wav: Buf,
    carry: Buf,
    cos: Buf,
    sin: Buf,
    ring: usize,
    window: usize,
    heads: usize,
    hidden: usize,
    quant: usize,
    size: usize,
    /// Frames decoded since the last reset (the transformer's next position).
    pub pos: usize,
    pub samples_per_frame: usize,
    pub sample_rate: u32,
    pub conversion: Conversion,
    pub trace: Option<Trace>,
}

fn snake(gpu: &Gpu, st: &SafeTensors, p: &str) -> Result<Snake> {
    let a: Vec<f32> = tensor_f32(st, &format!("{p}.alpha"))?
        .iter()
        .map(|v| v.exp())
        .collect();
    let b: Vec<f32> = tensor_f32(st, &format!("{p}.beta"))?
        .iter()
        .map(|v| 1.0 / (v.exp() + SNAKE_EPS))
        .collect();
    Ok(Snake {
        alpha: gpu.f32s(&a),
        inv_beta: gpu.f32s(&b),
    })
}

/// How a stored weight is laid out for the GEMM: a permutation of its values, the same for any element type, so an f16
/// weight kept in f16 is moved as it is stored (gpu::tensor_f16) and never makes an f32 round trip.
trait Layout {
    fn lay<T: Copy + Default>(&self, w: &[T]) -> Vec<T>;
    /// The stored order itself: one f16 tensor is uploaded straight from the mapped checkpoint (no host copy).
    fn is_stored_order(&self) -> bool {
        false
    }
}

/// The stored order (one tensor, or several one after the other).
struct AsStored;

impl Layout for AsStored {
    fn lay<T: Copy + Default>(&self, w: &[T]) -> Vec<T> {
        w.to_vec()
    }
    fn is_stored_order(&self) -> bool {
        true
    }
}

/// A causal Conv1d [co][ci][k] as a GEMM operand [co][k*ci + c].
struct ConvTaps {
    co: usize,
    ci: usize,
    k: usize,
}

impl Layout for ConvTaps {
    fn lay<T: Copy + Default>(&self, w: &[T]) -> Vec<T> {
        let Self { co, ci, k } = *self;
        let mut r = vec![T::default(); w.len()];
        for o in 0..co {
            for i in 0..ci {
                for t in 0..k {
                    r[o * k * ci + t * ci + i] = w[(o * ci + i) * k + t];
                }
            }
        }
        r
    }
}

/// A causal ConvTranspose1d [ci][co][kt] as its GEMM over taps (trans_conv): [(j*co + o)][tap*ci + c].
struct TransTaps {
    ci: usize,
    co: usize,
    kt: usize,
    stride: usize,
    taps: usize,
}

impl Layout for TransTaps {
    fn lay<T: Copy + Default>(&self, w: &[T]) -> Vec<T> {
        let Self { ci, co, kt, stride, taps } = *self;
        let r_total = taps * ci;
        let mut r = vec![T::default(); stride * co * r_total];
        for j in 0..stride {
            for o in 0..co {
                let n = j * co + o;
                for i in 0..ci {
                    let at = |kk: usize| w[(i * co + o) * kt + kk];
                    if taps == 1 {
                        r[n * r_total + i] = at(j);
                    } else {
                        r[n * r_total + i] = at(j + stride);
                        r[n * r_total + ci + i] = at(j);
                    }
                }
            }
        }
        r
    }
}

/// The tensors `names` (concatenated in order), laid out by `layout`, uploaded as `ty`: in f16 straight from an f16
/// checkpoint, byte for byte what the f32 path uploads (Weights::upload_f16), else through f32 as before.
fn weight(gpu: &Gpu, st: &SafeTensors, names: &[&str], ty: WType, c: &mut Conversion, layout: &impl Layout) -> Result<Weights> {
    if ty == WType::F16 {
        // THE MAPPED PATH (batch 50 job 4, Michael: "can we cache the weights efficiently in ram?"): one f16 tensor in its
        // stored order goes to the device from the file's own pages (gpu.rs Ckpt maps it; the OS file cache holds them),
        // no host copy. The same bytes as the copied path (the unit test below), so the same conversion account.
        if let [name] = names
            && layout.is_stored_order()
            && let Some(h) = crate::gpu::mapped_f16(st, name)?
        {
            return Ok(Weights::upload_f16(gpu, h, c));
        }
        let mut all: Option<Vec<half::f16>> = Some(Vec::new());
        for n in names {
            match (all.as_mut(), tensor_f16(st, n)?) {
                (Some(a), Some(h)) => a.extend(h),
                _ => all = None,
            }
        }
        if let Some(h) = all {
            return Ok(Weights::upload_f16(gpu, &layout.lay(&h), c));
        }
    }
    let mut all = Vec::new();
    for n in names {
        all.extend(tensor_f32(st, n)?);
    }
    Ok(Weights::upload(gpu, &layout.lay(&all), ty, c))
}

/// A causal Conv1d [co][ci][k] as a GEMM operand [co][k*ci + c].
fn conv(gpu: &Gpu, st: &SafeTensors, p: &str, ty: WType, c: &mut Conversion) -> Result<Conv> {
    let s = shape(st, &format!("{p}.weight"))?;
    let (co, ci, k) = (s[0], s[1], s[2]);
    Ok(Conv {
        w: weight(gpu, st, &[&format!("{p}.weight")], ty, c, &ConvTaps { co, ci, k })?,
        b: gpu.f32s(&tensor_f32(st, &format!("{p}.bias"))?),
        taps: k,
        ci,
        n: co,
    })
}

/// A causal ConvTranspose1d [ci][co][kt] (stride s, kt = s or 2s, right trim kt - s) as a GEMM over
/// taps (x[t-1], x[t]) with s*co outputs per input row: [(j*co + o)][tap*ci + c].
fn trans_conv(
    gpu: &Gpu,
    st: &SafeTensors,
    p: &str,
    stride: usize,
    ty: WType,
    c: &mut Conversion,
) -> Result<Conv> {
    let s = shape(st, &format!("{p}.weight"))?;
    let (ci, co, kt) = (s[0], s[1], s[2]);
    let taps = match kt / stride {
        1 if kt == stride => 1,
        2 if kt == 2 * stride => 2,
        _ => bail!("{p}: kernel {kt} with stride {stride}"),
    };
    let b = tensor_f32(st, &format!("{p}.bias"))?;
    let bias: Vec<f32> = (0..stride).flat_map(|_| b.iter().copied()).collect();
    Ok(Conv {
        w: weight(gpu, st, &[&format!("{p}.weight")], ty, c, &TransTaps { ci, co, kt, stride, taps })?,
        b: gpu.f32s(&bias),
        taps,
        ci,
        n: stride * co,
    })
}

fn linear(gpu: &Gpu, st: &SafeTensors, p: &str, ty: WType, c: &mut Conversion) -> Result<Conv> {
    let s = shape(st, &format!("{p}.weight"))?;
    Ok(Conv {
        w: weight(gpu, st, &[&format!("{p}.weight")], ty, c, &AsStored)?,
        b: gpu.f32s(&tensor_f32(st, &format!("{p}.bias"))?),
        taps: 1,
        ci: s[1],
        n: s[0],
    })
}

impl GpuCodec {
    /// `codec_dir` holds config.json + model.safetensors of the 12 Hz speech tokenizer.
    pub fn load(device: &Device, codec_dir: &Path, ty: WType, cmax: usize) -> Result<Self> {
        let t0 = Instant::now();
        let gpu = Gpu::new(device.client());
        let cfg = CodecConfig::load(&codec_dir.join("config.json"))?;
        let d = &cfg.decoder_config;
        let ck = Ckpt::open(&codec_dir.join("model.safetensors"))?;
        crate::gpu::stage("codec.open", &mut Instant::now());
        ck.split_read("codec");
        // The stages' clock starts here (it started after the RVQ tables before batch 50's job 4: they went uncounted).
        let mut at = Instant::now();
        let st = ck.st()?;
        let mut cv = Conversion::default();
        let dummy = gpu.zeros(1);
        let (hidden, heads, latent) = (d.hidden_size, d.num_attention_heads, d.latent_dim);
        if d.head_dim != 64
            || d.num_key_value_heads != heads
            || heads * 64 * 3 > 4096
            || d.sliding_window > 128
        {
            bail!("codec transformer shape not supported by the kernels");
        }

        // RVQ: each codebook (embedding_sum / usage) projected by its set's output projection on the
        // device, one [2048][512] table per codebook.
        let (quant, size, half) = (d.num_quantizers, d.codebook_size, d.codebook_dim / 2);
        let table = gpu.zeros(quant * size * d.codebook_dim);
        for q in 0..quant {
            let (set, i) = if q == 0 {
                ("rvq_first", 0)
            } else {
                ("rvq_rest", q - 1)
            };
            let p = format!("decoder.quantizer.{set}.vq.layers.{i}._codebook");
            let sum = tensor_f32(&st, &format!("{p}.embedding_sum"))?;
            let usage = tensor_f32(&st, &format!("{p}.cluster_usage"))?;
            let cb: Vec<f32> = sum
                .iter()
                .enumerate()
                .map(|(k, v)| v / usage[k / half].max(CODEBOOK_EPS))
                .collect();
            let proj = Weights {
                buf: gpu.f32s(&tensor_f32(
                    &st,
                    &format!("decoder.quantizer.{set}.output_proj.weight"),
                )?),
                ty: WType::F32,
                q: None,
            };
            let x = gpu.f32s(&cb);
            Gemm {
                out_off: q * size * d.codebook_dim,
                ..Gemm::linear(&x, &proj, &table, size, d.codebook_dim, half)
            }
            .launch(&gpu, &dummy);
        }
        let rvq = gemm::to_weights(&gpu, &table, ty);
        crate::gpu::stage("codec.rvq", &mut at);

        let tl = |i: usize, c: &mut Conversion| -> Result<TLayer> {
            let p = format!("decoder.pre_transformer.layers.{i}");
            let f = |n: &str| tensor_f32(&st, &format!("{p}.{n}"));
            let n = |n: &str| format!("{p}.{n}");
            let w = |names: &[String], c: &mut Conversion| {
                weight(&gpu, &st, &names.iter().map(String::as_str).collect::<Vec<_>>(), ty, c, &AsStored)
            };
            let ring = cmax + d.sliding_window;
            Ok(TLayer {
                in_norm: gpu.f32s(&f("input_layernorm.weight")?),
                post_norm: gpu.f32s(&f("post_attention_layernorm.weight")?),
                qkv: w(&[n("self_attn.q_proj.weight"), n("self_attn.k_proj.weight"), n("self_attn.v_proj.weight")], c)?,
                o: w(&[n("self_attn.o_proj.weight")], c)?,
                gu: w(&[n("mlp.gate_proj.weight"), n("mlp.up_proj.weight")], c)?,
                down: w(&[n("mlp.down_proj.weight")], c)?,
                attn_scale: gpu.f32s(&f("self_attn_layer_scale.scale")?),
                mlp_scale: gpu.f32s(&f("mlp_layer_scale.scale")?),
                kc: gpu.zeros(heads * ring * 64),
                vc: gpu.zeros(heads * ring * 64),
            })
        };
        let layers = (0..d.num_hidden_layers)
            .map(|i| tl(i, &mut cv))
            .collect::<Result<Vec<_>>>()?;
        crate::gpu::stage("codec.transformer", &mut at);

        let mut ups = Vec::new();
        let mut cnx = Vec::new();
        for (i, &f) in d.upsampling_ratios.iter().enumerate() {
            let p = format!("decoder.upsample.{i}");
            ups.push(trans_conv(
                &gpu,
                &st,
                &format!("{p}.0.conv"),
                f,
                ty,
                &mut cv,
            )?);
            cnx.push(ConvNeXt {
                dw_w: gpu.f32s(&tensor_f32(&st, &format!("{p}.1.dwconv.conv.weight"))?),
                dw_b: gpu.f32s(&tensor_f32(&st, &format!("{p}.1.dwconv.conv.bias"))?),
                ln_w: gpu.f32s(&tensor_f32(&st, &format!("{p}.1.norm.weight"))?),
                ln_b: gpu.f32s(&tensor_f32(&st, &format!("{p}.1.norm.bias"))?),
                pw1: linear(&gpu, &st, &format!("{p}.1.pwconv1"), ty, &mut cv)?,
                pw2: linear(&gpu, &st, &format!("{p}.1.pwconv2"), ty, &mut cv)?,
                gamma: gpu.f32s(&tensor_f32(&st, &format!("{p}.1.gamma"))?),
            });
        }
        let up_total: usize = d.upsampling_ratios.iter().product();

        // Activations, sized for cmax frames per step.
        let s_rvq = Seq::new(&gpu, d.codebook_dim, 2, cmax);
        let s_pre = Seq::new(&gpu, latent, 0, cmax);
        let s_post = Seq::new(&gpu, latent, 0, cmax);
        let mut s_up = Vec::new();
        let mut s_cnx = Vec::new();
        let mut rows = cmax;
        for i in 0..d.upsampling_ratios.len() {
            rows *= d.upsampling_ratios[i];
            s_up.push(Seq::new(&gpu, latent, 6, rows));
            // The last ConvNeXt feeds the k7 entry conv; the first one a transposed conv (k = s).
            let hist = if i + 1 == d.upsampling_ratios.len() {
                6
            } else {
                0
            };
            s_cnx.push(Seq::new(&gpu, latent, hist, rows));
        }
        let s_entry = Seq::new(&gpu, d.decoder_dim, 1, cmax * up_total);

        let dv = "decoder.decoder";
        let entry = conv(&gpu, &st, &format!("{dv}.0.conv"), ty, &mut cv)?;
        let mut blocks = Vec::new();
        let mut rows = cmax * up_total;
        let mut h_len = 0;
        for (b, &rate) in d.upsample_rates.iter().enumerate() {
            let p = format!("{dv}.{}", b + 1);
            let cin = d.decoder_dim >> b;
            let cout = cin / 2;
            rows *= rate;
            h_len = h_len.max(rows * cout);
            let mut units = Vec::new();
            for (i, &dil) in UNIT_DILATIONS.iter().enumerate() {
                let up = format!("{p}.block.{}", i + 2);
                units.push(Unit {
                    s1: snake(&gpu, &st, &format!("{up}.act1"))?,
                    c1: conv(&gpu, &st, &format!("{up}.conv1.conv"), ty, &mut cv)?,
                    s2: snake(&gpu, &st, &format!("{up}.act2"))?,
                    c2: conv(&gpu, &st, &format!("{up}.conv2.conv"), ty, &mut cv)?,
                    dil,
                });
            }
            let last = b + 1 == d.upsample_rates.len();
            let hists = [
                6 * UNIT_DILATIONS[0],
                6 * UNIT_DILATIONS[1],
                6 * UNIT_DILATIONS[2],
                if last { 6 } else { 1 },
            ];
            blocks.push(Block {
                snake: snake(&gpu, &st, &format!("{p}.block.0"))?,
                up: trans_conv(&gpu, &st, &format!("{p}.block.1.conv"), rate, ty, &mut cv)?,
                rate,
                units,
                u: hists
                    .iter()
                    .map(|&h| Seq::new(&gpu, cout, h, rows))
                    .collect(),
            });
        }
        crate::gpu::stage("codec.convs", &mut at);
        let nb = d.upsample_rates.len();
        let carry_len = [&s_rvq, &s_pre, &s_post, &s_entry]
            .into_iter()
            .chain(&s_up)
            .chain(&s_cnx)
            .chain(blocks.iter().flat_map(|b| &b.u))
            .map(|s| s.hist * s.ch)
            .max()
            .unwrap_or(1);
        let (cos, sin) = rope_tables(MAX_FRAMES, 64, d.rope_theta as f32);
        let qkv_w = 3 * heads * 64;
        let codec = Self {
            rvq,
            pre_conv: conv(&gpu, &st, "decoder.pre_conv.conv", ty, &mut cv)?,
            in_proj: linear(&gpu, &st, "decoder.pre_transformer.input_proj", ty, &mut cv)?,
            layers,
            norm: gpu.f32s(&tensor_f32(&st, "decoder.pre_transformer.norm.weight")?),
            out_proj: linear(
                &gpu,
                &st,
                "decoder.pre_transformer.output_proj",
                ty,
                &mut cv,
            )?,
            ups,
            cnx,
            entry,
            blocks,
            exit_snake: snake(&gpu, &st, &format!("{dv}.{}", nb + 1))?,
            exit: conv(&gpu, &st, &format!("{dv}.{}.conv", nb + 2), ty, &mut cv)?,
            s_rvq,
            s_pre,
            x_tr: gpu.zeros(cmax * hidden),
            xn: gpu.zeros(cmax * hidden),
            qkv: gpu.zeros(cmax * qkv_w),
            q: gpu.zeros(cmax * heads * 64),
            att: gpu.zeros(cmax * heads * 64),
            gu: gpu.zeros(cmax * 2 * d.intermediate_size),
            act: gpu.zeros(cmax * d.intermediate_size),
            s_post,
            dwn: gpu.zeros(cmax * up_total * latent),
            mlp: gpu.zeros(cmax * up_total * 4 * latent),
            s_up,
            s_cnx,
            s_entry,
            h: gpu.zeros(h_len),
            wav: gpu.zeros(cmax * cfg.decode_upsample_rate),
            carry: gpu.zeros(carry_len),
            cos: gpu.f32s(&cos),
            sin: gpu.f32s(&sin),
            ring: cmax + d.sliding_window,
            window: d.sliding_window,
            heads,
            hidden,
            quant,
            size,
            pos: 0,
            samples_per_frame: cfg.decode_upsample_rate,
            sample_rate: cfg.output_sample_rate,
            conversion: cv,
            trace: None,
            ty,
            cmax,
            dummy,
            gpu,
        };
        codec.gpu.sync();
        eprintln!(
            "codec load {:.2} s ({:?} weights)",
            t0.elapsed().as_secs_f64(),
            ty
        );
        Ok(codec)
    }

    fn seqs(&self) -> impl Iterator<Item = &Seq> {
        [&self.s_rvq, &self.s_pre, &self.s_post, &self.s_entry]
            .into_iter()
            .chain(&self.s_up)
            .chain(&self.s_cnx)
            .chain(self.blocks.iter().flat_map(|b| &b.u))
    }

    /// Every kernel a decode launches, compiled now (Engine::load_compiled): a decode of four zero frames, then reset
    /// (what every utterance's start does).
    pub fn compile(&mut self) -> Result<()> {
        self.reset();
        self.decode_next(&vec![vec![0; self.quant]; 4])?;
        self.reset();
        self.gpu.sync();
        Ok(())
    }

    /// A new utterance: every kept tail back to zeros, positions from 0.
    pub fn reset(&mut self) {
        for s in self.seqs() {
            gemm::zero(&self.gpu, &s.buf, 0, s.hist * s.ch);
        }
        self.pos = 0;
    }

    /// Decodes the utterance's next frames (after those already decoded): their samples.
    pub fn decode_next(&mut self, frames: &[Vec<u32>]) -> Result<Vec<f32>> {
        let mut at = Instant::now();
        let mut out = Vec::with_capacity(frames.len() * self.samples_per_frame);
        for part in frames.chunks(self.cmax) {
            out.extend(self.step(part)?);
        }
        crate::gpu::stage(&format!("speak.decode({} frames)", frames.len()), &mut at);
        Ok(out)
    }

    fn run(&self, g: Gemm) {
        g.launch(&self.gpu, &self.dummy);
    }

    fn step(&mut self, frames: &[Vec<u32>]) -> Result<Vec<f32>> {
        let t = frames.len();
        if t == 0 {
            return Ok(Vec::new());
        }
        if frames.iter().any(|f| f.len() != self.quant) {
            bail!("each frame needs {} codes", self.quant);
        }
        if self.pos + t > MAX_FRAMES {
            bail!("utterance past {MAX_FRAMES} frames");
        }
        let gpu = &self.gpu;
        let codes: Vec<u32> = frames.iter().flatten().copied().collect();
        let codes = gpu.u32s(&codes);
        let dim = self.s_rvq.ch;
        unsafe {
            match self.rvq.ty {
                WType::F16 => ck::rvq_gather::launch_unchecked::<half::f16>(
                    &gpu.client,
                    CubeCount::Static((t * dim).div_ceil(256) as u32, 1, 1),
                    CubeDim::new_1d(256),
                    self.rvq.buf.arg(),
                    codes.arg(),
                    self.s_rvq.buf.arg(),
                    t as u32,
                    dim as u32,
                    self.quant as u32,
                    self.size as u32,
                    self.s_rvq.off() as u32,
                ),
                WType::F32 => ck::rvq_gather::launch_unchecked::<f32>(
                    &gpu.client,
                    CubeCount::Static((t * dim).div_ceil(256) as u32, 1, 1),
                    CubeDim::new_1d(256),
                    self.rvq.buf.arg(),
                    codes.arg(),
                    self.s_rvq.buf.arg(),
                    t as u32,
                    dim as u32,
                    self.quant as u32,
                    self.size as u32,
                    self.s_rvq.off() as u32,
                ),
            }
        }
        self.conv_into(&self.pre_conv, &self.s_rvq, &self.s_pre, t, 1, None, None);
        self.transformer(t);
        // Upsampling: transposed conv (k = s) + ConvNeXt, twice.
        let mut rows = t;
        let mut src = &self.s_post;
        for i in 0..self.ups.len() {
            let up = &self.ups[i];
            self.conv_into(up, src, &self.s_up[i], rows, 1, None, None);
            rows *= up.n / up.ci;
            self.convnext(i, rows);
            src = &self.s_cnx[i];
        }
        self.conv_into(&self.entry, src, &self.s_entry, rows, 1, None, None);
        let mut src = &self.s_entry;
        for b in &self.blocks {
            self.conv_into(&b.up, src, &b.u[0], rows, 1, Some(&b.snake), None);
            rows *= b.rate;
            for (i, unit) in b.units.iter().enumerate() {
                let (inp, out) = (&b.u[i], &b.u[i + 1]);
                let h = Seq {
                    buf: self.h.clone(),
                    ch: inp.ch,
                    hist: 0,
                };
                self.conv_into(&unit.c1, inp, &h, rows, unit.dil, Some(&unit.s1), None);
                self.conv_into(&unit.c2, &h, out, rows, 1, Some(&unit.s2), Some(inp));
            }
            src = &b.u[3];
        }
        let wav = Seq {
            buf: self.wav.clone(),
            ch: 1,
            hist: 0,
        };
        let exit = &self.exit;
        self.run(Gemm {
            taps: exit.taps,
            x_off: src.x_off(exit.taps, 1),
            bias: Some(&exit.b),
            snake: Some((&self.exit_snake.alpha, &self.exit_snake.inv_beta)),
            clamp: true,
            ..Gemm::linear(&src.buf, &exit.w, &wav.buf, rows, 1, exit.ci)
        });
        if let Some(tr) = &mut self.trace {
            let pre = gpu.read_f32(&self.s_pre.buf);
            tr.pre_conv
                .extend_from_slice(&pre[self.s_pre.off()..self.s_pre.off() + t * self.s_pre.ch]);
            let post = gpu.read_f32(&self.s_post.buf);
            tr.pre_transformer
                .extend_from_slice(&post[..t * self.s_post.ch]);
        }
        self.carry_all(t);
        self.pos += t;
        let samples = gpu.read_f32(&self.wav);
        Ok(samples[..rows].to_vec())
    }

    /// out[chunk rows] = conv(snake?(x)) + bias (+ residual's chunk rows), x read with its kept tail.
    #[allow(clippy::too_many_arguments)]
    fn conv_into(
        &self,
        c: &Conv,
        x: &Seq,
        out: &Seq,
        rows: usize,
        dil: usize,
        snake: Option<&Snake>,
        residual: Option<&Seq>,
    ) {
        self.run(Gemm {
            taps: c.taps,
            dil,
            x_off: x.x_off(c.taps, dil),
            out_off: out.off(),
            bias: Some(&c.b),
            snake: snake.map(|s| (&s.alpha, &s.inv_beta)),
            res: residual.map(|r| (&r.buf, r.off())),
            ..Gemm::linear(&x.buf, &c.w, &out.buf, rows, c.n, c.ci)
        });
    }

    fn convnext(&self, i: usize, rows: usize) {
        let (x, out, n) = (&self.s_up[i], &self.s_cnx[i], &self.cnx[i]);
        unsafe {
            ck::dw_layernorm::launch_unchecked(
                &self.gpu.client,
                CubeCount::Static(rows as u32, 1, 1),
                CubeDim::new_1d(256),
                x.buf.arg(),
                n.dw_w.arg(),
                n.dw_b.arg(),
                n.ln_w.arg(),
                n.ln_b.arg(),
                self.dwn.arg(),
                x.ch as u32,
                x.x_off(7, 1) as u32,
                LN_EPS,
            );
        }
        self.run(Gemm {
            bias: Some(&n.pw1.b),
            act: ACT_GELU,
            ..Gemm::linear(&self.dwn, &n.pw1.w, &self.mlp, rows, n.pw1.n, n.pw1.ci)
        });
        self.run(Gemm {
            out_off: out.off(),
            bias: Some(&n.pw2.b),
            gamma: Some(&n.gamma),
            res: Some((&x.buf, x.off())),
            ..Gemm::linear(&self.mlp, &n.pw2.w, &out.buf, rows, n.pw2.n, n.pw2.ci)
        });
    }

    fn transformer(&self, t: usize) {
        let (g, hd) = (&self.gpu, self.hidden);
        let eps = 1e-5;
        let width = self.heads * 64;
        self.run(Gemm {
            x_off: self.s_pre.off(),
            bias: Some(&self.in_proj.b),
            ..Gemm::linear(
                &self.s_pre.buf,
                &self.in_proj.w,
                &self.x_tr,
                t,
                hd,
                self.in_proj.ci,
            )
        });
        for l in &self.layers {
            gemm::rmsnorm(g, &self.x_tr, &l.in_norm, &self.xn, t, hd, 0, 0, eps);
            self.run(Gemm::linear(&self.xn, &l.qkv, &self.qkv, t, 3 * width, hd));
            unsafe {
                ck::rope_ring::launch_unchecked(
                    &g.client,
                    CubeCount::Static((2 * self.heads) as u32, t as u32, 1),
                    CubeDim::new_1d(64),
                    self.qkv.arg(),
                    self.cos.arg(),
                    self.sin.arg(),
                    self.q.arg(),
                    l.kc.arg(),
                    l.vc.arg(),
                    self.heads as u32,
                    self.pos as u32,
                    self.ring as u32,
                );
                ck::window_attention::launch_unchecked(
                    &g.client,
                    CubeCount::Static(self.heads as u32, t as u32, 1),
                    CubeDim::new_1d(64),
                    self.q.arg(),
                    l.kc.arg(),
                    l.vc.arg(),
                    self.att.arg(),
                    self.heads as u32,
                    self.pos as u32,
                    self.ring as u32,
                    self.window as u32,
                );
            }
            self.run(Gemm {
                gamma: Some(&l.attn_scale),
                accumulate: true,
                ..Gemm::linear(&self.att, &l.o, &self.x_tr, t, hd, width)
            });
            gemm::rmsnorm(g, &self.x_tr, &l.post_norm, &self.xn, t, hd, 0, 0, eps);
            let inter = self.act.len / self.cmax;
            self.run(Gemm::linear(&self.xn, &l.gu, &self.gu, t, 2 * inter, hd));
            gemm::swiglu(
                g,
                &self.gu,
                &self.gu,
                &self.act,
                t,
                inter,
                2 * inter,
                0,
                inter,
            );
            self.run(Gemm {
                gamma: Some(&l.mlp_scale),
                accumulate: true,
                ..Gemm::linear(&self.act, &l.down, &self.x_tr, t, hd, inter)
            });
        }
        gemm::rmsnorm(g, &self.x_tr, &self.norm, &self.xn, t, hd, 0, 0, eps);
        self.run(Gemm {
            bias: Some(&self.out_proj.b),
            ..Gemm::linear(
                &self.xn,
                &self.out_proj.w,
                &self.s_post.buf,
                t,
                self.out_proj.n,
                hd,
            )
        });
    }

    /// After a step of `t` frames: each Seq's last `hist` rows (of kept tail ++ chunk) to its front.
    fn carry_all(&self, t: usize) {
        let mut rows_of = vec![(&self.s_rvq, t), (&self.s_entry, t * self.entry_factor())];
        let mut r = t;
        for i in 0..self.s_up.len() {
            r *= self.ups[i].n / self.ups[i].ci;
            rows_of.push((&self.s_up[i], r));
            rows_of.push((&self.s_cnx[i], r));
        }
        let mut r = t * self.entry_factor();
        for b in &self.blocks {
            r *= b.rate;
            for u in &b.u {
                rows_of.push((u, r));
            }
        }
        for (s, rows) in rows_of {
            let n = s.hist * s.ch;
            if n == 0 {
                continue;
            }
            gemm::copy(&self.gpu, &s.buf, &self.carry, rows * s.ch, 0, n);
            gemm::copy(&self.gpu, &self.carry, &s.buf, 0, 0, n);
        }
    }

    fn entry_factor(&self) -> usize {
        self.ups.iter().map(|u| u.n / u.ci).product()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::{count_f16, to_f16};
    use half::f16;

    /// Values with every f16 class: zeros, normals, subnormals, an infinity, a NaN.
    fn values(n: usize) -> Vec<f16> {
        (0..n)
            .map(|i| match i % 7 {
                0 => f16::from_bits(0x0001 + i as u16 % 0x3ff),
                1 => f16::from_bits(0x8000),
                2 => f16::INFINITY,
                3 => f16::NAN,
                _ => f16::from_f32((i as f32 - 40.0) * 0.37),
            })
            .collect()
    }

    /// THE F16 PATH IS THE F32 PATH: a layout moved in f16 is bit for bit the f32 round trip's upload, and keeps the
    /// same account (batch 50, the codec's load).
    fn same_as_round_trip(layout: &impl Layout, n: usize) {
        let h = values(n);
        let f: Vec<f32> = h.iter().map(|v| v.to_f32()).collect();
        let (mut a, mut b) = (Conversion::default(), Conversion::default());
        let via_f32 = to_f16(&layout.lay(&f), &mut a);
        let direct = layout.lay(&h);
        count_f16(&direct, &mut b);
        assert_eq!(via_f32.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), direct.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
        assert_eq!((a.values, a.subnormal, a.flushed, a.overflow, a.max_rel), (b.values, b.subnormal, b.flushed, b.overflow, b.max_rel));
    }

    #[test]
    fn an_f16_weight_is_moved_as_stored() {
        same_as_round_trip(&AsStored, 97);
        same_as_round_trip(&ConvTaps { co: 5, ci: 3, k: 7 }, 5 * 3 * 7);
        same_as_round_trip(&TransTaps { ci: 4, co: 3, kt: 6, stride: 3, taps: 2 }, 4 * 3 * 6);
        same_as_round_trip(&TransTaps { ci: 4, co: 3, kt: 3, stride: 3, taps: 1 }, 4 * 3 * 3);
    }

    /// THE MAPPED PATH (job 4): a stored-order f16 tensor read in place is the copying path's values bit for bit, and only
    /// the stored order takes it (a permuting layout never does).
    #[test]
    fn a_mapped_f16_tensor_is_the_copied_one() {
        let h = values(97);
        let bytes: Vec<u8> = bytemuck::cast_slice(&h).to_vec();
        let view = safetensors::tensor::TensorView::new(safetensors::Dtype::F16, vec![97], &bytes).unwrap();
        let file = safetensors::serialize([("w", view)], None).unwrap();
        let st = SafeTensors::deserialize(&file).unwrap();
        let mapped = crate::gpu::mapped_f16(&st, "w").unwrap().expect("aligned");
        let copied = tensor_f16(&st, "w").unwrap().unwrap();
        assert_eq!(mapped.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), copied.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
        assert!(AsStored.is_stored_order() && !ConvTaps { co: 1, ci: 1, k: 1 }.is_stored_order());
    }

    #[test]
    fn the_conv_layout_is_the_gemm_operand() {
        // [co][ci][k] -> [co][k*ci + c]
        let w: Vec<u32> = (0..2 * 3 * 2).collect();
        assert_eq!(ConvTaps { co: 2, ci: 3, k: 2 }.lay(&w), vec![0, 2, 4, 1, 3, 5, 6, 8, 10, 7, 9, 11]);
    }
}