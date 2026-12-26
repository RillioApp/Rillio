//! S2 - the `rillio://` byte plane: mpv reads torrent bytes IN-PROCESS.
//!
//! Instead of `http://127.0.0.1:<port>/<info_hash>/<idx>`, the player loads
//! `rillio://<info_hash>/<idx>` and libmpv pulls the bytes through
//! `mpv_stream_cb_add_ro` callbacks that sit directly on top of the streaming
//! server's [`Engine`] (librqbit `FileStream`). No socket, no HTTP framing, no
//! loopback origin surface.
//!
//! Three pieces live here:
//!  1. the url grammar ([`format_url`] / [`parse_url`]) - deliberately STRICT,
//!     because widening what a player may open is a security decision;
//!  2. the generic callback plumbing ([`register`], [`ByteSource`]) - the raw
//!     FFI is in [`crate::mpv`], everything unsafe about lifetimes is here;
//!  3. the [`Engine`] bridge ([`EngineSources`]) - `get_or_create_for_file`
//!     (which also selects the played file) + `touch` + tail prefetch, then a
//!     `FileStream` driven with `Handle::block_on`.
//!
//! THREADING RULE. mpv calls these callbacks synchronously from its demuxer /
//! stream threads, which are NOT tokio workers, and blocking in them is both
//! allowed and expected. That is what makes `Handle::block_on` legal here.
//! Calling it from a tokio worker instead would deadlock, so every entry point
//! asserts it is off-runtime and fails loud rather than hanging.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rillio_streaming_server::engine::{Engine, Handle};
use rillio_streaming_server::holes::{PlayerReader, ReadOutcome, Role};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::mpv::{
    Mpv, MpvStreamCbInfo, MPV_ERROR_GENERIC, MPV_ERROR_LOADING_FAILED, MPV_ERROR_UNSUPPORTED,
};

/// The scheme, without `://`. Registered with mpv under exactly this name.
pub const SCHEME: &str = "rillio";

/// Tail bytes warmed ahead of the front read, mirroring the HTTP path
/// (`crates/streaming-server/src/stream.rs`). 8 MiB fits inside librqbit's
/// 32 MiB per-stream priority window and covers the Cues (the MKV seek index,
/// usually at EOF) that mpv reaches for right after open.
const PREFETCH_TAIL_BYTES: u64 = 8 * 1024 * 1024;

/// Cap on one tail prefetch, so a stalled swarm cannot leak the task forever.
const PREFETCH_TIMEOUT: Duration = Duration::from_secs(300);

// A torrent ABSENT from the session at open time fails the load IMMEDIATELY
// (no add, no timeout). mpv cannot cancel `open_fn` - `cancel_fn` is installed
// only after open returns (see `open_cb`) - so any wait here holds mpv's
// stream thread hostage: `stop`, a replacing `loadfile` and
// `mpv_terminate_destroy` all queue behind it. Absence means the `/create`
// POST either was skipped (a stream with infoHash + finite fileIdx
// short-circuits createTorrent.js) or has not landed yet (observed live: a
// cold magnet's create raced the loadfile). Either way the right move is the
// same: error now, let ShellVideo's one-shot HTTP retry take over - the HTTP
// route adds the torrent and waits for metadata CANCELLABLY (mpv can abort a
// socket read at any time), so failing fast costs nothing and an earlier 15s
// bounded wait here was pure dead air before the same fallback.

// ---------------------------------------------------------------------------
// 1. the url grammar
// ---------------------------------------------------------------------------

/// Why a `rillio://` url was refused. Every variant is a hard reject: there is
/// no lenient path, because this grammar is what the player allowlist trusts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// Missing or wrong `rillio://` prefix.
    Scheme,
    /// The infohash is not exactly 40 lowercase hex characters.
    InfoHash,
    /// The file index is not a bare decimal `u32` (no sign, no leading zeros).
    FileIndex,
    /// Anything after `<info_hash>/<idx>`: extra path, query, or fragment.
    Trailing,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            ParseError::Scheme => "not a rillio:// url",
            ParseError::InfoHash => "info hash must be exactly 40 lowercase hex characters",
            ParseError::FileIndex => "file index must be a bare decimal u32",
            ParseError::Trailing => "trailing content after rillio://<info_hash>/<file_idx>",
        };
        f.write_str(s)
    }
}

/// Build the canonical url. `info_hash` must already be 40 lowercase hex; this
/// does not normalise, so a caller handing it garbage produces a url its own
/// [`parse_url`] rejects (fail loud, not silently rewritten).
pub fn format_url(info_hash: &str, file_idx: u32) -> String {
    format!("{SCHEME}://{info_hash}/{file_idx}")
}

/// Parse `rillio://<40 lowercase hex>/<u32>` and NOTHING else.
///
/// Deliberately stricter than the HTTP route, which also accepts `-1`
/// (guess-the-main-file) and url-encoded filenames: the caller resolves the
/// real index before handing a url to the player, so this grammar stays a
/// closed set of two integers. Uppercase hex, a query string, a trailing
/// `/filename.mkv`, a fragment, leading zeros and `+`/`-` signs are all
/// rejected, so there is exactly one spelling of any given stream.
pub fn parse_url(url: &str) -> Result<(String, u32), ParseError> {
    let rest = url
        .strip_prefix(SCHEME)
        .and_then(|r| r.strip_prefix("://"))
        .ok_or(ParseError::Scheme)?;
    let (info_hash, idx) = rest.split_once('/').ok_or(ParseError::Trailing)?;

    if info_hash.len() != 40
        || !info_hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ParseError::InfoHash);
    }
    // No second segment, no query, no fragment.
    if idx.contains(['/', '?', '#']) {
        return Err(ParseError::Trailing);
    }
    if idx.is_empty()
        || idx.len() > 10
        || !idx.bytes().all(|b| b.is_ascii_digit())
        || (idx.len() > 1 && idx.starts_with('0'))
    {
        return Err(ParseError::FileIndex);
    }
    let file_idx: u32 = idx.parse().map_err(|_| ParseError::FileIndex)?;
    Ok((info_hash.to_owned(), file_idx))
}

// ---------------------------------------------------------------------------
// 2. the callback plumbing
// ---------------------------------------------------------------------------

/// One open stream, as mpv sees it. `read`/`seek`/`size` are called from a
/// single mpv stream thread and never concurrently with each other; only
/// [`canceller`](ByteSource::canceller) is touched from another thread.
pub trait ByteSource: Send {
    /// Total length in bytes, or `None` when unknown (mpv gets
    /// `MPV_ERROR_UNSUPPORTED` and treats the stream as unbounded).
    fn size(&mut self) -> Option<u64>;

    /// Fill `buf`; `Ok(0)` means EOF. Blocking is expected.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String>;

    /// Seek to an absolute offset, returning the new position. `None` means the
    /// stream is not seekable (mpv gets `MPV_ERROR_UNSUPPORTED`).
    fn seek(&mut self, pos: u64) -> Result<u64, String>;

    /// A handle mpv may trip from another thread to unblock a parked read.
    /// `None` means "not cancellable" and mpv is told so (NULL `cancel_fn`).
    fn canceller(&self) -> Option<Arc<CancelFlag>> {
        None
    }
}

/// Opens a stream for one `(info_hash, file_idx)` pair. Lives for as long as
/// the mpv instance it was registered with.
pub trait SourceFactory: Send + Sync + 'static {
    fn open(&self, info_hash: &str, file_idx: u32) -> Result<Box<dyn ByteSource>, String>;
}

impl<F> SourceFactory for F
where
    F: Fn(&str, u32) -> Result<Box<dyn ByteSource>, String> + Send + Sync + 'static,
{
    fn open(&self, info_hash: &str, file_idx: u32) -> Result<Box<dyn ByteSource>, String> {
        self(info_hash, file_idx)
    }
}

/// Sticky cancellation shared between a blocked read and mpv's `cancel_fn`.
/// Sticky on purpose: mpv cancels a stream it is about to close, so a late
/// read must not sneak past a cancel that arrived while it was starting.
#[derive(Default)]
pub struct CancelFlag {
    cancelled: AtomicBool,
    notify: tokio::sync::Notify,
}

impl CancelFlag {
    pub fn new() -> Self {
        Self::default()
    }

    /// Trip the flag and wake a parked read. Safe from any thread.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
        // A permit for a waiter that has not registered yet.
        self.notify.notify_one();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Resolves once [`cancel`](Self::cancel) has been called (immediately if it
    /// already has).
    async fn cancelled(&self) {
        loop {
            let waiter = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            waiter.await;
            if self.is_cancelled() {
                return;
            }
        }
    }
}

/// The `user_data` mpv keeps for the registered protocol.
struct Registration {
    factory: Box<dyn SourceFactory>,
}

/// The per-stream cookie. `source` is a SEPARATE allocation reached through a
/// raw pointer, so `read`/`seek`/`size` can take `&mut` to it while `cancel_fn`
/// concurrently takes `&` to `cancel` without the two ever aliasing the same
/// object.
struct Cookie {
    source: *mut Box<dyn ByteSource>,
    cancel: Option<Arc<CancelFlag>>,
}

/// Register [`SCHEME`] on `mpv`, served by `factory`.
///
/// Call BEFORE `mpv.initialize()`. Returns `Err` when the DLL has no
/// `mpv_stream_cb_add_ro` or its client API predates the ABI - the documented
/// fallback is then to keep loading the HTTP stream url.
pub fn register<S: SourceFactory>(mpv: &Mpv, factory: S) -> Result<(), String> {
    let reg = Box::into_raw(Box::new(Registration { factory: Box::new(factory) }));
    // SAFETY: `reg` is a live Box leak; on success mpv takes ownership and
    // `free_registration` runs after mpv_terminate_destroy. On failure we take
    // it back and drop it here, so neither path leaks.
    let res = unsafe {
        mpv.add_stream_protocol(SCHEME, reg as *mut c_void, open_cb, free_registration)
    };
    if res.is_err() {
        drop(unsafe { Box::from_raw(reg) });
    }
    res
}

unsafe extern "C" fn free_registration(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    drop(Box::from_raw(ptr as *mut Registration));
}

/// `mpv_stream_cb_open_ro_fn`. `uri` is the full url including the scheme.
unsafe extern "C" fn open_cb(
    user_data: *mut c_void,
    uri: *mut c_char,
    info: *mut MpvStreamCbInfo,
) -> c_int {
    // A panic must never unwind into mpv's C frames.
    let result = catch_unwind(AssertUnwindSafe(|| {
        if user_data.is_null() || uri.is_null() || info.is_null() {
            tracing::error!("rillio://: open called with a null argument");
            return MPV_ERROR_LOADING_FAILED;
        }
        let reg = &*(user_data as *const Registration);
        let url = match CStr::from_ptr(uri).to_str() {
            Ok(s) => s,
            Err(_) => {
                tracing::error!("rillio://: url is not valid utf-8");
                return MPV_ERROR_LOADING_FAILED;
            }
        };
        let (info_hash, file_idx) = match parse_url(url) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!("rillio://: refusing {url:?}: {e}");
                return MPV_ERROR_LOADING_FAILED;
            }
        };
        let source = match reg.factory.open(&info_hash, file_idx) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!("rillio://{info_hash}/{file_idx}: open failed: {e}");
                return MPV_ERROR_LOADING_FAILED;
            }
        };
        let cancel = source.canceller();
        let cookie = Box::into_raw(Box::new(Cookie {
            source: Box::into_raw(Box::new(source)),
            cancel: cancel.clone(),
        }));
        (*info).cookie = cookie as *mut c_void;
        (*info).read_fn = Some(read_cb);
        (*info).seek_fn = Some(seek_cb);
        (*info).size_fn = Some(size_cb);
        (*info).close_fn = Some(close_cb);
        (*info).cancel_fn = if cancel.is_some() { Some(cancel_cb) } else { None };
        tracing::debug!("rillio://{info_hash}/{file_idx}: stream opened");
        0
    }));
    result.unwrap_or_else(|_| {
        tracing::error!("rillio://: panic in open callback");
        MPV_ERROR_LOADING_FAILED
    })
}

