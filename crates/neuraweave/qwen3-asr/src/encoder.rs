//! The audio encoder (Qwen3ASRAudioEncoder) on candle: mel [128][T] -> audio tokens [S][1024].
//!
//! - The mel is cut into 1 s chunks (n_window * 2 = 100 frames); each chunk, zero-padded to the
//!   longest chunk, goes through three Conv2d(3x3, stride 2, pad 1) + exact GELU on (freq, time):
//!   100 frames -> 13 tokens, 128 mel bins -> 16. Per token the (480 channels x 16 bins) map is
//!   flattened channel-major and projected 7680 -> d_model; the sinusoid positions restart at 0 in
//!   every chunk.
//! - The tokens attend bidirectionally inside windows of 8 chunks (n_window_infer / (n_window*2)
//!   x tokens per chunk = 104 tokens, 8 s), never across: the encoder is a function of each 8 s
//!   window alone (the mel floor aside).
//! - Pre-LN layers (LayerNorm eps 1e-5, biases everywhere, exact GELU), ln_post, proj1 + GELU, proj2.

use anyhow::{Result, bail};
use candle_core::{D, Device, Module, Tensor};
use candle_nn::{LayerNorm, Linear, VarBuilder, layer_norm, linear, linear_no_bias};

use crate::config::AudioConfig;

/// Tokens a mel of `frames` frames becomes (_get_feat_extract_output_lengths).
pub fn tokens_for_frames(frames: usize) -> usize {
    let leave = frames % 100;
    let feat = if leave == 0 { 0 } else { (leave - 1) / 2 + 1 };
    let tail = if leave == 0 {
        0
    } else {
        ((feat - 1) / 2 + 1 - 1) / 2 + 1
    };
    tail + (frames / 100) * 13
}

/// Output length of one stride-2, pad-1, kernel-3 convolution.
fn conv_len(n: usize) -> usize {
    (n - 1) / 2 + 1
}

struct EncLayer {
    q: Linear,
    k: Linear,
    v: Linear,
    o: Linear,
    ln1: LayerNorm,
    fc1: Linear,
    fc2: Linear,
    ln2: LayerNorm,
    heads: usize,
}

impl EncLayer {
    fn load(c: &AudioConfig, vb: VarBuilder) -> Result<Self> {
        let d = c.d_model;
        let a = vb.pp("self_attn");
        Ok(Self {
            q: linear(d, d, a.pp("q_proj"))?,
            k: linear(d, d, a.pp("k_proj"))?,
            v: linear(d, d, a.pp("v_proj"))?,
            o: linear(d, d, a.pp("out_proj"))?,
            ln1: layer_norm(d, 1e-5, vb.pp("self_attn_layer_norm"))?,
            fc1: linear(d, c.encoder_ffn_dim, vb.pp("fc1"))?,
            fc2: linear(c.encoder_ffn_dim, d, vb.pp("fc2"))?,
            ln2: layer_norm(d, 1e-5, vb.pp("final_layer_norm"))?,
            heads: c.encoder_attention_heads,
        })
    }

    /// x: [S, d] of ONE attention window.
    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let (s, d) = x.dims2()?;
        let hd = d / self.heads;
        let h = self.ln1.forward(x)?;
        let split = |t: Tensor| -> Result<Tensor> {
            Ok(t.reshape((s, self.heads, hd))?
                .transpose(0, 1)?
                .contiguous()?)
        };
        let q = split(self.q.forward(&h)?)?;
        let k = split(self.k.forward(&h)?)?;
        let v = split(self.v.forward(&h)?)?;
        let scores = (q.matmul(&k.t()?.contiguous()?)? * (1.0 / (hd as f64).sqrt()))?;
        let p = candle_nn::ops::softmax_last_dim(&scores)?;
        let a = p.matmul(&v)?.transpose(0, 1)?.reshape((s, d))?;
        let x = (x + self.o.forward(&a)?)?;
        let m = self
            .fc2
            .forward(&self.fc1.forward(&self.ln2.forward(&x)?)?.gelu_erf()?)?;
        Ok((x + m)?)
    }
}

