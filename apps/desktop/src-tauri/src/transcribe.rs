//! AI subtitles: a live "Generated" track recognized from the audio by
//! NeuraWeave's Qwen3-ASR-0.6B engine (`asr.rs`), locally, on the GPU, for
//! streams that ship no subtitles (or none you trust). Recognition only: the
//! lines are in the language spoken.
//!
//! Pipeline, on one worker thread per run:
//!   1. the model must be installed: the start refuses with
//!      `asr::MODEL_MISSING` until the viewer says yes, and the start that
//!      carries the yes downloads it here, with progress on the status event,
//!   2. load the engine onto the GPU (`asr::Engine`); it lives for this run
//!      only and gives its video memory back when the run ends (stop, end of
//!      file, error), so mpv keeps the card between runs,
//!   3. follow the playhead: pick the first chunk from the current position
//!      onward that is not done yet, decode it with the auto-sync shadow mpv
//!      (`autosync::decode_pcm`, 16 kHz mono), cut it into speech regions (the
//!      WebRTC voice detector's runs, joined across short pauses) and
//!      recognize each region; hand the lines to the web layer as they land.
//!
//! Qwen3-ASR gives no timestamps, so a line's timing is its region's: a region
//! is sent whole (its start is where the speech starts) and its text is split
//! at sentence ends, each line timed by its share of the characters. Chunks
//! are about 10 s, their edges snapped to the quietest moment near each 10 s
//! mark, computed the same way from either side, so no region is cut mid-word
//! by a chunk edge and each chunk can still be worked, cached and retried on
//! its own, in any order. (The segmentation and timing rules come from the
//! `ai-subtitles` branch's recognizer gate, docs/ai-subtitles there.)
//!
//! The language is the model's own: it names one per region, the first
//! `DETECT_REGIONS` regions with text vote, and the winner is then forced on
//! every later region, so a shout or a song cannot flip the track mid-film.
//!
//! Seeks are free: the worker re-reads the position every chunk, so it simply
//! continues from wherever the viewer went; already-recognized chunks are kept
//! per stream (and on disk) and re-sent when the track is re-selected.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::asr::{self, Adapter, Manifest, ModelRoot};
use crate::autosync::{BIN_MS, SAMPLE_RATE};

/// Nominal chunk length: the first lines wait for one chunk's decode and
/// recognition. Chunks are worked through in playhead order: forward from the
/// current position through everything already downloaded, then backward to
/// fill in what the viewer skipped, until the whole file is done. A chunk that
/// will not decode (torrent region not here yet) is retried later, never
/// waited on.
const CHUNK_S: f64 = 10.0;
const CHUNK_MS: i64 = (CHUNK_S * 1000.0) as i64;
/// A chunk edge snaps to the quietest moment within this much of its 10 s
/// mark: the middle of the longest pause there, or the quietest 10 ms when
/// there is none (a song). A chunk is then at most 15 s, well inside the
/// engine's 40 s per call.
const EDGE_SEARCH_MS: i64 = 2_500;
/// Audio the voice detector hears before an edge's search window, so its
/// verdicts there settle the same whichever chunk decoded them.
const VAD_LEAD_MS: i64 = 1_000;
/// Speech regions: speech across a shorter pause is one region, a shorter
/// burst is noise, and each region keeps some audio either side.
const REGION_GAP_MS: i64 = 300;
const MIN_REGION_MS: i64 = 250;
const PAD_MS: i64 = 200;
/// Where a region's text breaks into lines: after these, or a full stop
/// followed by a space. A piece shorter than `MIN_LINE_CHARS` stays with its
/// neighbour.
const SENTENCE_ENDS: &[char] = &['。', '！', '？', '!', '?', '♪'];
const MIN_LINE_CHARS: usize = 4;
/// The spoken language is the majority of the first regions with text.
const DETECT_REGIONS: usize = 5;
/// Recorded in the transcript cache: a change to how audio becomes regions
/// or lines invalidates what an older build saved.
const SEGMENTATION: u32 = 1;
/// A chunk whose decode failed (torrent region not downloaded yet) is retried
/// after this long.
const RETRY_AFTER: Duration = Duration::from_secs(5);
/// The Tauri event every status/segments update rides on.
const EVENT: &str = "subtitles-generate";
/// Readable timing (see [`readable`]): a region's lines are timed by their
/// share of its characters, so a two-word line could flash. Every line stays
/// up at least `MIN_CUE_MS` or `MS_PER_CHAR` per character (~18 chars/s, a
/// comfortable reading speed), and no line ever overlaps the next
/// (`CUE_GAP_MS` between them).
const MIN_CUE_MS: i64 = 1_200;
const MS_PER_CHAR: i64 = 55;
const CUE_GAP_MS: i64 = 80;

/// How often the transcript is written to disk while a run is in flight (it
/// is also written when the file finishes).
const SAVE_EVERY: Duration = Duration::from_secs(5);

/// One line, in video time.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
    start_ms: i64,
    end_ms: i64,
    text: String,
}

/// What the web layer receives on `subtitles-generate`.
#[derive(Serialize, Clone)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
enum Event {
    /// `state`: downloading | loading | running | done | idle | error.
    Status { url: String, state: String, detail: Option<String>, progress: Option<f64> },
    /// `language`: the ISO code of the language spoken, once known.
    Segments { url: String, language: Option<String>, segments: Vec<Segment> },
}

#[derive(Default)]
pub struct TranscribeState {
    inner: Arc<Mutex<Inner>>,
    /// Held by a worker for its whole run: a successor waits for its
    /// predecessor to give the engine (and the GPU's memory) back, so two
    /// engines are never loaded at once.
    run: Arc<Mutex<()>>,
}

#[derive(Default)]
struct Inner {
    /// The stream being transcribed; a different url resets everything below.
    url: Option<String>,
    /// Bumped by every start and stop: the worker whose generation this no
    /// longer is exits after its current region.
    generation: u64,
    /// Recognized chunks (chunk index -> its lines), per url.
    done: BTreeMap<u32, Vec<Segment>>,
    /// Chunks whose decode failed, and when to try them again.
    retry_after: BTreeMap<u32, Instant>,
    /// The spoken language (the model's name for it), locked by the vote.
    language: Option<String>,
    /// The language the model named for each region with text, until
    /// `DETECT_REGIONS` of them decide.
    votes: Vec<String>,
    /// The first chunk past the end of the file, from the player's reported
    /// duration (a short decode is NOT evidence: mpv routinely returns a
    /// little under the requested length at packet boundaries, and treating
    /// that as the end stopped whole films a minute in).
    end_chunk: Option<u32>,
    /// A worker is alive for `generation` (a second Start on the same url
    /// must not spawn a second one).
    worker_alive: bool,
    /// When the transcript was last written to disk.
    saved_at: Option<Instant>,
}

/// What a start decided.
#[derive(Debug, PartialEq, Eq)]
struct Begin {
    /// A worker must be spawned for `generation`.
    spawn: bool,
    generation: u64,
}

impl Inner {
    /// A start for the current url: a worker is spawned unless one is alive.
    fn begin(&mut self) -> Begin {
        let spawn = !self.worker_alive;
        if spawn {
            self.generation += 1;
            self.worker_alive = true;
        }
        Begin { spawn, generation: self.generation }
    }

    /// A stop: the running worker is superseded (it exits after its current
    /// region) and a later start may spawn its successor.
    fn stop(&mut self) {
        self.generation += 1;
        self.worker_alive = false;
    }

    /// The worker of `generation` has returned. True when it was still the
    /// current one (its outcome is reported); a superseded worker must not
    /// clear its successor's flag.
    fn finish(&mut self, generation: u64) -> bool {
        let current = self.generation == generation;
        if current {
            self.worker_alive = false;
        }
        current
    }

