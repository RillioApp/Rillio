//! Parity against the f32 goldens (tolerances: E:\ml-tools\qwen-tts-rs\step1\tolerances.md) and the
//! streaming law (streamed == whole on the GPU decoder).

use std::path::Path;

use anyhow::Result;
use cubecl::Device;
use qwen3_tts::{Options, SHIPPED_MAX_FRAMES, TextTokenizer, Voice};

use crate::codec::{GpuCodec, Trace};
use crate::engine::default_paths;
use crate::gemm::WType;
use crate::gpu::{Ckpt, max_abs, rel, snr_db, tensor_f32, tensor_i64};
use crate::talker::{CODEBOOKS, GpuTalker, Mode};

pub const GOLDEN_DIR: &str = r"E:\ml-tools\qwen-tts-rs\golden";
/// The CPU candle decode_once of all 359 ja golden frames (raw f32 LE), the whole-decode reference.
pub const JA_WHOLE: &str = r"E:\ml-tools\qwen-tts-rs\step1\ja-whole-cpu.f32";

pub struct Golden {
    pub meta: serde_json::Value,
    pub ids: Vec<u32>,
    pub embeds: Vec<f32>,
    pub hidden: Vec<f32>,
    pub logits: Vec<f32>,
    pub step1: Vec<f32>,
    pub frames: Vec<Vec<u32>>,
    pub pre_conv: Vec<f32>,
    pub pre_transformer: Vec<f32>,
    pub wav: Vec<f32>,
}

/// The golden directory: GOLDEN_DIR, or PARITY_GOLDEN_DIR (a dev run on another checkpoint's goldens, e.g. the 1.7B
/// size round's; this parity tool alone reads it, no product path does).
fn golden_dir() -> std::path::PathBuf {
    std::env::var_os("PARITY_GOLDEN_DIR").map_or_else(|| GOLDEN_DIR.into(), Into::into)
}

pub fn golden(name: &str) -> Result<Golden> {
    let dir = golden_dir();
    let dir = dir.as_path();
    let ck = Ckpt::open(&dir.join(format!("{name}.safetensors")))?;
    let st = ck.st()?;
    let codes = tensor_i64(&st, "codes")?;
    Ok(Golden {
        meta: serde_json::from_str(&std::fs::read_to_string(dir.join(format!("{name}.json")))?)?,
        ids: tensor_i64(&st, "input_ids")?
            .into_iter()
            .map(|v| v as u32)
            .collect(),
        embeds: tensor_f32(&st, "prefill_embeds")?,
        hidden: tensor_f32(&st, "prefill_last_hidden")?,
        logits: tensor_f32(&st, "prefill_logits")?,
        step1: tensor_f32(&st, "step1_last_hidden")?,
        frames: codes
            .chunks(CODEBOOKS)
            .map(|f| f.iter().map(|&c| c as u32).collect())
            .collect(),
        pre_conv: tensor_f32(&st, "dec_pre_conv")?,
        pre_transformer: tensor_f32(&st, "dec_pre_transformer")?,
        wav: tensor_f32(&st, "wav")?,
    })
}

fn verdict(name: &str, r: f32, tol: f32) -> bool {
    let ok = r <= tol;
    println!(
        "  {name:<52} {r:.3e}  tol {tol:.0e}  {}",
        if ok { "PASS" } else { "FAIL" }
    );
    ok
}

fn exact(name: &str, ok: bool, detail: &str) -> bool {
    println!(
        "  {name:<52} {}  {detail}",
        if ok { "PASS" } else { "FAIL" }
    );
    ok
}

fn first_diff(a: &[Vec<u32>], b: &[Vec<u32>]) -> Option<usize> {
    a.iter()
        .zip(b)
        .position(|(x, y)| x != y)
        .or(if a.len() != b.len() {
            Some(a.len().min(b.len()))
        } else {
            None
        })
}

