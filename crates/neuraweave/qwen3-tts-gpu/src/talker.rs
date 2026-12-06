//! The talker and the code predictor on the GPU: f16 weights, the prefill from text, and the frame
//! loop as ONE recorded launch sequence replayed for every frame.
//!
//! Everything a frame changes (talker position, frame index, end of speech, the draw seed) lives in
//! the device state buffer (kernels.rs, ST_*), so a frame recorded once replays unchanged for every
//! frame. End of speech is decided on the device (select_token marks it, `advance` stops counting);
//! the host reads the codes and the state back once per chunk, never per frame. [`GpuFrames`] keeps
//! the CPU core's `Frames` contract: an iterator of 16-code frames.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use cubecl::Device;
use cubecl::prelude::*;
use qwen3_tts::{ModelConfig, Options, Sampling, Voice};

use crate::gemm::{self, ACT_SILU, Gemm, Weights};
use crate::gpu::{Buf, Ckpt, Conversion, Gpu, rope_tables, rows_f32, tensor_f32};
use crate::kernels::{self, BLOCK, ST_DONE, ST_FRAME, ST_LEN};
use crate::quant::{Fmt, QTensor, Recipe};
use crate::rotate::Rot;
use crate::stack::{self, Bufs, load_net};

pub use crate::stack::{Dims, HEAD_DIM, Layer, Net, QCache, Seg, Source, VEC};

/// Codes a frame holds, as the frame kernels lay them (kernels.rs select_token's slot = pick * 16 + group; the analysis
/// log's rows): a checkpoint of another count is refused at load (Shape::of).
pub const CODEBOOKS: usize = 16;

/// The talker's and the code predictor's shapes, every one read from the checkpoint's config.json (0.6B: talker and
/// predictor 1024 wide; 1.7B: talker 2048, predictor 1024 behind small_to_mtp_projection).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub talker: Dims,
    pub pred: Dims,
    pub text_hidden: usize,
    pub talker_layers: usize,
    pub pred_layers: usize,
    /// Codebook 0's vocabulary (the talker's head).
    pub vocab: usize,
    /// Each later codebook's vocabulary (a predictor head).
    pub pred_vocab: usize,
    /// Codebooks after the first (the predictor's groups).
    pub groups: usize,
    pub eos: u32,
    pub theta: f32,
}

impl Shape {
    pub fn of(cfg: &ModelConfig) -> Result<Self> {
        let t = &cfg.talker_config;
        let p = &t.code_predictor_config;
        let s = Self {
            talker: Dims::new(t.hidden_size, t.intermediate_size, t.num_attention_heads, t.num_key_value_heads, t.head_dim, t.rms_norm_eps)?,
            pred: Dims::new(p.hidden_size, p.intermediate_size, p.num_attention_heads, p.num_key_value_heads, p.head_dim, p.rms_norm_eps)?,
            text_hidden: t.text_hidden_size,
            talker_layers: t.num_hidden_layers,
            pred_layers: p.num_hidden_layers,
            vocab: t.vocab_size,
            pred_vocab: p.vocab_size,
            groups: t.num_code_groups - 1,
            eos: t.codec_eos_token_id,
            theta: t.rope_theta as f32,
        };
        // What the kernels hold fixed: a frame's codes slot is 16 wide (select_token, talker_next_input readers), a pick
        // holds at most PER_UNIT x BLOCK logits, the predictor shares the talker's RoPE tables, the analysis log rows.
        if t.num_code_groups != CODEBOOKS {
            bail!("{} codebooks: the frame kernels run {CODEBOOKS}", t.num_code_groups);
        }
        let cap = kernels::PER_UNIT * BLOCK;
        if s.vocab > cap || s.pred_vocab > cap || s.vocab > kernels::LOG_VOCAB {
            bail!("vocabularies {} / {}: the sampler holds {cap}", s.vocab, s.pred_vocab);
        }
        if p.rope_theta != t.rope_theta {
            bail!("talker and predictor RoPE differ ({} / {})", t.rope_theta, p.rope_theta);
        }
        if s.vocab < qwen3_tts::talker::SUPPRESSED_TAIL || s.eos as usize >= s.vocab {
            bail!("codebook-0 vocabulary {} with eos {}", s.vocab, s.eos);
        }
        Ok(s)
    }

    /// The talker's row width (every prefill, track and codec row).
    pub fn hidden(&self) -> usize {
        self.talker.hidden
    }

    /// The first codebook-0 token the sampler never picks (the control tail, EOS aside).
    pub fn suppress_from(&self) -> usize {
        self.vocab - qwen3_tts::talker::SUPPRESSED_TAIL
    }

    /// The predictor runs narrower than the talker: its inputs pass small_to_mtp_projection.
    pub fn projected(&self) -> bool {
        self.pred.hidden != self.talker.hidden
    }

    /// Residual taps per frame: after each talker layer (decode step), then after each predictor layer of each group.
    pub fn tap_slots(&self) -> usize {
        self.talker_layers + self.groups * self.pred_layers
    }
}

/// The whole rows (`hidden` floats each: the talker's width, Shape::hidden) `next` shares with `last` from row 0,
/// compared bit for bit (a row that differs in any float ends the prefix: a reused key or value is then exactly the one
/// a full prefill would compute).
pub fn shared_prefix_rows(last: &[f32], next: &[f32], hidden: usize) -> usize {
    last.chunks_exact(hidden)
        .zip(next.chunks_exact(hidden))
        .take_while(|(a, b)| a.iter().zip(b.iter()).all(|(x, y)| x.to_bits() == y.to_bits()))
        .count()
}

/// Talker KV cache length (prefill + frames): attention's shared score row is this long. OURS, not the model's: the
/// checkpoint's talker config says max_position_embeddings 32768 (RoPE theta 1e6); 1024 is what this engine allocates
/// (0.6B: KV 8 heads x 128 x f32, k and v, 28 layers: 229 KB a position, 235 MB at 1024). A research build may set another
/// with the env QWEN_TTS_MAX_POS at COMPILE time (the read-aloud context round, 2026-12-05); attention reads only the
/// keys in use, so a longer cache costs memory, and time only when its positions are filled.
pub const TALKER_MAX_POS: usize = match option_env!("QWEN_TTS_MAX_POS") {
    Some(s) => parse_usize(s),
    None => 1024,
};

const fn parse_usize(s: &str) -> usize {
    let b = s.as_bytes();
    let mut i = 0;
    let mut n = 0usize;
    while i < b.len() {
        assert!(b[i].is_ascii_digit(), "QWEN_TTS_MAX_POS: digits only");
        n = n * 10 + (b[i] - b'0') as usize;
        i += 1;
    }
    assert!(n >= 512 && n <= 8192, "QWEN_TTS_MAX_POS: 512 to 8192");
    n
}
/// THE ALIGNMENT HEAD (the one-take probe, E:\ml-tools\batch49\int49-voice-stream\align): on a dual-track read, the key
/// position head 0 of layer 6 attends to most walks the text track in step with the speech (the most monotone of the
/// 448 heads over 14 takes: 95% of frames; cuts at its crossings put every sentence's words in its own clip, by ASR). It
/// runs a few tokens AHEAD of the word being spoken: a sentence ends at the pause just after it reaches the next
/// sentence's first token (reading.rs).
pub const ALIGN_LAYER: usize = 6;
pub const ALIGN_HEAD: usize = 0;
pub const PRED_MAX_POS: usize = 32;
/// Rows one prefill PASS takes at most (the scratch buffers' height). A longer prefill (a reading context past it) runs
/// as several passes of at most this many rows, each at its own positions (begin_with: THE CHUNKED PREFILL), so the
/// scratch stays this size whatever the context.
pub const MAX_ROWS: usize = 256;
/// Prefill rows at most in all: the talker's positions less one frame.
pub const PREFILL_ROWS_MAX: usize = TALKER_MAX_POS - 2;
/// The chat template around the text (qwen3_tts::talker ROLE_TOKENS / TAIL_TOKENS).
const ROLE_TOKENS: usize = 3;
const TAIL_TOKENS: usize = 5;

