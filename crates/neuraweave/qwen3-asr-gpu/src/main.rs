//! qwen3-asr-gpu: Qwen3-ASR-0.6B on CubeCL over wgpu, and the same commands on the candle CPU core.
//!
//!   adapters                                   what wgpu sees
//!   parity --backend B [--cases a,b]           vs the goldens (E:\ml-tools\batch42\stt\golden)
//!   transcribe --backend B --wav F [--language L] [--repeat N]     one JSON line per run
//!   bench --backend B --set S.jsonl [--out F]  WER/CER + RTF over a set (one JSON line per clip)
//!   stream --backend B --wav F [--update S] [--realtime 1] [--lead S]   VAD + partials + finals
//!   dictate-sim --backend B --set S --arms A --out F   the dictation engines on a simulated live clock (dictate_sim.rs)
//!   quantize --recipe R.json --out DIR          a checkpoint under a recipe (f16 | q8_0 | q4k per tensor)
//!   qeval --backend B --set S.jsonl --recipes a.json,b.json [--wer 1] --out F.jsonl
//!                                              teacher-forced KL / argmax agreement vs f16, + WER/CER
//! B = cpu | gpu:<vulkan|dx12>:<discrete|integrated>. Every GPU command takes --model-dir D (a
//! converted checkpoint) and --recipe R.json (a plain checkpoint quantised at load).

mod dictate_sim;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use cubecl::Device;
use cubecl::device::WgpuDeviceKind;
use qwen3_asr::stream::{Event, Stream, StreamConfig};
use qwen3_asr::vad::{Detector, EnergyDetector, FRAME};
use qwen3_asr::{AsrModel, AsrPaths, Recognizer, Request};
use qwen3_asr_gpu::model::{GpuAsr, wgpu_device};
use qwen3_asr_gpu::{load_wav16k, score};
use qwen3_tts_gpu::gpu::{Ckpt, peak_working_set_mib, rel, tensor_f32, tensor_i64};
use qwen3_tts_gpu::quant::{Fmt, Recipe, write_quantized_except};
use qwen3_tts_gpu::stack::QCache;
use serde_json::json;

const GOLDEN: &str = r"E:\ml-tools\batch42\stt\golden";

enum Backend {
    Cpu(Box<AsrModel>),
    Gpu(Box<GpuAsr>),
}

type Flags = std::collections::HashMap<String, String>;

/// The model paths and recipe of a command's flags (--model-dir, --recipe).
fn paths_of(f: &Flags) -> Result<(AsrPaths, Option<Recipe>)> {
    let mut paths = AsrPaths::default_paths();
    if let Some(d) = f.get("model-dir") {
        paths.model_dir = d.into();
    }
    let recipe = f
        .get("recipe")
        .map(|r| Recipe::load(Path::new(r)))
        .transpose()?;
    Ok((paths, recipe))
}

impl Backend {
    fn load(spec: &str) -> Result<(Self, String)> {
        Self::load_flags(spec, &Flags::new())
    }
    fn load_flags(spec: &str, f: &Flags) -> Result<(Self, String)> {
        let (paths, recipe) = paths_of(f)?;
        if spec == "cpu" {
            // A quantised checkpoint dequantised for the CPU core (qwen3_asr_gpu::cpu_model, the voice input's own path).
            let m = qwen3_asr_gpu::cpu_model(&paths)?;
            return Ok((Self::Cpu(Box::new(m)), "cpu (candle f32)".into()));
        }
        let parts: Vec<&str> = spec.split(':').collect();
        let [_, api, kind] = parts.as_slice() else {
            bail!("backend {spec}: cpu | gpu:<vulkan|dx12>:<discrete|integrated>")
        };
        let d = wgpu_device(api, kind)?;
        let m = GpuAsr::load_with(&d, &paths, recipe.as_ref(), None)?;
        let name = m.gpu.name();
        Ok((Self::Gpu(Box::new(m)), name))
    }
    fn rec(&mut self) -> &mut dyn Recognizer {
        match self {
            Self::Cpu(m) => m.as_mut(),
            Self::Gpu(m) => m.as_mut(),
        }
    }
}

fn argmax(v: &[f32]) -> usize {
    let mut best = 0;
    for (i, x) in v.iter().enumerate() {
        if *x > v[best] {
            best = i;
        }
    }
    best
}

fn flags(args: &[String]) -> Result<std::collections::HashMap<String, String>> {
    let mut m = std::collections::HashMap::new();
    let mut it = args.iter();
    while let Some(f) = it.next() {
        let v = it.next().with_context(|| format!("{f} needs a value"))?;
        m.insert(f.trim_start_matches("--").to_string(), v.clone());
    }
    Ok(m)
}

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