unsafe extern "C" fn read_cb(cookie: *mut c_void, buf: *mut c_char, nbytes: u64) -> i64 {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if cookie.is_null() || buf.is_null() {
            return MPV_ERROR_GENERIC;
        }
        let c = &*(cookie as *const Cookie);
        let n = nbytes.min(isize::MAX as u64) as usize;
        if n == 0 {
            return 0;
        }
        let slice = std::slice::from_raw_parts_mut(buf as *mut u8, n);
        match (*c.source).read(slice) {
            Ok(read) => read as i64,
            Err(e) => {
                tracing::error!("rillio://: read failed: {e}");
                MPV_ERROR_GENERIC
            }
        }
    }));
    result.unwrap_or_else(|_| {
        tracing::error!("rillio://: panic in read callback");
        MPV_ERROR_GENERIC
    })
}

unsafe extern "C" fn seek_cb(cookie: *mut c_void, offset: i64) -> i64 {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if cookie.is_null() || offset < 0 {
            return MPV_ERROR_GENERIC;
        }
        let c = &*(cookie as *const Cookie);
        match (*c.source).seek(offset as u64) {
            Ok(pos) => pos as i64,
            Err(e) => {
                tracing::error!("rillio://: seek to {offset} failed: {e}");
                MPV_ERROR_UNSUPPORTED
            }
        }
    }));
    result.unwrap_or_else(|_| {
        tracing::error!("rillio://: panic in seek callback");
        MPV_ERROR_GENERIC
    })
}

unsafe extern "C" fn size_cb(cookie: *mut c_void) -> i64 {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if cookie.is_null() {
            return MPV_ERROR_UNSUPPORTED;
        }
        let c = &*(cookie as *const Cookie);
        match (*c.source).size() {
            Some(len) => len.min(i64::MAX as u64) as i64,
            None => MPV_ERROR_UNSUPPORTED,
        }
    }));
    result.unwrap_or_else(|_| {
        tracing::error!("rillio://: panic in size callback");
        MPV_ERROR_UNSUPPORTED
    })
}

/// Called from ANOTHER thread while a read may be parked. Only touches
/// `Cookie::cancel`, never `Cookie::source`.
unsafe extern "C" fn cancel_cb(cookie: *mut c_void) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if cookie.is_null() {
            return;
        }
        let c = &*(cookie as *const Cookie);
        if let Some(flag) = &c.cancel {
            flag.cancel();
        }
    }));
}

/// mpv closes a stream only after its stream thread has left `read`/`seek`
/// (it trips `cancel_fn` first and waits), so taking ownership of the source
/// here never races the `&mut` those callbacks hold. The extra `cancel` below
/// is belt-and-braces for a cancel mpv skipped.
unsafe extern "C" fn close_cb(cookie: *mut c_void) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if cookie.is_null() {
            return;
        }
        let c = Box::from_raw(cookie as *mut Cookie);
        // Unblock anything still parked before the source is dropped.
        if let Some(flag) = &c.cancel {
            flag.cancel();
        }
        drop(Box::from_raw(c.source));
        tracing::debug!("rillio://: stream closed");
    }));
}

// ---------------------------------------------------------------------------
// 3. the Engine bridge
// ---------------------------------------------------------------------------

/// Serves `rillio://` out of a live streaming-server [`Engine`].
///
/// `runtime` is captured at registration time and is the ONLY way these
/// callbacks reach async code: they run on mpv threads, so `block_on` parks the
/// mpv thread (correct) instead of a tokio worker (deadlock).
pub struct EngineSources {
    engine: Engine,
    runtime: tokio::runtime::Handle,
}

impl EngineSources {
    pub fn new(engine: Engine, runtime: tokio::runtime::Handle) -> Self {
        Self { engine, runtime }
    }
}

/// Refuse to `block_on` from inside a tokio worker: that is the documented
/// deadlock, and a silent hang is the worst possible failure mode here.
fn assert_off_runtime(what: &str) -> Result<(), String> {
    if tokio::runtime::Handle::try_current().is_ok() {
        return Err(format!(
            "rillio:// {what} was called from a tokio runtime thread; \
             stream_cb callbacks must run on mpv threads only"
        ));
    }
    Ok(())
}

impl SourceFactory for EngineSources {
    fn open(&self, info_hash: &str, file_idx: u32) -> Result<Box<dyn ByteSource>, String> {
        assert_off_runtime("open")?;
        let engine = self.engine.clone();
        let idx = file_idx as usize;
        let ih = info_hash.to_owned();
        let runtime = self.runtime.clone();
        // A torrent already in the session makes the get_or_create below a
        // cheap lookup, so the open may take as long as the bytes need (reads
        // parking on unverified pieces is by design, and cancel_fn covers them
        // once open has returned). An ABSENT torrent fails the load right here:
        // see the absence note above the parse grammar.
        if self.engine.get(info_hash).is_none() {
            return Err(format!(
                "{info_hash}: not in the session; failing the load immediately \
                 so mpv's stream thread is never held (no cancel exists during \
                 open) - the web side retries over the HTTP stream url"
            ));
        }

        self.runtime.block_on(async move {
            let open = async {
                // Idempotent get-or-create; never re-adds a live torrent (that
                // would reset it to `initializing` and fail concurrent reads).
                // It also makes sure the played file is the one downloading:
                // parity with the HTTP stream route, so playing over this byte
                // plane never leaves a torrent pulling every file (a legacy
                // all-files selection is narrowed here too).
                // Get, never create: the check above can be outrun (a probe
                // release removing the torrent right after it), and an add
                // here would run inside mpv's open with none of the stream's
                // trackers. Gone by now is the same refusal as absent above.
                let (handle, idx) = engine
                    .played_file(&ih, idx)
                    .await
                    .map_err(|e| format!("rillio:// open {ih}/{idx} failed: {e:#}"))?
                    .ok_or_else(|| {
                        format!(
                            "{ih}: not in the session (removed after the open looked); failing the load \
                             immediately - the web side retries over the HTTP stream url"
                        )
                    })?;
                // Mark active so the cache sweeper never evicts what is playing.
                engine.touch(&ih);

                let len = Engine::files(&handle)[idx].length;

                // Tail-prefetch parity with the HTTP route: warm the Cues once per
                // file so mpv's opening tail seek does not race the front read.
                spawn_tail_prefetch(&runtime, &engine, &handle, &ih, idx, len);

                // The player's reader: parks on a missing piece like a
                // FileStream, and is released when the player seeks away from
                // one or takes the offer to skip it (rillio_streaming_server::holes).
                let reader = engine
                    .player_reader(&handle, idx, Role::Player)
                    .map_err(|e| format!("{ih}: opening file {idx} failed: {e:#}"))?;

                Ok(Box::new(PlayerSource {
                    runtime: runtime.clone(),
                    reader,
                    len,
                    cancel: Arc::new(CancelFlag::new()),
                    label: format!("{ih}/{idx}"),
                }) as Box<dyn ByteSource>)
            };
            open.await
        })
    }
}

/// Serves `rillio://` to the colour prober's headless mpv
/// ([`crate::probe`]): torrents already in the engine, through
/// [`Engine::head_stream`], which never adds or adopts the torrent, changes
/// its selection or marks it active (all of which a playback open does).
pub struct ProbeSources {
    engine: Engine,
    runtime: tokio::runtime::Handle,
}

impl ProbeSources {
    pub fn new(engine: Engine, runtime: tokio::runtime::Handle) -> Self {
        Self { engine, runtime }
    }
}

impl SourceFactory for ProbeSources {
    fn open(&self, info_hash: &str, file_idx: u32) -> Result<Box<dyn ByteSource>, String> {
        assert_off_runtime("probe open")?;
        let idx = file_idx as usize;
        // librqbit's FileStream registers itself with the torrent's live
        // state: create it inside the runtime.
        let _enter = self.runtime.enter();
        let (stream, len) = self
            .engine
            .head_stream(info_hash, idx)
            .map_err(|e| format!("rillio:// probe open {info_hash}/{idx} failed: {e:#}"))?;
        Ok(Box::new(TorrentSource {
            runtime: self.runtime.clone(),
            stream,
            len,
            pos: 0,
            cancel: Arc::new(CancelFlag::new()),
            label: format!("probe {info_hash}/{idx}"),
        }))
    }
}

/// The player's reader ([`PlayerReader`]) driven synchronously from mpv's
/// stream thread. A read of a missing piece parks (cancellable, like
/// [`TorrentSource`]) until the piece arrives or the reader is released;
/// a released read answers at once with an error, and a reread of the same
/// offset parks again until it is released too: the shell asks for as long
/// as mpv's demuxer has not run the seek (`hole_skip::Seeks::ask_again`).
///
/// Why: measured 2026-12-18 (`measure_release_arms_on_mkv_and_mp4`:
/// production libmpv, CPU decode, generated 60 s H.264/AAC files, one 1 MiB
/// range parked mid-file, the release right after `time-pos` is set unless
/// the arm says otherwise; the test asserts what follows):
///
/// - an error for each read until the seek ran: a seek past the gap plays
///   at its target at once (MKV, MP4, also with the first release 300 ms
///   BEFORE the seek); a seek into the gap parks again (the hole is still
///   seen); a seek back inside mpv's 128 KiB stream buffer (0.5 s GOP
///   media) plays at once and then parks at the gap again. Never an end of
///   file. MKV reads the released offset three times in all before it runs
///   the seek.
/// - an error for any reread within half a second (shipped until
///   2026-12-26): the same, but a seek mpv answers from its stream buffer
///   leaves the time running, and the demuxer that reads on to the gap in it
///   ends the file.
/// - one error only: MKV's second read parks with the seek still queued
///   behind it, so a seek past the gap, or back inside the buffer, never
///   runs (MP4 seeks after one).
/// - zeros (one read's worth): plays past the gap like the error, but
///   released 300 ms before the seek the zeros reach the decoder (MKV
///   "Corrupt file detected", MP4 "Invalid NAL unit size") and the seek
///   never runs; on MKV a seek back inside the buffer never runs either.
/// - no release: a seek never runs.
struct PlayerSource {
    runtime: tokio::runtime::Handle,
    reader: PlayerReader,
    len: u64,
    cancel: Arc<CancelFlag>,
    label: String,
}