pub struct Scratch {
    pub x: Buf,
    pub xn: Buf,
    pub qkv: Buf,
    pub q: Buf,
    pub attn: Buf,
    pub gate: Buf,
    pub up: Buf,
    pub act: Buf,
    pub last: Buf,
    pub h: Buf,
    /// The predictor's first input under a rotation: M h (rotate.rs).
    pub h2: Buf,
    /// The predictor's input rows at the talker's width, before small_to_mtp_projection (a projected predictor only).
    pub stage: Buf,
    pub logits: Buf,
    pub seen: Buf,
    pub codes: Buf,
    pub cos: Buf,
    pub sin: Buf,
    pub st: Buf,
}

/// Token choice of one synthesis, as baked into a recorded frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mode {
    talker: Option<(u32, u32)>,
    predictor: Option<(u32, u32)>,
    penalty: u32,
}

impl Mode {
    pub fn of(o: &Options) -> Self {
        let s = |s: Option<Sampling>| s.map(|s| (s.temperature.to_bits(), s.top_k as u32));
        Self {
            talker: s(o.talker),
            predictor: s(o.predictor),
            penalty: o.repetition_penalty.to_bits(),
        }
    }
}

/// Teacher-forced analysis (quant sweeps): every pick takes its token from `forced`, every logits
/// row is logged, and with `taps` every layer's residual stream after the layer is logged too.
pub struct Analysis {
    pub forced: Buf,
    pub log: Buf,
    pub hid: Option<Buf>,
    pub frames: usize,
}

/// QWEN_TTS_PLAIN=1: plain launches instead of the replayed graph (a debugging switch).
fn plain_launches() -> bool {
    std::env::var("QWEN_TTS_PLAIN").is_ok_and(|v| v == "1")
}

pub struct GpuTalker {
    pub gpu: Gpu,
    dummy: Buf,
    pub talker: Net,
    pub predictor: Net,
    pub codec_head: Weights,
    pub codec_emb: Weights,
    pub pred_heads: Weights,
    pub pred_emb: Weights,
    /// Host copies of the tables the prefill reads rows of.
    codec_emb_host: QTensor,
    /// The predictor's 15 code embeddings (rows g*PRED_VOCAB + code) and text_pad's projection: what a codec frame of
    /// the reading context is embedded from (context_rows; the talker's decode input of that frame).
    pred_emb_host: QTensor,
    pad_host: Vec<f32>,
    text_emb: Option<QTensor>,
    pub analysis: Option<Analysis>,
    /// The attention probe's log (kernels attention_probe; plain launches only, QWEN_TTS_PLAIN=1): per frame, per talker
    /// layer, per head, the expected key position and the argmax. Research instrument of the one-take probe.
    pub attn_probe: Option<Buf>,
    /// THE ALIGNMENT READOUT (kernels attention_argmax): while `aligning`, the key position ALIGN_HEAD of ALIGN_LAYER
    /// attends to most at each frame, read back with the codes into `aligned` (one value a frame of the utterance).
    align: Buf,
    aligning: bool,
    pub aligned: std::rc::Rc<std::cell::RefCell<Vec<u32>>>,
    /// Under a rotation: M = Q^T diag(g) Q, the talker-to-predictor handoff (rotate.rs).
    pub handoff: Option<Weights>,
    /// small_to_mtp_projection (weight, bias) when the predictor is narrower than the talker (Shape::projected).
    mtp: Option<(Weights, Buf)>,
    /// Every width and count of this checkpoint (its config.json).
    pub shape: Shape,
    /// Weight bytes as stored on the device (matrices only).
    pub weight_bytes: usize,
    pub pad: Buf,
    /// THE TEXT TRACK (kernels ST_TRAIL): the rows a decode input adds, row min(frame, track length); TALKER_MAX_POS + 1
    /// rows, written by every begin (one text_pad row when the text is all in the prefill).
    track: Buf,
    fc1: Weights,
    b1: Buf,
    fc2: Weights,
    b2: Buf,
    pub s: Scratch,
    /// Recorded frames by (mode, analysis level: 0 none, 1 forced + logits log, 2 + taps). An
    /// analysis graph holds the analysis buffers' handles: they live as long as this talker.
    graphs: HashMap<(Mode, u8), cubecl::client::Graph>,
    pub cfg: ModelConfig,
    ckpt: Ckpt,
    pub conversion: Conversion,
    /// THE KV PREFIX (exact reuse, the read-aloud context round 2026-12-05): the input rows of the last prefill, whose
    /// keys and values sit in the cache at positions 0..len/HIDDEN until anything else writes there (a graph recorded,
    /// the compile pass, the held state: forget_kv). Empty = nothing known.
    kv_rows: Vec<f32>,
    /// Whether a prefill reuses the cache's rows its input shares with the last prefill (off: every prefill from row 0).
    kv_reuse: bool,
    /// Rows the last prefill took from the cache instead of encoding them.
    pub last_reused: usize,
}

impl GpuTalker {
    /// `model_dir` holds config.json + model.safetensors of the talker checkpoint (plain: f16).
    pub fn load(device: &Device, model_dir: &Path) -> Result<Self> {
        Self::load_with(device, model_dir, None, None)
    }

