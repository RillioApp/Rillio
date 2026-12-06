//! Device buffers, the memory-mapped checkpoints and the small helpers every part shares.

use std::path::Path;
use std::sync::{Arc, Mutex, Weak};

use anyhow::{Context, Result, bail};
use cubecl::prelude::*;
use cubecl::server::Handle;
use half::{bf16, f16};
use safetensors::{Dtype, SafeTensors};

/// A device buffer and its element count. THE HELD STATE (batch 50, Michael 2026-11-22: "why not hold the model in ram
/// instead of vram?"): a buffer's device memory can be moved to the host and back ([`Gpu::hold`], [`Gpu::restore`]); every
/// clone of a buffer (a `Weights`, a scratch view) shares its [`Slot`], so all of them see the restored buffer.
#[derive(Clone)]
pub struct Buf {
    slot: Arc<Slot>,
    pub len: usize,
}

/// Where one buffer's bytes are: on the device (`h`), or held on the host (`held`) while the device memory is released.
struct Slot {
    h: Mutex<Option<Handle>>,
    held: Mutex<Option<HostBytes>>,
    /// The buffer's size in bytes as created (what a hold reads back and a restore uploads).
    bytes: usize,
}

impl Buf {
    /// A buffer of nothing (Gpu::new's placeholders before they are made).
    fn detached() -> Self {
        Self { slot: Arc::new(Slot { h: Mutex::new(None), held: Mutex::new(None), bytes: 0 }), len: 0 }
    }
    pub fn arg(&self) -> BufferArg {
        // SAFETY: `len` is the element count the buffer was created with.
        unsafe { BufferArg::from_raw_parts(self.handle(), self.len) }
    }
    /// The device handle. A buffer whose memory is held on the host has none: using one is a bug of the caller (the
    /// engine is restored before anything launches on it).
    pub fn handle(&self) -> Handle {
        lock(&self.slot.h).clone().expect("a held buffer used before it was restored to the device")
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// THE UPLOAD-READY HOST FORM: bytes in an allocation aligned as cubecl's `Bytes` requires (16, `u128`), handed to the
/// device without a copy (`Bytes::from_controller`). cubecl's `create_from_slice` copies a slice twice into a `Vec<u8>`
/// (alignment 1) and once more to align it, so an upload from a slice was three host copies before wgpu's staging copy.
pub struct HostBytes {
    mem: Vec<u128>,
    len: usize,
}

impl HostBytes {
    pub fn copy_of(bytes: &[u8]) -> Self {
        let words = bytes.len().div_ceil(16).max(1);
        let mut mem: Vec<u128> = Vec::with_capacity(words);
        // SAFETY: `words * 16 >= bytes.len()`; every bit pattern is a u128, so the tail past `len` may stay as allocated
        // (zeroed below so no uninitialised byte is ever exposed).
        unsafe {
            let dst = mem.as_mut_ptr().cast::<u8>();
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            std::ptr::write_bytes(dst.add(bytes.len()), 0, words * 16 - bytes.len());
            mem.set_len(words);
        }
        Self { mem, len: bytes.len() }
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn as_slice(&self) -> &[u8] {
        &bytemuck::cast_slice(&self.mem)[..self.len]
    }
    fn into_bytes(self) -> cubecl::bytes::Bytes {
        let len = self.len;
        // SAFETY: the controller holds `mem`, whose first `len` bytes are initialised (copy_of).
        unsafe { cubecl::bytes::Bytes::from_controller(Box::new(HostController(self.mem)), len) }
    }
}

/// `HostBytes`' memory as cubecl's allocation (owned, resident, never split or grown).
struct HostController(Vec<u128>);

impl cubecl::bytes::AllocationController for HostController {
    fn alloc_align(&self) -> usize {
        std::mem::align_of::<u128>()
    }
    fn property(&self) -> cubecl::bytes::AllocationProperty {
        cubecl::bytes::AllocationProperty::Native
    }
    unsafe fn memory_mut(&mut self, _policy: cubecl::bytes::AccessPolicy) -> std::result::Result<&mut [std::mem::MaybeUninit<u8>], cubecl::bytes::AccessError> {
        let n = self.0.len() * 16;
        // SAFETY: the Vec's initialised words seen as bytes.
        Ok(unsafe { std::slice::from_raw_parts_mut(self.0.as_mut_ptr().cast(), n) })
    }
    fn memory(&self, _policy: cubecl::bytes::AccessPolicy) -> std::result::Result<&[std::mem::MaybeUninit<u8>], cubecl::bytes::AccessError> {
        // SAFETY: as above.
        Ok(unsafe { std::slice::from_raw_parts(self.0.as_ptr().cast(), self.0.len() * 16) })
    }
}

/// What one hold or restore moved (THE HELD STATE): buffers, bytes, and its time in ms.
#[derive(Debug, Default, Clone, Copy)]
pub struct Moved {
    pub buffers: usize,
    pub bytes: u64,
    pub ms: f64,
}

#[derive(Clone)]
pub struct Gpu {
    pub client: cubecl::client::Client,
    /// Placeholders for kernel arguments a launch does not use: one u32, one f16.
    pub du: Buf,
    pub dh: Buf,
    /// Every buffer this Gpu made, alive or not (pruned as it grows): what a hold moves to the host.
    slots: Arc<Mutex<Vec<Weak<Slot>>>>,
}

impl Gpu {
    pub fn new(client: cubecl::client::Client) -> Self {
        let slots: Arc<Mutex<Vec<Weak<Slot>>>> = Arc::default();
        let mut g = Self { du: Buf::detached(), dh: Buf::detached(), client, slots };
        g.du = g.u32s(&[0]);
        g.dh = g.f16s(&[f16::ZERO]);
        g
    }
    pub fn f32s(&self, v: &[f32]) -> Buf {
        self.buf(f32::as_bytes(v), v.len())
    }
    pub fn f16s(&self, v: &[f16]) -> Buf {
        self.buf(bytemuck::cast_slice(v), v.len())
    }
    pub fn u32s(&self, v: &[u32]) -> Buf {
        self.buf(u32::as_bytes(v), v.len())
    }
    fn buf(&self, bytes: &[u8], len: usize) -> Buf {
        let slot = Arc::new(Slot { h: Mutex::new(Some(self.upload(bytes))), held: Mutex::new(None), bytes: bytes.len() });
        let mut slots = lock(&self.slots);
        // Pruned when the list doubles past what was alive at the last prune (a synthesis makes a few short-lived
        // buffers: the list stays within twice the live ones).
        if slots.len() >= 64 && slots.len().is_power_of_two() {
            slots.retain(|w| w.strong_count() > 0);
        }
        slots.push(Arc::downgrade(&slot));
        Buf { slot, len }
    }
    /// Every weight and buffer reaches the device here; under QWEN_TTS_STAGES its time is counted on this thread
    /// (the load's breakdown: [`take_uploads`]).
    fn upload(&self, bytes: &[u8]) -> Handle {
        let t = stages_on().then(std::time::Instant::now);
        let h = if upload_mode() == UploadMode::Slice {
            self.client.create_from_slice(bytes)
        } else {
            // ONE host copy (into the aligned host form), handed over as it is.
            self.client.create(HostBytes::copy_of(bytes).into_bytes())
        };
        if let Some(t) = t {
            count_upload(t, bytes.len());
        }
        h
    }
    pub fn zeros(&self, len: usize) -> Buf {
        self.f32s(&vec![0.0; len.max(1)])
    }
    pub fn read_f32(&self, b: &Buf) -> Vec<f32> {
        let bytes = self.client.read_one(b.handle()).expect("read");
        f32::from_bytes(&bytes)[..b.len].to_vec()
    }
    pub fn read_u32(&self, b: &Buf) -> Vec<u32> {
        let bytes = self.client.read_one(b.handle()).expect("read");
        u32::from_bytes(&bytes)[..b.len].to_vec()
    }
    fn live_slots(&self) -> Vec<Arc<Slot>> {
        let mut slots = lock(&self.slots);
        slots.retain(|w| w.strong_count() > 0);
        slots.iter().filter_map(Weak::upgrade).collect()
    }
    /// THE HOLD: every live buffer's bytes read back to the host (upload-ready, [`HostBytes`]) and its device memory
    /// released (the handles dropped, then the pools given back to the driver). The caller drops every other holder of
    /// device memory first (a recorded frame graph holds its buffers' handles). Read back in batches of at most
    /// HOLD_BATCH_BYTES so the read's staging stays bounded.
    pub fn hold(&self) -> Result<Moved> {
        let t = std::time::Instant::now();
        self.sync();
        let slots: Vec<Arc<Slot>> = self.live_slots().into_iter().filter(|s| lock(&s.h).is_some()).collect();
        let mut moved = Moved::default();
        let mut i = 0;
        while i < slots.len() {
            let mut j = i;
            let mut batch = 0usize;
            while j < slots.len() && (j == i || batch + slots[j].bytes <= HOLD_BATCH_BYTES) {
                batch += slots[j].bytes;
                j += 1;
            }
            let handles: Vec<Handle> = slots[i..j].iter().map(|s| lock(&s.h).clone().expect("checked")).collect();
            let read = self.client.read(handles).map_err(|e| anyhow::anyhow!("hold: read back: {e:?}"))?;
            for (s, b) in slots[i..j].iter().zip(read) {
                *lock(&s.held) = Some(HostBytes::copy_of(&b[..s.bytes]));
                *lock(&s.h) = None;
                moved.buffers += 1;
                moved.bytes += s.bytes as u64;
            }
            // Each batch's device pages given back as it goes (a page frees once every buffer in it is held): the
            // driver counts device memory in the process's commit too, so a cleanup only at the end peaked at the loaded
            // worker's private bytes plus the whole host form (measured 3,200 MiB against the load's 3,065).
            self.client.memory_cleanup().map_err(|e| anyhow::anyhow!("hold: memory cleanup: {e:?}"))?;
            i = j;
        }
        self.client.memory_cleanup().map_err(|e| anyhow::anyhow!("hold: memory cleanup: {e:?}"))?;
        moved.ms = t.elapsed().as_secs_f64() * 1000.0;
        Ok(moved)
    }
    /// THE RESTORE: every held buffer uploaded from its host form (no host copy: the allocation itself is handed to the
    /// device) and the host form given up, then a sync (the device holds it all when this returns).
    pub fn restore(&self) -> Result<Moved> {
        let t = std::time::Instant::now();
        let mut moved = Moved::default();
        let slots = self.live_slots();
        // EXACT-FIT pages (cubecl's persistent pool, what weights want): the auto pool sized from the load's history gave
        // the restored buffers ~680 MiB more video memory than the load's own (measured: 2,331 MiB against 1,651 idle).
        self.client.memory_persistent_allocation((), |_| {
            for s in &slots {
                let Some(held) = lock(&s.held).take() else { continue };
                moved.buffers += 1;
                moved.bytes += held.len() as u64;
                let up = stages_on().then(std::time::Instant::now);
                let n = held.len();
                let h = self.client.create(held.into_bytes());
                if let Some(up) = up {
                    count_upload(up, n);
                }
                *lock(&s.h) = Some(h);
            }
        });
        self.sync();
        moved.ms = t.elapsed().as_secs_f64() * 1000.0;
        Ok(moved)
    }
    /// The bytes held on the host now (THE HELD STATE's RAM).
    pub fn held_bytes(&self) -> u64 {
        self.live_slots().iter().filter_map(|s| lock(&s.held).as_ref().map(|h| h.len() as u64)).sum()
    }
    pub fn sync(&self) {
        cubecl::future::block_on(self.client.sync()).expect("sync");
    }
    pub fn name(&self) -> String {
        format!(
            "{} ({})",
            self.client.properties().identity.name,
            self.client.name()
        )
    }
}

/// A safetensors file mapped read-only (the talker checkpoint is 1.8 GB: never read into RAM).
pub struct Ckpt {
    map: memmap2::Mmap,
}

impl Ckpt {
    pub fn open(path: &Path) -> Result<Self> {
        let f = std::fs::File::open(path).with_context(|| path.display().to_string())?;
        // SAFETY: mapped read-only; the file must not change while it is open.
        Ok(Self {
            map: unsafe { memmap2::Mmap::map(&f)? },
        })
    }
    /// THE LOAD'S BREAKDOWN, part (a): with QWEN_TTS_SPLIT_READ=1 (and the stages on) every page of the file is read once
    /// before anything uses it, so the disk's time is its own stage (`<part>.read`) and the rest runs on resident pages.
    pub fn split_read(&self, part: &str) {
        if stages_on() && std::env::var("QWEN_TTS_SPLIT_READ").is_ok_and(|v| v == "1") {
            let mut at = std::time::Instant::now();
            let sum = self.map.iter().step_by(4096).fold(0u8, |a, &b| a.wrapping_add(b));
            std::hint::black_box(sum);
            eprintln!("read {part} {} MB", self.map.len() >> 20);
            stage(&format!("{part}.read"), &mut at);
        }
    }
    pub fn st(&self) -> Result<SafeTensors<'_>> {
        Ok(SafeTensors::deserialize(&self.map)?)
    }
}

pub fn shape(st: &SafeTensors, name: &str) -> Result<Vec<usize>> {
    Ok(st
        .tensor(name)
        .with_context(|| name.to_string())?
        .shape()
        .to_vec())
}

pub fn tensor_f32(st: &SafeTensors, name: &str) -> Result<Vec<f32>> {
    let t = st.tensor(name).with_context(|| name.to_string())?;
    let d = t.data();
    Ok(match t.dtype() {
        Dtype::BF16 => d
            .chunks_exact(2)
            .map(|c| bf16::from_le_bytes([c[0], c[1]]).to_f32())
            .collect(),
        Dtype::F32 => d
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect(),
        Dtype::F16 => d
            .chunks_exact(2)
            .map(|c| f16::from_le_bytes([c[0], c[1]]).to_f32())
            .collect(),
        other => bail!("{name}: dtype {other:?}"),
    })
}

/// Rows `ids` of a 2-D bf16/f32 table, as f32 (the text embedding is 151936 x 2048: read row by row).
pub fn rows_f32(st: &SafeTensors, name: &str, ids: &[u32]) -> Result<Vec<f32>> {
    let t = st.tensor(name).with_context(|| name.to_string())?;
    let width = t.shape()[1];
    let size = match t.dtype() {
        Dtype::BF16 | Dtype::F16 => 2,
        Dtype::F32 => 4,
        other => bail!("{name}: dtype {other:?}"),
    };
    let mut out = Vec::with_capacity(ids.len() * width);
    for &id in ids {
        let row = &t.data()[id as usize * width * size..(id as usize + 1) * width * size];
        match t.dtype() {
            Dtype::BF16 => out.extend(
                row.chunks_exact(2)
                    .map(|c| bf16::from_le_bytes([c[0], c[1]]).to_f32()),
            ),
            Dtype::F16 => out.extend(
                row.chunks_exact(2)
                    .map(|c| f16::from_le_bytes([c[0], c[1]]).to_f32()),
            ),
            _ => out.extend(
                row.chunks_exact(4)
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])),
            ),
        }
    }
    Ok(out)
}

