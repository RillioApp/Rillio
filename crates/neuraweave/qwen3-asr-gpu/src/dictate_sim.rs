//! THE DICTATION HARNESS (research, E:\ml-tools\asr-research): drives a stream engine exactly as the voice input does
//! (crates/voice listen.rs: audio in 10 ms callbacks, every sample that arrived while the recognizer was busy pushed at
//! once, the stop's finish), on a SIMULATED real-time clock: audio arrives at its own time, a read occupies the device
//! for the time it measurably took, so latencies are what a live run on this device would show without waiting for
//! real time. Reads are memoised by (audio, request) across arms, each keeping the cost it measured the first time.
//!
//!   dictate-sim --backend B --set S.jsonl --arms A.jsonl --out F.jsonl [--model-dir D]
//! S: {"id", "audio" (16 kHz wav), "stop_s"?}; A: {"name", "engine": "baseline" | "dictate", policy fields..., "language"?}.
//! Out, per arm and clip: every text the person would see, with its simulated time, then the final.

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result};
use qwen3_asr::dictate::{Dictation, Said};
use qwen3_asr::policy::{Curve, Policy};
use qwen3_asr::stream::{Event, Stream, StreamConfig, join_finals};
use qwen3_asr::{AsrTokenizer, Recognizer, Request, Transcript};
use serde_json::{Value, json};

/// The microphone callback's size at 16 kHz (10 ms).
const CALLBACK: usize = 160;

struct Memo<'a> {
    inner: &'a mut dyn Recognizer,
    seen: HashMap<u64, (Transcript, f64)>,
    /// Device seconds spent by the reads of the current push.
    spent: f64,
    pub computed: usize,
    pub hits: usize,
    /// The clock's charge per measured second. The engine's own cadence reads the cost a transcript REPORTS
    /// (dictate.rs last_cost_s, from Transcript.timing), so the timing handed back is scaled the same way: at 0 the
    /// engine sees a device that reads instantly and the run is a function of the audio alone (repeatable); unscaled,
    /// the wall-clock timing moved the read schedule from run to run (measured 2026-12-06: the same binary twice at
    /// cost-scale 0 differed on 21 of 27 clips).
    cost_scale: f64,
}

fn scaled(mut t: Transcript, k: f64) -> Transcript {
    t.timing.mel_s *= k;
    t.timing.encoder_s *= k;
    t.timing.prefill_s *= k;
    t.timing.decode_s *= k;
    t
}

fn fnv(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= u64::from(*b);
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

impl Recognizer for Memo<'_> {
    fn transcribe(&mut self, wav: &[f32], r: &Request) -> Result<Transcript> {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        fnv(&mut h, bytemuck_f32(wav));
        for s in [&r.context, &r.prefix, r.language.as_deref().unwrap_or("-")] {
            fnv(&mut h, s.as_bytes());
            fnv(&mut h, &[0xff]);
        }
        if let Some((t, c)) = self.seen.get(&h) {
            self.spent += c;
            self.hits += 1;
            return Ok(scaled(t.clone(), self.cost_scale));
        }
        let t0 = Instant::now();
        let t = self.inner.transcribe(wav, r)?;
        let c = t0.elapsed().as_secs_f64();
        self.spent += c;
        self.computed += 1;
        self.seen.insert(h, (t.clone(), c));
        Ok(scaled(t, self.cost_scale))
    }
    fn tokenizer(&self) -> &AsrTokenizer {
        self.inner.tokenizer()
    }
}

fn bytemuck_f32(v: &[f32]) -> &[u8] {
    // SAFETY: f32 has no padding; the bytes are read only.
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), std::mem::size_of_val(v)) }
}

