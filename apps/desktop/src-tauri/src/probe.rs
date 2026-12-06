//! The prober: open a torrent file's head with a headless libmpv (no video
//! output, no audio, paused on its first frame) and read what mpv reports
//! for it: the colour kind ([`crate::colour::kind_of`]) and the file's facts
//! ([`crate::file_facts`]). Both land in the colour store as `probed`.
//!
//! Two callers, one read ([`read`]):
//! - [`stream_info`], the stream info window: the viewer's click, like Play,
//!   so no setting gates it. Its torrent stays after the read, PAUSED (Play
//!   from the window plays it with no second add or metadata fetch, and
//!   resumes it), and goes when the window closes ([`stream_info_close`]),
//!   whatever the read was doing. Play makes it the viewer's
//!   ([`stream_info_play`]): an ordinary download from then on, in the Cache.
//! - [`colour_probe`], the picker's automatic probe: only while the viewer
//!   turned "Check HDR before playing" on (the engine refuses it otherwise),
//!   one at a time ([`AUTO`]; a probe joins a swarm the viewer did not choose
//!   and decodes a frame on the CPU, and the picker asks one by one), and
//!   cancelled by any play ([`cancel`]): it never competes with playback. Its
//!   torrent goes when the read ends.
//!
//! Who holds a probe torrent is the engine's business
//! ([`Engine::probe_claim`]): each read claims it, every claim is released,
//! and the torrent goes with its last holder (the window and the automatic
//! probe never tear down each other's torrent). A play of it adopts it under
//! the same lock a release removes under, so a release never removes a
//! torrent being played.
//!
//! Every read is time-boxed ([`PROBE_TIMEOUT`]); past it the answer is a
//! timeout, logged once, never a user error. A probe torrent is hidden from
//! the cache, never counted as played or watched (the headless open neither
//! adopts nor touches it, [`crate::stream_cb::ProbeSources`]), lives in a
//! folder of its own, and is removed with its bytes through the engine's own
//! removal. A torrent already in the cache is never added, adopted or
//! removed: the automatic probe leaves it alone, the info window only reads it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rillio_streaming_server::colour::{ColourRecord, Evidence};
use rillio_streaming_server::engine::{ProbeAsk, ProbeClaim};
use rillio_streaming_server::Engine;
use serde::Serialize;
use tauri::Emitter;

use crate::colour::VideoParams;
use crate::file_facts::MpvReport;
use crate::mpv::{Mpv, MpvEvent};

/// How long one read may take, from the ask to mpv's first full report.
/// Measured 2026-12-04 (dev shell): Big Buck Bunny, a busy public torrent,
/// answered in 10.6 s (metadata 5.0 s, then mpv's first frame); a torrent
/// whose tracker and DHT gave no peer (archive.org's Tears of Steel, twice)
/// had no metadata at all within the limit. A swarm that cannot hand over a
/// file's head in a minute could not have played it well either, and the
/// viewer is told so plainly.
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(60);

/// How often a waiting read looks at its cancel flag: the longest a
/// cancelled read keeps going before it lets go.
const CANCEL_POLL: Duration = Duration::from_millis(100);

/// The most a probe of a torrent not in the cache may download while it
/// reads: past it the read stops (the file stays unknown) and the torrent
/// pauses. The read selects the whole file, so without this only the clock
/// bounds it (60 s on a fast swarm is gigabytes). Measured 2026-12-04 on Big
/// Buck Bunny, a busy torrent: reads that worked fetched 21 to 90 MB, so
/// this leaves room for a slow head without letting a fast swarm run on.
/// The settings copy names this number.
pub(crate) const PROBE_BYTES_MAX: u64 = 256 * 1024 * 1024;

/// The most of a stream's own trackers the IPC passes on (the engine keeps
/// fewer, see `PROBE_TRACKERS_MAX` there).
const TRACKERS_MAX: usize = 64;

