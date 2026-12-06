//! The whole-utterance decode of a golden's codes on the CPU (one `decode_once` over every frame,
//! no chunk seams), written as raw f32 LE: the reference the GPU decoder's streaming law is held to
//! where the golden itself re-decodes at its 300-frame seam.
//!
//!   cargo run -p qwen3-tts --release --example whole_decode -- <golden.safetensors> <out.f32>

use anyhow::{Context, Result};
use candle_core::{DType, Device};
use candle_nn::VarBuilder;
use qwen3_tts::{CodecConfig, CodecDecoder};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let golden = args.get(1).context("golden path")?;
    let out = args.get(2).context("out path")?;
    let dir = std::path::Path::new(r"E:\models\Qwen3-TTS-0.6B-CustomVoice\speech_tokenizer");
    let cfg = CodecConfig::load(&dir.join("config.json"))?;
    // SAFETY: mapped read-only.
    let vb = unsafe {
        VarBuilder::from_mmaped_safetensors(
            &[dir.join("model.safetensors")],
            DType::F32,
            &Device::Cpu,
        )?
    };
    let mut codec = CodecDecoder::load(&cfg, vb.pp("decoder"))?;
    let g = candle_core::safetensors::load(golden, &Device::Cpu)?;
    let frames: Vec<Vec<u32>> = g["codes"]
        .to_vec2::<i64>()?
        .into_iter()
        .map(|f| f.into_iter().map(|v| v as u32).collect())
        .collect();
    let t = std::time::Instant::now();
    let wav = codec.decode_once(&frames)?.wav.to_vec1::<f32>()?;
    let bytes: Vec<u8> = wav.iter().flat_map(|v| v.to_le_bytes()).collect();
    std::fs::write(out, bytes)?;
    println!(
        "{} frames -> {} samples in {:.1} s: {out}",
        frames.len(),
        wav.len(),
        t.elapsed().as_secs_f64()
    );
    Ok(())
}
