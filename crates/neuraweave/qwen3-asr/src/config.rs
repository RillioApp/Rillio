//! The checkpoint's config.json (thinker_config: audio_config + text_config + the audio token ids).

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct AudioConfig {
    pub d_model: usize,
    pub encoder_layers: usize,
    pub encoder_attention_heads: usize,
    pub encoder_ffn_dim: usize,
    pub downsample_hidden_size: usize,
    pub output_dim: usize,
    pub num_mel_bins: usize,
    pub max_source_positions: usize,
    pub n_window: usize,
    pub n_window_infer: usize,
}

#[derive(Debug, Clone)]
pub struct TextConfig {
    pub hidden_size: usize,
    pub intermediate_size: usize,
    pub num_hidden_layers: usize,
    pub num_attention_heads: usize,
    pub num_key_value_heads: usize,
    pub head_dim: usize,
    pub rms_norm_eps: f64,
    pub rope_theta: f64,
    pub vocab_size: usize,
}

#[derive(Debug, Clone)]
pub struct AsrConfig {
    pub audio: AudioConfig,
    pub text: TextConfig,
    pub audio_token_id: u32,
    pub audio_start_token_id: u32,
    pub audio_end_token_id: u32,
}

fn u(v: &Value, k: &str) -> Result<usize> {
    v.get(k)
        .and_then(Value::as_u64)
        .map(|x| x as usize)
        .with_context(|| format!("config: {k}"))
}

fn f(v: &Value, k: &str) -> Result<f64> {
    v.get(k)
        .and_then(Value::as_f64)
        .with_context(|| format!("config: {k}"))
}

impl AsrConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let s = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
        Self::parse(&s)
    }

    pub fn parse(s: &str) -> Result<Self> {
        let v: Value = serde_json::from_str(s)?;
        let th = v.get("thinker_config").context("config: thinker_config")?;
        let a = th.get("audio_config").context("config: audio_config")?;
        let t = th.get("text_config").context("config: text_config")?;
        Ok(Self {
            audio: AudioConfig {
                d_model: u(a, "d_model")?,
                encoder_layers: u(a, "encoder_layers")?,
                encoder_attention_heads: u(a, "encoder_attention_heads")?,
                encoder_ffn_dim: u(a, "encoder_ffn_dim")?,
                downsample_hidden_size: u(a, "downsample_hidden_size")?,
                output_dim: u(a, "output_dim")?,
                num_mel_bins: u(a, "num_mel_bins")?,
                max_source_positions: u(a, "max_source_positions")?,
                n_window: u(a, "n_window")?,
                n_window_infer: u(a, "n_window_infer")?,
            },
            text: TextConfig {
                hidden_size: u(t, "hidden_size")?,
                intermediate_size: u(t, "intermediate_size")?,
                num_hidden_layers: u(t, "num_hidden_layers")?,
                num_attention_heads: u(t, "num_attention_heads")?,
                num_key_value_heads: u(t, "num_key_value_heads")?,
                head_dim: u(t, "head_dim")?,
                rms_norm_eps: f(t, "rms_norm_eps")?,
                rope_theta: f(t, "rope_theta")?,
                vocab_size: u(t, "vocab_size")?,
            },
            audio_token_id: u(th, "audio_token_id")? as u32,
            audio_start_token_id: u(th, "audio_start_token_id")? as u32,
            audio_end_token_id: u(th, "audio_end_token_id")? as u32,
        })
    }
}

/// THE LANGUAGES THE MODEL SAYS IT SUPPORTS: the checkpoint's own top-level `support_languages` list (Qwen3-ASR 0.6B
/// and 1.7B both carry it; the shipped component's model/config.json too), in the config's order. Empty when the
/// config has no such list (then nothing can be chosen and dictation stays automatic).
pub fn support_languages(config_json: &str) -> Vec<String> {
    serde_json::from_str::<Value>(config_json)
        .ok()
        .and_then(|v| v.get("support_languages").and_then(Value::as_array).cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|l| l.as_str().map(str::to_string))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_supported_languages_are_the_configs_own_list() {
        let cfg = r#"{"model_type":"qwen3_asr","support_languages":["Chinese","English","Macedonian"],"thinker_config":{}}"#;
        assert_eq!(support_languages(cfg), ["Chinese", "English", "Macedonian"]);
        assert!(support_languages(r#"{"thinker_config":{}}"#).is_empty());
        assert!(support_languages("not json").is_empty());
    }
}
