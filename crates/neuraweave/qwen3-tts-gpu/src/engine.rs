//! Text in, streaming 24 kHz samples out, on a chosen backend: `gpu-wgpu` (this crate: the talker's
//! replayed frame graph and the stateful codec decoder, Vulkan / DX12 / Metal) or `cpu` (the candle
//! core). Both run behind the same two interfaces: an iterator of 16-code frames (`Frames`) and a
//! `qwen3_tts::StreamDecoder`; the loop that joins them ([`run`]) is the same for both.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{Result, bail};
use cubecl::Device;
use cubecl::device::WgpuDeviceKind;
use qwen3_tts::codec::LEFT_CONTEXT_FRAMES;
use qwen3_tts::{
    ContextStream, ModelConfig, ModelPaths, Options, Qwen3Tts, StreamDecoder, TextTokenizer, Voice,
};

use crate::codec::GpuCodec;
use crate::context::{self, CONTEXT_MAX_ROWS, Kept, Part, ReadingContext};
use crate::gemm::WType;
use crate::talker::{ContextRows, GpuTalker, PREFILL_ROWS_MAX, TALKER_MAX_POS};

/// Frames the GPU decoder takes per internal step (its buffers are sized by it).
pub const CODEC_CMAX: usize = 24;

#[derive(Clone, Debug)]
pub enum Backend {
    Cpu,
    /// api "vulkan" | "dx12", kind "discrete" | "integrated".
    GpuWgpu {
        api: String,
        kind: String,
    },
}

impl Backend {
    /// "cpu", "gpu-wgpu" (Vulkan, discrete), "gpu-wgpu:<api>:<kind>".
    pub fn parse(s: &str) -> Result<Self> {
        let parts: Vec<&str> = s.split(':').collect();
        Ok(match parts.as_slice() {
            ["cpu"] => Self::Cpu,
            ["gpu-wgpu"] => Self::GpuWgpu {
                api: "vulkan".into(),
                kind: "discrete".into(),
            },
            ["gpu-wgpu", api, kind] => Self::GpuWgpu {
                api: api.to_string(),
                kind: kind.to_string(),
            },
            _ => bail!("backend {s:?}: cpu | gpu-wgpu[:vulkan|dx12:discrete|integrated]"),
        })
    }
}

pub fn wgpu_device(api: &str, kind: &str) -> Result<Device> {
    let kind = match kind {
        "discrete" => WgpuDeviceKind::DiscreteGpu(0),
        "integrated" => WgpuDeviceKind::IntegratedGpu(0),
        other => bail!("unknown device kind {other}"),
    };
    let device = match api {
        "vulkan" => Device::vulkan(kind.clone()),
        "dx12" => Device::dx12(kind.clone()),
        other => bail!("unknown api {other}"),
    };
    device.map_err(|e| anyhow::anyhow!("{api} {kind:?}: {e}"))
}

/// The GPUs our wgpu layer would open, as (api, kind, name): api "vulkan" | "dx12", kind "discrete" | "integrated" |
/// "virtual" | "cpu" | "other" (wgpu's device type, the type `wgpu_device` picks by). Opens no device: an instance's
/// adapter list only (the machine facts of read-aloud's preload, crates/voice machine.rs).
pub fn adapters() -> Vec<(String, String, String)> {
    use cubecl::wgpu::wgpu;
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::VULKAN | wgpu::Backends::DX12;
    let instance = wgpu::Instance::new(desc);
    cubecl::future::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN | wgpu::Backends::DX12))
        .into_iter()
        .map(|a| {
            let i = a.get_info();
            let api = match i.backend {
                wgpu::Backend::Vulkan => "vulkan",
                wgpu::Backend::Dx12 => "dx12",
                _ => "other",
            };
            let kind = match i.device_type {
                wgpu::DeviceType::DiscreteGpu => "discrete",
                wgpu::DeviceType::IntegratedGpu => "integrated",
                wgpu::DeviceType::VirtualGpu => "virtual",
                wgpu::DeviceType::Cpu => "cpu",
                wgpu::DeviceType::Other => "other",
            };
            (api.to_string(), kind.to_string(), i.name)
        })
        .collect()
}

pub struct GpuTts {
    pub text: TextTokenizer,
    pub talker: GpuTalker,
    pub codec: GpuCodec,
    /// THE HELD STATE (Engine::hold): every device buffer is on the host, the device memory released; the next
    /// synthesis restores it first.
    pub held: bool,
    /// The frame graphs the talker had when it was held: recorded again by the restore.
    held_graphs: Vec<(crate::talker::Mode, u8)>,
}

/// What a hold or a restore moved, both parts together (gpu::Moved of the talker's and the codec's buffers).
#[derive(Debug, Default, Clone, Copy)]
pub struct HoldReport {
    pub buffers: usize,
    pub bytes: u64,
    pub ms: f64,
}

pub enum Engine {
    Cpu(Box<Qwen3Tts>),
    Gpu(Box<GpuTts>),
}

/// Who speaks: a preset speaker by name, or a speaker control row of the talker's width (1024 on
/// the 0.6B) put where a preset's codec embedding row goes (qwen3_tts::SpeakerRow).
#[derive(Clone, Copy, Debug)]
pub enum Speaker<'a> {
    Preset(&'a str),
    Vector(&'a [f32]),
}

impl Speaker<'_> {
    fn voice(&self, cfg: &ModelConfig, language: &str) -> Result<Voice> {
        match self {
            Self::Preset(name) => Voice::resolve(cfg, name, language),
            Self::Vector(v) => Voice::from_vector(cfg, v, language),
        }
    }
}

