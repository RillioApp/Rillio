//! Parallel ranged download of one large file (the speech model, `asr.rs`).
//! Taken from the `ai-subtitles` branch (its model packs), where it was
//! measured against Hugging Face.
//! Hugging Face caps a single connection at roughly 0.5 MB/s and drops
//! long-lived connections, and its redirect tokens expire, so the recipe that
//! works (Stage 0, `ranged-download.ps1`) is: split the file into `PARTS`
//! ranges fetched in parallel; each part is fetched as sequential pieces of
//! `PIECE_BYTES`, appended to its own `.partN` file only once complete;
//! every piece is requested against the ORIGINAL url so the redirect
//! re-resolves; a connection that stops delivering is aborted and retried
//! with backoff, and the retry asks only for the bytes the piece still lacks,
//! so a dropped or stopped connection costs nothing already received. A slow
//! connection is never a stall: below about 6 Mbit/s, or beside a torrent,
//! every connection is slow, and restarting slow pieces meant never finishing
//! (review 1 P2-1). Resume across runs keeps complete pieces in the part
//! files and discards partial ones. The parts are joined into `dest`
//! atomically and the sha256 verified.

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use reqwest::header::{CONTENT_RANGE, RANGE};
use reqwest::StatusCode;
use sha2::{Digest as _, Sha256};

/// Parallel connections. Four is what Stage 0 measured as the sweet spot.
pub const PARTS: usize = 4;
/// Bytes per sequential piece within a part: the most a dropped connection costs.
pub const PIECE_BYTES: u64 = 64 * 1024 * 1024;
/// A connection delivering less than this over `STALL_WINDOW` has stopped
/// (a CDN connection that goes silent without closing): it is aborted and
/// the piece continues on a fresh one. 16 KB in 15 s is about 1 KB/s, far
/// below any link that is still moving.
pub const STALL_FLOOR_BYTES: u64 = 16 * 1024;
pub const STALL_WINDOW: Duration = Duration::from_secs(15);
/// Attempts per piece before the whole fetch fails.
pub const MAX_PIECE_ATTEMPTS: u32 = 40;
pub const RETRY_BACKOFF_FIRST: Duration = Duration::from_secs(2);
pub const RETRY_BACKOFF_MAX: Duration = Duration::from_secs(30);
/// Minimum spacing between progress callbacks while bytes are flowing.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(500);
/// Read buffer for the join + hash pass.
const JOIN_BUFFER_BYTES: usize = 1024 * 1024;
const SHA256_HEX_LEN: usize = 64;

#[derive(Clone, Debug)]
pub struct Config {
    pub parts: usize,
    pub piece_bytes: u64,
    /// Bytes per `stall_window` below which a connection has stopped.
    pub stall_floor_bytes: u64,
    pub stall_window: Duration,
    pub max_piece_attempts: u32,
    pub retry_backoff_first: Duration,
    pub retry_backoff_max: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            parts: PARTS,
            piece_bytes: PIECE_BYTES,
            stall_floor_bytes: STALL_FLOOR_BYTES,
            stall_window: STALL_WINDOW,
            max_piece_attempts: MAX_PIECE_ATTEMPTS,
            retry_backoff_first: RETRY_BACKOFF_FIRST,
            retry_backoff_max: RETRY_BACKOFF_MAX,
        }
    }
}

/// Fetches `url` into `dest` with the default [`Config`]. `progress` receives
/// `(bytes done, bytes total)`; bytes already on disk from a previous run count
/// as done. Any failure leaves no `dest`; part files survive a transport
/// failure (so the next call resumes) but not a size or hash mismatch.
pub async fn fetch(
    url: &str,
    dest: &Path,
    expected_bytes: u64,
    sha256_hex: &str,
    progress: impl Fn(u64, u64) + Send + Sync,
) -> Result<(), String> {
    fetch_with(&Config::default(), url, dest, expected_bytes, sha256_hex, progress).await
}

