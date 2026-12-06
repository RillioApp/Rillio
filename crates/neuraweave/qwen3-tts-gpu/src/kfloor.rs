//! NEURAEDIT KPROBE FLOOR (step 2b rung 1; this COPY only): a recorded graph of `launches` trivial dependent dispatches
//! (each reads and writes one u32 of the same buffer: a barrier between every two, as in the real frame), `cubes` cubes
//! of 128 units doing nothing else, replayed under the per-dispatch probe. Its per-dispatch time is the cost of a dispatch
//! with no work: the floor a fused-away launch saves.

use std::io::Write;
use std::path::Path;

use anyhow::Result;
use cubecl::prelude::*;

use crate::gpu::Gpu;

#[cube(launch_unchecked)]
pub fn bump(buf: &mut [u32]) {
    if ABSOLUTE_POS == 0 {
        buf[0] = buf[0] + 1u32;
    }
}

fn launch(gpu: &Gpu, b: &crate::gpu::Buf, cubes: u32) {
    unsafe {
        bump::launch_unchecked(&gpu.client, CubeCount::Static(cubes, 1, 1), CubeDim::new_1d(128), b.arg());
    }
}

/// Probed replays of the trivial graph: `rounds` x 4 frames, one JSON line a frame, appended to `out`.
pub fn run(gpu: &Gpu, cubes: u32, launches: usize, rounds: usize, out: &Path) -> Result<()> {
    let b = gpu.u32s(&[0]);
    let c = gpu.client.clone();
    launch(gpu, &b, cubes);
    gpu.sync();
    c.graph_prepare().map_err(|e| anyhow::anyhow!("graph_prepare: {e}"))?;
    for _ in 0..launches {
        launch(gpu, &b, cubes);
    }
    gpu.sync();
    c.start_capture().map_err(|e| anyhow::anyhow!("start_capture: {e}"))?;
    for _ in 0..launches {
        launch(gpu, &b, cubes);
    }
    let g = c.stop_capture().map_err(|e| anyhow::anyhow!("stop_capture: {e}"))?;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(out)?;
    for round in 0..rounds {
        cubecl_wgpu::kprobe::kprobe_arm(true);
        let t = std::time::Instant::now();
        for _ in 0..4 {
            // SAFETY: the graph's one buffer is alive and used by this client's stream only.
            unsafe { g.replay() }.map_err(|e| anyhow::anyhow!("replay: {e}"))?;
        }
        let submit_s = t.elapsed().as_secs_f64();
        let _ = gpu.read_u32(&b);
        let sync_s = t.elapsed().as_secs_f64();
        cubecl_wgpu::kprobe::kprobe_arm(false);
        if let Some(o) = cubecl_wgpu::kprobe::kprobe_take() {
            for fr in &o.frames {
                writeln!(
                    f,
                    "{}",
                    serde_json::json!({"floor": true, "cubes": cubes, "launches": launches, "round": round,
                        "period_ns": o.period_ns, "ticks": fr.ticks, "submit_s_4frames": submit_s, "sync_s_4frames": sync_s})
                )?;
            }
        }
    }
    // Host encode alone (probe off): replay() of 4 frames, CPU time.
    // And replay + read-back wall (probe off): the timestamps' own cost is probe-on sync minus this.
    let mut host = Vec::new();
    let mut sync = Vec::new();
    for _ in 0..rounds {
        let t = std::time::Instant::now();
        for _ in 0..4 {
            unsafe { g.replay() }.map_err(|e| anyhow::anyhow!("replay: {e}"))?;
        }
        host.push(t.elapsed().as_secs_f64());
        let _ = gpu.read_u32(&b);
        sync.push(t.elapsed().as_secs_f64());
    }
    writeln!(f, "{}", serde_json::json!({"floor_host": true, "cubes": cubes, "launches": launches, "replay4_s": host,
        "sync4_s": sync}))?;
    Ok(())
}