/// The automatic probe running now, if any: its cancel flag.
static AUTO: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// The info window's read: its torrent, the flag that ends the read, and
/// (once the read is over and kept its torrent for Play) its claim.
struct Window {
    info_hash: String,
    cancelled: Arc<AtomicBool>,
    claim: Option<ProbeClaim>,
}

/// The one info window's read, if any. Every way out of it (the read
/// ending, the window closing, Play, a new read) goes through this lock, so
/// exactly one of them lets the claim go.
static WINDOW: Mutex<Option<Window>> = Mutex::new(None);

/// How a read ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    /// The store already had it; nothing fetched.
    Known,
    /// Read from the file now.
    Probed,
    /// Already in the cache: the automatic probe does not touch it.
    InCache,
    /// Another automatic probe is running.
    Busy,
    Cancelled,
    /// No metadata within the time box: nobody (reachable) shares it.
    NoPeers,
    /// The file opened but gave no frame within the time box.
    Timeout,
    /// The swarm delivered PROBE_BYTES_MAX for the read and mpv still had no
    /// frame: stopped. Fast, not slow; a new read would spend the same.
    Capped,
    /// mpv opened it and found no video in it.
    NotVideo,
    /// Anything else (logged with its reason).
    Failed,
}

/// One file of the torrent, for the info window.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub name: String,
    pub length: u64,
    /// The file this stream plays.
    pub played: bool,
}

/// What one read found.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeAnswer {
    pub outcome: Outcome,
    pub record: Option<ColourRecord>,
    /// The torrent's files, when the engine has its metadata.
    pub files: Vec<FileEntry>,
    /// What the swarm delivered for the read, in bytes.
    pub fetched_bytes: Option<u64>,
    /// From the ask to the answer.
    pub millis: u128,
}

impl ProbeAnswer {
    fn new(outcome: Outcome, started: Instant) -> Self {
        Self { outcome, record: None, files: vec![], fetched_bytes: None, millis: started.elapsed().as_millis() }
    }
}

/// Cancel the running AUTOMATIC probe, if any (a play started, or the viewer
/// left the title). The info window's read is the viewer's and is ended only
/// by its window.
pub(crate) fn cancel() {
    if let Some(flag) = AUTO.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        flag.store(true, Ordering::SeqCst);
    }
}

#[tauri::command]
pub fn colour_probe_cancel() {
    cancel();
}

fn server(app: &tauri::AppHandle) -> Result<Arc<crate::ServerState>, String> {
    use tauri::Manager;
    app.state::<crate::ServerHandle>()
        .get()
        .ok_or_else(|| "the streaming server is not up".to_string())
}

fn store_key(info_hash: &str, file_idx: i64) -> Result<String, String> {
    rillio_streaming_server::colour::key(info_hash, file_idx)
        .ok_or_else(|| format!("{info_hash}/{file_idx} is not a torrent file"))
}

/// The stream's own trackers as the web sends them (its sources), bounded.
/// The engine keeps only tracker urls and says what it left out.
fn bounded(trackers: Option<Vec<String>>) -> Vec<String> {
    let mut trackers = trackers.unwrap_or_default();
    if trackers.len() > TRACKERS_MAX {
        tracing::warn!("probe: the stream lists {} trackers; passing on the first {TRACKERS_MAX}", trackers.len());
        trackers.truncate(TRACKERS_MAX);
    }
    trackers
}

fn files_of(engine: &Engine, info_hash: &str, file_idx: i64) -> Vec<FileEntry> {
    let Some(handle) = engine.get(info_hash) else { return vec![] };
    let played = usize::try_from(file_idx).ok().or_else(|| engine.main_file(info_hash));
    Engine::payload_files(&handle)
        .into_iter()
        .map(|(i, f)| FileEntry { name: f.name, length: f.length, played: Some(i) == played })
        .collect()
}