struct Conv {
    w: Tensor,
    b: Tensor,
}

impl Conv {
    fn load(cin: usize, cout: usize, vb: VarBuilder) -> Result<Self> {
        Ok(Self {
            w: vb.get((cout, cin, 3, 3), "weight")?,
            b: vb.get(cout, "bias")?,
        })
    }
    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let y = x.conv2d(&self.w, 1, 2, 1, 1)?;
        Ok(y.broadcast_add(&self.b.reshape((1, (), 1, 1))?)?
            .gelu_erf()?)
    }
}

pub struct AudioEncoder {
    conv1: Conv,
    conv2: Conv,
    conv3: Conv,
    conv_out: Linear,
    pos: Tensor,
    layers: Vec<EncLayer>,
    ln_post: LayerNorm,
    proj1: Linear,
    proj2: Linear,
    cfg: AudioConfig,
}

/// SinusoidsPositionEmbedding(length, channels), computed in f32 as torch does: [length][channels].
pub fn sinusoids(length: usize, channels: usize) -> Vec<f32> {
    let half = channels / 2;
    let inc = (10000f64.ln() / (half - 1) as f64) as f32;
    let inv: Vec<f32> = (0..half).map(|i| (-inc * i as f32).exp()).collect();
    let mut out = Vec::with_capacity(length * channels);
    for t in 0..length {
        let row: Vec<f32> = inv.iter().map(|f| t as f32 * f).collect();
        out.extend(row.iter().map(|a| a.sin()));
        out.extend(row.iter().map(|a| a.cos()));
    }
    out
}

impl AudioEncoder {
    /// `vb` points at `thinker.audio_tower` (f32).
    pub fn load(cfg: &AudioConfig, vb: VarBuilder) -> Result<Self> {
        let ch = cfg.downsample_hidden_size;
        let freq = conv_len(conv_len(conv_len(cfg.num_mel_bins)));
        let layers = (0..cfg.encoder_layers)
            .map(|i| EncLayer::load(cfg, vb.pp(format!("layers.{i}"))))
            .collect::<Result<Vec<_>>>()?;
        let pos = Tensor::from_vec(
            sinusoids(cfg.max_source_positions, cfg.d_model),
            (cfg.max_source_positions, cfg.d_model),
            vb.device(),
        )?;
        Ok(Self {
            conv1: Conv::load(1, ch, vb.pp("conv2d1"))?,
            conv2: Conv::load(ch, ch, vb.pp("conv2d2"))?,
            conv3: Conv::load(ch, ch, vb.pp("conv2d3"))?,
            conv_out: linear_no_bias(ch * freq, cfg.d_model, vb.pp("conv_out"))?,
            pos,
            layers,
            ln_post: layer_norm(cfg.d_model, 1e-5, vb.pp("ln_post"))?,
            proj1: linear(cfg.d_model, cfg.d_model, vb.pp("proj1"))?,
            proj2: linear(cfg.d_model, cfg.output_dim, vb.pp("proj2"))?,
            cfg: cfg.clone(),
        })
    }

    pub fn chunk_frames(&self) -> usize {
        self.cfg.n_window * 2
    }

