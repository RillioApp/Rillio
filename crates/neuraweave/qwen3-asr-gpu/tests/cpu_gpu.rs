//! The voice input's CPU fallback over the shipped quantised component (all-q8, E:\ml-tools\qwen-asr-q\hf-repo
//! component-v1): the CPU recognizer reads the converted checkpoint (cpu_model), and its greedy tokens equal the GPU's
//! over the same files. Needs the component and the clip on this box; skipped (passes, says so) when they are absent.
//! Run: cargo test --release --test cpu_gpu -- --nocapture; the GPU half is ignored by default and runs through the
//! machine's GPU wrapper: gpu-go.ps1 -Label asr-parity -NeedMiB <peak> -- cargo test --release --test cpu_gpu -- --ignored

use std::path::Path;

use qwen3_asr::{AsrPaths, Recognizer, Request};

const COMPONENT: &str = r"E:\ml-tools\qwen-asr-q\hf-repo\component-v1";
/// A short clip (5.3 s, English) with the reference's text (E:\ml-tools\batch42\stt\golden\en_tts.json).
const CLIP: &str = r"E:\ml-tools\batch42\stt\clips\en01.wav";
const CLIP_TEXT: &str =
    "Please open the settings file and change the default model to the small one.";

fn inputs() -> Option<(AsrPaths, Vec<f32>)> {
    let dir = Path::new(COMPONENT);
    let paths = AsrPaths {
        model_dir: dir.join("model"),
        tokenizer: dir.join("tokenizer.json"),
    };
    if !paths.model_dir.join("model.safetensors").exists() || !Path::new(CLIP).exists() {
        eprintln!("SKIPPED: the component or the clip is absent");
        return None;
    }
    Some((paths, qwen3_asr_gpu::load_wav16k(Path::new(CLIP)).unwrap()))
}

#[test]
fn the_cpu_recognizer_reads_the_quantised_component() {
    let Some((paths, wav)) = inputs() else { return };
    let t = qwen3_asr_gpu::cpu_model(&paths)
        .unwrap()
        .transcribe(&wav, &Request::default())
        .unwrap();
    eprintln!("cpu: {:?}", t.raw);
    assert_eq!(t.parsed.text, CLIP_TEXT);
}

#[test]
#[ignore = "needs the GPU: run through gpu-go"]
fn cpu_and_gpu_decode_the_same_tokens() {
    let Some((paths, wav)) = inputs() else { return };
    let p = qwen3_asr_gpu::cpu_gpu(&paths, "vulkan", "discrete", &wav).unwrap();
    eprintln!(
        "cpu {} tokens in {:.1} s, gpu {} tokens, first diff {:?}",
        p.cpu.len(),
        p.cpu_s,
        p.gpu.len(),
        p.first_diff()
    );
    eprintln!("cpu: {:?}\ngpu: {:?}", p.cpu_text, p.gpu_text);
    assert!(
        p.exact(),
        "CPU and GPU tokens differ at {:?}",
        p.first_diff()
    );
}
