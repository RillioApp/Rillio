# Vendored crates

## cubecl-wgpu 0.11.4, patched (the generated-shader cache; the upload work)

Three files differ from upstream: `src/compute/server.rs` (the shader cache below, the upload counters and the pipelined
flush's state), `src/compute/stream.rs` (the pipelined flush and the counters inside `write_to_buffer`, the staging
cleanup in `cleanup_memory`) and `src/compute/mem_manager.rs` (`cleanup_staging`). Every change is marked `NEURAWEAVE
PATCH`. The upload work (batch 50, docs/design/wave-9/read-aloud.md "Held in RAM"):

- THE PIPELINED FLUSH: upstream submits and WAITS every 64 queue writes, so the host's copies into staging and the GPU's
  transfers never overlap, and on a GPU shared with other work every wait queues behind it (measured: 18 waits, 4.3 s of a
  voice load's 5.6 s on the device thread). Here a flush is submitted at 64 writes or 64 MiB pending, and only the oldest
  submissions are waited for once more than 256 MiB are in flight (the same bound on staging held). `NEURAWEAVE_WGPU_FLUSH=
  wait` is upstream's behaviour (the measurement's control).
- THE COUNTERS: `neuraweave_write_stats` (writes, bytes, time in `write_buffer`, flushes and their waits, reservations,
  the server's time in `write`); `NEURAWEAVE_WGPU_SPLIT=1` times wgpu's staging buffer and the copy into it apart.
- THE STAGING CLEANUP: an explicit `memory_cleanup` also gives back the read staging pages (a model read back to the host
  would keep one mapped page per buffer).

The shader cache, as first patched:

Michael 2026-11-22 (tracker row 120 item 1, on a patched engine package): "why not?".

`cubecl-wgpu/` is the crates.io release 0.11.4 (vcs d092bd99b1323d58c3c58c042da237b46bb17dfd, `.cargo_vcs_info.json`),
copied byte for byte, with the files above changed. Every addition is marked `NEURAWEAVE PATCH` and server.rs says why
in its header. To see the whole patch:

    git diff --no-index %USERPROFILE%\.cargo\registry\src\index.crates.io-*\cubecl-wgpu-0.11.4\src crates\vendor\cubecl-wgpu\src

What it adds (about 140 lines): `KernelSourceStore` (get/put of bytes by a string key) and `set_kernel_source_store`;
in `WgpuServer::pipeline`, before cubecl generates a kernel, the store is asked for the kernel's WGSL under its source
key (cubecl-wgpu's version, the compiler type, the backend, the adapter and driver, the device properties' hash, the
compilation options, cubecl's build id, the kernel's stable form); a hit builds the module and the pipeline exactly as
a generated kernel's (the same module checks, the same binding layout from the stored buffer visibilities, the stored IO
answer); a miss generates as upstream and stores what it made. No store set (the default): upstream's behaviour.

Why a patch: cubecl 0.11.4 persists compiled kernels only for SPIR-V (its `spirv` feature), in a Turso database that
cannot open on Windows (it falls back to memory), and has no hook for WGSL (docs/design/wave-9/read-aloud.md "The cold
load"). The storage itself (atomic writes, bounds, corruption, the binary's identity in the key) is ours:
`crates/qwen3-tts-gpu/src/kernel_cache.rs`.

Used by the three workspaces that link cubecl (`crates/voice`, `crates/qwen3-tts-gpu`, `crates/qwen3-asr-gpu`) through
`[patch.crates-io]`. THE UPGRADE CHECK: `kernel_cache::tests::the_vendored_cubecl_wgpu_is_what_every_lock_resolves`
fails when any of their Cargo.lock files resolves cubecl or cubecl-wgpu to another version than the vendored one, or
cubecl-wgpu from a registry (a `[patch]` cargo did not use). An upgrade of cubecl: take the new release's three files,
carry the marked additions over, re-run the parity reads (read-aloud.md) and bump `PATCHED_UPSTREAM`.