impl ByteSource for PlayerSource {
    fn size(&mut self) -> Option<u64> {
        Some(self.len)
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        assert_off_runtime("read")?;
        if self.cancel.is_cancelled() {
            return Err(format!("{}: read cancelled", self.label));
        }
        let cancel = Arc::clone(&self.cancel);
        let reader = &mut self.reader;
        let label = &self.label;
        self.runtime.block_on(async move {
            let outcome = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(format!("{label}: read cancelled")),
                r = reader.read(buf) => r.map_err(|e| format!("{label}: read failed: {e}"))?,
            };
            match outcome {
                ReadOutcome::Data(n) => Ok(n),
                ReadOutcome::Eof => Ok(0),
                // The reader stays where it is: mpv's seek repositions it.
                ReadOutcome::Released(_) => Err(format!("{label}: released for a seek, the piece under the read is missing")),
            }
        })
    }

    fn seek(&mut self, pos: u64) -> Result<u64, String> {
        assert_off_runtime("seek")?;
        if pos > self.len {
            return Err(format!("{}: seek past EOF ({pos} > {})", self.label, self.len));
        }
        let cancel = Arc::clone(&self.cancel);
        let reader = &mut self.reader;
        let label = &self.label;
        self.runtime.block_on(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err(format!("{label}: seek cancelled")),
                r = reader.seek(pos) => r.map_err(|e| format!("{label}: seek to {pos} failed: {e}")),
            }
        })
    }

    fn canceller(&self) -> Option<Arc<CancelFlag>> {
        Some(Arc::clone(&self.cancel))
    }
}

/// A librqbit `FileStream` driven synchronously from an mpv thread (the
/// colour prober's reads, [`ProbeSources`]).
///
/// Generic over the stream type so this module never has to name librqbit
/// (the desktop crate depends on the streaming server, not on librqbit).
struct TorrentSource<S> {
    runtime: tokio::runtime::Handle,
    stream: S,
    len: u64,
    pos: u64,
    cancel: Arc<CancelFlag>,
    label: String,
}

impl<S> ByteSource for TorrentSource<S>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncSeek + Send + Unpin,
{
    fn size(&mut self) -> Option<u64> {
        Some(self.len)
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        assert_off_runtime("read")?;
        if self.cancel.is_cancelled() {
            return Err(format!("{}: read cancelled", self.label));
        }
        let cancel = Arc::clone(&self.cancel);
        let stream = &mut self.stream;
        let label = &self.label;
        let n = self.runtime.block_on(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err(format!("{label}: read cancelled")),
                r = stream.read(buf) => r.map_err(|e| format!("{label}: read failed: {e}")),
            }
        })?;
        self.pos += n as u64;
        Ok(n)
    }

    fn seek(&mut self, pos: u64) -> Result<u64, String> {
        assert_off_runtime("seek")?;
        if pos > self.len {
            return Err(format!("{}: seek past EOF ({pos} > {})", self.label, self.len));
        }
        let cancel = Arc::clone(&self.cancel);
        let stream = &mut self.stream;
        let label = &self.label;
        // AsyncSeek on a FileStream only repositions (and re-prioritises the
        // swarm); it does not wait for data, so this returns promptly.
        let at = self.runtime.block_on(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err(format!("{label}: seek cancelled")),
                r = stream.seek(std::io::SeekFrom::Start(pos)) =>
                    r.map_err(|e| format!("{label}: seek to {pos} failed: {e}")),
            }
        })?;
        self.pos = at;
        Ok(at)
    }

    fn canceller(&self) -> Option<Arc<CancelFlag>> {
        Some(Arc::clone(&self.cancel))
    }
}

