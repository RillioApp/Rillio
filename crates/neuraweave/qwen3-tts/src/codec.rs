//! The 12 Hz speech tokenizer's decoder: 16 codebooks per frame -> 1920 samples at 24 kHz.
//!
//! Split RVQ (1 semantic + 15 acoustic codebooks) -> causal conv -> sliding-window transformer ->
//! 2 x (transposed conv + ConvNeXt) -> a BigVGAN-style SnakeBeta upsampler (8, 5, 4, 3). Every
//! convolution is causal (left padding only), which is what makes chunked streaming decode exact
//! up to the left context it is given.

use anyhow::{Result, bail};
use candle_core::{Device, Module, Tensor};
use candle_nn::{
    Conv1d, Conv1dConfig, ConvTranspose1d, ConvTranspose1dConfig, LayerNorm, Linear, VarBuilder,
};

use crate::config::{CodecConfig, CodecDecoderConfig};
use crate::nn::{Transformer, TransformerSpec};

/// The reference's chunked decode: frames per chunk and frames of left context re-decoded.
pub const CHUNK_FRAMES: usize = 300;
pub const LEFT_CONTEXT_FRAMES: usize = 25;
/// EuclideanCodebook's floor on cluster usage.
const CODEBOOK_EPS: f64 = 1e-5;
/// SnakeBeta's guard against a zero magnitude.
const SNAKE_EPS: f64 = 1e-9;
/// ConvNeXt LayerNorm epsilon (nn.LayerNorm(dim, eps=1e-6)).
const CONVNEXT_EPS: f64 = 1e-6;
/// ConvNeXt depthwise kernel and the residual units' kernel.
const CONVNEXT_KERNEL: usize = 7;
const UNIT_KERNEL: usize = 7;
const UNIT_DILATIONS: [usize; 3] = [1, 3, 9];
const PRE_CONV_KERNEL: usize = 3;
const EDGE_CONV_KERNEL: usize = 7;

/// A stride-1 causal convolution: (kernel - 1) * dilation zeros on the left, none on the right.
struct CausalConv {
    conv: Conv1d,
    left: usize,
}

impl CausalConv {
    fn load(
        cin: usize,
        cout: usize,
        kernel: usize,
        dilation: usize,
        vb: VarBuilder,
    ) -> Result<Self> {
        let weight = vb.get((cout, cin, kernel), "weight")?;
        let bias = vb.get(cout, "bias")?;
        let cfg = Conv1dConfig {
            dilation,
            ..Default::default()
        };
        Ok(Self {
            conv: Conv1d::new(weight, Some(bias), cfg),
            left: (kernel - 1) * dilation,
        })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        Ok(self.conv.forward(&x.pad_with_zeros(2, self.left, 0)?)?)
    }
}

/// Transposed convolution with the causal right trim (kernel - stride samples).
struct CausalTransConv {
    conv: ConvTranspose1d,
    trim: usize,
}

impl CausalTransConv {
    fn load(cin: usize, cout: usize, kernel: usize, stride: usize, vb: VarBuilder) -> Result<Self> {
        let weight = vb.get((cin, cout, kernel), "weight")?;
        let bias = vb.get(cout, "bias")?;
        let cfg = ConvTranspose1dConfig {
            stride,
            ..Default::default()
        };
        Ok(Self {
            conv: ConvTranspose1d::new(weight, Some(bias), cfg),
            trim: kernel - stride,
        })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let y = self.conv.forward(x)?;
        let len = y.dim(2)? - self.trim;
        Ok(y.narrow(2, 0, len)?)
    }
}

/// x + 1/(e^beta + eps) * sin^2(x * e^alpha), per channel; exponentials taken at load.
struct SnakeBeta {
    alpha: Tensor,
    inv_beta: Tensor,
}

impl SnakeBeta {
    fn load(channels: usize, vb: VarBuilder) -> Result<Self> {
        let alpha = vb
            .get(channels, "alpha")?
            .exp()?
            .reshape((1, channels, 1))?;
        let inv_beta =
            ((vb.get(channels, "beta")?.exp()? + SNAKE_EPS)?.recip()?).reshape((1, channels, 1))?;
        Ok(Self { alpha, inv_beta })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let s = x.broadcast_mul(&self.alpha)?.sin()?.sqr()?;
        Ok((x + s.broadcast_mul(&self.inv_beta)?)?)
    }
}

