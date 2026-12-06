//! The prober: open a torrent file's head with a headless libmpv (no video
//! output, no audio, paused on its first frame) and read what mpv reports
//! for it: the colour kind ([`crate::colour::kind_of`]) and the file's facts
//! ([`crate::file_facts`]). Both land in the colour store as `probed`.
//!
//! Two callers, one read ([`read`]):
//! - [`stream_info`], the stream info window: the viewer's click, like Play,
//!   so no setting gates it. Its torrent stays after the read (Play from the
//!   window plays it with no second add or metadata fetch) and goes when the
//!   window closes ([`stream_info_close`]) unless the viewer played it.
//! - [`colour_probe`], the picker's automatic probe: only while the viewer
//!   turned "Check HDR before playing" on (the engine refuses it otherwise),
//!   one at a time ([`AUTO`]; a probe joins a swarm the viewer did not choose
//!   and decodes a frame on the CPU, and the picker asks one by one), and
//!   cancelled by any play ([`cancel`]): it never competes with playback. Its
//!   torrent goes when the read ends.
//!
//! Every read is time-boxed ([`PROBE_TIMEOUT`]); past it the answer is a
//! timeout, logged once, never a user error. A probe torrent is hidden from
//! the cache, never counted as played or watched (the headless open neither
//! adopts nor touches it, [`crate::stream_cb::ProbeSources`]), and removed with
//! its bytes through the engine's own removal. A torrent already in the cache
//! is never added, adopted or removed: the automatic probe leaves it alone,
//! the info window only reads it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rillio_streaming_server::colour::{ColourRecord, Evidence};
use rillio_streaming_server::engine::{ProbeAsk, ProbeStart};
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

/// The automatic probe running now, if any: its cancel flag.
static AUTO: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// The info window's read running now, if any: its torrent and cancel flag.
static INFO: Mutex<Option<(String, Arc<AtomicBool>)>> = Mutex::new(None);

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

fn files_of(engine: &Engine, info_hash: &str, file_idx: i64) -> Vec<FileEntry> {
    let Some(handle) = engine.get(info_hash) else { return vec![] };
    let played = usize::try_from(file_idx).ok().or_else(|| engine.main_file(info_hash));
    Engine::payload_files(&handle)
        .into_iter()
        .map(|(i, f)| FileEntry { name: f.name, length: f.length, played: Some(i) == played })
        .collect()
}