/// The talker on the GPU: prefill from text, then the replayed frame graph.
pub fn talker(device: &Device, label: &str) -> Result<bool> {
    let mut paths = default_paths();
    // Dev overrides (this tool only): PARITY_MODEL_DIR another checkpoint, PARITY_CASES a comma list of golden cases.
    if let Some(d) = std::env::var_os("PARITY_MODEL_DIR") {
        paths.model_dir = d.into();
    }
    let cases: Vec<String> = std::env::var("PARITY_CASES")
        .map_or_else(|_| vec!["en".into(), "ja".into()], |c| c.split(',').map(String::from).collect());
    let text = TextTokenizer::load(&paths.tokenizer)?;
    let mut t = GpuTalker::load(device, &paths.model_dir)?;
    println!("TALKER PARITY {label}: {} ({})", t.gpu.name(), paths.model_dir.display());
    println!("  f16 conversion: {:?}", t.conversion);
    let mut all = true;
    for name in cases.iter().map(String::as_str) {
        let g = golden(name)?;
        println!("case {name}");
        let ids = text.encode(g.meta["text"].as_str().unwrap())?;
        all &= exact("text ids", ids == g.ids, &format!("{} tokens", ids.len()));
        let voice = Voice::resolve(
            &t.cfg,
            g.meta["speaker"].as_str().unwrap(),
            g.meta["language"].as_str().unwrap(),
        )?;
        let embeds = t.prefill_embeds(&ids, &voice)?;
        all &= verdict(
            "prefill embeds (GPU text projection) vs golden",
            rel(&embeds, &g.embeds),
            1e-5,
        );
        let max_frames = g.meta["max_new_tokens"]
            .as_u64()
            .map_or(SHIPPED_MAX_FRAMES, |n| n as usize - 1);
        let options = Options::greedy(max_frames);
        let mut frames = t.frames(&embeds, &options, 1, 12)?;
        all &= verdict(
            "talker step-0 hidden vs golden",
            rel(&frames.t.gpu.read_f32(&frames.t.s.h), &g.hidden),
            1e-3,
        );
        all &= verdict(
            "talker step-0 logits vs golden",
            rel(&frames.t.gpu.read_f32(&frames.t.s.logits), &g.logits),
            1e-3,
        );
        let f0 = frames.next().transpose()?;
        all &= verdict(
            "talker step-1 hidden vs golden",
            rel(&frames.t.gpu.read_f32(&frames.t.s.h), &g.step1),
            2e-3,
        );
        let mut got: Vec<Vec<u32>> = f0.into_iter().collect();
        for f in frames.by_ref() {
            got.push(f?);
        }
        let replays = frames.replays;
        drop(frames);
        let d = first_diff(&got, &g.frames);
        all &= exact(
            "greedy codes, replayed graph, every frame",
            d.is_none(),
            &format!(
                "{} frames vs golden {} (first differing {d:?}; {replays} frames replayed)",
                got.len(),
                g.frames.len()
            ),
        );
        let st = t.read_state();
        let eos = g
            .meta
            .get("reached_eos")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        all &= exact(
            "end of speech decided on the GPU",
            got.len() == g.frames.len() && (st[crate::kernels::ST_EOS] != 0) == eos,
            &format!(
                "stopped at {} frames, eos flag {} (golden reached_eos {eos})",
                got.len(),
                st[crate::kernels::ST_EOS]
            ),
        );
    }
    // The graph replays exactly what plain launches do (sampled, so the draws are compared too).
    let g = golden("en")?;
    let voice = Voice::resolve(&t.cfg, "ryan", "english")?;
    let embeds = t.prefill_embeds(&g.ids, &voice)?;
    // A preset's own row given as a vector is the preset, bit for bit; another moves its row alone.
    let presets = t.preset_speakers()?;
    let row = |name: &str| presets.iter().find(|(n, _)| n == name).map(|(_, r)| r.as_slice());
    let as_vector = t.prefill_embeds(&g.ids, &Voice::from_vector(&t.cfg, row("ryan").unwrap(), "english")?)?;
    let moved = t.prefill_embeds(&g.ids, &Voice::from_vector(&t.cfg, row("vivian").unwrap(), "english")?)?;
    let hd = t.shape.hidden();
    let rows_moved: Vec<usize> = (0..embeds.len() / hd)
        .filter(|&i| {
            let r = i * hd..(i + 1) * hd;
            embeds[r.clone()] != moved[r]
        })
        .collect();
    all &= exact(
        "speaker vector: a preset's row is the preset, another moves the speaker row alone",
        presets.len() == 9 && as_vector == embeds && rows_moved == vec![7],
        &format!("{} presets, rows moved {rows_moved:?}", presets.len()),
    );
    let options = Options {
        max_frames: 40,
        ..Options::shipped(7)
    };
    let replayed: Vec<Vec<u32>> = t
        .frames(&embeds, &options, 12, 12)?
        .collect::<Result<_>>()?;
    let mut plain = t.frames(&embeds, &options, 12, 12)?;
    plain.plain = Some(Mode::of(&options));
    let launched: Vec<Vec<u32>> = plain.collect::<Result<_>>()?;
    all &= exact(
        "sampled: replayed graph == plain launches",
        replayed == launched,
        &format!("{} vs {} frames", replayed.len(), launched.len()),
    );
    println!(
        "TALKER PARITY {label}: {}",
        if all { "PASS" } else { "FAIL" }
    );
    Ok(all)
}

