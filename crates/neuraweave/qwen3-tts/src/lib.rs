//! Qwen3-TTS-12Hz inference core (CustomVoice preset speakers) on candle.
//!
//! text -> [`TextTokenizer`] -> talker prefill -> per 80 ms frame: talker picks codebook 0, the code
//! predictor picks codebooks 1-15 -> [`CodecDecoder`] -> 24 kHz mono f32. Frames come out one at a
//! time ([`Frames`]), so a caller can decode and play while the talker is still running.
//! Design record: E:\ml-tools\qwen-tts-rs\architecture.md (moves to docs with the desktop slice).

pub mod codec;
pub mod config;
/// The Qwen3 decoder layer stack, also qwen3-asr's text decoder.
pub mod nn;
pub mod sampling;
pub mod talker;
pub mod text;

use std::path::{Path, PathBuf};

use anyhow::Result;
use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;

pub use codec::CodecDecoder;
pub use config::{CodecConfig, ModelConfig};
pub use sampling::Sampling;
pub use talker::{SpeakerRow, Voice};
pub use text::{TextTokenizer, without_template_tokens};

/// One part of a reading context as the CPU core embeds it (Qwen3Tts::context_prefix).
pub enum PrefixPart<'a> {
    TextIds(&'a [u32]),
    Frames(&'a [Vec<u32>]),
}

use sampling::{
    MIN_TALKER_TOKENS, Rng, SHIPPED, SHIPPED_REPETITION_PENALTY, choose, penalize_repeats,
};
use talker::{CodePredictor, Talker};

/// Where a model's files are.
#[derive(Debug, Clone)]
pub struct ModelPaths {
    /// config.json + model.safetensors of the talker.
    pub model_dir: PathBuf,
    /// config.json + model.safetensors of the 12 Hz speech tokenizer.
    pub codec_dir: PathBuf,
    /// The text tokenizer as a tokenizers JSON file.
    pub tokenizer: PathBuf,
}

impl ModelPaths {
    /// The layout the reference loader expects: the codec in `speech_tokenizer/`.
    pub fn in_dir(model_dir: &Path, tokenizer: &Path) -> Self {
        Self {
            model_dir: model_dir.into(),
            codec_dir: model_dir.join("speech_tokenizer"),
            tokenizer: tokenizer.into(),
        }
    }
}

/// How a synthesis chooses its tokens.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// None: greedy.
    pub talker: Option<Sampling>,
    pub predictor: Option<Sampling>,
    pub repetition_penalty: f32,
    /// At most this many frames (80 ms each) before stopping without end-of-speech.
    pub max_frames: usize,
    pub seed: u64,
}

/// Frames a synthesis may run to by default: the reference's max_new_tokens (8192 frames, 11 min).
pub const SHIPPED_MAX_FRAMES: usize = 8192;

impl Options {
    /// The reference's generation_config.json.
    pub fn shipped(seed: u64) -> Self {
        Self {
            talker: Some(SHIPPED),
            predictor: Some(SHIPPED),
            repetition_penalty: SHIPPED_REPETITION_PENALTY,
            max_frames: SHIPPED_MAX_FRAMES,
            seed,
        }
    }

    /// Greedy everywhere, the shipped repetition penalty kept: the parity goldens' setting.
    pub fn greedy(max_frames: usize) -> Self {
        Self {
            talker: None,
            predictor: None,
            max_frames,
            ..Self::shipped(0)
        }
    }
}

pub struct Qwen3Tts {
    pub config: ModelConfig,
    text: TextTokenizer,
    talker: Talker,
    predictor: CodePredictor,
    pub codec: CodecDecoder,
    device: Device,
}

fn safetensors(dir: &Path, dtype: DType, device: &Device) -> Result<VarBuilder<'static>> {
    let path = dir.join("model.safetensors");
    // SAFETY: the file is memory-mapped read-only; it must not change while the model is loaded.
    Ok(unsafe { VarBuilder::from_mmaped_safetensors(&[path], dtype, device)? })
}

