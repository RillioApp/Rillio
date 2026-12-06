//! Qwen3-ASR-0.6B on our own GPU layer (the TTS core's CubeCL kernels over wgpu: Vulkan / DX12),
//! f16 weights, f32 activations. [`model::GpuAsr`] implements `qwen3_asr::Recognizer`, so the CPU
//! core's streaming layer (VAD regions, partials, finals) drives it unchanged.
//! Design record: E:\ml-tools\batch42\stt\architecture.md.

pub mod kernels;
pub mod model;
pub mod score;

use std::path::Path;

use anyhow::{Context, Result};
use qwen3_asr::{AsrModel, AsrPaths, Recognizer, Request};

/// THE CPU RECOGNIZER over the component's checkpoint, plain or quantised (`<name>@<fmt>` tensors, quant.rs's layout):
/// the quantised tensors read and expanded by the GPU layer's own reader (qwen3-tts-gpu engine.rs dequantised_checkpoint,
/// quant.rs read_weight + dequant, the read-aloud talker's path), so the CPU computes on the values the GPU kernels
/// dequantise; a plain checkpoint is mapped by the CPU core itself.
pub fn cpu_model(paths: &AsrPaths) -> Result<AsrModel> {
    let tensors = qwen3_tts_gpu::engine::dequantised_checkpoint(&paths.model_dir)?;
    AsrModel::load_with_tensors(paths, tensors, &candle_core::Device::Cpu)
}

/// Greedy tokens of one clip on the CPU recognizer and on the GPU one, both over the same checkpoint.
pub struct CpuGpu {
    pub cpu: Vec<u32>,
    pub gpu: Vec<u32>,
    pub cpu_text: String,
    pub gpu_text: String,
    pub cpu_s: f64,
}

impl CpuGpu {
    /// The first token where the two decodes part (None: equal over the shorter, and `exact` says the lengths too).
    pub fn first_diff(&self) -> Option<usize> {
        self.cpu.iter().zip(&self.gpu).position(|(a, b)| a != b)
    }
    pub fn exact(&self) -> bool {
        self.cpu == self.gpu
    }
}

/// THE CPU/GPU PARITY of the voice input: `wav16k` transcribed by [`cpu_model`] and by the GPU recognizer on
/// `api`:`kind` (both the default request, the runaway guard on), over `paths`. Greedy tokens are expected equal.
pub fn cpu_gpu(paths: &AsrPaths, api: &str, kind: &str, wav16k: &[f32]) -> Result<CpuGpu> {
    let request = Request::default();
    let t0 = std::time::Instant::now();
    let cpu = cpu_model(paths)?.transcribe(wav16k, &request)?;
    let cpu_s = t0.elapsed().as_secs_f64();
    let device = model::wgpu_device(api, kind)?;
    let gpu = model::GpuAsr::load(&device, paths)?.transcribe(wav16k, &request)?;
    Ok(CpuGpu { cpu: cpu.tokens, gpu: gpu.tokens, cpu_text: cpu.raw, gpu_text: gpu.raw, cpu_s })
}

/// A WAV file as 16 kHz mono f32 (channels averaged, resampled when needed).
pub fn load_wav16k(path: &Path) -> Result<Vec<f32>> {
    let mut r = hound::WavReader::open(path).with_context(|| path.display().to_string())?;
    let spec = r.spec();
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().collect::<Result<_, _>>()?,
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect::<Result<_, _>>()?
        }
    };
    let ch = spec.channels as usize;
    let mono: Vec<f32> = raw
        .chunks_exact(ch)
        .map(|c| c.iter().sum::<f32>() / ch as f32)
        .collect();
    Ok(qwen3_asr::resample::resample(
        &mono,
        spec.sample_rate,
        qwen3_asr::mel::SAMPLE_RATE as u32,
    ))
}
