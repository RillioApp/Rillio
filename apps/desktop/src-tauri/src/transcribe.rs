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
//! Qwen3-ASR gives no timestamps, so a sentence's timing is its region's: a
//! region is sent whole (its start is where the speech starts) and its text
//! is split at sentence ends, each sentence timed by its share of the
//! characters. What leaves here is SENTENCES with that timing evidence (their
//! speech span and where speech resumes inside it), never cues: how a
//! sentence is cut into cues, broken into lines and held on screen is the
//! web's one layout module (apps/web/src/routes/Player/subtitleLayout.js),
//! applied where the language shown and the viewer's settings are known, so
//! the transcript is stored raw and a settings change needs no recognition.
//! Chunks
//! are about 10 s, their edges snapped to the quietest moment near each 10 s
//! mark, computed the same way from either side, so no region is cut mid-word
//! by a chunk edge and each chunk can still be worked, cached and retried on
//! its own, in any order. (The segmentation and timing rules come from the
//! `ai-subtitles` branch's recognizer gate, docs/ai-subtitles there.)
//!
//! The language: on a track tagged with one the model knows, each region is
//! heard free and shown in the tag's language unless the model is sure it
//! is another and hears words in it (`hear_known`: such a line shows in
//! its own language, and the viewer's setting shows or hides it on the web;
//! a grunt is heard in the tag's language), until
//! regions against it over more media time than a song overrule the tag
//! (`TAG_OVERRULE_SPAN_MS`). Only the regions sampled for that trial are
//! evidence, and only with words in them (`has_words`, fillers.rs: the model
//! is surest of the language of a grunt).
//! Otherwise it is the model's own: it names one per region, `DETECT_REGIONS`
//! regions with words vote, and the winner is then the track's language,
//! heard the way a tag's is (`hear_known`), so a shout or a song cannot flip
//! the track mid-film.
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
use crate::autosync::{AudioTrack, BIN_MS, SAMPLE_RATE};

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
/// Where a region's text breaks into sentences: after these, or a full stop
/// followed by a space. A piece shorter than `MIN_LINE_CHARS` stays with its
/// neighbour.
const SENTENCE_ENDS: &[char] = &['。', '！', '？', '!', '?', '♪'];
const MIN_LINE_CHARS: usize = 4;
/// The spoken language is the majority of the first regions with text.
const DETECT_REGIONS: usize = 5;
/// Recorded in the transcript cache: a change to how audio becomes regions
/// or lines invalidates what an older build saved. 2: the track's language
/// tag is the prior on each region's language (a transcript made under the
/// first regions' vote can hold a whole track in the wrong language, 0.1.54).
/// 3: a line keeps only its own onset and cues never overlap, and a tag is
/// overruled only by regions against it over `TAG_OVERRULE_SPAN_MS` (a
/// build of 0.1.55 before these could save overlapping cues, or a whole
/// track in an opening song's language). 4: sentences with their speech span
/// and onsets, laid out by the web (3 saved cues already held for reading
/// time, without onsets). 6: on a tagged track a grunt in another language
/// is heard in the tag's (4 saved "嗯。" over an English track), and each
/// sentence says whether it is fillers alone and its language. 7: a locked
/// language no longer forces words into regions heard as nothing, and the
/// filler marks changed (唔 with Cantonese, held answers, answers of parts
/// only when joined, marks alone), and
/// the bar for another language rose to 7 log-odds;
/// any change to fillers.rs's lists needs a bump like it (5 and 6 never
/// shipped).
const SEGMENTATION: u32 = 7;
/// A chunk whose decode failed (torrent region not downloaded yet) is retried
/// after this long.
const RETRY_AFTER: Duration = Duration::from_secs(5);
/// The Tauri event every status/segments update rides on.
const EVENT: &str = "subtitles-generate";

/// How often the transcript is written to disk while a run is in flight (it
/// is also written when the file finishes).
const SAVE_EVERY: Duration = Duration::from_secs(5);

/// One recognized sentence in video time, with the evidence its layout times
/// it by: where its speech starts and ends (estimated inside its region, see
/// [`sentences_of`]) and where speech resumes inside it after a pause
/// (`onsets`, in order, strictly inside the span). Not a cue: it has no line
/// breaks and no display duration (subtitleLayout.js makes those).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Sentence {
    start_ms: i64,
    end_ms: i64,
    text: String,
    /// Absent in a transcript saved before segmentation 4 (rejected by
    /// [`Cache::mismatch`], which needs the file to parse to say why).
    #[serde(default)]
    onsets: Vec<i64>,
    /// Fillers alone in the language the sentence was heard in ("Hmm.",
    /// "嗯。", see fillers.rs): kept and sent, and the web shows it only
    /// while the viewer's "Show sounds like hmm and uh" setting is on.
    /// Absent before segmentation 6, like `onsets` before 4.
    #[serde(default)]
    filler: bool,
    /// The language it was heard in, as the ISO code the track is labelled
    /// with (`Event::Segments`); None when the model named none. The web
    /// shows a sentence in another language than the track's only while the
    /// viewer's setting says so. Absent before segmentation 6.
    #[serde(default)]
    language: Option<String>,
}

/// What the web layer receives on `subtitles-generate`. Every event names
/// the stream AND the audio track it belongs to: a transcript is of one
/// track, and a late event of the previous one must not land in another's.
#[derive(Serialize, Clone)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
enum Event {
    /// `state`: downloading | loading | running | done | idle | error.
    Status { url: String, audio_track: AudioTrack, state: String, detail: Option<String>, progress: Option<f64> },
    /// `language`: the ISO code of the language spoken, once known; null
    /// while it is not (before the vote locks, also after a tag was
    /// overruled), and the web then drops the label it held.
    Segments { url: String, audio_track: AudioTrack, language: Option<String>, segments: Vec<Sentence> },
}

/// What a transcript is OF: one audio track of one stream. Two tracks of the
/// same film are two transcripts (another language, often another cut of
/// the dialogue), in memory and on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StreamKey {
    url: String,
    track: AudioTrack,
}

#[derive(Default)]
pub struct TranscribeState {
    inner: Arc<Mutex<Inner>>,
    /// Held by a worker for its whole run: a successor waits for its
    /// predecessor to give the engine (and the GPU's memory) back, so two
    /// engines are never loaded at once.
    run: Arc<Mutex<()>>,
}

/// How a prior is tried (see [`Inner::heard`]).
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
enum PriorTrial {
    /// A tag's: its first `TAG_TRIAL_REGIONS` samples, on every run.
    #[default]
    Tag,
    /// A vote's not confirmed yet: weighed on its last `TAG_TRIAL_REGIONS`
    /// samples until they confirm or overrule it.
    Vote,
    /// A vote its trial confirmed: tried no more, also when resumed.
    Confirmed,
}

#[derive(Default)]
struct Inner {
    /// The stream and audio track being transcribed; a different one resets
    /// everything below (see [`Inner::retarget`]).
    key: Option<StreamKey>,
    /// Bumped by every start and stop: the worker whose generation this no
    /// longer is exits after its current region.
    generation: u64,
    /// Recognized chunks (chunk index -> its sentences), per url.
    done: BTreeMap<u32, Vec<Sentence>>,
    /// Chunks whose decode failed, and when to try them again.
    retry_after: BTreeMap<u32, Instant>,
    /// The spoken language (the model's name for it): the track's tag when
    /// it has one the model knows (see `prior`), else locked by the vote.
    language: Option<String>,
    /// The language on trial for the track, as the model names it: the one
    /// its audio is tagged with, or the one the vote locked (review round 4
    /// P3: a wrong vote, an opening song's language on an untagged film, is
    /// undone the way a wrong tag is). Regions are heard in it
    /// ([`hear_known`]) until its trial overrules it. None: no tag the
    /// model knows and no vote yet, or overruled, and the vote decides.
    prior: Option<String>,
    /// How the prior is tried (see [`Inner::heard`]).
    prior_trial: PriorTrial,
    /// The track's tag as mpv read it ("eng"), for the log.
    tag: Option<String>,
    /// The language each text region sampled for the tag's trial came out in
    /// under the prior, at most `TAG_TRIAL_REGIONS` (see [`Inner::heard`]).
    trial: Vec<String>,
    /// The media time (ms) of every region sampled for the trial, and after
    /// an overrule for the vote: a region is a sample only when it is
    /// `TAG_TRIAL_STEP_MS` or more from each of these.
    sampled_ms: Vec<i64>,
    /// The tag's language once its trial overruled it (on an untagged track,
    /// the first voted language overruled): the prior is gone for this track
    /// and the vote decides (a later decode's tag does not bring it back;
    /// saved with the transcript).
    overruled: Option<String>,
    /// The language the model named for each region with text (each sample,
    /// after an overrule), until `DETECT_REGIONS` of them decide.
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
    /// Points the state at `key`. True when it was another stream or track:
    /// then the running worker (if any) is superseded, it exits after its
    /// current region and can no longer write here, and everything of the
    /// old transcript goes, its lines, its language and its vote. The caller
    /// saved the old transcript first, so switching back resumes from disk.
    fn retarget(&mut self, key: &StreamKey) -> bool {
        if self.key.as_ref() == Some(key) {
            return false;
        }
        *self = Inner { generation: self.generation + 1, key: Some(key.clone()), ..Inner::default() };
        true
    }

    /// A start for the current key: a worker is spawned unless one is alive.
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

    /// The decoded track's language tag (mpv's `lang`). A tag the model
    /// knows is the prior and the transcript's language, whatever a cached
    /// transcript or the vote said, until its trial overrules it; none
    /// leaves the vote to decide, and the prior the vote locked stands.
    fn tagged(&mut self, tag: Option<&str>) {
        let prior = tag.and_then(asr::language_of_tag).map(str::to_owned);
        if prior.is_some() && prior == self.overruled {
            return;
        }
        if prior.is_some() && prior != self.prior {
            tracing::info!("transcribe: the audio track is tagged {tag:?}: {prior:?} is the prior on each region's language");
            self.language = prior.clone();
            self.votes.clear();
            self.trial.clear();
            self.sampled_ms.clear();
        }
        let was_tagged = self.tag.as_deref().and_then(asr::language_of_tag).is_some();
        if prior.is_some() || was_tagged {
            self.prior = prior;
            self.prior_trial = PriorTrial::Tag;
        }
        self.tag = tag.map(str::to_owned);
    }

    /// What one region with text says of the track's language (the evidence
    /// [`hear`] gives), its speech starting at `at_ms` of media time: a vote
    /// while the track is untagged and no language is locked; under a tag, a
    /// sample of its trial ([`Inner::wants_sample`]). The trial takes text
    /// regions `TAG_TRIAL_STEP_MS` or more apart in media time,
    /// `TAG_TRIAL_REGIONS` of them; when `TAG_OVERRULED_AT` came out in
    /// another language (each past [`OTHER_LANGUAGE_LOG_ODDS`], see
    /// [`hear_known`]),
    /// the tag is wrong for this track. Spaced so, the
    /// samples against it span more than `TAG_OVERRULE_SPAN_MS`: an opening
    /// song alone cannot overrule a correct tag (review 0.1.55 round 2
    /// P1-1). Then the prior is dropped, said loudly, and the vote decides,
    /// from samples spaced the same way after the trial's: what is left of a
    /// long stretch that overruled the tag is not the vote. The transcript
    /// is labelled with what the vote locks, not the tag.
    ///
    /// A language the vote locked is on trial until its trial confirms it,
    /// weighed on its last `TAG_TRIAL_REGIONS` samples (review round 5 P2):
    /// the stretch that locked a wrong vote (a 2-minute opening in another
    /// language) fills the first samples for it, and a trial of the first
    /// five alone would then keep it for the film. Its samples are spaced the
    /// same, so `TAG_OVERRULED_AT` against it among five in a row still span
    /// `TAG_OVERRULE_SPAN_MS`: a song alone cannot overrule it either.
    /// `TAG_OVERRULED_AT` FOR it among them, after the vote and spanning as
    /// much (the evidence an overrule takes), confirm it, and its trial then
    /// ends as a tag's does after its first five samples (review round 6
    /// P2): a correct language, voted or tagged, is not weighed again on
    /// every stretch of another language in the film (a 4-minute scene in
    /// French cost an English film its lock for about 14 minutes). The
    /// trial is spaced from the lock ([`Inner::vote`]), so its samples come
    /// at the lock + 60, 120, 180 and 240 s at the earliest, and a vote is
    /// confirmed 240 s after its lock at the earliest. The price: a wrong
    /// vote whose language runs on past that (an opening of about 4
    /// minutes, the vote's few seconds plus 240 s, or more in it) is
    /// confirmed too, as a mislabelled tag is not overruled when its first
    /// samples hold it. A shorter wrong opening holds at most 3 samples for
    /// it, and the real language overrules it at about the lock + 420 s.
    fn heard(&mut self, heard: &asr::Heard, at_ms: i64) {
        // Only a region with words in a language it names is evidence: an
        // unnamed "♪" filled trial slots that never counted against the tag
        // (review 0.1.55 round 2 P3-4), and a grunt the model is sure is
        // Chinese says nothing of the track's language (rule 2).
        let Some(name) = heard.language.clone().filter(|name| {
            let languages: Vec<&str> = std::iter::once(name.as_str()).chain(self.prior.as_deref()).collect();
            has_words(&heard.text, &languages)
        }) else {
            return;
        };
        let spaced = self.spaced(at_ms);
        let Some(prior) = self.prior.clone() else {
            if self.overruled.is_some() && self.language.is_none() {
                if !spaced {
                    return;
                }
                self.sampled_ms.push(at_ms);
            }
            self.vote(name, at_ms);
            return;
        };
        if !self.trial_open() || !spaced {
            return;
        }
        self.sampled_ms.push(at_ms);
        if self.trial.len() >= TAG_TRIAL_REGIONS {
            self.trial.remove(0);
        }
        self.trial.push(name);
        let against = self.trial.iter().filter(|l| !l.eq_ignore_ascii_case(&prior)).count();
        if self.prior_trial == PriorTrial::Vote && self.trial.len() - against >= TAG_OVERRULED_AT {
            tracing::info!(
                "transcribe: the voted language {prior} is confirmed by {} of the last {} text regions sampled {} s or more apart up to {:.0} s ({:?}): its trial ends",
                self.trial.len() - against,
                self.trial.len(),
                TAG_TRIAL_STEP_MS / 1000,
                at_ms as f64 / 1000.0,
                self.trial,
            );
            self.prior_trial = PriorTrial::Confirmed;
            return;
        }
        if against < TAG_OVERRULED_AT {
            return;
        }
        let (track, url) = self.key.as_ref().map_or((String::from("?"), ""), |k| (k.track.to_string(), k.url.as_str()));
        tracing::warn!(
            "transcribe: TAG OVERRULED: audio track {track} of {url} is tagged {:?} (prior {prior}, tagged or voted) but {against} of the {} text regions sampled {} s or more apart up to {:.0} s were heard as {:?}; the prior is dropped for this track and the spoken language is voted from here",
            self.tag,
            self.trial.len(),
            TAG_TRIAL_STEP_MS / 1000,
            at_ms as f64 / 1000.0,
            self.trial,
        );
        // An overruled tag stays the one a later decode's tag cannot bring
        // back, also when a vote after it is overruled in turn.
        let dropped = self.prior.take();
        self.prior_trial = PriorTrial::Tag;
        if self.overruled.is_none() {
            self.overruled = dropped;
        }
        self.language = None;
        self.votes.clear();
    }