fn golden_meta(case: &str) -> Result<serde_json::Value> {
    let s = std::fs::read_to_string(Path::new(GOLDEN).join(format!("{case}.json")))?;
    Ok(serde_json::from_str(&s)?)
}

/// GPU parity: the encoder from the golden's mel, the prefill logits and the whole greedy decode
/// from its 16 kHz samples. Tolerances: E:\ml-tools\batch42\stt\tolerances.md.
fn parity(f: &std::collections::HashMap<String, String>) -> Result<()> {
    let spec = f
        .get("backend")
        .map_or("gpu:vulkan:discrete", String::as_str);
    let (mut b, name) = Backend::load_flags(spec, f)?;
    let Backend::Gpu(m) = &mut b else {
        bail!("parity here is the GPU's (the CPU's is cargo test --test parity)")
    };
    let cases: Vec<String> = f
        .get("cases")
        .map(|c| c.split(',').map(str::to_string).collect())
        .unwrap_or_else(|| {
            [
                "en_libri",
                "en_long",
                "en_tts",
                "ja_tts",
                "ja_forced",
                "ja_short",
            ]
            .map(String::from)
            .to_vec()
        });
    let mut fails = 0;
    for case in &cases {
        let file = Path::new(GOLDEN).join(format!("{case}.safetensors"));
        if !file.exists() {
            println!("{case}: no golden");
            continue;
        }
        let ck = Ckpt::open(&file)?;
        let st = ck.st()?;
        let meta = golden_meta(case)?;
        let wav = tensor_f32(&st, "wav16k")?;
        let gmel = tensor_f32(&st, "mel")?;
        let frames = st.tensor("mel")?.shape()[1];
        let stem = m.stem(&gmel, frames)?;
        let stem_rel = rel(&stem, &tensor_f32(&st, "layer0_in")?);
        let feats = m.audio_features(&gmel, frames)?;
        let feat_rel = rel(&feats, &tensor_f32(&st, "audio_features")?);
        let req = Request {
            language: meta["language"].as_str().map(str::to_string),
            max_new_tokens: Some(512),
            ..Request::default()
        };
        let (ids, logits) = m.prefill_logits(&wav, &req)?;
        let gids = tensor_i64(&st, "input_ids")?;
        let ids_ok = ids.iter().map(|&v| v as i64).eq(gids.iter().copied());
        let logit_rel = rel(&logits, &tensor_f32(&st, "prefill_logits")?);
        let gl = tensor_f32(&st, "prefill_logits")?;
        let t = m.transcribe(&wav, &req)?;
        let golden_tokens: Vec<i64> = tensor_i64(&st, "generated")?
            .into_iter()
            .take_while(|&v| v != 151643 && v != 151645)
            .collect();
        let tokens_ok = t
            .tokens
            .iter()
            .map(|&v| v as i64)
            .eq(golden_tokens.iter().copied());
        let first_diff = t
            .tokens
            .iter()
            .zip(&golden_tokens)
            .position(|(a, b)| *a as i64 != *b);
        let raw_ok = t.raw == meta["raw"].as_str().unwrap_or_default();
        let ok =
            ids_ok && stem_rel < 5e-3 && feat_rel < 3e-2 && logit_rel < 3e-2 && tokens_ok && raw_ok;
        fails += usize::from(!ok);
        println!(
            "{}",
            json!({
                "case": case, "device": name, "ok": ok, "stem_rel": stem_rel, "features_rel": feat_rel,
                "ids": ids_ok, "logits_rel": logit_rel, "top1_same": argmax(&logits) == argmax(&gl),
                "tokens_same": tokens_ok, "tokens": t.tokens.len(), "golden_tokens": golden_tokens.len(),
                "first_diff": first_diff, "raw_same": raw_ok, "raw": t.raw, "stop": format!("{:?}", t.stop),
            })
        );
    }
    if fails > 0 {
        bail!("{fails} case(s) out of tolerance");
    }
    Ok(())
}