fn policy_of(a: &Value) -> Policy {
    let d = Policy::default();
    let f = |k: &str, v: f32| a.get(k).and_then(Value::as_f64).map_or(v, |x| x as f32);
    Policy {
        update_s: f("update", d.update_s),
        first_update_s: f("first", d.first_update_s),
        behind_audio_s: f("behind_audio", d.behind_audio_s),
        behind_text_words: a
            .get("behind_text")
            .and_then(Value::as_u64)
            .map_or(d.behind_text_words, |x| x as usize),
        reread_units: a
            .get("reread")
            .and_then(Value::as_u64)
            .map_or(d.reread_units, |x| x as usize),
        window_max_s: f("window_max", d.window_max_s),
        lookahead_max_s: f("lmax", d.lookahead_max_s),
        horizon_s: f("horizon", d.horizon_s),
        silence_gain: f("gain", d.silence_gain),
        curve: match a.get("curve").and_then(Value::as_str) {
            Some("exp") => Curve::Exp,
            Some("cosine") => Curve::Cosine,
            Some("linear") => Curve::Linear,
            _ => d.curve,
        },
        boundary_reads: a
            .get("boundary")
            .and_then(Value::as_u64)
            .map_or(d.boundary_reads, |x| x as usize),
        settle_punct: a
            .get("settle")
            .and_then(Value::as_bool)
            .unwrap_or(d.settle_punct),
        window_block_s: f("block", d.window_block_s),
        echo_cut_words: a
            .get("echo_cut")
            .and_then(Value::as_u64)
            .map_or(d.echo_cut_words, |x| x as usize),
    }
}

/// One engine behind one shape: (committed, undecided) after each push, and the final.
// One engine per arm, made once per clip: the size difference costs nothing.
#[allow(clippy::large_enum_variant)]
enum Engine {
    Baseline {
        s: Stream,
        finals: Vec<Event>,
        partial: Option<Event>,
    },
    Dictate(Box<Dictation>),
}

impl Engine {
    fn shown(&self) -> (String, String) {
        match self {
            Engine::Baseline {
                finals, partial, ..
            } => {
                let committed = join_finals(finals).text;
                let mut all = finals.clone();
                if let Some(Event::Partial { region, text }) = partial {
                    all.push(Event::Final {
                        region: *region,
                        language: String::new(),
                        text: text.clone(),
                        start_s: 0.0,
                        end_s: 0.0,
                        stop: qwen3_asr::Stop::Eos,
                    });
                }
                let whole = join_finals(&all).text;
                let tail = whole
                    .strip_prefix(&committed)
                    .unwrap_or(&whole)
                    .trim_start()
                    .to_string();
                (committed, tail)
            }
            Engine::Dictate(d) => (d.committed().to_string(), d.tail_text()),
        }
    }
    fn take(&mut self, events: Vec<Event>) {
        if let Engine::Baseline {
            finals, partial, ..
        } = self
        {
            for e in events {
                match e {
                    Event::Partial { .. } => *partial = Some(e),
                    Event::Final { .. } => {
                        *partial = None;
                        finals.push(e);
                    }
                }
            }
        }
    }
    fn push(&mut self, rec: &mut dyn Recognizer, x: &[f32]) -> Result<()> {
        match self {
            Engine::Baseline { s, .. } => {
                let ev = s.push(rec, x)?;
                self.take(ev);
            }
            Engine::Dictate(d) => {
                let _: Vec<Said> = d.push(rec, x)?;
            }
        }
        Ok(())
    }
    fn finish(&mut self, rec: &mut dyn Recognizer) -> Result<()> {
        match self {
            Engine::Baseline { s, .. } => {
                let ev = s.finish(rec)?;
                self.take(ev);
                if let Engine::Baseline { partial, .. } = self {
                    *partial = None;
                }
            }
            Engine::Dictate(d) => {
                let _ = d.finish(rec)?;
            }
        }
        Ok(())
    }
}