    /// Whether a region at `at_ms` of media time is `TAG_TRIAL_STEP_MS` or
    /// more from every region sampled so far.
    fn spaced(&self, at_ms: i64) -> bool {
        self.sampled_ms.iter().all(|&s| (s - at_ms).abs() >= TAG_TRIAL_STEP_MS)
    }

    /// Whether the prior's trial wants the region at `at_ms` as a sample (see
    /// [`Inner::heard`]): the only regions under a prior that are evidence
    /// ([`hear_known`]). A tag's trial takes five; a vote's runs until it is
    /// confirmed or overruled.
    fn wants_sample(&self, at_ms: i64) -> bool {
        self.prior.is_some() && self.trial_open() && self.spaced(at_ms)
    }

    /// Whether the prior's trial takes another sample: a tag's its first
    /// `TAG_TRIAL_REGIONS`, an unconfirmed vote's always (the oldest then
    /// drops out), a confirmed vote's none.
    fn trial_open(&self) -> bool {
        match self.prior_trial {
            PriorTrial::Tag => self.trial.len() < TAG_TRIAL_REGIONS,
            PriorTrial::Vote => true,
            PriorTrial::Confirmed => false,
        }
    }

    /// Counts the language one region was heard in, while none is locked.
    /// After `DETECT_REGIONS` votes the most named locks (the first named on
    /// a tie) and is the prior, on a trial like a tag's that runs until it
    /// confirms it ([`Inner::heard`]): sampled after the vote's samples,
    /// confirmed or overruled only by regions for or against it spanning
    /// `TAG_OVERRULE_SPAN_MS`. The vote that locks (at `at_ms` of media
    /// time) is the first point the trial's samples are spaced from (review
    /// round 7 P3-2): before the first lock no vote is spaced, and the
    /// trial's first sample then came seconds after it, so a wrong opening
    /// confirmed itself about 3.5 minutes in.
    ///
    /// A vote after an overrule is taken from samples spaced like the
    /// trial's: when `TAG_OVERRULED_AT` of its `DETECT_REGIONS` are for the
    /// winner they span `TAG_OVERRULE_SPAN_MS`, the evidence that confirms
    /// a vote, and the lock is confirmed at once. Without it, a film in two
    /// languages in 5-minute stretches never confirmed either (each lock
    /// came mid-stretch, with under 240 s of it left) and was overruled 18
    /// times in 3 hours.
    fn vote(&mut self, name: String, at_ms: i64) {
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
        let spaced_for = self.overruled.is_some() && best.is_some_and(|b| count(b) >= TAG_OVERRULED_AT);
        self.language = best.cloned();
        self.prior = self.language.clone();
        self.prior_trial = if spaced_for { PriorTrial::Confirmed } else { PriorTrial::Vote };
        self.trial.clear();
        if !self.sampled_ms.contains(&at_ms) {
            self.sampled_ms.push(at_ms);
        }
        tracing::info!("transcribe: spoken language {:?} from {:?}, the prior {:?}", self.language, self.votes, self.prior_trial);
    }
}

/// Start (or resume) AI subtitles for `audio_track` (mpv's id, the player's
/// `aid`) of `url`. Returns immediately; the lines arrive as
/// `subtitles-generate` events. Calling it again for the same url and track
/// re-sends what is already recognized and keeps the worker going; another
/// track supersedes the running worker (one engine run at a time) after
/// saving its transcript, and resumes the new track's own from disk.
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
    audio_track: u32,
    download: Option<bool>,
) -> Result<(), String> {
    let track = AudioTrack::new(audio_track).map_err(|e| format!("transcribe: {e}"))?;
    let url = crate::thumbs::resolve_shadow_url(&app, &url)?;
    crate::thumbs::validate_url(&url)?;
    let key = StreamKey { url, track };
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
        // The transcript being left (another track or stream) is written out
        // first: its worker saves only every few seconds, and switching back
        // must find everything it recognized.
        if inner.key.as_ref().is_some_and(|old| *old != key) {
            if let Some((old, cache)) = inner.snapshot(&manifest) {
                write_cache(&app, &old, &cache);
            }
        }
        if inner.retarget(&key) {
            // A transcript from a previous watch (or from before a switch to
            // another track): the lines are on screen immediately and only
            // the missing chunks are ever recomputed.
            if let Some(cache) = load_cache(&app, &key, &manifest) {
                tracing::info!("transcribe: loaded {} cached chunks for audio track {}", cache.chunks.len(), key.track);
                inner.restore(cache);
            }
        }
        let replay: Vec<Sentence> = inner.done.values().flatten().cloned().collect();
        (inner.begin(), replay, inner.language_code(), inner.complete())
    };
    if !replay.is_empty() {
        emit(&app, Event::Segments { url: key.url.clone(), audio_track: key.track, language, segments: replay });
    }
    if !begin.spawn {
        return Ok(());
    }
    if complete {
        // Nothing left to recognize for this url: report it, no worker.
        if let Ok(mut inner) = arc.lock() {
            inner.finish(begin.generation);
        }
        status(&app, &key, "done", None, None);
        return Ok(());
    }
    let run = state.run.clone();
    let job = Job { app, arc, run, generation: begin.generation, key, adapter, root, manifest };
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

fn status(app: &AppHandle, key: &StreamKey, state: &str, detail: Option<String>, progress: Option<f64>) {
    emit(app, Event::Status { url: key.url.clone(), audio_track: key.track, state: state.into(), detail, progress });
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
    key: StreamKey,
    adapter: Adapter,
    root: ModelRoot,
    manifest: Manifest,
}

impl Job {
    fn superseded(&self) -> bool {
        current_generation(&self.arc) != self.generation
    }

    /// `f` on the shared state, only while this run is still the current
    /// one; `None` once superseded. Every write a worker makes goes through
    /// here, checked under the same lock as the write: a worker superseded
    /// by a switch to another audio track must not put its chunk, its vote
    /// or its retry into the other track's transcript.
    fn with_current<T>(&self, f: impl FnOnce(&mut Inner) -> T) -> Result<Option<T>, String> {
        let mut inner = self.arc.lock().map_err(|_| "transcribe: poisoned")?;
        Ok(current_mut(&mut inner, self.generation).map(f))
    }
}

