//! Qwen3-ASR (0.6B and 1.7B, every width from the checkpoint's config) on the GPU: the audio encoder (conv stem as
//! im2col + the TTS core's tiled GEMM, windowed layers: 0.6B 18 x 896, 1.7B 24 x 1024) writes its tokens straight
//! into the decoder's input rows; the decoder is the TTS talker's layer stack (qwen3_tts_gpu::stack: 0.6B hidden
//! 1024 / SwiGLU 3072, 1.7B 2048 / 6144, 16/8 heads of 128, 28 layers) on the same kernels; the prefill runs as
//! GEMMs, then ONE recorded decode step (embedding, the layers, lm_head, the greedy pick, the state) replays per
//! token and the host reads the tokens back once per chunk of steps. f16 weights, f32 activations, KV cache and
//! accumulators.

use std::time::Instant;

use anyhow::{Result, bail};
use cubecl::Device;
use cubecl::prelude::*;
use qwen3_asr::{
    AsrConfig, AsrPaths, AsrTokenizer, Recognizer, Request, Stop, Timing, Transcript, budget_of,
    encoder::{sinusoids, tokens_for_frames},
    features, finish,
    mel::{MelCache, MelFrontEnd},
    text,
};
use qwen3_tts_gpu::gemm::{self, ACT_GELU, Gemm, WType, Weights};
use qwen3_tts_gpu::gpu::{Buf, Ckpt, Conversion, Gpu, rope_tables, tensor_f32};
use qwen3_tts_gpu::kernels as tk;
use qwen3_tts_gpu::quant::{Fmt, QTensor, Recipe};
use qwen3_tts_gpu::stack::{self, Bufs, Dims, Net, QCache, Source, load_net};

use crate::kernels::{self as k, ARG_SPAN, ST_COUNT, ST_DONE, ST_LEN};

// Decoder: the stack's kernels' fixed widths (every other width is the config's: Net::dims).
pub use qwen3_tts_gpu::stack::{HEAD_DIM, VEC};
/// Decoder positions (prompt + audio tokens + generated): attention's shared score row length.
pub const MAX_POS: usize = 1024;
/// Prefill rows at most: 40 s of audio (520 tokens) + prompt + a streaming prefix.
pub const MAX_ROWS: usize = 768;

// Encoder: what its kernels and the stem's layout hold fixed (checked against the config at load).
/// The encoder's head width (kernels window_attention_bidir: 64 units a head).
pub const ENC_HEAD_DIM: usize = 64;
pub const CONV_CH: usize = 480;
pub const MELS: usize = 128;
pub const CHUNK: usize = 100;
/// Audio tokens at most (40 s).
pub const MAX_AUDIO_TOKENS: usize = 520;

/// The audio encoder's widths (the config's audio_config).
#[derive(Clone, Copy, Debug)]
struct EncDims {
    d_model: usize,
    heads: usize,
    ffn: usize,
}

struct EncLayer {
    ln1_g: Buf,
    ln1_b: Buf,
    wqkv: Weights,
    bqkv: Buf,
    wo: Weights,
    bo: Buf,
    ln2_g: Buf,
    ln2_b: Buf,
    w1: Weights,
    b1: Buf,
    w2: Weights,
    b2: Buf,
}

struct Scratch {
    // decoder
    x: Buf,
    xn: Buf,
    qkv: Buf,
    q: Buf,
    attn: Buf,
    gate: Buf,
    up: Buf,
    act: Buf,
    last: Buf,
    logits: Buf,
    pv: Buf,
    pi: Buf,
    tokens: Buf,
    cos: Buf,
    sin: Buf,
    st: Buf,
    // encoder
    mel: Buf,
    col: Buf,
    c1: Buf,
    c2: Buf,
    c3: Buf,
    ex: Buf,
    exn: Buf,
    eqkv: Buf,
    eattn: Buf,
    eff: Buf,
}

pub struct GpuAsr {
    pub gpu: Gpu,
    dummy: Buf,
    pub cfg: AsrConfig,
    pub tok: AsrTokenizer,
    pub mel: MelFrontEnd,
    ckpt: Ckpt,
    // decoder: the shared Qwen3 stack (qwen3_tts_gpu::stack), weights in the recipe's formats
    dec: Net,
    lm_head: Weights,
    /// The input embedding table on the device (the lm_head's table when the checkpoint ties them).
    embed: Weights,
    /// The embedding's rows the prefill reads: a quantised table decoded on the host (None: f16,
    /// rows read straight from the checkpoint tensor `embed_rows`).
    embed_host: Option<QTensor>,
    embed_rows: String,
    /// Weight matrices' bytes as stored on the device (decoder, lm_head, encoder; the embedding
    /// once when tied).
    pub weight_bytes: usize,
    // encoder
    ed: EncDims,
    conv: [(Weights, Buf); 3],
    conv_out: Weights,
    pos: Buf,
    enc: Vec<EncLayer>,
    lnp_g: Buf,
    lnp_b: Buf,
    p1w: Weights,
    p1b: Buf,
    p2w: Weights,
    p2b: Buf,
    s: Scratch,
    graph: Option<cubecl::client::Graph>,
    pub conversion: Conversion,
    pub tied: bool,
    /// Steps replayed before the first readback, then per readback (a step past the end still runs:
    /// small chunks waste little, a readback costs one sync).
    pub first_steps: usize,
    pub chunk_steps: usize,
    mel_cache: MelCache,
    memo: Option<Memo>,
    /// Reuse the last call's whole encoder windows and their decoder KV rows (exact; off = recompute).
    pub reuse: bool,
    pub last_reused_windows: usize,
}

