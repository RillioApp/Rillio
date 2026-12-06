//! Quantisation measurement: teacher-forced runs of the talker under a recipe against the f16
//! reference on one fixed sentence set.
//!
//! THE METHOD. Every sentence has a teacher code sequence (the golden greedy codes for the two
//! goldens, capped at REF_MAX_FRAMES; the f16 model's own shipped-sampling output, seed 1, for the
//! new sentences). A run forces every pick (codebook 0 and the 15 predictor groups) to the teacher's
//! token, so the f16 model and a quantised one see the SAME history at every step, and logs every
//! logits row (and, with taps, the residual stream after every layer). Then per pick:
//! - KL(f16 || quant) of the sampled distribution at temperature 1: codebook 0 over the tokens the
//!   sampler allows (0..2048 and EOS), each predictor group over its 2048;
//! - agreement: the two argmaxes equal;
//! - decoded audio: A = the f16 argmax at every pick, B = the quantised argmax, both decoded by the
//!   same f16 codec decoder; SNR(B vs A) summed over the sentence set. It hears the per-pick
//!   disagreements, each in its own true context, without the divergence a free run compounds.
//! - taps: relative error of the residual stream after each layer (the chunked search's meter).
//!
//! Reference file (`reference`): per sentence the teacher codes, the f16 logits and the f16 taps.
//! Workers (`eval-serve`) load the model once per recipe from one checkpoint mapping and a
//! quantisation cache, and evaluate every recipe file dropped into a work directory: several
//! workers on one card share the queue (a claim is an atomic rename).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use cubecl::Device;
use qwen3_tts::{ModelPaths, Options, TextTokenizer, Voice};
use safetensors::{Dtype, SafeTensors};

use crate::codec::GpuCodec;
use crate::engine::CODEC_CMAX;
use crate::gemm::WType;
use crate::gpu::{Ckpt, snr_db, tensor_f32};
use crate::kernels::LOG_VOCAB;
use crate::quant::{Recipe, recipe_bytes};
use crate::talker::{Analysis, CODEBOOKS, GpuTalker, QCache, Shape};

/// Frames of a teacher sequence at most (the greedy ja golden decays to silence after ~200).
pub const REF_MAX_FRAMES: usize = 200;
/// Frames the analysis buffers hold (every teacher sequence of the set is shorter).
pub const ANALYSIS_FRAMES: usize = 256;

/// The sentence set: (name, text, speaker, language, teacher). teacher "golden" = the golden's
/// greedy codes; "sampled" = the f16 model's shipped sampling, seed 1.
pub const SENTENCES: &[(&str, &str, &str, &str, &str)] = &[
    ("en", "", "", "", "golden"),
    ("ja", "", "", "", "golden"),
    (
        "en2",
        "The weather report says it will rain tomorrow afternoon, so bring an umbrella.",
        "ryan",
        "english",
        "sampled",
    ),
    (
        "en3",
        "Please save your work before closing the window; unsaved changes will be lost.",
        "aiden",
        "english",
        "sampled",
    ),
    (
        "en4",
        "Seventeen people joined the call at nine thirty, and the meeting ran for an hour.",
        "ryan",
        "english",
        "sampled",
    ),
    (
        "ja2",
        "明日の午後は雨が降るそうなので、傘を持って行ってください。",
        "ono_anna",
        "japanese",
        "sampled",
    ),
    (
        "ja3",
        "ウィンドウを閉じる前に、作業内容を保存してください。",
        "ono_anna",
        "japanese",
        "sampled",
    ),
    (
        "ja4",
        "会議は九時半に始まり、ちょうど一時間で終わりました。",
        "ono_anna",
        "japanese",
        "sampled",
    ),
];

pub struct RefCase {
    pub name: String,
    pub ids: Vec<u32>,
    pub speaker: String,
    pub language: String,
    pub codes: Vec<Vec<u32>>,
    /// [T][16][LOG_VOCAB]
    pub log: Vec<f32>,
    /// [T][TAP_SLOTS][HIDDEN], empty when not recorded.
    pub hid: Vec<f32>,
}

