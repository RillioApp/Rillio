//! THE ONE-TAKE PROBE (batch 49, tracker rows 108 / 91): a reply read three ways on the same engine and seed.
//!   a  per sentence, no context (as shipped before the reading context)
//!   b  per sentence, the previous sentence's text + audio in context (the reading context's default; never a failed
//!      sentence fed back; reset at a paragraph)
//!   c  ONE dual-track generation over the whole reply (streaming text), cut into its sentences by reading::Splitter
//!   (w, the whole reply with its text in the prefill, ran on the first build of this probe: probe-w)
//! usage: read_probe <component dir> <replies.json> <out dir> <arms a,b,c> <seeds 1,2> [backend gpu-wgpu:vulkan:discrete]
//! replies.json: [{"id", "language", "voices": [..], "paragraphs": [[sentence, ...], ...], "join": " "}]
//! Writes <out>/<arm>.s<seed>/<voice>/<id>.wav (the reply as heard: the sentences back to back, as the player plays them)
//! and <id>-<k>.wav (sentence k, 1-based), 16-bit; one JSON line per read in <out>/runs.jsonl.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use qwen3_tts::{ModelPaths, Options};
use qwen3_tts_gpu::context::{Part, ReadingContext, Role};
use qwen3_tts_gpu::engine::{Backend, Engine, Request, Speaker};
use qwen3_tts_gpu::gemm::WType;
use qwen3_tts_gpu::reading::{FRAME, SILENCE_RMS, read_take};
use serde_json::{Value, json};