impl Qwen3Tts {
    /// Loads everything in f32 on `device` (the bf16 text embedding table stays bf16).
    pub fn load(paths: &ModelPaths, device: &Device) -> Result<Self> {
        Self::load_with_talker(paths, None, device)
    }

    /// As `load`, the talker checkpoint's tensors given instead of read from its file (a quantised
    /// checkpoint dequantised by the caller: qwen3-tts-gpu engine.rs, through its quant.rs's one
    /// `dequant`). Names as in the file, values in f32, and the text embedding kept f32 too: a bf16 copy of the
    /// dequantised values would round them, and the GPU reads them unrounded (the CPU/GPU parity holds them equal).
    pub fn load_with_talker(
        paths: &ModelPaths,
        talker_tensors: Option<std::collections::HashMap<String, Tensor>>,
        device: &Device,
    ) -> Result<Self> {
        let config = ModelConfig::load(&paths.model_dir.join("config.json"))?;
        // The CPU core runs the predictor at the talker's width (no small_to_mtp_projection): the GPU engine runs it.
        if config.predictor_projected() {
            anyhow::bail!("the CPU core does not run a code predictor narrower than the talker (small_to_mtp_projection)");
        }
        let codec_config = CodecConfig::load(&paths.codec_dir.join("config.json"))?;
        let (vb, raw) = match talker_tensors {
            Some(ts) => (
                VarBuilder::from_tensors(ts.clone(), DType::F32, device).pp("talker"),
                VarBuilder::from_tensors(ts, DType::F32, device).pp("talker"),
            ),
            None => (
                safetensors(&paths.model_dir, DType::F32, device)?.pp("talker"),
                safetensors(&paths.model_dir, DType::BF16, device)?.pp("talker"),
            ),
        };
        let talker = Talker::load(&config, vb.clone(), raw)?;
        let t = &config.talker_config;
        let predictor = CodePredictor::load(
            &t.code_predictor_config,
            t.hidden_size,
            vb.pp("code_predictor"),
        )?;
        let codec = CodecDecoder::load(
            &codec_config,
            safetensors(&paths.codec_dir, DType::F32, device)?.pp("decoder"),
        )?;
        Ok(Self {
            text: TextTokenizer::load(&paths.tokenizer)?,
            config,
            talker,
            predictor,
            codec,
            device: device.clone(),
        })
    }

    pub fn device(&self) -> &Device {
        &self.device
    }
    /// Talker input ids of a text (the chat template around it).
    pub fn input_ids(&self, text: &str) -> Result<Vec<u32>> {
        self.text.encode(text)
    }
    /// Ids of a reading context's text turn (TextTokenizer::encode_context).
    pub fn context_ids(&self, context: &str) -> Result<Vec<u32>> {
        self.text.encode_context(context)
    }

    pub fn voice(&self, speaker: &str, language: &str) -> Result<Voice> {
        Voice::resolve(&self.config, speaker, language)
    }

    /// A voice whose speaker control row is `vector` (see [`talker::SpeakerRow`]).
    pub fn voice_of_vector(&self, vector: &[f32], language: &str) -> Result<Voice> {
        Voice::from_vector(&self.config, vector, language)
    }

    /// Every preset speaker's name and control row, sorted by name.
    pub fn preset_speakers(&self) -> Result<Vec<(String, Vec<f32>)>> {
        self.talker.preset_speakers()
    }

    /// The prefill embeddings of a synthesis (exposed for parity tests).
    pub fn prefill(&self, input_ids: &[u32], voice: &Voice) -> Result<Tensor> {
        self.talker.prefill(input_ids, voice)
    }