fn conv_len(n: usize) -> usize {
    (n - 1) / 2 + 1
}

/// A mel cut into the encoder's 1 s chunks, each [width][128] (time-major), zero-padded to the
/// longest chunk as the reference pads them.
pub struct Chunks {
    data: Vec<Vec<f32>>,
    lens: Vec<usize>,
    width: usize,
}

impl Chunks {
    fn of(mel: &[f32], frames: usize) -> Result<Self> {
        if tokens_for_frames(frames) > MAX_AUDIO_TOKENS {
            bail!(
                "{} audio tokens: at most {MAX_AUDIO_TOKENS} (40 s) a call",
                tokens_for_frames(frames)
            );
        }
        let n = frames.div_ceil(CHUNK);
        let width = frames.min(CHUNK);
        let mut data = Vec::with_capacity(n);
        let mut lens = Vec::with_capacity(n);
        for i in 0..n {
            let len = (frames - i * CHUNK).min(CHUNK);
            let mut chunk = vec![0f32; width * MELS];
            for t in 0..len {
                for m in 0..MELS {
                    chunk[t * MELS + m] = mel[m * frames + i * CHUNK + t];
                }
            }
            data.push(chunk);
            lens.push(len);
        }
        Ok(Self { data, lens, width })
    }
}

impl GpuAsr {
    pub fn load(device: &Device, paths: &AsrPaths) -> Result<Self> {
        Self::load_with(device, paths, None, None)
    }

