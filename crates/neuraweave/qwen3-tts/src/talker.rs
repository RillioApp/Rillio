//! The talker (the frame-level LM that picks codebook 0) and the code predictor (codebooks 1-15).

use anyhow::{Result, bail};
use candle_core::{DType, Device, Module, Tensor};
use candle_nn::{Embedding, Linear, VarBuilder, embedding, linear_b, linear_no_bias};

use crate::config::{ModelConfig, PredictorConfig, TalkerConfig};
use crate::nn::{Transformer, TransformerSpec, last_step};
use crate::sampling::{Rng, Sampling, choose};

/// The chat-template tokens around the text: `<|im_start|>assistant\n` before it and
/// `<|im_end|>\n<|im_start|>assistant\n` after it (Qwen3TTSModel._build_assistant_text).
pub const ROLE_TOKENS: usize = 3;
pub const TAIL_TOKENS: usize = 5;

/// The prefill's speaker control row: a preset speaker's codec token (its row of
/// `talker.model.codec_embedding`), or a vector of `hidden_size` floats put in that row's place.
/// A preset's voice is that one row, so a vector near the presets' rows is a new voice
/// (crates/voice voices.rs makes them from an agent's seed).
#[derive(Debug, Clone)]
pub enum SpeakerRow {
    Id(u32),
    Vector(Vec<f32>),
}

/// What one synthesis asks for, resolved to ids (or the speaker's row itself).
#[derive(Debug, Clone)]
pub struct Voice {
    pub speaker: Option<SpeakerRow>,
    pub language_id: Option<u32>,
}

impl Voice {
    /// Resolves a preset speaker and a language name ("auto" or a `codec_language_id` key).
    /// A dialect speaker speaks its dialect when the language is Chinese or auto (the reference rule).
    pub fn resolve(cfg: &ModelConfig, speaker: &str, language: &str) -> Result<Self> {
        let t = &cfg.talker_config;
        let speaker = speaker.to_lowercase();
        let Some(&speaker_id) = t.spk_id.get(&speaker) else {
            bail!(
                "unknown speaker {speaker:?}; this model has {:?}",
                t.spk_id.keys().collect::<Vec<_>>()
            )
        };
        Ok(Self {
            speaker: Some(SpeakerRow::Id(speaker_id)),
            language_id: language_id(cfg, language, cfg.speaker_dialect(&speaker))?,
        })
    }

    /// A speaker given as its control row (`hidden_size` finite floats). It has no dialect, so
    /// Chinese is Mandarin and auto is the model's own choice.
    pub fn from_vector(cfg: &ModelConfig, vector: &[f32], language: &str) -> Result<Self> {
        let hidden = cfg.talker_config.hidden_size;
        if vector.len() != hidden {
            bail!(
                "speaker vector of {} floats; the talker's row is {hidden}",
                vector.len()
            );
        }
        if !vector.iter().all(|v| v.is_finite()) {
            bail!("speaker vector holds a non-finite value");
        }
        Ok(Self {
            speaker: Some(SpeakerRow::Vector(vector.to_vec())),
            language_id: language_id(cfg, language, None)?,
        })
    }

    /// The codec control tokens before codec pad + BOS: the think prefix, then the speaker's token.
    /// A vector speaker takes a placeholder token there (codec pad) whose row [`Self::speaker_vector`]
    /// replaces at index `len - 1`.
    pub fn control_ids(&self, t: &TalkerConfig) -> Vec<u32> {
        let mut control = match self.language_id {
            Some(lang) => vec![
                t.codec_think_id,
                t.codec_think_bos_id,
                lang,
                t.codec_think_eos_id,
            ],
            None => vec![
                t.codec_nothink_id,
                t.codec_think_bos_id,
                t.codec_think_eos_id,
            ],
        };
        match &self.speaker {
            Some(SpeakerRow::Id(id)) => control.push(*id),
            Some(SpeakerRow::Vector(_)) => control.push(t.codec_pad_id),
            None => {}
        }
        control
    }

    /// The vector that replaces the speaker token's row, when the speaker is one.
    pub fn speaker_vector(&self) -> Option<&[f32]> {
        match &self.speaker {
            Some(SpeakerRow::Vector(v)) => Some(v),
            _ => None,
        }
    }
}

/// A language name to its codec token: "auto" is none; `dialect` (the speaker's, if it has one)
/// replaces Chinese and auto (the reference rule).
fn language_id(cfg: &ModelConfig, language: &str, dialect: Option<&str>) -> Result<Option<u32>> {
    let t = &cfg.talker_config;
    let language = language.to_lowercase();
    let mut id = match language.as_str() {
        "auto" => None,
        name => match t.codec_language_id.get(name) {
            Some(&id) if !name.contains("dialect") => Some(id),
            _ => bail!("unknown language {language:?}"),
        },
    };
    if matches!(language.as_str(), "chinese" | "auto")
        && let Some(dialect) = dialect
    {
        id = Some(t.codec_language_id[dialect]);
    }
    Ok(id)
}

