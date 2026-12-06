//! qwen3-tts-gpu: Qwen3-TTS 0.6B on CubeCL over wgpu.
//!
//!   adapters                                  what wgpu sees
//!   parity <vulkan|dx12> <discrete|integrated>         talker + frame graph vs the goldens
//!   parity-codec <api> <kind> <f16|f32>               codec decoder vs the goldens + the streaming law
//!   speak --backend gpu-wgpu:<api>:<kind>|cpu --text T [--speaker ryan --language english
//!         --seed N (default 1; "greedy" for greedy) --first 4 --chunk 12 --codec f16|f32
//!         --out file.wav --repeat N --max-frames N]   text -> streamed WAV, one JSON line per run

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use cubecl::Device;
use cubecl::device::WgpuDeviceKind;
use qwen3_tts::{Options, SHIPPED_MAX_FRAMES};
use qwen3_tts_gpu::engine::{
    Backend, Engine, Request, Speaker, default_paths, wgpu_device, write_wav,
};
use qwen3_tts_gpu::gemm::WType;
use qwen3_tts_gpu::gpu::peak_working_set_mib;
use qwen3_tts_gpu::quant::{Recipe, write_quantized};
use qwen3_tts_gpu::{parity, qeval};

fn adapters() {
    let kinds = [
        (
            "discrete",
            WgpuDeviceKind::DiscreteGpu as fn(usize) -> WgpuDeviceKind,
        ),
        ("integrated", WgpuDeviceKind::IntegratedGpu),
    ];
    for api in ["vulkan", "dx12"] {
        for (label, kind) in kinds {
            for index in 0..4 {
                let d = match api {
                    "vulkan" => Device::vulkan(kind(index)),
                    _ => Device::dx12(kind(index)),
                };
                match d {
                    Ok(d) => println!(
                        "{api} {label}[{index}]: {}",
                        d.client().properties().identity.name
                    ),
                    Err(_) => break,
                }
            }
        }
    }
}

fn weights(s: &str) -> Result<WType> {
    Ok(match s {
        "f16" => WType::F16,
        "f32" => WType::F32,
        other => bail!("weights {other}: f16 | f32"),
    })
}

fn speak(args: &[String]) -> Result<()> {
    let mut backend = Backend::parse("gpu-wgpu")?;
    let (mut text, mut speaker, mut language) =
        (String::new(), "ryan".to_string(), "english".to_string());
    let (mut seed, mut first, mut chunk, mut repeat, mut max_frames) =
        (Some(1u64), 4usize, 12usize, 1usize, SHIPPED_MAX_FRAMES);
    let mut codec = WType::F16;
    let mut out: Option<PathBuf> = None;
    let mut paths = default_paths();
    let mut recipe: Option<Recipe> = None;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let v = it.next().with_context(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--backend" => backend = Backend::parse(v)?,
            "--text" => text = v.clone(),
            "--speaker" => speaker = v.clone(),
            "--language" => language = v.clone(),
            "--seed" => {
                seed = if v == "greedy" {
                    None
                } else {
                    Some(v.parse()?)
                }
            }
            "--first" => first = v.parse()?,
            "--chunk" => chunk = v.parse()?,
            "--codec" => codec = weights(v)?,
            "--out" => out = Some(v.into()),
            "--repeat" => repeat = v.parse()?,
            "--max-frames" => max_frames = v.parse()?,
            "--recipe" => recipe = Some(Recipe::load(Path::new(v))?),
            "--model-dir" => paths.model_dir = v.into(),
            _ => bail!("unknown flag {flag}"),
        }
    }
    if text.is_empty() {
        bail!("--text is required");
    }
    let t_load = std::time::Instant::now();
    let mut engine = Engine::load_with(&backend, &paths, codec, recipe.as_ref())?;
    let load_s = t_load.elapsed().as_secs_f64();
    let options = match seed {
        Some(s) => Options {
            max_frames,
            ..Options::shipped(s)
        },
        None => Options::greedy(max_frames),
    };
    let req = Request {
        text: &text,
        speaker: Speaker::Preset(&speaker),
        language: &language,
        options,
        first_frames: first,
        chunk_frames: chunk,
        context: None, streaming_text: false,
    };
    for run in 0..repeat {
        let mut samples = Vec::new();
        let r = engine.speak(&req, &mut |block| {
            samples.extend_from_slice(block);
            true
        })?;
        if run + 1 == repeat
            && let Some(path) = &out
        {
            write_wav(path, &samples, engine.sample_rate())?;
        }
        let rms = (samples.iter().map(|v| (*v as f64).powi(2)).sum::<f64>()
            / samples.len().max(1) as f64)
            .sqrt();
        let peak = samples.iter().fold(0f32, |m, v| m.max(v.abs()));
        println!(
            "{}",
            serde_json::json!({
                "run": run, "backend": format!("{backend:?}"), "device": engine.device_name(), "codec_weights": format!("{codec:?}"),
                "text": text, "speaker": speaker, "frames": r.frames, "audio_s": r.audio_s, "load_s": load_s,
                "first_audio_s": r.first_audio_s, "generate_s": r.generate_s, "decode_s": r.decode_s, "total_s": r.total_s,
                "rtf": (r.generate_s + r.decode_s) / r.audio_s, "generate_ms_per_frame": r.generate_s * 1e3 / r.frames.max(1) as f64,
                "decode_rtf": r.decode_s / r.audio_s, "chunks": r.chunks, "first_frames": first, "chunk_frames": chunk,
                "rms": rms, "peak": peak, "model_dir": paths.model_dir.display().to_string(),
                "recipe": recipe.as_ref().map(|r| r.to_json()), "peak_working_set_mib": peak_working_set_mib(),
                "out": out.as_ref().map(|p| p.display().to_string()),
            })
        );
    }
    Ok(())
}