/// cpu-gpu --model-dir <dir> --wav <clip> [--api vulkan] [--kind discrete]: greedy tokens of the clip on the CPU
/// recognizer and on the GPU one over the same checkpoint (qwen3_asr_gpu::cpu_gpu); exact equality expected.
fn cpu_gpu(f: &Flags) -> Result<()> {
    let (paths, _) = paths_of(f)?;
    let wav = load_wav16k(Path::new(f.get("wav").context("--wav")?))?;
    let api = f.get("api").map_or("vulkan", String::as_str);
    let kind = f.get("kind").map_or("discrete", String::as_str);
    let p = qwen3_asr_gpu::cpu_gpu(&paths, api, kind, &wav)?;
    println!("{}", json!({"cpu_tokens": p.cpu.len(), "gpu_tokens": p.gpu.len(), "first_diff": p.first_diff(), "exact": p.exact(), "cpu_s": p.cpu_s, "cpu": p.cpu_text, "gpu": p.gpu_text}));
    if !p.exact() {
        bail!("CPU and GPU tokens differ");
    }
    Ok(())
}

fn transcribe(f: &std::collections::HashMap<String, String>) -> Result<()> {
    let spec = f.get("backend").context("--backend")?;
    let wav_path = PathBuf::from(f.get("wav").context("--wav")?);
    let repeat: usize = f.get("repeat").map_or(Ok(1), |v| v.parse())?;
    let t0 = Instant::now();
    let (mut b, name) = Backend::load_flags(spec, f)?;
    let load_s = t0.elapsed().as_secs_f64();
    let wav = load_wav16k(&wav_path)?;
    let audio_s = wav.len() as f64 / 16_000.0;
    let req = Request {
        language: f.get("language").cloned(),
        ..Request::default()
    };
    for run in 1..=repeat {
        let t = Instant::now();
        let tr = b.rec().transcribe(&wav, &req)?;
        let total = t.elapsed().as_secs_f64();
        println!(
            "{}",
            json!({
                "run": run, "device": name, "wav": wav_path, "audio_s": audio_s, "load_s": load_s,
                "total_s": total, "rtf": total / audio_s, "mel_s": tr.timing.mel_s,
                "encoder_s": tr.timing.encoder_s, "prefill_s": tr.timing.prefill_s,
                "decode_s": tr.timing.decode_s, "tokens": tr.tokens.len(),
                "ms_per_token": 1000.0 * tr.timing.decode_s / tr.tokens.len().max(1) as f64,
                "audio_tokens": tr.audio_tokens, "prompt_tokens": tr.prompt_tokens,
                "stop": format!("{:?}", tr.stop), "language": tr.parsed.language, "text": tr.parsed.text,
                "peak_working_set_mib": peak_working_set_mib(),
            })
        );
    }
    Ok(())
}

fn bench(f: &std::collections::HashMap<String, String>) -> Result<()> {
    let spec = f.get("backend").context("--backend")?;
    let set = std::fs::read_to_string(f.get("set").context("--set")?)?;
    let (mut b, name) = Backend::load_flags(spec, f)?;
    let mut out: Box<dyn Write> = match f.get("out") {
        Some(p) => Box::new(std::fs::File::create(p)?),
        None => Box::new(std::io::stdout()),
    };
    let (mut errs, mut refs, mut audio, mut compute) = (
        std::collections::BTreeMap::<String, (usize, usize)>::new(),
        0usize,
        0f64,
        0f64,
    );
    let mut warm = false;
    for line in set.lines().filter(|l| !l.trim().is_empty()) {
        let item: serde_json::Value = serde_json::from_str(line)?;
        let wav = load_wav16k(Path::new(item["audio"].as_str().context("audio")?))?;
        let reference = item["text"].as_str().unwrap_or_default();
        let lang = item["language"].as_str().unwrap_or("English").to_string();
        let req = Request::default();
        if !warm {
            b.rec().transcribe(&wav, &req)?;
            warm = true;
        }
        let t = Instant::now();
        let tr = b.rec().transcribe(&wav, &req)?;
        let s = t.elapsed().as_secs_f64();
        let (e, n) = score::errors(reference, &tr.parsed.text, &lang);
        let entry = errs.entry(lang.clone()).or_default();
        entry.0 += e;
        entry.1 += n;
        refs += n;
        let secs = wav.len() as f64 / 16_000.0;
        audio += secs;
        compute += s;
        writeln!(
            out,
            "{}",
            json!({
                "id": item.get("id").or(item.get("audio")), "language": lang, "detected": tr.parsed.language,
                "errors": e, "ref_units": n, "rate": e as f64 / n.max(1) as f64, "audio_s": secs,
                "compute_s": s, "rtf": s / secs, "stop": format!("{:?}", tr.stop), "mel_s": tr.timing.mel_s, "encoder_s": tr.timing.encoder_s, "prefill_s": tr.timing.prefill_s, "decode_s": tr.timing.decode_s, "tokens": tr.tokens.len(),
                "reference": reference, "hypothesis": tr.parsed.text,
            })
        )?;
    }
    let per: serde_json::Map<String, serde_json::Value> = errs
        .iter()
        .map(|(l, (e, n))| {
            (
                l.clone(),
                json!({"errors": e, "units": n, "rate": *e as f64 / (*n).max(1) as f64}),
            )
        })
        .collect();
    let summary = json!({
        "summary": true, "device": name, "clips_audio_s": audio, "compute_s": compute,
        "rtf": compute / audio, "error_rates": per, "ref_units": refs,
        "peak_working_set_mib": peak_working_set_mib(),
    });
    writeln!(out, "{summary}")?;
    println!("{summary}");
    Ok(())
}