    /// As `load`, a plain checkpoint quantised by `recipe` (a quantised one is taken as stored),
    /// `cache` keeping the quantised host tables between loads of one process.
    pub fn load_with(
        device: &Device,
        model_dir: &Path,
        recipe: Option<&Recipe>,
        cache: Option<&QCache>,
    ) -> Result<Self> {
        let t0 = Instant::now();
        let gpu = Gpu::new(device.client());
        let cfg = ModelConfig::load(&model_dir.join("config.json"))?;
        let shape = Shape::of(&cfg)?;
        let (hidden, pred_hidden) = (shape.talker.hidden, shape.pred.hidden);
        if recipe.and_then(|r| r.rotate).is_some() && (hidden != crate::rotate::N || pred_hidden != crate::rotate::N) {
            bail!("a rotated recipe runs {}-wide nets only (rotate.rs)", crate::rotate::N);
        }
        let ckpt = Ckpt::open(&model_dir.join("model.safetensors"))?;
        let mut at = t0;
        crate::gpu::stage("talker.open", &mut at);
        ckpt.split_read("talker");
        let mut bytes = 0usize;
        let mut handoff_w: Option<Vec<f32>> = None;
        let (
            talker,
            predictor,
            heads,
            embs,
            codec_head,
            codec_emb_host,
            text_emb,
            fc1,
            b1,
            fc2,
            b2,
            mtp,
        ) = {
            let st = ckpt.st()?;
            let rot = recipe.and_then(|r| r.rotate).map(Rot::new);
            if let Some(r) = &rot {
                let g = tensor_f32(&st, "talker.model.norm.weight")?;
                handoff_w = Some(r.handoff(&g));
            }
            let src = Source {
                rot: rot.as_ref(),
                st: &st,
                recipe,
                cache,
            };
            let talker = load_net(
                &gpu,
                &src,
                "talker.model",
                shape.talker_layers,
                TALKER_MAX_POS,
                shape.talker,
                &mut bytes,
            )?;
            crate::gpu::stage("talker.net", &mut at);
            let predictor = load_net(
                &gpu,
                &src,
                "talker.code_predictor.model",
                shape.pred_layers,
                PRED_MAX_POS,
                shape.pred,
                &mut bytes,
            )?;
            let mtp = if shape.projected() {
                let w = src.get("talker.code_predictor.small_to_mtp_projection.weight")?;
                if (w.n, w.k) != (pred_hidden, hidden) {
                    bail!("small_to_mtp_projection {}x{}: expected {pred_hidden}x{hidden}", w.n, w.k);
                }
                bytes += w.bytes();
                Some((
                    Weights::from_q(&gpu, &w),
                    gpu.f32s(&src.vector("talker.code_predictor.small_to_mtp_projection.bias")?),
                ))
            } else {
                None
            };
            let mut heads: Option<QTensor> = None;
            let mut embs: Option<QTensor> = None;
            for g in 0..shape.groups {
                for (acc, n) in [
                    (
                        &mut heads,
                        format!("talker.code_predictor.lm_head.{g}.weight"),
                    ),
                    (
                        &mut embs,
                        format!("talker.code_predictor.model.codec_embedding.{g}.weight"),
                    ),
                ] {
                    let t = src.get(&n)?;
                    match acc {
                        Some(a) => a.append(&t)?,
                        None => *acc = Some(t),
                    }
                }
            }
            let (heads, embs) = (heads.unwrap(), embs.unwrap());
            crate::gpu::stage("talker.predictor+heads", &mut at);
            let codec_head = src.get("talker.codec_head.weight")?;
            let codec_emb = src.get("talker.model.codec_embedding.weight")?;
            // The text embedding (151936 x 2048) stays on the host: the prefill reads a few rows.
            // Plain and f16 by the recipe: rows straight from the checkpoint, no table built.
            let te = "talker.model.text_embedding.weight";
            let text_emb = if st.tensor(te).is_ok()
                && recipe.and_then(|r| r.fmt_of(te)).unwrap_or(Fmt::F16) == Fmt::F16
            {
                None
            } else {
                Some(src.get(te)?)
            };
            let fc1 = src.get("talker.text_projection.linear_fc1.weight")?;
            let fc2 = src.get("talker.text_projection.linear_fc2.weight")?;
            bytes += heads.bytes() + embs.bytes() + codec_head.bytes() + codec_emb.bytes();
            bytes += fc1.bytes() + fc2.bytes();
            (
                talker,
                predictor,
                heads,
                embs,
                codec_head,
                codec_emb,
                text_emb,
                Weights::from_q(&gpu, &fc1),
                gpu.f32s(&tensor_f32(&st, "talker.text_projection.linear_fc1.bias")?),
                Weights::from_q(&gpu, &fc2),
                gpu.f32s(&src.vector("talker.text_projection.linear_fc2.bias")?),
                mtp,
            )
        };
        crate::gpu::stage("talker.rest", &mut at);
        let (cos, sin) = rope_tables(TALKER_MAX_POS, HEAD_DIM, shape.theta);
        // Scratch for the wider of the two nets (the talker's at both sizes), the text projection's rows included.
        let (tk, pr) = (&shape.talker, &shape.pred);
        let wide = shape.text_hidden.max(hidden).max(pred_hidden);
        let s = Scratch {
            x: gpu.zeros(MAX_ROWS * wide),
            xn: gpu.zeros(MAX_ROWS * wide),
            qkv: gpu.zeros(MAX_ROWS * tk.qkv().max(pr.qkv())),
            q: gpu.zeros(MAX_ROWS * tk.attn().max(pr.attn())),
            attn: gpu.zeros(MAX_ROWS * tk.attn().max(pr.attn())),
            gate: gpu.zeros(MAX_ROWS * tk.inter.max(pr.inter)),
            up: gpu.zeros(MAX_ROWS * tk.inter.max(pr.inter)),
            act: gpu.zeros(MAX_ROWS * tk.inter.max(pr.inter)),
            last: gpu.zeros(hidden.max(pred_hidden)),
            h: gpu.zeros(hidden),
            h2: gpu.zeros(hidden),
            stage: gpu.zeros(if shape.projected() { 2 * hidden } else { 1 }),
            logits: gpu.zeros(shape.vocab.max(shape.pred_vocab)),
            seen: gpu.u32s(&vec![0; shape.vocab]),
            codes: gpu.u32s(&vec![0; (TALKER_MAX_POS + 2) * (shape.groups + 1)]),
            cos: gpu.f32s(&cos),
            sin: gpu.f32s(&sin),
            st: gpu.u32s(&[0; ST_LEN]),
        };
        let mut m = Self {
            dummy: gpu.zeros(1),
            pad: gpu.zeros(hidden),
            track: gpu.zeros((TALKER_MAX_POS + 1) * hidden),
            mtp,
            shape,
            talker,
            predictor,
            codec_head: Weights::from_q(&gpu, &codec_head),
            codec_emb: Weights::from_q(&gpu, &codec_emb_host),
            pred_heads: Weights::from_q(&gpu, &heads),
            pred_emb: Weights::from_q(&gpu, &embs),
            pred_emb_host: embs,
            pad_host: Vec::new(),
            codec_emb_host,
            text_emb,
            analysis: None,
            attn_probe: None,
            align: gpu.u32s(&vec![0; TALKER_MAX_POS + 2]),
            aligning: false,
            aligned: Default::default(),
            handoff: handoff_w
                .map(|m| -> Result<Weights> {
                    Ok(Weights::from_q(
                        &gpu,
                        &QTensor::quantize(&m, hidden, hidden, Fmt::F16)?,
                    ))
                })
                .transpose()?,
            weight_bytes: bytes,
            fc1,
            b1,
            fc2,
            b2,
            s,
            graphs: HashMap::new(),
            cfg,
            ckpt,
            conversion: Conversion::default(),
            kv_rows: Vec::new(),
            kv_reuse: false,
            last_reused: 0,
            gpu,
        };
        crate::gpu::stage("talker.scratch+upload", &mut at);
        // text_projection(text_embedding[tts_pad]): the constant every decode input adds.
        let pad = m.text_project(&[m.cfg.tts_pad_token_id])?;
        m.pad = m.gpu.f32s(&pad);
        m.pad_host = pad;
        m.gpu.sync();
        eprintln!("talker load {:.2} s", t0.elapsed().as_secs_f64());
        Ok(m)
    }

    fn c(&self) -> &cubecl::client::Client {
        &self.gpu.client
    }

    /// Text tokens through the text projection (Linear + SiLU + Linear) on the device: [n][1024].
    pub fn text_project(&self, ids: &[u32]) -> Result<Vec<f32>> {
        if ids.len() > MAX_ROWS {
            bail!("{} text tokens: at most {MAX_ROWS}", ids.len());
        }
        let rows = match &self.text_emb {
            Some(t) => t.dequant_rows(ids),
            None => rows_f32(&self.ckpt.st()?, "talker.model.text_embedding.weight", ids)?,
        };
        let n = ids.len();
        let staged = self.gpu.f32s(&rows);
        let s = &self.s;
        let (th, hidden) = (self.shape.text_hidden, self.shape.hidden());
        Gemm {
            bias: Some(&self.b1),
            act: ACT_SILU,
            ..Gemm::linear(&staged, &self.fc1, &s.xn, n, th, th)
        }
        .launch(&self.gpu, &self.dummy);
        Gemm {
            bias: Some(&self.b2),
            ..Gemm::linear(&s.xn, &self.fc2, &s.x, n, hidden, th)
        }
        .launch(&self.gpu, &self.dummy);
        let all = self.gpu.read_f32(&s.x);
        Ok(all[..n * hidden].to_vec())
    }

    /// The reading context's rows (context.rs), [n][1024]: each text part's ids (TextTokenizer::encode_context)
    /// projected with no codec row added, each codec frame as the talker's own decode input of it (kernels.rs
    /// next_input: codec_emb[c0] + pred_emb[g-1][c_g] for g = 1..15 + text_pad), from the host tables the prefill reads.
    pub fn context_rows(&self, parts: &[ContextRows]) -> Result<Vec<f32>> {
        let mut out = Vec::new();
        for part in parts {
            match part {
                ContextRows::TextIds(ids) => out.extend(self.text_project_all(ids)?),
                ContextRows::Frames(frames) => out.extend(self.frame_rows(frames)?),
            }
        }
        Ok(out)
    }

    /// Codec frames as talker input rows: codec_emb[c0] + the predictor's embeddings of codes 1..15 (row g*PRED_VOCAB +
    /// code), then text_pad: exactly what the frame loop feeds back (kernels talker_next_input) and what the reference's
    /// generate_icl_prompt builds for ref_code in non-streaming mode (the audio-context probe's validated path).
    pub fn frame_rows(&self, frames: &[Vec<u32>]) -> Result<Vec<f32>> {
        let mut out = self.codec_rows(frames)?;
        for row in out.chunks_mut(self.shape.hidden()) {
            for (a, p) in row.iter_mut().zip(&self.pad_host) {
                *a += p;
            }
        }
        Ok(out)
    }