/// One teacher-forced run: logits log (+ taps) of `t` along the teacher `codes`.
pub fn forced_run(
    t: &mut GpuTalker,
    ids: &[u32],
    voice: &Voice,
    codes: &[Vec<u32>],
    taps: bool,
) -> Result<(Vec<f32>, Vec<f32>)> {
    let n = codes.len();
    if n > ANALYSIS_FRAMES {
        bail!("{n} teacher frames: the analysis buffers hold {ANALYSIS_FRAMES}");
    }
    let (tap_slots, hidden) = (t.shape.tap_slots(), t.shape.hidden());
    let mut forced = vec![0u32; (n + 2) * CODEBOOKS];
    for (f, c) in codes.iter().enumerate() {
        forced[f * CODEBOOKS..(f + 1) * CODEBOOKS].copy_from_slice(c);
    }
    forced[n * CODEBOOKS] = t.shape.eos;
    let gpu = t.gpu.clone();
    if t.analysis.as_ref().is_none_or(|a| a.hid.is_some() != taps) {
        // Allocated once per talker at the largest size, so the recorded analysis frame stays valid.
        t.set_analysis(Some(Analysis {
            forced: gpu.u32s(&vec![0; (ANALYSIS_FRAMES + 2) * CODEBOOKS]),
            log: gpu.zeros((ANALYSIS_FRAMES + 2) * CODEBOOKS * LOG_VOCAB),
            hid: taps.then(|| gpu.zeros((ANALYSIS_FRAMES + 1) * tap_slots * hidden)),
            frames: ANALYSIS_FRAMES,
        }));
    }
    t.set_forced(&forced)?;
    let embeds = t.prefill_embeds(ids, voice)?;
    let got: Vec<Vec<u32>> = t
        .frames(&embeds, &Options::greedy(n), 1, 64)?
        .collect::<Result<_>>()?;
    if got.as_slice() != codes {
        bail!(
            "forced run produced other codes than the teacher ({} vs {} frames)",
            got.len(),
            n
        );
    }
    let a = t.analysis.as_ref().unwrap();
    let mut log = gpu.read_f32(&a.log);
    log.truncate(n * 16 * LOG_VOCAB);
    let hid = match &a.hid {
        Some(h) => {
            let mut v = gpu.read_f32(&h);
            v.truncate(n * tap_slots * hidden);
            v
        }
        None => Vec::new(),
    };
    Ok((log, hid))
}

/// The reference: teacher sequences and the f16 logs, written to `out` (safetensors).
pub fn reference(device: &Device, paths: &ModelPaths, out: &Path, taps: bool) -> Result<()> {
    let text = TextTokenizer::load(&paths.tokenizer)?;
    let mut t = GpuTalker::load(device, &paths.model_dir)?;
    let mut owned: Vec<(String, Dtype, Vec<usize>, Vec<u8>)> = Vec::new();
    let mut meta = Vec::new();
    for &(name, txt, spk, lang, teacher) in SENTENCES {
        let (txt, spk, lang, codes) = if teacher == "golden" {
            let g = crate::parity::golden(name)?;
            let mut c = g.frames.clone();
            c.truncate(REF_MAX_FRAMES);
            (
                g.meta["text"].as_str().unwrap().to_string(),
                g.meta["speaker"].as_str().unwrap().to_lowercase(),
                g.meta["language"].as_str().unwrap().to_lowercase(),
                c,
            )
        } else {
            let ids = text.encode(txt)?;
            let voice = Voice::resolve(&t.cfg, spk, lang)?;
            let embeds = t.prefill_embeds(&ids, &voice)?;
            let opts = Options {
                max_frames: 600,
                ..Options::shipped(1)
            };
            let held = t.analysis.take();
            let c: Vec<Vec<u32>> = t.frames(&embeds, &opts, 12, 12)?.collect::<Result<_>>()?;
            t.analysis = held;
            (txt.to_string(), spk.to_string(), lang.to_string(), c)
        };
        let ids = text.encode(&txt)?;
        let voice = Voice::resolve(&t.cfg, &spk, &lang)?;
        let t0 = Instant::now();
        let (log, hid) = forced_run(&mut t, &ids, &voice, &codes, taps)?;
        eprintln!(
            "ref {name}: {} frames, forced run {:.2} s",
            codes.len(),
            t0.elapsed().as_secs_f64()
        );
        let flat: Vec<u32> = codes.iter().flatten().copied().collect();
        owned.push((
            format!("{name}.ids"),
            Dtype::U32,
            vec![ids.len()],
            bytemuck::cast_slice(&ids).to_vec(),
        ));
        owned.push((
            format!("{name}.codes"),
            Dtype::U32,
            vec![codes.len(), 16],
            bytemuck::cast_slice(&flat).to_vec(),
        ));
        owned.push((
            format!("{name}.log"),
            Dtype::F32,
            vec![codes.len(), 16, LOG_VOCAB],
            bytemuck::cast_slice(&log).to_vec(),
        ));
        if taps {
            owned.push((
                format!("{name}.hid"),
                Dtype::F32,
                vec![codes.len(), t.shape.tap_slots(), t.shape.hidden()],
                bytemuck::cast_slice(&hid).to_vec(),
            ));
        }
        meta.push(serde_json::json!({"name": name, "text": txt, "speaker": spk, "language": lang, "teacher": teacher, "frames": codes.len()}));
    }
    let views: Vec<(String, safetensors::tensor::TensorView)> = owned
        .iter()
        .map(|(n, d, s, b)| {
            Ok((
                n.clone(),
                safetensors::tensor::TensorView::new(*d, s.clone(), b)?,
            ))
        })
        .collect::<Result<_>>()?;
    let mut m = HashMap::new();
    m.insert(
        "cases".to_string(),
        serde_json::Value::from(meta).to_string(),
    );
    safetensors::serialize_to_file(views, Some(m), out)?;
    Ok(())
}