/// Streams a WAV in 100 ms chunks (paced in real time with --realtime 1) through the VAD and the
/// recognizer; prints every event with its wall time, and the first-words latency: from the first
/// speech frame's audio being fed to the first event with text.
fn stream(f: &std::collections::HashMap<String, String>) -> Result<()> {
    let spec = f.get("backend").context("--backend")?;
    let wav_path = PathBuf::from(f.get("wav").context("--wav")?);
    let update: f32 = f.get("update").map_or(Ok(1.0), |v| v.parse())?;
    let realtime = f.get("realtime").is_some_and(|v| v == "1");
    let lead: f32 = f.get("lead").map_or(Ok(1.0), |v| v.parse())?;
    let (mut b, name) = Backend::load_flags(spec, f)?;
    let clip = load_wav16k(&wav_path)?;
    // Lead-in and tail of room noise (-66 dBFS), as a microphone gives before and after speech.
    let noise = |n: usize, seed: u32| -> Vec<f32> {
        let mut x = seed.wrapping_mul(2654435761).max(1);
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x as f32 / u32::MAX as f32 - 0.5) * 0.001
            })
            .collect()
    };
    let mut wav = noise((lead * 16_000.0) as usize, 1);
    wav.extend(clip.iter().zip(noise(clip.len(), 2)).map(|(a, b)| a + b));
    wav.extend(noise(32_000, 3));
    // Onset: the detector's first speech frame (the same detector the stream runs).
    let mut d = EnergyDetector::default();
    let onset_frame = wav
        .chunks_exact(FRAME)
        .position(|fr| d.is_speech(fr))
        .unwrap_or(0);
    let onset_s = (onset_frame * FRAME) as f64 / 16_000.0;
    // Warm-up (kernels compiled, graph recorded) outside the timed run.
    b.rec()
        .transcribe(&wav[..16_000.min(wav.len())], &Request::default())?;
    let first: f32 = f.get("first").map_or(Ok(0.5), |v| v.parse())?;
    let cfg = StreamConfig {
        update_s: update,
        first_update_s: first,
        ..StreamConfig::default()
    };
    let mut s = Stream::new(cfg);
    let chunk = 1600;
    let t0 = Instant::now();
    let mut first_text: Option<(f64, f64)> = None;
    let mut events = Vec::new();
    let mut busy = 0f64;
    for (i, c) in wav.chunks(chunk).enumerate() {
        let fed_until = ((i + 1) * chunk).min(wav.len()) as f64 / 16_000.0;
        if realtime {
            let due = std::time::Duration::from_secs_f64(fed_until);
            if let Some(wait) = due.checked_sub(t0.elapsed()) {
                std::thread::sleep(wait);
            }
        }
        let tb = Instant::now();
        let ev = s.push(b.rec(), c)?;
        busy += tb.elapsed().as_secs_f64();
        let now = t0.elapsed().as_secs_f64();
        for e in ev {
            let text = match &e {
                Event::Partial { text, .. } | Event::Final { text, .. } => text.clone(),
            };
            if first_text.is_none() && !text.is_empty() {
                first_text = Some((now, fed_until));
            }
            println!(
                "{}",
                json!({"t": now, "audio_fed_s": fed_until, "event": format!("{e:?}")})
            );
            events.push(e);
        }
    }
    let ev = s.finish(b.rec())?;
    for e in ev {
        println!(
            "{}",
            json!({"t": t0.elapsed().as_secs_f64(), "event": format!("{e:?}")})
        );
        events.push(e);
    }
    let joined = qwen3_asr::stream::join_finals(&events);
    let audio_s = wav.len() as f64 / 16_000.0;
    // Latency: wall time of the first text minus the wall time the onset's audio was available
    // (real time: the onset itself; not paced: the moment it was fed, which is ~0).
    let latency = first_text.map(|(t, _)| if realtime { t - onset_s } else { t });
    println!(
        "{}",
        json!({
            "summary": true, "device": name, "wav": wav_path, "audio_s": audio_s, "onset_s": onset_s,
            "first_words_latency_s": latency, "first_text_audio_fed_s": first_text.map(|x| x.1),
            "busy_s": busy, "busy_rtf": busy / audio_s, "realtime": realtime, "update_s": update, "first_update_s": first,
            "partials": events.iter().filter(|e| matches!(e, Event::Partial { .. })).count(),
            "finals": events.iter().filter(|e| matches!(e, Event::Final { .. })).count(),
            "language": joined.language, "text": joined.text,
        })
    );
    Ok(())
}