/// Best-effort Cues warm-up, mirroring `stream.rs::spawn_tail_prefetch`.
///
/// The HTTP path's helper is private to the streaming-server crate, so this is
/// the same logic expressed over its public API: `Engine::mark_prefetch` is the
/// shared dedup, so a title first opened over HTTP and then over `rillio://`
/// (or the reverse) still warms its tail exactly once.
fn spawn_tail_prefetch(
    runtime: &tokio::runtime::Handle,
    engine: &Engine,
    handle: &Handle,
    info_hash: &str,
    file_id: usize,
    file_len: u64,
) {
    // Small files: the tail is inside the front read's lookahead anyway.
    if file_len <= PREFETCH_TAIL_BYTES * 2 {
        return;
    }
    if !engine.mark_prefetch(info_hash, file_id) {
        return;
    }
    let handle = Arc::clone(handle);
    let info_hash = info_hash.to_owned();
    let start = file_len - PREFETCH_TAIL_BYTES;
    runtime.spawn(async move {
        let warm = async move {
            let mut fs = handle.stream(file_id).map_err(|e| format!("{e:#}"))?;
            fs.seek(std::io::SeekFrom::Start(start))
                .await
                .map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; 256 * 1024];
            let mut read: u64 = 0;
            while read < PREFETCH_TAIL_BYTES {
                let n = fs.read(&mut buf).await.map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                read += n as u64;
            }
            Ok::<u64, String>(read)
        };
        match tokio::time::timeout(PREFETCH_TIMEOUT, warm).await {
            Ok(Ok(read)) => {
                tracing::debug!("tail-prefetch {info_hash}#{file_id}: warmed {read} tail bytes")
            }
            Ok(Err(e)) => tracing::debug!("tail-prefetch {info_hash}#{file_id}: failed: {e}"),
            Err(_) => tracing::warn!(
                "tail-prefetch {info_hash}#{file_id}: timed out after {PREFETCH_TIMEOUT:?}"
            ),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rillio_streaming_server::engine::Pick;
    use crate::hole_skip::{demuxer_seeks, SeekOps, Seeks};
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;

    // -----------------------------------------------------------------------
    // url grammar
    // -----------------------------------------------------------------------

    const IH: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn format_round_trips_through_parse() {
        let url = format_url(IH, 3);
        assert_eq!(url, format!("rillio://{IH}/3"));
        assert_eq!(parse_url(&url), Ok((IH.to_owned(), 3)));
        assert_eq!(parse_url(&format_url(IH, 0)), Ok((IH.to_owned(), 0)));
        assert_eq!(
            parse_url(&format_url(IH, u32::MAX)),
            Ok((IH.to_owned(), u32::MAX))
        );
    }

    #[test]
    fn rejects_everything_malformed() {
        let cases: &[(&str, ParseError)] = &[
            ("http://127.0.0.1:11470/x/0", ParseError::Scheme),
            ("rillio:/0123456789abcdef0123456789abcdef01234567/0", ParseError::Scheme),
            ("RILLIO://0123456789abcdef0123456789abcdef01234567/0", ParseError::Scheme),
            // uppercase hex
            ("rillio://0123456789ABCDEF0123456789abcdef01234567/0", ParseError::InfoHash),
            // 39 and 41 chars
            ("rillio://0123456789abcdef0123456789abcdef0123456/0", ParseError::InfoHash),
            ("rillio://0123456789abcdef0123456789abcdef012345678/0", ParseError::InfoHash),
            // non-hex
            ("rillio://0123456789abcdefg123456789abcdef01234567/0", ParseError::InfoHash),
            // index shapes
            ("rillio://0123456789abcdef0123456789abcdef01234567/-1", ParseError::FileIndex),
            ("rillio://0123456789abcdef0123456789abcdef01234567/+1", ParseError::FileIndex),
            ("rillio://0123456789abcdef0123456789abcdef01234567/01", ParseError::FileIndex),
            ("rillio://0123456789abcdef0123456789abcdef01234567/", ParseError::FileIndex),
            ("rillio://0123456789abcdef0123456789abcdef01234567/1a", ParseError::FileIndex),
            ("rillio://0123456789abcdef0123456789abcdef01234567/4294967296", ParseError::FileIndex),
            // trailing junk
            ("rillio://0123456789abcdef0123456789abcdef01234567", ParseError::Trailing),
            ("rillio://0123456789abcdef0123456789abcdef01234567/0/x.mkv", ParseError::Trailing),
            ("rillio://0123456789abcdef0123456789abcdef01234567/0?tr=x", ParseError::Trailing),
            ("rillio://0123456789abcdef0123456789abcdef01234567/0#f", ParseError::Trailing),
        ];
        for (url, want) in cases {
            assert_eq!(parse_url(url).err().as_ref(), Some(want), "url {url:?}");
        }
    }

    // -----------------------------------------------------------------------
    // THE SPIKE: headless mpv plays and seeks through the callbacks
    // -----------------------------------------------------------------------

    /// Counters the spike asserts on: proof the bytes really came through our
    /// callbacks and not from some mpv-side shortcut.
    #[derive(Default)]
    struct Counters {
        opens: AtomicU64,
        reads: AtomicU64,
        bytes: AtomicU64,
        seeks: AtomicU64,
        sizes: AtomicU64,
        closes: AtomicU64,
    }

    /// A plain local file served through the SAME callback plumbing the torrent
    /// bridge uses. The mpv side is what the spike is proving; the FileStream
    /// bridge is proven by type-compatibility plus the live E2E later.
    struct FileSource {
        file: std::fs::File,
        len: u64,
        counters: Arc<Counters>,
    }

    impl ByteSource for FileSource {
        fn size(&mut self) -> Option<u64> {
            self.counters.sizes.fetch_add(1, Ordering::SeqCst);
            Some(self.len)
        }
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
            let n = self.file.read(buf).map_err(|e| e.to_string())?;
            self.counters.reads.fetch_add(1, Ordering::SeqCst);
            self.counters.bytes.fetch_add(n as u64, Ordering::SeqCst);
            Ok(n)
        }
        fn seek(&mut self, pos: u64) -> Result<u64, String> {
            let at = self.file.seek(SeekFrom::Start(pos)).map_err(|e| e.to_string())?;
            self.counters.seeks.fetch_add(1, Ordering::SeqCst);
            Ok(at)
        }
    }

    impl Drop for FileSource {
        fn drop(&mut self) {
            self.counters.closes.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// 16-bit stereo 44.1 kHz PCM wav of `seconds` of a 440 Hz sine. Written in
    /// pure Rust so the spike needs no media asset on the machine, and linear
    /// PCM means a time seek becomes a genuine BYTE seek through `seek_fn`.
    fn wav_bytes(seconds: u32) -> Vec<u8> {
        const RATE: u32 = 44_100;
        const CHANNELS: u16 = 2;
        const BITS: u16 = 16;
        let block_align = CHANNELS * BITS / 8;
        let frames = RATE * seconds;
        let data_len = frames * block_align as u32;

        let mut out = Vec::with_capacity(data_len as usize + 44);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&CHANNELS.to_le_bytes());
        out.extend_from_slice(&RATE.to_le_bytes());
        out.extend_from_slice(&(RATE * block_align as u32).to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&BITS.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..frames {
            let t = i as f64 / RATE as f64;
            let s = ((t * 440.0 * std::f64::consts::TAU).sin() * 12_000.0) as i16;
            out.extend_from_slice(&s.to_le_bytes());
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    fn dev_dll() -> Option<PathBuf> {
        if let Ok(p) = std::env::var("RILLIO_LIBMPV") {
            let p = PathBuf::from(p);
            if p.exists() {
                return Some(p);
            }
        }
        let p = crate::mpv::default_dll_path();
        p.exists().then_some(p)
    }

    fn prop_f64(mpv: &Mpv, name: &str) -> Option<f64> {
        mpv.get_property_string(name)?.parse().ok()
    }

    /// Poll `name` until `ok` accepts it. Returns the accepted value.
    fn wait_for(mpv: &Mpv, name: &str, timeout: Duration, ok: impl Fn(f64) -> bool) -> Option<f64> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(v) = prop_f64(mpv, name) {
                if ok(v) {
                    return Some(v);
                }
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn spike_headless_mpv_plays_and_seeks_through_stream_cb() {
        let Some(dll) = dev_dll() else {
            eprintln!("[skip] no libmpv found (set RILLIO_LIBMPV)");
            return;
        };

        // 120 s of audio: long enough that a 90 s seek lands far outside any
        // read-ahead window, so mpv MUST come back through seek_fn.
        let wav = wav_bytes(120);
        let path = std::env::temp_dir().join("rillio-stream-cb-spike.wav");
        {
            let mut f = std::fs::File::create(&path).expect("create spike wav");
            f.write_all(&wav).expect("write spike wav");
        }
        let total_len = wav.len() as u64;
        eprintln!("[spike] wav {} bytes at {}", total_len, path.display());

        let counters = Arc::new(Counters::default());
        let mpv = Mpv::load(&dll).expect("load libmpv");
        eprintln!(
            "[spike] client_api_version = {:#x}, supports_stream_cb = {}",
            mpv.client_api_version(),
            mpv.supports_stream_cb()
        );
        assert!(
            mpv.supports_stream_cb(),
            "this libmpv exports no mpv_stream_cb_add_ro; the byte plane cannot be proven with it"
        );

        {
            let counters = Arc::clone(&counters);
            let path = path.clone();
            register(&mpv, move |ih: &str, idx: u32| {
                assert_eq!(ih, IH, "the strict parser must hand back the exact infohash");
                assert_eq!(idx, 0);
                counters.opens.fetch_add(1, Ordering::SeqCst);
                let file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
                let len = file.metadata().map_err(|e| e.to_string())?.len();
                Ok(Box::new(FileSource { file, len, counters: Arc::clone(&counters) })
                    as Box<dyn ByteSource>)
            })
            .expect("register rillio:// protocol");
        }

        mpv.set_option("vo", "null").unwrap();
        mpv.set_option("ao", "null").unwrap();
        // No stream cache: force every demuxer seek down to seek_fn instead of
        // being answered out of mpv's own buffer.
        mpv.set_option("cache", "no").unwrap();
        mpv.set_option("demuxer-max-bytes", "1MiB").unwrap();
        mpv.initialize().expect("mpv_initialize");

        let url = format_url(IH, 0);
        mpv.command(&["loadfile", &url]).expect("loadfile");

        let duration = wait_for(&mpv, "duration", Duration::from_secs(15), |d| d > 1.0)
            .unwrap_or_else(|| {
                panic!(
                    "mpv never reported a duration for {url}; \
                     opens={} reads={} bytes={} idle-reason={:?} path={:?}",
                    counters.opens.load(Ordering::SeqCst),
                    counters.reads.load(Ordering::SeqCst),
                    counters.bytes.load(Ordering::SeqCst),
                    mpv.get_property_string("idle-active"),
                    mpv.get_property_string("path"),
                )
            });
        eprintln!("[spike] duration = {duration}");
        assert!(
            (duration - 120.0).abs() < 1.0,
            "duration {duration} should be ~120s, i.e. mpv demuxed OUR bytes"
        );

        let before = wait_for(&mpv, "time-pos", Duration::from_secs(15), |t| t > 0.3)
            .unwrap_or_else(|| {
                panic!(
                    "time-pos never advanced; opens={} reads={} bytes={}",
                    counters.opens.load(Ordering::SeqCst),
                    counters.reads.load(Ordering::SeqCst),
                    counters.bytes.load(Ordering::SeqCst),
                )
            });
        eprintln!("[spike] time-pos before seek = {before}");

        let reads_before_seek = counters.reads.load(Ordering::SeqCst);
        let seeks_before = counters.seeks.load(Ordering::SeqCst);
        mpv.command(&["seek", "90", "absolute"]).expect("seek");

        let after = wait_for(&mpv, "time-pos", Duration::from_secs(20), |t| t >= 89.0)
            .unwrap_or_else(|| {
                panic!(
                    "time-pos never reached 89s after an absolute seek to 90; \
                     last={:?} seeks={} reads={}",
                    mpv.get_property_string("time-pos"),
                    counters.seeks.load(Ordering::SeqCst),
                    counters.reads.load(Ordering::SeqCst),
                )
            });
        eprintln!("[spike] time-pos after seek = {after}");

        // And it keeps PLAYING from there (not just repositioned).
        let advanced = wait_for(&mpv, "time-pos", Duration::from_secs(15), |t| t > after + 0.3)
            .expect("playback did not resume after the seek");
        eprintln!("[spike] time-pos advancing after seek = {advanced}");

        let (opens, reads, bytes, seeks, sizes) = (
            counters.opens.load(Ordering::SeqCst),
            counters.reads.load(Ordering::SeqCst),
            counters.bytes.load(Ordering::SeqCst),
            counters.seeks.load(Ordering::SeqCst),
            counters.sizes.load(Ordering::SeqCst),
        );
        eprintln!(
            "[spike] callbacks: opens={opens} reads={reads} bytes={bytes} seeks={seeks} sizes={sizes}"
        );
        assert_eq!(opens, 1, "open_fn must have run exactly once");
        assert!(reads > reads_before_seek, "reads must continue after the seek");
        assert!(bytes > 0, "no bytes flowed through read_fn");
        assert!(
            seeks > seeks_before,
            "the absolute seek must have reached seek_fn (before={seeks_before}, now={seeks})"
        );
        assert!(sizes > 0, "size_fn was never consulted");
        assert!(bytes < total_len, "mpv read the whole file; the seek proved nothing");

        // mpv_terminate_destroy must run close_fn for the open stream.
        drop(mpv);
        assert_eq!(
            counters.closes.load(Ordering::SeqCst),
            1,
            "close_fn must have released the cookie exactly once"
        );
        let _ = std::fs::remove_file(&path);
    }

    /// The strict grammar is the trust boundary: a url mpv routes to us but our
    /// parser refuses must fail the load, and must never reach the factory.
    #[test]
    fn malformed_url_is_refused_before_the_factory_runs() {
        let Some(dll) = dev_dll() else {
            eprintln!("[skip] no libmpv found (set RILLIO_LIBMPV)");
            return;
        };
        let opens = Arc::new(AtomicU64::new(0));
        let mpv = Mpv::load(&dll).expect("load libmpv");
        {
            let opens = Arc::clone(&opens);
            register(&mpv, move |_ih: &str, _idx: u32| {
                opens.fetch_add(1, Ordering::SeqCst);
                Err::<Box<dyn ByteSource>, String>("must never be reached".into())
            })
            .expect("register rillio:// protocol");
        }
        mpv.set_option("vo", "null").unwrap();
        mpv.set_option("ao", "null").unwrap();
        mpv.initialize().expect("mpv_initialize");

        // A trailing path segment: legal on the HTTP route, rejected here.
        let bad = format!("rillio://{IH}/0/some-movie.mkv");
        mpv.command(&["loadfile", &bad]).expect("loadfile");

        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut end = None;
        while std::time::Instant::now() < deadline && end.is_none() {
            if let crate::mpv::MpvEvent::EndFile { reason, error, .. } = mpv.wait_event(0.5) {
                end = Some((reason, error));
            }
        }
        let (reason, error) = end.expect("mpv never reported END_FILE for the malformed url");
        eprintln!(
            "[reject] END_FILE reason={reason} error={error} ({})",
            mpv.error_string(error)
        );
        assert_ne!(error, 0, "mpv must have failed the load, not played it");
        assert_eq!(
            opens.load(Ordering::SeqCst),
            0,
            "a malformed url must be rejected by the parser, never handed to the factory"
        );
    }

    /// Registering the same scheme twice must FAIL rather than silently install
    /// a second handler (mpv documents MPV_ERROR_INVALID_PARAMETER).
    #[test]
    fn duplicate_registration_is_refused() {
        let Some(dll) = dev_dll() else {
            eprintln!("[skip] no libmpv found (set RILLIO_LIBMPV)");
            return;
        };
        let mpv = Mpv::load(&dll).expect("load libmpv");
        let factory = || {
            |_ih: &str, _idx: u32| Err::<Box<dyn ByteSource>, String>("unused".into())
        };
        register(&mpv, factory()).expect("first registration");
        let second = register(&mpv, factory());
        eprintln!("[dup] second register -> {second:?}");
        assert!(second.is_err(), "a second registration must not succeed silently");
    }

    // -----------------------------------------------------------------------
    // cancellation
    // -----------------------------------------------------------------------

    /// A stream whose reads never complete, standing in for a torrent parked on
    /// an unverified piece.
    struct NeverReady;

    impl tokio::io::AsyncRead for NeverReady {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Pending
        }
    }

    impl tokio::io::AsyncSeek for NeverReady {
        fn start_seek(
            self: std::pin::Pin<&mut Self>,
            _pos: SeekFrom,
        ) -> std::io::Result<()> {
            Ok(())
        }
        fn poll_complete(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<u64>> {
            std::task::Poll::Ready(Ok(0))
        }
    }

    /// cancel_fn arrives on ANOTHER thread while a read is parked; the parked
    /// read must return an error promptly instead of hanging mpv's demuxer.
    #[test]
    fn cancel_unblocks_a_parked_read() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("build runtime");
        let mut source = TorrentSource {
            runtime: rt.handle().clone(),
            stream: NeverReady,
            len: 1024,
            pos: 0,
            cancel: Arc::new(CancelFlag::new()),
            label: "test".into(),
        };
        let flag = source.canceller().expect("torrent sources are cancellable");

        let done = Arc::new(AtomicBool::new(false));
        let watcher = {
            let done = Arc::clone(&done);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                assert!(!done.load(Ordering::SeqCst), "read returned before the cancel");
                flag.cancel();
            })
        };

        let started = std::time::Instant::now();
        let mut buf = [0u8; 64];
        let err = source.read(&mut buf).expect_err("a cancelled read must fail");
        done.store(true, Ordering::SeqCst);
        let elapsed = started.elapsed();
        watcher.join().unwrap();
        eprintln!("[cancel] read returned after {elapsed:?} with: {err}");
        assert!(err.contains("cancelled"), "unexpected error: {err}");
        assert!(elapsed < Duration::from_secs(5), "cancel took too long: {elapsed:?}");

        // Sticky: a read issued after the cancel must not sneak through.
        let err = source.read(&mut buf).expect_err("cancel must be sticky");
        assert!(err.contains("cancelled"), "unexpected error: {err}");
    }

    // -----------------------------------------------------------------------
    // MEASUREMENT: what mpv does with a released parked read (holes.rs)
    // -----------------------------------------------------------------------

    /// How a released read of the "missing" range answers.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Answer {
        /// One read's worth of zeros; the next read parks again.
        Zeros,
        /// One read fails; the next read parks again.
        Error,
        /// As Error, and the reads after it are released too until mpv's
        /// demuxer ran the seek: the shell's own seek ([`Seeks`]).
        ErrorUntilSeek,
    }

    /// When the release happens relative to the seek.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Order {
        /// No release at all: the bug as shipped.
        Never,
        /// Right after `time-pos` is set (what the shell can do at once).
        RightAfterSeek,
        /// The release first, the seek 300 ms later (the order to avoid).
        BeforeSeek,
        /// As RightAfterSeek, to a target INSIDE the missing range.
        IntoTheHole,
        /// As RightAfterSeek, a small step BACK, to a keyframe whose bytes
        /// are still in mpv's stream buffer: a seek mpv may answer without
        /// calling the stream's seek (short-GOP media, see the test).
        WithinBuffer,
    }

    #[derive(Default)]
    struct ParkState {
        /// A release granted to the read parked now (one-shot).
        released: std::sync::Mutex<bool>,
        wake: std::sync::Condvar,
        parked_now: AtomicBool,
        parks: AtomicU64,
        zero_bytes: AtomicU64,
        error_reads: AtomicU64,
        seeks: AtomicU64,
    }

    impl ParkState {
        /// As `HoleHub::release_player_reads`: only a read parked right now
        /// is released, once. Returns whether one was.
        fn release(&self) -> bool {
            self.release_if(|| true)
        }

        /// The same, with its `held`: asked while the read is parked.
        fn release_if(&self, held: impl FnOnce() -> bool) -> bool {
            let parked = || self.parked_now.load(Ordering::SeqCst).then(|| self.parks.load(Ordering::SeqCst));
            let read = {
                let _released = self.released.lock().unwrap();
                parked()
            };
            if read.is_none() || !held() {
                return false;
            }
            let mut released = self.released.lock().unwrap();
            if parked() != read {
                return false;
            }
            *released = true;
            self.wake.notify_all();
            true
        }
    }

    /// What the shell's seek does to the player and the parked read.
    struct ArmOps<'a> {
        mpv: &'a Mpv,
        state: &'a ParkState,
    }

    impl SeekOps for ArmOps<'_> {
        fn set_time(&mut self, target: f64) -> Result<(), String> {
            self.mpv.set_property("time-pos", &format!("{target:.3}"))
        }
        fn mark(&mut self) -> Option<u64> {
            Some(0)
        }
        fn ran(&mut self) -> Option<u64> {
            demuxer_seeks(self.cache_state().as_deref())
        }
        fn release(&mut self, _mark: u64, ran: Option<u64>) -> usize {
            let state = self.state;
            usize::from(state.release_if(|| self.ran() == ran))
        }
        fn seeking(&mut self) -> Option<bool> {
            self.mpv.get_property_string("seeking").map(|v| v == "yes")
        }
        fn cache_state(&mut self) -> Option<String> {
            self.mpv.get_property_string("demuxer-cache-state")
        }
    }

    /// A local media file whose bytes `hole` behave like a missing piece:
    /// a read there parks until released; a release answers that one read
    /// per `answer`, and the next read parks again (exactly the PlayerReader
    /// contract).
    struct ParkingSource {
        file: std::fs::File,
        len: u64,
        pos: u64,
        hole: std::ops::Range<u64>,
        answer: Answer,
        state: Arc<ParkState>,
        cancel: Arc<CancelFlag>,
    }

    impl ByteSource for ParkingSource {
        fn size(&mut self) -> Option<u64> {
            Some(self.len)
        }
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
            if self.hole.contains(&self.pos) {
                let mut released = self.state.released.lock().unwrap();
                self.state.parks.fetch_add(1, Ordering::SeqCst);
                self.state.parked_now.store(true, Ordering::SeqCst);
                while !*released {
                    if self.cancel.is_cancelled() {
                        self.state.parked_now.store(false, Ordering::SeqCst);
                        return Err("cancelled".into());
                    }
                    released = self.state.wake.wait_timeout(released, Duration::from_millis(50)).unwrap().0;
                }
                // One-shot: this read is answered, the next one parks again.
                *released = false;
                self.state.parked_now.store(false, Ordering::SeqCst);
                drop(released);
                return match self.answer {
                    Answer::Zeros => {
                        let n = ((self.hole.end - self.pos) as usize).min(buf.len());
                        buf[..n].fill(0);
                        self.pos += n as u64;
                        self.file.seek(SeekFrom::Start(self.pos)).map_err(|e| e.to_string())?;
                        self.state.zero_bytes.fetch_add(n as u64, Ordering::SeqCst);
                        Ok(n)
                    }
                    Answer::Error | Answer::ErrorUntilSeek => {
                        self.state.error_reads.fetch_add(1, Ordering::SeqCst);
                        Err("released: the piece is missing".into())
                    }
                };
            }
            let room = if self.pos < self.hole.start { (self.hole.start - self.pos) as usize } else { buf.len() };
            let want = buf.len().min(room);
            let n = self.file.read(&mut buf[..want]).map_err(|e| e.to_string())?;
            self.pos += n as u64;
            Ok(n)
        }
        fn seek(&mut self, pos: u64) -> Result<u64, String> {
            self.state.seeks.fetch_add(1, Ordering::SeqCst);
            self.pos = self.file.seek(SeekFrom::Start(pos)).map_err(|e| e.to_string())?;
            Ok(self.pos)
        }
        fn canceller(&self) -> Option<Arc<CancelFlag>> {
            Some(Arc::clone(&self.cancel))
        }
    }

    #[derive(Debug, Default)]
    struct ArmResult {
        stalled_at: f64,
        target: f64,
        /// From the seek (or the release when it comes first) to playing at
        /// the target (time-pos past it by PLAYING_PROOF, which includes
        /// that much playback).
        seek_latency: Option<Duration>,
        /// Playback kept going for a second after landing.
        plays_on: bool,
        end_file: Option<(c_int, c_int)>,
        parks: u64,
        zero_bytes: u64,
        error_reads: u64,
        /// Stream seeks mpv made from the seek on (rillio:// arms).
        stream_seeks: u64,
        /// Whether a parked read was there to release when the shell did.
        released: bool,
        warn_lines: Vec<String>,
        cache_state: Option<String>,
        /// What mpv reports at named moments (see [`player_snapshot`]).
        snapshots: Vec<(&'static str, PlayerSnapshot)>,
    }

    /// The player state the hole skipper reads to tell a stall at the gap
    /// from a read parked ahead of the playhead (hole_skip::Stall), read as
    /// the skipper reads it.
    #[derive(Debug, Clone)]
    struct PlayerSnapshot {
        stall: crate::hole_skip::Stall,
        cache: Option<String>,
        cache_state: Option<String>,
    }

    fn player_snapshot(mpv: &Mpv) -> PlayerSnapshot {
        let cache_state = mpv.get_property_string("demuxer-cache-state");
        PlayerSnapshot {
            stall: crate::hole_skip::Stall::from_player(mpv, cache_state.as_deref()),
            cache: mpv.get_property_string("cache"),
            cache_state,
        }
    }

    impl PlayerSnapshot {
        /// What the skipper decides on this state.
        fn verdict(&self) -> Result<(), String> {
            self.stall.stalled_at_gap()
        }

        fn line(&self) -> String {
            let state = self.cache_state.as_deref().map(|s| {
                let v: serde_json::Value = serde_json::from_str(s).unwrap_or_default();
                format!(
                    "cache-end={} cache-duration={} fw-bytes={} underrun={} idle={} eof={} ranges={}",
                    v["cache-end"], v["cache-duration"], v["fw-bytes"], v["underrun"], v["idle"], v["eof"], v["seekable-ranges"]
                )
            });
            format!(
                "{:?} cache={:?} {} -> skipper: {:?}",
                self.stall,
                self.cache,
                state.unwrap_or_default(),
                self.verdict()
            )
        }
    }

    fn drain(mpv: &Mpv, out: &mut ArmResult) {
        loop {
            match mpv.wait_event(0.0) {
                crate::mpv::MpvEvent::Empty => return,
                crate::mpv::MpvEvent::EndFile { reason, error, .. } => out.end_file = Some((reason, error)),
                crate::mpv::MpvEvent::LogMessage { prefix, level, text } => {
                    if out.warn_lines.len() < 12 {
                        out.warn_lines.push(format!("[{level}] {prefix}: {text}"));
                    }
                }
                _ => {}
            }
        }
    }

    /// mpv waits for data (`paused-for-cache`). A clock that stands still does
    /// not say so by itself: on a busy machine it did for a second with 5 s
    /// of data held (measured 2026-12-25).
    fn out_of_data(mpv: &Mpv) -> bool {
        mpv.get_property_string("paused-for-cache").as_deref() == Some("yes")
    }

    fn poll_until(mpv: &Mpv, out: &mut ArmResult, timeout: Duration, mut ok: impl FnMut(&Mpv) -> bool) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            drain(mpv, out);
            if ok(mpv) {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn run_arm(dll: &std::path::Path, media: &std::path::Path, answer: Answer, order: Order) -> ArmResult {
        let mut out = ArmResult::default();
        let len = std::fs::metadata(media).unwrap().len();
        // One 1 MiB "piece" missing, in the middle of the file.
        let hole = len / 2..len / 2 + 1024 * 1024;
        let state = Arc::new(ParkState::default());
        let mpv = Mpv::load(dll).expect("load libmpv");
        {
            let (media, state) = (media.to_path_buf(), Arc::clone(&state));
            let hole = hole.clone();
            register(&mpv, move |_ih: &str, _idx: u32| {
                Ok(Box::new(ParkingSource {
                    file: std::fs::File::open(&media).map_err(|e| e.to_string())?,
                    len,
                    pos: 0,
                    hole: hole.clone(),
                    answer,
                    state: Arc::clone(&state),
                    cancel: Arc::new(CancelFlag::new()),
                }) as Box<dyn ByteSource>)
            })
            .expect("register");
        }
        // The shell's own options that matter here: none of the cache ones
        // are set, so mpv's defaults apply (as in the app).
        for (k, v) in [("vo", "null"), ("ao", "null"), ("hwdec", "no"), ("idle", "yes"), ("config", "no"), ("terminal", "no")] {
            mpv.set_option(k, v).unwrap();
        }
        mpv.initialize().expect("mpv_initialize");
        mpv.request_log_messages("warn").unwrap();
        mpv.command(&["loadfile", &format_url(IH, 0)]).unwrap();
        assert!(poll_until(&mpv, &mut out, Duration::from_secs(15), |m| prop_f64(m, "duration").is_some_and(|d| d > 1.0)), "no duration");
        let duration = prop_f64(&mpv, "duration").unwrap();
        let hole_time = hole.start as f64 / len as f64 * duration;
        // Refused until playback has started (as in thumbs.rs): retry.
        let start_at = format!("{}", hole_time - 6.0);
        assert!(poll_until(&mpv, &mut out, Duration::from_secs(15), |m| m.command(&["seek", &start_at, "absolute"]).is_ok()), "seek refused");
        // Playing: the clock has run a second from where the seek landed, and
        // mpv is not short of data right now (it may be, on a busy machine).
        let mut landed = None;
        let playing = poll_until(&mpv, &mut out, Duration::from_secs(15), |m| {
            let seeking = m.get_property_string("seeking").as_deref() != Some("no");
            let Some(t) = prop_f64(m, "time-pos").filter(|_| !seeking) else { return false };
            t >= *landed.get_or_insert(t) + 1.0 && !out_of_data(m)
        });
        assert!(playing, "playback never ran before the hole");
        out.snapshots.push(("playing", player_snapshot(&mpv)));
        // Play into the hole until the read parks and the clock stops.
        let mut last = (0.0, std::time::Instant::now());
        let stalled = poll_until(&mpv, &mut out, Duration::from_secs(30), |m| {
            let t = prop_f64(m, "time-pos").unwrap_or(0.0);
            if (t - last.0).abs() > 0.01 {
                last = (t, std::time::Instant::now());
            }
            state.parked_now.load(Ordering::SeqCst) && out_of_data(m) && last.1.elapsed() > Duration::from_secs(1)
        });
        assert!(stalled, "playback never stalled on the parked range");
        out.stalled_at = prop_f64(&mpv, "time-pos").unwrap_or(f64::NAN);
        out.cache_state = mpv.get_property_string("demuxer-cache-state");
        out.snapshots.push(("stalled", player_snapshot(&mpv)));
        // The viewer pauses while stalled: the skipper must leave it alone.
        mpv.set_property("pause", "yes").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        out.snapshots.push(("stalled, user paused", player_snapshot(&mpv)));
        mpv.set_property("pause", "no").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        out.snapshots.push(("stalled, unpaused", player_snapshot(&mpv)));
        // Past the hole (1 MiB at about 1.1 Mbit/s is about 7.6 s), 3 s into
        // it, or a little back: on 0.5 s GOP media the keyframe before
        // stalled_at - 0.5 is under a second before the stall, under 128 KiB
        // at this bitrate (mpv's stream buffer), and playing PLAYING_PROOF
        // from there still ends before the stall.
        out.target = match order {
            Order::IntoTheHole => hole_time + 3.0,
            Order::WithinBuffer => out.stalled_at - 0.5,
            _ => hole_time + 10.0,
        };
        let target = format!("{:.3}", out.target);

        let seeks_before = state.seeks.load(Ordering::SeqCst);
        let started = std::time::Instant::now();
        let mut seeks = Seeks::default();
        // When the shell looks at its seek next (hole_skip::PlayerSeeks).
        let mut look_at = None;
        match order {
            _ if answer == Answer::ErrorUntilSeek => {
                if order == Order::BeforeSeek {
                    out.released = state.release();
                    std::thread::sleep(Duration::from_millis(300));
                }
                out.released |= seeks.seek_with(out.target, &mut ArmOps { mpv: &mpv, state: &state }).unwrap() > 0;
                look_at = Some(std::time::Instant::now() + crate::hole_skip::ASK_ON);
            }
            Order::Never => mpv.set_property("time-pos", &target).unwrap(),
            Order::RightAfterSeek | Order::IntoTheHole | Order::WithinBuffer => {
                mpv.set_property("time-pos", &target).unwrap();
                out.released = state.release();
            }
            Order::BeforeSeek => {
                out.released = state.release();
                std::thread::sleep(Duration::from_millis(300));
                mpv.set_property("time-pos", &target).unwrap();
            }
        }
        // mpv reports `time-pos` as the target as soon as a seek is queued,
        // even one that never runs, so "landed" means PLAYING there: the
        // clock past the target by PLAYING_PROOF.
        const PLAYING_PROOF: f64 = 0.25;
        let mut at_target = playing_at(out.stalled_at, out.target, PLAYING_PROOF);
        let landed_in_time = poll_until(&mpv, &mut out, Duration::from_secs(8), |m| {
            let now = std::time::Instant::now();
            if look_at.is_some_and(|t| t <= now) {
                // The arm's one seek.
                look_at = seeks.ask_again(1, now, &mut ArmOps { mpv: m, state: &state }).map(|wait| now + wait);
            }
            at_target(prop_f64(m, "time-pos"))
        });
        if landed_in_time {
            out.seek_latency = Some(started.elapsed());
            let landed = prop_f64(&mpv, "time-pos").unwrap();
            out.plays_on = poll_until(&mpv, &mut out, Duration::from_secs(5), |m| prop_f64(m, "time-pos").is_some_and(|t| t > landed + 1.0));
        }
        // Let a re-park show (the clock stops again) before counting.
        std::thread::sleep(Duration::from_millis(500));
        drain(&mpv, &mut out);
        out.snapshots.push(("after", player_snapshot(&mpv)));
        out.parks = state.parks.load(Ordering::SeqCst);
        out.zero_bytes = state.zero_bytes.load(Ordering::SeqCst);
        out.error_reads = state.error_reads.load(Ordering::SeqCst);
        out.stream_seeks = state.seeks.load(Ordering::SeqCst) - seeks_before;
        // Unblock a still-parked read so terminate does not wait on it.
        let cancel_all = Arc::clone(&state);
        let unblock = std::thread::spawn(move || {
            for _ in 0..100 {
                cancel_all.release();
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        drop(mpv);
        unblock.join().unwrap();
        out
    }

    /// The evidence behind the release mechanism (holes.rs, shell.rs). Runs
    /// headless CPU-only mpv (`vo=null`, `ao=null`, `hwdec=no`) against
    /// generated media; needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA (a folder
    /// with hole.mkv, hole.mp4, hole-g12.mkv and hole-g12.mp4), hence
    /// ignored by default. The ffmpeg commands for every file:
    /// `hole_skip::test_media`.
    #[test]
    #[ignore = "measurement: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole.mkv/.mp4 and hole-g12.mkv/.mp4 (commands: hole_skip::test_media)"]
    fn measure_release_arms_on_mkv_and_mp4() {
        let dll = dev_dll().expect("RILLIO_LIBMPV");
        let media_dir = PathBuf::from(std::env::var("RILLIO_HOLE_MEDIA").expect("RILLIO_HOLE_MEDIA"));
        for name in ["hole.mkv", "hole.mp4", "hole-g12.mkv", "hole-g12.mp4"] {
            crate::hole_skip::test_media::path(name);
        }
        let arms = [
            ("hole", Answer::Error, Order::Never),
            ("hole", Answer::Zeros, Order::RightAfterSeek),
            ("hole", Answer::Error, Order::RightAfterSeek),
            ("hole", Answer::Zeros, Order::BeforeSeek),
            ("hole", Answer::Error, Order::BeforeSeek),
            ("hole", Answer::Zeros, Order::IntoTheHole),
            ("hole", Answer::Error, Order::IntoTheHole),
            ("hole-g12", Answer::Error, Order::WithinBuffer),
            ("hole", Answer::ErrorUntilSeek, Order::RightAfterSeek),
            ("hole", Answer::ErrorUntilSeek, Order::BeforeSeek),
            ("hole", Answer::ErrorUntilSeek, Order::IntoTheHole),
            ("hole-g12", Answer::ErrorUntilSeek, Order::WithinBuffer),
            ("hole-g12", Answer::Zeros, Order::WithinBuffer),
        ];
        for container in ["mkv", "mp4"] {
            for (stem, answer, order) in arms {
                let media = media_dir.join(format!("{stem}.{container}"));
                let r = run_arm(&dll, &media, answer, order);
                eprintln!(
                    "[arm] {stem}.{container} {answer:?} {order:?}: stalled_at={:.2} target={:.2} released={} latency={:?} plays_on={} end_file={:?} parks={} zero_bytes={} error_reads={} stream_seeks={}",
                    r.stalled_at, r.target, r.released, r.seek_latency, r.plays_on, r.end_file, r.parks, r.zero_bytes, r.error_reads, r.stream_seeks
                );
                for (when, s) in &r.snapshots {
                    eprintln!("[arm]   {when}: {}", s.line());
                }
                for line in &r.warn_lines {
                    eprintln!("[arm]   {line}");
                }
                let arm = format!("{stem}.{container} {answer:?} {order:?}");
                assert_skipper_reads_the_stall(&arm, &r.snapshots);
                assert_eq!(r.end_file, None, "{arm}: the file never ends");
                match (answer, order) {
                    (_, Order::Never) => assert_eq!(r.seek_latency, None, "{arm}: without a release a seek never runs"),
                    // PlayerSource's answer.
                    (Answer::ErrorUntilSeek, Order::RightAfterSeek | Order::BeforeSeek | Order::WithinBuffer) => {
                        assert!(r.seek_latency.is_some_and(|l| l < SEEK_PROMPT), "{arm}: the seek plays at once ({:?})", r.seek_latency);
                        assert_eq!(r.stream_seeks, 1, "{arm}: by a stream seek");
                    }
                    (Answer::ErrorUntilSeek, Order::IntoTheHole) => {
                        assert_eq!(r.seek_latency, None, "{arm}: nothing plays inside the gap");
                        assert!(r.parks >= 2, "{arm}: the read parks again, so the hole is still seen");
                    }
                    // Why it is asked for again: MKV's resync reads the
                    // released offset again before it runs the seek.
                    (Answer::Error, Order::RightAfterSeek) if container == "mkv" => {
                        assert_eq!(r.seek_latency, None, "{arm}: one failed read does not let MKV's seek through");
                    }
                    _ => {}
                }
            }
        }
    }

    /// "A seek plays at once": at its target, playing, within this long.
    const SEEK_PROMPT: Duration = Duration::from_secs(1);

    /// How close to the target `time-pos` must read to count as "at the
    /// target" (mpv reports the target as soon as the seek is queued).
    const AT_TARGET_SLACK: f64 = 0.05;

    /// A test of successive `time-pos` readings: true once the clock, stuck
    /// at `from` before the seek, has been at `target` and then played
    /// `proof` seconds past it. Ahead of `from`, any reading past the target
    /// says so. Behind it (a seek back) a reading at the target must come
    /// first, or the clock still at `from` would pass for one reached.
    fn playing_at(from: f64, target: f64, proof: f64) -> impl FnMut(Option<f64>) -> bool {
        let mut there = target > from;
        move |t| {
            let Some(t) = t else { return false };
            there |= (t - target).abs() <= AT_TARGET_SLACK;
            there && t >= target + proof
        }
    }

    #[test]
    fn a_seek_ahead_is_seen_playing_without_a_reading_at_its_target() {
        // Measured 2026-12-25 on a busy machine: the first frames after the
        // seek came and went between two polls, and a seek that played at
        // once was measured as one that never ran.
        let mut ahead = playing_at(29.2, 40.0, 0.25);
        assert!(!ahead(Some(29.2)), "still at the stall");
        assert!(!ahead(Some(40.08)));
        assert!(ahead(Some(40.3)));
        let mut back = playing_at(29.2, 28.7, 0.25);
        assert!(!back(Some(29.2)), "the stall is past the target: not reached yet");
        assert!(!back(Some(28.7)));
        assert!(back(Some(29.0)));
    }

    /// The skipper's stall test (hole_skip::Stall) on the states mpv reported:
    /// stuck at the gap is a stall, playing or paused by the viewer is not.
    fn assert_skipper_reads_the_stall(arm: &str, snapshots: &[(&'static str, PlayerSnapshot)]) {
        for (when, snapshot) in snapshots {
            let verdict = snapshot.verdict();
            match *when {
                "stalled" | "stalled, unpaused" => assert_eq!(verdict, Ok(()), "{arm}: {when}"),
                "playing" | "stalled, user paused" | "parked, playhead behind" => assert!(verdict.is_err(), "{arm}: {when}: {verdict:?}"),
                _ => {}
            }
        }
    }

    /// How a released HTTP response answers the missing range.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum HttpAnswer {
        /// Zeros to the end of the range, then the file goes on.
        Zeros,
        /// The body is cut (what a read error is on HTTP).
        Cut,
    }

    #[derive(Default)]
    struct HttpHole {
        requests: AtomicU64,
        parks: AtomicU64,
        parked_now: AtomicBool,
        zero_bytes: AtomicU64,
        cuts: AtomicU64,
    }

    /// The HTTP fallback, measured the same way: a loopback range server
    /// (like the stream route) whose bytes `hole` park until released; a
    /// response is released when the generation moved on after it started
    /// (like PlayerReader: a later request starts unreleased).
    fn run_http_arm(dll: &std::path::Path, media: &std::path::Path, answer: HttpAnswer, order: Order) -> (ArmResult, u64, u64) {
        use axum::body::Body;
        use axum::http::{header, HeaderMap, StatusCode};
        let data = Arc::new(std::fs::read(media).unwrap());
        let len = data.len() as u64;
        let hole = len / 2..len / 2 + 1024 * 1024;
        let stats = Arc::new(HttpHole::default());
        let (generation, _) = tokio::sync::watch::channel(0u64);
        let generation = Arc::new(generation);
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let listener = rt.block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0))).unwrap();
        let port = listener.local_addr().unwrap().port();
        {
            let (data, stats, generation, hole) = (Arc::clone(&data), Arc::clone(&stats), Arc::clone(&generation), hole.clone());
            let app = axum::Router::new().route(
                "/media",
                axum::routing::get(move |headers: HeaderMap| {
                    let (data, stats, generation, hole) = (Arc::clone(&data), Arc::clone(&stats), Arc::clone(&generation), hole.clone());
                    async move {
                        stats.requests.fetch_add(1, Ordering::SeqCst);
                        let start: u64 = headers
                            .get(header::RANGE)
                            .and_then(|v| v.to_str().ok())
                            .and_then(|v| v.strip_prefix("bytes="))
                            .and_then(|v| v.split('-').next())
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0);
                        let rx = generation.subscribe();
                        const CHUNK: u64 = 64 * 1024;
                        let body = futures_util::stream::unfold(start, move |pos| {
                            let (data, stats, hole) = (Arc::clone(&data), Arc::clone(&stats), hole.clone());
                            let mut rx = rx.clone();
                            async move {
                                if pos >= len {
                                    return None;
                                }
                                if hole.contains(&pos) {
                                    // One-shot, as PlayerReader: a release
                                    // answers the read parked when it came.
                                    let parked_at = *rx.borrow_and_update();
                                    stats.parks.fetch_add(1, Ordering::SeqCst);
                                    stats.parked_now.store(true, Ordering::SeqCst);
                                    while *rx.borrow_and_update() == parked_at {
                                        if rx.changed().await.is_err() {
                                            return None;
                                        }
                                    }
                                    stats.parked_now.store(false, Ordering::SeqCst);
                                    return match answer {
                                        HttpAnswer::Zeros => {
                                            let n = (hole.end - pos).min(CHUNK);
                                            stats.zero_bytes.fetch_add(n, Ordering::SeqCst);
                                            Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![0u8; n as usize])), pos + n))
                                        }
                                        HttpAnswer::Cut => {
                                            stats.cuts.fetch_add(1, Ordering::SeqCst);
                                            Some((Err(std::io::Error::other("released")), len))
                                        }
                                    };
                                }
                                let end = if pos < hole.start { hole.start.min(pos + CHUNK) } else { len.min(pos + CHUNK) };
                                Some((Ok(axum::body::Bytes::copy_from_slice(&data[pos as usize..end as usize])), end))
                            }
                        });
                        let status = if start > 0 { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK };
                        let mut response = axum::response::Response::new(Body::from_stream(body));
                        *response.status_mut() = status;
                        let h = response.headers_mut();
                        h.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                        h.insert(header::CONTENT_LENGTH, (len - start).to_string().parse().unwrap());
                        h.insert(header::CONTENT_TYPE, "application/octet-stream".parse().unwrap());
                        if start > 0 {
                            h.insert(header::CONTENT_RANGE, format!("bytes {start}-{}/{len}", len - 1).parse().unwrap());
                        }
                        response
                    }
                }),
            );
            rt.spawn(async move { axum::serve(listener, app).await.unwrap() });
        }

        let mut out = ArmResult::default();
        let mpv = Mpv::load(dll).expect("load libmpv");
        for (k, v) in [("vo", "null"), ("ao", "null"), ("hwdec", "no"), ("idle", "yes"), ("config", "no"), ("terminal", "no"), ("network-timeout", "600")] {
            mpv.set_option(k, v).unwrap();
        }
        mpv.initialize().expect("mpv_initialize");
        mpv.request_log_messages("warn").unwrap();
        mpv.command(&["loadfile", &format!("http://127.0.0.1:{port}/media")]).unwrap();
        assert!(poll_until(&mpv, &mut out, Duration::from_secs(15), |m| prop_f64(m, "duration").is_some_and(|d| d > 1.0)), "no duration");
        let duration = prop_f64(&mpv, "duration").unwrap();
        let hole_time = hole.start as f64 / len as f64 * duration;
        // Refused until playback has started (as in thumbs.rs): retry.
        let start_at = format!("{}", hole_time - 6.0);
        assert!(poll_until(&mpv, &mut out, Duration::from_secs(15), |m| m.command(&["seek", &start_at, "absolute"]).is_ok()), "seek refused");
        let mut last = (0.0, std::time::Instant::now());
        let mut ahead = None;
        let stalled = poll_until(&mpv, &mut out, Duration::from_secs(30), |m| {
            let t = prop_f64(m, "time-pos").unwrap_or(0.0);
            if (t - last.0).abs() > 0.01 {
                last = (t, std::time::Instant::now());
            }
            let parked = stats.parked_now.load(Ordering::SeqCst);
            if parked && ahead.is_none() {
                // The read parks on readahead, the playhead still behind.
                ahead = Some(player_snapshot(m));
            }
            parked && out_of_data(m) && last.1.elapsed() > Duration::from_secs(1)
        });
        assert!(stalled, "playback never stalled on the parked range");
        out.snapshots.push(("parked, playhead behind", ahead.expect("parked")));
        out.stalled_at = prop_f64(&mpv, "time-pos").unwrap_or(f64::NAN);
        out.cache_state = mpv.get_property_string("demuxer-cache-state");
        out.snapshots.push(("stalled", player_snapshot(&mpv)));
        mpv.set_property("pause", "yes").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        out.snapshots.push(("stalled, user paused", player_snapshot(&mpv)));
        mpv.set_property("pause", "no").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        out.snapshots.push(("stalled, unpaused", player_snapshot(&mpv)));
        // Back inside the range the demuxer holds, far enough that mpv has
        // more than its `cache-pause-wait` (1 s) of data ahead and resumes:
        // 0.5 s back left hole-g12.mp4 1.17 s of data (audio ending sooner)
        // and mpv stayed paused for cache (measured 2026-12-18).
        const WITHIN_BUFFER_BACK_SECS: f64 = 2.0;
        out.target = match order {
            Order::IntoTheHole => hole_time + 3.0,
            Order::WithinBuffer => out.stalled_at - WITHIN_BUFFER_BACK_SECS,
            _ => hole_time + 10.0,
        };
        let cached = crate::hole_skip::cached(out.cache_state.as_deref(), out.target);
        let target = format!("{:.3}", out.target);
        // As HoleHub::release_player_reads: only a parked read is released.
        let release = || {
            if !stats.parked_now.load(Ordering::SeqCst) {
                return false;
            }
            generation.send_modify(|g| *g += 1);
            true
        };
        let requests_before = stats.requests.load(Ordering::SeqCst);
        let started = std::time::Instant::now();
        match order {
            Order::Never => mpv.set_property("time-pos", &target).unwrap(),
            Order::RightAfterSeek | Order::IntoTheHole => {
                mpv.set_property("time-pos", &target).unwrap();
                out.released = release();
            }
            // As hole_skip::Seeks: a target the demuxer holds is not
            // released.
            Order::WithinBuffer => {
                mpv.set_property("time-pos", &target).unwrap();
                out.released = !cached && release();
            }
            Order::BeforeSeek => {
                out.released = release();
                std::thread::sleep(Duration::from_millis(300));
                mpv.set_property("time-pos", &target).unwrap();
            }
        }
        const PLAYING_PROOF: f64 = 0.25;
        let mut at_target = playing_at(out.stalled_at, out.target, PLAYING_PROOF);
        if poll_until(&mpv, &mut out, Duration::from_secs(8), |m| at_target(prop_f64(m, "time-pos"))) {
            out.seek_latency = Some(started.elapsed());
            let landed = prop_f64(&mpv, "time-pos").unwrap();
            out.plays_on = poll_until(&mpv, &mut out, Duration::from_secs(5), |m| prop_f64(m, "time-pos").is_some_and(|t| t > landed + 1.0));
        }
        std::thread::sleep(Duration::from_millis(500));
        drain(&mpv, &mut out);
        out.snapshots.push(("after", player_snapshot(&mpv)));
        out.parks = stats.parks.load(Ordering::SeqCst);
        out.zero_bytes = stats.zero_bytes.load(Ordering::SeqCst);
        out.error_reads = stats.cuts.load(Ordering::SeqCst);
        if order != Order::WithinBuffer {
            assert!(!cached, "the target was outside the demuxer cache (a stream seek)");
        }
        drop(mpv);
        drop(rt);
        (out, requests_before, stats.requests.load(Ordering::SeqCst))
    }

    #[test]
    #[ignore = "measurement: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole.mkv/.mp4 and hole-g12.mkv/.mp4 (commands: hole_skip::test_media)"]
    fn measure_http_release_arms_on_mkv_and_mp4() {
        let dll = dev_dll().expect("RILLIO_LIBMPV");
        let media_dir = PathBuf::from(std::env::var("RILLIO_HOLE_MEDIA").expect("RILLIO_HOLE_MEDIA"));
        for name in ["hole.mkv", "hole.mp4", "hole-g12.mkv", "hole-g12.mp4"] {
            crate::hole_skip::test_media::path(name);
        }
        let arms = [
            ("hole", HttpAnswer::Zeros, Order::Never),
            ("hole", HttpAnswer::Zeros, Order::RightAfterSeek),
            ("hole", HttpAnswer::Cut, Order::RightAfterSeek),
            ("hole", HttpAnswer::Zeros, Order::IntoTheHole),
            ("hole", HttpAnswer::Cut, Order::IntoTheHole),
            ("hole-g12", HttpAnswer::Zeros, Order::WithinBuffer),
        ];
        for container in ["mkv", "mp4"] {
            for (stem, answer, order) in arms {
                let media = media_dir.join(format!("{stem}.{container}"));
                let (r, before, after) = run_http_arm(&dll, &media, answer, order);
                eprintln!(
                    "[http] {stem}.{container} {answer:?} {order:?}: stalled_at={:.2} target={:.2} released={} latency={:?} plays_on={} end_file={:?} parks={} zero_bytes={} cuts={} requests {before}->{after}",
                    r.stalled_at, r.target, r.released, r.seek_latency, r.plays_on, r.end_file, r.parks, r.zero_bytes, r.error_reads
                );
                for (when, s) in &r.snapshots {
                    eprintln!("[http]   {when}: {}", s.line());
                }
                for line in &r.warn_lines {
                    eprintln!("[http]   {line}");
                }
                let arm = format!("http {stem}.{container} {answer:?} {order:?}");
                assert_skipper_reads_the_stall(&arm, &r.snapshots);
                assert_eq!(r.end_file, None, "{arm}: the file never ends");
                match (answer, order) {
                    (_, Order::Never) => assert_eq!(r.seek_latency, None, "{arm}: without a release a seek never runs"),
                    // The stream route's answer.
                    (HttpAnswer::Zeros, Order::RightAfterSeek) => {
                        assert!(r.seek_latency.is_some_and(|l| l < SEEK_PROMPT), "{arm}: the seek plays at once ({:?})", r.seek_latency);
                        assert!(r.plays_on, "{arm}: and plays on");
                    }
                    (HttpAnswer::Zeros, Order::IntoTheHole) => {
                        assert_eq!(r.seek_latency, None, "{arm}: nothing plays inside the gap");
                        assert!(r.parks >= 2, "{arm}: the new request parks again, so the hole is still seen");
                    }
                    (HttpAnswer::Zeros, Order::WithinBuffer) => {
                        assert!(!r.released, "{arm}: a target the demuxer holds is not released");
                        assert!(r.seek_latency.is_some_and(|l| l < SEEK_PROMPT), "{arm}: and plays from the cache at once ({:?})", r.seek_latency);
                    }
                    // Why zeros and not a cut body: ffmpeg reconnects at the
                    // missing offset and parks again.
                    (HttpAnswer::Cut, Order::RightAfterSeek) => {
                        assert_eq!(r.seek_latency, None, "{arm}: a cut body does not let the seek through");
                    }
                    _ => {}
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // the Engine bridge against a REAL librqbit session
    // -----------------------------------------------------------------------

    /// Minimal single-piece `.torrent` (bencode). The piece hash is bogus, so
    /// nothing ever verifies: exactly the "parked on an unverified piece" state
    /// this bridge has to survive. Keys are emitted in lexicographic order and
    /// `path` is a LIST of components, as bencode/librqbit require.
    fn make_torrent(name: &str, files: &[(&str, u64)]) -> Vec<u8> {
        let total: u64 = files.iter().map(|(_, len)| len).sum();
        let mut info = Vec::new();
        info.extend_from_slice(b"d5:filesl");
        for (fname, len) in files {
            let components: String = fname
                .split('/')
                .map(|part| format!("{}:{part}", part.len()))
                .collect();
            info.extend_from_slice(format!("d6:lengthi{len}e4:pathl{components}ee").as_bytes());
        }
        info.extend_from_slice(b"e");
        info.extend_from_slice(format!("4:name{}:{name}", name.len()).as_bytes());
        info.extend_from_slice(format!("12:piece lengthi{total}e").as_bytes());
        info.extend_from_slice(b"6:pieces20:");
        info.extend_from_slice(&[0u8; 20]);
        info.extend_from_slice(b"e");
        let mut t = Vec::new();
        t.extend_from_slice(b"d4:info");
        t.extend_from_slice(&info);
        t.extend_from_slice(b"e");
        t
    }

    /// Drives [`EngineSources`] against a live [`Engine`] from a NON-runtime
    /// thread, which is where the mpv callbacks actually run.
    ///
    /// The landmine this covers: librqbit's `ManagedTorrent::stream` builds a
    /// `BlockingSpawner` via `tokio::runtime::Handle::current()`, which PANICS
    /// outside a runtime context. It only works because `Handle::block_on`
    /// enters the runtime for us - and it also sets `allow_block_in_place`, so
    /// FileStream's `block_in_place` read does not panic off-worker either.
    #[test]
    fn engine_bridge_opens_seeks_and_cancels_a_real_file_stream() {
        const FILE_LEN: u64 = 4_000_000;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build runtime");

        let dir = std::env::temp_dir().join("rillio-stream-cb-engine");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create cache dir");

        let (engine, info_hash) = rt.block_on(async {
            let engine = Engine::new(dir.clone()).await.expect("engine");
            let blob = make_torrent("Spike.Movie.2026", &[("Spike.Movie.2026.mkv", FILE_LEN)]);
            let handle = engine.add_blob(blob, Pick::Files(vec![0])).await.expect("add_blob");
            let ih = Engine::info_hash_hex(&handle);
            (engine, ih)
        });
        eprintln!("[engine] info_hash = {info_hash}");

        // From the main thread: no runtime context, exactly like an mpv thread.
        let sources = EngineSources::new(engine, rt.handle().clone());
        let mut source = sources
            .open(&info_hash, 0)
            .expect("open the file through the engine bridge");

        assert_eq!(source.size(), Some(FILE_LEN), "size_fn must report the file length");
        assert_eq!(source.seek(1_000_000), Ok(1_000_000), "seek must reposition");
        assert_eq!(source.seek(0), Ok(0));
        eprintln!("[engine] size + seek OK against a live FileStream");

        // Nothing has verified, so the read parks. Cancel must free it.
        let flag = source.canceller().expect("torrent sources are cancellable");
        let watcher = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            flag.cancel();
        });
        let started = std::time::Instant::now();
        let mut buf = [0u8; 65536];
        let err = source.read(&mut buf).expect_err("an unverified piece must park, then cancel");
        watcher.join().unwrap();
        eprintln!("[engine] parked read cancelled after {:?}: {err}", started.elapsed());
        assert!(err.contains("cancelled"), "unexpected error: {err}");

        drop(source);
        drop(rt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Playing over the byte plane selects the played file, exactly like the
    /// HTTP stream route: a torrent must never download files nobody played.
    /// Here the pack was added with episode 1 selected and episode 2 is opened;
    /// episode 2 joins the selection, episode 3 stays out.
    #[test]
    fn engine_bridge_selects_the_played_file() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build runtime");

        let dir = std::env::temp_dir().join("rillio-stream-cb-select");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create cache dir");

        let (engine, info_hash) = rt.block_on(async {
            let engine = Engine::new(dir.clone()).await.expect("engine");
            let blob = make_torrent(
                "Some.Show.S01",
                &[("E01.mkv", 400_000), ("E02.mkv", 400_000), ("E03.mkv", 400_000)],
            );
            let handle = engine.add_blob(blob, Pick::Files(vec![0])).await.expect("add_blob");
            (engine, Engine::info_hash_hex(&handle))
        });

        let sources = EngineSources::new(engine.clone(), rt.handle().clone());
        let source = sources.open(&info_hash, 1).expect("open episode 2 through the bridge");
        // librqbit keeps the selection as a HashSet and `only_files()` lists it
        // in hash order (librqbit 8.1.1 `ManagedTorrent::update_only_files`
        // collects the set into the Vec), so `[1, 0]` is as right as `[0, 1]`:
        // compare the SET.
        let selected: Option<std::collections::BTreeSet<usize>> = engine
            .get(&info_hash)
            .expect("managed")
            .only_files()
            .map(|only| only.into_iter().collect());
        assert_eq!(
            selected,
            Some([0, 1].into()),
            "the played file joins, nothing else does"
        );

        drop(source);
        drop(rt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The no-cancel-during-open rule: mpv installs `cancel_fn` only AFTER
    /// `open_fn` returns, so an open that blocks (the engine's
    /// METADATA_TIMEOUT is 180 s) would hang stop/loadfile/terminate. An
    /// infohash ABSENT from the session must therefore error out IMMEDIATELY
    /// (the web side retries over HTTP, which waits cancellably).
    #[test]
    fn engine_bridge_bounds_open_of_an_absent_torrent() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build runtime");

        let dir = std::env::temp_dir().join("rillio-stream-cb-absent");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create cache dir");
        let engine = rt.block_on(Engine::new(dir.clone())).expect("engine");

        // From the main thread: no runtime context, exactly like an mpv thread.
        let sources = EngineSources::new(engine, rt.handle().clone());
        let started = std::time::Instant::now();
        let err = sources
            .open(IH, 0)
            .err()
            .expect("an absent torrent with unresolvable metadata must not open");
        let elapsed = started.elapsed();
        eprintln!("[absent] open failed after {elapsed:?}: {err}");
        assert!(
            elapsed < Duration::from_secs(2),
            "open of an absent torrent must fail immediately, not wait on \
             metadata; took {elapsed:?}"
        );
        assert!(err.contains("not in the session"), "unexpected error: {err}");

        drop(rt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The `block_on` deadlock guard: called from a tokio worker, every entry
    /// point must fail loud instead of parking a runtime thread forever.
    #[test]
    fn refuses_to_run_on_a_tokio_worker() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("build runtime");
        let handle = rt.handle().clone();
        let err = rt.block_on(async move {
            let mut source = TorrentSource {
                runtime: handle,
                stream: NeverReady,
                len: 1024,
                pos: 0,
                cancel: Arc::new(CancelFlag::new()),
                label: "test".into(),
            };
            let mut buf = [0u8; 8];
            source.read(&mut buf).expect_err("must refuse to block a worker")
        });
        eprintln!("[guard] {err}");
        assert!(err.contains("tokio runtime thread"), "unexpected error: {err}");
    }
}