/// speak-batch <backend> <manifest.json> [--recipe R | --model-dir D]: one load, many utterances.
/// Manifest: [{"text","speaker","language","seed","out"}, ...]; one JSON line per item.
fn speak_batch(args: &[String]) -> Result<()> {
    let backend = Backend::parse(&args[0])?;
    let items: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(&args[1])?)?;
    let mut paths = default_paths();
    let mut recipe: Option<Recipe> = None;
    let mut it = args[2..].iter();
    while let Some(flag) = it.next() {
        let v = it.next().with_context(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--recipe" => recipe = Some(Recipe::load(Path::new(v))?),
            "--model-dir" => paths.model_dir = v.into(),
            _ => bail!("unknown flag {flag}"),
        }
    }
    let t_load = std::time::Instant::now();
    let mut engine = Engine::load_with(&backend, &paths, WType::F16, recipe.as_ref())?;
    let load_s = t_load.elapsed().as_secs_f64();
    for item in items {
        let s = |k: &str| item[k].as_str().unwrap_or_default().to_string();
        let seed = item["seed"].as_u64().unwrap_or(1);
        let req = Request {
            text: &s("text"),
            speaker: qwen3_tts_gpu::engine::Speaker::Preset(&s("speaker")),
            language: &s("language"),
            options: Options {
                max_frames: 1000,
                ..Options::shipped(seed)
            },
            first_frames: 4,
            chunk_frames: 12,
            context: None, streaming_text: false,
        };
        let mut samples = Vec::new();
        let r = engine.speak(&req, &mut |b| {
            samples.extend_from_slice(b);
            true
        })?;
        write_wav(Path::new(&s("out")), &samples, engine.sample_rate())?;
        println!(
            "{}",
            serde_json::json!({"out": s("out"), "frames": r.frames, "audio_s": r.audio_s, "first_audio_s": r.first_audio_s,
            "rtf": (r.generate_s + r.decode_s) / r.audio_s, "generate_ms_per_frame": r.generate_s * 1e3 / r.frames.max(1) as f64,
            "load_s": load_s, "device": engine.device_name()})
        );
    }
    Ok(())
}

