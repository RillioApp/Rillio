//! The one decoder-only transformer the three networks share (talker, code predictor, codec).
//!
//! Qwen3 layout: pre-norm RMSNorm, GQA attention with rotate-half RoPE, SwiGLU MLP. The talker
//! and predictor add per-head RMSNorm on q and k; the codec adds layer scale and a sliding window.
//! The talker's multimodal RoPE degenerates to this 1-D RoPE because its three position streams
//! are equal for speech (architecture.md, "positions").

use anyhow::Result;
use candle_core::{Device, Module, Tensor};
use candle_nn::{Linear, RmsNorm, VarBuilder, linear_no_bias, rms_norm};

/// Everything that varies between the three transformers.
#[derive(Debug, Clone)]
pub struct TransformerSpec {
    pub hidden: usize,
    pub intermediate: usize,
    pub layers: usize,
    pub heads: usize,
    pub kv_heads: usize,
    pub head_dim: usize,
    pub eps: f64,
    pub rope_theta: f64,
    pub qk_norm: bool,
    pub layer_scale: bool,
    /// Each query sees at most this many keys, itself included (None: the whole past).
    pub window: Option<usize>,
}

/// RoPE tables for any position range, computed as torch does (f32 inverse frequencies).
#[derive(Debug, Clone)]
struct Rope {
    inv_freq: Vec<f32>,
}

impl Rope {
    fn new(head_dim: usize, theta: f64) -> Self {
        let inv_freq = (0..head_dim / 2)
            .map(|i| 1.0 / (theta as f32).powf((2 * i) as f32 / head_dim as f32))
            .collect();
        Self { inv_freq }
    }

    fn tables(&self, start: usize, len: usize, device: &Device) -> Result<(Tensor, Tensor)> {
        let half = self.inv_freq.len();
        let mut freqs = Vec::with_capacity(len * half);
        for p in start..start + len {
            freqs.extend(self.inv_freq.iter().map(|f| p as f32 * f));
        }
        let freqs = Tensor::from_vec(freqs, (len, half), device)?;
        Ok((freqs.cos()?, freqs.sin()?))
    }
}

#[derive(Debug, Clone)]
struct Attention {
    q: Linear,
    k: Linear,
    v: Linear,
    o: Linear,
    q_norm: Option<RmsNorm>,
    k_norm: Option<RmsNorm>,
    heads: usize,
    kv_heads: usize,
    head_dim: usize,
    cache: Option<(Tensor, Tensor)>,
}

impl Attention {
    fn load(spec: &TransformerSpec, vb: VarBuilder) -> Result<Self> {
        let (h, hd) = (spec.hidden, spec.head_dim);
        let norm = |name: &str| -> Result<Option<RmsNorm>> {
            Ok(if spec.qk_norm {
                Some(rms_norm(hd, spec.eps, vb.pp(name))?)
            } else {
                None
            })
        };
        Ok(Self {
            q: linear_no_bias(h, spec.heads * hd, vb.pp("q_proj"))?,
            k: linear_no_bias(h, spec.kv_heads * hd, vb.pp("k_proj"))?,
            v: linear_no_bias(h, spec.kv_heads * hd, vb.pp("v_proj"))?,
            o: linear_no_bias(spec.heads * hd, h, vb.pp("o_proj"))?,
            q_norm: norm("q_norm")?,
            k_norm: norm("k_norm")?,
            heads: spec.heads,
            kv_heads: spec.kv_heads,
            head_dim: hd,
            cache: None,
        })
    }

    fn heads_of(&self, x: &Tensor, n: usize, norm: &Option<RmsNorm>) -> Result<Tensor> {
        let (b, t, _) = x.dims3()?;
        let x = x.reshape((b, t, n, self.head_dim))?;
        let x = match norm {
            Some(norm) => norm.forward(&x)?,
            None => x,
        };
        Ok(x.transpose(1, 2)?.contiguous()?)
    }

    fn repeat_kv(&self, x: Tensor) -> Result<Tensor> {
        let rep = self.heads / self.kv_heads;
        if rep == 1 {
            return Ok(x);
        }
        let (b, kv, s, d) = x.dims4()?;
        Ok(x.unsqueeze(2)?
            .expand((b, kv, rep, s, d))?
            .reshape((b, kv * rep, s, d))?)
    }

    fn forward(
        &mut self,
        x: &Tensor,
        cos: &Tensor,
        sin: &Tensor,
        mask: Option<&Tensor>,
    ) -> Result<Tensor> {
        let (b, t, _) = x.dims3()?;
        let q = self.heads_of(&self.q.forward(x)?, self.heads, &self.q_norm)?;
        let k = self.heads_of(&self.k.forward(x)?, self.kv_heads, &self.k_norm)?;
        let v = self.heads_of(&self.v.forward(x)?, self.kv_heads, &None)?;
        let q = candle_nn::rotary_emb::rope(&q, cos, sin)?;
        let k = candle_nn::rotary_emb::rope(&k, cos, sin)?;
        let (k, v) = match self.cache.take() {
            Some((pk, pv)) => (Tensor::cat(&[&pk, &k], 2)?, Tensor::cat(&[&pv, &v], 2)?),
            None => (k, v),
        };
        self.cache = Some((k.clone(), v.clone()));
        let k = self.repeat_kv(k)?;
        let v = self.repeat_kv(v)?;
        let scale = 1.0 / (self.head_dim as f64).sqrt();
        let scores = (q.matmul(&k.t()?.contiguous()?)? * scale)?;
        let scores = match mask {
            Some(mask) => scores.broadcast_add(mask)?,
            None => scores,
        };
        let probs = candle_nn::ops::softmax_last_dim(&scores)?;
        let out = probs.matmul(&v.contiguous()?)?.transpose(1, 2)?.reshape((
            b,
            t,
            self.heads * self.head_dim,
        ))?;
        Ok(self.o.forward(&out)?)
    }
}