pub fn load_reference(path: &Path) -> Result<Vec<RefCase>> {
    let ck = Ckpt::open(path)?;
    let st = ck.st()?;
    let (_, meta) = SafeTensors::read_metadata(&std::fs::read(path)?)?;
    let cases: serde_json::Value = serde_json::from_str(
        meta.metadata()
            .as_ref()
            .and_then(|m| m.get("cases"))
            .context("cases")?,
    )?;
    let u32s =
        |n: &str| -> Result<Vec<u32>> { Ok(bytemuck::pod_collect_to_vec(st.tensor(n)?.data())) };
    let mut out = Vec::new();
    for c in cases.as_array().context("cases array")? {
        let name = c["name"].as_str().unwrap().to_string();
        let flat = u32s(&format!("{name}.codes"))?;
        out.push(RefCase {
            ids: u32s(&format!("{name}.ids"))?,
            speaker: c["speaker"].as_str().unwrap().to_string(),
            language: c["language"].as_str().unwrap().to_string(),
            codes: flat.chunks(16).map(|f| f.to_vec()).collect(),
            log: tensor_f32(&st, &format!("{name}.log"))?,
            hid: if st.tensor(&format!("{name}.hid")).is_ok() {
                tensor_f32(&st, &format!("{name}.hid"))?
            } else {
                Vec::new()
            },
            name,
        });
    }
    Ok(out)
}

/// Log-softmax of `v` over the allowed ids.
fn log_softmax(v: &[f32], allowed: impl Fn(usize) -> bool) -> Vec<f64> {
    let mx = v
        .iter()
        .enumerate()
        .filter(|(i, _)| allowed(*i))
        .fold(f64::NEG_INFINITY, |m, (_, &x)| m.max(x as f64));
    let lse = mx
        + v.iter()
            .enumerate()
            .filter(|(i, _)| allowed(*i))
            .map(|(_, &x)| (x as f64 - mx).exp())
            .sum::<f64>()
            .ln();
    v.iter()
        .enumerate()
        .map(|(i, &x)| {
            if allowed(i) {
                x as f64 - lse
            } else {
                f64::NEG_INFINITY
            }
        })
        .collect()
}

fn argmax(v: &[f32], allowed: impl Fn(usize) -> bool) -> u32 {
    let mut best = (f32::NEG_INFINITY, 0usize);
    for (i, &x) in v.iter().enumerate() {
        if allowed(i) && x > best.0 {
            best = (x, i);
        }
    }
    best.1 as u32
}

