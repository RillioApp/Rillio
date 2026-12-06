//! THE ALIGNMENT QUESTION (one-take probe): does a talker attention head follow the text track, so the token being
//! SPOKEN can be read off the generation itself? One dual-track take per (reply, voice, seed), plain launches with the
//! attention probe (kernels attention_probe): per frame, per layer, per head, the expected key position and the argmax.
//! usage: align_probe <component> <replies.json> <out dir> <seeds 1,2>
//! Writes <out>/<id>.<voice>.s<seed>.{wav,probe.f32,json}: the json has the prefill rows (text token i sits at key
//! position rows - 1 + i), the sentences' token ranges in the whole text, the frames and the codes.

use std::path::PathBuf;

use anyhow::Result;
use qwen3_tts::{ModelPaths, Options, Voice};
use qwen3_tts_gpu::engine::{Backend, Engine, Request, Speaker, write_wav};
use qwen3_tts_gpu::gemm::WType;
use qwen3_tts_gpu::talker::TALKER_MAX_POS;
use serde_json::{Value, json};

fn main() -> Result<()> {
    // SAFETY: set before any thread reads it.
    unsafe { std::env::set_var("QWEN_TTS_PLAIN", "1") };
    let a: Vec<String> = std::env::args().collect();
    let component = PathBuf::from(&a[1]);
    let replies: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&a[2])?)?;
    let out = PathBuf::from(&a[3]);
    let seeds: Vec<u64> = a[4].split(',').map(|s| s.parse().unwrap()).collect();
    std::fs::create_dir_all(&out)?;
    let paths = ModelPaths::in_dir(&component.join("model"), &component.join("tokenizer.json"));
    let mut engine = Engine::load(&Backend::parse("gpu-wgpu:vulkan:discrete")?, &paths, WType::F16)?;
    let shape = match &engine {
        Engine::Gpu(g) => g.talker.shape,
        _ => unreachable!(),
    };
    let (layers, heads, hidden) = (shape.talker_layers, shape.talker.heads, shape.hidden());
    let per_frame = layers * heads * 2;
    if let Engine::Gpu(g) = &mut engine {
        g.talker.attn_probe = Some(g.talker.gpu.zeros(TALKER_MAX_POS * per_frame));
    }
    for reply in &replies {
        let id = reply["id"].as_str().unwrap();
        let language = reply["language"].as_str().unwrap_or("english");
        let join = reply["join"].as_str().unwrap_or(" ");
        let paragraphs: Vec<Vec<String>> = serde_json::from_value(reply["paragraphs"].clone())?;
        let sentences: Vec<String> = paragraphs.into_iter().flatten().collect();
        let whole = sentences.join(join);
        let voices: Vec<String> = serde_json::from_value(reply["voices"].clone())?;
        // Each sentence's token range in the whole text: the tokens of the text through it (a prefix tokenizes as the
        // whole does up to a sentence end in these texts; checked by the sum against the whole).
        let mut ends = Vec::new();
        for k in 1..=sentences.len() {
            ends.push(engine.text_tokens(&sentences[..k].join(join))?);
        }
        for voice in &voices {
            for &seed in &seeds {
                let (rows, track) = match &engine {
                    Engine::Gpu(g) => {
                        let ids = g.text.encode(&whole)?;
                        let v = Voice::resolve(&g.talker.cfg, voice, language)?;
                        let (p, t) = g.talker.prefill_embeds_streaming(&ids, &v)?;
                        (p.len() / hidden, t.len() / hidden)
                    }
                    _ => unreachable!(),
                };
                let req = Request { text: &whole, speaker: Speaker::Preset(voice), language, options: Options::shipped(seed), first_frames: 4, chunk_frames: 12, context: None, streaming_text: true };
                let mut samples = Vec::new();
                let r = engine.speak(&req, &mut |b| {
                    samples.extend_from_slice(b);
                    true
                })?;
                let log = match &engine {
                    Engine::Gpu(g) => g.talker.gpu.read_f32(g.talker.attn_probe.as_ref().unwrap()),
                    _ => unreachable!(),
                };
                let stem = format!("{id}.{voice}.s{seed}");
                write_wav(&out.join(format!("{stem}.wav")), &samples, 24000)?;
                let used = &log[..r.frames.min(TALKER_MAX_POS) * per_frame];
                std::fs::write(out.join(format!("{stem}.probe.f32")), bytemuck::cast_slice(used))?;
                std::fs::write(out.join(format!("{stem}.json")), json!({"rows": rows, "track": track, "ends": ends, "wholeTokens": engine.text_tokens(&whole)?,
                    "sentences": sentences, "frames": r.frames, "layers": layers, "heads": heads, "codes": r.codes, "capped": r.capped}).to_string())?;
                eprintln!("{stem}: {} frames, rows {rows}, track {track}, ends {ends:?}", r.frames);
            }
        }
    }
    Ok(())
}