    /// As `load`, a plain checkpoint quantised by `recipe` (qwen3_tts_gpu::quant, ASR kinds; a
    /// quantised checkpoint is taken as stored), `cache` keeping the quantised host tables between
    /// loads of one process.
    pub fn load_with(
        device: &Device,
        paths: &AsrPaths,
        recipe: Option<&Recipe>,
        cache: Option<&QCache>,
    ) -> Result<Self> {
        let t0 = Instant::now();
        let gpu = Gpu::new(device.client());
        let cfg = AsrConfig::load(&paths.model_dir.join("config.json"))?;
        let (t, a) = (&cfg.text, &cfg.audio);
        let dims = Dims::new(
            t.hidden_size,
            t.intermediate_size,
            t.num_attention_heads,
            t.num_key_value_heads,
            t.head_dim,
            t.rms_norm_eps,
        )?;
        let ed = EncDims { d_model: a.d_model, heads: a.encoder_attention_heads, ffn: a.encoder_ffn_dim };
        if ed.d_model != ed.heads * ENC_HEAD_DIM
            || (a.downsample_hidden_size, a.num_mel_bins) != (CONV_CH, MELS)
            || a.n_window * 2 != CHUNK
            || a.output_dim != dims.hidden
        {
            bail!(
                "encoder {} x {} heads, stem {} over {} mels, window {}, output {} into a decoder of {}: this build runs \
                 heads of {ENC_HEAD_DIM}, a {CONV_CH}-channel stem over {MELS} mels, 1 s chunks, output = decoder width",
                a.d_model, a.encoder_attention_heads, a.downsample_hidden_size, a.num_mel_bins, a.n_window, a.output_dim,
                dims.hidden
            );
        }
        let tok = AsrTokenizer::load(&paths.tokenizer, cfg.audio_token_id)?;
        let ckpt = Ckpt::open(&paths.model_dir.join("model.safetensors"))?;
        let mut c = Conversion::default();
        let f16w = |v: Vec<f32>, c: &mut Conversion| Weights::upload(&gpu, &v, WType::F16, c);
        let bytes = std::cell::Cell::new(0usize);
        let add = |n: usize| bytes.set(bytes.get() + n);
        let (dec, lm_head, embed, embed_host, embed_rows, tied, conv, conv_out, enc, post) = {
            let st = ckpt.st()?;
            let get = |n: &str| tensor_f32(&st, &format!("thinker.{n}"));
            let src = Source {
                st: &st,
                recipe,
                cache,
                rot: None,
            };
            let q = |n: &str| -> Result<Weights> {
                let t = src.get(&format!("thinker.{n}"))?;
                add(t.bytes());
                Ok(Weights::from_q(&gpu, &t))
            };
            // Decoder: the shared stack.
            let mut dec_bytes = 0usize;
            let dec = load_net(
                &gpu,
                &src,
                "thinker.model",
                t.num_hidden_layers,
                MAX_POS,
                dims,
                &mut dec_bytes,
            )?;
            // lm_head and the input embedding: one table when tied (byte-equal in the original
            // checkpoint; a converted one stores the lm_head alone).
            let head_name = "thinker.lm_head.weight";
            let emb_name = "thinker.model.embed_tokens.weight";
            let tied = match st.tensor(emb_name) {
                Err(_) => true,
                Ok(e) => st.tensor(head_name).is_ok_and(|h| h.data() == e.data()),
            };
            let head_q = src.get(head_name)?;
            add(head_q.bytes());
            let lm_head = Weights::from_q(&gpu, &head_q);
            let emb_q = if tied {
                None
            } else {
                let e = src.get(emb_name)?;
                add(e.bytes());
                Some(e)
            };
            let embed = match &emb_q {
                None => lm_head.clone(),
                Some(e) => Weights::from_q(&gpu, e),
            };
            let emb_src = emb_q.unwrap_or(head_q);
            let embed_rows = if tied { head_name } else { emb_name }.to_string();
            // f16 rows read straight from a plain checkpoint tensor; anything else decoded from
            // the host table the device holds.
            let embed_host =
                (emb_src.fmt != Fmt::F16 || st.tensor(&embed_rows).is_err()).then_some(emb_src);
            // Encoder: conv weights [co][ci][kf][kt] -> [co][kt][kf][ci] (the im2col order).
            let conv_w = |i: usize, ci: usize, c: &mut Conversion| -> Result<(Weights, Buf)> {
                let w = get(&format!("audio_tower.conv2d{i}.weight"))?;
                let mut r = vec![0f32; w.len()];
                for co in 0..CONV_CH {
                    for cc in 0..ci {
                        for kf in 0..3 {
                            for kt in 0..3 {
                                r[co * 9 * ci + (kt * 3 + kf) * ci + cc] =
                                    w[((co * ci + cc) * 3 + kf) * 3 + kt];
                            }
                        }
                    }
                }
                Ok((
                    f16w(r, c),
                    gpu.f32s(&get(&format!("audio_tower.conv2d{i}.bias"))?),
                ))
            };
            let conv = [
                conv_w(1, 1, &mut c)?,
                conv_w(2, CONV_CH, &mut c)?,
                conv_w(3, CONV_CH, &mut c)?,
            ];
            // conv_out input index c*16 + f -> our row order f*480 + c.
            let freq = 16;
            let w = get("audio_tower.conv_out.weight")?;
            let mut r = vec![0f32; w.len()];
            if w.len() != ed.d_model * CONV_CH * freq {
                bail!("conv_out of {} weights: expected {} x {}", w.len(), ed.d_model, CONV_CH * freq);
            }
            for n in 0..ed.d_model {
                for cc in 0..CONV_CH {
                    for f in 0..freq {
                        r[n * CONV_CH * freq + f * CONV_CH + cc] =
                            w[n * CONV_CH * freq + cc * freq + f];
                    }
                }
            }
            let conv_out = f16w(r, &mut c);
            add(2 * (conv_out.buf.len + conv.iter().map(|c| c.0.buf.len).sum::<usize>()));
            let mut enc = Vec::with_capacity(a.encoder_layers);
            for i in 0..a.encoder_layers {
                let p = format!("audio_tower.layers.{i}");
                let w = |n: &str| get(&format!("{p}.{n}"));
                // q | k | v as one table (one kind, enc.attn_qkv: one fused GEMM, one bias).
                let mut qkv = src.get(&format!("thinker.{p}.self_attn.q_proj.weight"))?;
                qkv.append(&src.get(&format!("thinker.{p}.self_attn.k_proj.weight"))?)?;
                qkv.append(&src.get(&format!("thinker.{p}.self_attn.v_proj.weight"))?)?;
                add(qkv.bytes());
                let mut bqkv = w("self_attn.q_proj.bias")?;
                bqkv.extend(w("self_attn.k_proj.bias")?);
                bqkv.extend(w("self_attn.v_proj.bias")?);
                enc.push(EncLayer {
                    ln1_g: gpu.f32s(&w("self_attn_layer_norm.weight")?),
                    ln1_b: gpu.f32s(&w("self_attn_layer_norm.bias")?),
                    wqkv: Weights::from_q(&gpu, &qkv),
                    bqkv: gpu.f32s(&bqkv),
                    wo: q(&format!("{p}.self_attn.out_proj.weight"))?,
                    bo: gpu.f32s(&w("self_attn.out_proj.bias")?),
                    ln2_g: gpu.f32s(&w("final_layer_norm.weight")?),
                    ln2_b: gpu.f32s(&w("final_layer_norm.bias")?),
                    w1: q(&format!("{p}.fc1.weight"))?,
                    b1: gpu.f32s(&w("fc1.bias")?),
                    w2: q(&format!("{p}.fc2.weight"))?,
                    b2: gpu.f32s(&w("fc2.bias")?),
                });
            }
            let post = (
                gpu.f32s(&get("audio_tower.ln_post.weight")?),
                gpu.f32s(&get("audio_tower.ln_post.bias")?),
                q("audio_tower.proj1.weight")?,
                gpu.f32s(&get("audio_tower.proj1.bias")?),
                q("audio_tower.proj2.weight")?,
                gpu.f32s(&get("audio_tower.proj2.bias")?),
            );
            add(dec_bytes);
            (
                dec, lm_head, embed, embed_host, embed_rows, tied, conv, conv_out, enc, post,
            )
        };
        let (cos, sin) = rope_tables(MAX_POS, HEAD_DIM, t.rope_theta as f32);
        let parts = t.vocab_size.div_ceil(ARG_SPAN);
        let (hidden, inter, dm) = (dims.hidden, dims.inter, ed.d_model);
        let s = Scratch {
            x: gpu.zeros(MAX_ROWS * hidden),
            xn: gpu.zeros(MAX_ROWS * hidden),
            qkv: gpu.zeros(MAX_ROWS * dims.qkv()),
            q: gpu.zeros(MAX_ROWS * dims.attn()),
            attn: gpu.zeros(MAX_ROWS * dims.attn()),
            gate: gpu.zeros(MAX_ROWS * inter),
            up: gpu.zeros(MAX_ROWS * inter),
            act: gpu.zeros(MAX_ROWS * inter),
            last: gpu.zeros(hidden),
            logits: gpu.zeros(t.vocab_size),
            pv: gpu.zeros(parts),
            pi: gpu.u32s(&vec![0; parts]),
            tokens: gpu.u32s(&vec![0; MAX_POS]),
            cos: gpu.f32s(&cos),
            sin: gpu.f32s(&sin),
            st: gpu.u32s(&[0; ST_LEN]),
            mel: gpu.zeros(CHUNK * MELS),
            col: gpu.zeros(25 * 32 * 9 * CONV_CH),
            c1: gpu.zeros(50 * 64 * CONV_CH),
            c2: gpu.zeros(25 * 32 * CONV_CH),
            c3: gpu.zeros(13 * 16 * CONV_CH),
            ex: gpu.zeros(MAX_AUDIO_TOKENS * dm),
            exn: gpu.zeros(MAX_AUDIO_TOKENS * dm),
            eqkv: gpu.zeros(MAX_AUDIO_TOKENS * 3 * dm),
            eattn: gpu.zeros(MAX_AUDIO_TOKENS * dm),
            // The FFN's rows, and proj1's output (d_model) before proj2.
            eff: gpu.zeros(MAX_AUDIO_TOKENS * ed.ffn.max(dm)),
        };
        let m = Self {
            dummy: gpu.zeros(1),
            ed,
            pos: gpu.f32s(&sinusoids(a.max_source_positions, dm)),
            cfg: cfg.clone(),
            tok,
            mel: MelFrontEnd::new(),
            ckpt,
            dec,
            lm_head,
            embed,
            embed_host,
            embed_rows,
            weight_bytes: bytes.get(),
            conv,
            conv_out,
            enc,
            lnp_g: post.0,
            lnp_b: post.1,
            p1w: post.2,
            p1b: post.3,
            p2w: post.4,
            p2b: post.5,
            s,
            graph: None,
            conversion: c,
            tied,
            first_steps: 2,
            chunk_steps: 4,
            mel_cache: MelCache::default(),
            memo: None,
            reuse: true,
            last_reused_windows: 0,
            gpu,
        };
        m.gpu.sync();
        eprintln!(
            "asr load {:.2} s (lm_head tied: {})",
            t0.elapsed().as_secs_f64(),
            m.tied
        );
        Ok(m)
    }