/// The picker's automatic probe of one torrent file (`file_idx` -1: the
/// stream that names no file). `trackers`: the stream's own.
#[tauri::command]
pub async fn colour_probe(
    app: tauri::AppHandle,
    info_hash: String,
    file_idx: i64,
    trackers: Option<Vec<String>>,
) -> Result<ProbeAnswer, String> {
    let started = Instant::now();
    let key = store_key(&info_hash, file_idx)?;
    let info_hash = info_hash.to_ascii_lowercase();
    let trackers = bounded(trackers);
    let server = server(&app)?;
    if let Some(record) = server.engine.colour().get(&key)? {
        return Ok(ProbeAnswer { record: Some(record), ..ProbeAnswer::new(Outcome::Known, started) });
    }
    let cancelled = Arc::new(AtomicBool::new(false));
    {
        let mut active = AUTO.lock().unwrap_or_else(|e| e.into_inner());
        if active.is_some() {
            return Ok(ProbeAnswer::new(Outcome::Busy, started));
        }
        *active = Some(cancelled.clone());
    }
    let (engine, runtime) = (server.engine.clone(), server.runtime.clone());
    // The engine and the read live on the server's runtime, never the IPC
    // one: a probe's swarm work must not starve the shell's commands.
    let answer = runtime
        .spawn({
            let runtime = runtime.clone();
            async move {
                let claim = match engine.probe_claim(&info_hash, ProbeAsk::Automatic).await {
                    Ok(Some(claim)) => Held::new(&engine, &runtime, claim),
                    Ok(None) => return ProbeAnswer::new(Outcome::InCache, started),
                    Err(e) => return failed(started, format!("probe: claiming {info_hash} failed: {e:#}")),
                };
                let answer =
                    read(&engine, runtime.clone(), &info_hash, file_idx, Some(claim.claim()), &trackers, &cancelled, started, |_| {})
                        .await;
                // The automatic probe keeps nothing.
                claim.release().await;
                answer
            }
        })
        .await
        .map_err(|e| format!("colour probe: the probe task died: {e}"));
    *AUTO.lock().unwrap_or_else(|e| e.into_inner()) = None;
    answer
}