    /// Codec frames as their codec embedding sums alone (codec_emb[c0] + pred_emb[g-1][c_g]), no text row: the codec
    /// track of the streaming in-context prompt (qwen_tts generate_icl_prompt, modeling_qwen3_tts.py:1983-1998).
    fn codec_rows(&self, frames: &[Vec<u32>]) -> Result<Vec<f32>> {
        let (hidden, groups, pv) = (self.shape.hidden(), self.shape.groups, self.shape.pred_vocab);
        let mut out = Vec::with_capacity(frames.len() * hidden);
        for f in frames {
            if f.len() != groups + 1 {
                bail!("a codec frame of {} codes; the talker's is {}", f.len(), groups + 1);
            }
            let mut acc = self.codec_emb_host.dequant_rows(&[f[0]]);
            let ids: Vec<u32> = (0..groups).map(|g| (g * pv) as u32 + f[g + 1]).collect();
            let rows = self.pred_emb_host.dequant_rows(&ids);
            for g in 0..groups {
                for d in 0..hidden {
                    acc[d] += rows[g * hidden + d];
                }
            }
            out.extend(acc);
        }
        Ok(out)
    }

    /// Text tokens through the text projection, any number (MAX_ROWS at a time).
    pub fn text_project_all(&self, ids: &[u32]) -> Result<Vec<f32>> {
        let mut out = Vec::with_capacity(ids.len() * self.shape.hidden());
        for part in ids.chunks(MAX_ROWS) {
            out.extend(self.text_project(part)?);
        }
        Ok(out)
    }

    /// THE DUAL-TRACK PREFILL (streaming text; qwen_tts modeling_qwen3_tts.py:2199-2232, `non_streaming_mode=False`):
    /// role | control rows (the speaker kept) | proj(first text token) + codec bos. Returned with THE TEXT TRACK: the
    /// rest of the text then tts_eos, one row a frame (each decode input adds its frame's row, then text_pad: 1689-1692).
    /// The text runs ahead of the speech (one token every 80 ms), so the whole text has entered after as many frames
    /// as it has tokens, and the prefill is a few rows whatever the text's length.
    pub fn prefill_embeds_streaming(&self, input_ids: &[u32], voice: &Voice) -> Result<(Vec<f32>, Vec<f32>)> {
        self.prefill_embeds_lookahead(input_ids, voice, 0)
    }

    /// As `prefill_embeds_streaming`, with the first `lookahead` text tokens in the prefill as the non-streaming form
    /// lays text (each + codec pad, modeling_qwen3_tts.py:2205-2216) before the dual-track start row: the talker reads
    /// that much text before its first frame. Text token i keeps key position (head rows) + i either way. MEASURED, NOT
    /// SHIPPED (one-take probe, probe-la0/6/12): 6 tokens fixed one garbled Japanese start in 8 takes and skipped an
    /// English sentence in another; 12 garbled a Japanese take whole. The reads use 0, the reference's own form.
    pub fn prefill_embeds_lookahead(&self, input_ids: &[u32], voice: &Voice, lookahead: usize) -> Result<(Vec<f32>, Vec<f32>)> {
        let text_ids = self.text_ids(input_ids)?;
        let l = lookahead.min(text_ids.len() - 1);
        // One projection for the head's rows and the whole text (first audio: one device round trip, not three).
        let (mut out, specials, text) = self.head_rows(input_ids, voice, text_ids)?;
        let hd = self.shape.hidden();
        let cpad = self.codec_emb_host.dequant_rows(&[self.cfg.talker_config.codec_pad_id]);
        for r in 0..l {
            out.extend(text[r * hd..(r + 1) * hd].iter().zip(&cpad).map(|(a, b)| a + b));
        }
        let cbos = self.codec_emb_host.dequant_rows(&[self.cfg.talker_config.codec_bos_id]);
        out.extend(text[l * hd..(l + 1) * hd].iter().zip(&cbos).map(|(a, b)| a + b));
        let mut track = text[(l + 1) * hd..].to_vec();
        track.extend_from_slice(&specials.eos);
        Ok((out, track))
    }

    /// THE DUAL-TRACK IN-CONTEXT PREFILL (qwen_tts generate_icl_prompt streaming branch, modeling_qwen3_tts.py:2014-2019):
    /// the text track proj(ref words ++ text) ++ tts_eos laid over the codec track codec bos ++ the ref frames, row by
    /// row; the text rows past the codec rows are the text track, else the text is padded with text_pad and the track is
    /// empty. role | control | the overlay, and the text track.
    pub fn prefill_embeds_streaming_icl(&self, input_ids: &[u32], voice: &Voice, ref_text_ids: &[u32], ref_frames: &[Vec<u32>]) -> Result<(Vec<f32>, Vec<f32>)> {
        let text_ids = self.text_ids(input_ids)?;
        let mut ids = ref_text_ids.to_vec();
        ids.extend_from_slice(text_ids);
        let (mut out, specials, mut text) = self.head_rows(input_ids, voice, &ids)?;
        text.extend_from_slice(&specials.eos);
        let mut codec = self.codec_emb_host.dequant_rows(&[self.cfg.talker_config.codec_bos_id]);
        codec.extend(self.codec_rows(ref_frames)?);
        let hd = self.shape.hidden();
        let (t, c) = (text.len() / hd, codec.len() / hd);
        for r in 0..c {
            let trow: &[f32] = if r < t { &text[r * hd..(r + 1) * hd] } else { &specials.pad };
            out.extend(trow.iter().zip(&codec[r * hd..(r + 1) * hd]).map(|(a, b)| a + b));
        }
        let track = if t > c { text[c * hd..].to_vec() } else { Vec::new() };
        Ok((out, track))
    }

