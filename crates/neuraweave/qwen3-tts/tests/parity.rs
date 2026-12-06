//! Parity with the Python reference (qwen-tts 0.x, torch, CPU, float32, greedy).
//!
//! Needs the model and the goldens on disk, so it is ignored by default:
//!   cargo test -p qwen3-tts --release --test parity -- --ignored --nocapture
//! Paths: QWEN_TTS_MODEL_DIR, QWEN_TTS_TOKENIZER, QWEN_TTS_GOLDEN_DIR (defaults: this box's).
//! The goldens are made by E:\ml-tools\qwen-tts-rs\scripts\golden.py.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use candle_core::{Device, Tensor};
use qwen3_tts::codec::CHUNK_FRAMES;
use qwen3_tts::{ModelPaths, Options, Qwen3Tts};

/// Tolerances, as max |rust - python| / max |python| over a tensor. Both sides are f32 from the
/// same bf16 weights; the gap is summation order (candle's gemm vs torch's). Each is about 10x the
/// error measured on 2026-11-18 (en: embeds 7e-8, step-0 hidden 6e-7, logits 1.4e-6, codec 9e-7,
/// waveform 4.6e-6 absolute; ja: 7e-8, 4.7e-7, 1.1e-6, codec 1.5e-6, waveform 3e-7 over 359 frames,
/// past the 300-frame chunk seam), so a real regression fails and float noise does not.
/// Codes must match exactly (58 en and 359 ja frames did). Greedy ja never reaches end-of-speech
/// (it decays to silence), so its golden stops at the reference's cap; parity holds regardless.
const EMBED_TOL: f32 = 1e-6;
const HIDDEN_TOL: f32 = 1e-5;
const CODEC_TOL: f32 = 1e-5;
/// Waveform: max absolute error in full-scale units (|sample| <= 1).
const WAV_TOL: f32 = 5e-5;
/// The reference's max_new_tokens counts talker picks; the last pick's frame is never predicted.
fn max_frames(meta: &serde_json::Value) -> usize {
    meta["max_new_tokens"]
        .as_u64()
        .map_or(600, |n| n as usize - 1)
}

fn env_path(name: &str, default: &str) -> PathBuf {
    std::env::var_os(name)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(default))
}

fn model() -> &'static Mutex<Qwen3Tts> {
    static MODEL: OnceLock<Mutex<Qwen3Tts>> = OnceLock::new();
    MODEL.get_or_init(|| {
        let dir = env_path(
            "QWEN_TTS_MODEL_DIR",
            r"E:\models\Qwen3-TTS-0.6B-CustomVoice",
        );
        let tok = env_path(
            "QWEN_TTS_TOKENIZER",
            r"E:\ml-tools\qwen-tts-rs\tokenizer\tokenizer.json",
        );
        Mutex::new(
            Qwen3Tts::load(&ModelPaths::in_dir(&dir, &tok), &Device::Cpu).expect("model loads"),
        )
    })
}

struct Golden {
    tensors: std::collections::HashMap<String, Tensor>,
    meta: serde_json::Value,
}

fn golden(name: &str) -> Golden {
    let dir = env_path("QWEN_TTS_GOLDEN_DIR", r"E:\ml-tools\qwen-tts-rs\golden");
    let tensors =
        candle_core::safetensors::load(dir.join(format!("{name}.safetensors")), &Device::Cpu)
            .expect("golden");
    let meta = serde_json::from_str(
        &std::fs::read_to_string(dir.join(format!("{name}.json"))).expect("meta"),
    )
    .expect("json");
    Golden { tensors, meta }
}

fn rel_err(rust: &Tensor, python: &Tensor) -> f32 {
    assert_eq!(rust.dims(), python.dims(), "shape");
    let diff = (rust - python)
        .unwrap()
        .abs()
        .unwrap()
        .max_all()
        .unwrap()
        .to_scalar::<f32>()
        .unwrap();
    let scale = python
        .abs()
        .unwrap()
        .max_all()
        .unwrap()
        .to_scalar::<f32>()
        .unwrap();
    diff / scale
}

fn ids(t: &Tensor) -> Vec<u32> {
    t.to_vec1::<i64>()
        .unwrap()
        .into_iter()
        .map(|v| v as u32)
        .collect()
}

fn frames_of(t: &Tensor) -> Vec<Vec<u32>> {
    t.to_vec2::<i64>()
        .unwrap()
        .into_iter()
        .map(|f| f.into_iter().map(|v| v as u32).collect())
        .collect()
}