/// THE REUSE LAW: a growing clip transcribed with the last call's encoder windows and decoder KV
/// rows reused gives exactly the tokens of a recompute from nothing, at every length. Grows the clip
/// by `--step` seconds (1.0) as a stream's partials do; prints both timings.
fn reuse_law(f: &std::collections::HashMap<String, String>) -> Result<()> {
    let spec = f.get("backend").context("--backend")?;
    let wav = load_wav16k(Path::new(f.get("wav").context("--wav")?))?;
    let step: f32 = f.get("step").map_or(Ok(1.0), |v| v.parse())?;
    let (mut b, name) = Backend::load(spec)?;
    let Backend::Gpu(m) = &mut b else {
        bail!("the reuse law is the GPU's")
    };
    let req = Request::default();
    m.transcribe(&wav[..16_000], &req)?; // warm-up
    let mut broken = 0;
    let mut end = (step * 16_000.0) as usize;
    let (mut t_reuse, mut t_fresh) = (0f64, 0f64);
    while end <= wav.len() {
        m.reuse = true;
        let t = Instant::now();
        let a = m.transcribe(&wav[..end], &req)?;
        t_reuse += t.elapsed().as_secs_f64();
        let windows = m.last_reused_windows;
        m.reuse = false;
        let t = Instant::now();
        let b2 = m.transcribe(&wav[..end], &req)?;
        t_fresh += t.elapsed().as_secs_f64();
        // Restore the memo of the reuse run's audio for the next step (the fresh run replaced it
        // with the same audio, so it IS that memo again).
        let same = a.tokens == b2.tokens;
        broken += usize::from(!same);
        println!(
            "{}",
            json!({"seconds": end as f64 / 16_000.0, "reused_windows": windows, "same": same,
                   "reuse_encoder_s": a.timing.encoder_s, "reuse_prefill_s": a.timing.prefill_s,
                   "fresh_encoder_s": b2.timing.encoder_s, "fresh_prefill_s": b2.timing.prefill_s,
                   "text": a.parsed.text})
        );
        end += (step * 16_000.0) as usize;
    }
    println!(
        "{}",
        json!({"summary": true, "device": name, "broken": broken, "reuse_s": t_reuse, "fresh_s": t_fresh})
    );
    if broken > 0 {
        bail!("{broken} length(s) differ");
    }
    Ok(())
}

/// Re-scores a bench's jsonl (reference + hypothesis per clip) with the current normaliser.
fn rescore(f: &std::collections::HashMap<String, String>) -> Result<()> {
    let s = std::fs::read_to_string(f.get("in").context("--in")?)?;
    let mut per = std::collections::BTreeMap::<String, (usize, usize)>::new();
    for line in s.lines() {
        let v: serde_json::Value = serde_json::from_str(line)?;
        if v.get("summary").is_some() {
            continue;
        }
        let lang = v["language"].as_str().unwrap_or("English").to_string();
        let (e, n) = score::errors(
            v["reference"].as_str().unwrap_or_default(),
            v["hypothesis"].as_str().unwrap_or_default(),
            &lang,
        );
        let x = per.entry(lang).or_default();
        x.0 += e;
        x.1 += n;
    }
    for (l, (e, n)) in per {
        println!(
            "{}",
            json!({"language": l, "errors": e, "units": n, "rate": e as f64 / n.max(1) as f64})
        );
    }
    Ok(())
}