/// The stream info window: what the store knows of this torrent file, or
/// (none known, or `refresh`) what a read of it finds now. Emits
/// `stream-info-stage` (`connecting`, then `reading`) as the read goes.
/// `trackers`: the stream's own.
#[tauri::command]
pub async fn stream_info(
    app: tauri::AppHandle,
    info_hash: String,
    file_idx: i64,
    refresh: bool,
    trackers: Option<Vec<String>>,
) -> Result<ProbeAnswer, String> {
    let started = Instant::now();
    let key = store_key(&info_hash, file_idx)?;
    let info_hash = info_hash.to_ascii_lowercase();
    let trackers = bounded(trackers);
    let server = server(&app)?;
    if !refresh {
        // A read with mpv's report opens at once; one from before the report
        // was kept (facts without stats) reads the file again.
        if let Some(record) = server.engine.colour().get(&key)?.filter(|r| r.facts.as_ref().is_some_and(|f| !f.stats.is_empty())) {
            return Ok(ProbeAnswer {
                record: Some(record),
                files: files_of(&server.engine, &info_hash, file_idx),
                ..ProbeAnswer::new(Outcome::Known, started)
            });
        }
    }
    let cancelled = Arc::new(AtomicBool::new(false));
    // One window, one read: this one ends the one before. That read's claim
    // is let go only after this read claimed, so "Read again" of the same
    // file keeps its torrent (this claim takes the window's slot).
    let previous = WINDOW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(Window { info_hash: info_hash.clone(), cancelled: cancelled.clone(), claim: None });
    if let Some(previous) = &previous {
        previous.cancelled.store(true, Ordering::SeqCst);
    }
    // The viewer's read goes first: an automatic probe would only compete.
    cancel();
    let (engine, runtime) = (server.engine.clone(), server.runtime.clone());
    let stage = {
        let app = app.clone();
        let info_hash = info_hash.clone();
        move |stage: &str| {
            let payload = serde_json::json!({ "infoHash": info_hash, "fileIdx": file_idx, "stage": stage });
            if let Err(e) = app.emit("stream-info-stage", payload) {
                tracing::warn!("stream info: emitting the {stage} stage failed: {e}");
            }
        }
    };
    runtime
        .spawn({
            let runtime = runtime.clone();
            async move {
                let claimed = engine.probe_claim(&info_hash, ProbeAsk::Viewer).await;
                if let Some(claim) = previous.and_then(|p| p.claim) {
                    release(&engine, &claim).await;
                }
                let claim = match claimed {
                    Ok(claim) => claim.map(|claim| Held::new(&engine, &runtime, claim)),
                    Err(e) => {
                        let answer = failed(started, format!("stream info: claiming {info_hash} failed: {e:#}"));
                        leave_window(&cancelled);
                        return answer;
                    }
                };
                let mut answer = read(
                    &engine,
                    runtime.clone(),
                    &info_hash,
                    file_idx,
                    claim.as_ref().map(Held::claim),
                    &trackers,
                    &cancelled,
                    started,
                    stage,
                )
                .await;
                // The file list is what a capped read learned too (its
                // metadata is in hand; mpv's details come only with a frame).
                if matches!(answer.outcome, Outcome::Probed | Outcome::Capped) || claim.is_none() {
                    answer.files = files_of(&engine, &info_hash, file_idx);
                }
                if let Some(claim) = claim {
                    // Kept for Play when the read worked and the window is
                    // still this read's; let go otherwise (closed, replaced,
                    // or nothing to play).
                    let keep = answer.outcome == Outcome::Probed;
                    let unkept = {
                        let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
                        match window.as_mut() {
                            Some(w) if Arc::ptr_eq(&w.cancelled, &cancelled) && keep => {
                                w.claim = Some(claim.keep());
                                None
                            }
                            _ => Some(claim),
                        }
                    };
                    if let Some(claim) = unkept {
                        claim.release().await;
                    }
                }
                answer
            }
        })
        .await
        .map_err(|e| format!("stream info: the read task died: {e}"))
}

/// This read's window entry goes (it has nothing kept).
fn leave_window(cancelled: &Arc<AtomicBool>) {
    let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    if window.as_ref().is_some_and(|w| Arc::ptr_eq(&w.cancelled, cancelled)) {
        *window = None;
    }
}

/// The window's entry for `info_hash`, taken out, its read told to stop.
fn take_window(info_hash: &str) -> Option<Window> {
    let taken = {
        let mut window = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        if window.as_ref().is_some_and(|w| w.info_hash == info_hash) {
            window.take()
        } else {
            None
        }
    };
    if let Some(w) = &taken {
        w.cancelled.store(true, Ordering::SeqCst);
    }
    taken
}

/// The info window closed: its read stops, and its torrent goes (unless
/// played meanwhile, or in the cache before), whatever the read was doing.
/// A read still running lets go of its own claim as it ends (it finds the
/// window gone); a read already over left its claim here.
#[tauri::command]
pub async fn stream_info_close(app: tauri::AppHandle, info_hash: String) -> Result<(), String> {
    let info_hash = info_hash.to_ascii_lowercase();
    let Some(window) = take_window(&info_hash) else { return Ok(()) };
    let Some(claim) = window.claim else { return Ok(()) };
    let server = server(&app)?;
    let engine = server.engine.clone();
    server
        .runtime
        .spawn(async move { release(&engine, &claim).await })
        .await
        .map_err(|e| format!("stream info: the release task died: {e}"))
}

