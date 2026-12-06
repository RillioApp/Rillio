//! Qwen3-TTS 0.6B on our own GPU layer: CubeCL kernels over wgpu (Vulkan / DX12 / Metal), f16
//! weights, f32 activations and accumulators.
//!
//! - [`talker`]: the talker + code predictor, one recorded frame replayed per frame, end of speech on
//!   the device, codes read back once per chunk; [`talker::GpuFrames`] is the `Frames` iterator.
//! - [`codec`]: the 12 Hz codec decoder, stateful between chunks (streamed == whole decode).
//! - [`context`]: the reading context (the conversation's last turns, text and audio) and its budget.
//! - [`reading`]: a paragraph read as ONE dual-track generation, cut into its sentences by the talker's own alignment
//!   head as it streams (the sentence being spoken: highlight, previous / next, seek).
//! - [`engine`]: text in, streaming samples out, backend `gpu-wgpu` or `cpu` (the candle core),
//!   both behind `Frames` + `qwen3_tts::StreamDecoder`.
//! - [`parity`]: the goldens and the streaming law. Design record: E:\ml-tools\qwen-tts-rs\.

pub mod codec;
pub mod codec_kernels;
pub mod context;
pub mod engine;
pub mod gemm;
pub mod gpu;
pub mod load;
pub mod kernel_cache;
pub mod kernels;
// NEURAEDIT KPROBE (copy only).
pub mod kfloor;
// NEURAEDIT N2 (copy only): the matvec variant family.
pub mod mv2;
pub mod kexact;
pub mod parity;
pub mod qeval;
pub mod quant;
pub mod reading;
pub mod rotate;
pub mod stack;
pub mod talker;