/// ConvNeXt block: causal depthwise conv, LayerNorm, 4x MLP with exact GELU, gamma, residual.
struct ConvNeXt {
    dw_weight: Tensor,
    dw_bias: Tensor,
    norm: LayerNorm,
    pw1: Linear,
    pw2: Linear,
    gamma: Tensor,
}

impl ConvNeXt {
    fn load(dim: usize, vb: VarBuilder) -> Result<Self> {
        let dw = vb.pp("dwconv.conv");
        Ok(Self {
            dw_weight: dw.get((dim, 1, CONVNEXT_KERNEL), "weight")?.squeeze(1)?,
            dw_bias: dw.get(dim, "bias")?.reshape((1, dim, 1))?,
            norm: candle_nn::layer_norm(dim, CONVNEXT_EPS, vb.pp("norm"))?,
            pw1: candle_nn::linear(dim, 4 * dim, vb.pp("pwconv1"))?,
            pw2: candle_nn::linear(4 * dim, dim, vb.pp("pwconv2"))?,
            gamma: vb.get(dim, "gamma")?,
        })
    }

    /// Depthwise causal conv as a sum of shifted, per-channel-scaled copies (one per tap):
    /// candle's grouped conv runs one convolution per group, 1024 of them here.
    fn depthwise(&self, x: &Tensor) -> Result<Tensor> {
        let (_, c, t) = x.dims3()?;
        let padded = x.pad_with_zeros(2, CONVNEXT_KERNEL - 1, 0)?;
        let mut acc = self.dw_bias.broadcast_as((1, c, t))?.contiguous()?;
        for k in 0..CONVNEXT_KERNEL {
            let tap = self.dw_weight.narrow(1, k, 1)?.reshape((1, c, 1))?;
            acc = (acc + padded.narrow(2, k, t)?.broadcast_mul(&tap)?)?;
        }
        Ok(acc)
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let h = self.depthwise(x)?.transpose(1, 2)?;
        let h = self.norm.forward(&h)?;
        let h = self.pw2.forward(&self.pw1.forward(&h)?.gelu_erf()?)?;
        let h = h.broadcast_mul(&self.gamma)?.transpose(1, 2)?;
        Ok((x + h)?)
    }
}

struct ResidualUnit {
    act1: SnakeBeta,
    conv1: CausalConv,
    act2: SnakeBeta,
    conv2: CausalConv,
}

impl ResidualUnit {
    fn load(dim: usize, dilation: usize, vb: VarBuilder) -> Result<Self> {
        Ok(Self {
            act1: SnakeBeta::load(dim, vb.pp("act1"))?,
            conv1: CausalConv::load(dim, dim, UNIT_KERNEL, dilation, vb.pp("conv1.conv"))?,
            act2: SnakeBeta::load(dim, vb.pp("act2"))?,
            conv2: CausalConv::load(dim, dim, 1, 1, vb.pp("conv2.conv"))?,
        })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let h = self.conv1.forward(&self.act1.forward(x)?)?;
        let h = self.conv2.forward(&self.act2.forward(&h)?)?;
        Ok((h + x)?)
    }
}

struct UpsampleBlock {
    act: SnakeBeta,
    up: CausalTransConv,
    units: Vec<ResidualUnit>,
}

impl UpsampleBlock {
    fn load(cin: usize, cout: usize, rate: usize, vb: VarBuilder) -> Result<Self> {
        let units = UNIT_DILATIONS
            .iter()
            .enumerate()
            .map(|(i, &d)| ResidualUnit::load(cout, d, vb.pp(format!("block.{}", i + 2))))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            act: SnakeBeta::load(cin, vb.pp("block.0"))?,
            up: CausalTransConv::load(cin, cout, 2 * rate, rate, vb.pp("block.1.conv"))?,
            units,
        })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let mut h = self.up.forward(&self.act.forward(x)?)?;
        for unit in &self.units {
            h = unit.forward(&h)?;
        }
        Ok(h)
    }
}