/// The picker's automatic probe of one torrent file (`file_idx` -1: the
/// stream that names no file).
#[tauri::command]
pub async fn colour_probe(app: tauri::AppHandle, info_hash: String, file_idx: i64) -> Result<ProbeAnswer, String> {
    let started = Instant::now();
    let key = store_key(&info_hash, file_idx)?;
    let info_hash = info_hash.to_ascii_lowercase();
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
                let answer = read(&engine, runtime, &info_hash, file_idx, ProbeAsk::Automatic, &cancelled, started, |_| {}).await;
                // The automatic probe keeps nothing.
                release(&engine, &info_hash).await;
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
#[tauri::command]
pub async fn stream_info(app: tauri::AppHandle, info_hash: String, file_idx: i64, refresh: bool) -> Result<ProbeAnswer, String> {
    let started = Instant::now();
    let key = store_key(&info_hash, file_idx)?;
    let info_hash = info_hash.to_ascii_lowercase();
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
    {
        let mut info = INFO.lock().unwrap_or_else(|e| e.into_inner());
        // One window, one read: a new ask ends the one before (its own
        // path releases its torrent).
        if let Some((_, flag)) = info.as_ref() {
            flag.store(true, Ordering::SeqCst);
        }
        *info = Some((info_hash.clone(), cancelled.clone()));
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
    let answer = runtime
        .spawn({
            let runtime = runtime.clone();
            let cancelled = cancelled.clone();
            async move {
                let mut answer = read(&engine, runtime, &info_hash, file_idx, ProbeAsk::Viewer, &cancelled, started, stage).await;
                if answer.outcome == Outcome::Probed {
                    // Kept for Play; the window's close releases it.
                    answer.files = files_of(&engine, &info_hash, file_idx);
                } else {
                    release(&engine, &info_hash).await;
                }
                answer
            }
        })
        .await
        .map_err(|e| format!("stream info: the read task died: {e}"));
    let mut info = INFO.lock().unwrap_or_else(|e| e.into_inner());
    if info.as_ref().is_some_and(|(_, flag)| Arc::ptr_eq(flag, &cancelled)) {
        *info = None;
    }
    answer
}

/// The info window closed: end its read if it still runs (that read releases
/// its own torrent once its add has finished), otherwise release the torrent
/// now. A torrent the viewer played meanwhile is theirs and stays; one that
/// was in the cache before was never a probe and stays.
#[tauri::command]
pub async fn stream_info_close(app: tauri::AppHandle, info_hash: String) -> Result<(), String> {
    let info_hash = info_hash.to_ascii_lowercase();
    {
        let info = INFO.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((running, flag)) = info.as_ref() {
            if *running == info_hash {
                flag.store(true, Ordering::SeqCst);
                return Ok(());
            }
        }
    }
    let server = server(&app)?;
    let engine = server.engine.clone();
    server
        .runtime
        .spawn(async move { release(&engine, &info_hash).await })
        .await
        .map_err(|e| format!("stream info: the release task died: {e}"))
}

/// The one read both callers share: add the torrent for the probe (or find
/// it in the cache), open its file headless, wait for mpv's report, and
/// remember what it says. Releasing is the caller's.
#[allow(clippy::too_many_arguments)]
async fn read(
    engine: &Engine,
    runtime: tokio::runtime::Handle,
    info_hash: &str,
    file_idx: i64,
    asked: ProbeAsk,
    cancelled: &Arc<AtomicBool>,
    started: Instant,
    stage: impl Fn(&str),
) -> ProbeAnswer {
    let deadline = tokio::time::Instant::from_std(started + PROBE_TIMEOUT);
    let requested = usize::try_from(file_idx).ok();
    stage("connecting");
    let mut add = tokio::spawn({
        let engine = engine.clone();
        let info_hash = info_hash.to_owned();
        async move { engine.probe_add(&info_hash, requested, asked).await }
    });
    // The add, raced against the deadline and the cancel flag.
    let added = loop {
        tokio::select! {
            joined = &mut add => break Some(joined),
            _ = tokio::time::sleep_until(deadline) => break None,
            _ = tokio::time::sleep(CANCEL_POLL) => {
                if cancelled.load(Ordering::SeqCst) { break None; }
            }
        }
    };
    let Some(joined) = added else {
        // A still-running add would put the torrent back after a release:
        // wait for it here (the answer goes now), then release.
        let outcome = if cancelled.load(Ordering::SeqCst) { Outcome::Cancelled } else { Outcome::NoPeers };
        if outcome == Outcome::NoPeers {
            tracing::info!("probe: {info_hash}/{file_idx}: no metadata within {PROBE_TIMEOUT:?}; nobody reachable shares it");
        }
        let engine = engine.clone();
        let ih = info_hash.to_owned();
        tokio::spawn(async move {
            let _ = add.await;
            release(&engine, &ih).await;
        });
        return ProbeAnswer::new(outcome, started);
    };
    let file = match joined {
        Ok(Ok(ProbeStart::Added { file, .. })) => file,
        Ok(Ok(ProbeStart::AlreadyInCache)) => match asked {
            ProbeAsk::Automatic => return ProbeAnswer::new(Outcome::InCache, started),
            // The viewer asked: read it where it is, touching nothing.
            ProbeAsk::Viewer => match requested.or_else(|| engine.main_file(info_hash)) {
                Some(file) => file,
                None => return failed(started, format!("probe: {info_hash} is in the cache without its file list")),
            },
        },
        Ok(Err(e)) => {
            let message = format!("{e:#}");
            if message.contains("metadata") {
                tracing::info!("probe: {info_hash}/{file_idx}: {message}");
                return ProbeAnswer::new(Outcome::NoPeers, started);
            }
            return failed(started, format!("probe: adding {info_hash} failed: {message}"));
        }
        Err(e) => return failed(started, format!("probe: the add task died: {e}")),
    };
    stage("reading");
    let head = tokio::task::spawn_blocking({
        let engine = engine.clone();
        let info_hash = info_hash.to_owned();
        let cancelled = cancelled.clone();
        move || read_head(engine, runtime, &info_hash, file, started + PROBE_TIMEOUT, &cancelled)
    })
    .await;
    let fetched = engine.fetched_bytes(info_hash);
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

async fn release(engine: &Engine, info_hash: &str) {
    match engine.probe_release(info_hash).await {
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