    fn c(&self) -> &cubecl::client::Client {
        &self.gpu.client
    }

    /// The decoder's row width (the encoder's output rows too).
    pub fn hidden(&self) -> usize {
        self.dec.dims.hidden
    }

    // ---- encoder -------------------------------------------------------------------------------

    fn layer_norm(&self, x: &Buf, g: &Buf, b: &Buf, out: &Buf, rows: usize, dim: usize) {
        unsafe {
            k::layer_norm_rows::launch_unchecked(
                self.c(),
                CubeCount::Static(rows as u32, 1, 1),
                CubeDim::new_1d(128),
                x.arg(),
                g.arg(),
                b.arg(),
                out.arg(),
                dim as u32,
                1e-5,
            )
        }
    }

    fn im2col(&self, x: &Buf, ci: usize, t_in: usize, f_in: usize) -> (usize, usize) {
        let (t_out, f_out) = ((t_in - 1) / 2 + 1, (f_in - 1) / 2 + 1);
        let total = t_out * f_out * 9 * ci;
        let cubes = total.div_ceil(256).clamp(1, 4096);
        unsafe {
            k::im2col_s2::launch_unchecked(
                self.c(),
                CubeCount::Static(cubes as u32, 1, 1),
                CubeDim::new_1d(256),
                x.arg(),
                self.s.col.arg(),
                ci as u32,
                t_in as u32,
                f_in as u32,
                t_out as u32,
                f_out as u32,
                0,
                (cubes * 256) as u32,
            )
        }
        (t_out, f_out)
    }

    /// The conv stem of one chunk (its mel already in s.mel as [width][128]); its first `valid`
    /// tokens, + positions, land in s.ex from row `row0`.
    fn stem_chunk(&self, width: usize, valid: usize, row0: usize) {
        let (g, d, s) = (&self.gpu, &self.dummy, &self.s);
        let conv =
            |x: &Buf, out: &Buf, i: usize, ci: usize, t: usize, f: usize| -> (usize, usize) {
                let (to, fo) = self.im2col(x, ci, t, f);
                Gemm {
                    bias: Some(&self.conv[i].1),
                    act: ACT_GELU,
                    ..Gemm::linear(&s.col, &self.conv[i].0, out, to * fo, CONV_CH, 9 * ci)
                }
                .launch(g, d);
                (to, fo)
            };
        let (t1, f1) = conv(&s.mel, &s.c1, 0, 1, width, MELS);
        let (t2, f2) = conv(&s.c1, &s.c2, 1, CONV_CH, t1, f1);
        let (_t3, f3) = conv(&s.c2, &s.c3, 2, CONV_CH, t2, f2);
        let dm = self.ed.d_model;
        Gemm {
            res: Some((&self.pos, 0)),
            out_off: row0 * dm,
            ..Gemm::linear(&s.c3, &self.conv_out, &s.ex, valid, dm, f3 * CONV_CH)
        }
        .launch(g, d);
    }