fn wav16(path: &Path, samples: &[f32], rate: u32) -> Result<()> {
    std::fs::create_dir_all(path.parent().unwrap())?;
    let spec = hound::WavSpec { channels: 1, sample_rate: rate, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(path, spec)?;
    for s in samples {
        w.write_sample((s.clamp(-1.0, 1.0) * 32767.0).round() as i16)?;
    }
    w.finalize()?;
    Ok(())
}

fn quiet(x: &[f32]) -> Vec<bool> {
    x.chunks(FRAME / 2).map(|w| (w.iter().map(|v| v * v).sum::<f32>() / w.len() as f32).sqrt() < SILENCE_RMS).collect()
}

/// The pause heard at a join (seconds): the quiet steps on both sides of `at` in `x`.
fn pause_at(x: &[f32], at: usize) -> f64 {
    let q = quiet(x);
    let s = (at / (FRAME / 2)).min(q.len().saturating_sub(1));
    let (mut a, mut b) = (s, s);
    while a > 0 && q[a - 1] {
        a -= 1;
    }
    while b < q.len() && q[b] {
        b += 1;
    }
    if !q.get(s).copied().unwrap_or(false) && !(s > 0 && q[s - 1]) {
        return 0.0;
    }
    (b - a) as f64 * (FRAME / 2) as f64 / 24000.0
}

fn main() -> Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let component = PathBuf::from(&a[1]);
    let replies: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&a[2])?)?;
    let out = PathBuf::from(&a[3]);
    let arms: Vec<String> = a[4].split(',').map(String::from).collect();
    let seeds: Vec<u64> = a[5].split(',').map(|s| s.parse().unwrap()).collect();
    let backend = Backend::parse(a.get(6).map_or("gpu-wgpu:vulkan:discrete", |s| s.as_str()))?;
    let paths = ModelPaths::in_dir(&component.join("model"), &component.join("tokenizer.json"));
    let t = Instant::now();
    let mut engine = Engine::load(&backend, &paths, WType::F16)?;
    eprintln!("load {:.2} s on {}", t.elapsed().as_secs_f64(), engine.device_name());
    let rate = engine.sample_rate();
    std::fs::create_dir_all(&out)?;
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open(out.join("runs.jsonl"))?;
    // Warm-up: every kernel compiled and the frame graph recorded before any timing.
    {
        let req = Request { text: "Warm up.", speaker: Speaker::Preset("ryan"), language: "english", options: Options::shipped(1), first_frames: 4, chunk_frames: 12, context: None, streaming_text: false };
        engine.speak(&req, &mut |_| true)?;
        let req = Request { streaming_text: true, ..req };
        engine.speak(&req, &mut |_| true)?;
    }
    for reply in &replies {
        let id = reply["id"].as_str().context("id")?;
        let language = reply["language"].as_str().unwrap_or("english");
        let join = reply["join"].as_str().unwrap_or(" ");
        let paragraphs: Vec<Vec<String>> = serde_json::from_value(reply["paragraphs"].clone())?;
        let sentences: Vec<(String, bool)> = paragraphs.iter().flat_map(|p| p.iter().enumerate().map(|(i, s)| (s.clone(), i == 0))).collect();
        let voices: Vec<String> = serde_json::from_value(reply["voices"].clone())?;
        for voice in &voices {
            for &seed in &seeds {
                for arm in &arms {
                    let dir = out.join(format!("{arm}.s{seed}")).join(voice);
                    let options = Options::shipped(seed);
                    let t0 = Instant::now();
                    let mut first_audio: Option<f64> = None;
                    let mut segments: Vec<Vec<f32>> = Vec::new();
                    let mut capped = Vec::new();
                    let mut extra = json!({});
                    let mut compute = 0.0;
                    match arm.as_str() {
                        "a" | "b" => {
                            let mut prev: Option<(String, Vec<Vec<u32>>)> = None;
                            for (text, para_start) in &sentences {
                                if *para_start {
                                    prev = None; // the guard: reset per paragraph
                                }
                                let ctx = match (&prev, arm.as_str()) {
                                    (Some((t, c)), "b") => Some(ReadingContext { parts: vec![(Role::Reader, Part::Icl { text: t.clone(), codes: c.clone() })] }),
                                    _ => None,
                                };
                                let fitted = match ctx {
                                    Some(c) => Some(engine.fit_context(c, text)?.0),
                                    None => None,
                                };
                                let req = Request { text, speaker: Speaker::Preset(voice), language, options, first_frames: 4, chunk_frames: 12, context: fitted.as_ref(), streaming_text: false };
                                let mut seg = Vec::new();
                                let ts = Instant::now();
                                let r = engine.speak(&req, &mut |b| {
                                    if first_audio.is_none() {
                                        first_audio = Some(t0.elapsed().as_secs_f64());
                                    }
                                    seg.extend_from_slice(b);
                                    true
                                })?;
                                compute += ts.elapsed().as_secs_f64();
                                capped.push(r.capped);
                                // The feedback guard: a capped sentence is never context.
                                prev = (!r.capped && !r.stopped).then(|| (text.clone(), r.codes.clone()));
                                segments.push(seg);
                            }
                        }
                        "cw" => {
                            // A paragraph read as TWO takes (the worker's window past TAKE_TOKENS_MAX): the second after
                            // the first's last sentence, in-context (its words and frames), when it came out whole.
                            segments = vec![Vec::new(); sentences.len()];
                            let mut takes = Vec::new();
                            let mut base = 0usize;
                            let ts = Instant::now();
                            for para in &paragraphs {
                                let half = para.len().div_ceil(2);
                                let mut before: Option<ReadingContext> = None;
                                for (from, to) in [(0, half), (half, para.len())] {
                                    if from == to {
                                        continue;
                                    }
                                    let words: Vec<&str> = para[from..to].iter().map(String::as_str).collect();
                                    let fitted = match before.take() {
                                        Some(c) => Some(engine.fit_context(c, words[0])?.0),
                                        None => None,
                                    };
                                    let r = read_take(&mut engine, &words, join, Speaker::Preset(voice), language, options, 4, 12, fitted.as_ref(), &mut |k, b| {
                                        if first_audio.is_none() {
                                            first_audio = Some(t0.elapsed().as_secs_f64());
                                        }
                                        segments[base + from + k].extend_from_slice(b);
                                        true
                                    })?;
                                    capped.push(r.capped);
                                    takes.push(json!({"frames": r.frames, "context": fitted.as_ref().map(|c| !c.is_empty()), "whole": r.sentences.iter().map(|s| s.whole).collect::<Vec<_>>()}));
                                    if let Some(last) = r.sentences.last().filter(|s| s.whole && r.sentences.iter().all(|s| s.whole)) {
                                        before = Some(ReadingContext { parts: vec![(Role::Reader, Part::Icl { text: para[to - 1].clone(), codes: last.codes.clone() })] });
                                    }
                                }
                                base += para.len();
                            }
                            compute += ts.elapsed().as_secs_f64();
                            extra = json!({"takes": takes});
                        }
                        "c" => {
                            // As the worker reads: one take per paragraph (no context across a paragraph: the guard's reset).
                            segments = vec![Vec::new(); sentences.len()];
                            let mut cuts_all = Vec::new();
                            let mut base = 0usize;
                            let ts = Instant::now();
                            for para in &paragraphs {
                                let words: Vec<&str> = para.iter().map(String::as_str).collect();
                                let r = read_take(&mut engine, &words, join, Speaker::Preset(voice), language, options, 4, 12, None, &mut |k, b| {
                                    if first_audio.is_none() {
                                        first_audio = Some(t0.elapsed().as_secs_f64());
                                    }
                                    segments[base + k].extend_from_slice(b);
                                    true
                                })?;
                                capped.push(r.capped);
                                cuts_all.push(json!({"frames": r.frames, "whole": r.sentences.iter().map(|s| s.whole).collect::<Vec<_>>()}));
                                base += para.len();
                            }
                            compute += ts.elapsed().as_secs_f64();
                            extra = json!({"takes": cuts_all});
                        }                        other => anyhow::bail!("arm {other}"),
                    }
                    let mut heard = Vec::new();
                    let mut joins = Vec::new();
                    let mut bounds = Vec::new();
                    for (k, seg) in segments.iter().enumerate() {
                        if k > 0 {
                            joins.push(heard.len());
                        }
                        bounds.push(json!([heard.len(), heard.len() + seg.len()]));
                        heard.extend_from_slice(seg);
                        wav16(&dir.join(format!("{id}-{}.wav", k + 1)), seg, rate)?;
                    }
                    wav16(&dir.join(format!("{id}.wav")), &heard, rate)?;
                    let pauses: Vec<f64> = joins.iter().map(|&j| pause_at(&heard, j)).collect();
                    let audio_s = heard.len() as f64 / rate as f64;
                    let mut line = json!({"arm": arm, "seed": seed, "voice": voice, "reply": id, "language": language,
                        "sentences": sentences.iter().map(|(s, _)| s.clone()).collect::<Vec<_>>(),
                        "firstAudioS": first_audio, "computeS": compute, "audioS": audio_s, "rtf": compute / audio_s.max(1e-9),
                        "joinPausesS": pauses, "bounds": bounds, "capped": capped});
                    if let (Value::Object(m), Value::Object(e)) = (&mut line, extra) {
                        m.extend(e);
                    }
                    writeln!(log, "{line}")?;
                    eprintln!("{arm}.s{seed} {voice} {id}: audio {audio_s:.1} s first {:.3} s rtf {:.3} joins {:?}", first_audio.unwrap_or(-1.0), compute / audio_s, pauses.iter().map(|p| (p * 100.0).round() / 100.0).collect::<Vec<_>>());
                }
            }
        }
    }
    Ok(())
}
