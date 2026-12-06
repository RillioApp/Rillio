//! Qwen3-ASR-0.6B inference core (speech to text) on candle.
//!
//! 16 kHz mono f32 -> [`mel::MelFrontEnd`] (Whisper log-mel, 128 bins) -> [`encoder::AudioEncoder`]
//! (conv stem + 18 windowed layers, 13 tokens a second) -> the audio tokens replace the prompt's
//! `<|audio_pad|>` run -> the Qwen3 text decoder (28 layers, the TTS talker's own layer stack,
//! `qwen3_tts::nn::Transformer`) decodes greedily -> "language X<asr_text>text" -> [`text::Parsed`].
//! [`stream`] puts a VAD in front for microphone-sized chunks. The GPU path (`qwen3-asr-gpu`) runs
//! the same pipeline on CubeCL behind [`Recognizer`].
//! Design record: E:\ml-tools\batch42\stt\architecture.md.

pub mod config;
pub mod dictate;
pub mod encoder;
pub mod mel;
pub mod policy;
pub mod resample;
pub mod stream;
pub mod text;
pub mod vad;

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context as _, Result, bail};
use candle_core::{DType, Device, Module, Tensor};
use candle_nn::{Linear, VarBuilder, linear_no_bias};
use qwen3_tts::nn::{Transformer, TransformerSpec, argmax, last_step};

pub use config::AsrConfig;
pub use text::{AsrTokenizer, Parsed};

/// Where the model's files are.
#[derive(Debug, Clone)]
pub struct AsrPaths {
    /// config.json + model.safetensors.
    pub model_dir: PathBuf,
    /// tokenizer.json (exported from the repo's vocab.json + merges.txt + tokenizer_config.json).
    pub tokenizer: PathBuf,
}

impl AsrPaths {
    pub fn default_paths() -> Self {
        Self {
            model_dir: r"E:\models\Qwen3-ASR-0.6B".into(),
            tokenizer: r"E:\ml-tools\batch42\stt\tokenizer\tokenizer.json".into(),
        }
    }
}

/// What one transcription asks for.
#[derive(Debug, Clone, Default)]
pub struct Request {
    /// None: the model names the language ("language X<asr_text>..."). Some: forced, text only.
    pub language: Option<String>,
    /// The system turn (the reference's `context`), "" by default.
    pub context: String,
    /// Text already decided for this audio (a stream's committed prefix): decoding continues it.
    pub prefix: String,
    /// None: the runaway guard's budget for the audio's length (text::token_budget); Some(n): n
    /// tokens at most with the guard OFF (the reference's plain greedy loop, for parity).
    pub max_new_tokens: Option<usize>,
}

/// Why a decode ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// <|im_end|> or <|endoftext|>.
    Eos,
    /// The token budget ran out.
    Budget,
    /// The newest tokens repeated one pattern (text::runaway): the decode was cut.
    Runaway,
}

#[derive(Debug, Clone)]
pub struct Transcript {
    /// The decoded continuation after the prompt (prefix not included), as the reference decodes it.
    pub raw: String,
    /// prefix + raw, parsed.
    pub parsed: Parsed,
    pub tokens: Vec<u32>,
    pub stop: Stop,
    pub audio_tokens: usize,
    pub prompt_tokens: usize,
    pub timing: Timing,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Timing {
    pub mel_s: f64,
    pub encoder_s: f64,
    pub prefill_s: f64,
    pub decode_s: f64,
}

/// Anything that turns 16 kHz audio into a transcript: the CPU model here, the GPU one in
/// qwen3-asr-gpu. The streaming layer (stream.rs) drives either.
pub trait Recognizer {
    fn transcribe(&mut self, wav16k: &[f32], request: &Request) -> Result<Transcript>;
    fn tokenizer(&self) -> &AsrTokenizer;
}

pub struct AsrModel {
    pub cfg: AsrConfig,
    pub mel: mel::MelFrontEnd,
    pub encoder: encoder::AudioEncoder,
    decoder: Transformer,
    /// [vocab][hidden] in the checkpoint's bf16 (f32 when dequantised): a lookup casts only the rows it reads.
    embed: Tensor,
    lm_head: Linear,
    pub tok: AsrTokenizer,
    device: Device,
}

/// The input embedding's and the output head's names in the checkpoint (tied in Qwen3-ASR-0.6B).
const EMBED_TENSOR: &str = "thinker.model.embed_tokens.weight";
const LM_HEAD_TENSOR: &str = "thinker.lm_head.weight";

fn mmap(dir: &Path, dtype: DType, device: &Device) -> Result<VarBuilder<'static>> {
    let path = dir.join("model.safetensors");
    // SAFETY: the checkpoint is mapped read-only and must not change while the model lives.
    Ok(unsafe { VarBuilder::from_mmaped_safetensors(&[path], dtype, device)? })
}