    /// Encodes chunks [first, n) of `ch` (first on a window boundary); the audio tokens land in the
    /// decoder's input rows from `dst_row`. Returns the tokens encoded.
    fn encode_chunks(&self, ch: &Chunks, first: usize, dst_row: usize) -> Result<usize> {
        let s_tok = self.stem_from(ch, first);
        if s_tok == 0 {
            return Ok(0);
        }
        let window =
            conv_len(conv_len(conv_len(ch.width))) * (self.cfg.audio.n_window_infer / CHUNK);
        if window > 128 {
            bail!("attention window {window} > 128");
        }
        let (g, d, s) = (&self.gpu, &self.dummy, &self.s);
        let EncDims { d_model: dm, heads, ffn } = self.ed;
        let hidden = self.hidden();
        for l in &self.enc {
            self.layer_norm(&s.ex, &l.ln1_g, &l.ln1_b, &s.exn, s_tok, dm);
            Gemm {
                bias: Some(&l.bqkv),
                ..Gemm::linear(&s.exn, &l.wqkv, &s.eqkv, s_tok, 3 * dm, dm)
            }
            .launch(g, d);
            unsafe {
                k::window_attention_bidir::launch_unchecked(
                    self.c(),
                    CubeCount::Static(heads as u32, s_tok as u32, 1),
                    CubeDim::new_1d(ENC_HEAD_DIM as u32),
                    s.eqkv.arg(),
                    s.eattn.arg(),
                    heads as u32,
                    s_tok as u32,
                    window as u32,
                )
            }
            Gemm {
                bias: Some(&l.bo),
                accumulate: true,
                ..Gemm::linear(&s.eattn, &l.wo, &s.ex, s_tok, dm, dm)
            }
            .launch(g, d);
            self.layer_norm(&s.ex, &l.ln2_g, &l.ln2_b, &s.exn, s_tok, dm);
            Gemm {
                bias: Some(&l.b1),
                act: ACT_GELU,
                ..Gemm::linear(&s.exn, &l.w1, &s.eff, s_tok, ffn, dm)
            }
            .launch(g, d);
            Gemm {
                bias: Some(&l.b2),
                accumulate: true,
                ..Gemm::linear(&s.eff, &l.w2, &s.ex, s_tok, dm, ffn)
            }
            .launch(g, d);
        }
        self.layer_norm(&s.ex, &self.lnp_g, &self.lnp_b, &s.exn, s_tok, dm);
        Gemm {
            bias: Some(&self.p1b),
            act: ACT_GELU,
            ..Gemm::linear(&s.exn, &self.p1w, &s.eff, s_tok, dm, dm)
        }
        .launch(g, d);
        Gemm {
            bias: Some(&self.p2b),
            out_off: dst_row * hidden,
            ..Gemm::linear(&s.eff, &self.p2w, &s.x, s_tok, hidden, dm)
        }
        .launch(g, d);
        Ok(s_tok)
    }

    /// The conv stem of chunks [first, n) into s.ex from row 0. Returns the rows written.
    fn stem_from(&self, ch: &Chunks, first: usize) -> usize {
        let mut row = 0;
        for (data, &len) in ch.data.iter().zip(&ch.lens).skip(first) {
            let staged = self.gpu.f32s(data);
            gemm::copy(&self.gpu, &staged, &self.s.mel, 0, 0, data.len());
            let valid = conv_len(conv_len(conv_len(len)));
            self.stem_chunk(ch.width, valid, row);
            row += valid;
        }
        row
    }

    /// Encodes a whole mel ([128][frames]) into the decoder's input rows from `row0`.
    fn encode_into(&self, mel: &[f32], frames: usize, row0: usize) -> Result<usize> {
        let ch = Chunks::of(mel, frames)?;
        self.encode_chunks(&ch, 0, row0)
    }

    /// The encoder alone, read back: [S][decoder width] (parity).
    pub fn audio_features(&mut self, mel: &[f32], frames: usize) -> Result<Vec<f32>> {
        self.memo = None;
        let s_tok = self.encode_into(mel, frames, 0)?;
        Ok(self.gpu.read_f32(&self.s.x)[..s_tok * self.hidden()].to_vec())
    }

    /// The encoder's layer-0 input (conv stem + positions), read back: [S][d_model] (parity).
    pub fn stem(&self, mel: &[f32], frames: usize) -> Result<Vec<f32>> {
        let ch = Chunks::of(mel, frames)?;
        let rows = self.stem_from(&ch, 0);
        Ok(self.gpu.read_f32(&self.s.ex)[..rows * self.ed.d_model].to_vec())
    }

    // ---- decoder -------------------------------------------------------------------------------