pub fn tensor_i64(st: &SafeTensors, name: &str) -> Result<Vec<i64>> {
    let t = st.tensor(name).with_context(|| name.to_string())?;
    let d = t.data();
    Ok(match t.dtype() {
        Dtype::I64 => d
            .chunks_exact(8)
            .map(|c| i64::from_le_bytes(c.try_into().unwrap()))
            .collect(),
        Dtype::I32 => d
            .chunks_exact(4)
            .map(|c| i32::from_le_bytes(c.try_into().unwrap()) as i64)
            .collect(),
        other => bail!("{name}: dtype {other:?}"),
    })
}

/// An f16 tensor's values as stored, or None for any other dtype. An f16 upload of an f16 source is these values bit
/// for bit (f16 -> f32 is exact, and f32 -> f16 of an f16 value gives it back), so a load that keeps f16 takes them
/// as they are: no f32 copy, no rounding pass (batch 50: the codec's load spent 1.3-2.4 s on that round trip).
pub fn tensor_f16(st: &SafeTensors, name: &str) -> Result<Option<Vec<f16>>> {
    let t = st.tensor(name).with_context(|| name.to_string())?;
    Ok((t.dtype() == Dtype::F16).then(|| bytemuck::pod_collect_to_vec(t.data())))
}

/// An f16 tensor's values in the mapped checkpoint itself (no copy), or None for another dtype or a misaligned offset
/// (safetensors aligns its data to 8 bytes; None then means the copying path, `tensor_f16`).
pub fn mapped_f16<'a>(st: &SafeTensors<'a>, name: &str) -> Result<Option<&'a [f16]>> {
    let t = st.tensor(name).with_context(|| name.to_string())?;
    if t.dtype() != Dtype::F16 {
        return Ok(None);
    }
    Ok(bytemuck::try_cast_slice(t.data()).ok())
}