    /// Everything 0..end recognized (or skipped): the track is complete.
    fn complete(&self) -> bool {
        self.end_chunk.map_or(false, |end| (0..end).all(|c| self.done.contains_key(&c)))
    }

    /// The next chunk to work on: forward from `first`, then backward.
    fn next_chunk(&self, first: u32) -> Option<u32> {
        let now = Instant::now();
        let wanted = |c: &u32| !self.done.contains_key(c) && self.retry_after.get(c).map_or(true, |&at| at <= now);
        let end = self.end_chunk.unwrap_or(u32::MAX);
        (first..end).find(wanted).or_else(|| (0..first.min(end)).rev().find(wanted))
    }

    /// The spoken language's ISO code, what the web labels the track with.
    fn language_code(&self) -> Option<String> {
        self.language.as_deref().and_then(asr::language_code).map(str::to_owned)
    }

    /// Counts the language one region was heard in, while none is locked.
    /// After `DETECT_REGIONS` votes the most named locks (the first named on
    /// a tie).
    fn vote(&mut self, name: String) {
        if self.language.is_some() {
            return;
        }
        self.votes.push(name);
        if self.votes.len() < DETECT_REGIONS {
            return;
        }
        let count = |name: &String| self.votes.iter().filter(|v| *v == name).count();
        let mut best: Option<&String> = None;
        for vote in &self.votes {
            if best.map_or(true, |b| count(vote) > count(b)) {
                best = Some(vote);
            }
        }
        self.language = best.cloned();
        tracing::info!("transcribe: spoken language {:?} from {:?}", self.language, self.votes);
    }
}

/// Start (or resume) AI subtitles for `url`. Returns immediately; the lines
/// arrive as `subtitles-generate` events. Calling it again for the same url
/// re-sends what is already recognized and keeps the worker going.
///
/// Refuses with `asr::MODEL_MISSING:<bytes>` while the model is not
/// installed and `download` is not set (answered before any GPU is looked
/// at): the web asks the viewer, and their yes is a start with
/// `download: true`. Refuses with `asr::NO_GPU` without a GPU that can run
/// the recognizer. See [`gate`].
#[tauri::command]
pub async fn subtitles_generate_start(
    app: AppHandle,
    state: State<'_, TranscribeState>,
    url: String,
    download: Option<bool>,
) -> Result<(), String> {
    let url = crate::thumbs::resolve_shadow_url(&app, &url)?;
    crate::thumbs::validate_url(&url)?;
    static WHISPER_CLEANED: std::sync::Once = std::sync::Once::new();
    if let Ok(data) = app.path().app_data_dir() {
        WHISPER_CLEANED.call_once(|| {
            asr::remove_whisper_leftovers(&data);
        });
    }
    let manifest = Manifest::embedded();
    let root = model_root(&app, &manifest)?;
    let missing = manifest.missing(&root.path);
    let missing_bytes = (!missing.is_empty()).then(|| missing.iter().map(|f| f.bytes).sum::<u64>());
    if root.dev && !missing.is_empty() {
        let names: Vec<&str> = missing.iter().map(|f| f.path.as_str()).collect();
        tracing::warn!("transcribe: {} lacks {}", root.path.display(), names.join(", "));
    }
    let dev = root.dev;
    let adapter = tauri::async_runtime::spawn_blocking(move || gate(missing_bytes, dev, download, asr::adapters_cached))
        .await
        .map_err(|e| format!("transcribe: {e}"))??;
    let arc = state.inner.clone();
    let (begin, replay, language, complete) = {
        let mut inner = arc.lock().map_err(|_| "transcribe: poisoned")?;
        if inner.url.as_deref() != Some(url.as_str()) {
            // Everything but the worker bookkeeping belongs to the old stream.
            let (generation, worker_alive) = (inner.generation, inner.worker_alive);
            *inner = Inner { generation, worker_alive, url: Some(url.clone()), ..Inner::default() };
            // A transcript from a previous watch: the lines are on screen
            // immediately and only the missing chunks are ever recomputed.
            if let Some(cache) = load_cache(&app, &url, &manifest) {
                tracing::info!("transcribe: loaded {} cached chunks for this stream", cache.chunks.len());
                inner.done = cache.chunks;
                inner.language = cache.language;
                inner.end_chunk = cache.end_chunk;
                inner.saved_at = Some(Instant::now());
            }
        }
        let replay: Vec<Segment> = inner.done.values().flatten().cloned().collect();
        (inner.begin(), replay, inner.language_code(), inner.complete())
    };
    if !replay.is_empty() {
        emit(&app, Event::Segments { url: url.clone(), language, segments: replay });
    }
    if !begin.spawn {
        return Ok(());
    }
    if complete {
        // Nothing left to recognize for this url: report it, no worker.
        if let Ok(mut inner) = arc.lock() {
            inner.finish(begin.generation);
        }
        status(&app, &url, "done", None, None);
        return Ok(());
    }
    let run = state.run.clone();
    let job = Job { app, arc, run, generation: begin.generation, url, adapter, root, manifest };
    // A dedicated OS thread: decoding (mpv FFI), the model load and the GPU
    // work it waits on are all blocking.
    std::thread::Builder::new()
        .name("subtitles-generate".into())
        .spawn(move || worker(job))
        .map_err(|e| format!("transcribe: spawn: {e}"))?;
    Ok(())
}

/// Stop generating (the track keeps what it has). The engine is released
/// when the worker returns, after its current region.
#[tauri::command]
pub async fn subtitles_generate_stop(state: State<'_, TranscribeState>) -> Result<(), String> {
    state.inner.lock().map_err(|_| "transcribe: poisoned")?.stop();
    Ok(())
}

fn model_root(app: &AppHandle, manifest: &Manifest) -> Result<ModelRoot, String> {
    let data = app.path().app_data_dir().map_err(|e| format!("transcribe: app data dir: {e}"))?;
    Ok(asr::model_root(&data, manifest))
}

fn emit(app: &AppHandle, event: Event) {
    if let Err(e) = app.emit(EVENT, event) {
        tracing::warn!("transcribe: emit failed: {e}");
    }
}

fn status(app: &AppHandle, url: &str, state: &str, detail: Option<String>, progress: Option<f64>) {
    emit(app, Event::Status { url: url.to_owned(), state: state.into(), detail, progress });
}

fn current_generation(arc: &Arc<Mutex<Inner>>) -> u64 {
    arc.lock().map(|inner| inner.generation).unwrap_or(u64::MAX)
}

/// One run's inputs.
struct Job {
    app: AppHandle,
    arc: Arc<Mutex<Inner>>,
    run: Arc<Mutex<()>>,
    generation: u64,
    url: String,
    adapter: Adapter,
    root: ModelRoot,
    manifest: Manifest,
}

impl Job {
    fn superseded(&self) -> bool {
        current_generation(&self.arc) != self.generation
    }
}

fn worker(job: Job) {
    let mut slot = Slot::new(job.arc.clone(), job.generation);
    let result = {
        // The predecessor's engine is gone once this lock is ours.
        let _run = job.run.lock().unwrap_or_else(|p| p.into_inner());
        // A panic in the GPU stack outside the engine's own guards ends the
        // run as an error (the engine, a local of `run`, is dropped on the
        // way out), never a silently dead worker.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&job)))
            .unwrap_or_else(|_| Err("AI subtitles stopped: the graphics driver failed".into()))
    };
    let still_current = slot.finish();
    match result {
        Ok(Finish::Complete) if still_current => {
            save_cache(&job.app, &job.arc, &job.url, &job.manifest);
            status(&job.app, &job.url, "done", None, None);
        }
        Ok(_) => {}
        Err(e) => {
            tracing::warn!("transcribe: {e}");
            if still_current {
                status(&job.app, &job.url, "error", Some(e), None);
            }
        }
    }
}