async fn fetch_with(
    cfg: &Config,
    url: &str,
    dest: &Path,
    expected_bytes: u64,
    sha256_hex: &str,
    progress: impl Fn(u64, u64) + Send + Sync,
) -> Result<(), String> {
    if cfg.parts == 0 || cfg.piece_bytes == 0 {
        return Err("download: parts and piece size must be at least 1".into());
    }
    if expected_bytes == 0 {
        return Err("download: expected size must be at least 1 byte".into());
    }
    if sha256_hex.len() != SHA256_HEX_LEN || !sha256_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("download: {sha256_hex:?} is not a sha256 hex digest"));
    }
    if dest.file_name().is_none() {
        return Err(format!("download: {} has no file name", dest.display()));
    }
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("download: creating {}: {e}", dir.display()))?;
    }

    let client = reqwest::Client::builder()
        .user_agent(concat!("Rillio/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("download: http client: {e}"))?;

    let size = probe_size(&client, url).await?;
    if size != expected_bytes {
        return Err(format!("download: server reports {size} bytes, expected {expected_bytes}"));
    }

    let ranges = part_ranges(size, cfg.parts);
    let reporter = Reporter::new(progress, size);
    let fetches = ranges
        .iter()
        .map(|range| fetch_part(cfg, &client, url, part_path(dest, range.index), *range, &reporter));
    futures_util::future::try_join_all(fetches).await?;

    let parts: Vec<(PathBuf, u64)> = ranges.iter().map(|r| (part_path(dest, r.index), r.len())).collect();
    let dest_owned = dest.to_path_buf();
    let expected_hash = sha256_hex.to_ascii_lowercase();
    tokio::task::spawn_blocking(move || join_and_verify(&dest_owned, &parts, size, &expected_hash))
        .await
        .map_err(|e| format!("download: join task: {e}"))??;
    reporter.report_now();
    Ok(())
}

/// One part's inclusive byte range.
#[derive(Clone, Copy, Debug)]
struct PartRange {
    index: usize,
    start: u64,
    end: u64,
}

impl PartRange {
    fn len(&self) -> u64 {
        self.end - self.start + 1
    }
}

/// Splits `size` bytes into `parts` equal ranges (the last one shorter). A file
/// smaller than `parts` bytes yields fewer ranges, never an empty one.
fn part_ranges(size: u64, parts: usize) -> Vec<PartRange> {
    let chunk = size.div_ceil(parts as u64);
    (0..parts)
        .map(|index| (index, index as u64 * chunk))
        .take_while(|(_, start)| *start < size)
        .map(|(index, start)| PartRange { index, start, end: (start + chunk - 1).min(size - 1) })
        .collect()
}

fn sibling(dest: &Path, suffix: &str) -> PathBuf {
    let mut name = dest.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(suffix);
    dest.with_file_name(name)
}

fn part_path(dest: &Path, index: usize) -> PathBuf {
    sibling(dest, &format!(".part{index}"))
}

fn piece_path(part: &Path) -> PathBuf {
    sibling(part, ".piece")
}

fn tmp_path(dest: &Path) -> PathBuf {
    sibling(dest, ".tmp")
}

/// Establishes the size with a one-byte ranged GET: a 206 with a
/// `Content-Range: bytes 0-0/<total>` proves range support and yields the
/// total in one round trip. A 200 means the server ignores `Range`, which
/// makes the whole scheme impossible, so it is an error rather than a
/// single-connection fallback.
async fn probe_size(client: &reqwest::Client, url: &str) -> Result<u64, String> {
    let response = client
        .get(url)
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .map_err(|e| format!("download: probing {url}: {e}"))?;
    let status = response.status();
    if status == StatusCode::OK {
        return Err(format!("download: {url} ignores Range requests (answered 200 to bytes=0-0); parallel ranged download needs range support"));
    }
    if status != StatusCode::PARTIAL_CONTENT {
        return Err(format!("download: probing {url}: HTTP {status}"));
    }
    let content_range = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| format!("download: {url} answered 206 without a Content-Range header"))?;
    let total = content_range
        .rsplit_once('/')
        .and_then(|(_, total)| total.trim().parse::<u64>().ok())
        .ok_or_else(|| format!("download: {url}: cannot read the total from Content-Range {content_range:?}"))?;
    Ok(total)
}

/// Throttled `(done, total)` progress shared by all part fetches.
struct Reporter<P: Fn(u64, u64) + Send + Sync> {
    progress: P,
    total: u64,
    done: AtomicU64,
    last_report: Mutex<Instant>,
}

impl<P: Fn(u64, u64) + Send + Sync> Reporter<P> {
    fn new(progress: P, total: u64) -> Self {
        Self { progress, total, done: AtomicU64::new(0), last_report: Mutex::new(Instant::now()) }
    }

    fn add(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
        let due = {
            let mut last = self.last_report.lock().unwrap_or_else(|p| p.into_inner());
            let due = last.elapsed() >= PROGRESS_INTERVAL;
            if due {
                *last = Instant::now();
            }
            due
        };
        if due {
            self.report_now();
        }
    }

    /// Un-counts the bytes of a piece that failed and will be refetched.
    fn discard(&self, bytes: u64) {
        self.done.fetch_sub(bytes, Ordering::Relaxed);
    }