/// The state, if `generation` is still the current run's.
fn current_mut(inner: &mut Inner, generation: u64) -> Option<&mut Inner> {
    (inner.generation == generation).then_some(inner)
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
            save_cache(&job.app, &job.arc, &job.manifest);
            status(&job.app, &job.key, "done", None, None);
        }
        Ok(_) => {}
        Err(e) => {
            tracing::warn!("transcribe: {e}");
            if still_current {
                status(&job.app, &job.key, "error", Some(e), None);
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
    /// The stream has no audio track by the requested id: no retry can
    /// find it, and decoding another track instead would be the 0.1.53 bug.
    NoSuchTrack,
}

impl DecodeFailure {
    fn of(error: &str) -> Self {
        if error == crate::autosync::DECODE_TIMED_OUT {
            DecodeFailure::Timeout
        } else if error.starts_with(crate::autosync::NO_SUCH_TRACK) {
            DecodeFailure::NoSuchTrack
        } else {
            DecodeFailure::Hard
        }
    }
}

/// A chunk failed to decode with the playhead at `playhead_ms`: it waits
/// `RETRY_AFTER` before `next_chunk` hands it out again. True when the run
/// should end instead ([`DecodeWatch`]; at once for a track that is not
/// there).
fn decode_failed(inner: &mut Inner, watch: &mut DecodeWatch, chunk: u32, kind: DecodeFailure, playhead_ms: i64) -> bool {
    if kind == DecodeFailure::NoSuchTrack {
        return true;
    }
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
    let (app, key) = (&job.app, &job.key);
    if job.superseded() {
        return Ok(Finish::Superseded);
    }
    if !job.manifest.missing(&job.root.path).is_empty() {
        if !install(job)? {
            return Ok(Finish::Superseded);
        }
    }
    status(app, key, "loading", None, None);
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
    if job.superseded() {
        return Ok(Finish::Superseded);
    }
    status(app, key, "running", None, None);

    let mut stats = Stats { started: Some(started), ..Stats::default() };
    loop {
        if job.superseded() {
            return Ok(Finish::Superseded);
        }
        let position = crate::shell::player_time_pos(app).unwrap_or(0.0);
        let first = (position / CHUNK_S) as u32;
        let duration_chunks = crate::shell::player_duration(app).map(|d| (d / CHUNK_S).ceil() as u32);
        let Some((chunk, complete)) = job.with_current(|inner| {
            if let Some(end) = duration_chunks {
                inner.end_chunk = Some(end);
            }
            (inner.next_chunk(first), inner.complete())
        })?
        else {
            return Ok(Finish::Superseded);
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
        let due = job.with_current(|inner| {
            let due = inner.saved_at.map_or(true, |at| at.elapsed() >= SAVE_EVERY);
            if due {
                inner.saved_at = Some(Instant::now());
            }
            due
        })?;
        if due == Some(true) {
            save_cache(app, &job.arc, &job.manifest);
        }
    }
}

/// Downloads the model (the viewer said yes: the start carried `download`),
/// with progress on the status event. False when the run was stopped first:
/// the pieces fetched so far stay for the next yes to resume from.
fn install(job: &Job) -> Result<bool, String> {
    let (app, key) = (&job.app, &job.key);
    status(app, key, "downloading", None, Some(0.0));
    let t = Instant::now();
    let fetch = asr::install(&job.manifest, &job.root.path, asr::MODEL_BASE_URL, |done, total| {
        status(app, key, "downloading", None, Some(done as f64 / total.max(1) as f64));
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

/// How much likelier than the track's language (its tag, or the one the
/// vote locked) another one must be, by the model's own reckoning for one
/// region, as log-odds (`asr::Engine::language_log_odds`, one pass), for
/// the region to be heard in it. The track's language is a strong prior,
/// not a force: a song or a line in another language still comes out in
/// that language when the model is sure of it, while a region it hesitates
/// on (an English line it half-hears as Japanese) is heard in the track's.
///
/// 7 is the measured gap between the model's wrong languages and its
/// genuine ones (NeuraWeave, E:\ml-tools\aligner\attention-timing-results.md
/// R2.6, on this pipeline's own regions of both replays and 264 Common Voice
/// clips, each heard under two tags: 480 clip-and-tag pairs in another
/// language than the tag's): its language sureness is saturated, a wrong
/// language on a region with no voice reaches at most +7.8 (90th percentile
/// +6.4), a genuine other language sits at a median of +15.6 (10th
/// percentile +10.1); its nearest measured arm, 7.1, lets 1 of 78 wrong
/// switches through and holds 13 of the 480 genuine pairs (2.7%) in the
/// track's language. The former bar, odds of 100 (ln 4.61), let 28 of 78
/// through. On the replays (E:\ml-tools\rillio-rule2, threshold.txt), 7
/// against ln 100: on Tomb Raider (Japanese) "开。" at 6.23 (said: "Follow
/// me."), "난초" at 4.78, "Yeah." at 4.61 and the opening song misheard as
/// Korean at 5.65 are heard in Japanese; two mishearings, "아, 그래 나게."
/// at 8.53 and "에? 소래와." at 8.71, still stand. Neither film has a line
/// said in another language, so the replays cannot show what 7 costs.
///
/// The cost, measured on Common Voice under an English prior (STATUS.md,
/// ai-subs-track-truth; E:\ml-tools\rillio-rule2\cv_threshold.txt): of 55
/// real Japanese lines, 51 stand at 7 against 54 at ln 100 (their log-odds
/// over English: least 6.55, 10th percentile 7.43, median 12.30), so 3 of 55
/// (5.5%) more are heard again in English, and forced English on Japanese
/// speech is junk (E:\ml-tools\rillio-xlate: English on only 24% of a
/// Japanese episode's dialogue regions, "Sundae, you." of a sung line).
/// English clips standing against the prior: 1 of 60 at both. The one-pass
/// score gives the same log-odds as the teacher-forced " Name<asr_text>"
/// within 0.001 on all 55 clips named other than English (review 0.1.55
/// P2-2, 2026-12-07).
const OTHER_LANGUAGE_LOG_ODDS: f64 = 7.0;

/// A tag's trial ([`Inner::heard`]): `TAG_TRIAL_REGIONS` text regions heard
/// under it, sampled `TAG_TRIAL_STEP_MS` or more apart in media time, of
/// which `TAG_OVERRULED_AT` standing in another language drop it. Measured
/// per region on Common Voice under an English prior at
/// [`OTHER_LANGUAGE_LOG_ODDS`] (STATUS.md, ai-subs-track-truth;
/// E:\ml-tools\rillio-rule2\cv_threshold.txt): 1 English clip of 60 stood
/// against it (named Russian), 51 Japanese of 55 stood. A correctly tagged
/// track is dropped by chance with 4 of 5 at p = 1/60 about 4 in 10^7 (at
/// the 95% upper bound of that rate, p = 0.09, 3 in 10^4; 3 of 5 there: 6
/// in 10^3), while a Japanese track tagged English (p = 51/55) is caught at
/// 0.95. Noisier audio stands less often (the odds threshold holds a
/// hesitant region in the tag): at p = 0.8, 4 of 5 still catches 0.74.
const TAG_TRIAL_REGIONS: usize = 5;
const TAG_OVERRULED_AT: usize = 4;
/// How much media time the evidence against a tag must span before it
/// overrules it. The case it guards (review 0.1.55 round 2 P1-1): an English
/// dub opening with a song in Japanese. Every sung region stands against
/// the tag (the model is sure it is Japanese, as it should be), so the
/// count of regions cannot tell a song from a mislabelled track; only its
/// length can. An anime opening or ending is "TV size", about 90 s; 180 s is
/// two of them back to back (an ending then the next episode's opening, in
/// a file of several), and about the length of a pop single. The trial's
/// samples are a third of it apart (`TAG_TRIAL_STEP_MS`, 60 s), so the
/// `TAG_OVERRULED_AT` (4) against the tag span at least 180 s: a song
/// shorter than that never drops a correct tag, and after a drop the vote
/// is sampled the same way after the trial's samples, so a song would have
/// to run past 360 s for 3 of its 5 votes to lock its language. The price
/// is speed: a mislabelled track keeps the wrong prior until the 4th sample
/// against it, about 3 minutes after its first text region (4 if one sample
/// is held in the tag), and the vote then locks about 5 minutes later
/// (until then each region is heard in the language the model names).
const TAG_OVERRULE_SPAN_MS: i64 = 180_000;
const TAG_TRIAL_STEP_MS: i64 = TAG_OVERRULE_SPAN_MS / (TAG_OVERRULED_AT as i64 - 1);

/// What [`hear`] needs of the recognizer (the engine; a fake in
/// the tests).
trait Hearing {
    fn recognize(&mut self, audio: &[f32], language: Option<&str>) -> Result<asr::Heard, String>;
    /// How much likelier the model names `other` than `tagged` for the
    /// region (log-odds), from one pass.
    fn language_log_odds(&mut self, audio: &[f32], other: &str, tagged: &str) -> Result<f32, String>;
}

impl Hearing for asr::Engine {
    fn recognize(&mut self, audio: &[f32], language: Option<&str>) -> Result<asr::Heard, String> {
        asr::Engine::recognize(self, audio, language)
    }
    fn language_log_odds(&mut self, audio: &[f32], other: &str, tagged: &str) -> Result<f32, String> {
        asr::Engine::language_log_odds(self, audio, other, tagged)
    }
}

/// Whether a region the model named another language stays in it against
/// the track's prior: the model's log-odds for it over the prior (the same
/// region) must beat [`OTHER_LANGUAGE_LOG_ODDS`].
fn other_language_stands(log_odds: f32) -> bool {
    log_odds as f64 > OTHER_LANGUAGE_LOG_ODDS
}

/// The fewest words ([`crate::fillers::words`]: what is left of a text after
/// punctuation and its language's fillers) a region must hold to stand in
/// another language than the track's (rule 2). Derived from the two
/// replays (Sintel, an English film tagged English; Tomb Raider King s01e09,
/// Japanese tagged Japanese; E:\ml-tools\rillio-rule2): every region the
/// model was sure of against the track and that was noise held 0 (Sintel 4
/// of 4 stood, all "嗯。"; Tomb 8 of 14, "嗯。", "哼。", "啊哈。", "哇！"),
/// while real lines go down to 1 (Sintel: 8 of its 48 English lines are one
/// word, "Tonight.", "Mine."), so 1 is the only count above all the noise
/// and at or below every real line's.
const MIN_WORDS: usize = 1;

/// Whether a region's text holds words in `language` ([`MIN_WORDS`]): a
/// line at all ([`gives_lines`]) and one that is not only fillers.
fn has_words(text: &str, languages: &[&str]) -> bool {
    gives_lines(text) && crate::fillers::words(text, languages) >= MIN_WORDS
}

/// What one region was heard as: `shown`, its lines; `evidence`, what it
/// says of the track's language (a sample of the tag's trial, or a vote), if
/// anything ([`Inner::heard`] takes it).
struct RegionHeard {
    shown: asr::Heard,
    evidence: Option<asr::Heard>,
}

/// One region (its speech starting at `at_ms` of media time, for the log)
/// heard as the track's state says. The track's language known, the prior
/// on trial (its tag, or the vote's lock; `sample`: the trial wants this
/// region), see [`hear_known`]; a language known without a prior takes no
/// evidence. Neither: free, and what it shows is its vote.
fn hear(engine: &mut impl Hearing, audio: &[f32], language: Option<&str>, prior: Option<&str>, sample: bool, at_ms: i64) -> Result<RegionHeard, String> {
    match (prior, language) {
        (Some(prior), _) => hear_known(engine, audio, prior, sample, at_ms),
        (None, Some(locked)) => hear_known(engine, audio, locked, false, at_ms),
        (None, None) => {
            let heard = engine.recognize(audio, None)?;
            Ok(RegionHeard { evidence: Some(heard.clone()), shown: heard })
        }
    }
}

/// A region of a track whose language is known (`track`: its tag, or the
/// language the vote locked), heard free first; what the model names
/// decides what it shows:
/// - nothing heard: nothing. Forced into the track's language the model
///   writes words nobody said: Sintel's regions heard as nothing came out
///   "The.", "Music.", "I." (94 of 157), Tomb Raider's 8 of 43 (review
///   round 2 P2-1: a locked language forced them all, on main too). The
///   price: a region heard as nothing whose forced decode holds real words
///   loses them, on a tagged track and, since a locked language is heard
///   the same way, on an untagged one once the vote locks (it used to force
///   them): "Don't run." at 45.64 s of Sintel, "はい。" at 558.57 s of Tomb
///   Raider (E:\ml-tools\rillio-rule2\risk\summary.txt);
/// - the track's language: as heard, one pass (forcing the language it
///   named decodes the same);
/// - no language named, or no words (a grunt the model is sure is Chinese):
///   heard again in the track's language ("嗯。" -> "Hmm.", Michael
///   2026-12-08). A line written after no name ("language None", or none:
///   the engine reads both alike, see `asr::Heard`) is speech in the
///   replays: Tomb Raider's "そんな" at 220.78 s, "Impossible...", the one
///   such region of 512, forced "そんな。" (review round 4 P2);
/// - another language with words: scored against the track's (one pass, any
///   name it writes, see `asr::Engine::language_log_odds`); when the model
///   hesitates ([`other_language_stands`]) heard in the track's language,
///   when it is sure as heard, in its own language (rule 2; Michael
///   2026-12-08: "lets show them its interesting"). Whether the viewer sees
///   such a line is their setting, laid out on the web by the sentence's
///   language. It is not heard again in the track's language: forcing
///   English on a Japanese episode gave English on only 24% of its dialogue
///   regions and made "Sundae, you." of a sung line
///   (E:\ml-tools\rillio-xlate).
///
/// Only a region the tag's trial wants as a sample (`sample`, see
/// [`Inner::wants_sample`]) is evidence, and only with words in it (rule 2:
/// the model is surest of a grunt's language): for the tag when named so or
/// when the model hesitates, against it when it is sure.
fn hear_known(engine: &mut impl Hearing, audio: &[f32], track: &str, sample: bool, at_ms: i64) -> Result<RegionHeard, String> {
    let at_s = at_ms as f64 / 1000.0;
    let free = engine.recognize(audio, None)?;
    if !gives_lines(&free.text) {
        return Ok(RegionHeard { shown: free, evidence: None });
    }
    if free.language.as_deref().is_some_and(|named| named.eq_ignore_ascii_case(track)) {
        let evidence = (sample && has_words(&free.text, &[track])).then(|| free.clone());
        return Ok(RegionHeard { shown: free, evidence });
    }
    let Some(named) = free.language.clone().filter(|named| has_words(&free.text, &[named, track])) else {
        let shown = engine.recognize(audio, Some(track))?;
        tracing::debug!("transcribe: the region at {at_s:.2} s heard as {:?} in {:?} has no words or no language: heard in the track's {track} as {:?}", free.text, free.language, shown.text);
        return Ok(RegionHeard { shown, evidence: None });
    };
    let log_odds = engine.language_log_odds(audio, &named, track)?;
    if !other_language_stands(log_odds) {
        tracing::debug!("transcribe: the region at {at_s:.2} s the model named {named} is heard in the track's {track} (log-odds {log_odds:.2})");
        let shown = engine.recognize(audio, Some(track))?;
        return Ok(RegionHeard { evidence: sample.then(|| shown.clone()), shown });
    }
    tracing::debug!("transcribe: the region at {at_s:.2} s stands {named} against the track's {track} (log-odds {log_odds:.2})");
    Ok(RegionHeard { evidence: sample.then(|| free.clone()), shown: free })
}

/// Decode one chunk with the audio around its edges, cut it into speech
/// regions, recognize each and show its lines. False when the run was
/// superseded meanwhile (nothing of the chunk is kept).
fn transcribe_chunk(job: &Job, engine: &mut asr::Engine, chunk: u32, stats: &mut Stats) -> Result<bool, String> {
    let (app, arc, key) = (&job.app, &job.arc, &job.key);
    let window = ChunkWindow::of(chunk);
    let samples = match crate::autosync::decode_pcm_tagged(&key.url, key.track, window.from_ms as f64 / 1000.0, (window.to_ms - window.from_ms) as f64 / 1000.0) {
        Ok(decoded) => {
            stats.decodes.decoded();
            if job.with_current(|inner| inner.tagged(decoded.tag.as_deref()))?.is_none() {
                return Ok(false);
            }
            decoded.samples
        }
        Err(e) => {
            // Typically a torrent region that is not downloaded yet; the
            // player itself will stall there too, so waiting is right. But
            // failures while the player plays on mean this stream's audio
            // never decodes (DecodeWatch).
            tracing::debug!("transcribe: chunk {chunk} decode: {e}");
            let playhead_ms = crate::shell::player_time_pos(app).map_or(0, |s| (s * 1000.0) as i64);
            let Some(give_up) = job.with_current(|inner| decode_failed(inner, &mut stats.decodes, chunk, DecodeFailure::of(&e), playhead_ms))?
            else {
                return Ok(false);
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
        let current = job.with_current(|inner| {
            inner.end_chunk = Some(inner.end_chunk.map_or(chunk, |e| e.min(chunk)));
            inner.done.insert(chunk, Vec::new());
        })?;
        return Ok(current.is_some());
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
    for region in &regions {
        if job.superseded() {
            return Ok(false);
        }
        let at_ms = start_ms + bin_ms(region.speech.0);
        let (language, prior, sample) = {
            let inner = arc.lock().map_err(|_| "transcribe: poisoned")?;
            (inner.language.clone(), inner.prior.clone(), inner.wants_sample(at_ms))
        };
        let heard_audio = &span[ms_to_samples(bin_ms(region.audio.0))..ms_to_samples(bin_ms(region.audio.1)).min(span.len())];
        let audio: Vec<f32> = heard_audio.iter().map(|&s| s as f32 / 32768.0).collect();
        voiced_s += audio.len() as f64 / SAMPLE_RATE as f64;
        let heard = hear(engine, &audio, language.as_deref(), prior.as_deref(), sample, at_ms)?;
        if sample && heard.evidence.is_none() {
            tracing::debug!("transcribe: the trial sample at {:.2} s holds no words ({:?}): no evidence", at_ms as f64 / 1000.0, heard.shown.text);
        }
        if let Some(evidence) = &heard.evidence {
            if job.with_current(|inner| inner.heard(evidence, at_ms))?.is_none() {
                return Ok(false);
            }
        }
        lines.extend(region_sentences(&heard.shown.text, region, start_ms, heard.shown.language.as_deref()));
    }
    let segments = lines;
    let took = t0.elapsed().as_secs_f64();
    stats.audio_s += voiced_s;
    stats.busy_s += took;
    tracing::info!(
        "transcribe: chunk {chunk} ({:.1}s from {:.1}s, {} regions, {voiced_s:.1}s voiced) -> {} sentences in {} ms; run RTF {:.3} over {:.0}s of speech",
        (end_ms - start_ms) as f64 / 1000.0,
        start_ms as f64 / 1000.0,
        regions.len(),
        segments.len(),
        (took * 1000.0) as u64,
        stats.busy_s / stats.audio_s.max(1e-9),
        stats.audio_s,
    );
    let Some(language) = job.with_current(|inner| {
        inner.done.insert(chunk, segments.clone());
        inner.language_code()
    })?
    else {
        return Ok(false);
    };
    if !segments.is_empty() {
        if !stats.first_lines {
            stats.first_lines = true;
            if let Some(started) = stats.started {
                tracing::info!("transcribe: first lines {} ms after the start", started.elapsed().as_millis());
            }
        }
        emit(app, Event::Segments { url: key.url.clone(), audio_track: key.track, language, segments });
    }
    Ok(true)
}

/// Where a transcript lives (see [`cache_key`]).
fn cache_path(app: &AppHandle, key: &StreamKey, extension: &str) -> Option<PathBuf> {
    let dir = app.path().app_data_dir().ok()?.join("generated-subtitles");
    Some(dir.join(format!("{}.{extension}", cache_key(key))))
}

/// The file name of a transcript: the stream's identity and the audio track.
/// The identity is the url's, not its address: the streaming server binds a
/// different port each run, so `http://127.0.0.1:<port>/<infohash>/<idx>`
/// must map to the same file every time. The track is part of it: two
/// tracks of one film are two transcripts.
fn cache_key(key: &StreamKey) -> String {
    let lower = key.url.trim().to_ascii_lowercase();
    // Everything after the authority for a local server url; the whole url
    // otherwise (a remote host is part of the identity).
    let identity = lower
        .strip_prefix("http://127.0.0.1:")
        .or_else(|| lower.strip_prefix("http://localhost:"))
        .and_then(|rest| rest.split_once('/').map(|(_, path)| path))
        .unwrap_or(&lower);
    // FNV-1a 64: stable across releases (unlike DefaultHasher), which is the
    // whole point of a cache key written to disk. A newline cannot occur in
    // a url, so no url can collide with another's track suffix.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in identity.as_bytes().iter().chain(format!("\naid={}", key.track).as_bytes()) {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The on-disk transcript's format. 2: one file per audio track, the track
/// recorded inside (0.1.54). A file without it (format 0, 0.1.53 and older)
/// was decoded from whatever track mpv picked by default: rejected, never
/// read as any track's.
const CACHE_FORMAT: u32 = 2;

/// The on-disk transcript. `chunk_s`, `model` and `segmentation` are
/// recorded so a change to any invalidates it rather than mixing
/// incompatible timings (a whisper transcript from an older release has
/// another model and no segmentation: never current); `format` and
/// `audio_track` so a file is only ever read as the track it was made from.
#[derive(Serialize, Deserialize)]
struct Cache {
    #[serde(default)]
    format: u32,
    #[serde(default)]
    audio_track: Option<AudioTrack>,
    chunk_s: f64,
    model: String,
    #[serde(default)]
    segmentation: u32,
    language: Option<String>,
    /// The tag's language when its trial overruled it (see `Inner`).
    #[serde(default)]
    overruled: Option<String>,
    /// Whether `language`, when the vote's, was not confirmed yet (see
    /// `PriorTrial`). Missing (saved before it was kept): not confirmed, its
    /// trial runs again.
    #[serde(default = "not_confirmed")]
    unconfirmed: bool,
    end_chunk: Option<u32>,
    chunks: BTreeMap<u32, Vec<Sentence>>,
}

/// A saved transcript that does not say whether its voted language was
/// confirmed: it was not.
fn not_confirmed() -> bool {
    true
}

impl Cache {
    /// Why this saved transcript is not `track`'s under `model`, if it is not.
    fn mismatch(&self, track: AudioTrack, model: &str) -> Option<&'static str> {
        if self.format != CACHE_FORMAT {
            Some("an older format, from before transcripts were per audio track")
        } else if self.audio_track != Some(track) {
            Some("another audio track")
        } else if self.chunk_s != CHUNK_S || self.model != model || self.segmentation != SEGMENTATION {
            Some("different chunking, model or segmentation")
        } else {
            None
        }
    }
}

impl Inner {
    /// The transcript as it would be saved, with the key it belongs to.
    fn snapshot(&self, manifest: &Manifest) -> Option<(StreamKey, Cache)> {
        let key = self.key.clone()?;
        let cache = Cache {
            format: CACHE_FORMAT,
            audio_track: Some(key.track),
            chunk_s: CHUNK_S,
            model: manifest.id(),
            segmentation: SEGMENTATION,
            language: self.language.clone(),
            overruled: self.overruled.clone(),
            unconfirmed: self.prior_trial != PriorTrial::Confirmed,
            end_chunk: self.end_chunk,
            chunks: self.done.clone(),
        };
        Some((key, cache))
    }

    /// A saved transcript of the current key, resumed.
    fn restore(&mut self, cache: Cache) {
        self.done = cache.chunks;
        self.language = cache.language;
        let unconfirmed = cache.unconfirmed;
        // The saved language is the prior again, as a vote's (a tag's own:
        // the decode's tag then says so, `tagged`), confirmed if it was when
        // saved (review round 7 P3-1: else a resume into a long scene in
        // another language could drop a correct lock).
        self.prior = self.language.clone();
        self.prior_trial = if unconfirmed { PriorTrial::Vote } else { PriorTrial::Confirmed };
        self.overruled = cache.overruled;
        self.end_chunk = cache.end_chunk;
        self.saved_at = Some(Instant::now());
    }
}

fn load_cache(app: &AppHandle, key: &StreamKey, manifest: &Manifest) -> Option<Cache> {
    let path = cache_path(app, key, "json")?;
    let bytes = std::fs::read(&path).ok()?;
    let cache: Cache = serde_json::from_slice(&bytes).ok()?;
    if let Some(why) = cache.mismatch(key.track, &manifest.id()) {
        tracing::info!("transcribe: ignoring {} ({why})", path.display());
        return None;
    }
    Some(cache)
}

/// Save the current transcript under the key it belongs to (read together
/// under one lock, so a switch to another track can never file one track's
/// lines under the other's name).
fn save_cache(app: &AppHandle, arc: &Arc<Mutex<Inner>>, manifest: &Manifest) {
    let Some((key, cache)) = arc.lock().ok().and_then(|inner| inner.snapshot(manifest)) else {
        return;
    };
    write_cache(app, &key, &cache);
}

/// Write a transcript: a JSON sidecar of its sentences (what a later run
/// resumes from), atomically. Nothing is written for a transcript with no
/// chunk yet.
///
/// No VTT is written beside it any more: cues are the web's layout of the
/// sentences under the viewer's settings, and a second layout here would be
/// a twin of it (nothing read the file; it was for taking elsewhere). One
/// left by an older release next to this transcript is removed, since it
/// shows the cues of a segmentation the JSON no longer holds.
fn write_cache(app: &AppHandle, key: &StreamKey, cache: &Cache) {
    if cache.chunks.is_empty() {
        return;
    }
    let (Some(json_path), Some(vtt_path)) = (cache_path(app, key, "json"), cache_path(app, key, "vtt")) else {
        return;
    };
    match std::fs::remove_file(&vtt_path) {
        Ok(()) => tracing::info!("transcribe: removed {} (an older release's cues)", vtt_path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!("transcribe: removing {}: {e}", vtt_path.display()),
    }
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

/// One speech region, in 10 ms bins (ends exclusive).
#[derive(Debug, PartialEq, Eq)]
struct Region {
    /// What the model hears: the speech padded by `PAD_MS` either side.
    audio: (usize, usize),
    /// The speech itself, first to last voiced bin: where its lines are
    /// timed. The padding is context for the model, not speech: timing lines
    /// from it put every cue `PAD_MS` before the voice (measured, STATUS.md).
    speech: (usize, usize),
    /// Where speech resumes inside the region after a pause of at least
    /// `ONSET_PAUSE_MS`: where a line after the first can start.
    onsets: Vec<usize>,
}

/// A pause inside a region at least this long makes the speech after it a
/// place a line can start (shorter ones are the detector's flicker).
const ONSET_PAUSE_MS: i64 = 100;
/// A line after a region's first starts at the onset nearest to its share of
/// the characters, when one is this close; else at the share.
const ONSET_SNAP_MS: i64 = 2_500;

/// Speech regions over 10 ms speech flags: runs of speech joined across
/// pauses shorter than `REGION_GAP_MS`, those shorter than `MIN_REGION_MS`
/// dropped, each padded by `PAD_MS` within the span.
fn regions(speech: &[bool]) -> Vec<Region> {
    let (gap, min, pad) = ((REGION_GAP_MS / BIN_MS) as usize, (MIN_REGION_MS / BIN_MS) as usize, (PAD_MS / BIN_MS) as usize);
    let onset_pause = (ONSET_PAUSE_MS / BIN_MS) as usize;
    let mut runs: Vec<Region> = Vec::new();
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
            Some(last) if start - last.speech.1 < gap => {
                if start - last.speech.1 >= onset_pause {
                    last.onsets.push(start);
                }
                last.speech.1 = i;
            }
            _ => runs.push(Region { audio: (0, 0), speech: (start, i), onsets: Vec::new() }),
        }
    }
    runs.into_iter()
        .filter(|r| r.speech.1 - r.speech.0 >= min)
        .map(|r| Region { audio: (r.speech.0.saturating_sub(pad), (r.speech.1 + pad).min(speech.len())), ..r })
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

/// The sentences of what one region was heard to say, in video time
/// (`span_ms`: where the region's bins count from), each marked with
/// `language`, the one it was heard in (the model's name; sent as its ISO
/// code), and when it is fillers alone in it (see [`crate::fillers::words`]:
/// none named, only a token all in Han can be a filler, by the Chinese
/// list, and one of nothing but marks of length or breath).
fn region_sentences(text: &str, region: &Region, span_ms: i64, language: Option<&str>) -> Vec<Sentence> {
    let onsets: Vec<i64> = region.onsets.iter().map(|&b| span_ms + bin_ms(b)).collect();
    let mut lines = sentences_of(text, span_ms + bin_ms(region.speech.0), span_ms + bin_ms(region.speech.1), &onsets);
    let code = language.and_then(asr::language_code).map(str::to_owned);
    for line in &mut lines {
        line.filler = crate::fillers::words(&line.text, language.as_slice()) == 0;
        line.language = code.clone();
    }
    lines
}

/// A region's text as sentences, timed across its speech
/// (`start_ms`..`end_ms`) by their share of its characters, each sentence
/// after the first moved to the nearest place speech resumes (`onsets_ms`,
/// in order) within `ONSET_SNAP_MS`. An onset is a sentence's only when it
/// lies after the sentence before's start and no nearer the NEXT sentence's
/// share than its own: past that midpoint it is where the next one starts,
/// and taking it put a short line ("Okay.") at the next line's onset, 1.5 s
/// late, and left the next line none (review 0.1.55 P2-1). So each onset
/// serves at most one sentence and sentences keep their order. A sentence's
/// speech ends where the next one's starts (the last's where the region's
/// does), and it carries the onsets strictly inside that span: the web's
/// layout times the parts of a long sentence by them. Pieces too short to
/// stand alone stay with a neighbour; non-speech pieces are dropped.
fn sentences_of(text: &str, start_ms: i64, end_ms: i64, onsets_ms: &[i64]) -> Vec<Sentence> {
    let mut lines = sentences_by_share(text, start_ms, end_ms);
    let shares: Vec<i64> = lines.iter().map(|l| l.start_ms).collect();
    for i in 1..lines.len() {
        let share = shares[i];
        let floor = lines[i - 1].start_ms;
        // Up to the midpoint to the next line's share; the last line reaches
        // the region's end.
        let reach = shares.get(i + 1).map_or(end_ms - 1, |&next| (share + next) / 2);
        let nearest = onsets_ms
            .iter()
            .copied()
            .filter(|&o| o > floor && o <= reach && (o - share).abs() <= ONSET_SNAP_MS)
            .min_by_key(|&o| (o - share).abs());
        // The line before took an onset short of the midpoint below this
        // share, so the share is past it; `floor + 1` only matters for shares
        // equal to the millisecond (a region far shorter than its text).
        let start = nearest.unwrap_or(share).max(floor + 1);
        lines[i].start_ms = start;
        lines[i - 1].end_ms = start;
        lines[i].end_ms = lines[i].end_ms.max(start);
    }
    for line in &mut lines {
        line.onsets = onsets_ms.iter().copied().filter(|&o| o > line.start_ms && o < line.end_ms).collect();
    }
    lines
}

/// Whether a region's text gives any sentence at all
/// ([`sentences_by_share`]): "♪ ♪" or "[Music]" does not.
fn gives_lines(text: &str) -> bool {
    !sentences_by_share(text, 0, 0).is_empty()
}

/// [`sentences_of`] before the onsets: sentences at sentence ends, timed by
/// their share of the characters.
fn sentences_by_share(text: &str, start_ms: i64, end_ms: i64) -> Vec<Sentence> {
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
            let line = Sentence { start_ms: at, end_ms: end, text, onsets: Vec::new(), filler: false, language: None };
            at = end;
            line
        })
        .collect()
}

/// Non-speech markers ("[Music]", "(applause)", "（笑）") and text without a letter or
/// digit in it ("♪ ♪", "。", "...") are not lines; everything else is
/// trimmed. Grunts ("ああ") are letters: they stay.
fn clean_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let bracketed = [('[', ']'), ('(', ')'), ('（', '）'), ('［', '］'), ('【', '】')]
        .iter()
        .any(|&(open, close)| trimmed.starts_with(open) && trimmed.ends_with(close));
    if bracketed || !trimmed.chars().any(char::is_alphanumeric) {
        return None;
    }
    Some(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(start_ms: i64, end_ms: i64, text: &str) -> Sentence {
        Sentence { start_ms, end_ms, text: text.into(), onsets: Vec::new(), filler: false, language: None }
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
            inner.vote(name.into(), 0);
            assert_eq!(inner.language, None);
        }
        inner.vote("German".into(), 0);
        assert_eq!(inner.language.as_deref(), Some("English"));
        assert_eq!(inner.language_code().as_deref(), Some("en"));
        inner.vote("German".into(), 0);
        assert_eq!(inner.language.as_deref(), Some("English"), "locked");
    }

    /// A tagged track: the tag is the transcript's language from the first
    /// decode, over a cached or voted one, and the vote is out of it. An
    /// untagged one (or "und") leaves the vote to decide.
    #[test]
    fn a_tagged_track_is_the_prior_not_the_vote() {
        let mut inner = Inner::default();
        inner.language = Some("Japanese".into());
        inner.tagged(Some("eng"));
        assert_eq!(inner.prior.as_deref(), Some("English"));
        assert_eq!(inner.language.as_deref(), Some("English"));
        assert_eq!(inner.language_code().as_deref(), Some("en"));
        let mut untagged = Inner::default();
        untagged.tagged(Some("und"));
        untagged.tagged(None);
        assert_eq!((untagged.prior, untagged.language), (None, None));
    }

    /// A recognizer whose answers are set per language: what the free decode
    /// names, each language's log-probability, what it writes in a language
    /// (`texts`; "words in <language>" when not set), and every call made.
    struct Fake {
        named: &'static str,
        logprobs: Vec<(&'static str, f32)>,
        texts: Vec<(&'static str, &'static str)>,
        calls: Vec<String>,
    }

    impl Fake {
        fn new(named: &'static str, logprobs: Vec<(&'static str, f32)>) -> Fake {
            Fake { named, logprobs, texts: Vec::new(), calls: Vec::new() }
        }
        fn writing(mut self, language: &'static str, text: &'static str) -> Fake {
            self.texts.push((language, text));
            self
        }
    }

    impl Hearing for Fake {
        fn recognize(&mut self, _audio: &[f32], language: Option<&str>) -> Result<asr::Heard, String> {
            self.calls.push(format!("recognize {language:?}"));
            // `named` "": the model names no language.
            let language = language.unwrap_or(self.named);
            let text = self.texts.iter().find(|(l, _)| *l == language).map_or_else(|| format!("words in {language}"), |(_, t)| t.to_string());
            Ok(asr::Heard { language: Some(language.to_owned()).filter(|l| !l.is_empty()), text })
        }
        fn language_log_odds(&mut self, _audio: &[f32], other: &str, tagged: &str) -> Result<f32, String> {
            self.calls.push(format!("score {other} {tagged}"));
            let lp = |language: &str| self.logprobs.iter().find(|(l, _)| *l == language).map(|(_, lp)| *lp).ok_or_else(|| format!("no score for {language}"));
            Ok(lp(other)? - lp(tagged)?)
        }
    }

    /// Hears one region as the worker does: a sample of the tag's trial when
    /// the state wants one there, its evidence (if any) to the state; returns
    /// what it shows.
    fn hear_in(inner: &mut Inner, engine: &mut impl Hearing, at_ms: i64) -> asr::Heard {
        let sample = inner.wants_sample(at_ms);
        let heard = hear(engine, &[0.0; 16], inner.language.as_deref(), inner.prior.as_deref(), sample, at_ms).unwrap();
        if let Some(evidence) = &heard.evidence {
            inner.heard(evidence, at_ms);
        }
        heard.shown
    }

    const SURE_JAPANESE: [(&str, f32); 2] = [("Japanese", -0.001), ("English", -8.0)];
    const HESITANT_JAPANESE: [(&str, f32); 2] = [("Japanese", -0.2), ("English", -1.7)];

    /// A region the model names in the tag's language is shown as heard
    /// free, one pass: forcing the language it named decodes the same
    /// (measured on every such region of both replays: Sintel 48 of 48,
    /// Tomb Raider 208 of 208 identical, E:\ml-tools\rillio-rule2\risk).
    #[test]
    fn a_region_named_in_the_tags_language_is_heard_once() {
        for sample in [false, true] {
            let mut agrees = Fake::new("English", vec![]);
            let heard = hear(&mut agrees, &[0.0; 16], Some("English"), Some("English"), sample, 0).unwrap();
            assert_eq!(heard.shown.text, "words in English");
            assert_eq!(agrees.calls, ["recognize None"]);
            assert_eq!(heard.evidence.is_some(), sample, "only a trial sample is evidence");
        }
    }

    /// A region heard as nothing free is not heard again in the tag's
    /// language: forced, the model writes words into it that nobody said
    /// (Sintel, tagged English: 94 of its 157 such regions came out as
    /// "The.", "Music.", "I.", "Yeah."; Tomb Raider: 8 of 43).
    #[test]
    fn a_region_heard_as_nothing_is_not_forced() {
        let mut silence = Fake::new("", vec![]).writing("", "").writing("English", "The.");
        let heard = hear(&mut silence, &[0.0; 16], Some("English"), Some("English"), true, 0).unwrap();
        assert_eq!(heard.shown.text, "");
        assert!(heard.evidence.is_none());
        assert_eq!(silence.calls, ["recognize None"]);
    }

    /// Michael 2026-12-08 liked "Hmm." for a grunt the model named Chinese
    /// over an English track: a wordless region is heard in the tag's
    /// language, neither scored nor evidence.
    #[test]
    fn a_grunt_is_heard_in_the_tags_language() {
        let mut grunt = Fake::new("Chinese", vec![("Chinese", -0.0003), ("English", -7.96)]).writing("Chinese", "嗯。").writing("English", "Hmm.");
        let heard = hear(&mut grunt, &[0.0; 16], Some("English"), Some("English"), false, 0).unwrap();
        assert_eq!((heard.shown.language.as_deref(), heard.shown.text.as_str()), (Some("English"), "Hmm."));
        assert_eq!(grunt.calls, ["recognize None", "recognize Some(\"English\")"]);
    }

    /// A line the model wrote while naming no language (Tomb Raider's
    /// "そんな" at 220.78 s, said "Impossible...": the only such region of 512
    /// in the two replays, real speech) is heard in the track's language,
    /// under a tag or a locked language, and is no evidence; before a vote,
    /// as heard. (Review round 4 P2: showing it as nothing lost that line and
    /// removed nothing; a region heard as nothing is already nothing.)
    #[test]
    fn an_unnamed_line_is_heard_in_the_tracks_language() {
        for (language, prior, sample) in [(Some("Japanese"), Some("Japanese"), true), (Some("Japanese"), None, false)] {
            let mut unnamed = Fake::new("", vec![]).writing("", "そんな").writing("Japanese", "そんな。");
            let heard = hear(&mut unnamed, &[0.0; 16], language, prior, sample, 220_780).unwrap();
            assert_eq!((heard.shown.language.as_deref(), heard.shown.text.as_str()), (Some("Japanese"), "そんな。"), "{language:?} {prior:?}");
            assert!(heard.evidence.is_none(), "{language:?} {prior:?}");
            assert_eq!(unnamed.calls, ["recognize None", "recognize Some(\"Japanese\")"], "{language:?} {prior:?}");
        }
        let mut unnamed = Fake::new("", vec![]).writing("", "そんな");
        let heard = hear(&mut unnamed, &[0.0; 16], None, None, false, 220_780).unwrap();
        assert_eq!((heard.shown.language.as_deref(), heard.shown.text.as_str()), (None, "そんな"), "before a vote");
    }

    /// Rule 2, and Michael 2026-12-08 on lines in another language: "lets
    /// make it a setting, lets show them its interesting". A region the
    /// model is sure is another language, with words in it, shows as heard
    /// free, in its own language: no second pass (forcing the track's
    /// language on such regions gave English on only 24% of a Japanese
    /// episode's dialogue and "Sundae, you." of a song,
    /// E:\ml-tools\rillio-xlate). Whether the viewer sees it is their
    /// setting, laid out on the web by the sentence's `language`. A region
    /// the model hesitates on is heard in the tag's language (the prior's
    /// odds, [`other_language_stands`]).
    #[test]
    fn another_language_with_words_shows_as_heard() {
        let mut sure = Fake::new("Japanese", SURE_JAPANESE.to_vec());
        let heard = hear(&mut sure, &[0.0; 16], Some("English"), Some("English"), false, 0).unwrap();
        assert_eq!((heard.shown.language.as_deref(), heard.shown.text.as_str()), (Some("Japanese"), "words in Japanese"));
        assert_eq!(sure.calls, ["recognize None", "score Japanese English"]);
        let mut hesitant = Fake::new("Japanese", HESITANT_JAPANESE.to_vec());
        let heard = hear(&mut hesitant, &[0.0; 16], Some("English"), Some("English"), false, 0).unwrap();
        assert_eq!((heard.shown.language.as_deref(), heard.shown.text.as_str()), (Some("English"), "words in English"));
        assert_eq!(hesitant.calls, ["recognize None", "score Japanese English", "recognize Some(\"English\")"]);
    }

    /// A sample of the tag's trial is evidence: the model's own language
    /// when it is sure of it over the tag ([`other_language_stands`]), the
    /// tag's when it hesitates; scored for both languages in one pass
    /// (review 0.1.55 P2-2). It shows what any region would.
    #[test]
    fn a_trial_sample_is_evidence_and_shows_what_any_region_would() {
        let sample = |engine: &mut Fake| hear(engine, &[0.0; 16], Some("English"), Some("English"), true, 0).unwrap();
        // Japanese at odds e^1.5 (about 4.5 to 1): under the bar, evidence
        // for the tag.
        let mut hesitates = Fake::new("Japanese", HESITANT_JAPANESE.to_vec());
        let heard = sample(&mut hesitates);
        assert_eq!(heard.evidence.unwrap().language.as_deref(), Some("English"));
        assert_eq!(heard.shown.text, "words in English");
        // Sure of Japanese (odds e^8): evidence against the tag.
        let mut sure = Fake::new("Japanese", SURE_JAPANESE.to_vec());
        let heard = sample(&mut sure);
        assert_eq!(heard.evidence.unwrap().language.as_deref(), Some("Japanese"));
        assert_eq!(heard.shown.text, "words in Japanese");
        assert!(other_language_stands(OTHER_LANGUAGE_LOG_ODDS as f32 + 0.01));
        assert!(!other_language_stands(OTHER_LANGUAGE_LOG_ODDS as f32 - 0.01));
    }

    /// The bar another language must clear is the measured gap between the
    /// model's wrong languages and its genuine ones (NeuraWeave R2.6), not
    /// odds of 100 (ln 4.61), which let mishearings stand. The Tomb Raider
    /// replay's (log-odds over Japanese, the track's): "开。" at 6.23 (said:
    /// "Follow me."), "난초" at 4.78, "Yeah." at 4.61 and a song misheard as
    /// Korean at 5.65 are heard in the track's language; real speech in
    /// another language sits at a median of 15.6 and stands.
    #[test]
    fn the_bar_for_another_language_is_the_measured_gap() {
        for misheard in [6.23_f32, 4.78, 4.606, 5.65] {
            assert!(!other_language_stands(misheard), "{misheard} stands");
        }
        assert!(other_language_stands(15.6));
        let mut kai = Fake::new("Chinese", vec![("Chinese", -0.002), ("Japanese", -6.232)]).writing("Chinese", "开。").writing("Japanese", "こい。");
        let heard = hear(&mut kai, &[0.0; 16], Some("Japanese"), Some("Japanese"), false, 634_920).unwrap();
        assert_eq!((heard.shown.language.as_deref(), heard.shown.text.as_str()), (Some("Japanese"), "こい。"));
    }

    /// Rule 2 (Michael 2026-12-08: "we know when the model is too sure and
    /// we should handle it on our own"), now for the evidence alone: a
    /// wordless region is never evidence for or against the tag. The model
    /// is surest of a grunt: on Sintel (English, tagged English) it named
    /// "嗯。" Chinese at log-odds up to 7.96, past the bar for another language
    /// ([`OTHER_LANGUAGE_LOG_ODDS`], 7).
    /// Such a sample is not scored, counts for nothing, and is shown as heard
    /// in the tag's language ("Hmm.").
    #[test]
    fn a_wordless_sample_is_no_evidence() {
        for grunt in ["嗯。", "啊哈。", "嗯嗯！", "啊，呃。"] {
            let mut engine = Fake::new("Chinese", vec![("Chinese", -0.0003), ("English", -7.96)]).writing("Chinese", grunt).writing("English", "Hmm.");
            let heard = hear(&mut engine, &[0.0; 16], Some("English"), Some("English"), true, 0).unwrap();
            assert!(heard.evidence.is_none(), "{grunt:?} is evidence");
            assert_eq!(heard.shown.text, "Hmm.", "{grunt:?}");
            assert_eq!(engine.calls, ["recognize None", "recognize Some(\"English\")"], "{grunt:?}: not scored");
        }
    }

    /// Rule 2: grunts never overrule a tag. An English film whose grunts the
    /// model is sure are Chinese, one every 20 s for three overrule spans,
    /// keeps its tag and fills no trial slot, whether the region comes
    /// through the worker's way of hearing or its raw text reaches `heard`.
    #[test]
    fn fillers_never_overrule_a_tag() {
        let mut inner = Inner::default();
        inner.tagged(Some("eng"));
        let mut at = 0;
        while at < 3 * TAG_OVERRULE_SPAN_MS {
            let mut grunt = Fake::new("Chinese", vec![("Chinese", -0.0003), ("English", -7.96)]).writing("Chinese", "嗯。").writing("English", "Hmm.");
            hear_in(&mut inner, &mut grunt, at);
            inner.heard(&asr::Heard { language: Some("Chinese".into()), text: "嗯。".into() }, at + 10_000);
            at += 20_000;
        }
        assert_eq!((inner.prior.as_deref(), inner.overruled.as_deref()), (Some("English"), None));
        assert!(inner.trial.is_empty(), "trial {:?}", inner.trial);
    }

    /// A mislabelled track is still caught through the worker's way of
    /// hearing: a Japanese film tagged English, a line every 6 s, is
    /// overruled once the samples against the tag span
    /// `TAG_OVERRULE_SPAN_MS`, and then heard free. Its lines come out in
    /// Japanese before and after.
    #[test]
    fn a_mislabelled_track_is_still_overruled() {
        let mut inner = Inner::default();
        inner.tagged(Some("eng"));
        let mut at = 0;
        while inner.prior.is_some() {
            assert!(at <= TAG_OVERRULE_SPAN_MS + TAG_TRIAL_STEP_MS, "not overruled by {at} ms");
            let mut film = Fake::new("Japanese", SURE_JAPANESE.to_vec());
            assert_eq!(hear_in(&mut inner, &mut film, at).text, "words in Japanese");
            at += 6_000;
        }
        assert!(at > TAG_OVERRULE_SPAN_MS, "overruled at {at} ms, before the span");
        let mut film = Fake::new("Japanese", vec![]);
        assert_eq!(hear_in(&mut inner, &mut film, at).text, "words in Japanese");
    }

    /// A filler line shows in the track's language (Michael 2026-12-08, he
    /// likes the "Hmm." lines; whether the viewer sees them is their setting,
    /// laid out on the web), and on an untagged track as before. It is never
    /// evidence: a wordless region does not vote.
    #[test]
    fn a_filler_line_shows_but_does_not_vote() {
        let mut tagged = Fake::new("English", vec![]).writing("English", "Hmm.");
        assert_eq!(hear(&mut tagged, &[0.0; 16], Some("English"), Some("English"), false, 0).unwrap().shown.text, "Hmm.");
        let mut untagged = Inner::default();
        for i in 0..DETECT_REGIONS as i64 {
            let mut grunt = Fake::new("Chinese", vec![]).writing("Chinese", "嗯。");
            assert_eq!(hear_in(&mut untagged, &mut grunt, i * 1_000).text, "嗯。");
        }
        assert_eq!(untagged.language, None, "grunts are not votes");
        let mut locked = Fake::new("Chinese", vec![]).writing("Chinese", "嗯。").writing("English", "Um.");
        assert_eq!(hear(&mut locked, &[0.0; 16], Some("English"), None, false, 0).unwrap().shown.text, "Um.", "locked");
    }

    /// Review round 2 P2-1 (also on main): once the vote locked an untagged
    /// track's language, every region was forced into it, empty ones too,
    /// and the model wrote words nobody said into them (forced, Sintel's
    /// regions heard as nothing gave "The.", "Music.", "I.": 94 of 157). A
    /// locked language is heard as a tag's is ([`hear_known`]): free first,
    /// nothing shown for nothing heard, one pass for its own language, a
    /// grunt in it, a line the model is sure is another as heard. The vote
    /// is over: no region is evidence.
    #[test]
    fn a_locked_language_is_heard_like_a_tag() {
        let mut inner = Inner { language: Some("English".into()), ..Inner::default() };
        let mut silence = Fake::new("", vec![]).writing("", "").writing("English", "The.");
        assert_eq!(hear_in(&mut inner, &mut silence, 0).text, "");
        assert_eq!(silence.calls, ["recognize None"]);
        let mut agrees = Fake::new("English", vec![]);
        assert_eq!(hear_in(&mut inner, &mut agrees, 1_000).text, "words in English");
        assert_eq!(agrees.calls, ["recognize None"]);
        let mut grunt = Fake::new("Chinese", vec![]).writing("Chinese", "嗯。").writing("English", "Hmm.");
        assert_eq!(hear_in(&mut inner, &mut grunt, 2_000).text, "Hmm.");
        let mut song = Fake::new("Japanese", SURE_JAPANESE.to_vec());
        assert_eq!(hear_in(&mut inner, &mut song, 3_000).text, "words in Japanese");
        let mut hesitant = Fake::new("Japanese", HESITANT_JAPANESE.to_vec());
        assert_eq!(hear_in(&mut inner, &mut hesitant, 4_000).text, "words in English");
        for engine in [Fake::new("English", vec![]), Fake::new("Japanese", SURE_JAPANESE.to_vec())] {
            let mut engine = engine;
            assert!(hear(&mut engine, &[0.0; 16], Some("English"), None, false, 0).unwrap().evidence.is_none(), "locked: no evidence");
        }
        assert_eq!(inner.language.as_deref(), Some("English"));
    }

    /// Review round 4 P3: a wrong vote is undone the way a wrong tag is. An
    /// untagged English film whose opening song locks Japanese (with other
    /// languages hidden, the whole film would hide) puts the locked language
    /// on the same trial: English dialogue the model is sure of overrules it
    /// once the samples against it span `TAG_OVERRULE_SPAN_MS`, and the vote
    /// then locks English, which holds. The worker reads each decode's tag
    /// (none) as it goes.
    #[test]
    fn a_wrong_vote_is_overruled_like_a_wrong_tag() {
        let mut inner = Inner::default();
        for i in 0..DETECT_REGIONS as i64 {
            inner.tagged(None);
            hear_in(&mut inner, &mut Fake::new("Japanese", vec![]), i * 4_000);
        }
        assert_eq!(inner.language.as_deref(), Some("Japanese"), "the opening song locks its language");
        let english = || Fake::new("English", vec![("English", -0.001), ("Japanese", -9.0)]);
        let first = 30_000;
        let mut at = first;
        while inner.overruled.is_none() {
            assert!(at <= first + TAG_OVERRULE_SPAN_MS + TAG_TRIAL_STEP_MS, "not overruled by {at} ms");
            inner.tagged(None);
            assert_eq!(hear_in(&mut inner, &mut english(), at).text, "words in English");
            at += 20_000;
        }
        assert!(at - 20_000 - first >= TAG_OVERRULE_SPAN_MS, "overruled at {at} ms, before the span");
        assert_eq!((inner.overruled.as_deref(), inner.language.as_deref()), (Some("Japanese"), None));
        while inner.language.is_none() {
            assert!(at <= first + 4 * TAG_OVERRULE_SPAN_MS, "no vote by {at} ms");
            inner.tagged(None);
            hear_in(&mut inner, &mut english(), at);
            at += 20_000;
        }
        assert_eq!(inner.language.as_deref(), Some("English"));
        for _ in 0..20 {
            inner.tagged(None);
            hear_in(&mut inner, &mut english(), at);
            at += 20_000;
        }
        assert_eq!((inner.language.as_deref(), inner.overruled.as_deref()), (Some("English"), Some("Japanese")), "a right vote holds");
    }

    /// Review round 5 P2: the stretch that locked a wrong vote must not also
    /// defend it. An untagged English film whose first 120 s are Japanese
    /// (a long opening song or prologue): the vote locks Japanese within
    /// seconds and the first trial samples are still Japanese. A trial that
    /// stops after `TAG_TRIAL_REGIONS` samples held 3 against it and kept
    /// Japanese for the film; a voted language is weighed on its last
    /// `TAG_TRIAL_REGIONS` samples, so English overrules it a few minutes
    /// after it starts, and the vote then locks English.
    #[test]
    fn a_long_opening_does_not_keep_a_wrong_vote() {
        let mut inner = Inner::default();
        let opening_ms = 120_000;
        let mut at = 0;
        while at < opening_ms {
            inner.heard(&said("Japanese"), at);
            at += 5_000;
        }
        assert_eq!(inner.language.as_deref(), Some("Japanese"), "the opening locks its language");
        while inner.overruled.is_none() {
            assert!(at <= opening_ms + TAG_OVERRULE_SPAN_MS + 2 * TAG_TRIAL_STEP_MS, "not overruled by {at} ms");
            inner.heard(&said("English"), at);
            at += 5_000;
        }
        assert!(at - opening_ms > TAG_OVERRULE_SPAN_MS, "overruled at {at} ms, before English spanned {TAG_OVERRULE_SPAN_MS} ms");
        while inner.language.is_none() {
            assert!(at <= opening_ms + 3 * TAG_OVERRULE_SPAN_MS, "no vote by {at} ms");
            inner.heard(&said("English"), at);
            at += 5_000;
        }
        assert_eq!(inner.language.as_deref(), Some("English"));
    }

    /// Review round 5 P2 and round 6 P3: a bilingual film, lines in two
    /// languages in alternating stretches of any length from 1 to 15
    /// minutes, does not flip the vote back and forth. Counted: changes of
    /// the locked language, overrules (a lock lost), and the media time with
    /// nothing locked after the first lock (grunts then show as heard,
    /// "嗯。"). At most one overrule, and nothing locked for at most one
    /// overrule's vote, per film; at most one change per 7 minutes (the
    /// round 5 reviewer's estimate). Measured once a vote is confirmed
    /// (round 6): no change of language for any stretch length, one overrule
    /// and 300 s unlocked with 4-minute stretches (the vote then locks the
    /// same language again), none otherwise; the never-closing window of
    /// round 5 overruled 11 times with them, 3300 s unlocked. Round 7, the
    /// trial spaced from the lock: one overrule (300 s unlocked) with 4- and
    /// with 5-minute stretches, none otherwise; without the re-vote's own
    /// confirmation (see [`Inner::vote`]), 18 with 5-minute ones.
    #[test]
    fn a_bilingual_film_does_not_flip_flop_the_vote() {
        let film_ms: i64 = 3 * 3_600_000;
        let step_ms = 20_000;
        for stretch_ms in (60_000..=900_000).step_by(60_000) {
            let mut inner = Inner::default();
            let (mut switches, mut overrules, mut unlocked_ms) = (0, 0, 0);
            let mut last: Option<String> = None;
            for at in (0..film_ms).step_by(step_ms as usize) {
                let language = if (at / stretch_ms) % 2 == 0 { "Japanese" } else { "English" };
                let was_locked = inner.language.is_some();
                inner.heard(&said(language), at);
                match (inner.language.clone(), &last) {
                    (Some(now), Some(before)) if now != *before => switches += 1,
                    (None, Some(_)) => unlocked_ms += step_ms,
                    _ => {}
                }
                if was_locked && inner.language.is_none() {
                    overrules += 1;
                }
                if inner.language.is_some() {
                    last = inner.language.clone();
                }
            }
            let stretch = format!("stretches of {} s", stretch_ms / 1000);
            assert!(switches * 420_000 <= film_ms, "{switches} switches in {} min, {stretch}", film_ms / 60_000);
            assert!(overrules <= 1, "{overrules} overrules, {stretch}");
            assert!(unlocked_ms <= TAG_OVERRULE_SPAN_MS + DETECT_REGIONS as i64 * TAG_TRIAL_STEP_MS, "{unlocked_ms} ms unlocked, {stretch}");
        }
    }

    /// Review round 6 P2: a voted language its trial confirmed (4 samples
    /// for it after the vote, spanning `TAG_OVERRULE_SPAN_MS`, the evidence
    /// an overrule takes) is no longer weighed: a mostly English untagged
    /// film keeps English through a 7-minute scene in French, and a
    /// 4-minute one, instead of losing its lock for about 14 minutes (grunts
    /// as heard while nothing is locked, English lines forced into French
    /// or hidden while French is).
    #[test]
    fn a_confirmed_vote_holds_through_a_foreign_scene() {
        for scene_ms in [7 * 60_000, 4 * 60_000] {
            let mut inner = Inner::default();
            let scene_at = 10 * 60_000;
            let film_ms = scene_at + scene_ms + 20 * 60_000;
            for at in (0..film_ms).step_by(5_000) {
                let language = if (scene_at..scene_at + scene_ms).contains(&at) { "French" } else { "English" };
                inner.heard(&said(language), at);
                if at >= 60_000 {
                    assert_eq!(inner.language.as_deref(), Some("English"), "at {at} ms, a scene of {scene_ms} ms");
                }
            }
        }
    }

    /// Review round 7 P3-1: a confirmed vote is saved as confirmed, so a
    /// transcript resumed straight into a 7-minute French scene keeps its
    /// English; one saved before this was kept resumes unconfirmed.
    #[test]
    fn a_resumed_vote_stays_confirmed() {
        let mut inner = Inner { key: Some(key("http://127.0.0.1:1/film.mkv", 2)), ..Inner::default() };
        let mut at = 0;
        while inner.prior_trial != PriorTrial::Confirmed {
            assert!(at < 10 * 60_000, "English not confirmed by {at} ms");
            inner.heard(&said("English"), at);
            at += 5_000;
        }
        let (_, cache) = inner.snapshot(&Manifest::embedded()).unwrap();
        let json = serde_json::to_value(&cache).unwrap();
        let mut resumed = Inner::default();
        resumed.restore(serde_json::from_value(json.clone()).unwrap());
        for t in (at..at + 7 * 60_000).step_by(5_000) {
            resumed.tagged(None);
            resumed.heard(&said("French"), t);
            assert_eq!(resumed.language.as_deref(), Some("English"), "at {t} ms after the resume");
        }
        let mut older = json;
        older.as_object_mut().unwrap().remove("unconfirmed").expect("saved");
        let mut resumed = Inner::default();
        resumed.restore(serde_json::from_value(older).unwrap());
        assert_eq!(resumed.prior_trial, PriorTrial::Vote, "saved before it was kept: not confirmed");
    }

    /// Review round 7 P3-2: the vote's lock is the first point its trial is
    /// spaced from, so its first sample comes `TAG_TRIAL_STEP_MS` after the
    /// lock and confirming it takes the 4th, 4 steps (240 s) after it. A
    /// wrong opening of 3.5 minutes (210 s, locked at 20 s) no longer
    /// confirms itself: English then overrules it, and the vote locks
    /// English, confirmed by its own spaced samples. A language heard
    /// throughout is confirmed 240 s after its lock, not before.
    #[test]
    fn a_vote_is_confirmed_four_steps_after_its_lock() {
        let mut inner = Inner::default();
        let opening_ms = 210_000;
        let mut at = 0;
        let mut locked_at = None;
        while at < opening_ms {
            inner.heard(&said("Japanese"), at);
            if inner.language.is_some() && locked_at.is_none() {
                locked_at = Some(at);
            }
            at += 5_000;
        }
        assert_eq!(inner.prior_trial, PriorTrial::Vote, "a {opening_ms} ms opening confirmed itself (locked at {locked_at:?})");
        while inner.language.as_deref() != Some("English") {
            assert!(at <= opening_ms + 3 * TAG_OVERRULE_SPAN_MS, "English not locked by {at} ms");
            inner.heard(&said("English"), at);
            at += 5_000;
        }
        assert_eq!(inner.prior_trial, PriorTrial::Confirmed, "the vote after the overrule, all spaced samples for English, confirms it");
        let mut inner = Inner::default();
        let mut at = 0;
        while inner.language.is_none() {
            inner.heard(&said("English"), at);
            at += 5_000;
        }
        let locked_at = at - 5_000;
        while inner.prior_trial == PriorTrial::Vote {
            inner.heard(&said("English"), at);
            at += 5_000;
        }
        assert!(at - 5_000 - locked_at >= 4 * TAG_TRIAL_STEP_MS, "confirmed at {} ms, locked at {locked_at} ms", at - 5_000);
    }

    /// Review round 2 P3: the language each sentence is sent with is the
    /// very code the track is labelled with, for the same model language
    /// (the web compares the two as they are).
    #[test]
    fn a_sentences_language_is_the_tracks_label_for_the_same_language() {
        let region = Region { audio: (0, 400), speech: (0, 400), onsets: Vec::new() };
        for tag in ["jpn", "eng", "kor", "chi", "yue", "rus"] {
            let mut inner = Inner::default();
            inner.tagged(Some(tag));
            let label = inner.language_code();
            assert!(label.is_some(), "{tag} has no label");
            let sentence = region_sentences("Some words here.", &region, 0, inner.language.as_deref()).remove(0);
            assert_eq!(sentence.language, label, "{tag}");
        }
    }

    fn said(language: &str) -> asr::Heard {
        asr::Heard { language: Some(language.into()), text: "words".into() }
    }

    /// Feeds `inner` one text region per `every_ms` of media time from
    /// `from_ms`, each heard as `language`, `count` of them; returns the
    /// media time after the last.
    fn hear_run(inner: &mut Inner, language: &str, from_ms: i64, every_ms: i64, count: usize) -> i64 {
        let mut at = from_ms;
        for _ in 0..count {
            inner.heard(&said(language), at);
            at += every_ms;
        }
        at
    }

    /// Review 0.1.55 P2-2: a track tagged eng that is really Japanese (mpv
    /// reads whatever the file says) is overruled: the prior is gone for the
    /// track (the next decode's tag does not bring it back), the vote decides
    /// from what comes after, and the transcript is labelled with the
    /// language heard, not the tag's. Review 2 P1-1: not before the regions
    /// against the tag span `TAG_OVERRULE_SPAN_MS` of media time (one every
    /// 6 s here, like dialogue: the first stands at 0 s, the overrule comes
    /// with the region at 180 s, 3 minutes in).
    #[test]
    fn a_tag_its_first_regions_overrule_is_dropped() {
        let mut inner = Inner { key: Some(key("http://127.0.0.1:1/film.mkv", 2)), ..Inner::default() };
        inner.tagged(Some("eng"));
        inner.heard(&asr::Heard { language: Some("English".into()), text: String::new() }, 0);
        let mut at = 0;
        while at < TAG_OVERRULE_SPAN_MS {
            inner.heard(&said("Japanese"), at);
            assert_eq!(inner.prior.as_deref(), Some("English"), "overruled at {at} ms, before the span");
            at += 6_000;
        }
        inner.heard(&said("Japanese"), at);
        assert_eq!(inner.prior, None, "overruled once the regions against span {TAG_OVERRULE_SPAN_MS} ms");
        assert_eq!(inner.language, None, "the vote decides from here");
        inner.tagged(Some("eng"));
        assert_eq!(inner.prior, None, "a later decode's tag does not bring the prior back");
        let locked_at = (at..).step_by(6_000).find(|&t| {
            inner.heard(&said("Japanese"), t);
            inner.language.is_some()
        });
        assert_eq!(inner.language_code().as_deref(), Some("ja"));
        assert!(locked_at.is_some_and(|t| t < at + 6 * TAG_TRIAL_STEP_MS), "locked at {locked_at:?}");
        // A transcript saved after the drop resumes without the tag's prior:
        // the vote's language is the prior, on a trial of its own.
        let (_, cache) = inner.snapshot(&Manifest::embedded()).unwrap();
        let mut resumed = Inner::default();
        resumed.restore(cache);
        resumed.tagged(Some("eng"));
        assert_eq!((resumed.prior.as_deref(), resumed.language_code().as_deref()), (Some("Japanese"), Some("ja")));
    }

    /// Review 2 P1-1: an English dub that opens with a 90 s Japanese song
    /// (10 regions the model is sure are Japanese, so each stands against
    /// the tag) and then speaks English keeps its tag: the song is too short
    /// to overrule it, and the track is English throughout.
    #[test]
    fn an_opening_song_does_not_overrule_a_correct_tag() {
        let mut inner = Inner::default();
        inner.tagged(Some("eng"));
        let at = hear_run(&mut inner, "Japanese", 0, 9_000, 10);
        assert_eq!(inner.prior.as_deref(), Some("English"), "the song alone does not overrule");
        hear_run(&mut inner, "English", at, 9_000, 20);
        assert_eq!((inner.prior.as_deref(), inner.overruled.as_deref()), (Some("English"), None));
        assert_eq!(inner.language_code().as_deref(), Some("en"));
    }

    /// Review 2 P1-1: when a stretch in another language is long enough to
    /// overrule the tag (a 200 s song), the vote that follows is not taken
    /// from what is left of that stretch: its regions are spaced like the
    /// trial's, after it. Here the song ends at 200 s and English follows.
    #[test]
    fn the_vote_after_an_overrule_is_not_the_stretch_that_overruled() {
        let mut inner = Inner::default();
        inner.tagged(Some("eng"));
        let at = hear_run(&mut inner, "Japanese", 0, 5_000, 40);
        assert_eq!(inner.overruled.as_deref(), Some("English"), "a song longer than the span overrules");
        hear_run(&mut inner, "English", at, 5_000, 120);
        assert_eq!(inner.language_code().as_deref(), Some("en"));
    }

    /// Review 0.1.55 round 2 P3-4: a region that gives no line (the model's
    /// "♪" for an instrumental, with no language or with one) is neither a
    /// sample of the tag's trial nor a vote. Unnamed ones used to fill trial
    /// slots that never count against the tag, so two of them kept a
    /// mislabelled tag for the session.
    #[test]
    fn regions_without_lines_or_a_language_are_not_samples() {
        let mut inner = Inner::default();
        inner.tagged(Some("eng"));
        let unnamed = asr::Heard { language: None, text: "♪".into() };
        let notes = asr::Heard { language: Some("Japanese".into()), text: "♪ ♪".into() };
        inner.heard(&unnamed, 0);
        inner.heard(&unnamed, TAG_TRIAL_STEP_MS);
        inner.heard(&notes, 2 * TAG_TRIAL_STEP_MS);
        for i in 3..7 {
            inner.heard(&said("Japanese"), i * TAG_TRIAL_STEP_MS);
        }
        assert_eq!((inner.overruled.as_deref(), inner.trial.len()), (Some("English"), 4), "trial {:?}", inner.trial);

        let mut untagged = Inner::default();
        for i in 0..DETECT_REGIONS as i64 {
            untagged.heard(&notes, i * 1_000);
        }
        assert_eq!(untagged.language, None, "\"♪ ♪\" is not a vote");
        hear_run(&mut untagged, "English", 10_000, 1_000, DETECT_REGIONS);
        assert_eq!(untagged.language_code().as_deref(), Some("en"));
    }

    /// Rule 2's measure (fillers.rs): a text's words are what is left after
    /// punctuation and its languages' fillers, one per word between spaces
    /// or punctuation, one per character in kana and Han. The fillers here
    /// are whole regions the model named against the track in the replays
    /// (Sintel, Tomb Raider King s01e09) and their spellings.
    #[test]
    fn words_are_what_is_left_after_punctuation_and_fillers() {
        use crate::fillers::words;
        let fillers = [
            ("嗯。", "Chinese"),
            ("哼。", "Chinese"),
            ("啊哈。", "Chinese"),
            ("嗯哼。", "Chinese"),
            ("啊。", "Chinese"),
            ("哇！", "Chinese"),
            ("嗯嗯", "Chinese"),
            ("아.", "Korean"),
            ("えっ？", "Japanese"),
            ("あー", "Japanese"),
            ("ウン", "Japanese"),
            ("うんうん", "Japanese"),
            // What 哼 forced into Japanese came out as (Tomb Raider, 3 of 3).
            ("ふん。", "Japanese"),
            ("フン！", "Japanese"),
            ("Hmm.", "English"),
            ("Hmmmm?!", "English"),
            ("Uh, um...", "English"),
            ("Hahaha!", "English"),
            ("♪ ♪", "Japanese"),
        ];
        for (text, language) in fillers {
            assert_eq!(words(text, &[language]), 0, "{text:?} in {language}");
        }
        assert_eq!(words("Oh, I don't know.", &["English"]), 3);
        assert_eq!(words("あ、そうか。", &["Japanese"]), 3);
        assert_eq!(words("开。", &["Cantonese"]), 1);
        assert_eq!(words("아, 그래 나게.", &["Korean"]), 2);
        // A language without a list counts every word.
        assert_eq!(words("Hmm.", &[]), 1);
    }

    /// Review of rule 2, P1-1: a token is a filler only as ONE filler said
    /// once or over again ("haha", "うんうん"); fillers mixed in one token
    /// only in Han, where each is one character ("啊哈"). Mixed, short
    /// fillers spelled real words ("Mum!" was "m" + "u" + "m"). Real one-word
    /// lines of every language with a list (the review's probe,
    /// E:\ml-tools\rillio-review-rule2).
    #[test]
    fn real_one_word_lines_are_words_in_every_listed_language() {
        use crate::fillers::words;
        let lines = [
            ("English", &["Mum!", "Show!", "Shower.", "Ham.", "Hash.", "Sheer.", "Shah.", "Mower.", "Meh.", "No.", "Oops.", "Hey!"][..]),
            ("Japanese", &["あほ！", "アホ！", "へん！", "ほん。", "うえ！", "あう。", "おう！", "ほお。", "ね。", "はい。"][..]),
            ("Chinese", &["好啊。", "走呀！", "对。"][..]),
            ("Cantonese", &["係。", "唔。", "开。"][..]),
            ("Korean", &["우아!", "네.", "난초"][..]),
            ("Spanish", &["No.", "Sí."][..]),
            ("French", &["Ouais.", "Non."][..]),
            ("German", &["Ja.", "Ach so.", "Nein."][..]),
            ("Portuguese", &["Sim.", "Não."][..]),
            ("Italian", &["Sì.", "No."][..]),
            ("Russian", &["Мама!", "Мам!", "Хам!", "Мох.", "Ого!", "Да."][..]),
        ];
        for (language, texts) in lines {
            for text in texts {
                assert!(words(text, &[language]) >= 1, "{text:?} in {language} counted no word");
            }
        }
        // Review round 2 P3: 唔 is "not" when Cantonese is among the
        // languages, whatever else is (the track's Chinese, the named
        // Cantonese); a filler in Chinese alone.
        assert_eq!(words("唔。", &["Cantonese", "Chinese"]), 1);
        assert_eq!(words("唔。", &["Chinese", "Cantonese"]), 1);
        assert_eq!(words("唔。", &["Chinese"]), 0);
        // Laughs and cries said over again, by name.
        for (text, language) in [("あはは", "Japanese"), ("えへへ", "Japanese"), ("うふふ", "Japanese"), ("うわあああ！", "Japanese"), ("하아...", "Korean"), ("HAHAHA!", "English")] {
            assert_eq!(words(text, &[language]), 0, "{text:?} in {language}");
        }
    }

    /// Review of rule 2, P2-1: an answer is never a filler, whatever the
    /// viewer's setting for fillers: "ええ" (polite yes) is not "え" held,
    /// "ううん" is no. 응 and うん stay fillers: Michael named both (rule 2,
    /// "嗯, うん, 응"), and the official subtitles of Tomb Raider King leave
    /// out every うん the replay heard alone.
    #[test]
    fn answers_are_words() {
        use crate::fillers::words;
        for (text, language) in [
            ("ええ。", "Japanese"),
            ("ううん。", "Japanese"),
            ("まあまあ。", "Japanese"),
            ("Uh-uh.", "English"),
            ("Mm-hmm.", "English"),
            ("Uh-huh.", "English"),
            ("Mhm.", "English"),
            ("Ага.", "Russian"),
            ("угу", "Russian"),
        ] {
            assert_eq!(words(text, &[language]), 1, "{text:?} in {language}");
        }
        assert_eq!(words("응.", &["Korean"]), 0);
        assert_eq!(words("うん。", &["Japanese"]), 0);
        // Review round 2 P3: a held letter in a Latin or Cyrillic answer is
        // the answer; a held kana is not ("えええ" is え held, a gasp).
        for (text, language) in [("Mm-hmmm.", "English"), ("Uh-huhh.", "English"), ("Mhmm.", "English"), ("Mmmhmm.", "English"), ("Угуу.", "Russian"), ("Агаа!", "Russian")] {
            assert_eq!(words(text, &[language]), 1, "{text:?} in {language}");
        }
        assert_eq!(words("えええ。", &["Japanese"]), 0);
        // Review round 4 P3: an answer of parts is one only joined by a
        // hyphen or written as one word; the same sounds apart are
        // hesitations.
        for text in ["Uh, uh.", "Uh. Huh?", "Mm, hmm.", "Uh uh", "Uh huh."] {
            assert_eq!(words(text, &["English"]), 0, "{text:?}");
        }
        for text in ["Uhhuh.", "Uh\u{2010}huh.", "Uh\u{2013}huh.", "Oh, uh-huh."] {
            assert_eq!(words(text, &["English"]), 1, "{text:?}");
        }
    }

    /// Review of rule 2, P2-2 and P3: small kana read as their full size, a
    /// small tsu anywhere is a catch of breath, halfwidth and fullwidth
    /// forms read as their plain ones (NFKC), and the sounds the review
    /// found missing are listed.
    #[test]
    fn spellings_of_fillers_read_as_the_filler() {
        use crate::fillers::words;
        for (text, language) in [
            ("はぁ…", "Japanese"),
            ("へぇ", "Japanese"),
            ("ふぅ。", "Japanese"),
            ("あぁ。", "Japanese"),
            ("えぇ？", "Japanese"),
            ("ひぃ！", "Japanese"),
            ("あっあっ", "Japanese"),
            ("えーっと…", "Japanese"),
            ("ｳﾝ", "Japanese"),
            ("ｱｰ", "Japanese"),
            ("Ｈｍｍ。", "English"),
            ("ちっ", "Japanese"),
            ("くっ", "Japanese"),
            ("ぐっ", "Japanese"),
            ("呜呜。", "Chinese"),
            ("Pfft.", "English"),
            ("흐음...", "Korean"),
            ("후...", "Korean"),
        ] {
            assert_eq!(words(text, &[language]), 0, "{text:?} in {language}");
        }
        // Review round 2 P3: a token of nothing but marks of length and
        // breath is a filler, in any language or none.
        for text in ["ーー", "っ", "ッ！", "〜〜"] {
            assert_eq!(words(text, &["Japanese"]), 0, "{text:?}");
            assert_eq!(words(text, &[]), 0, "{text:?} with no language");
        }
    }

    /// Review of rule 2, P3: whether a sample is wordless is read with the
    /// language the model named AND the track's, and a token all in Han with
    /// the Chinese list too: "Hmm." the model named Chinese on an English
    /// track, or "嗯。" it named Japanese, says nothing of a language.
    #[test]
    fn wordless_evidence_is_read_with_the_named_and_the_tracks_fillers() {
        assert!(!has_words("Hmm.", &["Chinese", "English"]));
        assert!(!has_words("嗯。", &["Japanese"]));
        assert!(!has_words("（笑）", &["Japanese"]), "a fullwidth bracketed marker is not a line");
        let mut inner = Inner::default();
        inner.tagged(Some("eng"));
        inner.heard(&asr::Heard { language: Some("Chinese".into()), text: "Hmm.".into() }, 0);
        inner.heard(&asr::Heard { language: Some("Japanese".into()), text: "嗯。".into() }, TAG_TRIAL_STEP_MS);
        assert!(inner.trial.is_empty(), "trial {:?}", inner.trial);
    }

    /// The tag holds when it is not overruled by a clear majority of its
    /// trial (here 3 of 5, a minute apart, in Japanese on an English track);
    /// later regions do not reopen the trial.
    #[test]
    fn a_tag_that_holds_its_first_regions_stays() {
        let mut inner = Inner::default();
        inner.tagged(Some("eng"));
        for (i, language) in ["Japanese", "English", "Japanese", "Japanese", "English"].into_iter().enumerate() {
            inner.heard(&said(language), i as i64 * TAG_TRIAL_STEP_MS);
        }
        hear_run(&mut inner, "Japanese", 5 * TAG_TRIAL_STEP_MS, 6_000, 100);
        assert_eq!(inner.prior.as_deref(), Some("English"));
        assert_eq!(inner.language_code().as_deref(), Some("en"));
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

    /// A region's text splits at sentence ends, timed by character share.
    #[test]
    fn a_region_becomes_sentences_timed_by_their_share() {
        let lines = sentences_of("Hello there. How are you today? Ok.", 1_000, 4_500, &[]);
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["Hello there.", "How are you today? Ok."]);
        assert_eq!(lines[0].start_ms, 1_000);
        assert_eq!(lines[1].start_ms, lines[0].end_ms);
        assert_eq!(lines[1].end_ms, 4_500);
        assert!(sentences_of("[Music]", 0, 1000, &[]).is_empty());
    }

    /// Michael on 0.1.55: a 232-character sentence on one line ("Way too
    /// much text"). The shell no longer lays anything out: the sentence
    /// leaves whole, spanning its speech and no longer (no reading-time hold
    /// here), with the onsets inside it; the web's layout cuts it into cues
    /// (subtitleLayout.spec.js has the cues this sentence becomes).
    #[test]
    fn a_long_sentence_leaves_whole_with_its_evidence() {
        let text = "I know I don't need to remind you, but once the magic knights decide to enter the fray, they will never stop fighting in order to protect the clover kingdom and its people, even if it means they must put their own lives on the line.";
        let sentences = sentences_of(text, 20_000, 35_000, &[19_000, 24_100, 31_250, 35_000]);
        assert_eq!(sentences, vec![Sentence { start_ms: 20_000, end_ms: 35_000, text: text.into(), onsets: vec![24_100, 31_250], filler: false, language: None }]);
        // A five-character line in an 11 s region is that region's span:
        // how long it shows is the layout's (one second there).
        assert_eq!(sentences_of("Yeah.", 10_000, 21_400, &[]), vec![seg(10_000, 21_400, "Yeah.")]);
    }

    /// "Sometimes the subtitles are showing too soon, sooner than speech"
    /// (2026-12-07). Measured on 24 Common Voice clips with known onsets
    /// (STATUS.md): a region's first cue came a median 202 ms early, the
    /// `PAD_MS` of context the model hears, and a later line in a region
    /// (timed by its share of the characters) up to 2.2 s early. A region's
    /// cues start where its speech starts, and a later line where speech
    /// resumes nearest its share.
    #[test]
    fn cues_start_with_the_speech_not_the_padding() {
        let mut speech = vec![false; 600];
        speech[100..250].fill(true); // "Short one." 1.00-2.50 s
        speech[255..260].fill(true); // after a 50 ms pause: flicker, no onset
        speech[280..285].fill(true); // after a 200 ms pause: an onset
        speech[295..550].fill(true); // the long sentence, after a 100 ms pause
        let regions = regions(&speech);
        // Pauses: 250->255 (50 ms), 260->280 (200 ms, an onset), 285->295 (100 ms, an onset).
        assert_eq!(regions, vec![Region { audio: (80, 570), speech: (100, 550), onsets: vec![280, 295] }]);
        let lines = region_sentences("Short one. And then a much longer sentence follows it here.", &regions[0], 10_000, Some("English"));
        assert_eq!(lines[0].start_ms, 11_000, "the speech's start, not the padding's");
        // By share the second line would start at 11000 + 4500 * 10/59, about
        // 11763; the nearest place speech resumes is 12800.
        assert_eq!(lines[1].start_ms, 12_800);
        assert_eq!(lines[0].end_ms, 12_800);
        assert_eq!(lines[1].end_ms, 15_500);
        // Each carries the onsets strictly inside its own span: 12800 is
        // where the second starts, 12950 is inside it.
        assert_eq!(lines[0].onsets, Vec::<i64>::new());
        assert_eq!(lines[1].onsets, vec![12_950]);
    }

    /// An onset is used once and lines stay in order; one too far from a
    /// line's share leaves it there.
    #[test]
    fn line_onsets_keep_the_lines_in_order() {
        // Shares: 2800 and 5600. 2900 goes to the second line; 3000 is
        // 2600 from the third's share, past ONSET_SNAP_MS.
        let lines = sentences_of("One two three. Four five six. Seven eight nine.", 0, 9_000, &[2_900, 3_000]);
        let starts: Vec<i64> = lines.iter().map(|l| l.start_ms).collect();
        assert_eq!(starts, [0, 2_900, 5_600]);
        let far = sentences_of("One two three. Four five six.", 0, 20_000, &[19_000]);
        assert_eq!(far[1].start_ms, 10_000);
        assert!(lines.windows(2).all(|w| w[0].end_ms == w[1].start_ms));
    }

    /// Review 0.1.55 P2-1: a short line must not take the next line's onset.
    /// Speech 0..10 s, one onset at 6 s where the third sentence starts.
    /// Shares: 0, 4166, 4761. The onset is 1834 ms from "Okay."'s share but
    /// 1239 ms from the third line's, so it is the third line's: "Okay." keeps
    /// its share, and its speech runs to where the next one starts.
    #[test]
    fn a_line_never_takes_a_later_lines_onset() {
        let text = "First sentence is long enough here. Okay. Then the final long sentence goes on and on.";
        let lines = sentences_of(text, 0, 10_000, &[6_000]);
        let starts: Vec<i64> = lines.iter().map(|l| l.start_ms).collect();
        assert_eq!(starts, [0, 4_166, 6_000], "{lines:?}");
        assert!(lines.windows(2).all(|w| w[0].end_ms == w[1].start_ms), "{lines:?}");
        assert!(lines.iter().all(|l| l.onsets.is_empty()), "the onset starts a sentence, it is inside none: {lines:?}");
    }

    /// Michael 2026-12-08: a viewer setting shows or hides sounds like "hmm"
    /// and "uh". The shell keeps every line and marks each sentence that is
    /// fillers alone in the language it was heard in (fillers.rs); the web
    /// only reads the mark, it keeps no list of its own.
    #[test]
    fn a_sentence_of_fillers_alone_is_marked_and_sent_marked() {
        let region = Region { audio: (0, 400), speech: (0, 400), onsets: Vec::new() };
        let marks = |text: &str, language: &str| -> Vec<(String, bool)> {
            region_sentences(text, &region, 0, Some(language)).into_iter().map(|l| (l.text, l.filler)).collect()
        };
        assert_eq!(marks("Hmm. Where are you going?", "English"), [("Hmm.".into(), true), ("Where are you going?".into(), false)]);
        assert_eq!(marks("うーん。行こう。", "Japanese"), [("うーん。".into(), true), ("行こう。".into(), false)]);
        assert_eq!(marks("嗯。", "Chinese"), [("嗯。".into(), true)]);
        // Answers are words, and a filler joined to a word is a line with words.
        assert_eq!(marks("Mm-hmm.", "English"), [("Mm-hmm.".into(), false)]);
        assert_eq!(marks("Oh. Okay.", "English"), [("Oh. Okay.".into(), false)]);
        // What the web receives carries the mark.
        let sent = serde_json::to_value(&region_sentences("Umm. Right here.", &region, 0, Some("English"))).unwrap();
        assert_eq!(sent[0]["filler"], true, "{sent}");
        assert_eq!(sent[1]["filler"], false, "{sent}");
    }

    /// Michael 2026-12-08: lines in another language than the track's are
    /// shown or hidden by the viewer's setting, on the web, with no
    /// recognition again. Each sentence says the language it was heard in,
    /// as the ISO code the track is labelled with (`Event::Segments`), so
    /// the web compares the two as they are.
    #[test]
    fn a_sentence_says_its_language_as_the_tracks_label_does() {
        let region = Region { audio: (0, 400), speech: (0, 400), onsets: Vec::new() };
        let sent = serde_json::to_value(&region_sentences("進んでいる。誰かに。", &region, 0, Some("Japanese"))).unwrap();
        assert_eq!(sent[0]["language"], "ja", "{sent}");
        assert_eq!(sent[1]["language"], "ja", "{sent}");
        let sent = serde_json::to_value(&region_sentences("Hey there.", &region, 0, Some("English"))).unwrap();
        assert_eq!(sent[0]["language"], "en", "{sent}");
        // No language named: none said, and the web does not guess.
        let sent = serde_json::to_value(&region_sentences("Hey there.", &region, 0, None)).unwrap();
        assert_eq!(sent[0]["language"], serde_json::Value::Null, "{sent}");
    }

    fn key(url: &str, aid: u32) -> StreamKey {
        StreamKey { url: url.into(), track: AudioTrack::new(aid).unwrap() }
    }

    /// The streaming server binds a different port every run, so the same
    /// file must hash the same across runs; different files must not collide.
    #[test]
    fn cache_key_follows_the_file_not_the_port() {
        let ih = "0123456789abcdef0123456789abcdef01234567";
        let k = |url: &str| cache_key(&key(url, 1));
        assert_eq!(k(&format!("http://127.0.0.1:11470/{ih}/0")), k(&format!("http://127.0.0.1:49312/{ih}/0")));
        assert_ne!(k(&format!("http://127.0.0.1:11470/{ih}/0")), k(&format!("http://127.0.0.1:11470/{ih}/1")));
        assert_ne!(k("https://a.example/x.mkv"), k("https://b.example/x.mkv"));
        assert_eq!(k("https://a.example/x.mkv"), k("  HTTPS://A.EXAMPLE/x.mkv  "));
        assert_eq!(k("https://a.example/x.mkv").len(), 16);
    }

    /// The 0.1.53 bug's other half: the transcript was keyed by url alone, so
    /// any audio track read the one transcript there was. Each track of a
    /// file has its own file name, stable across ports.
    #[test]
    fn each_audio_track_has_its_own_transcript_file() {
        let ih = "0123456789abcdef0123456789abcdef01234567";
        let english = cache_key(&key(&format!("http://127.0.0.1:11470/{ih}/0"), 1));
        let italian = cache_key(&key(&format!("http://127.0.0.1:11470/{ih}/0"), 2));
        assert_ne!(english, italian);
        assert_eq!(english, cache_key(&key(&format!("http://127.0.0.1:50001/{ih}/0"), 1)));
    }

    fn saved(format: u32, track: Option<u32>) -> Cache {
        Cache {
            format,
            audio_track: track.map(|aid| AudioTrack::new(aid).unwrap()),
            chunk_s: CHUNK_S,
            model: "m".into(),
            segmentation: SEGMENTATION,
            language: Some("Italian".into()),
            overruled: None,
            unconfirmed: true,
            end_chunk: None,
            chunks: BTreeMap::new(),
        }
    }

    /// A transcript saved by 0.1.53 (no format, no track: decoded from the
    /// default track) is rejected, not misread as the viewer's track; a
    /// current one is read only as the track it was made from.
    #[test]
    fn a_saved_transcript_is_only_read_as_its_own_track() {
        let english = AudioTrack::new(1).unwrap();
        let old: Cache = serde_json::from_str(r#"{"chunk_s": 10.0, "model": "m", "segmentation": 1, "language": "Italian", "end_chunk": null, "chunks": {}}"#).unwrap();
        assert!(old.mismatch(english, "m").is_some_and(|why| why.contains("older format")));
        assert_eq!(saved(CACHE_FORMAT, Some(1)).mismatch(english, "m"), None);
        assert_eq!(saved(CACHE_FORMAT, Some(2)).mismatch(english, "m"), Some("another audio track"));
        assert!(saved(CACHE_FORMAT, Some(1)).mismatch(english, "other model").is_some());
        // What is written carries the format and the track, and reads back.
        let mut inner = Inner::default();
        inner.retarget(&key("https://a.example/x.mkv", 1));
        let (k, cache) = inner.snapshot(&Manifest::embedded()).unwrap();
        assert_eq!(k.track, english);
        let back: Cache = serde_json::from_slice(&serde_json::to_vec(&cache).unwrap()).unwrap();
        assert_eq!(back.mismatch(english, &Manifest::embedded().id()), None);
    }

    /// Review 0.1.55 round 2 P3-2: a transcript an earlier build of this
    /// release saved (segmentation 2: overlapping cues, a line on the next
    /// line's onset, a tag dropped by an opening song) is not resumed.
    #[test]
    fn a_transcript_with_the_older_line_timing_is_not_resumed() {
        let english = AudioTrack::new(1).unwrap();
        let older = Cache { segmentation: 2, ..saved(CACHE_FORMAT, Some(1)) };
        assert_eq!(older.mismatch(english, "m"), Some("different chunking, model or segmentation"));
        // Review of rule 2, P3: the segmentation before this build's too.
        let previous = Cache { segmentation: SEGMENTATION - 1, ..saved(CACHE_FORMAT, Some(1)) };
        assert_eq!(previous.mismatch(english, "m"), Some("different chunking, model or segmentation"));
    }

    /// A transcript 0.1.55 saved (segmentation 3: cues already held for
    /// reading time, no onsets) still parses, so the log says why it is not
    /// resumed, and it is not: its lines would be laid out a second time.
    #[test]
    fn a_transcript_of_laid_out_cues_is_not_resumed() {
        let english = AudioTrack::new(1).unwrap();
        let json = format!(
            r#"{{"format": {CACHE_FORMAT}, "audio_track": 1, "chunk_s": 10.0, "model": "m", "segmentation": 3, "language": "English", "end_chunk": null,
                "chunks": {{"0": [{{"startMs": 1000, "endMs": 2200, "text": "Yeah."}}]}}}}"#
        );
        let older: Cache = serde_json::from_str(&json).expect("an older transcript still parses");
        assert_eq!(older.chunks[&0], vec![seg(1000, 2200, "Yeah.")]);
        assert_eq!(older.mismatch(english, "m"), Some("different chunking, model or segmentation"));
    }

    /// Switching the audio track restarts generation for the new track: the
    /// running worker is superseded (it can no longer write), the old lines,
    /// language and vote go, and the next start spawns a worker. The same
    /// track again changes nothing.
    #[test]
    fn switching_the_audio_track_restarts_generation() {
        let url = "https://a.example/x.mkv";
        let mut inner = Inner::default();
        assert!(inner.retarget(&key(url, 2)));
        let first = inner.begin();
        assert!(first.spawn);
        inner.done.insert(0, vec![seg(0, 1000, "Buongiorno.")]);
        for _ in 0..DETECT_REGIONS {
            inner.vote("Italian".into(), 0);
        }
        assert_eq!(inner.language.as_deref(), Some("Italian"));
        inner.votes.push("Italian".into());

        assert!(!inner.retarget(&key(url, 2)), "the same track is not a switch");
        assert_eq!(inner.begin(), Begin { spawn: false, generation: first.generation });

        assert!(inner.retarget(&key(url, 1)));
        assert!(inner.done.is_empty() && inner.language.is_none() && inner.votes.is_empty());
        assert!(current_mut(&mut inner, first.generation).is_none(), "the old worker can no longer write");
        let second = inner.begin();
        assert!(second.spawn && second.generation > first.generation, "a worker for the new track");
        assert!(!inner.finish(first.generation), "the old worker returning late frees nothing");
        assert!(inner.worker_alive);
    }

    /// A track the stream does not have ends the run at once, with the error
    /// (no retries, no other track).
    #[test]
    fn a_missing_audio_track_ends_the_run() {
        let error = format!("{} 4 in this file (its audio tracks: 1 (eng))", crate::autosync::NO_SUCH_TRACK);
        assert_eq!(DecodeFailure::of(&error), DecodeFailure::NoSuchTrack);
        let mut inner = Inner { end_chunk: Some(60), ..Inner::default() };
        assert!(decode_failed(&mut inner, &mut DecodeWatch::default(), 0, DecodeFailure::NoSuchTrack, 0));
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
        assert_eq!(regions(&speech), vec![Region { audio: (30, 250), speech: (50, 230), onsets: vec![170] }]);
        let mut edge = vec![false; 100];
        edge[0..40].fill(true);
        assert_eq!(regions(&edge), vec![Region { audio: (0, 60), speech: (0, 40), onsets: vec![] }]);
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
    /// outside poller can read the process's video memory. Writes the
    /// sentences (JSON, as the web receives them) to `$RILLIO_ASR_OUT` when
    /// set.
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
        // RILLIO_ASR_TAG: the track's language tag ("eng"), as a decode reads it.
        inner.tagged(std::env::var("RILLIO_ASR_TAG").ok().as_deref());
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
            for r in regions(&crate::autosync::speech_bins(span).unwrap()) {
                let (a, b) = r.audio;
                let region: Vec<f32> = span[ms_to_samples(bin_ms(a))..ms_to_samples(bin_ms(b)).min(span.len())].iter().map(|&s| s as f32 / 32768.0).collect();
                voiced += region.len() as f64 / SAMPLE_RATE as f64;
                let at_ms = start_ms + bin_ms(r.speech.0);
                let sample = inner.wants_sample(at_ms);
                let heard = hear(&mut engine, &region, inner.language.clone().as_deref(), inner.prior.clone().as_deref(), sample, at_ms).unwrap();
                let before = (inner.prior.clone(), inner.language.clone());
                if let Some(evidence) = &heard.evidence {
                    inner.heard(evidence, at_ms);
                }
                if (inner.prior.clone(), inner.language.clone()) != before {
                    eprintln!("STATE at {:.2}s: prior {:?} language {:?} overruled {:?}", at_ms as f64 / 1000.0, inner.prior, inner.language, inner.overruled);
                }
                let heard = heard.shown;
                eprintln!("region {:.2}-{:.2}s {:?}: {}", (start_ms + bin_ms(a)) as f64 / 1000.0, (start_ms + bin_ms(b)) as f64 / 1000.0, heard.language, heard.text);
                lines.extend(region_sentences(&heard.text, &r, start_ms, heard.language.as_deref()));
            }
            let took = t.elapsed().as_secs_f64();
            busy += took;
            eprintln!("chunk {chunk}: {:.1}-{:.1}s, {} sentences, {:.0} ms", start_ms as f64 / 1000.0, end_ms as f64 / 1000.0, lines.len(), took * 1000.0);
            out.extend(lines);
        }
        eprintln!(
            "RESULT audio {:.1}s voiced {voiced:.1}s busy {busy:.2}s wall {:.2}s RTF(voiced) {:.3} RTF(audio) {:.3} language {:?} prior {:?} overruled {:?} trial {:?}",
            total_ms as f64 / 1000.0,
            run.elapsed().as_secs_f64(),
            busy / voiced,
            busy / (total_ms as f64 / 1000.0),
            inner.language,
            inner.prior,
            inner.overruled,
            inner.trial,
        );
        if let Ok(path) = std::env::var("RILLIO_ASR_OUT") {
            // The sentences as the web receives them; their cues are the
            // web's layout (node apps/web/src/routes/Player/subtitleLayout.js).
            std::fs::write(path, serde_json::to_vec(&out).unwrap()).unwrap();
        }
        phase("after-recognition");
        drop(engine);
        phase("released");
    }

    /// THE PRIOR'S MEASUREMENT on a real GPU (ignored, through gpu-go): per
    /// clip (one utterance, one region), the language the model names on its
    /// own, its log-probability for the clip's true language, the named one
    /// and the prior, and the evidence [`hear_known`] takes. One TSV row per
    /// clip to `$RILLIO_LANG_OUT`.
    ///   RILLIO_MODELS_DIR=<component-v1> RILLIO_LANG_CLIPS=<path TAB true language per line>
    ///   RILLIO_LANG_PRIOR=English RILLIO_LANG_OUT=<out.tsv>
    ///   cargo test --lib transcribe::tests::language_on_real_clips -- --ignored --nocapture
    #[test]
    #[ignore]
    fn language_on_real_clips() {
        let list = std::fs::read_to_string(std::env::var("RILLIO_LANG_CLIPS").expect("RILLIO_LANG_CLIPS")).unwrap();
        let prior = std::env::var("RILLIO_LANG_PRIOR").expect("RILLIO_LANG_PRIOR");
        let manifest = Manifest::embedded();
        let root = asr::model_root(&std::env::temp_dir(), &manifest);
        assert!(root.dev, "set {}", asr::MODELS_DIR_ENV);
        asr::verify(&manifest, &root.path).unwrap();
        let adapter = asr::pick_adapter(&asr::adapters()).unwrap();
        let mut engine = asr::Engine::load(&adapter, &root.path).unwrap();
        let mut rows = vec!["clip\ttrue\tnamed\tlp_true\tlp_named\tlp_prior\tdecided\ttext\tpair_log_odds".to_owned()];
        for line in list.lines().filter(|l| !l.trim().is_empty()) {
            let (path, truth) = line.split_once('\t').expect("path TAB language");
            let audio = qwen3_asr_gpu::load_wav16k(std::path::Path::new(path)).unwrap();
            let free = engine.recognize(&audio, None).unwrap();
            let named = free.language.clone().unwrap_or_default();
            // One pass for all three (the same name twice is allowed).
            let names: Vec<&str> = [truth, named.as_str(), prior.as_str()].into_iter().filter(|n| !n.is_empty()).collect();
            let scores = engine.language_logprobs(&audio, &names).unwrap();
            let score = |language: &str| names.iter().position(|n| *n == language).map_or(f32::NAN, |i| scores[i]);
            let (lp_true, lp_named, lp_prior) = (score(truth), score(&named), score(&prior));
            // What a trial sample decides on: the pair's log-odds (equal
            // to lp_named - lp_prior when the names part at once).
            let pair = if named.is_empty() { f32::NAN } else { engine.language_log_odds(&audio, &named, &prior).unwrap() };
            let decided = hear_known(&mut engine, &audio, &prior, true, 0).unwrap().evidence.unwrap_or_default();
            let name = std::path::Path::new(path).file_name().unwrap().to_string_lossy().into_owned();
            let row = format!(
                "{name}\t{truth}\t{named}\t{lp_true:.3}\t{lp_named:.3}\t{lp_prior:.3}\t{}\t{}\t{pair:.3}",
                decided.language.unwrap_or_default(),
                decided.text.replace(['\t', '\n'], " ")
            );
            eprintln!("{row}");
            rows.push(row);
        }
        if let Ok(out) = std::env::var("RILLIO_LANG_OUT") {
            std::fs::write(out, rows.join("\n") + "\n").unwrap();
        }
    }

    #[test]
    fn chunk_windows_cover_both_edges_search() {
        assert_eq!(ChunkWindow::of(0), ChunkWindow { nominal_ms: 0, from_ms: 0, to_ms: 13_500 });
        assert_eq!(ChunkWindow::of(3), ChunkWindow { nominal_ms: 30_000, from_ms: 26_500, to_ms: 43_500 });
    }
}