    /// The stack's view of this decoder's scratch and state.
    fn bufs(&self) -> Bufs<'_> {
        let s = &self.s;
        Bufs {
            x: &s.x,
            xn: &s.xn,
            qkv: &s.qkv,
            q: &s.q,
            attn: &s.attn,
            gate: &s.gate,
            up: &s.up,
            act: &s.act,
            cos: &s.cos,
            sin: &s.sin,
            st: &s.st,
        }
    }

    /// lm_head over one normed-in-kernel row, then the two-stage greedy pick and the state.
    fn head_and_pick(&self, row: &Buf) {
        let s = &self.s;
        let vocab = self.cfg.text.vocab_size;
        let (hidden, eps) = (self.hidden(), self.dec.dims.eps);
        let gx = 1024usize;
        let count = CubeCount::Static(gx as u32, vocab.div_ceil(gx) as u32, 1);
        unsafe {
            if self.lm_head.q.is_none() {
                k::matvec_norm_wide::launch_unchecked(
                    self.c(),
                    count,
                    CubeDim::new_1d(128),
                    VEC,
                    row.arg(),
                    self.lm_head.buf.arg(),
                    self.dec.norm.arg(),
                    s.logits.arg(),
                    (hidden / VEC) as u32,
                    vocab as u32,
                    eps,
                );
            } else {
                let (wf, qs, sm, qd) = self.lm_head.parts(&self.gpu.du, &self.gpu.dh);
                k::matvec_norm_wide_q::launch_unchecked(
                    self.c(),
                    count,
                    CubeDim::new_1d(128),
                    row.arg(),
                    wf.arg(),
                    qs.arg(),
                    sm.arg(),
                    qd.arg(),
                    self.dec.norm.arg(),
                    s.logits.arg(),
                    hidden as u32,
                    vocab as u32,
                    eps,
                    self.lm_head.fmt().code(),
                );
            }
            let parts = vocab.div_ceil(ARG_SPAN);
            k::argmax_partial::launch_unchecked(
                self.c(),
                CubeCount::Static(parts as u32, 1, 1),
                CubeDim::new_1d(128),
                s.logits.arg(),
                s.pv.arg(),
                s.pi.arg(),
                vocab as u32,
            );
            k::argmax_commit::launch_unchecked(
                self.c(),
                CubeCount::Static(1, 1, 1),
                CubeDim::new_1d(128),
                s.pv.arg(),
                s.pi.arg(),
                s.tokens.arg(),
                s.st.arg(),
                parts as u32,
            );
        }
    }

    /// One decode step: embed tokens[count-1], 28 layers, the pick. Launches only: what the graph
    /// records.
    fn step_launches(&self) {
        let s = &self.s;
        let hidden = self.hidden();
        let cubes = CubeCount::Static((hidden / 256) as u32, 1, 1);
        unsafe {
            if self.embed.q.is_none() {
                k::embed_last::launch_unchecked(
                    self.c(),
                    cubes,
                    CubeDim::new_1d(256),
                    self.embed.buf.arg(),
                    s.tokens.arg(),
                    s.st.arg(),
                    s.x.arg(),
                    hidden as u32,
                );
            } else {
                let (wf, qs, sm, qd) = self.embed.parts(&self.gpu.du, &self.gpu.dh);
                k::embed_last_q::launch_unchecked(
                    self.c(),
                    cubes,
                    CubeDim::new_1d(256),
                    wf.arg(),
                    qs.arg(),
                    sm.arg(),
                    qd.arg(),
                    s.tokens.arg(),
                    s.st.arg(),
                    s.x.arg(),
                    hidden as u32,
                    self.embed.fmt().code(),
                );
            }
        }
        let b = self.bufs();
        for l in &self.dec.layers {
            stack::layer_step(&self.gpu, &b, &self.dec, l, 1, 0, true);
        }
        self.head_and_pick(&s.x);
    }

    fn init_state(&self, max: usize) {
        unsafe {
            k::init_state::launch_unchecked(
                self.c(),
                CubeCount::Static(1, 1, 1),
                CubeDim::new_1d(32),
                self.s.st.arg(),
                0,
                max as u32,
                self.tok.eos[0],
                self.tok.eos[1],
            )
        }
    }

    fn set_pos(&self, pos: usize) {
        unsafe {
            tk::set_pos::launch_unchecked(
                self.c(),
                CubeCount::Static(1, 1, 1),
                CubeDim::new_1d(32),
                self.s.st.arg(),
                pos as u32,
            )
        }
    }

    /// The recorded step, captured on first use (a warm-up run first: kernels compiled, pool pages
    /// allocated). The warm-up leaves junk in the caches and state that the next decode overwrites.
    fn graph(&mut self) -> Result<cubecl::client::Graph> {
        if let Some(g) = &self.graph {
            return Ok(g.clone());
        }
        self.memo = None;
        // A 2-row prefill over whatever s.x holds commits token 0, so the step's embedding read is valid.
        self.prefill(0, 2, MAX_POS);
        self.gpu.sync();
        let c = self.c().clone();
        c.graph_prepare()
            .map_err(|e| anyhow::anyhow!("graph_prepare: {e}"))?;
        self.step_launches();
        self.gpu.sync();
        c.start_capture()
            .map_err(|e| anyhow::anyhow!("start_capture: {e}"))?;
        self.step_launches();
        let g = c
            .stop_capture()
            .map_err(|e| anyhow::anyhow!("stop_capture: {e}"))?;
        self.graph = Some(g.clone());
        Ok(g)
    }

    /// The text rows of positions [from, L) staged in s.x rows [0, L - from) (audio rows left for the
    /// encoder, which writes them at the same place).
    fn stage_rows(&self, ids: &[u32], at: usize, audio_tokens: usize, from: usize) -> Result<()> {
        let st = self.ckpt.st()?;
        let is_audio = |p: usize| p >= at && p < at + audio_tokens;
        let text: Vec<u32> = (from..ids.len())
            .filter(|&p| !is_audio(p))
            .map(|p| ids[p])
            .collect();
        let rows = match &self.embed_host {
            Some(t) => t.dequant_rows(&text),
            None => qwen3_tts_gpu::gpu::rows_f32(&st, &self.embed_rows, &text)?,
        };
        let hidden = self.hidden();
        let mut staged = vec![0f32; (ids.len() - from) * hidden];
        let mut r = 0;
        for p in from..ids.len() {
            if !is_audio(p) {
                staged[(p - from) * hidden..][..hidden]
                    .copy_from_slice(&rows[r * hidden..][..hidden]);
                r += 1;
            }
        }
        let buf = self.gpu.f32s(&staged);
        gemm::copy(&self.gpu, &buf, &self.s.x, 0, 0, staged.len());
        Ok(())
    }

    fn prompt_ids(&self, audio_tokens: usize, request: &Request) -> Result<(Vec<u32>, usize)> {
        let (ids, at) = self.tok.prompt(
            &request.context,
            audio_tokens,
            request.language.as_deref(),
            &request.prefix,
        )?;
        if ids.len() > MAX_ROWS || ids.len() >= MAX_POS {
            bail!("prompt of {} rows: at most {MAX_ROWS}", ids.len());
        }
        Ok((ids, at))
    }

    /// Prefill of positions [from, L) over the staged rows (positions < from already in the KV cache):
    /// leaves token 0 committed, pos = L, count = 1.
    fn prefill(&self, from: usize, total: usize, budget: usize) {
        let rows = total - from;
        self.init_state(budget);
        self.set_pos(from);
        let b = self.bufs();
        for l in &self.dec.layers {
            stack::layer_rows(&self.gpu, &self.dummy, &b, &self.dec, l, rows);
        }
        self.set_pos(total - 1);
        unsafe {
            tk::copy_row::launch_unchecked(
                self.c(),
                CubeCount::Static((self.hidden() / 256) as u32, 1, 1),
                CubeDim::new_1d(256),
                self.s.x.arg(),
                self.s.last.arg(),
                (rows - 1) as u32,
                self.hidden() as u32,
            );
        }
        self.head_and_pick(&self.s.last);
    }

    /// The prefill's logits at its last position (parity): runs encoder + prefill, reads them back.
    pub fn prefill_logits(
        &mut self,
        wav16k: &[f32],
        request: &Request,
    ) -> Result<(Vec<u32>, Vec<f32>)> {
        self.memo = None;
        let (mel, frames) = features(&self.mel, wav16k)?;
        let s_tok = tokens_for_frames(frames);
        let (ids, at) = self.prompt_ids(s_tok, request)?;
        self.stage_rows(&ids, at, s_tok, 0)?;
        self.encode_into(&mel, frames, at)?;
        self.prefill(0, ids.len(), 1);
        Ok((ids, self.gpu.read_f32(&self.s.logits)))
    }

    /// Teacher-forced logits (quantisation analysis): the prompt + audio + `forced` (a reference
    /// transcript's tokens) in ONE prefill, then the lm_head over the rows that predict each forced
    /// token and the one after the last: (forced.len() + 1) rows of vocab logits, and the encoder's
    /// output [S][1024] read on the way.
    pub fn forced_logits(
        &mut self,
        wav16k: &[f32],
        request: &Request,
        forced: &[u32],
    ) -> Result<(Vec<f32>, Vec<f32>)> {
        self.memo = None;
        let (mel, frames) = features(&self.mel, wav16k)?;
        let s_tok = tokens_for_frames(frames);
        let (mut ids, at) = self.prompt_ids(s_tok, request)?;
        let l = ids.len();
        ids.extend_from_slice(forced);
        if ids.len() > MAX_ROWS || ids.len() >= MAX_POS {
            bail!("{} forced rows: at most {MAX_ROWS}", ids.len());
        }
        self.stage_rows(&ids, at, s_tok, 0)?;
        self.encode_into(&mel, frames, at)?;
        let hidden = self.hidden();
        let enc = self.gpu.read_f32(&self.s.x)[at * hidden..(at + s_tok) * hidden].to_vec();
        self.init_state(1);
        self.set_pos(0);
        let b = self.bufs();
        for layer in &self.dec.layers {
            stack::layer_rows(&self.gpu, &self.dummy, &b, &self.dec, layer, ids.len());
        }
        let rows = forced.len() + 1;
        let vocab = self.cfg.text.vocab_size;
        gemm::rmsnorm(
            &self.gpu,
            &self.s.x,
            &self.dec.norm,
            &self.s.xn,
            rows,
            hidden,
            (l - 1) * hidden,
            0,
            self.dec.dims.eps,
        );
        let out = self.gpu.zeros(rows * vocab);
        Gemm::linear(&self.s.xn, &self.lm_head, &out, rows, vocab, hidden)
            .launch(&self.gpu, &self.dummy);
        Ok((self.gpu.read_f32(&out), enc))
    }

    /// Whole 8 s encoder windows of `ch` whose decoder rows the KV cache already holds from the last
    /// call: the prompt head is the same and every chunk of the window was complete then and now and
    /// is bit-for-bit the same (the features after the clip floor, so a moved floor is caught).
    fn reusable_windows(&self, ch: &Chunks, head: &[u32]) -> usize {
        let Some(m) = &self.memo else { return 0 };
        if !self.reuse || m.head != head || m.chunks.width != CHUNK || ch.width != CHUNK {
            return 0;
        }
        let per = self.cfg.audio.n_window_infer / CHUNK;
        let full = |c: &Chunks, i: usize| c.lens.get(i) == Some(&CHUNK);
        let mut w = 0;
        while (0..per).all(|j| {
            let i = w * per + j;
            full(ch, i) && full(&m.chunks, i) && ch.data[i] == m.chunks.data[i]
        }) {
            w += 1;
        }
        w
    }
}

