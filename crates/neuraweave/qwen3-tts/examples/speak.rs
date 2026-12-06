//! Text to a WAV file, decoding as frames arrive, with the numbers that matter for read-aloud.
//!
//!   cargo run -p qwen3-tts --release --example speak -- --text "Hello there." --out hello.wav
//!
//! Options: --speaker ryan --language english --device cpu|cuda --seed N (sampled; default greedy)
//! --first-frames 4 (frames before the first decode) --chunk-frames 12 (frames per later decode)
//! --max-frames N (stop without end-of-speech; greedy decoding can fail to stop)
//! --model-dir <dir> --tokenizer <tokenizer.json>. Prints one JSON line of measurements.

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use candle_core::Device;
use qwen3_tts::codec::LEFT_CONTEXT_FRAMES;
use qwen3_tts::{ModelPaths, Options, Qwen3Tts, SHIPPED_MAX_FRAMES};

/// Frames between progress lines on stderr.
const PROGRESS_EVERY: usize = 25;

struct Args {
    text: String,
    speaker: String,
    language: String,
    out: PathBuf,
    device: String,
    seed: Option<u64>,
    first_frames: usize,
    chunk_frames: usize,
    max_frames: usize,
    model_dir: PathBuf,
    tokenizer: PathBuf,
}

fn parse() -> Result<Args> {
    let mut a = Args {
        text: String::new(),
        speaker: "ryan".into(),
        language: "english".into(),
        out: "out.wav".into(),
        device: "cpu".into(),
        seed: None,
        first_frames: 4,
        chunk_frames: 12,
        max_frames: SHIPPED_MAX_FRAMES,
        model_dir: r"E:\models\Qwen3-TTS-0.6B-CustomVoice".into(),
        tokenizer: r"E:\ml-tools\qwen-tts-rs\tokenizer\tokenizer.json".into(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let value = it.next().with_context(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--text" => a.text = value,
            "--speaker" => a.speaker = value,
            "--language" => a.language = value,
            "--out" => a.out = value.into(),
            "--device" => a.device = value,
            "--seed" => a.seed = Some(value.parse()?),
            "--first-frames" => a.first_frames = value.parse()?,
            "--chunk-frames" => a.chunk_frames = value.parse()?,
            "--max-frames" => a.max_frames = value.parse()?,
            "--model-dir" => a.model_dir = value.into(),
            "--tokenizer" => a.tokenizer = value.into(),
            _ => bail!("unknown flag {flag}"),
        }
    }
    if a.text.is_empty() {
        bail!("--text is required");
    }
    Ok(a)
}

#[cfg(windows)]
fn peak_working_set_mib() -> f64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: a valid pseudo-handle and a correctly sized, writable struct.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    if ok == 0 {
        f64::NAN
    } else {
        c.PeakWorkingSetSize as f64 / (1024.0 * 1024.0)
    }
}

#[cfg(not(windows))]
fn peak_working_set_mib() -> f64 {
    f64::NAN
}

fn main() -> Result<()> {
    let args = parse()?;
    let device = match args.device.as_str() {
        "cpu" => Device::Cpu,
        "cuda" => Device::new_cuda(0)?,
        other => bail!("unknown device {other}"),
    };
    let t_load = Instant::now();
    let mut tts = Qwen3Tts::load(
        &ModelPaths::in_dir(&args.model_dir, &args.tokenizer),
        &device,
    )?;
    let load_s = t_load.elapsed().as_secs_f64();

    let options = match args.seed {
        Some(seed) => Options {
            max_frames: args.max_frames,
            ..Options::shipped(seed)
        },
        None => Options::greedy(args.max_frames),
    };
    let t0 = Instant::now();
    let ids = tts.input_ids(&args.text)?;
    let voice = tts.voice(&args.speaker, &args.language)?;
    let mut frames = Vec::new();
    let mut samples = Vec::new();
    let mut decoded = 0;
    let mut first_audio_s = None;
    let mut decode_s = 0.0;
    let stream = tts.stream(&ids, &voice, options)?;
    let (mut source, codec) = (stream.frames, stream.codec);
    loop {
        let next = source.next().transpose()?;
        let finished = next.is_none();
        frames.extend(next);
        if frames.len() % PROGRESS_EVERY == 0 && !finished {
            eprintln!(
                "{} frames at {:.1} s",
                frames.len(),
                t0.elapsed().as_secs_f64()
            );
        }
        let due = if decoded == 0 {
            args.first_frames
        } else {
            args.chunk_frames
        };
        if frames.len() > decoded && (finished || frames.len() - decoded >= due) {
            let t = Instant::now();
            samples.extend(codec.decode_span(
                &frames,
                decoded,
                frames.len(),
                LEFT_CONTEXT_FRAMES,
            )?);
            decode_s += t.elapsed().as_secs_f64();
            first_audio_s.get_or_insert(t0.elapsed().as_secs_f64());
            decoded = frames.len();
        }
        if finished {
            break;
        }
    }
    drop(source);
    let total_s = t0.elapsed().as_secs_f64();
    let gen_s = total_s - decode_s;
    let per_frame_gen = gen_s / frames.len().max(1) as f64;
    let reference = tts.codec.decode(&frames)?;
    let stream_vs_whole = samples
        .iter()
        .zip(&reference)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);

    let rate = tts.codec.sample_rate;
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(&args.out, spec)?;
    for s in &samples {
        w.write_sample(*s)?;
    }
    w.finalize()?;
    let audio_s = samples.len() as f64 / rate as f64;
    println!(
        "{}",
        serde_json::json!({
            "device": args.device, "frames": frames.len(), "audio_s": audio_s, "load_s": load_s,
            "generate_s": gen_s, "decode_s": decode_s, "total_s": total_s,
            "rtf": (gen_s + decode_s) / audio_s, "talker_frame_ms": per_frame_gen * 1e3,
            "first_audio_s": first_audio_s, "first_frames": args.first_frames, "chunk_frames": args.chunk_frames,
            "stream_vs_whole_max_abs": stream_vs_whole, "peak_working_set_mib": peak_working_set_mib(),
            "threads": candle_core::utils::get_num_threads(), "out": args.out,
        })
    );
    Ok(())
}
