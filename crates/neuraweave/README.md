# NeuraWeave's speech recognizer, copied

AI subtitles (`apps/desktop/src-tauri/src/transcribe.rs`) recognize speech with
NeuraWeave's Qwen3-ASR-0.6B engine: Rust GPU inference on CubeCL over wgpu
(Vulkan first), the all-q8 checkpoint (about 842 MB, downloaded on the viewer's
yes). It replaced whisper.cpp on 2026-12-06 (Michael's decision): whisper ran on
the CPU and its AVX-512 code crashed Rillio 0.1.52 on a machine without it.

Copied from F:\NeuraWeave\Apps\desktop at commit
69119fb279f189e2c6c98706dfb1705c73041789 (int74-merge3), unmodified (each
crate's README-RILLIO.md says so). NeuraWeave will open-source them later; until
then this is a copy, not a fork: a change belongs upstream first.

| crate | why Rillio needs it |
|---|---|
| qwen3-asr-gpu | the recognizer the shell runs (`model::GpuAsr`) |
| qwen3-asr | the mel front end, the prompt, transcript parsing, the `Recognizer` trait |
| qwen3-tts-gpu | the GPU layer qwen3-asr-gpu is built on (buffers, quantised weights, kernels, GEMM) |
| qwen3-tts | the Qwen3 decoder layer stack qwen3-asr reuses |
| vendor/cubecl-wgpu | cubecl-wgpu 0.11.4 with NeuraWeave's marked patches |

Nothing here does text to speech for Rillio: the two `qwen3-tts*` crates are
the shared core the recognizer links. NeuraWeave's app crate (`crates/voice`:
the TTS worker, dictation, the microphone, its downloader) is not copied.

## How Rillio builds them

- `Cargo.toml` here is a stand-in for NeuraWeave's root workspace: it carries
  the `[workspace.package]` keys qwen3-asr and qwen3-tts inherit, so their
  manifests stay as copied. The root Rillio workspace excludes this folder.
- The shell depends on `qwen3-asr-gpu` and `qwen3-asr` by path (desktop only)
  and repeats the `[patch.crates-io]` for `vendor/cubecl-wgpu` (a patch only
  applies from the workspace being built).
- The recognizer is GPU only in Rillio: no GPU, no AI subtitles (the start
  refuses with a message). The CPU path in qwen3-asr is not wired up.