/// Golden channel-major [ch][T] to time-major [T][ch], first `frames` frames.
fn time_major(cm: &[f32], ch: usize, total: usize, frames: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames * ch);
    for t in 0..frames {
        for c in 0..ch {
            out.push(cm[c * total + t]);
        }
    }
    out
}

/// The codec decoder on the GPU in weight type `ty`, and the streaming law.
pub fn codec(device: &Device, label: &str, ty: WType) -> Result<bool> {
    let paths = default_paths();
    let mut c = GpuCodec::load(device, &paths.codec_dir, ty, crate::engine::CODEC_CMAX)?;
    println!("CODEC PARITY {label} {ty:?} weights: {}", c.gpu.name());
    println!("  conversion: {:?}", c.conversion);
    let (t_feat, t_wav, t_snr, t_law) = match ty {
        WType::F32 => (1e-4, 5e-4, 0.0, 1e-6),
        WType::F16 => (2e-3, 2e-2, 30.0, 1e-6),
    };
    let t_tr = if ty == WType::F32 { 1e-4 } else { 1e-2 };
    let mut all = true;
    for name in ["en", "ja"] {
        let g = golden(name)?;
        let n = g.frames.len();
        let chunk = g.pre_transformer.len() / 1024;
        println!("case {name}: {n} frames (reference chunk {chunk})");
        c.reset();
        c.trace = Some(Trace::default());
        let t0 = std::time::Instant::now();
        let whole = c.decode_next(&g.frames)?;
        let whole_s = t0.elapsed().as_secs_f64();
        let tr = c.trace.take().unwrap();
        let pre = &tr.pre_conv[..chunk * 1024];
        all &= verdict(
            "dec_pre_conv vs golden",
            rel(pre, &time_major(&g.pre_conv, 1024, chunk, chunk)),
            t_feat,
        );
        all &= verdict(
            "dec_pre_transformer vs golden",
            rel(&tr.pre_transformer[..chunk * 1024], &g.pre_transformer),
            t_tr,
        );
        let ns = chunk * c.samples_per_frame;
        let m = max_abs(&whole[..ns], &g.wav[..ns]);
        let snr = snr_db(&whole[..ns], &g.wav[..ns]);
        all &= verdict(
            &format!("waveform frames 0..{chunk} vs golden (max abs)"),
            m,
            t_wav,
        );
        println!(
            "  {:<52} {snr:.1} dB{}",
            "  SNR",
            if ty == WType::F16 {
                format!(
                    "  min {t_snr}  {}",
                    if snr >= t_snr { "PASS" } else { "FAIL" }
                )
            } else {
                String::new()
            }
        );
        if ty == WType::F16 {
            all &= snr >= t_snr;
        }
        if name == "ja" {
            match std::fs::read(JA_WHOLE) {
                Ok(bytes) => {
                    let cpu: Vec<f32> = bytes
                        .chunks_exact(4)
                        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                        .collect();
                    all &= verdict(
                        "waveform all frames vs CPU whole decode (max abs)",
                        max_abs(&whole, &cpu),
                        t_wav,
                    );
                    println!("  {:<52} {:.1} dB", "  SNR", snr_db(&whole, &cpu));
                    println!(
                        "  {:<52} {:.3e}  (the reference's own 300-frame seam)",
                        "  CPU whole decode vs golden, all frames",
                        max_abs(&cpu, &g.wav)
                    );
                }
                Err(_) => println!("  (no {JA_WHOLE}: whole-decode reference not checked)"),
            }
        }
        // THE LAW: streamed (4, then 12 at a time) equals the whole decode.
        c.reset();
        let t1 = std::time::Instant::now();
        let mut streamed = c.decode_next(&g.frames[..4.min(n)])?;
        let mut s = 4;
        while s < n {
            let e = (s + 12).min(n);
            streamed.extend(c.decode_next(&g.frames[s..e])?);
            s = e;
        }
        let stream_s = t1.elapsed().as_secs_f64();
        all &= verdict(
            "LAW streamed (4, 12, 12, ...) == whole (max abs)",
            if streamed.len() == whole.len() {
                max_abs(&streamed, &whole)
            } else {
                f32::INFINITY
            },
            t_law,
        );
        let audio = whole.len() as f64 / c.sample_rate as f64;
        println!(
            "  decode time: whole {whole_s:.3} s, streamed {stream_s:.3} s for {audio:.2} s of audio (RTF {:.3} / {:.3})",
            whole_s / audio,
            stream_s / audio
        );
    }
    println!(
        "CODEC PARITY {label} {ty:?}: {}",
        if all { "PASS" } else { "FAIL" }
    );
    Ok(all)
}