fn main() -> Result<()> {
    // The generated-shader cache (kernel_cache.rs) for this dev binary's runs (parity with a cold, warm or corrupt cache).
    if let Ok(dir) = std::env::var("QWEN_TTS_KERNEL_CACHE") {
        let _ = qwen3_tts_gpu::kernel_cache::DiskKernelCache::install(Path::new(&dir), "qwen3-tts-gpu dev");
    }
    // One frame is ~700 launches; let the stream batch them into one submission.
    if std::env::var("CUBECL_WGPU_MAX_TASKS").is_err() {
        // SAFETY: set before any thread or device exists.
        unsafe { std::env::set_var("CUBECL_WGPU_MAX_TASKS", "4096") };
    }
    let args: Vec<String> = std::env::args().collect();
    let ok = match args.get(1).map(String::as_str) {
        // cpu-gpu <component dir> <api> <kind>: greedy codes of a short sentence on the CPU core and on the GPU,
        // both over the same (quantised) checkpoint; exact equality expected (step 1 tolerances: greedy codes exact).
        Some("cpu-gpu") => {
            let dir = Path::new(&args[2]);
            let paths = qwen3_tts::ModelPaths::in_dir(&dir.join("model"), &dir.join("tokenizer.json"));
            let req = Request {
                text: "Hello, this is a short test of the read aloud voice.",
                speaker: qwen3_tts_gpu::engine::Speaker::Preset("ryan"),
                language: "english",
                options: Options::greedy(SHIPPED_MAX_FRAMES),
                first_frames: 4,
                chunk_frames: 12,
                context: None, streaming_text: false,
            };
            let t0 = std::time::Instant::now();
            let cpu = Engine::load(&Backend::Cpu, &paths, WType::F16)?.codes(&req)?;
            let cpu_s = t0.elapsed().as_secs_f64();
            let gpu = Engine::load(&Backend::parse(&format!("gpu-wgpu:{}:{}", args[3], args[4]))?, &paths, WType::F16)?.codes(&req)?;
            let first_diff = cpu.iter().zip(&gpu).position(|(a, b)| a != b);
            let same = cpu == gpu;
            println!("{}", serde_json::json!({"cpu_frames": cpu.len(), "gpu_frames": gpu.len(), "first_diff": first_diff, "exact": same, "cpu_s": cpu_s}));
            same
        }
        // load --api vulkan|dx12 --busy <0..1> [--batch-ms 20 --seconds 60]: THE LOAD GENERATOR (load.rs).
        Some("load") => {
            let (mut api, mut busy, mut batch_ms, mut seconds) = ("vulkan".to_string(), 1.0f64, 20.0f64, 60.0f64);
            let mut it = args[2..].iter();
            while let Some(flag) = it.next() {
                let v = it.next().context("load: a flag without its value")?;
                match flag.as_str() {
                    "--api" => api = v.clone(),
                    "--busy" => busy = v.parse()?,
                    "--batch-ms" => batch_ms = v.parse()?,
                    "--seconds" => seconds = v.parse()?,
                    other => bail!("load: unknown flag {other}"),
                }
            }
            let device = wgpu_device(&api, "discrete")?;
            qwen3_tts_gpu::load::run(&qwen3_tts_gpu::gpu::Gpu::new(device.client()), busy, batch_ms, seconds)?;
            true
        }
        Some("adapters") => {
            adapters();
            true
        }
        // NEURAEDIT KPROBE (copy only): kfloor <out.jsonl> <rounds> <cubes,...>: the per-dispatch floor (kfloor.rs).
        Some("kfloor") => {
            let device = wgpu_device("vulkan", "discrete")?;
            let gpu = qwen3_tts_gpu::gpu::Gpu::new(device.client());
            for c in args[4].split(',') {
                qwen3_tts_gpu::kfloor::run(&gpu, c.parse()?, 684, args[3].parse()?, Path::new(&args[2]))?;
            }
            true
        }
        // NEURAEDIT N2 (copy only): mvbench <out.jsonl> <all|old;R,W,RED,U;...> <f16,q8_0,q4k> <shape,...|all> <launches> <rounds>
        Some("mvbench") => {
            use qwen3_tts_gpu::mv2::{SHAPES, Variant};
            let device = wgpu_device("vulkan", "discrete")?;
            let gpu = qwen3_tts_gpu::gpu::Gpu::new(device.client());
            let mut variants: Vec<Option<Variant>> = vec![None];
            if args[3] == "all" {
                for r in [1, 2, 4, 8] {
                    for w in [32, 64, 128, 256] {
                        for red in [0u32, 1, 2] {
                            for u in [1, 2, 4] {
                                variants.push(Some(Variant { r, w, red, u }));
                            }
                        }
                    }
                }
            } else {
                for s in args[3].split(';').filter(|s| *s != "old") {
                    variants.push(Some(Variant::parse(s).with_context(|| format!("variant {s}"))?));
                }
            }
            let fmts: Vec<qwen3_tts_gpu::quant::Fmt> =
                args[4].split(',').map(qwen3_tts_gpu::quant::Fmt::parse).collect::<Result<_>>()?;
            let shapes: Vec<&str> = if args[5] == "all" { SHAPES.iter().map(|s| s.0).collect() } else { args[5].split(',').collect() };
            qwen3_tts_gpu::mv2::bench(&gpu, Path::new(&args[2]), &variants, &fmts, &shapes, args[6].parse()?, args[7].parse()?)?;
            true
        }
        // NEURAEDIT N2 (copy only): kref <api> <model dir> <out.safetensors>: qeval's reference on another model dir (run it
        // under NEURAWEAVE_MV=old); kcmp <api> <model dir> <ref.safetensors> <out.json>: this process's kernel against it.
        Some("kref") => {
            let mut paths = default_paths();
            paths.model_dir = args[3].clone().into();
            qeval::reference(&wgpu_device(&args[2], "discrete")?, &paths, Path::new(&args[4]), false)?;
            true
        }
        Some("kcmp") => {
            qwen3_tts_gpu::kexact::compare(&wgpu_device(&args[2], "discrete")?, Path::new(&args[3]), Path::new(&args[4]), Path::new(&args[5]))?;
            true
        }
        Some("parity") => parity::talker(
            &wgpu_device(&args[2], &args[3])?,
            &format!("{} {}", args[2], args[3]),
        )?,
        Some("parity-codec") => parity::codec(
            &wgpu_device(&args[2], &args[3])?,
            &format!("{} {}", args[2], args[3]),
            weights(&args[4])?,
        )?,
        Some("speak") => {
            speak(&args[2..])?;
            true
        }
        Some("speak-batch") => {
            speak_batch(&args[2..])?;
            true
        }
        // parity-quant <api> <kind> <recipe.json>: free-running greedy vs the goldens
        Some("parity-quant") => parity::quant_free_run(
            &wgpu_device(&args[2], &args[3])?,
            &args[4],
            &Recipe::load(Path::new(&args[4]))?,
        )?,
        // quantize <recipe.json> <out dir> [<source model dir>]: the talker checkpoint written under the recipe.
        Some("quantize") => {
            let recipe = Recipe::load(Path::new(&args[2]))?;
            let out = Path::new(&args[3]);
            std::fs::create_dir_all(out)?;
            let src = args.get(4).map_or_else(|| default_paths().model_dir, |d| d.into());
            let t0 = std::time::Instant::now();
            let (bytes, counts) = write_quantized(
                &src.join("model.safetensors"),
                &out.join("model.safetensors"),
                &recipe,
            )?;
            std::fs::copy(src.join("config.json"), out.join("config.json"))?;
            std::fs::write(
                out.join("recipe.json"),
                serde_json::to_string_pretty(&recipe.to_json())?,
            )?;
            println!(
                "{}",
                serde_json::json!({"out": out.display().to_string(), "bytes": bytes, "weights_by_format": counts, "seconds": t0.elapsed().as_secs_f64()})
            );
            true
        }
        // reference <api> <kind> <out.safetensors> [taps]
        Some("reference") => {
            qeval::reference(
                &wgpu_device(&args[2], &args[3])?,
                &default_paths(),
                Path::new(&args[4]),
                args.get(5).is_some_and(|a| a == "taps"),
            )?;
            true
        }
        // eval-serve <api> <kind> <ref.safetensors> <work dir> [idle seconds]
        Some("eval-serve") => {
            let mut ev = qeval::Evaluator::new(
                wgpu_device(&args[2], &args[3])?,
                default_paths(),
                Path::new(&args[4]),
            )?;
            let idle = args.get(6).map_or(Ok(600.0), |a| a.parse())?;
            qeval::serve(&mut ev, Path::new(&args[5]), idle)?;
            true
        }
        _ => bail!(
            "usage: adapters | parity <api> <kind> | parity-codec <api> <kind> <f16|f32> | speak --backend ... --text ..."
        ),
    };
    if !ok {
        std::process::exit(1);
    }
    Ok(())
}