    /// The text between the chat template's tokens (at least one).
    fn text_ids<'i>(&self, input_ids: &'i [u32]) -> Result<&'i [u32]> {
        if input_ids.len() <= ROLE_TOKENS + TAIL_TOKENS {
            bail!("no text between the chat template's tokens");
        }
        Ok(&input_ids[ROLE_TOKENS..input_ids.len() - TAIL_TOKENS])
    }

    /// The rows every prefill starts with: role (3) | control rows (tts pad ... tts bos, each + its codec control row,
    /// the speaker's among them), the projected tts specials, and extra projected in the same pass.
    fn head_rows(&self, input_ids: &[u32], voice: &Voice, extra: &[u32]) -> Result<(Vec<f32>, Specials, Vec<f32>)> {
        let c = &self.cfg.talker_config;
        let mut control = voice.control_ids(c);
        let speaker_at = control.len() - 1;
        control.extend([c.codec_pad_id, c.codec_bos_id]);
        let n = control.len();
        let mut ids: Vec<u32> = input_ids[..ROLE_TOKENS].to_vec();
        ids.extend([self.cfg.tts_bos_token_id, self.cfg.tts_eos_token_id, self.cfg.tts_pad_token_id]);
        ids.extend_from_slice(extra);
        let mut proj = self.text_project_all(&ids)?;
        let hd = self.shape.hidden();
        let extra_rows = proj.split_off((ROLE_TOKENS + 3) * hd);
        let row = |i: usize| proj[i * hd..(i + 1) * hd].to_vec();
        let specials = Specials { bos: row(3), eos: row(4), pad: row(5) };
        let mut out = proj[..ROLE_TOKENS * hd].to_vec();
        let mut ctl = self.codec_emb_host.dequant_rows(&control[..n - 1]);
        if let Some(v) = voice.speaker_vector() {
            if v.len() != hd {
                bail!("speaker vector of {} floats; the talker's row is {hd}", v.len());
            }
            ctl[speaker_at * hd..(speaker_at + 1) * hd].copy_from_slice(v);
        }
        for i in 0..n - 1 {
            let t = if i < n - 2 { &specials.pad } else { &specials.bos };
            out.extend(t.iter().zip(&ctl[i * hd..(i + 1) * hd]).map(|(a, b)| a + b));
        }
        Ok((out, specials, extra_rows))
    }

    /// THE IN-CONTEXT (ICL) PREFILL (the reader's previous sentence with its audio; reference qwen_tts generate,
    /// non-streaming mode, the audio-context probe's winner): role | control (the speaker kept) | proj(ref words ++ the
    /// text's words) + eos, each + codec pad | codec bos + pad | each ref frame. Generation goes on after the last ref
    /// frame, so the model continues its own voice into the new words.
    pub fn prefill_embeds_icl(&self, input_ids: &[u32], voice: &Voice, ref_text_ids: &[u32], ref_frames: &[Vec<u32>]) -> Result<Vec<f32>> {
        let mut ids = input_ids[..ROLE_TOKENS].to_vec();
        ids.extend_from_slice(ref_text_ids);
        ids.extend_from_slice(&input_ids[ROLE_TOKENS..]);
        let mut out = self.prefill_embeds(&ids, voice)?;
        out.extend(self.frame_rows(ref_frames)?);
        Ok(out)
    }

    /// Every preset speaker's name and control row (read from the checkpoint as the prefill reads
    /// it), sorted by name.
    pub fn preset_speakers(&self) -> Result<Vec<(String, Vec<f32>)>> {
        // The host copy the prefill reads (dequantised when the checkpoint stores the table quantised).
        qwen3_tts::talker::preset_rows(&self.cfg.talker_config, |id| {
            Ok(self.codec_emb_host.dequant_rows(&[id]))
        })
    }

    /// The prefill embeddings of a synthesis (qwen3_tts Talker::prefill, the same composition): the
    /// text rows projected on the device, the codec control rows read from the checkpoint.
    pub fn prefill_embeds(&self, input_ids: &[u32], voice: &Voice) -> Result<Vec<f32>> {
        if input_ids.len() <= ROLE_TOKENS + TAIL_TOKENS {
            bail!("no text between the chat template's tokens");
        }
        let c = &self.cfg.talker_config;
        let mut control = voice.control_ids(c);
        let speaker_at = control.len() - 1;
        control.extend([c.codec_pad_id, c.codec_bos_id]);
        let n = control.len();
        let text_ids = &input_ids[ROLE_TOKENS..input_ids.len() - TAIL_TOKENS];
        let mut ids: Vec<u32> = input_ids[..ROLE_TOKENS].to_vec();
        ids.extend([
            self.cfg.tts_bos_token_id,
            self.cfg.tts_eos_token_id,
            self.cfg.tts_pad_token_id,
        ]);
        ids.extend(text_ids);
        // Any number of tokens (an in-context reference of several sentences can pass MAX_ROWS).
        let proj = self.text_project_all(&ids)?;
        let hd = self.shape.hidden();
        let row = |i: usize| &proj[i * hd..(i + 1) * hd];
        let (bos, eos, pad) = (row(3), row(4), row(5));
        let codec = |ids: &[u32]| -> Result<Vec<f32>> { Ok(self.codec_emb_host.dequant_rows(ids)) };
        let mut out = Vec::with_capacity((ROLE_TOKENS + n + text_ids.len() + 1) * hd);
        for i in 0..ROLE_TOKENS {
            out.extend_from_slice(row(i));
        }
        let mut ctl = codec(&control[..n - 1])?;
        if let Some(v) = voice.speaker_vector() {
            if v.len() != hd {
                bail!("speaker vector of {} floats; the talker's row is {hd}", v.len());
            }
            ctl[speaker_at * hd..(speaker_at + 1) * hd].copy_from_slice(v);
        }
        for i in 0..n - 1 {
            let t = if i < n - 2 { pad } else { bos };
            out.extend(
                t.iter()
                    .zip(&ctl[i * hd..(i + 1) * hd])
                    .map(|(a, b)| a + b),
            );
        }
        let cpad = codec(&[c.codec_pad_id])?;
        for i in 0..=text_ids.len() {
            let t = if i < text_ids.len() { row(6 + i) } else { eos };
            out.extend(t.iter().zip(&cpad).map(|(a, b)| a + b));
        }
        let cbos = codec(&[c.codec_bos_id])?;
        out.extend(pad.iter().zip(&cbos).map(|(a, b)| a + b));
        Ok(out)
    }

    /// The stack's matvec (stack::mv) on this talker's device.
    #[allow(clippy::too_many_arguments)]
    fn mv(
        &self,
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
        eps: f32,
    ) {
        stack::mv(
            &self.gpu, x, w, g, out, k, n_out, rows, w_off, norm, acc, out_ld, out_off, "head", eps,
        )
    }

    /// A head matvec (codebook logits, the rotation's handoff): `eps` the norm's when `norm`.
    #[allow(clippy::too_many_arguments)]
    fn matvec(
        &self,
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
        eps: f32,
    ) {
        self.mv(x, w, g, out, k, n_out, rows, w_off, norm, acc, n_out, 0, eps)
    }

    fn log_logits(&self, vocab: usize, frame_add: u32, slot_add: u32) {
        if let Some(a) = &self.analysis {
            unsafe {
                kernels::log_logits::launch_unchecked(
                    self.c(),
                    CubeCount::Static(vocab.div_ceil(256) as u32, 1, 1),
                    CubeDim::new_1d(256),
                    self.s.logits.arg(),
                    a.log.arg(),
                    self.s.st.arg(),
                    frame_add,
                    slot_add,
                    vocab as u32,
                )
            }
        }
    }

    /// Analysis: the residual stream (row `row` of s.x) into tap slot `slot` of this frame. Rows of the talker's width:
    /// a projected predictor's narrower stream is refused at set_analysis.
    fn tap(&self, slot: usize, row: usize) {
        if let Some(Analysis { hid: Some(h), .. }) = &self.analysis {
            let hidden = self.shape.hidden();
            unsafe {
                kernels::log_hidden::launch_unchecked(
                    self.c(),
                    CubeCount::Static((hidden / 256) as u32, 1, 1),
                    CubeDim::new_1d(256),
                    self.s.x.arg(),
                    h.arg(),
                    self.s.st.arg(),
                    slot as u32,
                    self.shape.tap_slots() as u32,
                    hidden as u32,
                    row as u32,
                )
            }
        }
    }

    /// The stack's view of this talker's scratch and state.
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

    fn layer_step(&self, net: &Net, l: &Layer, rows: usize, pos0: usize, dynamic: bool) {
        stack::layer_step(&self.gpu, &self.bufs(), net, l, rows, pos0, dynamic);
    }

    fn layer_rows(&self, net: &Net, l: &Layer, rows: usize) {
        stack::layer_rows(&self.gpu, &self.dummy, &self.bufs(), net, l, rows);
    }

    /// Row `rows - 1` of s.x (rows of `width`) into s.last.
    fn copy_last(&self, rows: usize, width: usize) {
        unsafe {
            kernels::copy_row::launch_unchecked(
                self.c(),
                CubeCount::Static((width / 256) as u32, 1, 1),
                CubeDim::new_1d(256),
                self.s.x.arg(),
                self.s.last.arg(),
                (rows - 1) as u32,
                width as u32,
            );
        }
    }

    /// Talker over `rows` rows of s.x at st[POS]..; leaves the normed last hidden in s.h and the
    /// codebook-0 logits in s.logits.
    fn talker_forward(&self, rows: usize) {
        let d = self.shape.talker;
        for (i, l) in self.talker.layers.iter().enumerate() {
            if rows == 1 {
                self.layer_step(&self.talker, l, 1, 0, true);
                if let Some(log) = &self.attn_probe {
                    unsafe {
                        kernels::attention_probe::launch_unchecked(
                            self.c(),
                            CubeCount::Static(d.heads as u32, 1, 1),
                            CubeDim::new_1d(BLOCK as u32),
                            self.s.q.arg(),
                            l.kc.arg(),
                            log.arg(),
                            self.s.st.arg(),
                            d.heads as u32,
                            d.kv_heads as u32,
                            TALKER_MAX_POS as u32,
                            i as u32,
                            self.shape.talker_layers as u32,
                            TALKER_MAX_POS,
                        )
                    }
                }
                if self.aligning && i == ALIGN_LAYER {
                    unsafe {
                        kernels::attention_argmax::launch_unchecked(
                            self.c(),
                            CubeCount::Static(1, 1, 1),
                            CubeDim::new_1d(BLOCK as u32),
                            self.s.q.arg(),
                            l.kc.arg(),
                            self.align.arg(),
                            self.s.st.arg(),
                            ALIGN_HEAD as u32,
                            (d.heads / d.kv_heads) as u32,
                            TALKER_MAX_POS as u32,
                            TALKER_MAX_POS,
                        )
                    }
                }
                self.tap(i, 0);
            } else {
                self.layer_rows(&self.talker, l, rows);
            }
        }
        self.copy_last(rows, d.hidden);
        gemm::rmsnorm(
            &self.gpu,
            &self.s.last,
            &self.talker.norm,
            &self.s.h,
            1,
            d.hidden,
            0,
            0,
            d.eps,
        );
        self.matvec(
            &self.s.h,
            &self.codec_head,
            &self.talker.norm,
            &self.s.logits,
            d.hidden,
            self.shape.vocab,
            1,
            0,
            false,
            false,
            d.eps,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn select(
        &self,
        vocab: usize,
        frame_add: u32,
        slot_add: u32,
        talker: bool,
        sampling: Option<(u32, u32)>,
        penalty: u32,
    ) {
        let s = &self.s;
        self.log_logits(vocab, frame_add, slot_add);
        let (temp, top_k) = sampling.map_or((1.0, 1), |(t, k)| (f32::from_bits(t), k));
        let forced = self.analysis.as_ref().map_or(&self.gpu.du, |a| &a.forced);
        unsafe {
            kernels::select_token::launch_unchecked(
                self.c(),
                CubeCount::Static(1, 1, 1),
                CubeDim::new_1d(BLOCK as u32),
                s.logits.arg(),
                s.seen.arg(),
                s.codes.arg(),
                s.st.arg(),
                forced.arg(),
                vocab as u32,
                frame_add,
                slot_add,
                f32::from_bits(penalty),
                self.shape.eos,
                self.shape.suppress_from() as u32,
                qwen3_tts::sampling::MIN_TALKER_TOKENS as u32,
                temp,
                top_k,
                talker,
                sampling.is_some(),
                self.analysis.is_some(),
            );
        }
    }

    /// Codebooks 1..15 of frame st[FRAME] from s.h and its codebook 0; then the talker's next
    /// input in s.x row 0.
    fn predictor_frame(&self, mode: Mode) {
        let s = &self.s;
        let (cf, cq, csm, cd) = self.codec_emb.parts(&self.gpu.du, &self.gpu.dh);
        let (pf, pq, psm, pd) = self.pred_emb.parts(&self.gpu.du, &self.gpu.dh);
        let (cfmt, pfmt) = (self.codec_emb.fmt().code(), self.pred_emb.fmt().code());
        let sh = &self.shape;
        let (hidden, ph, pv, groups) = (sh.hidden(), sh.pred.hidden, sh.pred_vocab, sh.groups);
        let h = match &self.handoff {
            Some(m) => {
                self.matvec(&s.h, m, &self.talker.norm, &s.h2, hidden, hidden, 1, 0, false, false, sh.talker.eps);
                &s.h2
            }
            None => &s.h,
        };
        // The predictor's input rows are built at the talker's width: straight into s.x when the widths agree, else
        // into s.stage and through small_to_mtp_projection into s.x (qwen_tts Qwen3TTSTalkerCodePredictorModel).
        let built = if self.mtp.is_some() { &s.stage } else { &s.x };
        let project = |rows: usize| {
            if let Some((w, b)) = &self.mtp {
                Gemm { bias: Some(b), ..Gemm::linear(&s.stage, w, &s.x, rows, ph, hidden) }.launch(&self.gpu, &self.dummy);
            }
        };
        unsafe {
            kernels::predictor_first_input::launch_unchecked(
                self.c(),
                CubeCount::Static((hidden / 256) as u32, 1, 1),
                CubeDim::new_1d(256),
                h.arg(),
                cf.arg(),
                cq.arg(),
                csm.arg(),
                cd.arg(),
                s.codes.arg(),
                built.arg(),
                s.st.arg(),
                hidden as u32,
                groups as u32,
                cfmt,
            );
        }
        project(2);
        for g in 0..groups {
            let (rows, pos0) = if g == 0 { (2, 0) } else { (1, g + 1) };
            for (j, l) in self.predictor.layers.iter().enumerate() {
                self.layer_step(&self.predictor, l, rows, pos0, false);
                self.tap(sh.talker_layers + g * sh.pred_layers + j, rows - 1);
            }
            self.copy_last(rows, ph);
            self.matvec(
                &s.last,
                &self.pred_heads,
                &self.predictor.norm,
                &s.logits,
                ph,
                pv,
                1,
                g * pv * ph,
                true,
                false,
                sh.pred.eps,
            );
            self.select(pv, 0, 1 + g as u32, false, mode.predictor, mode.penalty);
            if g + 1 < groups {
                unsafe {
                    kernels::predictor_embed::launch_unchecked(
                        self.c(),
                        CubeCount::Static((hidden / 256) as u32, 1, 1),
                        CubeDim::new_1d(256),
                        pf.arg(),
                        pq.arg(),
                        psm.arg(),
                        pd.arg(),
                        s.codes.arg(),
                        built.arg(),
                        s.st.arg(),
                        (g + 1) as u32,
                        hidden as u32,
                        pv as u32,
                        groups as u32,
                        pfmt,
                    );
                }
                project(1);
            }
        }
        unsafe {
            kernels::talker_next_input::launch_unchecked(
                self.c(),
                CubeCount::Static((hidden / 256) as u32, 1, 1),
                CubeDim::new_1d(256),
                cf.arg(),
                cq.arg(),
                csm.arg(),
                cd.arg(),
                pf.arg(),
                pq.arg(),
                psm.arg(),
                pd.arg(),
                self.track.arg(),
                s.codes.arg(),
                s.x.arg(),
                s.st.arg(),
                hidden as u32,
                pv as u32,
                groups as u32,
                cfmt,
                pfmt,
            );
        }
    }
    /// One whole frame: predictor for frame st[FRAME], talker step, codebook 0 of the next frame,
    /// advance. Launches only, every value from the state: this is what the graph records.
    pub fn frame_launches(&self, mode: Mode) {
        self.predictor_frame(mode);
        self.talker_forward(1);
        self.select(self.shape.vocab, 1, 0, true, mode.talker, mode.penalty);
        unsafe {
            kernels::advance::launch_unchecked(
                self.c(),
                CubeCount::Static(1, 1, 1),
                CubeDim::new_1d(32),
                self.s.st.arg(),
            )
        }
    }

    fn init_state(&self, max_frames: u32, seed: u32) {
        let c = self.c();
        unsafe {
            kernels::init_state::launch_unchecked(
                c,
                CubeCount::Static(1, 1, 1),
                CubeDim::new_1d(32),
                self.s.st.arg(),
                max_frames,
                seed,
            );
            kernels::zero_u32::launch_unchecked(
                c,
                CubeCount::Static(self.shape.vocab.div_ceil(256) as u32, 1, 1),
                CubeDim::new_1d(256),
                self.s.seen.arg(),
                self.shape.vocab as u32,
            );
        }
    }

    /// The recorded frame for `mode`, captured on first use (warm-up run first: every kernel
    /// compiled and every pool page the frame touches allocated before the window opens).
    pub fn graph(&mut self, mode: Mode) -> Result<cubecl::client::Graph> {
        let key = (
            mode,
            self.analysis
                .as_ref()
                .map_or(0, |a| 1 + a.hid.is_some() as u8)
                + 4 * self.aligning as u8,
        );
        if let Some(g) = self.graphs.get(&key) {
            return Ok(g.clone());
        }
        // Recording runs a frame at position 0: the cache's rows are no longer the last prefill's.
        self.kv_rows.clear();
        self.init_state(1, 0);
        self.gpu.sync();
        let c = self.c().clone();
        c.graph_prepare()
            .map_err(|e| anyhow::anyhow!("graph_prepare: {e}"))?;
        self.frame_launches(mode);
        self.gpu.sync();
        c.start_capture()
            .map_err(|e| anyhow::anyhow!("start_capture: {e}"))?;
        self.frame_launches(mode);
        let g = c
            .stop_capture()
            .map_err(|e| anyhow::anyhow!("stop_capture: {e}"))?;
        self.graphs.insert(key, g.clone());
        Ok(g)
    }

    /// Every kernel a synthesis under `options` launches, compiled now (Engine::load_compiled): one frame's launches
    /// and a prefill of zero rows, then a sync. No graph is recorded (that stays the first synthesis's: a capture must
    /// not see another thread's launches); the state it leaves is reset by every utterance's start.
    pub fn compile(&mut self, options: &Options) {
        let mode = Mode::of(options);
        self.kv_rows.clear();
        self.init_state(1, 0);
        self.frame_launches(mode);
        let rows = 16;
        let hidden = self.shape.hidden();
        let staged = self.gpu.zeros(rows * hidden);
        gemm::copy(&self.gpu, &staged, &self.s.x, 0, 0, rows * hidden);
        self.talker_forward(rows);
        unsafe {
            kernels::set_pos::launch_unchecked(
                self.c(),
                CubeCount::Static(1, 1, 1),
                CubeDim::new_1d(32),
                self.s.st.arg(),
                rows as u32,
            )
        }
        self.select(self.shape.vocab, 0, 0, true, mode.talker, mode.penalty);
        self.gpu.sync();
    }

    /// Starts an utterance: state, prefill, codebook 0 of frame 0. Returns the frame cap used.
    pub fn begin(&mut self, embeds: &[f32], options: &Options) -> Result<usize> {
        self.begin_with(embeds, &[], options)
    }

    /// Every recorded frame graph dropped (THE HELD STATE: a graph holds its buffers' handles and their raw device
    /// addresses; the next begin records it again over the restored buffers).
    pub fn drop_graphs(&mut self) -> Vec<(Mode, u8)> {
        let keys = self.graphs.keys().copied().collect();
        self.graphs.clear();
        keys
    }

    /// The frame graphs `keys` named recorded again (after a restore: the first read then records nothing). Only the
    /// plain ones (no analysis buffers); the alignment readout as each was recorded; it is left off after.
    pub fn record_graphs(&mut self, keys: &[(Mode, u8)]) -> Result<()> {
        if plain_launches() {
            return Ok(());
        }
        for &(mode, level) in keys.iter().filter(|k| k.1 & 3 == 0) {
            self.aligning = level & 4 != 0;
            self.graph(mode)?;
        }
        self.aligning = false;
        Ok(())
    }

    /// The alignment readout on or off for the next utterances (a frame recorded with it is its own graph); `aligned`
    /// starts empty at each begin.
    pub fn set_aligning(&mut self, on: bool) {
        self.aligning = on;
    }

    /// THE KV PREFIX on or off for the next prefills (off forgets what the cache held).
    pub fn set_kv_reuse(&mut self, on: bool) {
        self.kv_reuse = on;
        if !on {
            self.kv_rows.clear();
        }
    }

    /// The cache's rows are no longer the last prefill's (the held state moved the buffers; anything that wrote there).
    pub fn forget_kv(&mut self) {
        self.kv_rows.clear();
    }

    /// As `begin`, with THE TEXT TRACK `track` ([n][1024]: the text rows the decode inputs add one a frame, then
    /// text_pad; empty = the text all in the prefill, every input text_pad as before).
    pub fn begin_with(&mut self, embeds: &[f32], track: &[f32], options: &Options) -> Result<usize> {
        let hidden = self.shape.hidden();
        let rows = embeds.len() / hidden;
        if rows < 2 || rows > PREFILL_ROWS_MAX || embeds.len() % hidden != 0 {
            bail!("prefill of {rows} rows (2..={PREFILL_ROWS_MAX})");
        }
        let track_rows = track.len() / hidden;
        if track.len() % hidden != 0 || track_rows > TALKER_MAX_POS {
            bail!("a text track of {} floats: whole rows of {hidden}, at most {TALKER_MAX_POS}", track.len());
        }
        self.aligned.borrow_mut().clear();
        let mut rows_up = track.to_vec();
        rows_up.extend_from_slice(&self.pad_host);
        let staged = self.gpu.f32s(&rows_up);
        gemm::copy(&self.gpu, &staged, &self.track, 0, 0, rows_up.len());
        let mode = Mode::of(options);
        let mut at = Instant::now();
        if !plain_launches() {
            let _ = self.graph(mode)?;
        }
        crate::gpu::stage("speak.graph", &mut at);
        let max_frames = options.max_frames.min(TALKER_MAX_POS - rows - 1);
        self.init_state(max_frames as u32, options.seed as u32);
        if track_rows > 0 {
            unsafe {
                kernels::set_trail::launch_unchecked(
                    self.c(),
                    CubeCount::Static(1, 1, 1),
                    CubeDim::new_1d(32),
                    self.s.st.arg(),
                    track_rows as u32,
                )
            }
        }
        KPROBE_ROWS.store(rows, std::sync::atomic::Ordering::Relaxed);
        let prefill_at = Instant::now();
        // THE KV PREFIX: the rows this input shares, bit for bit, with the last prefill's are in the cache already (same
        // rows at the same positions, causal attention: the same keys and values); only the rest is encoded. At least
        // two rows are always encoded (the many-row path; the last row's logits start the frame).
        let reused = if self.kv_reuse { shared_prefix_rows(&self.kv_rows, embeds, hidden).min(rows - 2) } else { 0 };
        self.last_reused = reused;
        // THE CHUNKED PREFILL: passes of at most MAX_ROWS rows, each at its own positions (st[POS] = its first row's;
        // layer_rows reads its positions from there), so the scratch stays MAX_ROWS high; the last pass is at least two
        // rows. The cache is the last prefill's from here on (kept only while reuse is on).
        let mut at_row = reused;
        while at_row < rows {
            let left = rows - at_row;
            let n = if left <= MAX_ROWS { left } else if left - MAX_ROWS >= 2 { MAX_ROWS } else { MAX_ROWS - 2 };
            let staged = self.gpu.f32s(&embeds[at_row * hidden..(at_row + n) * hidden]);
            gemm::copy(&self.gpu, &staged, &self.s.x, 0, 0, n * hidden);
            unsafe {
                kernels::set_pos::launch_unchecked(self.c(), CubeCount::Static(1, 1, 1), CubeDim::new_1d(32), self.s.st.arg(), at_row as u32)
            }
            self.talker_forward(n);
            at_row += n;
        }
        if self.kv_reuse {
            self.kv_rows.clear();
            self.kv_rows.extend_from_slice(embeds);
        } else {
            self.kv_rows.clear();
        }
        unsafe {
            kernels::set_pos::launch_unchecked(
                self.c(),
                CubeCount::Static(1, 1, 1),
                CubeDim::new_1d(32),
                self.s.st.arg(),
                rows as u32,
            )
        }
        self.select(self.shape.vocab, 0, 0, true, mode.talker, mode.penalty);
        if crate::gpu::timings_on() {
            self.gpu.sync();
            let s = prefill_at.elapsed().as_secs_f64();
            // A synthesis starts its own record (one cut short before its report leaves nothing behind).
            let _ = crate::gpu::take_timings();
            crate::gpu::timed(|t| {
                t.prefill_s += s;
                t.prefill_rows = rows;
                t.prefill_reused = reused;
            });
        }
        if crate::gpu::stages_on() {
            self.gpu.sync();
            crate::gpu::stage(&format!("speak.prefill({rows} rows)"), &mut at);
        }
        Ok(max_frames)
    }

    /// Frames as an iterator, `first` frames before the first readback and `chunk` after.
    pub fn frames(
        &mut self,
        embeds: &[f32],
        options: &Options,
        first: usize,
        chunk: usize,
    ) -> Result<GpuFrames<'_>> {
        self.frames_with(embeds, &[], options, first, chunk)
    }

    /// As `frames`, with a text track (begin_with).
    pub fn frames_with(
        &mut self,
        embeds: &[f32],
        track: &[f32],
        options: &Options,
        first: usize,
        chunk: usize,
    ) -> Result<GpuFrames<'_>> {
        self.begin_with(embeds, track, options)?;
        let analysis = plain_launches();
        let graph = if analysis {
            None
        } else {
            Some(self.graph(Mode::of(options))?)
        };
        Ok(GpuFrames {
            plain: analysis.then(|| Mode::of(options)),
            t: self,
            graph,
            buffered: VecDeque::new(),
            emitted: 0,
            done: false,
            first: first.max(1),
            chunk: chunk.max(1),
            replays: 0,
        })
    }

    /// Sets (or clears) the analysis buffers; recorded analysis frames held the old ones.
    pub fn set_analysis(&mut self, a: Option<Analysis>) {
        // The taps log rows of the talker's width; a projected predictor's stream is narrower (not analysed).
        assert!(
            !(self.shape.projected() && a.as_ref().is_some_and(|a| a.hid.is_some())),
            "residual taps run on nets of one width only"
        );
        self.graphs.retain(|k, _| k.1 & 3 == 0);
        self.analysis = a;
    }

    /// Writes `codes` into the analysis buffer of forced picks (in place: recorded frames stay valid).
    pub fn set_forced(&self, codes: &[u32]) -> Result<()> {
        let a = self.analysis.as_ref().context("no analysis buffers")?;
        if codes.len() > a.forced.len {
            bail!("{} forced codes, room for {}", codes.len(), a.forced.len);
        }
        let staged = self.gpu.u32s(codes);
        unsafe {
            kernels::copy_u32::launch_unchecked(
                self.c(),
                CubeCount::Static(codes.len().div_ceil(256) as u32, 1, 1),
                CubeDim::new_1d(256),
                staged.arg(),
                a.forced.arg(),
                codes.len() as u32,
            )
        }
        Ok(())
    }

    pub fn read_state(&self) -> Vec<u32> {
        self.gpu.read_u32(&self.s.st)
    }
}