pub fn decoder_spec(t: &config::TextConfig) -> TransformerSpec {
    TransformerSpec {
        hidden: t.hidden_size,
        intermediate: t.intermediate_size,
        layers: t.num_hidden_layers,
        heads: t.num_attention_heads,
        kv_heads: t.num_key_value_heads,
        head_dim: t.head_dim,
        eps: t.rms_norm_eps,
        rope_theta: t.rope_theta,
        qk_norm: true,
        layer_scale: false,
        window: None,
    }
}

/// Mel features of a clip as the model takes them, [128][frames].
pub fn features(mel: &mel::MelFrontEnd, wav16k: &[f32]) -> Result<(Vec<f32>, usize)> {
    if wav16k.len() <= mel::N_FFT {
        bail!(
            "{} samples: at least {} (25 ms) needed",
            wav16k.len(),
            mel::N_FFT + 1
        );
    }
    Ok(mel.features(wav16k))
}

impl AsrModel {
    /// Loads everything in f32 on `device` (the bf16 embedding table stays bf16).
    pub fn load(paths: &AsrPaths, device: &Device) -> Result<Self> {
        Self::load_with_tensors(paths, None, device)
    }

    /// As `load`, the checkpoint's tensors given instead of read from its file (a quantised checkpoint dequantised by
    /// the caller: qwen3-asr-gpu cpu_model, through qwen3-tts-gpu quant.rs's one `dequant`). Names as in the file,
    /// values in f32. The embedding table stays f32 too (a bf16 copy would round what the GPU reads unrounded), and a
    /// checkpoint that stores no `model.embed_tokens` (a converted one keeps the tied table once, as the lm_head) looks
    /// its rows up in the lm_head.
    pub fn load_with_tensors(
        paths: &AsrPaths,
        tensors: Option<std::collections::HashMap<String, Tensor>>,
        device: &Device,
    ) -> Result<Self> {
        let cfg = AsrConfig::load(&paths.model_dir.join("config.json"))?;
        let t = &cfg.text;
        let (vb, embed) = match tensors {
            Some(ts) => {
                let table = ts
                    .get(EMBED_TENSOR)
                    .or_else(|| ts.get(LM_HEAD_TENSOR))
                    .cloned()
                    .with_context(|| {
                        format!("neither {EMBED_TENSOR} nor {LM_HEAD_TENSOR} in the checkpoint")
                    })?;
                (
                    VarBuilder::from_tensors(ts, DType::F32, device).pp("thinker"),
                    table,
                )
            }
            None => {
                let raw = mmap(&paths.model_dir, DType::BF16, device)?.pp("thinker");
                let table = raw
                    .pp("model.embed_tokens")
                    .get((t.vocab_size, t.hidden_size), "weight")?;
                (
                    mmap(&paths.model_dir, DType::F32, device)?.pp("thinker"),
                    table,
                )
            }
        };
        Ok(Self {
            encoder: encoder::AudioEncoder::load(&cfg.audio, vb.pp("audio_tower"))?,
            decoder: Transformer::load(&decoder_spec(t), vb.pp("model"))?,
            embed,
            lm_head: linear_no_bias(t.hidden_size, t.vocab_size, vb.pp("lm_head"))?,
            tok: AsrTokenizer::load(&paths.tokenizer, cfg.audio_token_id)?,
            mel: mel::MelFrontEnd::new(),
            device: device.clone(),
            cfg,
        })
    }

    fn embed_ids(&self, ids: &[u32]) -> Result<Tensor> {
        Ok(self
            .embed
            .index_select(&Tensor::new(ids, &self.device)?, 0)?
            .to_dtype(DType::F32)?)
    }

    /// Audio tokens of a clip: [S][hidden].
    pub fn audio_features(&self, wav16k: &[f32]) -> Result<Tensor> {
        let (m, frames) = features(&self.mel, wav16k)?;
        self.encoder.forward(&m, frames, &self.device)
    }