/// Decides whether a run whose chunks will not decode should end (reviews 1
/// P2-2 and 2 R2-P2). Judged on played time, not on which chunk failed (the
/// worker only ever hands out chunks at or ahead of the playhead): when
/// nothing has decoded in this run, at least `DECODE_GIVE_UP` decodes have
/// failed, and the player has played more than a whole chunk window
/// (`DECODE_GIVE_UP_PLAYED_MS`) since the first failure, the player decoded
/// audio the shadow could not, so this stream's audio never will: the run
/// ends with the error and the engine gives the card back. A region that is
/// not here yet (a torrent) stalls the player too, and a paused player does
/// not move, so neither ever ends the run. Only hard failures count; a
/// timeout (audio not downloaded yet) never does ([`DecodeFailure`]).
#[derive(Default)]
struct DecodeWatch {
    decoded_any: bool,
    failures: u32,
    /// The playhead at the last failure, and the time played since the
    /// first one.
    last_playhead_ms: Option<i64>,
    played_ms: i64,
}

/// A seek is not playing: a jump forward by more than this between two
/// failures (a decode attempt takes at most about 25 s) adds no played time.
const DECODE_MAX_PLAY_STEP_MS: i64 = 30_000;

const DECODE_GIVE_UP: u32 = 3;
/// How far the player must play past the first failure: more than one
/// chunk's whole decode window (14.5 s), so the stretch the shadow could
/// not decode has certainly been decoded by the player.
const DECODE_GIVE_UP_PLAYED_MS: i64 = CHUNK_MS + EDGE_SEARCH_MS + VAD_LEAD_MS + DECODE_SLACK_MS;

impl DecodeWatch {
    /// A decode failed, with the playhead at `playhead_ms`. True when the
    /// run should end.
    fn failed(&mut self, playhead_ms: i64) -> bool {
        if self.decoded_any {
            return false;
        }
        self.failures += 1;
        if let Some(last) = self.last_playhead_ms {
            let step = playhead_ms - last;
            if step > 0 && step <= DECODE_MAX_PLAY_STEP_MS {
                self.played_ms += step;
            }
        }
        self.last_playhead_ms = Some(playhead_ms);
        self.failures >= DECODE_GIVE_UP && self.played_ms > DECODE_GIVE_UP_PLAYED_MS
    }

    fn decoded(&mut self) {
        self.decoded_any = true;
    }
}

/// Why a decode failed (review 3 R3-P3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DecodeFailure {
    /// mpv neither finished nor failed in time: the audio is not downloaded
    /// yet. On a torrent only just faster than playback the player plays on
    /// while the shadow times out, so this never counts toward the give-up.
    Timeout,
    /// mpv reported an error, or no valid WAV came back.
    Hard,
}

impl DecodeFailure {
    fn of(error: &str) -> Self {
        if error == crate::autosync::DECODE_TIMED_OUT {
            DecodeFailure::Timeout
        } else {
            DecodeFailure::Hard
        }
    }
}

/// A chunk failed to decode with the playhead at `playhead_ms`: it waits
/// `RETRY_AFTER` before `next_chunk` hands it out again. True when the run
/// should end instead ([`DecodeWatch`]).
fn decode_failed(inner: &mut Inner, watch: &mut DecodeWatch, chunk: u32, kind: DecodeFailure, playhead_ms: i64) -> bool {
    if kind == DecodeFailure::Hard && watch.failed(playhead_ms) {
        return true;
    }
    inner.retry_after.insert(chunk, Instant::now() + RETRY_AFTER);
    false
}

/// A worker's hold on its stream's slot (`Inner::worker_alive`). Freed by
/// [`Slot::finish`], or on drop when the worker dies some other way (a panic
/// anywhere): without it a dead worker left the slot taken, and every later
/// start spawned nothing (review 1 P3-1).
struct Slot {
    arc: Arc<Mutex<Inner>>,
    generation: u64,
    finished: bool,
}

impl Slot {
    fn new(arc: Arc<Mutex<Inner>>, generation: u64) -> Self {
        Self { arc, generation, finished: false }
    }

    /// Frees the slot. True when this worker was still the current one.
    fn finish(&mut self) -> bool {
        self.finished = true;
        self.arc.lock().unwrap_or_else(|p| p.into_inner()).finish(self.generation)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if !self.finished {
            self.finish();
        }
    }
}

/// What a start needs before any work: the model, or the viewer's yes to
/// download it, then a GPU that can run it. A missing model without the yes
/// is answered first, before the graphics drivers are touched (`list` is not
/// called), so an automatic start on a machine that never opted in loads no
/// Vulkan layers (review 1 P3-2). `missing_bytes`: what the model still
/// lacks, `None` when installed.
fn gate(missing_bytes: Option<u64>, dev: bool, download: Option<bool>, list: impl FnOnce() -> Vec<Adapter>) -> Result<Adapter, String> {
    if let Some(bytes) = missing_bytes {
        if dev {
            return Err(format!("{} lacks model files at the manifest's sizes", asr::MODELS_DIR_ENV));
        }
        if download != Some(true) {
            return Err(format!("{}:{bytes}", asr::MODEL_MISSING));
        }
    }
    asr::pick_adapter(&list())
}

/// Why a worker returned.
enum Finish {
    /// Every chunk of the file is done.
    Complete,
    /// Superseded by a later start/stop.
    Superseded,
}

/// Dev folders whose hashes were checked in this process.
static VERIFIED_DEV: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn run(job: &Job) -> Result<Finish, String> {
    let started = Instant::now();
    let (app, url) = (&job.app, job.url.as_str());
    if job.superseded() {
        return Ok(Finish::Superseded);
    }
    if !job.manifest.missing(&job.root.path).is_empty() {
        if !install(job)? {
            return Ok(Finish::Superseded);
        }
    }
    status(app, url, "loading", None, None);
    if job.root.dev {
        let mut verified = VERIFIED_DEV.lock().unwrap_or_else(|p| p.into_inner());
        if !verified.contains(&job.root.path) {
            let t = Instant::now();
            asr::verify(&job.manifest, &job.root.path)?;
            tracing::info!("transcribe: {} verified in {} ms", job.root.path.display(), t.elapsed().as_millis());
            verified.push(job.root.path.clone());
        }
    }
    let t = Instant::now();
    let mut engine = asr::Engine::load(&job.adapter, &job.root.path)?;
    tracing::info!("transcribe: engine on {} loaded in {} ms", engine.device, t.elapsed().as_millis());
    status(app, url, "running", None, None);

    let mut stats = Stats { started: Some(started), ..Stats::default() };
    loop {
        if job.superseded() {
            return Ok(Finish::Superseded);
        }
        let position = crate::shell::player_time_pos(app).unwrap_or(0.0);
        let first = (position / CHUNK_S) as u32;
        let duration_chunks = crate::shell::player_duration(app).map(|d| (d / CHUNK_S).ceil() as u32);
        let (chunk, complete) = {
            let mut inner = job.arc.lock().map_err(|_| "transcribe: poisoned")?;
            if let Some(end) = duration_chunks {
                inner.end_chunk = Some(end);
            }
            (inner.next_chunk(first), inner.complete())
        };
        if complete {
            return Ok(Finish::Complete);
        }
        let Some(chunk) = chunk else {
            // Everything reachable is done or waiting on a retry.
            std::thread::sleep(Duration::from_millis(1000));
            continue;
        };
        if !transcribe_chunk(job, &mut engine, chunk, &mut stats)? {
            return Ok(Finish::Superseded);
        }
        // Persist periodically, so a crash (or just closing the app) costs at
        // most a few seconds of work.
        let due = {
            let mut inner = job.arc.lock().map_err(|_| "transcribe: poisoned")?;
            let due = inner.saved_at.map_or(true, |at| at.elapsed() >= SAVE_EVERY);
            if due {
                inner.saved_at = Some(Instant::now());
            }
            due
        };
        if due {
            save_cache(app, &job.arc, url, &job.manifest);
        }
    }
}