/// NEURAEDIT KPROBE (copy only): the prefill's rows of the running synthesis (the first decode position).
static KPROBE_ROWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A running synthesis on the GPU: each readback replays the recorded frame `first` (then `chunk`)
/// times and yields the frames completed by then. Implements the CPU core's `Frames` contract.
pub struct GpuFrames<'a> {
    pub t: &'a mut GpuTalker,
    graph: Option<cubecl::client::Graph>,
    buffered: VecDeque<Vec<u32>>,
    emitted: usize,
    done: bool,
    first: usize,
    chunk: usize,
    /// Frames replayed so far (past the end they change nothing; the waste is counted here).
    pub replays: usize,
    /// Plain launches instead of the graph (the replay-vs-launch check): the mode to launch.
    pub plain: Option<Mode>,
}

impl GpuFrames<'_> {
    fn refill(&mut self) -> Result<()> {
        let n = if self.emitted == 0 {
            self.first
        } else {
            self.chunk
        };
        // NEURAEDIT KPROBE (copy only): NEURAWEAVE_KPROBE=<jsonl path> times every dispatch of these replays.
        let kprobe = std::env::var("NEURAWEAVE_KPROBE").ok().filter(|_| self.plain.is_none());
        let replay0 = self.replays;
        if kprobe.is_some() {
            cubecl_wgpu::kprobe::kprobe_arm(true);
        }
        let submit_at = Instant::now();
        let submits_before = cubecl_wgpu::neuraweave_submits(false);
        for _ in 0..n {
            match self.plain {
                Some(mode) => self.t.frame_launches(mode),
                // SAFETY: every buffer the graph uses is owned by `self.t`, alive and used by this
                // client's stream only.
                None => unsafe { self.graph.as_ref().expect("a graph").replay() }
                    .map_err(|e| anyhow::anyhow!("replay: {e}"))?,
            }
        }
        self.replays += n;
        let wait_at = Instant::now();
        let submit_s = (wait_at - submit_at).as_secs_f64();
        let st = self.t.read_state();
        let codes = self.t.gpu.read_u32(&self.t.s.codes);
        let wait_s = wait_at.elapsed().as_secs_f64();
        if let Some(path) = &kprobe {
            cubecl_wgpu::kprobe::kprobe_arm(false);
            if let Some(out) = cubecl_wgpu::kprobe::kprobe_take() {
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
                for (i, fr) in out.frames.iter().enumerate() {
                    let names: Vec<&str> = fr.tasks.iter().map(|t| t.0.as_str()).collect();
                    let dims: Vec<[u32; 3]> = fr.tasks.iter().map(|t| t.1).collect();
                    writeln!(
                        f,
                        "{}",
                        serde_json::json!({"replay": replay0 + i, "pos": KPROBE_ROWS.load(std::sync::atomic::Ordering::Relaxed) + replay0 + i,
                            "period_ns": out.period_ns, "ticks": fr.ticks, "names": names, "dims": dims,
                            "refill_frames": n, "submit_s": submit_s, "wait_s": wait_s, "skipped": out.skipped,
                            "done_frames": st[ST_FRAME]})
                    )?;
                }
            }
        }
        let emitted = self.emitted;
        let submits = cubecl_wgpu::neuraweave_submits(false).wrapping_sub(submits_before);
        let readbacks = if self.t.aligning { 3 } else { 2 };
        crate::gpu::timed(|t| t.chunks.push(crate::gpu::ChunkTiming { at_pos: t.prefill_rows + emitted, frames: n, submit_s, wait_s, submits, readbacks }));
        if self.t.aligning {
            let a = self.t.gpu.read_u32(&self.t.align);
            let done = (st[ST_FRAME] as usize).min(a.len());
            self.t.aligned.borrow_mut().extend_from_slice(&a[self.emitted.min(done)..done]);
        }
        let complete = st[ST_FRAME] as usize;
        let per = self.t.shape.groups + 1;
        for f in self.emitted..complete {
            self.buffered.push_back(codes[f * per..(f + 1) * per].to_vec());
        }
        self.emitted = complete;
        self.done = st[ST_DONE] != 0;
        Ok(())
    }
}