/// One utterance and how its audio is streamed.
pub struct Request<'a> {
    pub text: &'a str,
    pub speaker: Speaker<'a>,
    pub language: &'a str,
    pub options: Options,
    /// Frames before the first decode (first audio), then frames per decode.
    pub first_frames: usize,
    pub chunk_frames: usize,
    /// THE READING CONTEXT (context.rs), composed and fitted (Engine::fit_context): its rows go before the prefill.
    /// None, or one with no parts, is the prefill as without it, byte for byte, with no tokenizer call.
    pub context: Option<&'a ReadingContext>,
    /// THE DUAL-TRACK TEXT (qwen_tts `non_streaming_mode=False`): the text enters one token a frame beside the audio
    /// (talker prefill_embeds_streaming) instead of all in the prefill, so a text of any length (a whole reply) is one
    /// generation of a few prefill rows. false = as before, byte for byte. GPU only.
    pub streaming_text: bool,
}

#[derive(Debug, Default, Clone)]
pub struct Report {
    pub frames: usize,
    pub audio_s: f64,
    /// From the call to the first samples handed out (tokenize + prefill + first frames + decode).
    pub first_audio_s: f64,
    pub generate_s: f64,
    pub decode_s: f64,
    pub total_s: f64,
    pub chunks: usize,
    /// `on_audio` asked to stop before the end of speech.
    pub stopped: bool,
    /// The length guard stopped it (frame_cap): no end of speech within its text's frames.
    pub capped: bool,
    /// The frames made (16 codes each): what a later request's context can carry as this utterance's audio.
    pub codes: Vec<Vec<u32>>,
    /// The prefill rows the reading context took (0: none).
    pub context_rows: usize,
    /// THE PER-STAGE TIMINGS (gpu.rs Timings) while switched on; None off.
    pub timings: Option<crate::gpu::Timings>,
}

impl Engine {
    pub fn load(backend: &Backend, paths: &ModelPaths, codec_weights: WType) -> Result<Self> {
        Self::load_with(backend, paths, codec_weights, None)
    }

    /// As `load`; on the GPU the talker quantised by `recipe` (or as stored in a quantised dir).
    pub fn load_with(
        backend: &Backend,
        paths: &ModelPaths,
        codec_weights: WType,
        recipe: Option<&crate::quant::Recipe>,
    ) -> Result<Self> {
        Self::load_inner(backend, paths, codec_weights, recipe, None)
    }

    /// As `load`, every GPU kernel a synthesis under `options` launches compiled before it returns (the talker's and
    /// the codec's, one after the other once both parts are loaded): the first
    /// synthesis then pays no compile (batch 49: 2.4 s of it on the 3090 Ti, frame 0.67 + prefill 0.32 + codec 1.44).
    /// The frame graph itself is recorded on the first synthesis (a capture must not see another thread's launches).
    pub fn load_compiled(backend: &Backend, paths: &ModelPaths, codec_weights: WType, options: &Options) -> Result<Self> {
        Self::load_inner(backend, paths, codec_weights, None, Some(options))
    }

    fn load_inner(
        backend: &Backend,
        paths: &ModelPaths,
        codec_weights: WType,
        recipe: Option<&crate::quant::Recipe>,
        compile: Option<&Options>,
    ) -> Result<Self> {
        Ok(match backend {
            Backend::Cpu => Self::Cpu(Box::new(Qwen3Tts::load_with_talker(paths, dequantised_checkpoint(&paths.model_dir)?, &candle_core::Device::Cpu)?)),
            Backend::GpuWgpu { api, kind } => {
                let mut at = Instant::now();
                let device = wgpu_device(api, kind)?;
                crate::gpu::stage("load.device", &mut at);
                // THE THREE PARTS LOAD AT ONCE (batch 49, the press-to-sound wait): the tokenizer, the talker and the
                // codec are independent; their host work (reading, converting, packing) overlaps, the uploads share
                // the device's one queue. Measured on the 3090 Ti: 4.3 s one after another, 3.0 at once. The talker loads on
                // this thread (it holds the alignment readout in an Rc: not Send), the tokenizer and the codec on their own.
                let (text, talker, codec) = std::thread::scope(|s| {
                    let text = s.spawn(|| TextTokenizer::load(&paths.tokenizer));
                    let codec = s.spawn(|| GpuCodec::load(&device, &paths.codec_dir, codec_weights, CODEC_CMAX));
                    let talker = GpuTalker::load_with(&device, &paths.model_dir, recipe, None);
                    let text = text.join().unwrap_or_else(|p| std::panic::resume_unwind(p));
                    let codec = codec.join().unwrap_or_else(|p| std::panic::resume_unwind(p));
                    (text, talker, codec)
                });
                let (text, mut talker, mut codec) = (text?, talker?, codec?);
                crate::gpu::stage("load.parts", &mut at);
                crate::gpu::device_writes("load");
                // THE COMPILE, one part after the other: compiled from two threads at once the two took 6.2 and 4.2 s
                // (measured on the 3090 Ti; the device's pipeline creation does not overlap), one after the other ~2.5 s.
                // The codec's compile run during the talker's load instead (batch 50) slowed the talker's uploads as much
                // as it saved (talker.net 2-3 s -> 4.5-22 s on a shared card): the device's server thread is one queue.
                // What the time is: cubecl's IR -> WGSL codegen (~2.3-3.4 s of one core for 42 kernels); the pipeline
                // creation is ~1 ms a kernel (the driver's own shader cache), so no pipeline cache would help.
                if let Some(o) = compile {
                    talker.compile(o);
                    crate::gpu::stage("load.talker-compile", &mut at);
                    codec.compile()?;
                    crate::gpu::stage("load.codec-compile", &mut at);
                }
                Self::Gpu(Box::new(GpuTts { text, talker, codec, held: false, held_graphs: Vec::new() }))
            }
        })
    }