/// A quantised talker against the goldens, FREE-RUNNING greedy (each model on its own history):
/// frames until the first differing code, the share of identical codes over the common length,
/// and the decoded audio (same f16 codec) against the golden codes' decode: waveform SNR and the
/// phase-blind spectral SNR.
pub fn quant_free_run(device: &Device, label: &str, recipe: &crate::quant::Recipe) -> Result<bool> {
    let paths = default_paths();
    let text = TextTokenizer::load(&paths.tokenizer)?;
    let mut t = GpuTalker::load_with(device, &paths.model_dir, Some(recipe), None)?;
    let mut c = GpuCodec::load(
        device,
        &paths.codec_dir,
        WType::F16,
        crate::engine::CODEC_CMAX,
    )?;
    println!(
        "QUANT FREE RUN {label}: {} weight bytes on the device",
        t.weight_bytes
    );
    for name in ["en", "ja"] {
        let g = golden(name)?;
        let ids = text.encode(g.meta["text"].as_str().unwrap())?;
        let voice = Voice::resolve(
            &t.cfg,
            g.meta["speaker"].as_str().unwrap(),
            g.meta["language"].as_str().unwrap(),
        )?;
        let embeds = t.prefill_embeds(&ids, &voice)?;
        let n = g.frames.len();
        let got: Vec<Vec<u32>> = t
            .frames(&embeds, &Options::greedy(n), 12, 12)?
            .collect::<Result<_>>()?;
        let common = got.len().min(n);
        let same: usize = (0..common)
            .map(|f| (0..16).filter(|&k| got[f][k] == g.frames[f][k]).count())
            .sum();
        let first = first_diff(&got, &g.frames);
        c.reset();
        let a = c.decode_next(&g.frames)?;
        c.reset();
        let b = c.decode_next(&got)?;
        let m = a.len().min(b.len());
        let (s, e) = crate::qeval::spectral_energies(&b[..m], &a[..m]);
        println!(
            "  {name}: {} frames (golden {n}), first differing frame {first:?}, identical codes {:.4}, wave SNR {:.1} dB, spectral SNR {:.1} dB",
            got.len(),
            same as f64 / (common * 16) as f64,
            snr_db(&b[..m], &a[..m]),
            10.0 * (s / e.max(1e-30)).log10()
        );
    }
    Ok(true)
}