#[derive(Debug, Clone)]
struct Mlp {
    gate: Linear,
    up: Linear,
    down: Linear,
}

impl Mlp {
    fn load(spec: &TransformerSpec, vb: VarBuilder) -> Result<Self> {
        Ok(Self {
            gate: linear_no_bias(spec.hidden, spec.intermediate, vb.pp("gate_proj"))?,
            up: linear_no_bias(spec.hidden, spec.intermediate, vb.pp("up_proj"))?,
            down: linear_no_bias(spec.intermediate, spec.hidden, vb.pp("down_proj"))?,
        })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let gated = (candle_nn::ops::silu(&self.gate.forward(x)?)? * self.up.forward(x)?)?;
        Ok(self.down.forward(&gated)?)
    }
}

#[derive(Debug, Clone)]
struct Layer {
    attn: Attention,
    mlp: Mlp,
    input_norm: RmsNorm,
    post_norm: RmsNorm,
    /// Layer scale of the attention and MLP branches (the codec's), else plain residuals.
    scales: Option<(Tensor, Tensor)>,
}

impl Layer {
    fn load(spec: &TransformerSpec, vb: VarBuilder) -> Result<Self> {
        let scales = if spec.layer_scale {
            Some((
                vb.pp("self_attn_layer_scale").get(spec.hidden, "scale")?,
                vb.pp("mlp_layer_scale").get(spec.hidden, "scale")?,
            ))
        } else {
            None
        };
        Ok(Self {
            attn: Attention::load(spec, vb.pp("self_attn"))?,
            mlp: Mlp::load(spec, vb.pp("mlp"))?,
            input_norm: rms_norm(spec.hidden, spec.eps, vb.pp("input_layernorm"))?,
            post_norm: rms_norm(spec.hidden, spec.eps, vb.pp("post_attention_layernorm"))?,
            scales,
        })
    }

    fn forward(
        &mut self,
        x: &Tensor,
        cos: &Tensor,
        sin: &Tensor,
        mask: Option<&Tensor>,
    ) -> Result<Tensor> {
        let a = self
            .attn
            .forward(&self.input_norm.forward(x)?, cos, sin, mask)?;
        let a = match &self.scales {
            Some((s, _)) => a.broadcast_mul(s)?,
            None => a,
        };
        let x = (x + a)?;
        let m = self.mlp.forward(&self.post_norm.forward(&x)?)?;
        let m = match &self.scales {
            Some((_, s)) => m.broadcast_mul(s)?,
            None => m,
        };
        Ok((x + m)?)
    }
}

/// A stack of layers with its final norm and a KV cache that grows with each `forward`.
#[derive(Debug, Clone)]
pub struct Transformer {
    layers: Vec<Layer>,
    norm: RmsNorm,
    rope: Rope,
    window: Option<usize>,
    /// Positions already in the cache (the next input starts here).
    position: usize,
}

impl Transformer {
    /// `vb` points at the module holding `layers.N.*` and `norm`.
    pub fn load(spec: &TransformerSpec, vb: VarBuilder) -> Result<Self> {
        let layers = (0..spec.layers)
            .map(|i| Layer::load(spec, vb.pp(format!("layers.{i}"))))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            layers,
            norm: rms_norm(spec.hidden, spec.eps, vb.pp("norm"))?,
            rope: Rope::new(spec.head_dim, spec.rope_theta),
            window: spec.window,
            position: 0,
        })
    }

    pub fn reset(&mut self) {
        self.position = 0;
        for layer in &mut self.layers {
            layer.attn.cache = None;
        }
    }

    /// Causal (and windowed) additive mask for `t` new queries after `past` cached keys.
    fn mask(&self, t: usize, past: usize, device: &Device) -> Result<Option<Tensor>> {
        let keys = past + t;
        let window = self.window.unwrap_or(usize::MAX);
        if t == 1 && keys <= window {
            return Ok(None);
        }
        let mut values = Vec::with_capacity(t * keys);
        for i in 0..t {
            let qpos = past + i;
            values.extend((0..keys).map(|j| {
                let visible = j <= qpos && qpos - j < window;
                if visible { 0.0f32 } else { f32::NEG_INFINITY }
            }));
        }
        Ok(Some(Tensor::from_vec(values, (1, 1, t, keys), device)?))
    }

    /// Runs `x` (batch, time, hidden) after everything already cached; returns the normed output.
    pub fn forward(&mut self, x: &Tensor) -> Result<Tensor> {
        let (_, t, _) = x.dims3()?;
        let device = x.device();
        let (cos, sin) = self.rope.tables(self.position, t, device)?;
        let mask = self.mask(t, self.position, device)?;
        let mut h = x.clone();
        for layer in &mut self.layers {
            h = layer.forward(&h, &cos, &sin, mask.as_ref())?;
        }
        self.position += t;
        Ok(self.norm.forward(&h)?)
    }
}

/// Last time step of (batch, time, hidden) as (batch, 1, hidden).
pub fn last_step(h: &Tensor) -> Result<Tensor> {
    let t = h.dim(1)?;
    Ok(h.narrow(1, t - 1, 1)?)
}

/// Index of the largest value of a 1-D tensor (first one on ties, as torch.argmax).
pub fn argmax(logits: &[f32]) -> u32 {
    let mut best = 0;
    for (i, v) in logits.iter().enumerate() {
        if *v > logits[best] {
            best = i;
        }
    }
    best as u32
}