    /// THE HELD STATE (batch 50, Michael 2026-11-22: "why not hold the model in ram instead of vram?"): every device
    /// buffer of the talker and the codec (weights, caches, scratch: the engine's whole state) is read back into the
    /// process's own memory in upload-ready form and the device memory released; the device itself, its compiled kernels
    /// and the host tables stay. The recorded frame graphs are dropped (they hold raw device addresses); the next
    /// synthesis records them again. None on the CPU (nothing on a device). Idempotent: a held engine answers Some(0s).
    pub fn hold(&mut self) -> Result<Option<HoldReport>> {
        let Self::Gpu(g) = self else { return Ok(None) };
        if g.held {
            return Ok(Some(HoldReport::default()));
        }
        g.held_graphs = g.talker.drop_graphs();
        // The restore's graph recording writes cache row 0: the kept prefix is not the cache's any more.
        g.talker.forget_kv();
        let a = g.talker.gpu.hold()?;
        let b = g.codec.gpu.hold()?;
        g.held = true;
        Ok(Some(HoldReport { buffers: a.buffers + b.buffers, bytes: a.bytes + b.bytes, ms: a.ms + b.ms }))
    }

    /// The held engine back on the device (every buffer as it was held, byte for byte); Some(0) when it was not held.
    pub fn restore(&mut self) -> Result<Option<HoldReport>> {
        let Self::Gpu(g) = self else { return Ok(None) };
        if !g.held {
            return Ok(Some(HoldReport::default()));
        }
        let t0 = Instant::now();
        let mut at = t0;
        let a = g.talker.gpu.restore()?;
        crate::gpu::stage("restore.talker", &mut at);
        let b = g.codec.gpu.restore()?;
        crate::gpu::stage("restore.codec", &mut at);
        crate::gpu::device_writes("restore");
        g.held = false;
        // THE WARM-UP AFTER A RESTORE is the frame graphs alone: every kernel is still compiled in this process (the
        // device and its pipelines were kept), so only the graphs, which hold raw device addresses, are recorded again.
        let keys = std::mem::take(&mut g.held_graphs);
        g.talker.record_graphs(&keys)?;
        crate::gpu::stage("restore.graphs", &mut at);
        Ok(Some(HoldReport { buffers: a.buffers + b.buffers, bytes: a.bytes + b.bytes, ms: t0.elapsed().as_secs_f64() * 1000.0 }))
    }

    pub fn is_held(&self) -> bool {
        matches!(self, Self::Gpu(g) if g.held)
    }

    /// The bytes a held engine keeps in the process's memory (0 when it is not held).
    pub fn held_bytes(&self) -> u64 {
        match self {
            Self::Gpu(g) if g.held => g.talker.gpu.held_bytes() + g.codec.gpu.held_bytes(),
            _ => 0,
        }
    }