/// Downloads the model (the viewer said yes: the start carried `download`),
/// with progress on the status event. False when the run was stopped first:
/// the pieces fetched so far stay for the next yes to resume from.
fn install(job: &Job) -> Result<bool, String> {
    let (app, url) = (&job.app, job.url.as_str());
    status(app, url, "downloading", None, Some(0.0));
    let t = Instant::now();
    let fetch = asr::install(&job.manifest, &job.root.path, asr::MODEL_BASE_URL, |done, total| {
        status(app, url, "downloading", None, Some(done as f64 / total.max(1) as f64));
    });
    let stopped = async {
        while !job.superseded() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    let finished = tauri::async_runtime::block_on(async {
        tokio::select! {
            result = fetch => Some(result),
            () = stopped => None,
        }
    });
    match finished {
        Some(result) => {
            result?;
            tracing::info!("transcribe: model installed in {} s", t.elapsed().as_secs());
            Ok(true)
        }
        None => {
            tracing::info!("transcribe: model download stopped; it resumes on the next yes");
            Ok(false)
        }
    }
}

/// What the log says about a run: when it started, when the first lines went
/// out, and audio recognized against the time it took (the real-time factor).
#[derive(Default)]
struct Stats {
    started: Option<Instant>,
    first_lines: bool,
    audio_s: f64,
    busy_s: f64,
    decodes: DecodeWatch,
}

/// Decode one chunk with the audio around its edges, cut it into speech
/// regions, recognize each and show its lines. False when the run was
/// superseded meanwhile (nothing of the chunk is kept).
fn transcribe_chunk(job: &Job, engine: &mut asr::Engine, chunk: u32, stats: &mut Stats) -> Result<bool, String> {
    let (app, arc, url) = (&job.app, &job.arc, job.url.as_str());
    let window = ChunkWindow::of(chunk);
    let samples = match crate::autosync::decode_pcm(url, window.from_ms as f64 / 1000.0, (window.to_ms - window.from_ms) as f64 / 1000.0) {
        Ok(samples) => {
            stats.decodes.decoded();
            samples
        }
        Err(e) => {
            // Typically a torrent region that is not downloaded yet; the
            // player itself will stall there too, so waiting is right. But
            // failures while the player plays on mean this stream's audio
            // never decodes (DecodeWatch).
            tracing::debug!("transcribe: chunk {chunk} decode: {e}");
            let playhead_ms = crate::shell::player_time_pos(app).map_or(0, |s| (s * 1000.0) as i64);
            let give_up = match arc.lock() {
                Ok(mut inner) => decode_failed(&mut inner, &mut stats.decodes, chunk, DecodeFailure::of(&e), playhead_ms),
                Err(_) => return Err("transcribe: poisoned".into()),
            };
            if give_up {
                return Err(format!("The audio of this video could not be decoded: {e}"));
            }
            std::thread::sleep(Duration::from_millis(500));
            return Ok(true);
        }
    };
    let audio_end_ms = window.from_ms + samples_to_ms(samples.len());
    if audio_end_ms <= window.nominal_ms {
        // The file ends before this chunk begins. Only this bounds the run
        // when the duration is unknown - a merely SHORT decode is normal at
        // packet boundaries, which is what `DECODE_SLACK_MS` absorbs.
        if let Ok(mut inner) = arc.lock() {
            inner.end_chunk = Some(inner.end_chunk.map_or(chunk, |e| e.min(chunk)));
            inner.done.insert(chunk, Vec::new());
        }
        return Ok(true);
    }
    // An edge whose search window runs past the audio is the end of the file,
    // for this chunk and its neighbour alike.
    let start_ms = if chunk == 0 { 0 } else { edge_ms(&samples, window.from_ms, window.nominal_ms)?.unwrap_or(audio_end_ms) };
    let end_ms = edge_ms(&samples, window.from_ms, window.nominal_ms + CHUNK_MS)?.unwrap_or(audio_end_ms);
    let span = &samples[ms_to_samples(start_ms - window.from_ms).min(samples.len())..ms_to_samples(end_ms - window.from_ms).min(samples.len())];
    let speech = crate::autosync::speech_bins(span)?;
    let regions = regions(&speech);

    let t0 = Instant::now();
    let mut lines = Vec::new();
    let mut voiced_s = 0.0;
    for &(first_bin, end_bin) in &regions {
        if job.superseded() {
            return Ok(false);
        }
        let language = arc.lock().map_err(|_| "transcribe: poisoned")?.language.clone();
        let region = &span[ms_to_samples(bin_ms(first_bin))..ms_to_samples(bin_ms(end_bin)).min(span.len())];
        let audio: Vec<f32> = region.iter().map(|&s| s as f32 / 32768.0).collect();
        voiced_s += audio.len() as f64 / SAMPLE_RATE as f64;
        let heard = engine.recognize(&audio, language.as_deref())?;
        if let (None, Some(name)) = (&language, heard.language) {
            if !heard.text.trim().is_empty() {
                arc.lock().map_err(|_| "transcribe: poisoned")?.vote(name);
            }
        }
        lines.extend(lines_of(&heard.text, start_ms + bin_ms(first_bin), start_ms + bin_ms(end_bin)));
    }
    let segments = readable(lines);
    let took = t0.elapsed().as_secs_f64();
    stats.audio_s += voiced_s;
    stats.busy_s += took;
    tracing::info!(
        "transcribe: chunk {chunk} ({:.1}s from {:.1}s, {} regions, {voiced_s:.1}s voiced) -> {} lines in {} ms; run RTF {:.3} over {:.0}s of speech",
        (end_ms - start_ms) as f64 / 1000.0,
        start_ms as f64 / 1000.0,
        regions.len(),
        segments.len(),
        (took * 1000.0) as u64,
        stats.busy_s / stats.audio_s.max(1e-9),
        stats.audio_s,
    );
    if job.superseded() {
        return Ok(false);
    }
    let language = {
        let mut inner = arc.lock().map_err(|_| "transcribe: poisoned")?;
        inner.done.insert(chunk, segments.clone());
        inner.language_code()
    };
    if !segments.is_empty() {
        if !stats.first_lines {
            stats.first_lines = true;
            if let Some(started) = stats.started {
                tracing::info!("transcribe: first lines {} ms after the start", started.elapsed().as_millis());
            }
        }
        emit(app, Event::Segments { url: url.to_owned(), language, segments });
    }
    Ok(true)
}

/// Where a stream's transcript lives. The key is derived from the url's
/// identity, not its address: the streaming server binds a different port
/// each run, so `http://127.0.0.1:<port>/<infohash>/<idx>` must map to the
/// same file every time.
fn cache_path(app: &AppHandle, url: &str, extension: &str) -> Option<PathBuf> {
    let dir = app.path().app_data_dir().ok()?.join("generated-subtitles");
    Some(dir.join(format!("{}.{extension}", cache_key(url))))
}

fn cache_key(url: &str) -> String {
    let lower = url.trim().to_ascii_lowercase();
    // Everything after the authority for a local server url; the whole url
    // otherwise (a remote host is part of the identity).
    let identity = lower
        .strip_prefix("http://127.0.0.1:")
        .or_else(|| lower.strip_prefix("http://localhost:"))
        .and_then(|rest| rest.split_once('/').map(|(_, path)| path))
        .unwrap_or(&lower);
    // FNV-1a 64: stable across releases (unlike DefaultHasher), which is the
    // whole point of a cache key written to disk.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in identity.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The on-disk transcript. `chunk_s`, `model` and `segmentation` are
/// recorded so a change to any invalidates it rather than mixing
/// incompatible timings (a whisper transcript from an older release has
/// another model and no segmentation: never current).
#[derive(Serialize, Deserialize)]
struct Cache {
    chunk_s: f64,
    model: String,
    #[serde(default)]
    segmentation: u32,
    language: Option<String>,
    end_chunk: Option<u32>,
    chunks: BTreeMap<u32, Vec<Segment>>,
}

fn load_cache(app: &AppHandle, url: &str, manifest: &Manifest) -> Option<Cache> {
    let path = cache_path(app, url, "json")?;
    let bytes = std::fs::read(&path).ok()?;
    let cache: Cache = serde_json::from_slice(&bytes).ok()?;
    if cache.chunk_s != CHUNK_S || cache.model != manifest.id() || cache.segmentation != SEGMENTATION {
        tracing::debug!("transcribe: ignoring {} (different chunking, model or segmentation)", path.display());
        return None;
    }
    Some(cache)
}

/// Write the transcript: a JSON sidecar (what a later run resumes from) and
/// the VTT next to it (what a person can take elsewhere). Both atomic.
fn save_cache(app: &AppHandle, arc: &Arc<Mutex<Inner>>, url: &str, manifest: &Manifest) {
    let (Some(json_path), Some(vtt_path)) = (cache_path(app, url, "json"), cache_path(app, url, "vtt")) else {
        return;
    };
    let cache = {
        let Ok(inner) = arc.lock() else { return };
        Cache {
            chunk_s: CHUNK_S,
            model: manifest.id(),
            segmentation: SEGMENTATION,
            language: inner.language.clone(),
            end_chunk: inner.end_chunk,
            chunks: inner.done.clone(),
        }
    };
    if let Some(dir) = json_path.parent() {
        if let Err(e) = std::fs::create_dir_all(dir) {
            tracing::warn!("transcribe: creating {}: {e}", dir.display());
            return;
        }
    }
    let write = |path: &PathBuf, bytes: &[u8]| -> std::io::Result<()> {
        let temp = path.with_extension("tmp");
        std::fs::write(&temp, bytes)?;
        std::fs::rename(&temp, path)
    };
    match serde_json::to_vec(&cache) {
        Ok(bytes) => {
            if let Err(e) = write(&json_path, &bytes) {
                tracing::warn!("transcribe: writing {}: {e}", json_path.display());
            }
        }
        Err(e) => tracing::warn!("transcribe: serializing the transcript: {e}"),
    }
    let vtt = to_vtt(cache.chunks.values().flatten());
    if let Err(e) = write(&vtt_path, vtt.as_bytes()) {
        tracing::warn!("transcribe: writing {}: {e}", vtt_path.display());
    }
}

/// The transcript as one WebVTT document (same shape the web layer builds
/// from the live batches, so the saved file matches what was on screen).
fn to_vtt<'a>(segments: impl Iterator<Item = &'a Segment>) -> String {
    let stamp = |ms: i64| {
        let ms = ms.max(0);
        format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, (ms % 3_600_000) / 60_000, (ms % 60_000) / 1000, ms % 1000)
    };
    let mut sorted: Vec<&Segment> = segments.collect();
    sorted.sort_by_key(|s| s.start_ms);
    let mut out = String::from("WEBVTT\n\n");
    for (i, segment) in sorted.iter().enumerate() {
        let mut end = segment.end_ms.max(segment.start_ms + 300);
        if let Some(next) = sorted.get(i + 1) {
            end = end.min(next.start_ms - CUE_GAP_MS).max(segment.start_ms + 300);
        }
        out.push_str(&format!("{} --> {}\n{}\n\n", stamp(segment.start_ms), stamp(end), segment.text));
    }
    out
}