    fn report_now(&self) {
        (self.progress)(self.done.load(Ordering::Relaxed), self.total);
    }
}

/// Fetches one part into its `.partN` file, piece by piece, resuming from the
/// complete pieces the file already holds.
async fn fetch_part<P: Fn(u64, u64) + Send + Sync>(
    cfg: &Config,
    client: &reqwest::Client,
    url: &str,
    part: PathBuf,
    range: PartRange,
    reporter: &Reporter<P>,
) -> Result<(), String> {
    let piece = piece_path(&part);
    // A partial piece from an interrupted run is never trusted.
    remove_if_present(&piece)?;

    let expected_len = range.len();
    let mut have = match std::fs::metadata(&part) {
        Ok(meta) => meta.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(format!("download: reading {}: {e}", part.display())),
    };
    if have > expected_len {
        return Err(format!(
            "download: {} holds {have} bytes but its range is {expected_len}; delete it to refetch",
            part.display()
        ));
    }
    let torn = if have == expected_len { 0 } else { have % cfg.piece_bytes };
    if torn != 0 {
        // An append that died mid-write: keep the complete pieces only.
        have -= torn;
        tracing::warn!("download: {} has a torn tail of {torn} bytes, resuming from {have}", part.display());
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&part)
            .map_err(|e| format!("download: opening {}: {e}", part.display()))?;
        file.set_len(have).map_err(|e| format!("download: truncating {}: {e}", part.display()))?;
    }
    reporter.add(have);

    let mut pos = range.start + have;
    while pos <= range.end {
        let end = range.end.min(pos + cfg.piece_bytes - 1);
        fetch_piece_with_retries(cfg, client, url, pos, end, &piece, reporter).await?;
        let (piece_owned, part_owned) = (piece.clone(), part.clone());
        tokio::task::spawn_blocking(move || append_piece(&piece_owned, &part_owned))
            .await
            .map_err(|e| format!("download: append task: {e}"))??;
        pos = end + 1;
    }
    Ok(())
}

fn append_piece(piece: &Path, part: &Path) -> Result<(), String> {
    let mut input = std::fs::File::open(piece).map_err(|e| format!("download: opening {}: {e}", piece.display()))?;
    let mut output = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(part)
        .map_err(|e| format!("download: opening {}: {e}", part.display()))?;
    std::io::copy(&mut input, &mut output).map_err(|e| format!("download: appending to {}: {e}", part.display()))?;
    output.flush().map_err(|e| format!("download: appending to {}: {e}", part.display()))?;
    drop(input);
    std::fs::remove_file(piece).map_err(|e| format!("download: removing {}: {e}", piece.display()))
}

fn remove_if_present(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("download: removing {}: {e}", path.display())),
    }
}

enum PieceError {
    /// Transport trouble: a fresh connection may succeed.
    Retry(String),
    /// The server answered wrongly: no retry can fix it.
    Fatal(String),
}

async fn fetch_piece_with_retries<P: Fn(u64, u64) + Send + Sync>(
    cfg: &Config,
    client: &reqwest::Client,
    url: &str,
    start: u64,
    end: u64,
    piece: &Path,
    reporter: &Reporter<P>,
) -> Result<(), String> {
    let mut backoff = cfg.retry_backoff_first;
    // Bytes of this piece already in the `.piece` file: a retry continues
    // after them instead of starting the piece over.
    let mut have = 0u64;
    for attempt in 1..=cfg.max_piece_attempts {
        let mut received = 0;
        match fetch_piece(cfg, client, url, start, end, have, piece, reporter, &mut received).await {
            Ok(()) => return Ok(()),
            Err(PieceError::Fatal(msg)) => {
                reporter.discard(have + received);
                return Err(msg);
            }
            Err(PieceError::Retry(msg)) => {
                // What arrived is on disk and stays counted.
                have += received;
                if have == end - start + 1 {
                    // Every byte arrived before the connection failed or
                    // went quiet: the piece is complete.
                    return Ok(());
                }
                if attempt == cfg.max_piece_attempts {
                    return Err(format!("download: bytes {start}-{end} failed {attempt} times, last: {msg}"));
                }
                tracing::warn!("download: bytes {start}-{end} attempt {attempt}: {msg}; continuing from byte {} in {backoff:?}", start + have);
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(cfg.retry_backoff_max);
            }
        }
    }
    Err(format!("download: bytes {start}-{end}: no attempts configured"))
}

