//! THE LOAD GENERATOR (2026-12-04, the read-aloud contention work): a fixed, reproducible amount of compute on the card
//! through the same backend as the voice (cubecl over wgpu, Vulkan or DX12), so "under contention" is a number. Not used
//! by the engine.
//!
//!   qwen3-tts-gpu load --backend gpu-wgpu:vulkan:discrete --busy 0.5 [--batch-ms 20 --seconds 60]
//!
//! Each BATCH is `spin` over the whole card (CUBES cubes of 256 threads, an FMA chain of `iters` per thread) followed by
//! a sync, sized at the start so one batch takes about `--batch-ms` alone. Between batches it sleeps so the batches fill
//! `--busy` of the wall clock (1.0: back to back, the card held flat out). One JSON line every 5 s: the batches, their
//! mean time, and the share of the wall clock they took (the load's share of the card ALONE when run alone; under the
//! voice, how much it was slowed).

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use cubecl::prelude::*;

use crate::gpu::Gpu;

/// Enough cubes to fill any card this runs on many times over (a 3090 Ti has 84 SMs).
pub const CUBES: u32 = 4096;
pub const THREADS: u32 = 256;

/// buf[i] through `iters` dependent multiply-adds (no memory traffic past one read and one write: pure ALU time).
#[cube(launch_unchecked)]
pub fn spin(buf: &mut [f32], iters: u32) {
    let i = ABSOLUTE_POS;
    let mut a = buf[i];
    let mut k = 0u32;
    while k < iters {
        a = a * 0.999_99f32 + 0.000_01f32;
        k += 1;
    }
    buf[i] = a;
}

fn batch(gpu: &Gpu, buf: &crate::gpu::Buf, iters: u32) -> f64 {
    let t = Instant::now();
    // SAFETY: CUBES * THREADS elements, each index written by its own unit only.
    unsafe {
        spin::launch_unchecked(&gpu.client, CubeCount::Static(CUBES, 1, 1), CubeDim::new_1d(THREADS), buf.arg(), iters);
    }
    gpu.sync();
    t.elapsed().as_secs_f64()
}

pub fn run(gpu: &Gpu, busy: f64, batch_ms: f64, seconds: f64) -> Result<()> {
    if !(busy > 0.0 && busy <= 1.0) || batch_ms <= 0.0 {
        bail!("load: --busy in (0, 1], --batch-ms above 0");
    }
    let buf = gpu.zeros((CUBES * THREADS) as usize);
    // Size the batch alone: double the iterations until one batch passes the target, then scale to it.
    let mut iters = 1024u32;
    batch(gpu, &buf, iters);
    let mut s = batch(gpu, &buf, iters);
    while s * 1000.0 < batch_ms / 2.0 && iters < (1 << 28) {
        iters *= 2;
        s = batch(gpu, &buf, iters);
    }
    iters = ((iters as f64) * batch_ms / (s * 1000.0)).max(1.0) as u32;
    let alone = batch(gpu, &buf, iters);
    println!("{}", serde_json::json!({"load": "sized", "iters": iters, "batchMs": alone * 1000.0, "busy": busy, "device": gpu.name()}));
    let start = Instant::now();
    let (mut window, mut n, mut busy_s) = (Instant::now(), 0u64, 0.0f64);
    while start.elapsed().as_secs_f64() < seconds {
        let b = batch(gpu, &buf, iters);
        n += 1;
        busy_s += b;
        // Sleep so this batch's share of its period is `busy`, by the batch's measured time (a slowed batch sleeps longer:
        // the load offers the same work rate, it does not chase a share).
        let idle = alone * (1.0 - busy) / busy;
        if idle > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(idle));
        }
        let w = window.elapsed().as_secs_f64();
        if w >= 5.0 {
            println!("{}", serde_json::json!({"load": "window", "t": start.elapsed().as_secs_f64(), "batches": n, "meanBatchMs": busy_s * 1000.0 / n as f64, "share": busy_s / w}));
            (window, n, busy_s) = (Instant::now(), 0, 0.0);
        }
    }
    Ok(())
}