/// What a chunk decodes, in video ms: from the voice detector's lead-in
/// before its first edge's search window to past the end of its last one
/// (the slack covers the short decodes mpv returns at packet boundaries, so
/// only the real end of the file truncates a window).
#[derive(Debug, PartialEq, Eq)]
struct ChunkWindow {
    nominal_ms: i64,
    from_ms: i64,
    to_ms: i64,
}

const DECODE_SLACK_MS: i64 = 1_000;

impl ChunkWindow {
    fn of(chunk: u32) -> Self {
        let nominal_ms = chunk as i64 * CHUNK_MS;
        let from_ms = if chunk == 0 { 0 } else { nominal_ms - EDGE_SEARCH_MS - VAD_LEAD_MS };
        Self { nominal_ms, from_ms, to_ms: nominal_ms + CHUNK_MS + EDGE_SEARCH_MS + DECODE_SLACK_MS }
    }
}

fn ms_to_samples(ms: i64) -> usize {
    (ms.max(0) * SAMPLE_RATE as i64 / 1000) as usize
}

fn samples_to_ms(samples: usize) -> i64 {
    samples as i64 * 1000 / SAMPLE_RATE as i64
}

fn bin_ms(bin: usize) -> i64 {
    bin as i64 * BIN_MS
}

/// Loudness per 10 ms bin (RMS), on the voice detector's grid.
fn bin_energy(samples: &[i16]) -> Vec<f32> {
    samples
        .chunks_exact(ms_to_samples(BIN_MS))
        .map(|bin| (bin.iter().map(|&s| (s as f32).powi(2)).sum::<f32>() / bin.len() as f32).sqrt())
        .collect()
}