/// Writes the checkpoint under a recipe into DIR (model.safetensors + config.json). The input
/// embedding is left out when it is byte-identical to the lm_head (the original stores both; the
/// loader shares one table). The f16 recipe is a lossless re-encoding of the bf16 original.
fn quantize(f: &Flags) -> Result<()> {
    let (paths, _) = paths_of(&Flags::from_iter(f.get("model-dir").map(|d| ("model-dir".to_string(), d.clone()))))?;
    let recipe = Recipe::load(Path::new(f.get("recipe").context("--recipe")?))?;
    let out = PathBuf::from(f.get("out").context("--out")?);
    std::fs::create_dir_all(&out)?;
    let src = paths.model_dir.join("model.safetensors");
    let emb = "thinker.model.embed_tokens.weight";
    let tied = {
        let ck = Ckpt::open(&src)?;
        let st = ck.st()?;
        st.tensor(emb)?.data() == st.tensor("thinker.lm_head.weight")?.data()
    };
    let drop: Vec<&str> = if tied { vec![emb] } else { vec![] };
    let t0 = Instant::now();
    let (bytes, counts) =
        write_quantized_except(&src, &out.join("model.safetensors"), &recipe, &drop)?;
    std::fs::copy(paths.model_dir.join("config.json"), out.join("config.json"))?;
    std::fs::write(
        out.join("recipe.json"),
        serde_json::to_string_pretty(&recipe.to_json())?,
    )?;
    println!(
        "{}",
        json!({"out": out, "bytes": bytes, "weights_by_format": counts, "dropped": drop, "seconds": t0.elapsed().as_secs_f64()})
    );
    Ok(())
}

fn log_softmax(v: &[f32]) -> Vec<f64> {
    let mx = v.iter().fold(f32::NEG_INFINITY, |m, &x| m.max(x)) as f64;
    let lse = v.iter().map(|&x| (x as f64 - mx).exp()).sum::<f64>().ln() + mx;
    v.iter().map(|&x| x as f64 - lse).collect()
}

struct RefClip {
    id: String,
    lang: String,
    text: String,
    wav: Vec<f32>,
    tokens: Vec<u32>,
    /// log p of the f16 model at each forced row, f32.
    logp: Vec<Vec<f32>>,
    enc: Vec<f32>,
    hyp: String,
}

