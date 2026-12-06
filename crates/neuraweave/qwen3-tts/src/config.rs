//! The two checkpoints' config.json files, read as shipped (the one source of every dimension).

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

/// `config.json` of a Qwen3-TTS model directory (talker + code predictor).
#[derive(Debug, Clone, Deserialize)]
pub struct ModelConfig {
    pub tts_model_type: String,
    pub tts_model_size: String,
    pub tts_bos_token_id: u32,
    pub tts_eos_token_id: u32,
    pub tts_pad_token_id: u32,
    pub talker_config: TalkerConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TalkerConfig {
    pub hidden_size: usize,
    pub intermediate_size: usize,
    pub num_hidden_layers: usize,
    pub num_attention_heads: usize,
    pub num_key_value_heads: usize,
    pub head_dim: usize,
    pub rms_norm_eps: f64,
    pub rope_theta: f64,
    pub vocab_size: usize,
    pub text_hidden_size: usize,
    pub text_vocab_size: usize,
    pub num_code_groups: usize,
    pub codec_bos_id: u32,
    pub codec_eos_token_id: u32,
    pub codec_pad_id: u32,
    pub codec_think_id: u32,
    pub codec_nothink_id: u32,
    pub codec_think_bos_id: u32,
    pub codec_think_eos_id: u32,
    pub codec_language_id: HashMap<String, u32>,
    pub spk_id: HashMap<String, u32>,
    /// `false`, or the name of the dialect (a `codec_language_id` key) the speaker speaks.
    pub spk_is_dialect: HashMap<String, serde_json::Value>,
    pub code_predictor_config: PredictorConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PredictorConfig {
    pub hidden_size: usize,
    pub intermediate_size: usize,
    pub num_hidden_layers: usize,
    pub num_attention_heads: usize,
    pub num_key_value_heads: usize,
    pub head_dim: usize,
    pub rms_norm_eps: f64,
    pub rope_theta: f64,
    pub vocab_size: usize,
    pub num_code_groups: usize,
}

/// `config.json` of the 12 Hz speech tokenizer (only its decoder is used for synthesis).
#[derive(Debug, Clone, Deserialize)]
pub struct CodecConfig {
    pub output_sample_rate: u32,
    pub decode_upsample_rate: usize,
    pub decoder_config: CodecDecoderConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CodecDecoderConfig {
    pub latent_dim: usize,
    pub codebook_dim: usize,
    pub codebook_size: usize,
    pub decoder_dim: usize,
    pub hidden_size: usize,
    pub intermediate_size: usize,
    pub head_dim: usize,
    pub num_attention_heads: usize,
    pub num_key_value_heads: usize,
    pub num_hidden_layers: usize,
    pub num_quantizers: usize,
    pub rms_norm_eps: f64,
    pub rope_theta: f64,
    pub sliding_window: usize,
    pub upsample_rates: Vec<usize>,
    pub upsampling_ratios: Vec<usize>,
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

impl ModelConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let cfg: Self = read_json(path)?;
        let t = &cfg.talker_config;
        if t.code_predictor_config.num_code_groups != t.num_code_groups {
            bail!("talker and code predictor disagree on the number of codebooks");
        }
        Ok(cfg)
    }

    /// The code predictor is narrower than the talker (the 1.7B: 1024 under 2048), so every predictor input row
    /// goes through `small_to_mtp_projection` (talker width to predictor width, with bias); the 0.6B shares the
    /// width and the projection is the identity (qwen_tts modeling_qwen3_tts.py, Qwen3TTSTalkerCodePredictorModel).
    pub fn predictor_projected(&self) -> bool {
        let t = &self.talker_config;
        t.code_predictor_config.hidden_size != t.hidden_size
    }

    /// The dialect a speaker speaks, when it has one.
    pub fn speaker_dialect(&self, speaker: &str) -> Option<&str> {
        self.talker_config
            .spk_is_dialect
            .get(speaker)
            .and_then(|v| v.as_str())
    }
}

impl CodecConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let cfg: Self = read_json(path)?;
        let d = &cfg.decoder_config;
        let total: usize = d
            .upsample_rates
            .iter()
            .chain(&d.upsampling_ratios)
            .product();
        if total != cfg.decode_upsample_rate {
            bail!(
                "codec upsampling {total} disagrees with decode_upsample_rate {}",
                cfg.decode_upsample_rate
            );
        }
        Ok(cfg)
    }
}