/// One attempt at the rest of one piece: the `.piece` file already holds its
/// first `have` bytes, so this is a ranged GET for `start + have ..= end`
/// against the original url, appended to the file, and aborted when a
/// window passes with (almost) nothing delivered. `received` reports the
/// bytes this attempt counted into the reporter.
#[allow(clippy::too_many_arguments)]
async fn fetch_piece<P: Fn(u64, u64) + Send + Sync>(
    cfg: &Config,
    client: &reqwest::Client,
    url: &str,
    start: u64,
    end: u64,
    have: u64,
    piece: &Path,
    reporter: &Reporter<P>,
    received: &mut u64,
) -> Result<(), PieceError> {
    let from = start + have;
    let expected = end - from + 1;
    let response = client
        .get(url)
        .header(RANGE, format!("bytes={from}-{end}"))
        .send()
        .await
        .map_err(|e| PieceError::Retry(format!("request: {e}")))?;
    let status = response.status();
    if status == StatusCode::OK {
        return Err(PieceError::Fatal(format!("download: {url} ignored Range bytes={from}-{end} (answered 200)")));
    }
    if status != StatusCode::PARTIAL_CONTENT {
        let retryable = status.is_server_error()
            || status == StatusCode::REQUEST_TIMEOUT
            || status == StatusCode::TOO_MANY_REQUESTS;
        return Err(if retryable {
            PieceError::Retry(format!("HTTP {status}"))
        } else {
            PieceError::Fatal(format!("download: {url} bytes={from}-{end}: HTTP {status}"))
        });
    }
    if let Some(len) = response.content_length() {
        if len != expected {
            return Err(PieceError::Fatal(format!(
                "download: {url} answered bytes={from}-{end} with {len} bytes instead of {expected}"
            )));
        }
    }

    let mut file = open_piece(piece, have).map_err(PieceError::Fatal)?;
    let mut stream = response.bytes_stream();
    let stall_floor = cfg.stall_floor_bytes;
    let mut window_start = Instant::now();
    let mut window_bytes = 0u64;
    loop {
        let remaining = cfg.stall_window.saturating_sub(window_start.elapsed());
        match tokio::time::timeout(remaining, stream.next()).await {
            Err(_elapsed) => {}
            Ok(None) => break,
            Ok(Some(Err(e))) => return Err(PieceError::Retry(format!("connection dropped after {received} bytes: {e}"))),
            Ok(Some(Ok(chunk))) => {
                file.write_all(&chunk)
                    .map_err(|e| PieceError::Fatal(format!("download: writing {}: {e}", piece.display())))?;
                let n = chunk.len() as u64;
                *received += n;
                window_bytes += n;
                reporter.add(n);
                if *received > expected {
                    return Err(PieceError::Fatal(format!(
                        "download: {url} sent more than the {expected} bytes asked for (bytes={from}-{end})"
                    )));
                }
            }
        }
        if window_start.elapsed() >= cfg.stall_window {
            if window_bytes < stall_floor {
                return Err(PieceError::Retry(format!(
                    "stopped: {window_bytes} bytes in {:?} (floor {stall_floor})",
                    cfg.stall_window
                )));
            }
            window_start = Instant::now();
            window_bytes = 0;
        }
    }
    file.flush().map_err(|e| PieceError::Fatal(format!("download: writing {}: {e}", piece.display())))?;
    drop(file);
    if *received != expected {
        return Err(PieceError::Retry(format!("connection closed after {received} of {expected} bytes")));
    }
    Ok(())
}

/// Opens the `.piece` file to continue after its first `have` bytes (a fresh,
/// empty file when `have` is 0). Anything past `have` (a write the last
/// attempt did not finish) is cut off first.
fn open_piece(piece: &Path, have: u64) -> Result<std::fs::File, String> {
    use std::io::{Seek as _, SeekFrom};
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(have == 0)
        .open(piece)
        .map_err(|e| format!("download: opening {}: {e}", piece.display()))?;
    file.set_len(have).map_err(|e| format!("download: truncating {}: {e}", piece.display()))?;
    file.seek(SeekFrom::End(0)).map_err(|e| format!("download: seeking {}: {e}", piece.display()))?;
    Ok(file)
}

/// Why a join failed.
enum JoinError {
    /// The parts are wrong (a size or the sha256): they can never become the
    /// right file.
    Mismatch(String),
    /// Reading or writing failed (a full disk): the parts are fine and stay.
    Io(String),
}

