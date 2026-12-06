//! THE GENERATED-SHADER CACHE (Michael 2026-11-22, tracker row 120 item 1: "why not?"): the WGSL cubecl generates for
//! each kernel, kept on disk between runs, so a cold load reads its kernels back instead of generating them (cubecl's
//! IR -> WGSL codegen was 2.3-3.4 s of one core for the 42 kernels of a voice load). The hook is our patched
//! cubecl-wgpu (crates/vendor/README.md: `KernelSourceStore`, one file of the crate); this is the storage behind it.
//!
//! THE KEY of an entry, every part of it compared on a read (a file whose stored key differs is a miss):
//! - this store's format (`FORMAT`) and the engine's tag the binary passes (its crate name and version);
//! - the running executable's identity (its size and modified time): any rebuild or update of the binary, so our own
//!   kernels' source and every crate compiled into it, starts a new set;
//! - from the patch (`source_key`): cubecl-wgpu's version, the compiler type, the wgpu backend, the adapter (vendor,
//!   device id, type, name, driver and its version), the device properties' hash (limits, features, the types the
//!   adapter supports), the compilation options, cubecl's build id, and the kernel's own stable form (its type with
//!   every comptime argument, cube dim, execution mode, address type).
//!
//! SAFE: an entry is written to a temp file of this process and renamed over its name (atomic on one volume; a reader
//! sees the old whole file or the new whole file, never half), so two workers loading together (the speech and the
//! listening worker) cannot corrupt one; a file that is missing, short, of another key or whose checksum fails is a miss,
//! and the kernel is generated and written again. BOUNDED: at open, past `MAX_BYTES` the least recently used entries go
//! (a hit touches its file), and temp files a dead writer left are swept.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use cubecl::wgpu::KernelSourceStore;

/// The upstream cubecl-wgpu the vendored patch was made on (crates/vendor/README.md; the upgrade check below).
pub const PATCHED_UPSTREAM: &str = "0.11.4";
/// The file format; a change of it is a change of every key.
pub const FORMAT: &str = "nw-kernel-cache 1";
/// What the cache may hold on disk. Measured: a voice load's 42 kernels and the listening worker's together are well under
/// it (the report's number); a new binary's set is written beside the old one until the old is pruned as least used.
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// A temp file older than this is a writer that died: swept at open.
pub const STALE_TEMP: Duration = Duration::from_secs(600);
const MAGIC: &[u8] = b"NWKC1\n";
const ENTRY_EXT: &str = "wgsl";
const TEMP_PREFIX: &str = ".tmp-";

/// What a store did this process (the worker's log line).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub hits: usize,
    pub misses: usize,
    pub writes: usize,
    pub refused: usize,
}

static INSTALLED: std::sync::OnceLock<Arc<DiskKernelCache>> = std::sync::OnceLock::new();

/// What the process's installed cache did so far (None: none installed).
pub fn installed_stats() -> Option<Stats> {
    INSTALLED.get().map(|c| c.stats())
}

pub struct DiskKernelCache {
    dir: PathBuf,
    prefix: String,
    hits: AtomicUsize,
    misses: AtomicUsize,
    writes: AtomicUsize,
    /// Files present that did not answer (another key under the name, short, corrupt).
    refused: AtomicUsize,
    temp: AtomicU64,
}

impl DiskKernelCache {
    /// The cache in `dir` (made if missing) for the engine `engine` (its name and version), pruned to its bound.
    pub fn open(dir: &Path, engine: &str) -> std::io::Result<Self> {
        Self::open_as(dir, engine, &executable_identity())
    }