/// The quantisation evaluation: the f16 model first (its greedy transcript of every clip is the
/// forced reference; its log-probabilities and encoder output kept), then every recipe loaded in
/// turn (one quantisation per tensor and format, cached), scored teacher-forced on the f16
/// transcript (KL(f16 || recipe) per token, argmax agreement, encoder rel error) and, with --wer 1,
/// free-running (WER/CER against the clip's text, and transcripts equal to f16's).
fn qeval(f: &Flags) -> Result<()> {
    let spec = f.get("backend").context("--backend")?;
    let set = std::fs::read_to_string(f.get("set").context("--set")?)?;
    let wer = f.get("wer").is_some_and(|v| v == "1");
    // --recipes a.json,b.json | f16 | DIR (every *.json in it, by name). Recipes already in --out
    // are skipped (a stopped run resumes).
    let mut recipes = Vec::new();
    for r in f.get("recipes").context("--recipes")?.split(',') {
        let p = Path::new(r);
        if p.is_dir() {
            let mut v: Vec<String> = std::fs::read_dir(p)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|e| e.extension().is_some_and(|x| x == "json"))
                .map(|e| e.display().to_string())
                .collect();
            v.sort();
            recipes.extend(v);
        } else {
            recipes.push(r.to_string());
        }
    }
    if let Some(p) = f.get("out")
        && let Ok(done) = std::fs::read_to_string(p)
    {
        let seen: std::collections::HashSet<String> = done
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter_map(|v| v["recipe"].as_str().map(str::to_string))
            .collect();
        recipes.retain(|r| !seen.contains(r));
    }
    let mut out: Box<dyn Write> = match f.get("out") {
        Some(p) => Box::new(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)?,
        ),
        None => Box::new(std::io::stdout()),
    };
    let parts: Vec<&str> = spec.split(':').collect();
    let [_, api, kind] = parts.as_slice() else {
        bail!("qeval runs on gpu:<api>:<kind>")
    };
    let d = wgpu_device(api, kind)?;
    let paths = AsrPaths::default_paths();
    let cache = QCache::default();
    let req = Request::default();
    let mut clips = Vec::new();
    {
        let mut m = GpuAsr::load_with(&d, &paths, None, Some(&cache))?;
        for line in set.lines().filter(|l| !l.trim().is_empty()) {
            let item: serde_json::Value = serde_json::from_str(line)?;
            let wav = load_wav16k(Path::new(item["audio"].as_str().context("audio")?))?;
            let tr = m.transcribe(&wav, &req)?;
            let mut forced = tr.tokens.clone();
            forced.truncate(160);
            let (logits, enc) = m.forced_logits(&wav, &req, &forced)?;
            let vocab = logits.len() / (forced.len() + 1);
            let logp = logits
                .chunks_exact(vocab)
                .map(|r| log_softmax(r).into_iter().map(|x| x as f32).collect())
                .collect();
            clips.push(RefClip {
                id: item["id"].as_str().unwrap_or_default().to_string(),
                lang: item["language"].as_str().unwrap_or("English").to_string(),
                text: item["text"].as_str().unwrap_or_default().to_string(),
                wav,
                tokens: forced,
                logp,
                enc,
                hyp: tr.parsed.text,
            });
        }
        eprintln!("reference: {} clips", clips.len());
    }
    for r in &recipes {
        let recipe = if r == "f16" {
            Recipe::uniform(Fmt::F16)
        } else {
            Recipe::load(Path::new(r))?
        };
        let t0 = Instant::now();
        let mut m = GpuAsr::load_with(&d, &paths, Some(&recipe), Some(&cache))?;
        let load_s = t0.elapsed().as_secs_f64();
        let (mut kl, mut agree, mut n, mut enc_rel, mut kl_max) =
            (0f64, 0usize, 0usize, 0f64, 0f64);
        let mut per_lang = std::collections::BTreeMap::<String, (usize, usize, usize)>::new();
        let mut same_text = 0usize;
        let mut per_clip = Vec::new();
        for c in &clips {
            let (logits, enc) = m.forced_logits(&c.wav, &req, &c.tokens)?;
            let vocab = logits.len() / (c.tokens.len() + 1);
            let mut ckl = 0f64;
            for (i, row) in logits.chunks_exact(vocab).enumerate() {
                let q = log_softmax(row);
                let p = &c.logp[i];
                let k: f64 = p
                    .iter()
                    .zip(&q)
                    .map(|(&lp, &lq)| {
                        let lp = lp as f64;
                        if lp > -40.0 {
                            lp.exp() * (lp - lq)
                        } else {
                            0.0
                        }
                    })
                    .sum();
                ckl += k;
                kl_max = kl_max.max(k);
                let am = |v: &[f32]| {
                    let mut b = 0;
                    for (j, x) in v.iter().enumerate() {
                        if *x > v[b] {
                            b = j;
                        }
                    }
                    b
                };
                agree += usize::from(am(row) == am(p));
                n += 1;
            }
            kl += ckl;
            enc_rel += rel(&enc, &c.enc) as f64;
            let mut clip = json!({"id": c.id, "kl": ckl / (c.tokens.len() + 1) as f64});
            if wer {
                let tr = m.transcribe(&c.wav, &req)?;
                let (e, u) = score::errors(&c.text, &tr.parsed.text, &c.lang);
                let x = per_lang.entry(c.lang.clone()).or_default();
                x.0 += e;
                x.1 += u;
                let same = tr.parsed.text == c.hyp;
                x.2 += usize::from(same);
                same_text += usize::from(same);
                clip["errors"] = e.into();
                clip["units"] = u.into();
                clip["same_as_f16"] = same.into();
                if !same {
                    clip["hyp"] = tr.parsed.text.into();
                    clip["f16"] = c.hyp.clone().into();
                }
            }
            per_clip.push(clip);
        }
        let rates: serde_json::Map<String, serde_json::Value> = per_lang
            .iter()
            .map(|(l, (e, u, s))| {
                (
                    l.clone(),
                    json!({"errors": e, "units": u, "rate": *e as f64 / (*u).max(1) as f64, "same_as_f16": s}),
                )
            })
            .collect();
        let line = json!({
            "recipe": r, "weight_bytes": m.weight_bytes, "load_s": load_s, "clips": clips.len(),
            "tokens": n, "kl": kl / n.max(1) as f64, "kl_max": kl_max,
            "agree": agree as f64 / n.max(1) as f64, "enc_rel": enc_rel / clips.len().max(1) as f64,
            "error_rates": rates, "same_as_f16": same_text, "per_clip": per_clip,
            "eval_s": t0.elapsed().as_secs_f64() - load_s,
        });
        writeln!(out, "{line}")?;
        out.flush()?;
        eprintln!(
            "{r}: kl {:.3e} agree {:.4} enc_rel {:.2e} {:.1} MB",
            kl / n.max(1) as f64,
            agree as f64 / n.max(1) as f64,
            enc_rel / clips.len().max(1) as f64,
            m.weight_bytes as f64 / 1e6
        );
    }
    Ok(())
}
/// The class of a token for the punctuation probe: what the text would do right after the forced prefix.
fn punct_class(tok: &qwen3_asr::AsrTokenizer, id: u32) -> &'static str {
    if tok.eos.contains(&id) {
        return "eos";
    }
    let s = tok.decode(&[id]).unwrap_or_default();
    match s.chars().next() {
        None => "other",
        Some('.' | '!' | '。' | '！' | '…') => "stop",
        Some('?' | '？') => "q",
        Some(',' | ';' | ':' | '，' | '；' | '：' | '-' | '—') => "comma",
        Some(c) if c.is_alphanumeric() || c.is_whitespace() => "word",
        Some(_) => "other",
    }
}