    /// Starts a synthesis: `frames` yields one frame (16 codes) per item while `codec` stays free
    /// to decode the frames already out.
    pub fn stream(
        &mut self,
        input_ids: &[u32],
        voice: &Voice,
        options: Options,
    ) -> Result<Stream<'_>> {
        self.stream_after(None, None, input_ids, voice, options)
    }

    /// The reading context's rows (qwen3-tts-gpu context.rs), (1, n, hidden): each text part's ids
    /// (TextTokenizer::encode_context) through the text projection with no codec row added, each frame of a codes part
    /// as the talker's own decode input of it (codec_emb[c0] + the predictor's embeddings of codes 1..15 + text_pad).
    pub fn context_prefix(&self, parts: &[PrefixPart]) -> Result<Tensor> {
        let mut rows: Vec<Tensor> = Vec::new();
        for part in parts {
            match part {
                PrefixPart::TextIds(ids) => rows.push(self.talker.text_embed(ids)?),
                PrefixPart::Frames(frames) => {
                    let pad = self.talker.text_embed(&[self.config.tts_pad_token_id])?;
                    for f in *frames {
                        let Some((&c0, rest)) = f.split_first() else { continue };
                        let mut row = (self.talker.codec_embed(&[c0])? + &pad)?;
                        for (g, &code) in rest.iter().enumerate() {
                            row = (row + self.predictor.embed(g + 1, code, &self.device)?)?;
                        }
                        rows.push(row);
                    }
                }
            }
        }
        Ok(Tensor::cat(&rows, 1)?)
    }

    /// As [`Self::stream`], with `prefix` (Self::context_prefix) before the prefill and `suffix` after it (the in-context
    /// reference's frames, whose words `input_ids` holds before the text's: qwen3-tts-gpu talker prefill_embeds_icl): the
    /// reading context. None and None is `stream` exactly.
    pub fn stream_after(
        &mut self,
        prefix: Option<Tensor>,
        suffix: Option<Tensor>,
        input_ids: &[u32],
        voice: &Voice,
        options: Options,
    ) -> Result<Stream<'_>> {
        let frames = Frames::start(
            &mut self.talker,
            &mut self.predictor,
            prefix,
            suffix,
            input_ids,
            voice,
            options,
        )?;
        Ok(Stream {
            frames,
            codec: &mut self.codec,
        })
    }

    /// Text to samples in one call (generate every frame, then the reference's chunked decode).
    pub fn synthesize(
        &mut self,
        text: &str,
        speaker: &str,
        language: &str,
        options: Options,
    ) -> Result<Vec<f32>> {
        let ids = self.input_ids(text)?;
        let voice = self.voice(speaker, language)?;
        let stream = self.stream(&ids, &voice, options)?;
        let frames = stream.frames.collect::<Result<Vec<_>>>()?;
        stream.codec.decode(&frames)
    }
}

/// A codec decoder fed one utterance's frames as they arrive (the other half of [`Frames`]): each
/// call decodes the frames after those already pushed and returns their samples. Implemented by
/// [`ContextStream`] (this crate, CPU/CUDA) and by the GPU decoder of `qwen3-tts-gpu`, which is
/// stateful and returns exactly the whole-utterance decode.
pub trait StreamDecoder {
    /// Starts a new utterance.
    fn reset(&mut self);
    fn decode_next(&mut self, frames: &[Vec<u32>]) -> Result<Vec<f32>>;
    fn sample_rate(&self) -> u32;
}

/// [`CodecDecoder`] as a [`StreamDecoder`]: each call re-decodes up to `context` frames before the
/// new ones (stateless). Equal to the whole decode only up to the receptive field (the transformer's
/// 72-frame window compounds over its layers), so its seams differ slightly; the GPU decoder carries
/// its state instead and is exact.
pub struct ContextStream<'a> {
    pub codec: &'a mut CodecDecoder,
    frames: Vec<Vec<u32>>,
    pub context: usize,
}

impl<'a> ContextStream<'a> {
    pub fn new(codec: &'a mut CodecDecoder, context: usize) -> Self {
        Self {
            codec,
            frames: Vec::new(),
            context,
        }
    }
}