/// Streams the parts into `dest.tmp` while hashing, checks every size and the
/// digest, then renames over `dest`. A mismatch removes the joined file AND
/// the parts: bytes that hash wrong can never become the right file. An I/O
/// failure removes only the joined file; the next try joins the parts again.
fn join_and_verify(dest: &Path, parts: &[(PathBuf, u64)], total: u64, expected_hash: &str) -> Result<(), String> {
    let tmp = tmp_path(dest);
    if let Err(e) = join_into(&tmp, parts, total, expected_hash) {
        let _ = std::fs::remove_file(&tmp);
        return Err(match e {
            JoinError::Mismatch(e) => {
                for (part, _) in parts {
                    let _ = std::fs::remove_file(part);
                }
                e
            }
            JoinError::Io(e) => e,
        });
    }
    std::fs::rename(&tmp, dest).map_err(|e| format!("download: placing {}: {e}", dest.display()))?;
    for (part, _) in parts {
        std::fs::remove_file(part).map_err(|e| format!("download: removing {}: {e}", part.display()))?;
    }
    Ok(())
}

fn join_into(tmp: &Path, parts: &[(PathBuf, u64)], total: u64, expected_hash: &str) -> Result<(), JoinError> {
    let io = |what: &str, path: &Path, e: std::io::Error| JoinError::Io(format!("download: {what} {}: {e}", path.display()));
    let mut output = std::io::BufWriter::new(std::fs::File::create(tmp).map_err(|e| io("creating", tmp, e))?);
    let mut hasher = Sha256::new();
    let mut written = 0u64;
    let mut buf = vec![0u8; JOIN_BUFFER_BYTES];
    for (part, expected_len) in parts {
        let len = std::fs::metadata(part).map_err(|e| io("reading", part, e))?.len();
        if len != *expected_len {
            return Err(JoinError::Mismatch(format!(
                "download: size mismatch: {} is {len} bytes, expected {expected_len}",
                part.display()
            )));
        }
        let mut input = std::fs::File::open(part).map_err(|e| io("opening", part, e))?;
        loop {
            let n = input.read(&mut buf).map_err(|e| io("reading", part, e))?;
            if n == 0 {
                break;
            }
            output.write_all(&buf[..n]).map_err(|e| io("writing", tmp, e))?;
            hasher.update(&buf[..n]);
            written += n as u64;
        }
    }
    output.flush().map_err(|e| io("writing", tmp, e))?;
    drop(output);
    if written != total {
        return Err(JoinError::Mismatch(format!("download: size mismatch: joined {written} bytes, expected {total}")));
    }
    let actual = hex(&hasher.finalize());
    if actual != expected_hash {
        return Err(JoinError::Mismatch(format!("download: sha256 mismatch: got {actual}, expected {expected_hash}")));
    }
    Ok(())
}