/// Play from the info window: the torrent is the viewer's now (an ordinary
/// download, shown in the Cache), resumed if its read paused it. Any read
/// still running stops; its claim then lets go of nothing.
#[tauri::command]
pub async fn stream_info_play(app: tauri::AppHandle, info_hash: String) -> Result<(), String> {
    let info_hash = info_hash.to_ascii_lowercase();
    if info_hash.len() != 40 || !info_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{info_hash} is not an infohash"));
    }
    let window = take_window(&info_hash);
    let server = server(&app)?;
    let engine = server.engine.clone();
    server
        .runtime
        .spawn(async move {
            let adopted = engine.adopt(&info_hash).await.map_err(|e| format!("stream info: {e:#}"));
            // Adopted: this lets go of nothing. Not adopted: the window's hold
            // still ends here (the play adds the torrent its own way).
            if let Some(claim) = window.and_then(|w| w.claim) {
                release(&engine, &claim).await;
            }
            adopted
        })
        .await
        .map_err(|e| format!("stream info: the play task died: {e}"))?
}

/// The one read both callers share: fetch the claimed torrent (or, with no
/// claim, read the cached one where it is), open its file headless, wait for
/// mpv's report, and remember what it says. Releasing the claim is the
/// caller's; telling the engine the read is over (which pauses a probe
/// torrent nobody reads any more) is done here, whatever the outcome.
#[allow(clippy::too_many_arguments)]
async fn read(
    engine: &Engine,
    runtime: tokio::runtime::Handle,
    info_hash: &str,
    file_idx: i64,
    claim: Option<&ProbeClaim>,
    trackers: &[String],
    cancelled: &Arc<AtomicBool>,
    started: Instant,
    stage: impl Fn(&str),
) -> ProbeAnswer {
    // Told on drop too: a read that panics or is dropped mid-way still ends,
    // so its torrent pauses instead of downloading on unseen.
    let reading = claim.map(|claim| ReadOpen { engine: engine.clone(), runtime: runtime.clone(), claim: Some(claim.clone()) });
    let answer = read_claimed(engine, runtime, info_hash, file_idx, claim, trackers, cancelled, started, stage).await;
    if let Some(reading) = reading {
        reading.done().await;
    }
    answer
}

/// A claim the task holding it must let go: by [`Held::release`], or by
/// [`Held::keep`] handing it on, and otherwise on drop (a panic in the task,
/// a dropped future), so a probe torrent is never left held and hidden.
struct Held {
    engine: Engine,
    runtime: tokio::runtime::Handle,
    claim: Option<ProbeClaim>,
}

impl Held {
    fn new(engine: &Engine, runtime: &tokio::runtime::Handle, claim: ProbeClaim) -> Self {
        Self { engine: engine.clone(), runtime: runtime.clone(), claim: Some(claim) }
    }

    fn claim(&self) -> &ProbeClaim {
        self.claim.as_ref().expect("a Held claim is present until it is released or kept")
    }

    async fn release(mut self) {
        if let Some(claim) = self.claim.take() {
            release(&self.engine, &claim).await;
        }
    }

    /// Handed on to whoever releases it later (the info window's close or Play).
    fn keep(mut self) -> ProbeClaim {
        self.claim.take().expect("a Held claim is present until it is released or kept")
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(claim) = self.claim.take() {
            tracing::warn!("probe: {} let go on drop (its task panicked or was dropped)", claim.info_hash());
            let engine = self.engine.clone();
            self.runtime.spawn(async move { release(&engine, &claim).await });
        }
    }
}

/// A read in progress on a claimed torrent: [`ReadOpen::done`] tells the
/// engine it is over (pausing a torrent nobody reads any more), and so does
/// a drop.
struct ReadOpen {
    engine: Engine,
    runtime: tokio::runtime::Handle,
    claim: Option<ProbeClaim>,
}

impl ReadOpen {
    async fn done(mut self) {
        if let Some(claim) = self.claim.take() {
            self.engine.probe_read_done(&claim).await;
        }
    }
}

