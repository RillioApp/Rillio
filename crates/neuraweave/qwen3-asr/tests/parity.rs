//! Parity with the official qwen-asr package (CPU f32 goldens, E:\ml-tools\batch42\stt\golden, made by
//! scripts\golden.py there). Needs the model and the goldens on this box; skipped (passes, says so)
//! when they are absent. Run: cargo test -p qwen3-asr --release --test parity -- --nocapture

use std::path::Path;

use candle_core::{DType, Device, Tensor};
use qwen3_asr::{AsrModel, AsrPaths, Recognizer, Request, encoder::rel};

const GOLDEN: &str = r"E:\ml-tools\batch42\stt\golden";
const CASES: [&str; 6] = [
    "en_libri",
    "en_long",
    "en_tts",
    "ja_tts",
    "ja_forced",
    "ja_short",
];

fn meta(case: &str) -> serde_json::Value {
    let s = std::fs::read_to_string(Path::new(GOLDEN).join(format!("{case}.json"))).unwrap();
    serde_json::from_str(&s).unwrap()
}

#[test]
fn parity_with_the_reference() {
    let paths = AsrPaths::default_paths();
    if !paths.model_dir.join("model.safetensors").exists() || !Path::new(GOLDEN).exists() {
        eprintln!("SKIPPED: model or goldens absent");
        return;
    }
    let dev = Device::Cpu;
    let mut model = AsrModel::load(&paths, &dev).unwrap();
    let mut failures = Vec::new();
    for case in CASES {
        let file = Path::new(GOLDEN).join(format!("{case}.safetensors"));
        if !file.exists() {
            eprintln!("{case}: no golden, skipped");
            continue;
        }
        let g = candle_core::safetensors::load(&file, &dev).unwrap();
        let m = meta(case);
        let wav: Vec<f32> = g["wav16k"].to_vec1().unwrap();
        let gmel = &g["mel"];
        let (bins, gframes) = gmel.dims2().unwrap();
        let mask_sum: i64 = g["feature_mask"].sum_all().unwrap().to_scalar().unwrap();

        // 1. Mel.
        let (mel, frames) = qwen3_asr::features(&model.mel, &wav).unwrap();
        let mel_t = Tensor::from_vec(mel.clone(), (bins, frames), &dev).unwrap();
        let mel_rel = if frames == gframes {
            rel(&mel_t, gmel).unwrap()
        } else {
            f32::INFINITY
        };

        // 2-3. Encoder from the golden's own mel (isolates the encoder), then from our mel.
        let gmel_v: Vec<f32> = gmel.flatten_all().unwrap().to_vec1().unwrap();
        let stem = model.encoder.stem(&gmel_v, gframes, &dev).unwrap();
        let stem_rel = rel(&stem, &g["layer0_in"]).unwrap();
        let enc = model.encoder.layers(&stem, gframes).unwrap();
        let enc_rel = rel(&enc, &g["audio_features"]).unwrap();
        let enc_ours = model.audio_features(&wav).unwrap();
        let enc_e2e_rel = rel(&enc_ours, &g["audio_features"]).unwrap();

        // 4-5. Prompt ids and the prefill's logits (from our own audio features).
        let language = m["language"].as_str().map(str::to_string);
        let req = Request {
            language: language.clone(),
            max_new_tokens: Some(512),
            ..Request::default()
        };
        let (ids, x) = model.prefill(&enc_ours, &req).unwrap();
        let gids: Vec<i64> = g["input_ids"].to_vec1().unwrap();
        let ids_ok = ids.iter().map(|&v| v as i64).eq(gids.iter().copied());
        let logits = model.prefill_logits(&x).unwrap();
        let logits_rel = rel(
            &Tensor::new(logits.as_slice(), &dev).unwrap(),
            &g["prefill_logits"].to_dtype(DType::F32).unwrap(),
        )
        .unwrap();

        // 6-7. The whole greedy decode, guard off (the reference's loop).
        let t = model.transcribe(&wav, &req).unwrap();
        let golden_tokens: Vec<i64> = g["generated"].to_vec1().unwrap();
        // The reference's sequence ends with the EOS it stopped on; ours stops before it.
        let gen_body: Vec<i64> = golden_tokens
            .iter()
            .copied()
            .take_while(|&v| v != 151643 && v != 151645)
            .collect();
        let tokens_ok = t
            .tokens
            .iter()
            .map(|&v| v as i64)
            .eq(gen_body.iter().copied());
        let first_diff = t
            .tokens
            .iter()
            .zip(&gen_body)
            .position(|(a, b)| *a as i64 != *b);
        let raw_ok = t.raw == m["raw"].as_str().unwrap();
        let line = format!(
            "{case}: frames {frames}/{gframes} (mask {mask_sum}) mel {mel_rel:.2e} stem {stem_rel:.2e} enc {enc_rel:.2e} enc(e2e) {enc_e2e_rel:.2e} \
             ids {ids_ok} logits {logits_rel:.2e} tokens {tokens_ok} ({} vs {}, first diff {first_diff:?}) raw {raw_ok} {:?} | {:?}",
            t.tokens.len(),
            gen_body.len(),
            t.raw,
            t.timing
        );
        eprintln!("{line}");
        let ok = frames == gframes
            && mel_rel < 1e-4
            && stem_rel < 1e-4
            && enc_rel < 1e-4
            && enc_e2e_rel < 1e-3
            && ids_ok
            && logits_rel < 1e-3
            && tokens_ok
            && raw_ok;
        if !ok {
            failures.push(line);
        }
    }
    assert!(
        failures.is_empty(),
        "parity failures:\n{}",
        failures.join("\n")
    );
}