/// The sha256 of a file on disk, as lowercase hex.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut input = std::fs::File::open(path).map_err(|e| format!("download: opening {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; JOIN_BUFFER_BYTES];
    loop {
        let n = input.read(&mut buf).map_err(|e| format!("download: reading {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;

    use axum::extract::State;
    use axum::http::{header, HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::Router;

    const TEST_BODY_BYTES: usize = 3 * 1024 * 1024 + 12_345;
    const TEST_PIECE_BYTES: u64 = 256 * 1024;

    fn test_config() -> Config {
        Config {
            parts: 4,
            piece_bytes: TEST_PIECE_BYTES,
            stall_floor_bytes: 1,
            stall_window: Duration::from_secs(5),
            max_piece_attempts: 3,
            retry_backoff_first: Duration::from_millis(10),
            retry_backoff_max: Duration::from_millis(20),
        }
    }

    /// Deterministic pseudo-random bytes (xorshift64), no rand dependency.
    fn random_body(len: usize) -> Vec<u8> {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            out.extend_from_slice(&state.to_le_bytes());
        }
        out.truncate(len);
        out
    }

    fn sha256_of(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    #[derive(Default)]
    struct Served {
        body: Vec<u8>,
        honor_range: bool,
        /// Every `(start, end)` a client asked for, in arrival order.
        ranges: Mutex<Vec<(u64, u64)>>,
        /// A slow link: every response is sent as `(chunk bytes, pause)` steps.
        throttle: Option<(usize, Duration)>,
        /// The first request starting at this offset sends `stall_after`
        /// bytes, then nothing more (a connection that silently stops).
        stall_once_at: Option<u64>,
        stall_after: usize,
        stalled: std::sync::atomic::AtomicBool,
        /// The first request starting at this offset sends every byte with
        /// no Content-Length, then never ends the body (a connection that
        /// goes silent at close).
        reset_after_all_once_at: Option<u64>,
        reset: std::sync::atomic::AtomicBool,
    }

    async fn serve(State(s): State<Arc<Served>>, headers: HeaderMap) -> Response {
        let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).filter(|_| s.honor_range);
        let Some(range) = range else {
            return (StatusCode::OK, s.body.clone()).into_response();
        };
        let (start, end) = range
            .strip_prefix("bytes=")
            .and_then(|r| r.split_once('-'))
            .and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?)))
            .expect("test client sends bytes=a-b");
        s.ranges.lock().unwrap().push((start, end));
        let slice = s.body[start as usize..=end as usize].to_vec();
        let headers = [
            (header::CONTENT_RANGE, format!("bytes {start}-{end}/{}", s.body.len())),
            (header::CONTENT_LENGTH, slice.len().to_string()),
        ];
        if s.reset_after_all_once_at == Some(start) && !s.reset.swap(true, Ordering::SeqCst) {
            // No Content-Length: the client only learns the body is over
            // from its end, which never comes.
            let stream = futures_util::stream::iter(vec![Ok::<_, std::io::Error>(slice)]).chain(futures_util::stream::pending());
            return (StatusCode::PARTIAL_CONTENT, [headers[0].clone()], axum::body::Body::from_stream(stream)).into_response();
        }
        let stall = s.stall_once_at == Some(start) && !s.stalled.swap(true, Ordering::SeqCst);
        if stall {
            let head = slice[..s.stall_after].to_vec();
            let stream = futures_util::stream::once(async move { Ok::<_, std::io::Error>(head) })
                .chain(futures_util::stream::pending());
            return (StatusCode::PARTIAL_CONTENT, headers, axum::body::Body::from_stream(stream)).into_response();
        }
        if let Some((chunk, pause)) = s.throttle {
            let pieces: Vec<Vec<u8>> = slice.chunks(chunk).map(|c| c.to_vec()).collect();
            let stream = futures_util::stream::iter(pieces).then(move |piece| async move {
                tokio::time::sleep(pause).await;
                Ok::<_, std::io::Error>(piece)
            });
            return (StatusCode::PARTIAL_CONTENT, headers, axum::body::Body::from_stream(stream)).into_response();
        }
        (StatusCode::PARTIAL_CONTENT, headers, slice).into_response()
    }

    /// Starts the range-capable test server on a free port; returns the file url.
    async fn start_server(served: Arc<Served>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().route("/file.bin", get(serve)).with_state(served);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://127.0.0.1:{port}/file.bin")
    }

    fn fresh_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rillio-download-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn full_fetch_is_byte_identical_with_the_right_hash() {
        let body = random_body(TEST_BODY_BYTES);
        let hash = sha256_of(&body);
        let served = Arc::new(Served { body: body.clone(), honor_range: true, ..Default::default() });
        let url = start_server(served.clone()).await;
        let dir = fresh_dir("full");
        let dest = dir.join("file.bin");
        let reports: Arc<Mutex<Vec<(u64, u64)>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = reports.clone();

        fetch_with(&test_config(), &url, &dest, body.len() as u64, &hash, move |done, total| {
            sink.lock().unwrap().push((done, total));
        })
        .await
        .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(leftovers(&dir), vec!["file.bin"], "parts and tmp are cleaned up");
        let reports = reports.lock().unwrap();
        assert_eq!(reports.last(), Some(&(body.len() as u64, body.len() as u64)));
        assert!(reports.windows(2).all(|w| w[0].0 <= w[1].0), "progress never goes backwards: {reports:?}");
        // Every piece was its own request, none larger than a piece.
        let ranges = served.ranges.lock().unwrap();
        assert!(ranges.iter().skip(1).all(|(a, b)| b - a < TEST_PIECE_BYTES), "{ranges:?}");
        assert_eq!(ranges[0], (0, 0), "the size probe comes first");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resume_keeps_complete_pieces_and_discards_partial_ones() {
        let body = random_body(TEST_BODY_BYTES);
        let hash = sha256_of(&body);
        let served = Arc::new(Served { body: body.clone(), honor_range: true, ..Default::default() });
        let url = start_server(served.clone()).await;
        let dir = fresh_dir("resume");
        let dest = dir.join("file.bin");
        let cfg = test_config();
        let ranges = part_ranges(body.len() as u64, cfg.parts);
        let part0 = ranges[0];
        let part1 = ranges[1];

        // A previous run finished part 0, completed one piece of part 1, died
        // mid-append on its second piece (torn tail) and left its .piece file.
        std::fs::write(part_path(&dest, 0), &body[part0.start as usize..=part0.end as usize]).unwrap();
        let torn_tail = 1000usize;
        let kept = TEST_PIECE_BYTES as usize;
        std::fs::write(part_path(&dest, 1), &body[part1.start as usize..part1.start as usize + kept + torn_tail]).unwrap();
        std::fs::write(piece_path(&part_path(&dest, 1)), vec![0xAB; 4321]).unwrap();

        fetch_with(&cfg, &url, &dest, body.len() as u64, &hash, |_, _| {}).await.unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(leftovers(&dir), vec!["file.bin"]);
        let ranges = served.ranges.lock().unwrap();
        let requested: Vec<(u64, u64)> = ranges.iter().copied().filter(|r| *r != (0, 0)).collect();
        assert!(requested.iter().all(|(a, _)| *a > part0.end), "part 0 was refetched: {requested:?}");
        let part1_first = requested.iter().filter(|(a, _)| *a >= part1.start && *a <= part1.end).map(|(a, _)| *a).min();
        assert_eq!(part1_first, Some(part1.start + TEST_PIECE_BYTES), "part 1 resumes after its complete piece");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn wrong_sha256_fails_and_leaves_nothing() {
        let body = random_body(TEST_BODY_BYTES);
        let served = Arc::new(Served { body: body.clone(), honor_range: true, ..Default::default() });
        let url = start_server(served).await;
        let dir = fresh_dir("badhash");
        let dest = dir.join("file.bin");
        let wrong = "0".repeat(SHA256_HEX_LEN);

        let err = fetch_with(&test_config(), &url, &dest, body.len() as u64, &wrong, |_, _| {}).await.unwrap_err();

        assert!(err.contains("sha256 mismatch"), "{err}");
        assert!(err.contains(&sha256_of(&body)), "says which hash it got: {err}");
        assert!(leftovers(&dir).is_empty(), "no dest, tmp or parts: {:?}", leftovers(&dir));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn server_ignoring_range_fails_loudly() {
        let body = random_body(TEST_BODY_BYTES);
        let hash = sha256_of(&body);
        let served = Arc::new(Served { body: body.clone(), honor_range: false, ..Default::default() });
        let url = start_server(served).await;
        let dir = fresh_dir("norange");
        let dest = dir.join("file.bin");

        let err = fetch_with(&test_config(), &url, &dest, body.len() as u64, &hash, |_, _| {}).await.unwrap_err();

        assert!(err.contains("ignores Range"), "{err}");
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn wrong_expected_size_fails_before_downloading() {
        let body = random_body(TEST_BODY_BYTES);
        let hash = sha256_of(&body);
        let served = Arc::new(Served { body: body.clone(), honor_range: true, ..Default::default() });
        let url = start_server(served.clone()).await;
        let dir = fresh_dir("badsize");
        let dest = dir.join("file.bin");

        let err = fetch_with(&test_config(), &url, &dest, body.len() as u64 + 1, &hash, |_, _| {}).await.unwrap_err();

        assert!(err.contains("server reports"), "{err}");
        assert_eq!(served.ranges.lock().unwrap().len(), 1, "only the probe was sent");
        assert!(leftovers(&dir).is_empty());
    }

    /// Review 1 P2-1: a slow link (each connection well under 200 KB/s, as
    /// below about 6 Mbit/s total or beside a busy torrent) still finishes:
    /// only a connection that stops is a stall.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_slow_connection_that_keeps_moving_is_not_a_stall() {
        let body = random_body(512 * 1024);
        let hash = sha256_of(&body);
        // 16 KB every 100 ms: about 160 KB/s per connection.
        let served = Arc::new(Served { body: body.clone(), honor_range: true, throttle: Some((16 * 1024, Duration::from_millis(100))), ..Default::default() });
        let url = start_server(served.clone()).await;
        let dir = fresh_dir("slow");
        let dest = dir.join("file.bin");
        let cfg = Config {
            parts: 2,
            // One piece per part, 1.6 s each at this rate: longer than a window.
            piece_bytes: 256 * 1024,
            stall_window: Duration::from_secs(1),
            max_piece_attempts: 2,
            ..test_config()
        };
        let cfg = Config { stall_floor_bytes: Config::default().stall_floor_bytes, ..cfg };

        fetch_with(&cfg, &url, &dest, body.len() as u64, &hash, |_, _| {}).await.unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        let ranges = served.ranges.lock().unwrap();
        assert_eq!(ranges.len(), 1 + 2, "the probe and one request per piece, no retries: {ranges:?}");
    }

    /// Review 1 P2-1: a connection that stops mid-piece is retried from the
    /// bytes already received, not from the start of the piece, and the
    /// progress never falls back.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stopped_connection_resumes_where_it_stopped() {
        let body = random_body(TEST_BODY_BYTES);
        let hash = sha256_of(&body);
        let cfg = Config { stall_window: Duration::from_secs(1), ..test_config() };
        let part1 = part_ranges(body.len() as u64, cfg.parts)[1];
        let served = Arc::new(Served {
            body: body.clone(),
            honor_range: true,
            stall_once_at: Some(part1.start),
            stall_after: 100_000,
            ..Default::default()
        });
        let url = start_server(served.clone()).await;
        let dir = fresh_dir("stopped");
        let dest = dir.join("file.bin");
        let reports: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = reports.clone();

        fetch_with(&cfg, &url, &dest, body.len() as u64, &hash, move |done, _| sink.lock().unwrap().push(done)).await.unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert_eq!(leftovers(&dir), vec!["file.bin"]);
        let ranges = served.ranges.lock().unwrap();
        let piece_end = part1.start + TEST_PIECE_BYTES - 1;
        assert!(ranges.contains(&(part1.start + 100_000, piece_end)), "resumed after the 100000 bytes it had: {ranges:?}");
        assert_eq!(ranges.iter().filter(|r| r.0 == part1.start).count(), 1, "the piece was not restarted: {ranges:?}");
        let reports = reports.lock().unwrap();
        assert!(reports.windows(2).all(|w| w[0] <= w[1]), "progress never goes backwards: {reports:?}");
    }

    /// Review 2 R2-P3: a connection that stops after delivering the whole
    /// piece leaves the piece complete; it is kept, not asked for again with
    /// an empty range.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_piece_complete_before_its_connection_stopped_is_kept() {
        let body = random_body(TEST_BODY_BYTES);
        let hash = sha256_of(&body);
        let cfg = Config { stall_window: Duration::from_secs(1), ..test_config() };
        let part1 = part_ranges(body.len() as u64, cfg.parts)[1];
        let served = Arc::new(Served {
            body: body.clone(),
            honor_range: true,
            reset_after_all_once_at: Some(part1.start),
            ..Default::default()
        });
        let url = start_server(served.clone()).await;
        let dir = fresh_dir("resetafterall");
        let dest = dir.join("file.bin");

        fetch_with(&cfg, &url, &dest, body.len() as u64, &hash, |_, _| {}).await.unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert!(served.reset.load(Ordering::SeqCst), "the reset happened");
        let ranges = served.ranges.lock().unwrap();
        let piece_end = part1.start + TEST_PIECE_BYTES - 1;
        assert!(ranges.iter().all(|&(a, b)| a <= b), "no empty range asked for: {ranges:?}");
        assert_eq!(ranges.iter().filter(|r| r.0 > part1.start && r.0 <= piece_end).count(), 0, "{ranges:?}");
    }

    /// Review 1 P3-4: a write failure while joining (a full disk) removes only
    /// the half-joined file; the complete parts stay for the next try.
    #[test]
    fn a_failed_join_write_keeps_the_parts() {
        let dir = fresh_dir("joinio");
        let dest = dir.join("file.bin");
        let body = random_body(10_000);
        let parts = vec![(part_path(&dest, 0), 6_000u64), (part_path(&dest, 1), 4_000u64)];
        std::fs::write(&parts[0].0, &body[..6_000]).unwrap();
        std::fs::write(&parts[1].0, &body[6_000..]).unwrap();
        // The joined file cannot be created: a directory holds its name.
        std::fs::create_dir(tmp_path(&dest)).unwrap();

        let err = join_and_verify(&dest, &parts, 10_000, &sha256_of(&body)).unwrap_err();

        assert!(err.contains("creating"), "{err}");
        assert!(parts.iter().all(|(p, _)| p.exists()), "the parts survive: {:?}", leftovers(&dir));
        std::fs::remove_dir(tmp_path(&dest)).unwrap();
        join_and_verify(&dest, &parts, 10_000, &sha256_of(&body)).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body, "the next try joins them");
    }

    #[test]
    fn part_ranges_cover_the_file_exactly_once() {
        for (size, parts) in [(1u64, 4usize), (2, 4), (7, 4), (100, 3), (TEST_BODY_BYTES as u64, 4)] {
            let ranges = part_ranges(size, parts);
            assert!(ranges.len() <= parts);
            assert_eq!(ranges[0].start, 0);
            assert_eq!(ranges.last().unwrap().end, size - 1);
            for w in ranges.windows(2) {
                assert_eq!(w[0].end + 1, w[1].start, "{size}/{parts}: {ranges:?}");
            }
            assert_eq!(ranges.iter().map(|r| r.len()).sum::<u64>(), size);
        }
    }
}