/// Every preset speaker's name and control row, sorted by name: `codec_row(id)` reads one row of
/// `talker.model.codec_embedding` as f32.
pub fn preset_rows(
    t: &TalkerConfig,
    mut codec_row: impl FnMut(u32) -> Result<Vec<f32>>,
) -> Result<Vec<(String, Vec<f32>)>> {
    let mut names: Vec<(&String, &u32)> = t.spk_id.iter().collect();
    names.sort();
    names
        .into_iter()
        .map(|(name, &id)| Ok((name.clone(), codec_row(id)?)))
        .collect()
}

pub struct Talker {
    /// Kept in the checkpoint's dtype (bf16): 151936 x 2048 is the largest tensor, and a lookup
    /// casts only the rows it reads.
    text_embedding: Tensor,
    text_fc1: Linear,
    text_fc2: Linear,
    pub codec_embedding: Embedding,
    transformer: Transformer,
    codec_head: Linear,
    cfg: TalkerConfig,
    pub tts_bos: u32,
    pub tts_eos: u32,
    pub tts_pad: u32,
}

fn talker_spec(t: &TalkerConfig) -> TransformerSpec {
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

impl Talker {
    /// `vb` is the f32 view of `talker.*`, `raw` the same tensors in the checkpoint's dtype.
    pub fn load(cfg: &ModelConfig, vb: VarBuilder, raw: VarBuilder) -> Result<Self> {
        let t = &cfg.talker_config;
        Ok(Self {
            text_embedding: raw
                .pp("model.text_embedding")
                .get((t.text_vocab_size, t.text_hidden_size), "weight")?,
            text_fc1: linear_b(
                t.text_hidden_size,
                t.text_hidden_size,
                true,
                vb.pp("text_projection.linear_fc1"),
            )?,
            text_fc2: linear_b(
                t.text_hidden_size,
                t.hidden_size,
                true,
                vb.pp("text_projection.linear_fc2"),
            )?,
            codec_embedding: embedding(
                t.vocab_size,
                t.hidden_size,
                vb.pp("model.codec_embedding"),
            )?,
            transformer: Transformer::load(&talker_spec(t), vb.pp("model"))?,
            codec_head: linear_no_bias(t.hidden_size, t.vocab_size, vb.pp("codec_head"))?,
            cfg: t.clone(),
            tts_bos: cfg.tts_bos_token_id,
            tts_eos: cfg.tts_eos_token_id,
            tts_pad: cfg.tts_pad_token_id,
        })
    }

    fn ids(ids: &[u32], device: &Device) -> Result<Tensor> {
        Ok(Tensor::new(ids, device)?.unsqueeze(0)?)
    }

    /// Text tokens projected into the talker's space: (1, n, hidden).
    pub fn text_embed(&self, ids: &[u32]) -> Result<Tensor> {
        let device = self.text_embedding.device();
        let rows = self
            .text_embedding
            .index_select(&Tensor::new(ids, device)?, 0)?
            .to_dtype(DType::F32)?;
        let h = candle_nn::ops::silu(&self.text_fc1.forward(&rows.unsqueeze(0)?)?)?;
        Ok(self.text_fc2.forward(&h)?)
    }

    /// Codec tokens (codebook 0 and the control tokens) embedded: (1, n, hidden).
    pub fn codec_embed(&self, ids: &[u32]) -> Result<Tensor> {
        let device = self.text_embedding.device();
        Ok(self.codec_embedding.forward(&Self::ids(ids, device)?)?)
    }

    /// The prefill of a non-streaming-text synthesis (Qwen3TTSForConditionalGeneration.generate
    /// with non_streaming_mode=True): role tokens, the codec control prefix summed with text pads,
    /// the whole text summed with codec pads, then text pad + codec BOS. `input_ids` is the
    /// tokenized chat template around the text.
    pub fn prefill(&self, input_ids: &[u32], voice: &Voice) -> Result<Tensor> {
        if input_ids.len() <= ROLE_TOKENS + TAIL_TOKENS {
            bail!("no text between the chat template's tokens");
        }
        let c = &self.cfg;
        let mut control = voice.control_ids(c);
        let speaker_at = control.len() - 1;
        control.extend([c.codec_pad_id, c.codec_bos_id]);
        let n = control.len();

        let specials = self.text_embed(&[self.tts_bos, self.tts_eos, self.tts_pad])?;
        let (bos, eos, pad) = (
            specials.narrow(1, 0, 1)?,
            specials.narrow(1, 1, 1)?,
            specials.narrow(1, 2, 1)?,
        );

        let role = self.text_embed(&input_ids[..ROLE_TOKENS])?;
        let pads = pad.repeat((1, n - 2, 1))?;
        let control_text = Tensor::cat(&[&pads, &bos], 1)?;
        let mut control_codec = self.codec_embed(&control[..n - 1])?;
        if let Some(v) = voice.speaker_vector() {
            let row = Tensor::from_slice(v, (1, 1, v.len()), control_codec.device())?;
            control_codec = Tensor::cat(
                &[
                    &control_codec.narrow(1, 0, speaker_at)?,
                    &row,
                    &control_codec.narrow(1, speaker_at + 1, n - 2 - speaker_at)?,
                ],
                1,
            )?;
        }
        let control_part = (control_text + control_codec)?;

        let text_ids = &input_ids[ROLE_TOKENS..input_ids.len() - TAIL_TOKENS];
        let text = Tensor::cat(&[&self.text_embed(text_ids)?, &eos], 1)?;
        let codec_pads = self.codec_embed(&vec![c.codec_pad_id; text_ids.len() + 1])?;
        let text_part = (text + codec_pads)?;
        let start = (&pad + self.codec_embed(&[c.codec_bos_id])?)?;
        Ok(Tensor::cat(&[&role, &control_part, &text_part, &start], 1)?)
    }

    pub fn reset(&mut self) {
        self.transformer.reset();
    }

    /// Every preset speaker's name and control row, sorted by name.
    pub fn preset_speakers(&self) -> Result<Vec<(String, Vec<f32>)>> {
        let table = self.codec_embedding.embeddings();
        preset_rows(&self.cfg, |id| {
            Ok(table.get(id as usize)?.to_vec1::<f32>()?)
        })
    }

    /// One talker step: returns (last hidden state (1, 1, hidden), codebook-0 logits).
    pub fn step(&mut self, embeds: &Tensor) -> Result<(Tensor, Vec<f32>)> {
        let h = last_step(&self.transformer.forward(embeds)?)?;
        let logits = self
            .codec_head
            .forward(&h)?
            .flatten_all()?
            .to_vec1::<f32>()?;
        Ok((h, logits))
    }

    pub fn eos(&self) -> u32 {
        self.cfg.codec_eos_token_id
    }

    /// Codebook-0 logits the reference never lets the talker pick: the control range
    /// (vocab - 1024 .. vocab) except end-of-speech.
    pub fn suppress(&self, logits: &mut [f32]) {
        let eos = self.eos() as usize;
        let start = self.cfg.vocab_size - SUPPRESSED_TAIL;
        for (i, l) in logits.iter_mut().enumerate().skip(start) {
            if i != eos {
                *l = f32::NEG_INFINITY;
            }
        }
    }
}

/// Size of the codebook-0 vocabulary's control tail (the reference's suppress_tokens range; the GPU sampler's too).
pub const SUPPRESSED_TAIL: usize = 1024;

pub struct CodePredictor {
    embeddings: Vec<Embedding>,
    heads: Vec<Linear>,
    transformer: Transformer,
}

fn predictor_spec(p: &PredictorConfig) -> TransformerSpec {
    TransformerSpec {
        hidden: p.hidden_size,
        intermediate: p.intermediate_size,
        layers: p.num_hidden_layers,
        heads: p.num_attention_heads,
        kv_heads: p.num_key_value_heads,
        head_dim: p.head_dim,
        eps: p.rms_norm_eps,
        rope_theta: p.rope_theta,
        qk_norm: true,
        layer_scale: false,
        window: None,
    }
}

impl CodePredictor {
    /// `vb` points at `talker.code_predictor`.
    pub fn load(p: &PredictorConfig, talker_hidden: usize, vb: VarBuilder) -> Result<Self> {
        let groups = p.num_code_groups - 1;
        let embeddings = (0..groups)
            .map(|i| {
                embedding(
                    p.vocab_size,
                    talker_hidden,
                    vb.pp(format!("model.codec_embedding.{i}")),
                )
            })
            .collect::<candle_core::Result<Vec<_>>>()?;
        let heads = (0..groups)
            .map(|i| linear_no_bias(p.hidden_size, p.vocab_size, vb.pp(format!("lm_head.{i}"))))
            .collect::<candle_core::Result<Vec<_>>>()?;
        Ok(Self {
            embeddings,
            heads,
            transformer: Transformer::load(&predictor_spec(p), vb.pp("model"))?,
        })
    }

    /// Embedding of codebook `group` (1-based, as the frame's index) token `id`: (1, 1, hidden).
    pub fn embed(&self, group: usize, id: u32, device: &Device) -> Result<Tensor> {
        Ok(self.embeddings[group - 1].forward(&Tensor::new(&[[id]], device)?)?)
    }

    /// Codebooks 1..G of one frame from the talker's hidden state and codebook 0's embedding.
    pub fn frame(
        &mut self,
        talker_hidden: &Tensor,
        code0_embed: &Tensor,
        sampling: Option<Sampling>,
        rng: &mut Rng,
    ) -> Result<Vec<u32>> {
        let device = talker_hidden.device().clone();
        self.transformer.reset();
        let mut input = Tensor::cat(&[talker_hidden, code0_embed], 1)?;
        let mut codes = Vec::with_capacity(self.heads.len());
        for g in 0..self.heads.len() {
            let h = last_step(&self.transformer.forward(&input)?)?;
            let logits = self.heads[g].forward(&h)?.flatten_all()?.to_vec1::<f32>()?;
            let code = choose(&logits, sampling, rng);
            codes.push(code);
            if g + 1 < self.heads.len() {
                input = self.embed(g + 1, code, &device)?;
            }
        }
        Ok(codes)
    }
}