/// The quietest bin of `lo..hi`: the middle of its longest pause, or its
/// quietest bin when it has no pause. Ties go to the one nearest the middle
/// of the range (the nominal mark).
fn quietest(speech: &[bool], energy: &[f32], lo: usize, hi: usize) -> usize {
    let hi = hi.min(speech.len()).min(energy.len());
    let middle = (lo + hi) / 2;
    let nearer = |a: usize, b: usize| a.abs_diff(middle) < b.abs_diff(middle);
    let mut best: Option<(usize, usize)> = None; // (length, middle bin)
    let mut i = lo;
    while i < hi {
        if speech[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i < hi && !speech[i] {
            i += 1;
        }
        let candidate = (i - start, (start + i) / 2);
        if best.map_or(true, |b| candidate.0 > b.0 || (candidate.0 == b.0 && nearer(candidate.1, b.1))) {
            best = Some(candidate);
        }
    }
    if let Some((_, bin)) = best {
        return bin;
    }
    (lo..hi)
        .reduce(|b, c| if energy[c] < energy[b] || (energy[c] == energy[b] && nearer(c, b)) { c } else { b })
        .unwrap_or(middle)
}

/// Where the chunk edge nearest `mark_ms` falls, in video ms: the quietest
/// moment within `EDGE_SEARCH_MS` of it, judged on exactly the audio from
/// `VAD_LEAD_MS` before the search window to its end, so either chunk it
/// borders computes the same edge. `samples` start at `from_ms`. `None` when
/// the window runs past the audio (the file ends there).
fn edge_ms(samples: &[i16], from_ms: i64, mark_ms: i64) -> Result<Option<i64>, String> {
    let window_ms = mark_ms - EDGE_SEARCH_MS - VAD_LEAD_MS;
    let (lo, hi) = (ms_to_samples(window_ms - from_ms), ms_to_samples(mark_ms + EDGE_SEARCH_MS - from_ms));
    if hi > samples.len() {
        return Ok(None);
    }
    let window = &samples[lo..hi];
    let speech = crate::autosync::speech_bins(window)?;
    let lead = (VAD_LEAD_MS / BIN_MS) as usize;
    Ok(Some(window_ms + bin_ms(quietest(&speech, &bin_energy(window), lead, speech.len()))))
}

/// Speech regions over 10 ms speech flags, as bin ranges (end exclusive):
/// runs of speech joined across pauses shorter than `REGION_GAP_MS`, those
/// shorter than `MIN_REGION_MS` dropped, each padded by `PAD_MS` within the
/// span.
fn regions(speech: &[bool]) -> Vec<(usize, usize)> {
    let (gap, min, pad) = ((REGION_GAP_MS / BIN_MS) as usize, (MIN_REGION_MS / BIN_MS) as usize, (PAD_MS / BIN_MS) as usize);
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < speech.len() {
        if !speech[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i < speech.len() && speech[i] {
            i += 1;
        }
        match runs.last_mut() {
            Some(last) if start - last.1 < gap => last.1 = i,
            _ => runs.push((start, i)),
        }
    }
    runs.into_iter()
        .filter(|(start, end)| end - start >= min)
        .map(|(start, end)| (start.saturating_sub(pad), (end + pad).min(speech.len())))
        .collect()
}

/// Two pieces of text as one: a space between them unless both sides are
/// scripts written without one ("ああ。" + "うん。").
fn join_text(into: &mut String, next: &str) {
    let spaced = into.chars().last().is_some_and(|c| c.is_ascii()) || next.chars().next().is_some_and(|c| c.is_ascii());
    if spaced && !into.is_empty() {
        into.push(' ');
    }
    into.push_str(next);
}

/// A region's text as lines at sentence ends, timed across the region by
/// their share of its characters. Pieces too short to stand alone stay with
/// a neighbour; non-speech pieces are dropped.
fn lines_of(text: &str, start_ms: i64, end_ms: i64) -> Vec<Segment> {
    let chars: Vec<char> = text.chars().collect();
    let mut pieces = Vec::new();
    let mut current = String::new();
    for (i, &ch) in chars.iter().enumerate() {
        current.push(ch);
        let full_stop = ch == '.' && chars.get(i + 1).is_some_and(|c| c.is_whitespace());
        if SENTENCE_ENDS.contains(&ch) || full_stop {
            pieces.push(std::mem::take(&mut current));
        }
    }
    pieces.push(current);
    // A short piece joins the line before it; at the start, where there is
    // none, pieces gather until they make a line ("Mr." waits for "Smith").
    let mut merged: Vec<String> = Vec::new();
    let mut carry = String::new();
    for piece in pieces.iter().filter_map(|p| clean_text(p)) {
        match merged.last_mut() {
            Some(last) if piece.chars().count() < MIN_LINE_CHARS => join_text(last, &piece),
            _ => {
                join_text(&mut carry, &piece);
                if carry.chars().count() >= MIN_LINE_CHARS {
                    merged.push(std::mem::take(&mut carry));
                }
            }
        }
    }
    if !carry.is_empty() {
        merged.push(carry);
    }
    let total = merged.iter().map(|l| l.chars().count()).sum::<usize>().max(1) as i64;
    let mut at = start_ms;
    let mut chars_before = 0;
    merged
        .into_iter()
        .map(|text| {
            chars_before += text.chars().count() as i64;
            let end = start_ms + (end_ms - start_ms) * chars_before / total;
            let line = Segment { start_ms: at, end_ms: end, text };
            at = end;
            line
        })
        .collect()
}

/// Timing a person can read (constants above): hold each line for its
/// reading time, never overlap the next. Lines are never merged: a merge
/// shows the later line's words before they are said.
fn readable(mut out: Vec<Segment>) -> Vec<Segment> {
    for i in 0..out.len() {
        let chars = out[i].text.chars().count() as i64;
        let held = out[i].start_ms + MIN_CUE_MS.max(chars * MS_PER_CHAR);
        let mut end = out[i].end_ms.max(held);
        if let Some(next_start) = out.get(i + 1).map(|n| n.start_ms) {
            end = end.min(next_start - CUE_GAP_MS);
        }
        out[i].end_ms = end.max(out[i].start_ms + 300);
    }
    out
}

/// Non-speech markers ("[Music]", "(applause)") and text without a letter or
/// digit in it ("♪ ♪", "。", "...") are not lines; everything else is
/// trimmed. Grunts ("ああ") are letters: they stay.
fn clean_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let bracketed = (trimmed.starts_with('[') && trimmed.ends_with(']')) || (trimmed.starts_with('(') && trimmed.ends_with(')'));
    if bracketed || !trimmed.chars().any(char::is_alphanumeric) {
        return None;
    }
    Some(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(start_ms: i64, end_ms: i64, text: &str) -> Segment {
        Segment { start_ms, end_ms, text: text.into() }
    }

    /// Start spawns one worker; a second start while it lives spawns none;
    /// a stop supersedes it and lets the next start spawn its successor; the
    /// superseded worker returning late does not clear the successor's flag.
    #[test]
    fn start_stop_lifecycle() {
        let mut inner = Inner::default();
        let first = inner.begin();
        assert_eq!(first, Begin { spawn: true, generation: 1 });
        assert_eq!(inner.begin(), Begin { spawn: false, generation: 1 }, "one worker per stream");
        inner.stop();
        assert!(!inner.worker_alive);
        assert_ne!(inner.generation, first.generation, "the running worker sees it is superseded");
        let second = inner.begin();
        assert!(second.spawn && second.generation > first.generation);
        // The old worker returns after its region: not current, flag kept.
        assert!(!inner.finish(first.generation));
        assert!(inner.worker_alive, "the successor is still running");
        assert_eq!(inner.begin(), Begin { spawn: false, generation: second.generation });
        // The successor returns: current, slot free.
        assert!(inner.finish(second.generation));
        assert!(!inner.worker_alive);
        assert!(inner.begin().spawn);
    }

    /// Review 1 P2-2: a stream whose audio never decodes ends the run (so the
    /// engine and its video memory go back) once chunks the player has
    /// already played fail three times in a row; chunks ahead of the
    /// playhead (a torrent region not here yet) never end it, and neither
    /// does anything once one chunk has decoded.
    /// The worker's loop with a decode that always fails: each step reads the
    /// playhead (`playhead_ms(step)`), asks `next_chunk` for work the way
    /// `run` does, and reports the failure the way `transcribe_chunk` does.
    /// `decoded_once`: one chunk decoded before the failures began. Every
    /// decode fails hard. Returns the step the run gave up at, if it did.
    fn drive_undecodable(steps: u32, playhead_ms: impl Fn(u32) -> i64, decoded_once: bool) -> Option<u32> {
        drive_failing(steps, playhead_ms, decoded_once, DecodeFailure::Hard)
    }

    /// [`drive_undecodable`] with every decode failing as `kind`.
    fn drive_failing(steps: u32, playhead_ms: impl Fn(u32) -> i64, decoded_once: bool, kind: DecodeFailure) -> Option<u32> {
        let mut inner = Inner { end_chunk: Some(60), ..Inner::default() };
        let mut watch = DecodeWatch::default();
        if decoded_once {
            watch.decoded();
        }
        for step in 0..steps {
            let playhead = playhead_ms(step);
            let first = (playhead / CHUNK_MS) as u32;
            if let Some(chunk) = inner.next_chunk(first) {
                if decode_failed(&mut inner, &mut watch, chunk, kind, playhead) {
                    return Some(step);
                }
            }
        }
        None
    }

    /// Review 2 R2-P2, through the scheduler: audio that never decodes while
    /// the player plays on (one second per step) ends the run once the
    /// player has played more than a chunk window past the first failure.
    #[test]
    fn undecodable_audio_ends_the_run_while_the_player_plays_on() {
        let gave_up = drive_undecodable(120, |step| step as i64 * 1000, false);
        let step = gave_up.expect("the run ends");
        assert!(step as i64 * 1000 > DECODE_GIVE_UP_PLAYED_MS, "not before a window has played: step {step}");
        assert!(step <= 20, "soon after it: step {step}");
    }

    /// Review 2 R2-P2: a paused or stalled player (a torrent region not here
    /// yet stalls the player too) never ends the run, and neither does a
    /// stream that has decoded once.
    #[test]
    fn a_frozen_playhead_or_a_stream_that_decoded_keeps_waiting() {
        assert_eq!(drive_undecodable(500, |_| 42_000, false), None, "frozen playhead");
        let seek_then_stall = |step: u32| if step < 10 { 0 } else { 600_000 };
        assert_eq!(drive_undecodable(500, seek_then_stall, false), None, "a seek is not playing");
        assert_eq!(drive_undecodable(120, |step| step as i64 * 1000, true), None, "decoded once");
    }

    /// Review 3 R3-P3: on a torrent that downloads only just faster than
    /// playback the shadow decode times out while the player plays on. Only
    /// timeouts, however long the player plays, never end the run; the
    /// timeout text is the one `decode_pcm` returns.
    #[test]
    fn decode_timeouts_while_the_player_plays_on_never_end_the_run() {
        assert_eq!(DecodeFailure::of(crate::autosync::DECODE_TIMED_OUT), DecodeFailure::Timeout);
        assert_eq!(DecodeFailure::of("autosync: decode failed: unrecognized file format"), DecodeFailure::Hard);
        assert_eq!(DecodeFailure::of("autosync: not a WAV (0 bytes)"), DecodeFailure::Hard);
        let playing = |step: u32| step as i64 * 1000;
        assert_eq!(drive_failing(600, playing, false, DecodeFailure::Timeout), None, "timeouts only");
    }

    /// Review 1 P3-1: a worker that dies by a panic still frees its slot, so
    /// the next start spawns a new one.
    #[test]
    fn a_panicking_worker_frees_its_slot() {
        let arc = Arc::new(Mutex::new(Inner::default()));
        let begin = arc.lock().unwrap().begin();
        let worker_arc = arc.clone();
        let joined = std::thread::spawn(move || {
            let _slot = Slot::new(worker_arc, begin.generation);
            panic!("the graphics driver went away");
        })
        .join();
        assert!(joined.is_err());
        let mut inner = arc.lock().unwrap_or_else(|p| p.into_inner());
        assert!(!inner.worker_alive);
        assert!(inner.begin().spawn);
    }

    /// Review 1 P3-2: without the viewer's yes, a missing model is answered
    /// before any graphics adapter is enumerated (automatic starts included).
    #[test]
    fn a_missing_model_is_answered_before_the_gpu_is_touched() {
        let enumerate = || -> Vec<Adapter> { panic!("enumerated the adapters") };
        assert_eq!(gate(Some(853), false, None, enumerate), Err(format!("{}:853", asr::MODEL_MISSING)));
        assert_eq!(gate(Some(853), false, Some(false), enumerate), Err(format!("{}:853", asr::MODEL_MISSING)));
        let discrete = Adapter { api: "vulkan".into(), kind: "discrete".into(), name: "card".into() };
        let list = || vec![discrete.clone()];
        assert_eq!(gate(Some(853), false, Some(true), list), Ok(discrete.clone()), "the yes downloads, on a card that can run it");
        assert_eq!(gate(None, false, None, list), Ok(discrete.clone()));
        assert_eq!(gate(None, false, None, Vec::new), Err(asr::NO_GPU.to_string()));
        assert!(gate(Some(1), true, Some(true), enumerate).unwrap_err().contains(asr::MODELS_DIR_ENV), "a dev folder never downloads");
    }

    /// The spoken language locks to the majority of the first regions, then
    /// stays, and is labelled by its ISO code.
    #[test]
    fn the_language_is_voted_then_locked() {
        let mut inner = Inner::default();
        for name in ["English", "German", "English", "English"] {
            inner.vote(name.into());
            assert_eq!(inner.language, None);
        }
        inner.vote("German".into());
        assert_eq!(inner.language.as_deref(), Some("English"));
        assert_eq!(inner.language_code().as_deref(), Some("en"));
        inner.vote("German".into());
        assert_eq!(inner.language.as_deref(), Some("English"), "locked");
    }

    #[test]
    fn chunks_go_forward_from_the_playhead_then_back() {
        let mut inner = Inner { end_chunk: Some(5), ..Inner::default() };
        inner.done.insert(2, Vec::new());
        assert_eq!(inner.next_chunk(2), Some(3));
        inner.done.insert(3, Vec::new());
        inner.done.insert(4, Vec::new());
        assert_eq!(inner.next_chunk(2), Some(1));
        inner.retry_after.insert(1, Instant::now() + Duration::from_secs(60));
        assert_eq!(inner.next_chunk(2), Some(0), "a chunk waiting on a retry is passed over");
        inner.done.insert(0, Vec::new());
        inner.done.insert(1, Vec::new());
        assert!(inner.complete());
    }

    /// A 300 ms "Yes." does not flash and does not merge: every line keeps
    /// its own start, a short line is held for the minimum, a long one for
    /// its reading time, and nothing runs into the next line.
    #[test]
    fn timing_is_readable() {
        let out = readable(vec![
            seg(1000, 1300, "Yes."),
            seg(1500, 2600, "We should leave after lunch."),
            seg(9000, 9800, "The last train back leaves at a quarter past nine, so do not dawdle."),
            seg(20000, 20400, "Fine."),
        ]);
        let reading = |s: &Segment| s.start_ms + MIN_CUE_MS.max(s.text.chars().count() as i64 * MS_PER_CHAR);
        assert_eq!(out.iter().map(|s| s.start_ms).collect::<Vec<_>>(), vec![1000, 1500, 9000, 20000], "{out:?}");
        assert_eq!(out[0].end_ms, 1500 - CUE_GAP_MS);
        assert_eq!(out[1].end_ms, reading(&out[1]));
        assert!(out[1].end_ms > 2600 && out[1].end_ms < out[2].start_ms);
        assert_eq!(out[2].end_ms, reading(&out[2]));
        assert_eq!(out[3].end_ms, 20000 + MIN_CUE_MS);
        let out = readable(vec![seg(0, 100, "One."), seg(120, 2000, "Two.")]);
        assert_eq!(out[0].end_ms, 300);
    }

    /// A region's text splits at sentence ends, timed by character share.
    #[test]
    fn a_region_becomes_lines_timed_by_their_share() {
        let lines = lines_of("Hello there. How are you today? Ok.", 1_000, 4_500);
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["Hello there.", "How are you today? Ok."]);
        assert_eq!(lines[0].start_ms, 1_000);
        assert_eq!(lines[1].start_ms, lines[0].end_ms);
        assert_eq!(lines[1].end_ms, 4_500);
        assert!(lines_of("[Music]", 0, 1000).is_empty());
    }

    /// The streaming server binds a different port every run, so the same
    /// file must hash the same across runs; different files must not collide.
    #[test]
    fn cache_key_follows_the_file_not_the_port() {
        let ih = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(cache_key(&format!("http://127.0.0.1:11470/{ih}/0")), cache_key(&format!("http://127.0.0.1:49312/{ih}/0")));
        assert_ne!(cache_key(&format!("http://127.0.0.1:11470/{ih}/0")), cache_key(&format!("http://127.0.0.1:11470/{ih}/1")));
        assert_ne!(cache_key("https://a.example/x.mkv"), cache_key("https://b.example/x.mkv"));
        assert_eq!(cache_key("https://a.example/x.mkv"), cache_key("  HTTPS://A.EXAMPLE/x.mkv  "));
        assert_eq!(cache_key("https://a.example/x.mkv").len(), 16);
    }

    /// The saved file is the same document the viewer saw: sorted, no
    /// overlaps, hh:mm:ss.mmm stamps.
    #[test]
    fn saved_vtt_is_well_formed() {
        let segments = vec![seg(3_600_000, 3_602_000, "An hour in."), seg(1_000, 9_000, "Held far too long."), seg(5_000, 6_000, "Next.")];
        let vtt = to_vtt(segments.iter());
        assert!(vtt.starts_with("WEBVTT\n\n"), "{vtt}");
        let lines: Vec<&str> = vtt.lines().collect();
        assert_eq!(lines[2], "00:00:01.000 --> 00:00:04.920");
        assert_eq!(lines[3], "Held far too long.");
        assert_eq!(lines[5], "00:00:05.000 --> 00:00:06.000");
        assert_eq!(lines[8], "01:00:00.000 --> 01:00:02.000");
    }

    #[test]
    fn non_speech_markers_are_not_lines() {
        assert_eq!(clean_text("  Hello there.  "), Some("Hello there.".into()));
        assert_eq!(clean_text("[Music]"), None);
        assert_eq!(clean_text("(applause)"), None);
        assert_eq!(clean_text("♪ ♪"), None);
        assert_eq!(clean_text("..."), None);
        assert_eq!(clean_text("。"), None);
        assert_eq!(clean_text(""), None);
        assert_eq!(clean_text("He said [sic] that"), Some("He said [sic] that".into()));
        assert_eq!(clean_text("ああ。"), Some("ああ。".into()));
    }

    /// Runs joined across short pauses, bursts dropped, padding added.
    #[test]
    fn speech_regions_follow_the_gates_rule() {
        let mut speech = vec![false; 440];
        speech[50..150].fill(true);
        speech[170..230].fill(true); // after a 200 ms pause: the same region
        speech[330..340].fill(true); // a 100 ms burst: noise
        assert_eq!(regions(&speech), vec![(30, 250)]);
        let mut edge = vec![false; 100];
        edge[0..40].fill(true);
        assert_eq!(regions(&edge), vec![(0, 60)]);
        assert!(regions(&[false; 50]).is_empty());
    }

    #[test]
    fn the_quietest_moment_is_the_middle_of_the_longest_pause() {
        let mut speech = vec![true; 500];
        speech[100..120].fill(false);
        speech[300..360].fill(false);
        assert_eq!(quietest(&speech, &[1.0; 500], 0, 500), 330);
        speech[100..160].fill(false);
        speech[400..460].fill(false);
        speech[300..360].fill(true);
        assert_eq!(quietest(&speech, &[1.0; 500], 0, 500), 130);
        let mut energy = vec![5.0; 500];
        energy[77] = 1.0;
        assert_eq!(quietest(&[true; 500], &energy, 0, 500), 77);
    }

    /// THE MEASUREMENT on a real GPU (ignored: needs the card and the model;
    /// run through gpu-go). The worker's own segmentation (snapped chunk
    /// edges, voice regions, lines) over a 16 kHz WAV, recognized by the
    /// engine; prints load time, the first chunk's latency, the real-time
    /// factor, and pauses at each phase (PHASE lines, with this PID) so an
    /// outside poller can read the process's video memory. Writes the lines
    /// to `$RILLIO_ASR_OUT` when set.
    ///   RILLIO_MODELS_DIR=<component-v1> RILLIO_ASR_FIXTURE=<speech.wav>
    ///   cargo test --lib transcribe::tests::engine_on_a_fixture -- --ignored --nocapture
    #[test]
    #[ignore]
    fn engine_on_a_fixture() {
        let phase = |name: &str| {
            eprintln!("PHASE {name} pid={} t={:?}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64());
            std::thread::sleep(Duration::from_secs(4));
        };
        let wav = std::env::var("RILLIO_ASR_FIXTURE").expect("RILLIO_ASR_FIXTURE");
        let audio = qwen3_asr_gpu::load_wav16k(std::path::Path::new(&wav)).unwrap();
        let samples: Vec<i16> = audio.iter().map(|&s| (s.clamp(-1.0, 1.0) * 32767.0) as i16).collect();
        let manifest = Manifest::embedded();
        let root = asr::model_root(&std::env::temp_dir(), &manifest);
        assert!(root.dev, "set {}", asr::MODELS_DIR_ENV);
        asr::verify(&manifest, &root.path).unwrap();
        let adapter = asr::pick_adapter(&asr::adapters()).unwrap();
        phase("before-load");
        let t = Instant::now();
        let mut engine = asr::Engine::load(&adapter, &root.path).unwrap();
        eprintln!("load {} ms on {}", t.elapsed().as_millis(), engine.device);
        phase("loaded");
        let total_ms = samples_to_ms(samples.len());
        let chunks = (total_ms as f64 / CHUNK_MS as f64).ceil() as u32;
        let mut inner = Inner::default();
        let mut out = Vec::new();
        let (mut busy, mut voiced) = (0.0f64, 0.0f64);
        let run = Instant::now();
        for chunk in 0..chunks {
            let window = ChunkWindow::of(chunk);
            let from = ms_to_samples(window.from_ms).min(samples.len());
            let to = ms_to_samples(window.to_ms).min(samples.len());
            let slice = &samples[from..to];
            let audio_end_ms = window.from_ms + samples_to_ms(slice.len());
            let start_ms = if chunk == 0 { 0 } else { edge_ms(slice, window.from_ms, window.nominal_ms).unwrap().unwrap_or(audio_end_ms) };
            let end_ms = edge_ms(slice, window.from_ms, window.nominal_ms + CHUNK_MS).unwrap().unwrap_or(audio_end_ms);
            let span = &slice[ms_to_samples(start_ms - window.from_ms).min(slice.len())..ms_to_samples(end_ms - window.from_ms).min(slice.len())];
            let t = Instant::now();
            let mut lines = Vec::new();
            for (a, b) in regions(&crate::autosync::speech_bins(span).unwrap()) {
                let region: Vec<f32> = span[ms_to_samples(bin_ms(a))..ms_to_samples(bin_ms(b)).min(span.len())].iter().map(|&s| s as f32 / 32768.0).collect();
                voiced += region.len() as f64 / SAMPLE_RATE as f64;
                let heard = engine.recognize(&region, inner.language.as_deref()).unwrap();
                if let (None, Some(name)) = (&inner.language, heard.language) {
                    inner.vote(name);
                }
                lines.extend(lines_of(&heard.text, start_ms + bin_ms(a), start_ms + bin_ms(b)));
            }
            let took = t.elapsed().as_secs_f64();
            busy += took;
            let lines = readable(lines);
            eprintln!("chunk {chunk}: {:.1}-{:.1}s, {} lines, {:.0} ms", start_ms as f64 / 1000.0, end_ms as f64 / 1000.0, lines.len(), took * 1000.0);
            out.extend(lines);
        }
        eprintln!(
            "RESULT audio {:.1}s voiced {voiced:.1}s busy {busy:.2}s wall {:.2}s RTF(voiced) {:.3} RTF(audio) {:.3} language {:?}",
            total_ms as f64 / 1000.0,
            run.elapsed().as_secs_f64(),
            busy / voiced,
            busy / (total_ms as f64 / 1000.0),
            inner.language
        );
        if let Ok(path) = std::env::var("RILLIO_ASR_OUT") {
            std::fs::write(path, to_vtt(out.iter())).unwrap();
        }
        phase("after-recognition");
        drop(engine);
        phase("released");
    }

    #[test]
    fn chunk_windows_cover_both_edges_search() {
        assert_eq!(ChunkWindow::of(0), ChunkWindow { nominal_ms: 0, from_ms: 0, to_ms: 13_500 });
        assert_eq!(ChunkWindow::of(3), ChunkWindow { nominal_ms: 30_000, from_ms: 26_500, to_ms: 43_500 });
    }
}