    /// Prompt ids + the prefill embeddings (audio tokens spliced over the pads): (ids, [1][L][H]).
    pub fn prefill(&self, audio: &Tensor, request: &Request) -> Result<(Vec<u32>, Tensor)> {
        let s = audio.dim(0)?;
        let (ids, at) = self.tok.prompt(
            &request.context,
            s,
            request.language.as_deref(),
            &request.prefix,
        )?;
        let text = self.embed_ids(&ids)?;
        let l = ids.len();
        let x = Tensor::cat(
            &[
                &text.narrow(0, 0, at)?,
                audio,
                &text.narrow(0, at + s, l - at - s)?,
            ],
            0,
        )?;
        Ok((ids, x.unsqueeze(0)?))
    }

    /// The decoder over the prefill: logits of its last position.
    pub fn prefill_logits(&mut self, embeds: &Tensor) -> Result<Vec<f32>> {
        self.decoder.reset();
        let h = last_step(&self.decoder.forward(embeds)?)?;
        Ok(self.lm_head.forward(&h)?.flatten_all()?.to_vec1::<f32>()?)
    }

    fn step(&mut self, token: u32) -> Result<Vec<f32>> {
        let x = self.embed_ids(&[token])?.unsqueeze(0)?;
        let h = self.decoder.forward(&x)?;
        Ok(self.lm_head.forward(&h)?.flatten_all()?.to_vec1::<f32>()?)
    }
}

/// The greedy loop every backend shares: `first` = the prefill's logits, `step(token)` = the logits
/// after feeding `token`. Stops on EOS, the budget, or (guarded) a runaway.
pub fn greedy(
    first: Vec<f32>,
    eos: [u32; 2],
    budget: usize,
    guard: bool,
    mut step: impl FnMut(u32) -> Result<Vec<f32>>,
) -> Result<(Vec<u32>, Stop)> {
    let mut tokens = Vec::new();
    let mut logits = first;
    loop {
        let t = argmax(&logits);
        if eos.contains(&t) {
            return Ok((tokens, Stop::Eos));
        }
        tokens.push(t);
        if guard && text::runaway(&tokens) {
            return Ok((tokens, Stop::Runaway));
        }
        if tokens.len() >= budget {
            return Ok((tokens, Stop::Budget));
        }
        logits = step(t)?;
    }
}

/// The token budget and whether the guard runs, for a request over `samples` of audio.
pub fn budget_of(request: &Request, samples: usize) -> (usize, bool) {
    match request.max_new_tokens {
        Some(n) => (n, false),
        None => (
            text::token_budget(samples as f32 / mel::SAMPLE_RATE as f32),
            true,
        ),
    }
}

/// The transcript of a finished decode.
pub fn finish(
    tok: &AsrTokenizer,
    request: &Request,
    tokens: Vec<u32>,
    stop: Stop,
    audio_tokens: usize,
    prompt_tokens: usize,
    timing: Timing,
) -> Result<Transcript> {
    let raw = tok.decode(&tokens)?;
    let mut full = request.prefix.clone();
    full.push_str(&raw);
    let parsed = text::parse_output(&full, request.language.as_deref());
    Ok(Transcript {
        raw,
        parsed,
        tokens,
        stop,
        audio_tokens,
        prompt_tokens,
        timing,
    })
}

impl Recognizer for AsrModel {
    fn transcribe(&mut self, wav16k: &[f32], request: &Request) -> Result<Transcript> {
        let mut timing = Timing::default();
        let t0 = Instant::now();
        let (m, frames) = features(&self.mel, wav16k)?;
        timing.mel_s = t0.elapsed().as_secs_f64();
        let t1 = Instant::now();
        let audio = self.encoder.forward(&m, frames, &self.device)?;
        timing.encoder_s = t1.elapsed().as_secs_f64();
        let t2 = Instant::now();
        let (ids, x) = self.prefill(&audio, request)?;
        let first = self.prefill_logits(&x)?;
        timing.prefill_s = t2.elapsed().as_secs_f64();
        let t3 = Instant::now();
        let (budget, guard) = budget_of(request, wav16k.len());
        let eos = self.tok.eos;
        let (tokens, stop) = greedy(first, eos, budget, guard, |t| self.step(t))?;
        timing.decode_s = t3.elapsed().as_secs_f64();
        finish(
            &self.tok,
            request,
            tokens,
            stop,
            audio.dim(0)?,
            ids.len(),
            timing,
        )
    }

    fn tokenizer(&self) -> &AsrTokenizer {
        &self.tok
    }
}