impl Iterator for GpuFrames<'_> {
    type Item = Result<Vec<u32>>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(f) = self.buffered.pop_front() {
                return Some(Ok(f));
            }
            if self.done {
                return None;
            }
            if let Err(e) = self.refill() {
                self.done = true;
                return Some(Err(e));
            }
        }
    }
}

/// tts_bos / tts_eos / tts_pad through the text projection.
struct Specials {
    bos: Vec<f32>,
    eos: Vec<f32>,
    pad: Vec<f32>,
}

/// One part of a reading context as the GPU talker embeds it (context_rows).
pub enum ContextRows<'a> {
    TextIds(&'a [u32]),
    Frames(&'a [Vec<u32>]),
}

#[cfg(test)]
mod kv_prefix_tests {
    use super::*;

    /// The 0.6B talker's width; the 1.7B's (2048) is checked too: the row width is the caller's (Shape::hidden).
    const HIDDEN: usize = 1024;

    fn rows_of(vals: &[f32], hidden: usize) -> Vec<f32> {
        vals.iter().flat_map(|v| std::iter::repeat_n(*v, hidden)).collect()
    }

    fn rows(vals: &[f32]) -> Vec<f32> {
        rows_of(vals, HIDDEN)
    }

    #[test]
    fn the_shared_prefix_is_whole_rows_equal_bit_for_bit() {
        assert_eq!(shared_prefix_rows(&rows(&[1.0, 2.0, 3.0]), &rows(&[1.0, 2.0, 4.0, 5.0]), HIDDEN), 2);
        assert_eq!(shared_prefix_rows(&[], &rows(&[1.0]), HIDDEN), 0);
        // -0.0 and 0.0 compare equal as numbers but are other inputs: not shared.
        assert_eq!(shared_prefix_rows(&rows(&[0.0]), &rows(&[-0.0]), HIDDEN), 0);
        // One element of a row differing breaks the row.
        let mut b = rows(&[1.0, 2.0]);
        b[HIDDEN + 7] = 9.0;
        assert_eq!(shared_prefix_rows(&rows(&[1.0, 2.0]), &b, HIDDEN), 1);
    }

    #[test]
    fn the_shared_prefix_counts_rows_of_the_width_it_is_given() {
        // A 2048-wide talker (1.7B): the same floats are half as many rows.
        let (a, b) = (rows_of(&[1.0, 2.0, 3.0, 4.0], 1024), rows_of(&[1.0, 2.0, 3.0, 5.0], 1024));
        assert_eq!(shared_prefix_rows(&a, &b, 1024), 3);
        assert_eq!(shared_prefix_rows(&a, &b, 2048), 1);
    }

    #[test]
    fn the_positions_bound_the_prefill_not_the_pass_height() {
        assert!(PREFILL_ROWS_MAX > MAX_ROWS);
        assert_eq!(PREFILL_ROWS_MAX, TALKER_MAX_POS - 2);
    }
}