impl StreamDecoder for ContextStream<'_> {
    fn reset(&mut self) {
        self.frames.clear();
    }

    fn decode_next(&mut self, frames: &[Vec<u32>]) -> Result<Vec<f32>> {
        let start = self.frames.len();
        self.frames.extend_from_slice(frames);
        if frames.is_empty() {
            return Ok(Vec::new());
        }
        self.codec
            .decode_span(&self.frames, start, self.frames.len(), self.context)
    }

    fn sample_rate(&self) -> u32 {
        self.codec.sample_rate
    }
}

/// A synthesis in progress and the decoder for its frames.
pub struct Stream<'a> {
    pub frames: Frames<'a>,
    pub codec: &'a mut CodecDecoder,
}

/// A running synthesis: each `next` runs the code predictor for the pending codebook-0 token,
/// feeds the whole frame back to the talker and picks the next codebook-0 token.
pub struct Frames<'a> {
    talker: &'a mut Talker,
    predictor: &'a mut CodePredictor,
    options: Options,
    rng: Rng,
    /// Codebook-0 tokens picked so far (the repetition penalty's history).
    picked: Vec<u32>,
    hidden: Tensor,
    code0: u32,
    text_pad: Tensor,
    done: bool,
    /// The talker's first step (prefill) output, kept for parity tests.
    pub prefill_hidden: Tensor,
    pub prefill_logits: Vec<f32>,
}

impl<'a> Frames<'a> {
    fn start(
        talker: &'a mut Talker,
        predictor: &'a mut CodePredictor,
        prefix: Option<Tensor>,
        suffix: Option<Tensor>,
        input_ids: &[u32],
        voice: &Voice,
        options: Options,
    ) -> Result<Self> {
        talker.reset();
        let prefill = talker.prefill(input_ids, voice)?;
        let prefill = match prefix {
            Some(p) => Tensor::cat(&[&p, &prefill], 1)?,
            None => prefill,
        };
        let prefill = match suffix {
            Some(s) => Tensor::cat(&[&prefill, &s], 1)?,
            None => prefill,
        };
        let (hidden, logits) = talker.step(&prefill)?;
        let text_pad = talker.text_embed(&[talker.tts_pad])?;
        let mut frames = Self {
            talker,
            predictor,
            options,
            rng: Rng::new(options.seed),
            picked: Vec::new(),
            hidden: hidden.clone(),
            code0: 0,
            text_pad,
            done: false,
            prefill_hidden: hidden,
            prefill_logits: logits.clone(),
        };
        frames.code0 = frames.pick(logits);
        Ok(frames)
    }

    fn pick(&mut self, mut logits: Vec<f32>) -> u32 {
        penalize_repeats(&mut logits, &self.picked, self.options.repetition_penalty);
        self.talker.suppress(&mut logits);
        if self.picked.len() < MIN_TALKER_TOKENS {
            logits[self.talker.eos() as usize] = f32::NEG_INFINITY;
        }
        let code = choose(&logits, self.options.talker, &mut self.rng);
        self.picked.push(code);
        code
    }

    fn advance(&mut self) -> Result<Vec<u32>> {
        let device = self.hidden.device().clone();
        let code0_embed = self.talker.codec_embed(&[self.code0])?;
        let rest = self.predictor.frame(
            &self.hidden,
            &code0_embed,
            self.options.predictor,
            &mut self.rng,
        )?;
        let mut next = (&code0_embed + &self.text_pad)?;
        for (g, &code) in rest.iter().enumerate() {
            next = (next + self.predictor.embed(g + 1, code, &device)?)?;
        }
        let mut frame = Vec::with_capacity(rest.len() + 1);
        frame.push(self.code0);
        frame.extend(rest);
        let (hidden, logits) = self.talker.step(&next)?;
        self.hidden = hidden;
        self.code0 = self.pick(logits);
        Ok(frame)
    }
}

impl Iterator for Frames<'_> {
    type Item = Result<Vec<u32>>;

    fn next(&mut self) -> Option<Self::Item> {
        let at_limit = self.picked.len() > self.options.max_frames;
        if self.done || self.code0 == self.talker.eos() || at_limit {
            self.done = true;
            return None;
        }
        let frame = self.advance();
        self.done = frame.is_err();
        Some(frame)
    }
}