    /// As `open` with the binary's identity given (tests: two "builds" in one process).
    pub fn open_as(dir: &Path, engine: &str, build: &str) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let cache = Self {
            dir: dir.to_path_buf(),
            prefix: format!("{FORMAT} | {engine} | exe {build}"),
            hits: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
            refused: AtomicUsize::new(0),
            temp: AtomicU64::new(0),
        };
        cache.prune(MAX_BYTES);
        Ok(cache)
    }

    /// Opens the cache and makes it the process's store (the patched cubecl-wgpu's), or says why not and leaves the
    /// process without one (every kernel generated, as upstream).
    pub fn install(dir: &Path, engine: &str) -> Option<Arc<Self>> {
        match Self::open(dir, engine) {
            Ok(cache) => {
                let cache = Arc::new(cache);
                cubecl::wgpu::set_kernel_source_store(Some(cache.clone()));
                let _ = INSTALLED.set(cache.clone());
                Some(cache)
            }
            Err(e) => {
                eprintln!("kernel cache: {} not usable ({e}): every kernel is generated", dir.display());
                None
            }
        }
    }

    pub fn stats(&self) -> Stats {
        Stats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            writes: self.writes.load(Ordering::Relaxed),
            refused: self.refused.load(Ordering::Relaxed),
        }
    }

    fn full_key(&self, key: &str) -> String {
        format!("{} | {key}", self.prefix)
    }

    fn path_of(&self, full_key: &str) -> PathBuf {
        self.dir.join(format!("{:016x}.{ENTRY_EXT}", fnv64(full_key.as_bytes())))
    }

    /// The bytes on disk for `full_key`'s value: magic, the key, the payload's length and checksum, the payload.
    fn file_bytes(full_key: &str, value: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(MAGIC.len() + full_key.len() + value.len() + 40);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(full_key.as_bytes());
        out.push(b'\n');
        out.extend_from_slice(format!("{} {:016x}\n", value.len(), fnv64(value)).as_bytes());
        out.extend_from_slice(value);
        out
    }

    /// The payload of a file's bytes when they are a whole entry of `full_key`, else None.
    fn read_entry(full_key: &str, bytes: &[u8]) -> Option<Vec<u8>> {
        let rest = bytes.strip_prefix(MAGIC)?;
        let rest = rest.strip_prefix(full_key.as_bytes())?.strip_prefix(b"\n")?;
        let line_end = rest.iter().position(|&b| b == b'\n')?;
        let header = std::str::from_utf8(&rest[..line_end]).ok()?;
        let (len, sum) = header.split_once(' ')?;
        let (len, sum) = (len.parse::<usize>().ok()?, u64::from_str_radix(sum, 16).ok()?);
        let payload = &rest[line_end + 1..];
        (payload.len() == len && fnv64(payload) == sum).then(|| payload.to_vec())
    }

    /// Deletes the least recently used entries past `max` (down to three quarters of it) and temp files a writer left.
    pub fn prune(&self, max: u64) {
        let Ok(read) = std::fs::read_dir(&self.dir) else { return };
        let now = SystemTime::now();
        let mut entries: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        for e in read.flatten() {
            let path = e.path();
            let Ok(meta) = e.metadata() else { continue };
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(TEMP_PREFIX) {
                if now.duration_since(modified).unwrap_or_default() > STALE_TEMP {
                    let _ = std::fs::remove_file(&path);
                }
            } else if path.extension().is_some_and(|x| x == ENTRY_EXT) {
                entries.push((modified, meta.len(), path));
            }
        }
        let mut total: u64 = entries.iter().map(|e| e.1).sum();
        if total <= max {
            return;
        }
        entries.sort_by_key(|e| e.0);
        for (_, len, path) in entries {
            if total <= max / 4 * 3 {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
            }
        }
    }

    /// Bytes the cache's entries take on disk now.
    pub fn bytes_on_disk(dir: &Path) -> u64 {
        std::fs::read_dir(dir)
            .map(|r| r.flatten().filter(|e| e.path().extension().is_some_and(|x| x == ENTRY_EXT)).filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum())
            .unwrap_or(0)
    }
}

impl KernelSourceStore for DiskKernelCache {
    fn get(&self, key: &str) -> Option<Vec<u8>> {
        let full = self.full_key(key);
        let path = self.path_of(&full);
        let Ok(bytes) = std::fs::read(&path) else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        match Self::read_entry(&full, &bytes) {
            Some(value) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                // Least recently USED: a hit counts as a use (best effort; the prune reads it).
                if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&path) {
                    let _ = f.set_modified(SystemTime::now());
                }
                Some(value)
            }
            None => {
                self.refused.fetch_add(1, Ordering::Relaxed);
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    fn put(&self, key: &str, value: &[u8]) {
        let full = self.full_key(key);
        let path = self.path_of(&full);
        let n = self.temp.fetch_add(1, Ordering::Relaxed);
        let temp = self.dir.join(format!("{TEMP_PREFIX}{}-{n}", std::process::id()));
        let written = std::fs::File::create(&temp).and_then(|mut f| {
            f.write_all(&Self::file_bytes(&full, value))?;
            f.sync_all()
        });
        match written.and_then(|()| std::fs::rename(&temp, &path)) {
            Ok(()) => {
                self.writes.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&temp);
                eprintln!("kernel cache: not written ({e}): the kernel is generated again next run");
            }
        }
    }
}