/// (KL(p || q), argmax p == argmax q, argmax p, argmax q) of one pick (codebook 0's when `talker`: over the tokens
/// the sampler allows under `shape`).
pub fn pick(shape: &Shape, p: &[f32], q: &[f32], talker: bool) -> (f64, bool, u32, u32) {
    let allowed = |i: usize| !talker || i < shape.suppress_from() || i == shape.eos as usize;
    let lp = log_softmax(p, allowed);
    let lq = log_softmax(q, allowed);
    let kl: f64 = lp
        .iter()
        .zip(&lq)
        .filter(|(a, _)| a.is_finite())
        .map(|(a, b)| a.exp() * (a - b))
        .sum();
    let (ap, aq) = (argmax(p, allowed), argmax(q, allowed));
    (kl.max(0.0), ap == aq, ap, aq)
}

/// Frames of argmax codes from a log; c0 EOS (never a frame) replaced by the teacher's code.
fn argmax_frames(shape: &Shape, log: &[f32], teacher: &[Vec<u32>]) -> Vec<Vec<u32>> {
    let cut = shape.suppress_from();
    teacher
        .iter()
        .enumerate()
        .map(|(f, tc)| {
            (0..CODEBOOKS)
                .map(|g| {
                    let o = (f * CODEBOOKS + g) * LOG_VOCAB;
                    let row = &log[o..o + if g == 0 { shape.vocab } else { shape.pred_vocab }];
                    let a = argmax(row, |i| g != 0 || i < cut);
                    if g == 0 && a as usize >= cut { tc[0] } else { a }
                })
                .collect()
        })
        .collect()
}

/// In-place radix-2 FFT (len a power of two).
fn fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -2.0 * std::f64::consts::PI / len as f64;
        for s in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (wr, wi) = ((ang * k as f64).cos(), (ang * k as f64).sin());
                let (a, b) = (s + k, s + k + len / 2);
                let (xr, xi) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                re[b] = re[a] - xr;
                im[b] = im[a] - xi;
                re[a] += xr;
                im[a] += xi;
            }
        }
        len <<= 1;
    }
}

/// STFT magnitudes (Hann 1024, hop 256), frames x 513.
fn stft_mag(x: &[f32]) -> Vec<Vec<f64>> {
    const N: usize = 1024;
    const HOP: usize = 256;
    let win: Vec<f64> = (0..N)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / N as f64).cos())
        .collect();
    let mut out = Vec::new();
    let mut s = 0;
    while s + N <= x.len() {
        let mut re: Vec<f64> = (0..N).map(|i| x[s + i] as f64 * win[i]).collect();
        let mut im = vec![0.0; N];
        fft(&mut re, &mut im);
        out.push(
            (0..=N / 2)
                .map(|k| (re[k] * re[k] + im[k] * im[k]).sqrt())
                .collect(),
        );
        s += HOP;
    }
    out
}

/// (signal, noise) energies of the STFT magnitude difference: phase-blind, so a code flip that
/// keeps the sound's spectrum costs little here and a lot in waveform SNR.
pub fn spectral_energies(test: &[f32], reference: &[f32]) -> (f64, f64) {
    let (a, b) = (stft_mag(reference), stft_mag(test));
    let (mut s, mut n) = (0.0, 0.0);
    for (fa, fb) in a.iter().zip(&b) {
        for (x, y) in fa.iter().zip(fb) {
            s += x * x;
            n += (x - y) * (x - y);
        }
    }
    (s, n)
}

pub struct Evaluator {
    pub paths: ModelPaths,
    pub device: Device,
    pub refs: Vec<RefCase>,
    pub cache: QCache,
    pub codec: GpuCodec,
    /// The f16 argmax audio of each case (decoded once).
    ref_audio: Vec<Vec<f32>>,
    shape: Shape,
}

impl Evaluator {
    pub fn new(device: Device, paths: ModelPaths, reference: &Path) -> Result<Self> {
        let refs = load_reference(reference)?;
        let shape = Shape::of(&qwen3_tts::ModelConfig::load(&paths.model_dir.join("config.json"))?)?;
        let mut codec = GpuCodec::load(&device, &paths.codec_dir, WType::F16, CODEC_CMAX)?;
        let mut ref_audio = Vec::new();
        for r in &refs {
            codec.reset();
            ref_audio.push(codec.decode_next(&argmax_frames(&shape, &r.log, &r.codes))?);
        }
        Ok(Self {
            shape,
            paths,
            device,
            refs,
            cache: QCache::default(),
            codec,
            ref_audio,
        })
    }