/// What f16 storage did to the weights.
#[derive(Default, Debug, Clone)]
pub struct Conversion {
    pub values: usize,
    pub subnormal: usize,
    pub flushed: usize,
    pub overflow: usize,
    /// Largest relative rounding error of a normal value (0 for bf16 sources).
    pub max_rel: f32,
}

pub fn to_f16(v: &[f32], c: &mut Conversion) -> Vec<f16> {
    v.iter()
        .map(|&x| {
            let h = f16::from_f32(x);
            c.values += 1;
            if x != 0.0 {
                if h.is_infinite() {
                    c.overflow += 1;
                } else if h.to_f32() == 0.0 {
                    c.flushed += 1;
                } else if x.abs() < 6.103_515_6e-5 {
                    c.subnormal += 1;
                } else {
                    c.max_rel = c.max_rel.max(((h.to_f32() - x) / x).abs());
                }
            }
            h
        })
        .collect()
}

/// `to_f16`'s account of values that are f16 already (tensor_f16): the same counts `to_f16` keeps of their f32 copy
/// (an f16 value is never flushed and never rounded; an infinity is counted as an overflow, a subnormal as one).
pub fn count_f16(v: &[f16], c: &mut Conversion) {
    c.values += v.len();
    for h in v {
        let bits = h.to_bits() & 0x7fff;
        if bits == 0x7c00 {
            c.overflow += 1;
        } else if bits != 0 && bits < 0x0400 {
            c.subnormal += 1;
        }
    }
}