/// THE PUNCTUATION PROBE (research, E:\ml-tools\asr-research\punct): for each item {id, wav, prefix, greedy?}, the model's
/// own next-token distribution after "language English<asr_text>" + prefix over the wav, summed by class (stop, q, comma,
/// eos, word, other) with its top tokens; `greedy` also decodes freely from there (prefix "" = a whole free decode).
fn punct_probe(f: &Flags) -> Result<()> {
    let (mut b, name) = Backend::load_flags(f.get("backend").context("--backend")?, f)?;
    let Backend::Gpu(m) = &mut b else {
        bail!("punct-probe runs on the GPU backend")
    };
    eprintln!("punct-probe on {name}");
    let vocab_classes: Vec<&'static str> = {
        let tok = m.tokenizer();
        (0..m.cfg.text.vocab_size as u32).map(|i| punct_class(tok, i)).collect()
    };
    let items = std::fs::read_to_string(f.get("items").context("--items")?)?;
    let mut out = std::fs::File::create(f.get("out").context("--out")?)?;
    let mut cache: Option<(String, Vec<f32>)> = None;
    for line in items.lines().filter(|l| !l.trim().is_empty()) {
        let it: serde_json::Value = serde_json::from_str(line)?;
        let path = it["wav"].as_str().context("wav")?.to_string();
        let wav = match &cache {
            Some((p, w)) if *p == path => w.clone(),
            _ => {
                let w = load_wav16k(Path::new(&path))?;
                cache = Some((path.clone(), w.clone()));
                w
            }
        };
        let text = it["prefix"].as_str().unwrap_or("");
        let req = Request {
            prefix: format!("language English<asr_text>{text}"),
            ..Request::default()
        };
        let (_, logits) = m.prefill_logits(&wav, &req)?;
        let lp = log_softmax(&logits);
        let mut by: std::collections::BTreeMap<&str, f64> = std::collections::BTreeMap::new();
        for (i, l) in lp.iter().enumerate() {
            *by.entry(vocab_classes.get(i).copied().unwrap_or("other")).or_default() += l.exp();
        }
        let mut idx: Vec<usize> = (0..lp.len()).collect();
        idx.sort_by(|a, b| lp[*b].total_cmp(&lp[*a]));
        let top: Vec<serde_json::Value> = idx
            .iter()
            .take(6)
            .map(|&i| json!([m.tokenizer().decode(&[i as u32]).unwrap_or_default(), (lp[i].exp() * 1e4).round() / 1e4]))
            .collect();
        let mut row = json!({"id": it["id"], "p": by, "top": top});
        if it["greedy"].as_bool().unwrap_or(false) {
            let g = if it["greedy_prefix"].as_bool().unwrap_or(true) {
                req.clone()
            } else {
                Request::default()
            };
            let t = m.transcribe(&wav, &g)?;
            row["greedy"] = json!(t.raw);
        }
        writeln!(out, "{row}")?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else {
        bail!("usage: adapters | parity | transcribe | bench | stream (see the module docs)")
    };
    let f = flags(&args[1..])?;
    match cmd.as_str() {
        "adapters" => {
            adapters();
            Ok(())
        }
        "parity" => parity(&f),
        "transcribe" => transcribe(&f),
        "bench" => bench(&f),
        "stream" => stream(&f),
        "reuse-law" => reuse_law(&f),
        "rescore" => rescore(&f),
        "quantize" => quantize(&f),
        "qeval" => qeval(&f),
        "cpu-gpu" => cpu_gpu(&f),
        "punct-probe" => punct_probe(&f),
        "dictate-sim" => {
            let (mut b, name) = Backend::load_flags(f.get("backend").context("--backend")?, &f)?;
            let p = |k: &str| f.get(k).map(PathBuf::from).with_context(|| format!("--{k}"));
            let scale: f64 = f.get("cost-scale").map_or(Ok(1.0), |v| v.parse())?;
            // --reuse false: the A/B of the KV memo (whole encoder windows and their decoder rows kept between reads).
            if let (Backend::Gpu(m), Some(r)) = (&mut b, f.get("reuse")) {
                m.reuse = r.parse()?;
            }
            dictate_sim::run(b.rec(), &name, &p("set")?, &p("arms")?, &p("out")?, scale)
        }
        other => bail!("unknown command {other}"),
    }
}
