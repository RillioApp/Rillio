# qwen3-tts

Inference core for Qwen3-TTS-12Hz CustomVoice (the nine preset speakers), in Rust on
[candle](https://github.com/huggingface/candle): text tokenizer, talker, code predictor and the 12 Hz
codec decoder. Standalone: it depends on nothing in this repo, so Rillio can use it as is.

- `Qwen3Tts::load(&ModelPaths, &Device)`, then `stream(ids, voice, options)`: `frames` yields one
  80 ms frame (16 codes) at a time and `codec.decode_span` turns frames into 24 kHz samples while
  the talker keeps running. `synthesize` does both in one call.
- Architecture, the stack decision and the goldens: `E:\ml-tools\qwen-tts-rs\architecture.md`
  (moves into `docs/` with the desktop integration slice).

## Parity

`tests/parity.rs` holds the port to the Python reference (qwen-tts, torch CPU float32, greedy):
identical text tokens and codes for every frame, and float tolerances on the prefill, the talker's
first step, the codec's intermediates and the waveform. It needs the model and the goldens:

```
cargo test -p qwen3-tts --release --test parity -- --ignored --nocapture
```

## Measuring

```
cargo run -p qwen3-tts --release --example speak -- --text "Hello there." --out E:\ml-tools\qwen-tts-rs\hello.wav
```
prints first-audio time, real-time factor and peak memory as one JSON line.

## Open items

- The model repo ships `vocab.json` + `merges.txt`, not `tokenizer.json`; the file used here is
  exported from the reference tokenizer. The download slice ships or builds it.
- `[profile.release.package.*] opt-level = 3` (root Cargo.toml) is not yet measured against the
  app's `"s"`.