/// RoPE tables as candle computes them (f32 inverse frequencies, f32 angle, host cos/sin):
/// [pos][head_dim / 2].
pub fn rope_tables(max_pos: usize, head_dim: usize, theta: f32) -> (Vec<f32>, Vec<f32>) {
    let half = head_dim / 2;
    let inv: Vec<f32> = (0..half)
        .map(|i| 1.0 / theta.powf((2 * i) as f32 / head_dim as f32))
        .collect();
    let mut cos = Vec::with_capacity(max_pos * half);
    let mut sin = Vec::with_capacity(max_pos * half);
    for p in 0..max_pos {
        for f in &inv {
            let a = p as f32 * f;
            cos.push(a.cos());
            sin.push(a.sin());
        }
    }
    (cos, sin)
}

pub fn rel(gpu: &[f32], reference: &[f32]) -> f32 {
    if gpu.len() != reference.len() || gpu.iter().any(|v| !v.is_finite()) {
        return f32::INFINITY;
    }
    let max_ref = reference.iter().fold(0f32, |a, &b| a.max(b.abs()));
    let max_err = gpu
        .iter()
        .zip(reference)
        .fold(0f32, |a, (&g, &r)| a.max((g - r).abs()));
    max_err / max_ref
}

pub fn max_abs(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).fold(0f32, |m, (x, y)| m.max((x - y).abs()))
}