/// What the last transcription left in the KV cache: the prompt head and the encoder's chunks.
struct Memo {
    head: Vec<u32>,
    chunks: Chunks,
}

impl Recognizer for GpuAsr {
    fn transcribe(&mut self, wav16k: &[f32], request: &Request) -> Result<Transcript> {
        let graph = self.graph()?;
        let mut timing = Timing::default();
        let t0 = Instant::now();
        if wav16k.len() <= qwen3_asr::mel::N_FFT {
            bail!(
                "{} samples: at least {} (25 ms) needed",
                wav16k.len(),
                qwen3_asr::mel::N_FFT + 1
            );
        }
        let (mel, frames) = self.mel.features_cached(&mut self.mel_cache, wav16k);
        let ch = Chunks::of(&mel, frames)?;
        timing.mel_s = t0.elapsed().as_secs_f64();
        let t1 = Instant::now();
        let s_tok = tokens_for_frames(frames);
        let (ids, at) = self.prompt_ids(s_tok, request)?;
        let reuse = self.reusable_windows(&ch, &ids[..at]);
        let per = self.cfg.audio.n_window_infer / CHUNK;
        let window_tokens = 13 * per;
        let from = if reuse > 0 {
            at + reuse * window_tokens
        } else {
            0
        };
        self.stage_rows(&ids, at, s_tok, from)?;
        self.encode_chunks(&ch, reuse * per, at + reuse * window_tokens - from)?;
        self.memo = Some(Memo {
            head: ids[..at].to_vec(),
            chunks: ch,
        });
        self.last_reused_windows = reuse;
        self.gpu.sync();
        timing.encoder_s = t1.elapsed().as_secs_f64();
        let t2 = Instant::now();
        let (budget, guard) = budget_of(request, wav16k.len());
        let budget = budget.min(MAX_POS - ids.len());
        self.prefill(from, ids.len(), budget);
        let st = self.gpu.read_u32(&self.s.st);
        timing.prefill_s = t2.elapsed().as_secs_f64();
        let t3 = Instant::now();
        let mut done = st[ST_DONE] != 0;
        let mut n = self.first_steps;
        let mut tokens: Vec<u32>;
        let mut stop;
        loop {
            if !done {
                for _ in 0..n {
                    // SAFETY: every buffer the graph uses is owned by `self`, alive, and used by this
                    // client's stream only.
                    unsafe { graph.replay() }.map_err(|e| anyhow::anyhow!("replay: {e}"))?;
                }
                n = self.chunk_steps;
            }
            let st = self.gpu.read_u32(&self.s.st);
            let all = self.gpu.read_u32(&self.s.tokens);
            let count = st[ST_COUNT] as usize;
            tokens = all[..count].to_vec();
            done = st[ST_DONE] != 0;
            stop = Stop::Budget;
            if let Some(last) = tokens.last()
                && self.tok.eos.contains(last)
            {
                tokens.pop();
                stop = Stop::Eos;
            }
            // The guard, on the host: cut at the first prefix where the runaway rule holds (what
            // the CPU loop would have stopped at).
            if guard && let Some(cut) = (1..=tokens.len()).find(|&i| text::runaway(&tokens[..i])) {
                tokens.truncate(cut);
                stop = Stop::Runaway;
                break;
            }
            if done {
                break;
            }
        }
        timing.decode_s = t3.elapsed().as_secs_f64();
        finish(&self.tok, request, tokens, stop, s_tok, ids.len(), timing)
    }

    fn tokenizer(&self) -> &AsrTokenizer {
        &self.tok
    }
}

pub fn wgpu_device(api: &str, kind: &str) -> Result<Device> {
    qwen3_tts_gpu::engine::wgpu_device(api, kind)
}

pub fn load_default(api: &str, kind: &str) -> Result<GpuAsr> {
    let d = wgpu_device(api, kind)?;
    GpuAsr::load(&d, &AsrPaths::default_paths())
}
