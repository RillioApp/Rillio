# qwen3-tts-gpu (copied from NeuraWeave)

Copied unmodified from NeuraWeave for Rillio's AI subtitles (Michael, 2026-12-06:
"sounds good for now, later it will be open source").

- Source repo: F:\NeuraWeave\Apps\desktop, path `crates/qwen3-tts-gpu`
- Source commit: 69119fb279f189e2c6c98706dfb1705c73041789 (branch int74-merge3,
  2026-12-06 19:34 +0200), copied with `git archive`.
- Role in Rillio: not text-to-speech in Rillio: the shared GPU layer qwen3-asr-gpu is built on (device buffers, checkpoint mapping, the quantised weight formats, the Qwen3 decode kernels, the tiled GEMM, the adapter list).

Every file in this folder is as at that commit except this README-RILLIO.md.
See ../README.md for why these crates and how Rillio builds them.