pub fn snr_db(test: &[f32], reference: &[f32]) -> f64 {
    let s: f64 = reference.iter().map(|&v| (v as f64).powi(2)).sum();
    let n: f64 = test
        .iter()
        .zip(reference)
        .map(|(&a, &b)| ((a - b) as f64).powi(2))
        .sum();
    if n == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (s / n).log10()
    }
}

/// QWEN_TTS_STAGES=1: each load and synthesis stage's time on stderr ("stage <label> <ms>"), the press-to-sound
/// breakdown (batch 49 voice-instant). `at` moves to now.
pub fn stages_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("QWEN_TTS_STAGES").is_ok_and(|v| v == "1"))
}

thread_local! {
    static UPLOADS: std::cell::Cell<(u64, u64, u64)> = const { std::cell::Cell::new((0, 0, 0)) };
    static TIMED: std::cell::RefCell<Option<Timings>> = const { std::cell::RefCell::new(None) };
}

/// THE PER-STAGE TIMINGS of one synthesis (the read-aloud diagnosis, 2026-12-04: "where a sentence's time goes", on a quiet
/// card and under contention; the FlashAttention question). Off by default, switched for the process ([`set_timings`],
/// the worker's `--timings on`); off costs one relaxed load per prefill and per chunk. On, the prefill is synced once
/// (that one wait more is the only change to the work; the chunks' own readback is the sync they always had).
///   - `prefill_s`: the prefill's launches to its end on the device (host embedding excluded), `prefill_rows` its rows;
///   - each chunk: the KV position it started at (prefill rows + frames before it: attention's cost grows with it, the rest
///     of a frame does not, so the slope over this position is attention's share), its frames, the host time spent
///     SUBMITTING its replays (launch overhead, queue full), and the time WAITING for the readback (the device working, or
///     the device shared with another process: what contention moves);
///   - `decode_s`: each codec block's decode (submit and its own readback together).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Timings {
    pub prefill_s: f64,
    pub prefill_rows: usize,
    /// Of `prefill_rows`, those taken from the cache (talker THE KV PREFIX), not encoded.
    pub prefill_reused: usize,
    pub chunks: Vec<ChunkTiming>,
    pub decode_s: Vec<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ChunkTiming {
    pub at_pos: usize,
    pub frames: usize,
    pub submit_s: f64,
    pub wait_s: f64,
    /// Compute submissions to the queue during the chunk (cubecl-wgpu's counter: one per CUBECL_WGPU_MAX_TASKS launches
    /// and one per flush), and the read backs that ended it (each a full sync with the device).
    pub submits: u64,
    pub readbacks: u64,
}