/// `cost_scale`: the clock charges each read this times its measured cost (1: this device as it ran; 0: a device that
/// reads instantly, the policy's own latency).
pub fn run(
    rec: &mut dyn Recognizer,
    device: &str,
    set: &Path,
    arms: &Path,
    out: &Path,
    cost_scale: f64,
) -> Result<()> {
    let clips: Vec<Value> = std::fs::read_to_string(set)?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?;
    let arms: Vec<Value> = std::fs::read_to_string(arms)?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?;
    let mut w = std::fs::File::create(out)?;
    let mut memo = Memo {
        inner: rec,
        seen: HashMap::new(),
        spent: 0.0,
        computed: 0,
        hits: 0,
        cost_scale,
    };
    // Warm-up outside every timed run (kernels compiled, graphs recorded).
    let warm = qwen3_asr_gpu::load_wav16k(Path::new(clips[0]["audio"].as_str().context("audio")?))?;
    memo.inner
        .transcribe(&warm[..warm.len().min(48_000)], &Request::default())?;
    memo.inner.transcribe(
        &warm[..warm.len().min(32_000)],
        &Request {
            prefix: "language English<asr_text>The".into(),
            ..Request::default()
        },
    )?;
    for clip in &clips {
        let wav = qwen3_asr_gpu::load_wav16k(Path::new(clip["audio"].as_str().context("audio")?))?;
        let stop = clip
            .get("stop_s")
            .and_then(Value::as_f64)
            .map_or(wav.len(), |s| ((s * 16_000.0) as usize).min(wav.len()));
        // A fresh memo per clip keeps memory bounded (arms of one clip share reads).
        memo.seen.clear();
        for arm in &arms {
            let name = arm["name"].as_str().unwrap_or("?");
            let mut engine = match arm["engine"].as_str() {
                Some("baseline") => {
                    let d = StreamConfig::default();
                    let cfg = StreamConfig {
                        update_s: arm
                            .get("update")
                            .and_then(Value::as_f64)
                            .map_or(d.update_s, |x| x as f32),
                        first_update_s: arm
                            .get("first")
                            .and_then(Value::as_f64)
                            .map_or(d.first_update_s, |x| x as f32),
                        ..d
                    };
                    Engine::Baseline {
                        s: Stream::new(cfg),
                        finals: vec![],
                        partial: None,
                    }
                }
                _ => {
                    let mut d = Dictation::new(policy_of(arm));
                    d.context = arm.get("context").and_then(Value::as_str).unwrap_or("").to_string();
                    // A forced language ("English"): the prompt's own header, never the first read's guess.
                    d.language = arm.get("language").and_then(Value::as_str).map(str::to_string);
                    Engine::Dictate(Box::new(d))
                }
            };
            let (mut fed, mut busy, mut spent_total) = (0usize, 0f64, 0f64);
            let mut shown: Vec<Value> = Vec::new();
            let mut last = (String::new(), String::new());
            let mut record = |t: f64, a: f64, e: &Engine, shown: &mut Vec<Value>| {
                let now = e.shown();
                if now != last {
                    shown.push(json!({"t": t, "a": a, "c": now.0, "u": now.1}));
                    last = now;
                }
            };
            let computed0 = memo.computed;
            while fed < stop {
                let t = busy.max((fed + CALLBACK) as f64 / 16_000.0);
                let upto = (((t * 16_000.0) as usize) / CALLBACK * CALLBACK)
                    .clamp(fed + CALLBACK.min(stop - fed), stop);
                memo.spent = 0.0;
                engine.push(&mut memo, &wav[fed..upto])?;
                spent_total += memo.spent;
                busy = t + memo.spent * cost_scale;
                fed = upto;
                record(busy, fed as f64 / 16_000.0, &engine, &mut shown);
            }
            let stop_t = busy.max(stop as f64 / 16_000.0);
            memo.spent = 0.0;
            engine.finish(&mut memo)?;
            spent_total += memo.spent;
            let final_t = stop_t + memo.spent * cost_scale;
            record(final_t, stop as f64 / 16_000.0, &engine, &mut shown);
            let (final_text, _) = engine.shown();
            let (edges, reads, read_audio_s) = match &engine {
                Engine::Dictate(d) => (
                    d.stats
                        .edges
                        .iter()
                        .map(|e| *e as f64 / 16_000.0)
                        .collect::<Vec<_>>(),
                    d.stats.reads,
                    d.stats.read_audio_s,
                ),
                Engine::Baseline { finals, .. } => (
                    finals
                        .iter()
                        .filter_map(|e| {
                            if let Event::Final { start_s, end_s, .. } = e {
                                Some([*start_s as f64, *end_s as f64])
                            } else {
                                None
                            }
                        })
                        .flatten()
                        .collect(),
                    0,
                    0.0,
                ),
            };
            writeln!(
                w,
                "{}",
                json!({
                    "arm": name, "clip": clip["id"], "device": device, "audio_s": wav.len() as f64 / 16_000.0, "stop_s": stop as f64 / 16_000.0,
                    "final_t": final_t, "final": final_text, "device_s": spent_total, "rtf": spent_total / (stop as f64 / 16_000.0),
                    "reads": reads, "read_audio_s": read_audio_s, "computed": memo.computed - computed0, "cost_scale": cost_scale, "edges": edges, "shown": shown,
                })
            )?;
            w.flush()?;
            eprintln!(
                "{name} {} final {:.2}s device {:.2}s",
                clip["id"],
                final_t - stop as f64 / 16_000.0,
                spent_total
            );
        }
    }
    eprintln!("reads computed {} memo hits {}", memo.computed, memo.hits);
    Ok(())
}