    /// The conv stem + positions for a mel [128][frames]: [S][d_model], S = tokens_for_frames(frames).
    /// This is what the reference hands its first layer (the golden's `layer0_in`).
    pub fn stem(&self, mel: &[f32], frames: usize, device: &Device) -> Result<Tensor> {
        let bins = self.cfg.num_mel_bins;
        if mel.len() != bins * frames || frames == 0 {
            bail!("mel of {} values for {frames} frames", mel.len());
        }
        let cf = self.chunk_frames();
        let n = frames.div_ceil(cf);
        let lens: Vec<usize> = (0..n).map(|i| (frames - i * cf).min(cf)).collect();
        // Every chunk zero-padded to the longest one (pad_sequence): the padding is part of the
        // reference's computation (a tail chunk's last outputs see GELU(bias) of padded columns).
        let width = *lens.iter().max().unwrap();
        let mut padded = vec![0f32; n * bins * width];
        for (i, &len) in lens.iter().enumerate() {
            for m in 0..bins {
                let src = &mel[m * frames + i * cf..][..len];
                padded[(i * bins + m) * width..][..len].copy_from_slice(src);
            }
        }
        let x = Tensor::from_vec(padded, (n, 1, bins, width), device)?;
        let x = self
            .conv3
            .forward(&self.conv2.forward(&self.conv1.forward(&x)?)?)?;
        let (b, c, f, t) = x.dims4()?;
        let x = x
            .permute((0, 3, 1, 2))?
            .contiguous()?
            .reshape((b, t, c * f))?;
        let x = self.conv_out.forward(&x)?;
        let x = x.broadcast_add(&self.pos.narrow(0, 0, t)?.unsqueeze(0)?)?;
        let mut parts = Vec::with_capacity(n);
        for (i, &len) in lens.iter().enumerate() {
            let valid = conv_len(conv_len(conv_len(len)));
            parts.push(x.get(i)?.narrow(0, 0, valid)?);
        }
        Ok(Tensor::cat(&parts, 0)?)
    }

    /// Attention windows over S stem tokens: the token count of a window (tokens per padded chunk
    /// x n_window_infer / chunk frames), as the reference's cu_seqlens.
    pub fn window_tokens(&self, frames: usize) -> usize {
        let cf = self.chunk_frames();
        let width = frames.min(cf);
        conv_len(conv_len(conv_len(width))) * (self.cfg.n_window_infer / cf)
    }

    /// The layers, ln_post and the projections over the stem tokens: [S][output_dim].
    pub fn layers(&self, stem: &Tensor, frames: usize) -> Result<Tensor> {
        let (s, _) = stem.dims2()?;
        let w = self.window_tokens(frames);
        let mut outs = Vec::new();
        let mut start = 0;
        while start < s {
            let len = w.min(s - start);
            let mut h = stem.narrow(0, start, len)?;
            for l in &self.layers {
                h = l.forward(&h)?;
            }
            outs.push(h);
            start += len;
        }
        let h = Tensor::cat(&outs, 0)?;
        let h = self.ln_post.forward(&h)?;
        let h = self.proj1.forward(&h)?.gelu_erf()?;
        Ok(self.proj2.forward(&h)?)
    }

    pub fn forward(&self, mel: &[f32], frames: usize, device: &Device) -> Result<Tensor> {
        let stem = self.stem(mel, frames, device)?;
        self.layers(&stem, frames)
    }
}

/// Max |a - b| / max |b| over two tensors of one shape (the parity metric).
pub fn rel(a: &Tensor, b: &Tensor) -> Result<f32> {
    let d = (a - b)?
        .abs()?
        .flatten_all()?
        .max(D::Minus1)?
        .to_scalar::<f32>()?;
    let m = b.abs()?.flatten_all()?.max(D::Minus1)?.to_scalar::<f32>()?;
    Ok(d / m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_counts_match_the_reference_formula() {
        // _get_feat_extract_output_lengths: 100 frames -> 13, 1 s chunks add 13 each.
        assert_eq!(tokens_for_frames(100), 13);
        assert_eq!(tokens_for_frames(200), 26);
        assert_eq!(tokens_for_frames(60), 8);
        assert_eq!(tokens_for_frames(1), 1);
        assert_eq!(tokens_for_frames(150), 13 + 7);
        for f in 1usize..1000 {
            let n = f.div_ceil(100);
            let by_chunks: usize = (0..n)
                .map(|i| conv_len(conv_len(conv_len((f - i * 100).min(100)))))
                .sum();
            assert_eq!(tokens_for_frames(f), by_chunks, "{f}");
        }
    }

    #[test]
    fn sinusoids_start_at_sin0_cos0() {
        let p = sinusoids(3, 8);
        assert_eq!(&p[0..8], &[0., 0., 0., 0., 1., 1., 1., 1.]);
    }
}