    pub fn device_name(&self) -> String {
        match self {
            Self::Cpu(_) => format!("cpu ({} threads)", candle_core::utils::get_num_threads()),
            Self::Gpu(g) => g.talker.gpu.name(),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        match self {
            Self::Cpu(t) => t.codec.sample_rate,
            Self::Gpu(g) => g.codec.sample_rate,
        }
    }

    /// Every preset speaker's name and control row as f32, sorted by name (the material of
    /// [`Speaker::Vector`] voices).
    pub fn preset_speakers(&self) -> Result<Vec<(String, Vec<f32>)>> {
        match self {
            Self::Cpu(t) => t.preset_speakers(),
            Self::Gpu(g) => g.talker.preset_speakers(),
        }
    }

    /// Synthesizes `req`, handing each decoded block of samples to `on_audio` as soon as it exists.
    /// `on_audio` answers whether to go on: `false` stops the synthesis after that block (a reader
    /// that moved on), with the report of what was made so far (`stopped`).
    pub fn speak(&mut self, req: &Request, on_audio: &mut dyn FnMut(&[f32]) -> bool) -> Result<Report> {
        self.speak_aligned(req, &mut |block, _| on_audio(block))
    }

    /// As speak, each block with THE ALIGNMENT of its frames (a dual-track read on the GPU; empty otherwise): per frame,
    /// the text token of `req.text` the talker's alignment head attends to (talker ALIGN_LAYER / ALIGN_HEAD), negative
    /// when it looks before the text (the prefill). reading.rs Splitter cuts the take into its sentences by it.
    pub fn speak_aligned(&mut self, req: &Request, on_audio: &mut dyn FnMut(&[f32], &[i32]) -> bool) -> Result<Report> {
        // A held engine is put back on the device first (THE HELD STATE): its first audio waits for the upload.
        self.restore()?;
        let t0 = Instant::now();
        // THE LENGTH GUARD: every recipe, f16 included, sometimes rambles past its text (drift runs: f16 once at 74
        // frames a token); the frames of a synthesis are capped from its text's tokens (frame_cap).
        let text_tokens = self.text_tokens(req.text)?;
        let cap = frame_cap(text_tokens);
        let mut options = req.options;
        options.max_frames = options.max_frames.min(cap);
        let context = self.context_ids(req.context)?;
        // The frames it may make: the guard's, and on the GPU the talker's positions after the prefill (a long dual-track
        // text can reach them first: ended there, it is capped too).
        let mut limit = cap;
        let mut report = match self {
            Self::Cpu(tts) => {
                if req.streaming_text {
                    bail!("the dual-track text is the GPU engine's (the CPU core takes the text in the prefill)");
                }
                let (ids, prefix, suffix) = cpu_inputs(tts, req.text, &context)?;
                let voice = req.speaker.voice(&tts.config, req.language)?;
                let stream = tts.stream_after(prefix, suffix, &ids, &voice, options)?;
                let mut dec = ContextStream::new(stream.codec, LEFT_CONTEXT_FRAMES);
                run(t0, stream.frames, &mut dec, req, None, on_audio)?
            }
            Self::Gpu(g) => {
                let mut at = t0;
                crate::gpu::stage("speak.tokenize", &mut at);
                let (embeds, track, origin) = gpu_prefill(g, req, &context)?;
                crate::gpu::stage("speak.embeds", &mut at);
                g.codec.reset();
                g.talker.set_aligning(req.streaming_text);
                let aligned = req.streaming_text.then(|| (g.talker.aligned.clone(), origin));
                limit = limit.min(options.max_frames).min(TALKER_MAX_POS - (embeds.len() / g.talker.shape.hidden()).min(TALKER_MAX_POS - 1) - 1);
                let frames = g.talker.frames_with(&embeds, &track, &options, req.first_frames, req.chunk_frames)?;
                crate::gpu::stage("speak.begin", &mut at);
                run(t0, frames, &mut g.codec, req, aligned, on_audio)?
            }
        };
        report.context_rows = context.rows();
        if !report.stopped && report.frames >= limit {
            report.capped = true;
            eprintln!("length guard: stopped at {} frames for {text_tokens} text tokens (cap {cap}, limit {limit})", report.frames);
        }
        Ok(report)
    }

    /// The tokens of `text` alone: the prompt's less the chat template's (the encoding of no text).
    pub fn text_tokens(&self, text: &str) -> Result<usize> {
        Ok(self.prompt_tokens(text)?.saturating_sub(self.prompt_tokens("")?))
    }

    /// The tokens `context` takes as one text turn of a reading context (`<|im_start|>user\n...<|im_end|>\n`).
    pub fn context_tokens(&self, context: &str) -> Result<usize> {
        CONTEXT_TOKENIZES.fetch_add(1, Ordering::Relaxed);
        let text = qwen3_tts::without_template_tokens(context);
        Ok(match self {
            Self::Cpu(tts) => tts.context_ids(&text)?.len(),
            Self::Gpu(g) => g.text.encode_context(&text)?.len(),
        })
    }

    /// The prefill rows `ctx` takes: each run of slot texts one turn's tokens, a row a slot frame, and the in-context
    /// part's words and frames.
    pub fn context_rows(&self, ctx: &ReadingContext) -> Result<usize> {
        let (slot, icl) = runs(ctx);
        let mut n = 0;
        for r in &slot {
            n += match r {
                Run::Text(t) => self.context_tokens(t)?,
                Run::Frames(f) => f.len(),
            };
        }
        if let Some((text, frames)) = &icl {
            n += self.icl_text_ids(text)?.len() + frames.len();
        }
        Ok(n)
    }

    /// `ctx` held to what a synthesis of `text` leaves it: at most CONTEXT_MAX_ROWS, and the talker's positions with the
    /// text's own rows and frames (positions_left; context.rs fit: the oldest turns dropped first; Kept says what stayed).
    pub fn fit_context(&self, ctx: ReadingContext, text: &str) -> Result<(ReadingContext, Kept)> {
        self.fit_context_within(ctx, text, CONTEXT_MAX_ROWS)
    }

    /// As fit_context, at most `max_rows` rows of context: past CONTEXT_MAX_ROWS the bound is THE POSITIONS LEFT, the
    /// talker's positions less the synthesis' own prefill rows and its length guard's frames (the context then never
    /// takes a frame the sentence may need). At CONTEXT_MAX_ROWS this is fit_context as it always was: every piece the
    /// worker sends (MAX_PROMPT_TOKENS) leaves at least that many (the_longest_piece_and_a_full_context_fit).
    pub fn fit_context_within(&self, ctx: ReadingContext, text: &str, max_rows: usize) -> Result<(ReadingContext, Kept)> {
        if ctx.is_empty() {
            return Ok((ctx, Kept::default()));
        }
        let budget = max_rows.min(self.positions_left(text)?);
        context::fit(ctx, budget, &|c| self.context_rows(c))
    }

    /// The context rows a synthesis of `text` leaves room for in the talker's positions: TALKER_MAX_POS - 1 less its
    /// prompt and control rows and its length guard's frames.
    pub fn positions_left(&self, text: &str) -> Result<usize> {
        let p = self.prompt_tokens(text)?;
        Ok((TALKER_MAX_POS - 1).saturating_sub(p + CONTROL_ROWS_MAX + frame_cap(self.text_tokens(text)?)))
    }

    /// THE KV PREFIX (talker set_kv_reuse): a prefill reuses the rows its input shares with the last one. GPU only.
    pub fn set_kv_reuse(&mut self, on: bool) {
        if let Self::Gpu(g) = self {
            g.talker.set_kv_reuse(on);
        }
    }

    /// An in-context part's words as the text rows take them: the text's own tokens, no template.
    fn icl_text_ids(&self, text: &str) -> Result<Vec<u32>> {
        CONTEXT_TOKENIZES.fetch_add(1, Ordering::Relaxed);
        let text = qwen3_tts::without_template_tokens(text);
        let ids = match self {
            Self::Cpu(tts) => tts.input_ids(&text)?,
            Self::Gpu(g) => g.text.encode(&text)?,
        };
        Ok(ids[ROLE_TOKENS..ids.len() - TAIL_TOKENS].to_vec())
    }

    /// The context's parts as the backends embed them, tokenized, checked against the bound (none: no tokenizer call).
    fn context_ids(&self, ctx: Option<&ReadingContext>) -> Result<ContextIds> {
        let Some(ctx) = ctx.filter(|c| !c.is_empty()) else {
            return Ok(ContextIds::default());
        };
        let (slot, icl) = runs(ctx);
        let mut ids = ContextIds::default();
        for r in slot {
            ids.slot.push(match r {
                Run::Text(t) => {
                    CONTEXT_TOKENIZES.fetch_add(1, Ordering::Relaxed);
                    let text = qwen3_tts::without_template_tokens(&t);
                    IdsPart::Text(match self {
                        Self::Cpu(tts) => tts.context_ids(&text)?,
                        Self::Gpu(g) => g.text.encode_context(&text)?,
                    })
                }
                Run::Frames(f) => IdsPart::Frames(f.to_vec()),
            });
        }
        if let Some((text, frames)) = icl {
            ids.icl = Some((self.icl_text_ids(&text)?, frames));
        }
        if ids.rows() > PREFILL_ROWS_MAX {
            bail!("a reading context of {} rows: at most {PREFILL_ROWS_MAX} (Engine::fit_context)", ids.rows());
        }
        Ok(ids)
    }
}

/// The chat template around the text (qwen3_tts::talker ROLE_TOKENS / TAIL_TOKENS).
const ROLE_TOKENS: usize = qwen3_tts::talker::ROLE_TOKENS;
const TAIL_TOKENS: usize = qwen3_tts::talker::TAIL_TOKENS;
/// Prefill rows a synthesis has beside its prompt tokens, at most: 3 role + (codec controls: think, think_bos, language,
/// think_eos, speaker, then pad) + the text's eos + the start row, less the template's 8 tokens = prompt tokens + 3.
pub const CONTROL_ROWS_MAX: usize = 3;
/// THE MOST PROMPT TOKENS ONE SYNTHESIS TAKES (the worker cuts text by it, worker.rs within_prompt; the target text alone,
/// a context's rows beside it): the largest whose prefill with a full reading context (CONTEXT_MAX_ROWS 160) fits MAX_ROWS
/// (256) AND whose length guard's frames fit the talker's positions after it (TALKER_MAX_POS 1024):
/// (P + 3 + 160) + frame_cap(P - 8) <= 1023 gives 81. Was 224 before the reading context, which already let a long
/// piece's frames run into the position limit (a 216-token piece had 796 frames, 3.7 a token, below the median 3.9): the
/// core's sentences (220 characters) are under it in Latin scripts; a long CJK sentence is cut at a clause mark instead
/// of being cut off mid-word. The test the_longest_piece_and_a_full_context_fit.
pub const MAX_PROMPT_TOKENS: usize = 81;

static CONTEXT_TOKENIZES: AtomicUsize = AtomicUsize::new(0);
/// Reading-context tokenizer calls made in this process (the off law: a request with no context makes none).
pub fn context_tokenizes() -> usize {
    CONTEXT_TOKENIZES.load(Ordering::Relaxed)
}

/// A context's slot parts in model order (consecutive texts joined as one turn's text, a line each).
enum Run<'c> {
    Text(String),
    Frames(&'c [Vec<u32>]),
}

/// The slot runs, and the in-context parts merged (their words joined, their frames in order).
fn runs(ctx: &ReadingContext) -> (Vec<Run<'_>>, Option<(String, Vec<Vec<u32>>)>) {
    let mut out: Vec<Run> = Vec::new();
    let mut icl: Option<(String, Vec<Vec<u32>>)> = None;
    for (_, part) in &ctx.parts {
        match part {
            Part::Text(t) => match out.last_mut() {
                Some(Run::Text(run)) => {
                    run.push('\n');
                    run.push_str(t);
                }
                _ => out.push(Run::Text(t.clone())),
            },
            Part::Codes(c) => out.push(Run::Frames(c)),
            Part::Icl { text, codes } => match &mut icl {
                Some((t, f)) => {
                    t.push(' ');
                    t.push_str(text);
                    f.extend(codes.iter().cloned());
                }
                None => icl = Some((text.clone(), codes.clone())),
            },
        }
    }
    (out, icl)
}

enum IdsPart {
    Text(Vec<u32>),
    Frames(Vec<Vec<u32>>),
}

/// A context ready to embed: the slot's parts (before the role tokens) and the in-context words and frames.
#[derive(Default)]
struct ContextIds {
    slot: Vec<IdsPart>,
    icl: Option<(Vec<u32>, Vec<Vec<u32>>)>,
}

impl ContextIds {
    fn is_empty(&self) -> bool {
        self.slot.is_empty() && self.icl.is_none()
    }
    fn rows(&self) -> usize {
        let slot: usize = self.slot.iter().map(|p| match p {
            IdsPart::Text(ids) => ids.len(),
            IdsPart::Frames(f) => f.len(),
        }).sum();
        slot + self.icl.as_ref().map_or(0, |(t, f)| t.len() + f.len())
    }
    fn bound(&self, prefill_rows: usize) -> Result<()> {
        if self.rows() + prefill_rows > PREFILL_ROWS_MAX {
            bail!("a reading context of {} rows beside a prefill of {prefill_rows}: at most {PREFILL_ROWS_MAX} in all (Engine::fit_context)", self.rows());
        }
        Ok(())
    }
    /// The prompt ids with the in-context words before the text's (ICL), else as given.
    fn with_icl_words(&self, ids: Vec<u32>) -> Vec<u32> {
        match &self.icl {
            Some((words, _)) => {
                let mut out = ids[..ROLE_TOKENS].to_vec();
                out.extend_from_slice(words);
                out.extend_from_slice(&ids[ROLE_TOKENS..]);
                out
            }
            None => ids,
        }
    }
}

/// The GPU prefill of `req`: the context slot's rows first, then the prefill (in-context: the reference's words in the
/// text rows and its frames after the start row: talker prefill_embeds_icl).
/// With the dual-track text (req.streaming_text) the prefill holds the first text token (or, in-context, the text rows
/// over the reference frames) and the rest is returned as THE TEXT TRACK; else the track is empty.
/// Third: THE ORIGIN, the key position of the text's first token on the text track (a dual-track read's alignment is
/// read against it): the prefill's last row, or in-context the overlay's row of the text after the reference's words.
fn gpu_prefill(g: &GpuTts, req: &Request, context: &ContextIds) -> Result<(Vec<f32>, Vec<f32>, i64)> {
    let (embeds, track) = gpu_prefill_rows(g, req, context)?;
    let rows = (embeds.len() / g.talker.shape.hidden()) as i64;
    let origin = match &context.icl {
        Some((words, frames)) if req.streaming_text => rows - 1 - frames.len() as i64 + words.len() as i64,
        _ => rows - 1,
    };
    Ok((embeds, track, origin))
}

fn gpu_prefill_rows(g: &GpuTts, req: &Request, context: &ContextIds) -> Result<(Vec<f32>, Vec<f32>)> {
    let ids = g.text.encode(req.text)?;
    let voice = req.speaker.voice(&g.talker.cfg, req.language)?;
    if context.is_empty() {
        return if req.streaming_text {
            g.talker.prefill_embeds_streaming(&ids, &voice)
        } else {
            Ok((g.talker.prefill_embeds(&ids, &voice)?, Vec::new()))
        };
    }
    // The prompt's rows the prefill holds: all of them, or (dual-track) the first text token's.
    context.bound(if req.streaming_text { ROLE_TOKENS + 1 } else { ids.len() } + CONTROL_ROWS_MAX)?;
    let (embeds, track) = match (&context.icl, req.streaming_text) {
        (Some((words, frames)), false) => (g.talker.prefill_embeds_icl(&ids, &voice, words, frames)?, Vec::new()),
        (None, false) => (g.talker.prefill_embeds(&ids, &voice)?, Vec::new()),
        (Some((words, frames)), true) => g.talker.prefill_embeds_streaming_icl(&ids, &voice, words, frames)?,
        (None, true) => g.talker.prefill_embeds_streaming(&ids, &voice)?,
    };
    if context.slot.is_empty() {
        return Ok((embeds, track));
    }
    let parts: Vec<ContextRows> = context.slot.iter().map(|p| match p {
        IdsPart::Text(ids) => ContextRows::TextIds(ids),
        IdsPart::Frames(f) => ContextRows::Frames(f),
    }).collect();
    let mut pre = g.talker.context_rows(&parts)?;
    pre.extend_from_slice(&embeds);
    Ok((pre, track))
}

/// The CPU core's input: the prompt ids (the in-context words in them), the slot's prefix and the in-context frames.
#[allow(clippy::type_complexity)]
fn cpu_inputs(tts: &Qwen3Tts, text: &str, context: &ContextIds) -> Result<(Vec<u32>, Option<candle_core::Tensor>, Option<candle_core::Tensor>)> {
    let ids = tts.input_ids(text)?;
    if context.is_empty() {
        return Ok((ids, None, None));
    }
    context.bound(ids.len() + CONTROL_ROWS_MAX)?;
    let prefix = if context.slot.is_empty() {
        None
    } else {
        let parts: Vec<qwen3_tts::PrefixPart> = context.slot.iter().map(|p| match p {
            IdsPart::Text(ids) => qwen3_tts::PrefixPart::TextIds(ids),
            IdsPart::Frames(f) => qwen3_tts::PrefixPart::Frames(f),
        }).collect();
        Some(tts.context_prefix(&parts)?)
    };
    let suffix = match &context.icl {
        Some((_, frames)) => Some(tts.context_prefix(&[qwen3_tts::PrefixPart::Frames(frames)])?),
        None => None,
    };
    Ok((context.with_icl_words(ids), prefix, suffix))
}
impl Engine {
    /// The tokens `text` takes in the prompt, the chat template's included (what the GPU prefill bounds: MAX_ROWS).
    pub fn prompt_tokens(&self, text: &str) -> Result<usize> {
        Ok(match self {
            Self::Cpu(tts) => tts.input_ids(text)?.len(),
            Self::Gpu(g) => g.text.encode(text)?.len(),
        })
    }
    /// The 16-code frames `req` makes, undecoded (the CPU-vs-GPU parity over one checkpoint).
    pub fn codes(&mut self, req: &Request) -> Result<Vec<Vec<u32>>> {
        self.restore()?;
        let context = self.context_ids(req.context)?;
        match self {
            Self::Cpu(tts) => {
                if req.streaming_text {
                    bail!("the dual-track text is the GPU engine's");
                }
                let (ids, prefix, suffix) = cpu_inputs(tts, req.text, &context)?;
                let voice = req.speaker.voice(&tts.config, req.language)?;
                let stream = tts.stream_after(prefix, suffix, &ids, &voice, req.options)?;
                stream.frames.collect()
            }
            Self::Gpu(g) => {
                let (embeds, track, _) = gpu_prefill(g, req, &context)?;
                g.talker.set_aligning(false);
                g.talker.frames_with(&embeds, &track, &req.options, req.first_frames, req.chunk_frames)?.collect()
            }
        }
    }
}
/// Frames per text token no ordinary utterance goes past, measured: over the drift runs (2312 utterances, 8 recipes,
/// E:\ml-tools\qwen-tts-rs\quant\drift, E:\ml-tools\batch42\readaloud\length-guard\result.txt) the median is 3.9 and
/// the 99th percentile 7.0 at f16 (8.5 over every recipe); the rambles are 12.9 to 74. 7.0 with a 1.5 margin.
pub const FRAMES_PER_TOKEN_CEILING: f64 = 10.5;
/// Frames every cap has besides: one decode chunk (a short text's pause and breath).
pub const GUARD_SLACK_FRAMES: usize = 12;

/// The most frames a synthesis of `text_tokens` text tokens makes (Engine::speak's length guard). Over the drift
/// runs it stops the 6 rambles (ratios 12.9 to 74) and none of the other 2306 utterances.
pub fn frame_cap(text_tokens: usize) -> usize {
    (text_tokens as f64 * FRAMES_PER_TOKEN_CEILING).ceil() as usize + GUARD_SLACK_FRAMES
}

#[cfg(test)]
mod guard_tests {
    use super::*;
    use crate::talker::MAX_ROWS;