impl Drop for ReadOpen {
    fn drop(&mut self) {
        if let Some(claim) = self.claim.take() {
            tracing::warn!("probe: {} read ended on drop (its task panicked or was dropped)", claim.info_hash());
            let engine = self.engine.clone();
            self.runtime.spawn(async move { engine.probe_read_done(&claim).await });
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn read_claimed(
    engine: &Engine,
    runtime: tokio::runtime::Handle,
    info_hash: &str,
    file_idx: i64,
    claim: Option<&ProbeClaim>,
    trackers: &[String],
    cancelled: &Arc<AtomicBool>,
    started: Instant,
    stage: impl Fn(&str),
) -> ProbeAnswer {
    let deadline = tokio::time::Instant::from_std(started + PROBE_TIMEOUT);
    let requested = usize::try_from(file_idx).ok();
    stage("connecting");
    let file = match claim {
        // In the cache (only the viewer reads it): where it is, touching nothing.
        None => match requested.or_else(|| engine.main_file(info_hash)) {
            Some(file) => file,
            None => return failed(started, format!("probe: {info_hash} is in the cache without its file list")),
        },
        Some(claim) => {
            // The add, raced against the deadline and the cancel flag.
            // Dropping it mid-way is clean: a metadata fetch adds nothing,
            // and a registration that already started finds the claim
            // released once the caller lets go.
            let fetch = engine.probe_fetch(claim, requested, trackers);
            tokio::pin!(fetch);
            let fetched = loop {
                tokio::select! {
                    fetched = &mut fetch => break Some(fetched),
                    _ = tokio::time::sleep_until(deadline) => break None,
                    _ = tokio::time::sleep(CANCEL_POLL) => {
                        if cancelled.load(Ordering::SeqCst) { break None; }
                    }
                }
            };
            match fetched {
                None => {
                    let outcome = if cancelled.load(Ordering::SeqCst) { Outcome::Cancelled } else { Outcome::NoPeers };
                    if outcome == Outcome::NoPeers {
                        tracing::info!("probe: {info_hash}/{file_idx}: no metadata within {PROBE_TIMEOUT:?}; nobody reachable shares it");
                    }
                    return ProbeAnswer::new(outcome, started);
                }
                Some(Ok((_, file))) => file,
                Some(Err(e)) => {
                    let message = format!("{e:#}");
                    if message.contains("metadata") {
                        tracing::info!("probe: {info_hash}/{file_idx}: {message}");
                        return ProbeAnswer::new(Outcome::NoPeers, started);
                    }
                    return failed(started, format!("probe: adding {info_hash} failed: {message}"));
                }
            }
        }
    };
    stage("reading");
    // A probe's download is bounded by bytes as well as by the clock
    // (PROBE_BYTES_MAX): a watcher stops the read once the swarm delivered
    // that much since it began. The read itself sees one flag: the viewer's
    // cancel or the cap.
    let stop = Arc::new(AtomicBool::new(false));
    let capped = Arc::new(AtomicBool::new(false));
    let watcher = claim.map(|_| {
        let (engine, info_hash) = (engine.clone(), info_hash.to_owned());
        let (cancelled, stop, capped) = (cancelled.clone(), stop.clone(), capped.clone());
        tokio::spawn(async move {
            let base = engine.fetched_bytes(&info_hash).unwrap_or(0);
            loop {
                if cancelled.load(Ordering::SeqCst) {
                    stop.store(true, Ordering::SeqCst);
                    return;
                }
                let fetched = engine.fetched_bytes(&info_hash).unwrap_or(base).saturating_sub(base);
                if fetched > PROBE_BYTES_MAX {
                    capped.store(true, Ordering::SeqCst);
                    stop.store(true, Ordering::SeqCst);
                    return;
                }
                tokio::time::sleep(CANCEL_POLL).await;
            }
        })
    });
    let reader_stop = if watcher.is_some() { stop.clone() } else { cancelled.clone() };
    let head = tokio::task::spawn_blocking({
        let engine = engine.clone();
        let info_hash = info_hash.to_owned();
        move || read_head(engine, runtime, &info_hash, file, started + PROBE_TIMEOUT, &reader_stop)
    })
    .await;
    if let Some(watcher) = watcher {
        watcher.abort();
    }
    let fetched = engine.fetched_bytes(info_hash);
    if capped.load(Ordering::SeqCst) && !matches!(head, Ok(Ok(Head::Read(..)))) {
        tracing::info!(
            "probe: {info_hash}/{file_idx} fetched more than {} MB without a frame; stopped, it stays unknown",
            PROBE_BYTES_MAX / (1024 * 1024)
        );
        return ProbeAnswer { fetched_bytes: fetched, ..ProbeAnswer::new(Outcome::Capped, started) };
    }
    let mut answer = match head {
        Ok(Ok(Head::Read(params, report))) => {
            let facts = crate::file_facts::facts_from(&report, crate::colour::file_len(engine, info_hash, file_idx));
            let file = (info_hash.to_owned(), file_idx);
            match crate::colour::remember(engine, &file, &params, Evidence::Probed, Some(facts)) {
                Ok(_) => {
                    // What the store holds now (a measurement's kind outranks this read's).
                    let record = rillio_streaming_server::colour::key(info_hash, file_idx)
                        .and_then(|key| engine.colour().get(&key).ok().flatten());
                    tracing::info!(
                        "probe: {info_hash}/{file_idx} read: {:?}, {} ms, {:?} bytes fetched",
                        record.as_ref().map(|r| (r.kind, r.dv_profile)),
                        started.elapsed().as_millis(),
                        fetched
                    );
                    ProbeAnswer { record, ..ProbeAnswer::new(Outcome::Probed, started) }
                }
                Err(e) => failed(started, format!("probe: {info_hash}/{file_idx}: {e}")),
            }
        }
        Ok(Ok(Head::NoVideo)) => ProbeAnswer::new(Outcome::NotVideo, started),
        Ok(Ok(Head::Cancelled)) => ProbeAnswer::new(Outcome::Cancelled, started),
        Ok(Ok(Head::TimedOut)) => {
            tracing::info!("probe: {info_hash}/{file_idx} gave no frame within {PROBE_TIMEOUT:?}; it stays unknown");
            ProbeAnswer::new(Outcome::Timeout, started)
        }
        Ok(Err(e)) => failed(started, format!("probe: reading {info_hash}/{file}: {e}")),
        Err(e) => failed(started, format!("probe: the reader died: {e}")),
    };
    answer.fetched_bytes = fetched;
    answer
}

fn failed(started: Instant, reason: String) -> ProbeAnswer {
    tracing::error!("{reason}");
    ProbeAnswer::new(Outcome::Failed, started)
}

async fn release(engine: &Engine, claim: &ProbeClaim) {
    let info_hash = claim.info_hash();
    match engine.probe_release(claim).await {
        Ok(removed) => tracing::info!("probe: {info_hash} released (removed: {removed})"),
        Err(e) => tracing::error!("probe: releasing {info_hash} failed: {e:#}; the next start removes it"),
    }
}

enum Head {
    Read(VideoParams, MpvReport),
    NoVideo,
    Cancelled,
    TimedOut,
}

/// mpv's words for a file it found no demuxer for: not a media file.
const UNRECOGNIZED_FORMAT: &str = "unrecognized file format";

/// Open the torrent's file in a headless mpv and wait for its first full
/// `video-params`. The mpv instance ends with this call.
fn read_head(
    engine: Engine,
    runtime: tokio::runtime::Handle,
    info_hash: &str,
    file: usize,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<Head, String> {
    let mpv = Mpv::load(&crate::mpv::default_dll_path())?;
    crate::stream_cb::register(&mpv, crate::stream_cb::ProbeSources::new(engine, runtime))?;
    // None of these is optional: each keeps the read from being a second
    // player (no window, no sound, no GPU, nothing cached past the frame).
    for (name, value) in [
        ("vo", "null"),
        ("ao", "null"),
        ("aid", "no"),
        ("sid", "no"),
        ("pause", "yes"),
        ("idle", "yes"),
        ("keep-open", "yes"),
        ("config", "no"),
        ("load-scripts", "no"),
        ("ytdl", "no"),
        ("osc", "no"),
        ("terminal", "no"),
        ("hwdec", "no"),
        ("cache", "no"),
    ] {
        mpv.set_option(name, value).map_err(|e| format!("probe option {name}={value}: {e}"))?;
    }
    mpv.initialize()?;
    // The player's stats properties, observed the way the player observes
    // them, so the info window's rows read what the player's panel reads.
    for name in crate::file_facts::STATS_PROPS.iter().chain(crate::file_facts::STATS_FRAME_PROPS) {
        mpv.observe_property(name)?;
    }
    let mut stats = serde_json::Map::new();
    let file = u32::try_from(file).map_err(|e| format!("file index {file}: {e}"))?;
    mpv.command(&["loadfile", &crate::stream_cb::format_url(info_hash, file)])?;
    loop {
        if cancelled.load(Ordering::SeqCst) {
            return Ok(Head::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(Head::TimedOut);
        }
        match mpv.wait_event((deadline - now).min(CANCEL_POLL).as_secs_f64()) {
            MpvEvent::EndFile { error, .. } if error < 0 => {
                let said = mpv.error_string(error);
                tracing::info!("probe: mpv could not open {info_hash}/{file}: {said}");
                if said.eq_ignore_ascii_case(UNRECOGNIZED_FORMAT) {
                    return Ok(Head::NoVideo);
                }
                return Err(format!("mpv could not open it: {said}"));
            }
            MpvEvent::Shutdown => return Err("mpv shut down".into()),
            MpvEvent::PropertyChange { name, value } => {
                stats.insert(name, value);
            }
            _ => {}
        }
        let report = MpvReport::read(&mpv, stats.clone());
        if let Some(json) = report.video_params.as_deref() {
            let profile = mpv.get_property_string("current-tracks/video/dolby-vision-profile");
            if let Some(params) = VideoParams::parse(json, profile.as_deref())? {
                // mpv has the frame; the property events saying so (and the
                // rest of the stats) may still be queued behind it. Take them
                // all before reporting, or the stats miss what mpv already knows.
                loop {
                    match mpv.wait_event(0.0) {
                        MpvEvent::PropertyChange { name, value } => {
                            stats.insert(name, value);
                        }
                        MpvEvent::Empty => break,
                        _ => {}
                    }
                }
                return Ok(Head::Read(params, MpvReport { stats, ..report }));
            }
        }
        // The file is open and lists no video: there is no frame to wait for.
        if let Some(tracks) = report.tracks() {
            if !tracks.is_empty() && crate::file_facts::facts_from(&report, None).video.is_none() {
                return Ok(Head::NoVideo);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IH: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c";

    /// Review 2, P3: a probe task that panics (or is dropped) mid-read still
    /// ends its read and lets go of its claim, so its torrent is never left
    /// held, hidden and downloading.
    #[test]
    fn a_claim_and_its_read_are_let_go_when_the_probe_task_panics() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let dir = std::env::temp_dir().join(format!("rillio-probe-guard-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let engine = Engine::new(dir.clone()).await.unwrap();
            let runtime = tokio::runtime::Handle::current();
            let claim = engine.probe_claim(IH, ProbeAsk::Viewer).await.unwrap().expect("a claim on a hash nobody has");
            assert!(engine.is_probe(IH));
            let task = tokio::spawn({
                let engine = engine.clone();
                let runtime = runtime.clone();
                async move {
                    let held = Held::new(&engine, &runtime, claim);
                    let _reading =
                        ReadOpen { engine: engine.clone(), runtime: runtime.clone(), claim: Some(held.claim().clone()) };
                    if !held.claim().info_hash().is_empty() {
                        panic!("a probe task panics mid-read");
                    }
                    held.release().await;
                }
            });
            assert!(task.await.expect_err("the task must panic").is_panic());
            for _ in 0..100 {
                if !engine.is_probe(IH) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(!engine.is_probe(IH), "the panicked task's claim was never released");
            let _ = std::fs::remove_dir_all(&dir);
        });
    }
}
