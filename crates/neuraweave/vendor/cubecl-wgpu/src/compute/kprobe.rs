//! NEURAEDIT KPROBE (step 2b rung 1; this COPY only, never the desktop repo): a timestamp before a replayed frame's first
//! dispatch and after each dispatch, inside the compute pass (wgpu `ComputePass::write_timestamp`, feature
//! TIMESTAMP_QUERY_INSIDE_PASSES; on Vulkan wgpu-hal writes it at BOTTOM_OF_PIPE: the time all earlier work completed).
//! Off unless `kprobe_arm(true)`: the replay path is then upstream's, byte for byte.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Timestamps one query set holds (wgpu's QUERY_SET_MAX_QUERIES).
pub const MAX_QUERIES: u32 = 4096;
/// A frame's first query index is a multiple of this: resolve offsets must be 256-byte aligned (8 bytes a query).
const ALIGN: u32 = 32;

static ARMED: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<Option<State>> = Mutex::new(None);
static NAMES: Mutex<Option<HashMap<usize, String>>> = Mutex::new(None);

struct State {
    device: wgpu::Device,
    queue: wgpu::Queue,
    qs: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    next: u32,
    frames: Vec<FrameRec>,
    skipped: u32,
}

struct FrameRec {
    base: u32,
    tasks: Vec<(usize, [u32; 3])>,
}

/// One probed frame: `ticks[0]` before the first dispatch, `ticks[i + 1]` after task i; each task's kernel name and size.
#[derive(Debug, Clone)]
pub struct KprobeFrame {
    pub ticks: Vec<u64>,
    pub tasks: Vec<(String, [u32; 3])>,
}

#[derive(Debug, Clone)]
pub struct KprobeOut {
    /// Nanoseconds a tick (Queue::get_timestamp_period).
    pub period_ns: f32,
    pub frames: Vec<KprobeFrame>,
    /// Frames replayed while armed that did not fit the query set (not probed).
    pub skipped: u32,
}

/// Arms (or disarms) the probe for the next replays.
pub fn kprobe_arm(on: bool) {
    ARMED.store(on, Ordering::SeqCst);
}

pub(crate) fn armed() -> bool {
    ARMED.load(Ordering::Relaxed)
}

/// The kernel behind a pipeline (registered at every pipeline lookup; the pointer is the Arc's).
pub(crate) fn note_pipeline(ptr: usize, name: &str) {
    let mut g = NAMES.lock().unwrap();
    g.get_or_insert_with(HashMap::new).entry(ptr).or_insert_with(|| name.to_string());
}

/// Reserves `n + 1` queries for a frame of n tasks; None when the probe is off, unsupported or full.
pub(crate) fn begin_frame(device: &wgpu::Device, queue: &wgpu::Queue, n: usize) -> Option<(wgpu::QuerySet, u32)> {
    if !armed() || !device.features().contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES) {
        return None;
    }
    let mut g = STATE.lock().unwrap();
    let st = g.get_or_insert_with(|| State {
        device: device.clone(),
        queue: queue.clone(),
        qs: device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("neuraedit kprobe"),
            ty: wgpu::QueryType::Timestamp,
            count: MAX_QUERIES,
        }),
        resolve: device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("neuraedit kprobe resolve"),
            size: MAX_QUERIES as u64 * 8,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        }),
        next: 0,
        frames: Vec::new(),
        skipped: 0,
    });
    let need = n as u32 + 1;
    if st.next + need > MAX_QUERIES {
        st.skipped += 1;
        return None;
    }
    let base = st.next;
    st.next = (base + need).div_ceil(ALIGN) * ALIGN;
    st.frames.push(FrameRec { base, tasks: Vec::with_capacity(n) });
    Some((st.qs.clone(), base))
}

pub(crate) fn note_task(ptr: usize, dims: [u32; 3]) {
    let mut g = STATE.lock().unwrap();
    if let Some(st) = g.as_mut()
        && let Some(f) = st.frames.last_mut()
    {
        f.tasks.push((ptr, dims));
    }
}

/// Resolves the frame's queries into the resolve buffer (outside any pass).
pub(crate) fn end_frame(encoder: &mut wgpu::CommandEncoder, qs: &wgpu::QuerySet, base: u32, n: usize) {
    let g = STATE.lock().unwrap();
    if let Some(st) = g.as_ref() {
        encoder.resolve_query_set(qs, base..base + n as u32 + 1, &st.resolve, base as u64 * 8);
    }
}

/// Reads every probed frame back (call after the frames completed: a readback of the stream's state first) and resets.
pub fn kprobe_take() -> Option<KprobeOut> {
    let mut g = STATE.lock().unwrap();
    let st = g.as_mut()?;
    let used = st.next.max(ALIGN);
    let map = st.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("neuraedit kprobe map"),
        size: used as u64 * 8,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = st.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("neuraedit kprobe read") });
    enc.copy_buffer_to_buffer(&st.resolve, 0, &map, 0, used as u64 * 8);
    st.queue.submit([enc.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    map.slice(..).map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let _ = st.device.poll(wgpu::PollType::wait_indefinitely());
    rx.recv().ok()?.ok()?;
    let raw: Vec<u64> = {
        let view = map.slice(..).get_mapped_range().ok()?;
        bytemuck::cast_slice::<u8, u64>(&view).to_vec()
    };
    map.unmap();
    let names = NAMES.lock().unwrap();
    let name_of = |p: &usize| names.as_ref().and_then(|m| m.get(p).cloned()).unwrap_or_else(|| "?".to_string());
    let frames = st
        .frames
        .drain(..)
        .map(|f| KprobeFrame {
            ticks: raw[f.base as usize..f.base as usize + f.tasks.len() + 1].to_vec(),
            tasks: f.tasks.iter().map(|(p, d)| (name_of(p), *d)).collect(),
        })
        .collect();
    let out = KprobeOut { period_ns: st.queue.get_timestamp_period(), frames, skipped: st.skipped };
    st.next = 0;
    st.skipped = 0;
    Some(out)
}