static TIMINGS_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Switches the per-stage timings for the process.
pub fn set_timings(on: bool) {
    TIMINGS_ON.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn timings_on() -> bool {
    TIMINGS_ON.load(std::sync::atomic::Ordering::Relaxed)
}

/// Adds to this thread's timings of the synthesis running (nothing while off).
pub fn timed(f: impl FnOnce(&mut Timings)) {
    if timings_on() {
        TIMED.with(|t| f(t.borrow_mut().get_or_insert_with(Timings::default)));
    }
}

/// This thread's timings since the last call (None while off or nothing timed).
pub fn take_timings() -> Option<Timings> {
    TIMED.with(|t| t.borrow_mut().take())
}

impl Timings {
    /// The least-squares line of a chunk's seconds per frame (submit + wait) over its KV position: (seconds per frame at
    /// position 0, seconds per frame added per position). The slope is attention's (its work grows with the keys; the
    /// MLP, the predictor and the sampling do not); None with fewer than two positions.
    pub fn per_frame_line(&self) -> Option<(f64, f64)> {
        let pts: Vec<(f64, f64)> = self
            .chunks
            .iter()
            .filter(|c| c.frames > 0)
            .map(|c| (c.at_pos as f64 + c.frames as f64 / 2.0, (c.submit_s + c.wait_s) / c.frames as f64))
            .collect();
        let n = pts.len() as f64;
        if pts.len() < 2 {
            return None;
        }
        let (mx, my) = (pts.iter().map(|p| p.0).sum::<f64>() / n, pts.iter().map(|p| p.1).sum::<f64>() / n);
        let sxx: f64 = pts.iter().map(|p| (p.0 - mx).powi(2)).sum();
        if sxx == 0.0 {
            return None;
        }
        let slope = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum::<f64>() / sxx;
        Some((my - slope * mx, slope))
    }
}

#[cfg(test)]
mod timing_tests {
    use super::*;

    #[test]
    fn timings_are_nothing_while_off_and_the_line_reads_the_slope() {
        set_timings(false);
        timed(|t| t.prefill_s = 1.0);
        assert_eq!(take_timings(), None);
        // A frame costs 10 ms plus 0.01 ms per key: the line gives both back.
        let chunks = (0..6)
            .map(|i| {
                let at_pos = 100 + i * 12;
                let mid = at_pos as f64 + 6.0;
                ChunkTiming { at_pos, frames: 12, wait_s: 12.0 * (0.010 + 0.00001 * mid), ..ChunkTiming::default() }
            })
            .collect();
        let (base, slope) = Timings { chunks, ..Timings::default() }.per_frame_line().unwrap();
        assert!((base - 0.010).abs() < 1e-9 && (slope - 0.00001).abs() < 1e-12);
    }
}

/// A read back moves at most this much at once (THE HOLD): the read's staging buffers are exclusive pages, one per buffer
/// read, so a bounded batch bounds the host-visible memory a hold maps at a time. 64 MiB: the largest single tensor
/// (the talker's codec head / text projection, ~40-60 MB in q8) fits in one batch.
pub const HOLD_BATCH_BYTES: usize = 64 << 20;

/// How a buffer is handed to cubecl (the upload measurement's arms, QWEN_TTS_UPLOAD; read once). `Owned` (the default):
/// one host copy into the aligned host form, handed over as it is. `Slice`: cubecl's `create_from_slice`, as before batch
/// 50's upload work (three host copies), kept for the interleaved before/after runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UploadMode {
    Owned,
    Slice,
}