    /// THE BOUND: the longest piece the worker sends (MAX_PROMPT_TOKENS) with a full reading context fits the prefill's
    /// rows, and its length guard's frames fit the talker's positions after it; one token more does not.
    #[test]
    fn the_longest_piece_and_a_full_context_fit() {
        let fits = |p: usize| {
            let rows = p + CONTROL_ROWS_MAX + CONTEXT_MAX_ROWS;
            rows <= MAX_ROWS && rows + frame_cap(p - ROLE_TOKENS - TAIL_TOKENS) <= crate::talker::TALKER_MAX_POS - 1
        };
        assert!(fits(MAX_PROMPT_TOKENS));
        assert!(!fits(MAX_PROMPT_TOKENS + 1));
    }

    /// The drift runs' utterances (frames, text tokens): every ordinary one under its cap, every ramble over it.
    /// OFF COSTS NOTHING, on a real model (the CPU core; run with QWEN_TTS_COMPONENT=<installed voice component>, ignored
    /// otherwise): a speak with no context makes no context tokenizer call and its codes equal a speak with an empty one;
    /// a speak with one tokenizes it.
    #[test]
    #[ignore]
    fn no_context_tokenizes_nothing() {
        let dir = std::path::PathBuf::from(std::env::var("QWEN_TTS_COMPONENT").expect("QWEN_TTS_COMPONENT"));
        let paths = ModelPaths::in_dir(&dir.join("model"), &dir.join("tokenizer.json"));
        let mut e = Engine::load(&Backend::Cpu, &paths, WType::F16).unwrap();
        let empty = ReadingContext::default();
        let req = |context| Request { text: "Hi.", speaker: Speaker::Preset("ryan"), language: "english", options: Options { max_frames: 8, ..Options::shipped(1) }, first_frames: 4, chunk_frames: 12, context, streaming_text: false };
        let before = context_tokenizes();
        let none = e.codes(&req(None)).unwrap();
        let blank = e.codes(&req(Some(&empty))).unwrap();
        assert_eq!(context_tokenizes(), before, "no context, no tokenizer call");
        assert_eq!(none, blank);
        let ctx = context::compose(&[context::ContextTurn::text(context::Role::Listener, "Hello there.")], &context::ContextComposition { listener_turns: 1, ..Default::default() });
        let with = e.codes(&req(Some(&ctx))).unwrap();
        assert!(context_tokenizes() > before);
        assert_eq!(with.len().min(1), 1);
    }