/// The running binary's identity: its size and modified time (a rebuild or an update changes them).
pub fn executable_identity() -> String {
    std::env::current_exe()
        .and_then(std::fs::metadata)
        .map(|m| {
            let at = m.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
            format!("{}-{at}", m.len())
        })
        .unwrap_or_else(|_| format!("unknown-{}", std::process::id()))
}

/// FNV-1a, 64 bits: the file name of a key and the checksum of a payload (stable across builds, unlike std's hasher).
pub fn fnv64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nw-kcache-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_hit_answers_what_was_put_and_a_miss_none() {
        let d = temp_dir("hit");
        let c = DiskKernelCache::open_as(&d, "engine 1", "build-a").unwrap();
        assert_eq!(c.get("k1"), None);
        c.put("k1", b"shader one");
        assert_eq!(c.get("k1").as_deref(), Some(&b"shader one"[..]));
        assert_eq!(c.get("k2"), None);
        assert_eq!(c.stats(), Stats { hits: 1, misses: 2, writes: 1, refused: 0 });
        // A second process (a new store over the same dir) reads it back.
        let again = DiskKernelCache::open_as(&d, "engine 1", "build-a").unwrap();
        assert_eq!(again.get("k1").as_deref(), Some(&b"shader one"[..]));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_stale_key_is_a_miss_another_engine_build_or_kernel_never_answers() {
        let d = temp_dir("stale");
        DiskKernelCache::open_as(&d, "engine 1", "build-a").unwrap().put("k1", b"old");
        assert_eq!(DiskKernelCache::open_as(&d, "engine 1", "build-b").unwrap().get("k1"), None, "a rebuilt binary");
        assert_eq!(DiskKernelCache::open_as(&d, "engine 2", "build-a").unwrap().get("k1"), None, "another engine version");
        // A file under the right name holding another key (a hash collision, or a key's part changed): refused.
        let c = DiskKernelCache::open_as(&d, "engine 1", "build-a").unwrap();
        let full = c.full_key("k1");
        std::fs::write(c.path_of(&full), DiskKernelCache::file_bytes(&c.full_key("other"), b"x")).unwrap();
        assert_eq!(c.get("k1"), None);
        assert_eq!(c.stats().refused, 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_corrupt_or_half_written_file_is_a_miss_and_the_next_put_rewrites_it() {
        let d = temp_dir("corrupt");
        let c = DiskKernelCache::open_as(&d, "e", "b").unwrap();
        c.put("k", b"the whole source of a kernel");
        let path = c.path_of(&c.full_key("k"));
        let whole = std::fs::read(&path).unwrap();
        // Half written (a crash mid-write of a cache that wrote in place).
        std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
        assert_eq!(c.get("k"), None);
        // One flipped byte in the payload: the checksum refuses it.
        let mut flipped = whole.clone();
        *flipped.last_mut().unwrap() ^= 0x20;
        std::fs::write(&path, &flipped).unwrap();
        assert_eq!(c.get("k"), None);
        // Garbage, and an empty file.
        std::fs::write(&path, b"\x00\xffnot a cache file").unwrap();
        assert_eq!(c.get("k"), None);
        std::fs::write(&path, b"").unwrap();
        assert_eq!(c.get("k"), None);
        assert_eq!(c.stats().refused, 4);
        c.put("k", b"the whole source of a kernel");
        assert_eq!(c.get("k").as_deref(), Some(&b"the whole source of a kernel"[..]));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn concurrent_writers_and_readers_never_see_a_partial_entry() {
        let d = temp_dir("concurrent");
        let c = Arc::new(DiskKernelCache::open_as(&d, "e", "b").unwrap());
        // Two "workers" (each its own store over the dir, as two processes) writing the same keys with different whole
        // values, while readers read: every answer is none or one whole value.
        let values: Vec<Vec<u8>> = (0..4u8).map(|i| vec![b'a' + i; 64 * 1024]).collect();
        let other = Arc::new(DiskKernelCache::open_as(&d, "e", "b").unwrap());
        std::thread::scope(|s| {
            for (w, store) in [c.clone(), other.clone()].into_iter().enumerate() {
                let values = &values;
                s.spawn(move || {
                    for round in 0..50 {
                        for k in 0..4 {
                            store.put(&format!("k{k}"), &values[(round + w + k) % 4]);
                        }
                    }
                });
            }
            for _ in 0..2 {
                let (c, values) = (c.clone(), &values);
                s.spawn(move || {
                    for _ in 0..400 {
                        for k in 0..4 {
                            if let Some(v) = c.get(&format!("k{k}")) {
                                assert!(values.contains(&v), "a read saw a value no writer wrote whole ({} bytes)", v.len());
                            }
                        }
                    }
                });
            }
        });
        for k in 0..4 {
            assert!(values.contains(&c.get(&format!("k{k}")).unwrap()));
        }
        // Every temp file was renamed or removed.
        assert!(std::fs::read_dir(&d).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(TEMP_PREFIX)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_bound_prunes_the_least_recently_used_and_sweeps_dead_temp_files() {
        let d = temp_dir("prune");
        let c = DiskKernelCache::open_as(&d, "e", "b").unwrap();
        for k in 0..10 {
            c.put(&format!("k{k}"), &[b'x'; 1000]);
            let p = c.path_of(&c.full_key(&format!("k{k}")));
            let at = SystemTime::now() - Duration::from_secs(1000 - k * 10);
            std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_modified(at).unwrap();
        }
        // k0 is the oldest written but read since: it stays.
        assert!(c.get("k0").is_some());
        let dead = d.join(format!("{TEMP_PREFIX}999-0"));
        std::fs::write(&dead, b"half").unwrap();
        std::fs::OpenOptions::new().write(true).open(&dead).unwrap().set_modified(SystemTime::now() - STALE_TEMP * 2).unwrap();
        let live = d.join(format!("{TEMP_PREFIX}998-0"));
        std::fs::write(&live, b"being written").unwrap();
        let one = DiskKernelCache::file_bytes(&c.full_key("k0"), &[b'x'; 1000]).len() as u64;
        c.prune(one * 6);
        let left: Vec<usize> = (0..10).filter(|k| c.get(&format!("k{k}")).is_some()).collect();
        assert!(left.len() as u64 * one <= one * 6 / 4 * 3, "{left:?}");
        assert!(left.contains(&0) && left.contains(&9) && !left.contains(&1), "least recently used went first: {left:?}");
        assert!(!dead.exists() && live.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// THE UPGRADE CHECK: the vendored cubecl-wgpu (one patched file, crates/vendor/README.md) is the version upstream's
    /// pin names, and every workspace that links it resolves cubecl and cubecl-wgpu to that version with cubecl-wgpu from
    /// the vendored path. An upgrade of cubecl in any Cargo.toml fails here until the patch is carried over and looked at.
    #[test]
    fn the_vendored_cubecl_wgpu_is_what_every_lock_resolves() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let manifest = std::fs::read_to_string(root.join("vendor/cubecl-wgpu/Cargo.toml")).unwrap();
        let vendored = manifest
            .lines()
            .find_map(|l| l.strip_prefix("version = \""))
            .and_then(|v| v.strip_suffix('"'))
            .expect("the vendored crate's version");
        assert_eq!(vendored, PATCHED_UPSTREAM, "the vendored crate is not the version the patch was made on");
        for ws in ["qwen3-tts-gpu", "qwen3-asr-gpu", "voice"] {
            // As checked out: a Windows checkout under core.autocrlf has the lock's lines end in CRLF.
            let lock = std::fs::read_to_string(root.join(ws).join("Cargo.lock")).unwrap().replace("\r\n", "\n");
            let packages: Vec<&str> = lock.split("[[package]]").collect();
            let of = |name: &str| packages.iter().filter(move |p| p.contains(&format!("\nname = \"{name}\"\n"))).collect::<Vec<_>>();
            let wgpu = of("cubecl-wgpu");
            assert_eq!(wgpu.len(), 1, "{ws}: one cubecl-wgpu");
            assert!(wgpu[0].contains(&format!("version = \"{vendored}\"")), "{ws}: cubecl-wgpu is not {vendored}");
            assert!(!wgpu[0].contains("source ="), "{ws}: cubecl-wgpu comes from a registry, not the vendored patch (the [patch] was not used)");
            for p in of("cubecl") {
                assert!(p.contains(&format!("version = \"{vendored}\"")), "{ws}: cubecl moved off {vendored}: carry the patch over first");
            }
        }
        let server = std::fs::read_to_string(root.join("vendor/cubecl-wgpu/src/compute/server.rs")).unwrap();
        assert!(server.contains("NEURAWEAVE PATCH") && server.contains("pub trait KernelSourceStore"));
    }

    #[test]
    fn the_hash_is_fnv1a() {
        assert_eq!(fnv64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv64(b"a"), 0xaf63_dc4c_8601_ec8c);
    }
}