fn check_case(name: &str) {
    let g = golden(name);
    let text = g.meta["text"].as_str().unwrap();
    let mut tts = model().lock().unwrap();

    let input_ids = tts.input_ids(text).unwrap();
    assert_eq!(
        input_ids,
        ids(&g.tensors["input_ids"]),
        "{name}: text tokens"
    );

    let voice = tts
        .voice(
            g.meta["speaker"].as_str().unwrap(),
            g.meta["language"].as_str().unwrap(),
        )
        .unwrap();
    let prefill = tts.prefill(&input_ids, &voice).unwrap().squeeze(0).unwrap();
    let e = rel_err(&prefill, &g.tensors["prefill_embeds"]);
    println!("{name}: prefill embeds rel err {e:.2e}");
    assert!(e <= EMBED_TOL, "{name}: prefill embeds {e}");

    let mut frames = tts
        .stream(&input_ids, &voice, Options::greedy(max_frames(&g.meta)))
        .unwrap()
        .frames;
    let hidden = frames.prefill_hidden.flatten_all().unwrap();
    let e = rel_err(&hidden, &g.tensors["prefill_last_hidden"]);
    println!("{name}: step-0 hidden rel err {e:.2e}");
    assert!(e <= HIDDEN_TOL, "{name}: step-0 hidden {e}");
    let logits = Tensor::new(frames.prefill_logits.as_slice(), &Device::Cpu).unwrap();
    let e = rel_err(&logits, &g.tensors["prefill_logits"]);
    println!("{name}: step-0 logits rel err {e:.2e}");
    assert!(e <= HIDDEN_TOL, "{name}: step-0 logits {e}");

    let rust_frames = frames.by_ref().collect::<anyhow::Result<Vec<_>>>().unwrap();
    drop(frames);
    let golden_frames = frames_of(&g.tensors["codes"]);
    let first_diff = rust_frames
        .iter()
        .zip(&golden_frames)
        .position(|(a, b)| a != b);
    println!(
        "{name}: frames rust {} python {}, first differing frame {first_diff:?}",
        rust_frames.len(),
        golden_frames.len()
    );
    assert_eq!(first_diff, None, "{name}: codes differ");
    assert_eq!(
        rust_frames.len(),
        golden_frames.len(),
        "{name}: frame count"
    );

    // The reference's intermediates are those of its first decode chunk.
    let first_chunk = &golden_frames[..golden_frames.len().min(CHUNK_FRAMES)];
    let trace = tts.codec.decode_once(first_chunk).unwrap();
    let e = rel_err(
        &trace.pre_conv.squeeze(0).unwrap(),
        &g.tensors["dec_pre_conv"],
    );
    println!("{name}: codec pre_conv rel err {e:.2e}");
    assert!(e <= CODEC_TOL, "{name}: codec pre_conv {e}");
    let e = rel_err(
        &trace.pre_transformer.squeeze(0).unwrap(),
        &g.tensors["dec_pre_transformer"],
    );
    println!("{name}: codec transformer rel err {e:.2e}");
    assert!(e <= CODEC_TOL, "{name}: codec transformer {e}");
    let wav = Tensor::new(
        tts.codec.decode(&golden_frames).unwrap().as_slice(),
        &Device::Cpu,
    )
    .unwrap();
    let python_wav = &g.tensors["wav"];
    let max_abs = (&wav - python_wav)
        .unwrap()
        .abs()
        .unwrap()
        .max_all()
        .unwrap()
        .to_scalar::<f32>()
        .unwrap();
    println!(
        "{name}: waveform max abs err {max_abs:.2e} over {} samples",
        python_wav.dim(0).unwrap()
    );
    assert!(max_abs <= WAV_TOL, "{name}: waveform {max_abs}");
}

/// A speaker given as a vector is that vector in the speaker row: a preset's own row gives the
/// preset's prefill bit for bit, and another vector changes that row alone.
#[test]
#[ignore = "needs the model on disk"]
fn speaker_vector_replaces_the_speaker_row() {
    let tts = model().lock().unwrap();
    let ids = tts.input_ids("A speaker vector replaces one row.").unwrap();
    let presets = tts.preset_speakers().unwrap();
    assert_eq!(presets.len(), 9, "the CustomVoice presets");
    let (name, row) = presets.iter().find(|(n, _)| n == "ryan").unwrap();
    let preset = tts
        .prefill(&ids, &tts.voice(name, "english").unwrap())
        .unwrap()
        .squeeze(0)
        .unwrap()
        .to_vec2::<f32>()
        .unwrap();
    let same = tts
        .prefill(&ids, &tts.voice_of_vector(row, "english").unwrap())
        .unwrap()
        .squeeze(0)
        .unwrap()
        .to_vec2::<f32>()
        .unwrap();
    assert_eq!(preset, same, "a preset's row as a vector is the preset");

    let other = &presets.iter().find(|(n, _)| n == "vivian").unwrap().1;
    let moved = tts
        .prefill(&ids, &tts.voice_of_vector(other, "english").unwrap())
        .unwrap()
        .squeeze(0)
        .unwrap()
        .to_vec2::<f32>()
        .unwrap();
    let differing: Vec<usize> = (0..preset.len())
        .filter(|&i| preset[i] != moved[i])
        .collect();
    // Rows: 3 role, then think, think_bos, language, think_eos, the speaker (index 7), pad.
    assert_eq!(differing, vec![7], "only the speaker row moves");
    assert!(
        tts.voice_of_vector(&row[..10], "english").is_err(),
        "a short vector is refused"
    );
}

#[test]
#[ignore = "needs the model and the goldens on disk"]
fn english_matches_reference() {
    check_case("en");
}

#[test]
#[ignore = "needs the model and the goldens on disk"]
fn japanese_matches_reference() {
    check_case("ja");
}