    /// Every metric of `recipe` (see the module docs), as one JSON object.
    pub fn eval(
        &mut self,
        recipe: &Recipe,
        taps: bool,
        wav_dir: Option<&Path>,
    ) -> Result<serde_json::Value> {
        let t0 = Instant::now();
        let mut t = GpuTalker::load_with(
            &self.device,
            &self.paths.model_dir,
            Some(recipe),
            Some(&self.cache),
        )?;
        let load_s = t0.elapsed().as_secs_f64();
        let (mut kl_t, mut kl_p, mut ag_t, mut ag_p, mut n_t, mut n_p) =
            (0f64, 0f64, 0usize, 0usize, 0usize, 0usize);
        let (mut sig, mut noise) = (0f64, 0f64);
        let (mut ssig, mut snoise) = (0f64, 0f64);
        let mut per_case = Vec::new();
        let (tap_slots, hidden) = (t.shape.tap_slots(), t.shape.hidden());
        let mut tap_err = vec![(0f64, 0f64); tap_slots];
        for (ci, r) in self.refs.iter().enumerate() {
            let voice = Voice::resolve(&t.cfg, &r.speaker, &r.language)?;
            let (log, hid) =
                forced_run(&mut t, &r.ids, &voice, &r.codes, taps && !r.hid.is_empty())?;
            let (mut ckt, mut ckp) = (0f64, 0f64);
            for f in 0..r.codes.len() {
                for g in 0..CODEBOOKS {
                    let w = if g == 0 { t.shape.vocab } else { t.shape.pred_vocab };
                    let o = (f * CODEBOOKS + g) * LOG_VOCAB;
                    let (kl, same, _, _) = pick(&t.shape, &r.log[o..o + w], &log[o..o + w], g == 0);
                    if g == 0 {
                        kl_t += kl;
                        ckt += kl;
                        ag_t += same as usize;
                        n_t += 1;
                    } else {
                        kl_p += kl;
                        ckp += kl;
                        ag_p += same as usize;
                        n_p += 1;
                    }
                }
            }
            if !hid.is_empty() {
                for f in 0..r.codes.len() {
                    for s in 0..tap_slots {
                        let o = (f * tap_slots + s) * hidden;
                        let (a, b) = (&r.hid[o..o + hidden], &hid[o..o + hidden]);
                        tap_err[s].0 += a.iter().map(|&x| (x as f64).powi(2)).sum::<f64>();
                        tap_err[s].1 += a
                            .iter()
                            .zip(b)
                            .map(|(&x, &y)| ((x - y) as f64).powi(2))
                            .sum::<f64>();
                    }
                }
            }
            self.codec.reset();
            let audio = self.codec.decode_next(&argmax_frames(&self.shape, &log, &r.codes))?;
            let reference = &self.ref_audio[ci];
            let n = audio.len().min(reference.len());
            sig += reference[..n]
                .iter()
                .map(|&v| (v as f64).powi(2))
                .sum::<f64>();
            noise += audio[..n]
                .iter()
                .zip(&reference[..n])
                .map(|(&a, &b)| ((a - b) as f64).powi(2))
                .sum::<f64>();
            let (cs, cn) = spectral_energies(&audio[..n], &reference[..n]);
            ssig += cs;
            snoise += cn;
            if let Some(d) = wav_dir {
                crate::engine::write_wav(
                    &d.join(format!("{}-tf.wav", r.name)),
                    &audio,
                    self.codec.sample_rate,
                )?;
            }
            let frames = r.codes.len() as f64;
            per_case.push(serde_json::json!({"name": r.name, "frames": r.codes.len(),
                "kl_talker": ckt / frames, "kl_pred": ckp / (frames * 15.0),
                "snr_db": snr_db(&audio[..n], &reference[..n]), "spec_snr_db": 10.0 * (cs / cn.max(1e-30)).log10()}));
        }
        let ck = Ckpt::open(&self.paths.model_dir.join("model.safetensors"))?;
        let (bytes, weights) = recipe_bytes(&ck.st()?, recipe);
        let qbits: f64 = {
            let st = ck.st()?;
            let mut b = 0f64;
            for (name, tv) in st.tensors() {
                if let Some(f) = recipe.fmt_of(&name)
                    && tv.shape().len() == 2
                {
                    b += tv.shape().iter().product::<usize>() as f64 * f.bits();
                }
            }
            b / weights
        };
        let snr = if noise == 0.0 {
            200.0
        } else {
            10.0 * (sig / noise).log10()
        };
        let mut v = serde_json::json!({
            "recipe": recipe.to_json(),
            "talker_bytes": bytes, "avg_bits": qbits, "device_weight_bytes": t.weight_bytes,
            "kl_talker": kl_t / n_t as f64, "kl_pred": kl_p / n_p as f64,
            "kl": (kl_t + kl_p) / (n_t + n_p) as f64,
            "agree_talker": ag_t as f64 / n_t as f64, "agree_pred": ag_p as f64 / n_p as f64,
            "agree": (ag_t + ag_p) as f64 / (n_t + n_p) as f64,
            "snr_db": snr, "spec_snr_db": if snoise == 0.0 { 200.0 } else { 10.0 * (ssig / snoise).log10() }, "cases": per_case, "load_s": load_s, "eval_s": t0.elapsed().as_secs_f64(),
        });
        if taps {
            v["tap_rel_mse"] = tap_err
                .iter()
                .map(|(s, n)| if *s > 0.0 { n / s } else { 0.0 })
                .collect::<Vec<f64>>()
                .into();
        }
        Ok(v)
    }
}