    #[test]
    fn the_cap_stops_the_measured_rambles_and_nothing_else() {
        // The rambles of the drift runs (length-guard\result.txt).
        for (frames, tokens) in [(963, 13), (315, 15), (304, 16), (262, 16), (251, 16), (219, 17)] {
            assert!(frames > frame_cap(tokens), "{frames} frames for {tokens} tokens not stopped");
        }
        // The longest ordinary ones (ratios 10.5 down to 9.4), and the medians.
        for (frames, tokens) in [(136, 13), (134, 13), (141, 14), (152, 16), (104, 11), (132, 14), (51, 13), (62, 16)] {
            assert!(frames <= frame_cap(tokens), "{frames} frames for {tokens} tokens stopped");
        }
    }
}
/// The streaming loop both backends share: pull frames, decode each due group, hand out samples.
fn run(
    t0: Instant,
    mut frames: impl Iterator<Item = Result<Vec<u32>>>,
    dec: &mut dyn StreamDecoder,
    req: &Request,
    aligned: Option<(std::rc::Rc<std::cell::RefCell<Vec<u32>>>, i64)>,
    on_audio: &mut dyn FnMut(&[f32], &[i32]) -> bool,
) -> Result<Report> {
    dec.reset();
    let mut r = Report::default();
    let mut tokens: Vec<i32> = Vec::new();
    let mut pending: Vec<Vec<u32>> = Vec::new();
    let mut samples = 0usize;
    loop {
        let tg = Instant::now();
        let next = frames.next().transpose()?;
        r.generate_s += tg.elapsed().as_secs_f64();
        let finished = next.is_none();
        pending.extend(next);
        let due = if r.chunks == 0 {
            req.first_frames
        } else {
            req.chunk_frames
        };
        if !pending.is_empty() && (finished || pending.len() >= due) {
            let td = Instant::now();
            let block = dec.decode_next(&pending)?;
            let d = td.elapsed().as_secs_f64();
            r.decode_s += d;
            crate::gpu::timed(|t| t.decode_s.push(d));
            // The alignment of these frames (read back with their codes; a frame not read yet repeats the last known).
            tokens.clear();
            if let Some((a, origin)) = &aligned {
                let a = a.borrow();
                for f in r.frames..r.frames + pending.len() {
                    let pos = a.get(f).or(a.last()).map_or(*origin, |&p| p as i64);
                    tokens.push((pos - origin) as i32);
                }
            }
            r.frames += pending.len();
            r.codes.append(&mut pending);
            samples += block.len();
            if r.chunks == 0 {
                r.first_audio_s = t0.elapsed().as_secs_f64();
            }
            r.chunks += 1;
            if !on_audio(&block, &tokens) {
                r.stopped = true;
                break;
            }
        }
        if finished {
            break;
        }
    }
    r.total_s = t0.elapsed().as_secs_f64();
    r.audio_s = samples as f64 / dec.sample_rate() as f64;
    r.timings = crate::gpu::take_timings();
    Ok(r)
}

impl StreamDecoder for GpuCodec {
    fn reset(&mut self) {
        GpuCodec::reset(self)
    }
    fn decode_next(&mut self, frames: &[Vec<u32>]) -> Result<Vec<f32>> {
        GpuCodec::decode_next(self, frames)
    }
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
}

/// This box's model files (the defaults of every command).
pub fn default_paths() -> ModelPaths {
    ModelPaths::in_dir(
        Path::new(r"E:\models\Qwen3-TTS-0.6B-CustomVoice"),
        &PathBuf::from(r"E:\ml-tools\qwen-tts-rs\tokenizer\tokenizer.json"),
    )
}

pub fn write_wav(path: &Path, samples: &[f32], rate: u32) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec)?;
    for s in samples {
        w.write_sample(*s)?;
    }
    w.finalize()?;
    Ok(())
}