/// One residual VQ stage set sharing an output projection (1x1 conv, no bias).
struct Rvq {
    codebooks: Vec<Tensor>,
    output_proj: Tensor,
}

impl Rvq {
    fn load(stages: usize, cfg: &CodecDecoderConfig, vb: VarBuilder) -> Result<Self> {
        let dim = cfg.codebook_dim / 2;
        let codebooks = (0..stages)
            .map(|i| {
                let cb = vb.pp(format!("vq.layers.{i}._codebook"));
                let sum = cb.get((cfg.codebook_size, dim), "embedding_sum")?;
                let usage = cb
                    .get(cfg.codebook_size, "cluster_usage")?
                    .clamp(CODEBOOK_EPS, f64::INFINITY)?;
                Ok(sum.broadcast_div(&usage.unsqueeze(1)?)?)
            })
            .collect::<Result<Vec<_>>>()?;
        let output_proj = vb
            .get((cfg.codebook_dim, dim, 1), "output_proj.weight")?
            .squeeze(2)?;
        Ok(Self {
            codebooks,
            output_proj,
        })
    }

    /// `codes`: one (time) id tensor per stage -> (1, codebook_dim, time).
    fn decode(&self, codes: &[Tensor]) -> Result<Tensor> {
        let mut sum = self.codebooks[0].index_select(&codes[0], 0)?;
        for (cb, c) in self.codebooks.iter().zip(codes).skip(1) {
            sum = (sum + cb.index_select(c, 0)?)?;
        }
        Ok(self.output_proj.matmul(&sum.t()?)?.unsqueeze(0)?)
    }
}

pub struct CodecDecoder {
    first: Rvq,
    rest: Rvq,
    pre_conv: CausalConv,
    input_proj: Linear,
    transformer: Transformer,
    output_proj: Linear,
    upsample: Vec<(CausalTransConv, ConvNeXt)>,
    entry: CausalConv,
    blocks: Vec<UpsampleBlock>,
    exit_act: SnakeBeta,
    exit: CausalConv,
    quantizers: usize,
    pub samples_per_frame: usize,
    pub sample_rate: u32,
    device: Device,
}

/// Intermediate tensors of one decode, for parity tests.
pub struct DecodeTrace {
    pub pre_conv: Tensor,
    pub pre_transformer: Tensor,
    pub wav: Tensor,
}