pub fn upload_mode() -> UploadMode {
    static MODE: std::sync::OnceLock<UploadMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("QWEN_TTS_UPLOAD").as_deref() {
        Ok("slice") => UploadMode::Slice,
        _ => UploadMode::Owned,
    })
}

fn count_upload(t: std::time::Instant, bytes: usize) {
    UPLOADS.with(|u| {
        let (ns, n, c) = u.get();
        u.set((ns + t.elapsed().as_nanos() as u64, n + bytes as u64, c + 1));
    });
}

/// The host time this thread spent handing buffers to the device since the last call (ms), their bytes and their count;
/// counted only under QWEN_TTS_STAGES.
pub fn take_uploads() -> (f64, u64, u64) {
    let (ns, n, c) = UPLOADS.with(|u| u.replace((0, 0, 0)));
    (ns as f64 / 1e6, n, c)
}

pub fn stage(label: &str, at: &mut std::time::Instant) {
    if stages_on() {
        let (up_ms, up_bytes, up_n) = take_uploads();
        eprintln!(
            "stage {label} {:.1} upload {up_ms:.1} ms {} MB {up_n} buffers",
            at.elapsed().as_secs_f64() * 1000.0,
            up_bytes >> 20
        );
    }
    *at = std::time::Instant::now();
}

/// The device side of the uploads so far (the vendored cubecl-wgpu's counters, NEURAWEAVE PATCH in compute/stream.rs and
/// server.rs), printed under QWEN_TTS_STAGES as one `writes` line and reset: queue writes, their bytes, the time inside
/// wgpu's write_buffer (its staging buffer and the copy into it), the forced flushes every 64 pending writes and their
/// wait, and the device memory reservations.
pub fn device_writes(label: &str) {
    if stages_on() {
        let s = cubecl_wgpu::neuraweave_write_stats(true);
        eprintln!(
            "writes {label} n {} bytes {} MB write_buffer {:.1} ms (staging {:.1} copy {:.1}) flushes {} wait {:.1} ms reserve {:.1} ms server {:.1} ms",
            s.writes,
            s.bytes >> 20,
            s.write_ns as f64 / 1e6,
            s.staging_ns as f64 / 1e6,
            s.copy_ns as f64 / 1e6,
            s.flushes,
            s.flush_ns as f64 / 1e6,
            s.reserve_ns as f64 / 1e6,
            s.server_ns as f64 / 1e6
        );
    }
}