/// THE CPU PATH OVER A QUANTISED CHECKPOINT (the read-aloud talker's, the voice input's: qwen3-asr-gpu cpu_model): every
/// tensor of `model_dir`'s model.safetensors as candle f32, the quantised ones
/// (`<name>@<fmt>.<part>`, quant.rs's layout) read with quant.rs `read_weight` and expanded with its one `dequant`,
/// the plain ones (norms, biases) as stored. None for a plain checkpoint (the CPU core maps it itself). The values
/// are the GPU kernels' (both dequantise the same blocks the same way); the CPU then computes in f32.
pub fn dequantised_checkpoint(model_dir: &Path) -> Result<Option<std::collections::HashMap<String, candle_core::Tensor>>> {
    let ckpt = crate::gpu::Ckpt::open(&model_dir.join("model.safetensors"))?;
    let st = ckpt.st()?;
    let names: Vec<String> = st.names().into_iter().map(|n| n.to_string()).collect();
    if !names.iter().any(|n| n.contains('@')) {
        return Ok(None);
    }
    let cpu = candle_core::Device::Cpu;
    let mut out = std::collections::HashMap::new();
    let mut quantised: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for name in &names {
        match name.split_once('@') {
            Some((base, _)) => {
                quantised.insert(base.to_string());
            }
            None => {
                let shape = crate::gpu::shape(&st, name)?;
                let v = crate::gpu::tensor_f32(&st, name)?;
                out.insert(name.clone(), candle_core::Tensor::from_vec(v, shape, &cpu)?);
            }
        }
    }
    for base in quantised {
        let q = crate::quant::read_weight(&st, &base, None, None)?;
        out.insert(base, candle_core::Tensor::from_vec(q.dequant(), (q.n, q.k), &cpu)?);
    }
    Ok(Some(out))
}