impl CodecDecoder {
    /// `vb` points at the speech tokenizer's `decoder`.
    pub fn load(cfg: &CodecConfig, vb: VarBuilder) -> Result<Self> {
        let d = &cfg.decoder_config;
        let spec = TransformerSpec {
            hidden: d.hidden_size,
            intermediate: d.intermediate_size,
            layers: d.num_hidden_layers,
            heads: d.num_attention_heads,
            kv_heads: d.num_key_value_heads,
            head_dim: d.head_dim,
            eps: d.rms_norm_eps,
            rope_theta: d.rope_theta,
            qk_norm: false,
            layer_scale: true,
            window: Some(d.sliding_window),
        };
        let pt = vb.pp("pre_transformer");
        let upsample = d
            .upsampling_ratios
            .iter()
            .enumerate()
            .map(|(i, &f)| {
                let u = vb.pp(format!("upsample.{i}"));
                Ok((
                    CausalTransConv::load(d.latent_dim, d.latent_dim, f, f, u.pp("0.conv"))?,
                    ConvNeXt::load(d.latent_dim, u.pp("1"))?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let dv = vb.pp("decoder");
        let rates = &d.upsample_rates;
        let blocks = rates
            .iter()
            .enumerate()
            .map(|(i, &r)| {
                let cin = d.decoder_dim >> i;
                UpsampleBlock::load(cin, cin / 2, r, dv.pp(format!("{}", i + 1)))
            })
            .collect::<Result<Vec<_>>>()?;
        let out_dim = d.decoder_dim >> rates.len();
        Ok(Self {
            first: Rvq::load(1, d, vb.pp("quantizer.rvq_first"))?,
            rest: Rvq::load(d.num_quantizers - 1, d, vb.pp("quantizer.rvq_rest"))?,
            pre_conv: CausalConv::load(
                d.codebook_dim,
                d.latent_dim,
                PRE_CONV_KERNEL,
                1,
                vb.pp("pre_conv.conv"),
            )?,
            input_proj: candle_nn::linear(d.latent_dim, d.hidden_size, pt.pp("input_proj"))?,
            transformer: Transformer::load(&spec, pt.clone())?,
            output_proj: candle_nn::linear(d.hidden_size, d.latent_dim, pt.pp("output_proj"))?,
            upsample,
            entry: CausalConv::load(
                d.latent_dim,
                d.decoder_dim,
                EDGE_CONV_KERNEL,
                1,
                dv.pp("0.conv"),
            )?,
            blocks,
            exit_act: SnakeBeta::load(out_dim, dv.pp(format!("{}", rates.len() + 1)))?,
            exit: CausalConv::load(
                out_dim,
                1,
                EDGE_CONV_KERNEL,
                1,
                dv.pp(format!("{}.conv", rates.len() + 2)),
            )?,
            quantizers: d.num_quantizers,
            samples_per_frame: cfg.decode_upsample_rate,
            sample_rate: cfg.output_sample_rate,
            device: vb.device().clone(),
        })
    }

    /// Decodes `frames` (each `quantizers` ids) in one pass, from a fresh transformer state.
    pub fn decode_once(&mut self, frames: &[Vec<u32>]) -> Result<DecodeTrace> {
        if frames.is_empty() || frames.iter().any(|f| f.len() != self.quantizers) {
            bail!("each frame needs {} codes", self.quantizers);
        }
        let stage = |q: usize| {
            Tensor::new(
                frames.iter().map(|f| f[q]).collect::<Vec<_>>(),
                &self.device,
            )
        };
        let stages = (0..self.quantizers)
            .map(stage)
            .collect::<candle_core::Result<Vec<_>>>()?;
        let hidden = (self.first.decode(&stages[..1])? + self.rest.decode(&stages[1..])?)?;
        let pre_conv = self.pre_conv.forward(&hidden)?;
        self.transformer.reset();
        let h = self.input_proj.forward(&pre_conv.transpose(1, 2)?)?;
        let pre_transformer = self.output_proj.forward(&self.transformer.forward(&h)?)?;
        let mut x = pre_transformer.transpose(1, 2)?;
        for (up, block) in &self.upsample {
            x = block.forward(&up.forward(&x)?)?;
        }
        x = self.entry.forward(&x)?;
        for block in &self.blocks {
            x = block.forward(&x)?;
        }
        let wav = self
            .exit
            .forward(&self.exit_act.forward(&x)?)?
            .clamp(-1.0, 1.0)?
            .flatten_all()?;
        Ok(DecodeTrace {
            pre_conv,
            pre_transformer,
            wav,
        })
    }

    /// The samples of `frames[start..end]`, decoded with up to `context` frames of left context
    /// (the reference's chunked_decode step; a stream calls it as frames arrive).
    pub fn decode_span(
        &mut self,
        frames: &[Vec<u32>],
        start: usize,
        end: usize,
        context: usize,
    ) -> Result<Vec<f32>> {
        let ctx = context.min(start);
        let wav = self.decode_once(&frames[start - ctx..end])?.wav;
        let skip = ctx * self.samples_per_frame;
        Ok(wav.narrow(0, skip, wav.dim(0)? - skip)?.to_vec1::<f32>()?)
    }

    /// Whole-utterance decode exactly as the reference (300-frame chunks, 25 frames of context).
    pub fn decode(&mut self, frames: &[Vec<u32>]) -> Result<Vec<f32>> {
        let mut out = Vec::with_capacity(frames.len() * self.samples_per_frame);
        let mut start = 0;
        while start < frames.len() {
            let end = (start + CHUNK_FRAMES).min(frames.len());
            out.extend(self.decode_span(frames, start, end, LEFT_CONTEXT_FRAMES)?);
            start = end;
        }
        Ok(out)
    }
}