/// Peak working set of this process in MiB (Windows), NaN elsewhere.
#[cfg(windows)]
pub fn peak_working_set_mib() -> f64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: a valid pseudo-handle and a correctly sized, writable struct.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    if ok == 0 {
        f64::NAN
    } else {
        c.PeakWorkingSetSize as f64 / (1024.0 * 1024.0)
    }
}

#[cfg(not(windows))]
pub fn peak_working_set_mib() -> f64 {
    f64::NAN
}

/// This process's private bytes (commit) now and at their peak so far, in MiB (Windows), NaN elsewhere: what THE HELD
/// STATE costs in RAM (the worker's `held` line says them).
#[cfg(windows)]
pub fn private_mib() -> (f64, f64) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: a valid pseudo-handle and a correctly sized, writable struct.
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } == 0 {
        return (f64::NAN, f64::NAN);
    }
    let mib = |b: usize| b as f64 / (1024.0 * 1024.0);
    (mib(c.PagefileUsage), mib(c.PeakPagefileUsage))
}

#[cfg(not(windows))]
pub fn private_mib() -> (f64, f64) {
    (f64::NAN, f64::NAN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_form_is_the_bytes_aligned_and_handed_over_whole() {
        for n in [0usize, 1, 15, 16, 17, 4099] {
            let src: Vec<u8> = (0..n).map(|i| (i * 7 + 3) as u8).collect();
            let h = HostBytes::copy_of(&src);
            assert_eq!(h.as_slice(), &src[..]);
            assert_eq!(h.len(), n);
            assert_eq!(h.mem.as_ptr() as usize % 16, 0);
            // The tail past the bytes is zeros (no uninitialised byte is ever exposed).
            assert!(bytemuck::cast_slice::<u128, u8>(&h.mem)[n..].iter().all(|&b| b == 0));
            // cubecl's Bytes over it: the same bytes, no copy (the controller's alignment is cubecl's maximum).
            let b = h.into_bytes();
            assert_eq!(b.len(), n);
            assert_eq!(&b[..], &src[..]);
            assert_eq!(cubecl::bytes::Bytes::from_bytes_vec(src.clone()).len(), n);
        }
    }

    /// THE HELD STATE on a real device: every buffer read back, its device handle gone, then uploaded again byte for byte
    /// (a clone of a buffer sees the restored one). Needs a GPU: `cargo test --release -- --ignored held` (through gpu-go).
    #[test]
    #[ignore]
    fn a_held_buffer_comes_back_byte_for_byte() {
        let device = crate::engine::wgpu_device("vulkan", "discrete").expect("a discrete Vulkan GPU");
        let gpu = Gpu::new(device.client());
        let a = gpu.f32s(&[1.0, 2.5, -3.0]);
        let big: Vec<u32> = (0..(HOLD_BATCH_BYTES as u32 / 4 + 1000)).map(|i| i.wrapping_mul(2654435761)).collect();
        let b = gpu.u32s(&big);
        let b2 = b.clone();
        let moved = gpu.hold().unwrap();
        assert_eq!(moved.buffers, 4, "du, dh, a, b");
        assert_eq!(gpu.held_bytes(), moved.bytes);
        assert!(lock(&a.slot.h).is_none() && lock(&b2.slot.h).is_none());
        assert_eq!(gpu.hold().unwrap().buffers, 0, "a second hold moves nothing");
        let back = gpu.restore().unwrap();
        assert_eq!((back.buffers, back.bytes), (moved.buffers, moved.bytes));
        assert_eq!(gpu.held_bytes(), 0);
        assert_eq!(gpu.read_f32(&a), vec![1.0, 2.5, -3.0]);
        assert_eq!(gpu.read_u32(&b2), big);
    }

    #[test]
    fn the_upload_mode_defaults_to_one_copy() {
        if std::env::var("QWEN_TTS_UPLOAD").is_err() {
            assert_eq!(upload_mode(), UploadMode::Owned);
        }
    }
}