/// The worker loop: claim `<dir>\todo\<label>.json` (rename into doing\), evaluate, write
/// `<dir>\done\<label>.json`. Ends when `<dir>\stop` exists and nothing is left, or after
/// `idle_s` without work. A recipe file may carry {"recipe": {...}, "taps": true, "wavs": true}.
pub fn serve(ev: &mut Evaluator, dir: &Path, idle_s: f64) -> Result<()> {
    let (todo, doing, done) = (dir.join("todo"), dir.join("doing"), dir.join("done"));
    for d in [&todo, &doing, &done] {
        std::fs::create_dir_all(d)?;
    }
    let me = std::process::id();
    let mut idle = Instant::now();
    loop {
        let mut items: Vec<PathBuf> = std::fs::read_dir(&todo)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        items.sort();
        let mut claimed = None;
        for p in items {
            let label = p.file_stem().unwrap().to_string_lossy().to_string();
            let mine = doing.join(format!("{label}.{me}.json"));
            if std::fs::rename(&p, &mine).is_ok() {
                claimed = Some((label, mine));
                break;
            }
        }
        let Some((label, path)) = claimed else {
            if dir.join("stop").exists() || idle.elapsed().as_secs_f64() > idle_s {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
            continue;
        };
        let job: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
        let recipe = Recipe::from_json(job.get("recipe").unwrap_or(&job))?;
        let taps = job.get("taps").and_then(|v| v.as_bool()).unwrap_or(false);
        let wavs = job
            .get("wavs")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            .then(|| dir.join("wavs").join(&label));
        if let Some(w) = &wavs {
            std::fs::create_dir_all(w)?;
        }
        let res = match ev.eval(&recipe, taps, wavs.as_deref()) {
            Ok(mut v) => {
                v["label"] = label.clone().into();
                v["worker"] = me.into();
                v
            }
            Err(e) => serde_json::json!({"label": label, "error": format!("{e:#}"), "worker": me}),
        };
        let tmp = done.join(format!("{label}.json.tmp"));
        std::fs::write(&tmp, serde_json::to_string(&res)?)?;
        std::fs::rename(&tmp, done.join(format!("{label}.json")))?;
        let _ = std::fs::remove_file(&path);
        eprintln!(
            "[{me}] {label}: {}",
            res.get("eval_s")
                .map_or("error".into(), |v| format!("{v:.1} s"))
        );
        idle = Instant::now();
    }
}
