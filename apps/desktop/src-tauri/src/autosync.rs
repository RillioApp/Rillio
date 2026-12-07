//! Subtitle auto-sync: find the delay that lines an external subtitle track up
//! with the speech actually heard around the current position.
//!
//! The idea is ffsubsync's / alass's, without the alignment machinery: speech
//! and subtitles are both "on/off over time" signals, so the offset between
//! them is where their cross-correlation peaks. Nothing here understands
//! language, and nothing needs the picture.
//!
//! Pipeline (all local, all on one blocking worker thread):
//!   1. decode a window of audio around the position with a SHADOW mpv - the
//!      same second-instance trick as thumbs.rs, but `vid=no` + `ao=pcm`: mpv
//!      writes 16 kHz mono s16 to a WAV as fast as it decodes (`ao_pcm` is
//!      untimed). libmpv carries ffmpeg's decoders, so whatever plays, syncs
//!      (AC3, DTS, TrueHD, opus, ...), and no ffmpeg binary is shipped.
//!   2. mark speech per 20 ms frame with the WebRTC VAD (a GMM over spectral
//!      features, no model file; the detector ffsubsync defaults to), spread
//!      onto a 10 ms grid.
//!   3. build the same grid from the cue intervals and take the Pearson
//!      correlation at every candidate delay in ±30 s. The peak is the delay;
//!      how much it stands out over the runner-up says whether to trust it.
//!
//! The window is anchored at the current position on purpose: drift is not
//! always uniform (a scene cut out of one release, an ad break in another), so
//! the user presses Sync where it is wrong, and the answer is for HERE. More
//! window behind the cursor than ahead, because behind is what the torrent has
//! already downloaded.
//!
//! Scope: external (addon / local file) tracks only. Their cues are parsed by
//! the web renderer and handed over; embedded tracks are timed by mpv, which
//! exposes no cue list - and they are muxed against the video anyway.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use webrtc_vad::{SampleRate, Vad, VadMode};

use crate::mpv::{self, Mpv, MpvEvent};

/// Decode target. 16 kHz is what the VAD (and the speech recognizer) want;
/// mono s16 keeps the WAV tiny. Shared with transcribe.rs.
pub(crate) const SAMPLE_RATE: u32 = 16_000;
/// Correlation grid. 10 ms is finer than anyone can perceive and keeps the
/// search at a few thousand bins. Also transcribe.rs's speech-region grid.
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(crate) const BIN_MS: i64 = 10;
/// WebRTC VAD frame (10/20/30 ms are legal; 20 is its sweet spot).
const VAD_FRAME_MS: i64 = 20;
const VAD_FRAME_SAMPLES: usize = (SAMPLE_RATE as i64 * VAD_FRAME_MS / 1000) as usize;
/// Audio window around the position: mostly behind (already downloaded).
const WINDOW_BEFORE_S: f64 = 40.0;
const WINDOW_AFTER_S: f64 = 20.0;
/// The window is decoded in slices so a torrent that has only part of it
/// still syncs on the part it has: the longest run of decodable slices
/// around the position is used, provided it is at least `MIN_RUN_S` long.
const SLICE_S: f64 = 10.0;
const MIN_RUN_S: f64 = 20.0;
/// Largest delay searched either way. Beyond this the subtitles are for a
/// different cut and no single offset will fix them.
const MAX_SHIFT_MS: i64 = 30_000;
/// The decode must finish inside this (a window in an undownloaded torrent
/// region stalls exactly here; 60 s of audio decodes in ~1-2 s otherwise).
const DECODE_TIMEOUT: Duration = Duration::from_secs(25);
/// Below this share of speech bins there is nothing to align against.
const MIN_SPEECH_FRACTION: f64 = 0.04;
/// Below this share of cue bins (over the shifted range) the track has no
/// lines near here.
const MIN_CUE_FRACTION: f64 = 0.02;
/// A peak correlation under this is noise, whatever its shape.
const MIN_PEAK: f64 = 0.15;
/// The peak must beat the best OTHER candidate (outside `PEAK_EXCLUSION_MS` of
/// it) by this much; equal peaks mean a rhythmic scene, not an answer.
const MIN_MARGIN: f64 = 0.04;
const PEAK_EXCLUSION_MS: i64 = 1_500;
/// Onset refinement (see [`refine_by_onsets`]): how far from the coarse peak
/// to look, how close a cue start must land to a speech onset to count, and
/// the shortest voiced run that counts as an onset (shorter is VAD chatter).
const REFINE_RANGE_MS: i64 = 800;
const ONSET_TOLERANCE_MS: i64 = 150;
const MIN_ONSET_RUN_BINS: usize = 15;
/// Unvoiced gaps up to this long inside a run are closed before onsets are
/// read (a VAD dropout mid-word is not a new word).
const ONSET_GAP_FILL_BINS: usize = 6;
/// Fewer matched cue starts than this and the refinement is not evidence.
const MIN_ONSET_MATCHES: usize = 3;

/// One press of Sync, as the web layer sees it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum Outcome {
    /// A confident match: set the track's delay to `delay_ms`.
    Synced { delay_ms: i64, confidence: f64, margin: f64, speech_fraction: f64 },
    /// The audio window holds (almost) no speech - try another spot.
    NoDialogue { speech_fraction: f64 },
    /// The track has no lines anywhere near the window.
    NoCues,
    /// Speech and lines exist but no offset stands out (music, a rhythmic
    /// scene, subtitles for a different cut).
    Ambiguous { delay_ms: i64, confidence: f64, margin: f64 },
}

/// One sync at a time: a second press while the shadow decodes would spawn a
/// second decoder against the same stream.
static BUSY: AtomicBool = AtomicBool::new(false);

struct BusyGuard;

impl BusyGuard {
    fn acquire() -> Result<Self, String> {
        if BUSY.swap(true, Ordering::AcqRel) {
            return Err("autosync: already running".into());
        }
        Ok(Self)
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

/// One audio track of a stream, by mpv's track id (`aid`, 1-based, per type).
/// It is the identity the player itself selects with: the Audio menu's
/// `EMBEDDED_<aid>` (packages/video ShellVideo) is mpv's `aid` with a prefix.
/// mpv numbers a file's tracks in the demuxer's stream order, so the same
/// file gives the same ids in the player and in a shadow instance; a track
/// the shadow does not have (an external audio file the player loaded) is
/// refused by [`decode_pcm`], never replaced by the default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Deserialize, Serialize)]
#[serde(transparent)]
pub struct AudioTrack(u32);

impl AudioTrack {
    /// A track id from the web layer; mpv's ids start at 1.
    pub fn new(aid: u32) -> Result<Self, String> {
        if aid == 0 {
            return Err("audio track 0 does not exist (mpv numbers tracks from 1)".into());
        }
        Ok(Self(aid))
    }

    pub fn aid(self) -> u32 {
        self.0
    }
}

impl std::fmt::Display for AudioTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Sync the external subtitle track (`cues` = its `[start_ms, end_ms]`
/// intervals, in subtitle time) to the speech around `position_ms` of `url`,
/// heard on `audio_track` (the one the viewer is listening to).
#[tauri::command]
pub async fn subtitles_autosync(
    app: tauri::AppHandle,
    url: String,
    audio_track: u32,
    position_ms: f64,
    cues: Vec<(i64, i64)>,
) -> Result<Outcome, String> {
    let track = AudioTrack::new(audio_track).map_err(|e| format!("autosync: {e}"))?;
    let url = crate::thumbs::resolve_shadow_url(&app, &url)?;
    crate::thumbs::validate_url(&url)?;
    if !position_ms.is_finite() || position_ms < 0.0 {
        return Err(format!("autosync: bad position {position_ms}"));
    }
    if cues.is_empty() {
        return Err("autosync: the track has no cues".into());
    }
    let guard = BusyGuard::acquire()?;
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        run(&url, track, position_ms, &cues)
    })
    .await
    .map_err(|e| format!("autosync: worker died: {e}"))?;
    if let Err(e) = &outcome {
        // The web layer toasts it; the shell log is where it gets diagnosed.
        tracing::warn!("{e}");
    }
    outcome
}

/// The blocking pipeline: decode, detect, correlate.
fn run(url: &str, track: AudioTrack, position_ms: f64, cues: &[(i64, i64)]) -> Result<Outcome, String> {
    let window_start_s = (position_ms / 1000.0 - WINDOW_BEFORE_S).max(0.0);
    let window_end_s = position_ms / 1000.0 + WINDOW_AFTER_S;

    let t0 = Instant::now();
    let (start_s, samples) = decode_available(url, track, window_start_s, window_end_s)?;
    let decoded = t0.elapsed();
    let window_start_ms = (start_s * 1000.0).round() as i64;

    let t1 = Instant::now();
    let speech = speech_bins(&samples)?;
    let outcome = correlate(&speech, window_start_ms, cues);
    tracing::info!(
        "autosync: {:.1}s of audio at {start_s:.1}s decoded in {} ms, {} cues ({}..{} ms), analysed in {} ms -> {outcome:?}",
        samples.len() as f64 / SAMPLE_RATE as f64,
        decoded.as_millis(),
        cues.len(),
        cues.iter().map(|c| c.0).min().unwrap_or(0),
        cues.iter().map(|c| c.1).max().unwrap_or(0),
        t1.elapsed().as_millis(),
    );
    Ok(outcome)
}

/// The window `[from_s, to_s)` in `SLICE_S` slices, keeping the longest run
/// of slices that decode (a slice that fails or comes back short is a region
/// the torrent does not have yet, or the end of the file). Returns the run's
/// start and its samples; an error when no run reaches `MIN_RUN_S`.
fn decode_available(url: &str, track: AudioTrack, from_s: f64, to_s: f64) -> Result<(f64, Vec<i16>), String> {
    let full = (SLICE_S * SAMPLE_RATE as f64) as usize;
    let mut best: Option<(f64, Vec<i16>)> = None;
    let mut run: Option<(f64, Vec<i16>)> = None;
    let mut slice_start = from_s;
    let mut last_error = String::new();
    while slice_start < to_s {
        let length = (to_s - slice_start).min(SLICE_S);
        let decoded = decode_pcm(url, track, slice_start, length);
        if let Err(e) = &decoded {
            // The wrong track is not a region still downloading: no other
            // slice would decode it either.
            if e.starts_with(NO_SUCH_TRACK) {
                return Err(e.clone());
            }
        }
        let complete = decoded.as_ref().map_or(false, |s| s.len() >= (length * SAMPLE_RATE as f64) as usize - full / 100);
        match decoded {
            Ok(samples) if complete => {
                match run.as_mut() {
                    Some((_, acc)) => acc.extend_from_slice(&samples),
                    None => run = Some((slice_start, samples)),
                }
            }
            Ok(samples) => {
                // Short: the file ends inside this slice. Keep what there is
                // and stop looking further.
                match run.as_mut() {
                    Some((_, acc)) => acc.extend_from_slice(&samples),
                    None => run = Some((slice_start, samples)),
                }
                if run.as_ref().map_or(0, |(_, acc)| acc.len()) > best.as_ref().map_or(0, |(_, acc)| acc.len()) {
                    best = run.take();
                }
                break;
            }
            Err(e) => {
                tracing::debug!("autosync: slice at {slice_start:.1}s: {e}");
                last_error = e;
                if run.as_ref().map_or(0, |(_, acc)| acc.len()) > best.as_ref().map_or(0, |(_, acc)| acc.len()) {
                    best = run.take();
                }
                run = None;
            }
        }
        slice_start += SLICE_S;
    }
    if run.as_ref().map_or(0, |(_, acc)| acc.len()) > best.as_ref().map_or(0, |(_, acc)| acc.len()) {
        best = run.take();
    }
    match best {
        Some((start, samples)) if samples.len() >= (MIN_RUN_S * SAMPLE_RATE as f64) as usize => Ok((start, samples)),
        Some((_, samples)) => Err(format!(
            "autosync: only {:.0}s of audio is available around here (need {MIN_RUN_S:.0}s); let it download a little more",
            samples.len() as f64 / SAMPLE_RATE as f64
        )),
        None => Err(format!("autosync: no audio could be decoded around here ({last_error})")),
    }
}

/// [`decode_pcm`]'s error when mpv neither finished nor failed in time:
/// typically a region of the file that is not downloaded yet, not a decode
/// error (the AI subtitles worker tells the two apart by this text).
pub(crate) const DECODE_TIMED_OUT: &str = "autosync: decode timed out (is this part of the file downloaded?)";

/// The start of [`decode_pcm`]'s error when the stream has no audio track by
/// the requested id (or mpv would not select it). Not a region still
/// downloading: retrying cannot help, and nothing falls back to another track.
pub(crate) const NO_SUCH_TRACK: &str = "autosync: no audio track";

/// The shadow's options for decoding `[start_s, start_s + length_s)` of
/// `track` to `wav_path`. Every one is load-bearing (a wrong sample rate is a
/// wrong answer, a missing `aid` decodes whatever track mpv likes best).
fn shadow_options(wav_path: &str, track: AudioTrack, start_s: f64, length_s: f64) -> Vec<(&'static str, String)> {
    [
        ("vo", "null".to_owned()),
        ("vid", "no".to_owned()),
        ("sid", "no".to_owned()),
        // The viewer's track, by the id the player selects it with. Never
        // "auto": mpv's own pick is the file's default track, which is how
        // AI subtitles came out in Italian under English audio (0.1.53).
        ("aid", track.to_string()),
        // Only the file's own tracks: an external audio file would be
        // numbered after them and make the ids mean something else.
        ("audio-file-auto", "no".to_owned()),
        ("ao", "pcm".to_owned()),
        ("ao-pcm-file", wav_path.to_owned()),
        ("ao-pcm-waveheader", "yes".to_owned()),
        ("audio-samplerate", "16000".to_owned()),
        ("audio-channels", "mono".to_owned()),
        ("audio-format", "s16".to_owned()),
        ("start", format!("{start_s:.3}")),
        ("length", format!("{length_s:.3}")),
        // An exact start matters here (a keyframe-imprecise one would
        // shift the whole window and land in the answer).
        ("hr-seek", "yes".to_owned()),
        // Paused until FILE_LOADED, when the selected track is checked
        // against the request before a single sample is written.
        ("pause", "yes".to_owned()),
        ("keep-open", "no".to_owned()),
        ("idle", "yes".to_owned()),
        ("gapless-audio", "no".to_owned()),
        ("audio-pitch-correction", "no".to_owned()),
        ("config", "no".to_owned()),
        ("load-scripts", "no".to_owned()),
        ("ytdl", "no".to_owned()),
        ("osc", "no".to_owned()),
        ("cache", "yes".to_owned()),
        ("demuxer-max-bytes", "64MiB".to_owned()),
    ]
    .into()
}

/// The requested track as the shadow's `track-list` (mpv's JSON) shows it
/// once the file is loaded: its description when it is there AND selected,
/// otherwise the [`NO_SUCH_TRACK`] error naming the audio tracks that are.
fn selected_audio_track(track_list: &str, track: AudioTrack) -> Result<String, String> {
    let tracks: Vec<serde_json::Value> =
        serde_json::from_str(track_list).map_err(|e| format!("autosync: track-list is not a JSON list ({e})"))?;
    let audio: Vec<&serde_json::Value> = tracks.iter().filter(|t| t["type"] == "audio").collect();
    let describe = |t: &serde_json::Value| {
        let text = |key: &str| t[key].as_str().map(str::to_owned);
        format!(
            "{} ({}{})",
            t["id"],
            text("lang").unwrap_or_else(|| "no language".into()),
            text("title").map(|title| format!(", {title}")).unwrap_or_default()
        )
    };
    match audio.iter().find(|t| t["id"].as_u64() == Some(track.aid() as u64)) {
        Some(t) if t["selected"] == true => Ok(describe(t)),
        Some(t) => Err(format!("{NO_SUCH_TRACK} {track} selected: mpv listed {} but did not select it", describe(t))),
        None => Err(format!(
            "{NO_SUCH_TRACK} {track} in this file (its audio tracks: {})",
            if audio.is_empty() { "none".to_owned() } else { audio.iter().map(|t| describe(t)).collect::<Vec<_>>().join(", ") }
        )),
    }
}

/// [`selected_audio_track`] on what mpv answered for `track-list`. No answer is
/// a failed read and says so (the file may well have the track): it is never
/// taken for an empty list.
fn audio_track_from(track_list: Option<String>, track: AudioTrack) -> Result<String, String> {
    let list = track_list.ok_or_else(|| format!("autosync: could not read track-list to confirm audio track {track}"))?;
    selected_audio_track(&list, track)
}

/// The language `track` is tagged with in mpv's `track-list` (its `lang`), if
/// it carries one.
fn track_tag(track_list: &str, track: AudioTrack) -> Option<String> {
    let tracks: Vec<serde_json::Value> = serde_json::from_str(track_list).ok()?;
    tracks
        .iter()
        .find(|t| t["type"] == "audio" && t["id"].as_u64() == Some(track.aid() as u64))
        .and_then(|t| t["lang"].as_str())
        .map(str::to_owned)
}

/// What [`decode_pcm_tagged`] decoded: 16 kHz mono samples, and the language
/// the track is tagged with in the file (mpv's `lang`), when it has one.
pub(crate) struct Decoded {
    pub samples: Vec<i16>,
    pub tag: Option<String>,
}

/// [`decode_pcm_tagged`] without the tag.
pub(crate) fn decode_pcm(url: &str, track: AudioTrack, start_s: f64, length_s: f64) -> Result<Vec<i16>, String> {
    decode_pcm_tagged(url, track, start_s, length_s).map(|decoded| decoded.samples)
}

/// Decode `[start_s, start_s + length_s)` of `url`'s audio `track` to 16 kHz
/// mono s16 through a shadow mpv writing a WAV. Synchronous; returns once mpv
/// reports END_FILE (the pcm ao is untimed, so this runs at decode speed, not
/// playback speed). A track the file does not have fails with
/// [`NO_SUCH_TRACK`]; there is no default to fall back to.
pub(crate) fn decode_pcm_tagged(url: &str, track: AudioTrack, start_s: f64, length_s: f64) -> Result<Decoded, String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let wav = std::env::temp_dir().join(format!("rillio-autosync-{nanos}.wav"));
    let wav_path = wav.to_string_lossy().to_string();

    let result = (|| {
        let mpv = Mpv::load(&mpv::default_dll_path())?;
        for (name, value) in shadow_options(&wav_path, track, start_s, length_s) {
            // An option this libmpv refuses is a failure, not a warning.
            mpv.set_option(name, &value)
                .map_err(|e| format!("autosync: mpv option {name}={value}: {e}"))?;
        }
        mpv.initialize().map_err(|e| format!("autosync: mpv init: {e}"))?;
        mpv.command(&["loadfile", url]).map_err(|e| format!("autosync: loadfile: {e}"))?;

        let deadline = Instant::now() + DECODE_TIMEOUT;
        let mut checked = false;
        let mut tag = None;
        loop {
            match mpv.wait_event(0.5) {
                MpvEvent::FileLoaded => {
                    let track_list = mpv.get_property_string("track-list");
                    tag = track_list.as_deref().and_then(|list| track_tag(list, track));
                    let heard = audio_track_from(track_list, track)?;
                    tracing::debug!("autosync: decoding audio track {heard} from {start_s:.1}s");
                    checked = true;
                    mpv.set_property("pause", "no").map_err(|e| format!("autosync: unpause: {e}"))?;
                }
                MpvEvent::EndFile { reason, error, .. } => {
                    // mpv_end_file_reason: 0 EOF, 2 STOP, 3 QUIT, 4 ERROR, 5 REDIRECT.
                    if reason == 4 {
                        return Err(format!("autosync: decode failed: {}", mpv.error_string(error)));
                    }
                    if !checked {
                        return Err("autosync: the file ended before it loaded".into());
                    }
                    break;
                }
                MpvEvent::Shutdown => return Err("autosync: mpv shut down mid-decode".into()),
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err(DECODE_TIMED_OUT.into());
            }
        }
        // Destroying the instance closes the ao, which is what finalises the
        // WAV header; read only after that.
        drop(mpv);
        let bytes = std::fs::read(&wav).map_err(|e| format!("autosync: reading {wav_path}: {e}"))?;
        Ok(Decoded { samples: parse_wav_s16_mono(&bytes)?, tag })
    })();
    let _ = std::fs::remove_file(&wav);
    result
}

/// Minimal RIFF/WAVE reader for exactly what the shadow writes: PCM, mono,
/// 16-bit, [`SAMPLE_RATE`]. Anything else is a bug upstream and fails loud.
fn parse_wav_s16_mono(bytes: &[u8]) -> Result<Vec<i16>, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(format!("autosync: not a WAV ({} bytes)", bytes.len()));
    }
    let u16_at = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    let mut pos = 12;
    let mut format_ok = false;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let declared = u32_at(pos + 4) as usize;
        let body = pos + 8;
        match id {
            b"fmt " => {
                if body + 16 > bytes.len() {
                    return Err("autosync: truncated fmt chunk".into());
                }
                let (tag, channels, rate, bits) =
                    (u16_at(body), u16_at(body + 2), u32_at(body + 4), u16_at(body + 14));
                // mpv's ao_pcm writes WAVE_FORMAT_EXTENSIBLE (0xFFFE), whose
                // real format is the first two bytes of the sub-format GUID
                // at offset 24 of the chunk; plain PCM (1) is accepted too.
                let pcm = match tag {
                    1 => true,
                    0xFFFE => declared >= 26 && body + 26 <= bytes.len() && u16_at(body + 24) == 1,
                    _ => false,
                };
                if !pcm || channels != 1 || rate != SAMPLE_RATE || bits != 16 {
                    return Err(format!(
                        "autosync: unexpected WAV format tag={tag:#x} ch={channels} rate={rate} bits={bits}"
                    ));
                }
                format_ok = true;
            }
            b"data" => {
                if !format_ok {
                    return Err("autosync: data chunk before fmt".into());
                }
                // A writer that could not seek back leaves 0 (or 0xFFFFFFFF)
                // in the size field; the samples still run to the end of file.
                let available = bytes.len() - body;
                let len = if declared == 0 || declared > available { available } else { declared };
                return Ok(bytes[body..body + len / 2 * 2]
                    .chunks_exact(2)
                    .map(|c| i16::from_le_bytes([c[0], c[1]]))
                    .collect());
            }
            _ => {}
        }
        // Chunks are word-aligned; a bogus size past the end stops the walk.
        pos = body.saturating_add(declared.saturating_add(declared & 1));
    }
    Err("autosync: WAV has no data chunk".into())
}

/// Speech flags on the 10 ms grid, from the VAD's 20 ms verdicts.
pub(crate) fn speech_bins(samples: &[i16]) -> Result<Vec<bool>, String> {
    let mut vad = Vad::new_with_rate_and_mode(SampleRate::Rate16kHz, VadMode::Aggressive);
    let per_frame = (VAD_FRAME_MS / BIN_MS) as usize;
    let mut bins = Vec::with_capacity(samples.len() / VAD_FRAME_SAMPLES * per_frame);
    for frame in samples.chunks_exact(VAD_FRAME_SAMPLES) {
        let voiced = vad
            .is_voice_segment(frame)
            .map_err(|_| "autosync: VAD rejected a frame".to_string())?;
        bins.extend(std::iter::repeat(voiced).take(per_frame));
    }
    Ok(bins)
}

/// The pure half: `speech[i]` covers video time `window_start_ms + i*BIN_MS`;
/// `cues` are subtitle-time intervals. A cue is shown at video time `v` when it
/// covers `v - delay` (the renderer's rule), so candidate delay `d` scores the
/// correlation of `speech[i]` against `cue(window_start + i*BIN - d)`.
fn correlate(speech: &[bool], window_start_ms: i64, cues: &[(i64, i64)]) -> Outcome {
    let n = speech.len();
    let speech_count = speech.iter().filter(|&&s| s).count();
    let speech_fraction = speech_count as f64 / n.max(1) as f64;
    if n == 0 || speech_fraction < MIN_SPEECH_FRACTION {
        return Outcome::NoDialogue { speech_fraction };
    }

    // Cue grid over subtitle time [window_start - MAX_SHIFT, window_end + MAX_SHIFT).
    let shift_bins = (MAX_SHIFT_MS / BIN_MS) as usize;
    let m = n + 2 * shift_bins;
    let grid_start = window_start_ms - MAX_SHIFT_MS;
    let mut cue_grid = vec![false; m];
    for &(start, end) in cues {
        if end <= start {
            continue;
        }
        let lo = ((start - grid_start) / BIN_MS).max(0);
        let hi = ((end - grid_start + BIN_MS - 1) / BIN_MS).min(m as i64);
        if lo < hi {
            cue_grid[lo as usize..hi as usize].iter_mut().for_each(|b| *b = true);
        }
    }
    let cue_fraction = cue_grid.iter().filter(|&&c| c).count() as f64 / m as f64;
    if cue_fraction < MIN_CUE_FRACTION {
        return Outcome::NoCues;
    }

    // Pearson r per shift. Speech is mean-centred once (so its dot with the
    // 0/1 cue slice is already the covariance numerator); the cue slice's
    // variance comes from a prefix count.
    let mean_a = speech_fraction;
    let a: Vec<f64> = speech.iter().map(|&s| if s { 1.0 - mean_a } else { -mean_a }).collect();
    let var_a: f64 = a.iter().map(|x| x * x).sum();
    let mut prefix = vec![0usize; m + 1];
    for (i, &c) in cue_grid.iter().enumerate() {
        prefix[i + 1] = prefix[i] + c as usize;
    }

    // Shift s (grid offset) corresponds to delay d = MAX_SHIFT - s*BIN:
    // cue index for speech bin i is i + s, and grid index 0 is subtitle time
    // window_start - MAX_SHIFT, i.e. delay +MAX_SHIFT at s = 0.
    let scores: Vec<f64> = (0..=2 * shift_bins)
        .map(|s| {
            let ones = (prefix[s + n] - prefix[s]) as f64;
            let var_c = ones - ones * ones / n as f64;
            if var_c <= 0.0 || var_a <= 0.0 {
                return 0.0;
            }
            let dot: f64 = (0..n).filter(|&i| cue_grid[i + s]).map(|i| a[i]).sum();
            dot / (var_a * var_c).sqrt()
        })
        .collect();

    let (best_shift, &peak) = scores
        .iter()
        .enumerate()
        .max_by(|x, y| x.1.total_cmp(y.1))
        .expect("scores is non-empty");
    let delay_ms = MAX_SHIFT_MS - best_shift as i64 * BIN_MS;
    let exclusion = (PEAK_EXCLUSION_MS / BIN_MS) as usize;
    let runner_up = scores
        .iter()
        .enumerate()
        .filter(|(s, _)| s.abs_diff(best_shift) > exclusion)
        .map(|(_, &v)| v)
        .fold(f64::NEG_INFINITY, f64::max);
    let margin = if runner_up.is_finite() { peak - runner_up } else { peak };

    if peak < MIN_PEAK || margin < MIN_MARGIN {
        Outcome::Ambiguous { delay_ms, confidence: peak, margin }
    } else {
        let delay_ms = refine_by_onsets(speech, window_start_ms, cues, delay_ms);
        Outcome::Synced { delay_ms, confidence: peak, margin, speech_fraction }
    }
}

/// Cue starts against speech onsets, around the coarse answer.
///
/// Interval overlap finds the offset only to within the cue's slack: subtitles
/// stay up past the last word (and often come up a touch early), so the
/// overlap score is a plateau as wide as that slack and noise picks an edge
/// of it. Subtitle STARTS, though, sit on the first word. Within
/// `REFINE_RANGE_MS` of the coarse peak, the delay that lands the most cue
/// starts on a speech onset is the one the viewer wants; ties go to the
/// candidate nearest the coarse answer.
fn refine_by_onsets(speech: &[bool], window_start_ms: i64, cues: &[(i64, i64)], coarse_ms: i64) -> i64 {
    // Close short dropouts so a word reads as one run, then take the first
    // bin of every run long enough to be a word, not a click.
    let mut filled = speech.to_vec();
    let mut i = 0;
    while i < filled.len() {
        if !filled[i] {
            let gap_start = i;
            while i < filled.len() && !filled[i] {
                i += 1;
            }
            let inside = gap_start > 0 && i < filled.len();
            if inside && i - gap_start <= ONSET_GAP_FILL_BINS {
                filled[gap_start..i].iter_mut().for_each(|b| *b = true);
            }
        } else {
            i += 1;
        }
    }
    let mut onsets: Vec<i64> = Vec::new();
    let mut i = 0;
    while i < filled.len() {
        if filled[i] {
            let run_start = i;
            while i < filled.len() && filled[i] {
                i += 1;
            }
            if i - run_start >= MIN_ONSET_RUN_BINS {
                onsets.push(window_start_ms + run_start as i64 * BIN_MS);
            }
        } else {
            i += 1;
        }
    }
    if onsets.is_empty() {
        return coarse_ms;
    }
    let window_end_ms = window_start_ms + speech.len() as i64 * BIN_MS;
    // Cue starts that can land inside the window for some candidate delay.
    let starts: Vec<i64> = cues
        .iter()
        .filter(|(s, e)| e > s)
        .map(|&(s, _)| s)
        .filter(|&s| {
            s + coarse_ms + REFINE_RANGE_MS >= window_start_ms && s + coarse_ms - REFINE_RANGE_MS < window_end_ms
        })
        .collect();
    if starts.is_empty() {
        return coarse_ms;
    }
    // Distance from a cue start (in video time) to the nearest onset.
    let onset_gap = |video_ms: i64| -> i64 {
        let idx = onsets.partition_point(|&o| o < video_ms);
        let after = onsets.get(idx).map(|&o| o - video_ms);
        let before = idx.checked_sub(1).map(|j| video_ms - onsets[j]);
        [after, before].into_iter().flatten().min().unwrap_or(i64::MAX)
    };
    // Triangular score: a start exactly on an onset is worth the full
    // tolerance, one at the tolerance edge nothing, so the exact alignment
    // beats every near-miss instead of tying with it.
    let score_at = |d: i64| -> (i64, usize) {
        starts.iter().fold((0, 0), |(score, matched), &s| {
            let gap = onset_gap(s + d);
            if gap <= ONSET_TOLERANCE_MS {
                (score + ONSET_TOLERANCE_MS - gap, matched + 1)
            } else {
                (score, matched)
            }
        })
    };
    let mut best = (coarse_ms, score_at(coarse_ms));
    let steps = REFINE_RANGE_MS / BIN_MS;
    for k in -steps..=steps {
        let d = coarse_ms + k * BIN_MS;
        let (score, matched) = score_at(d);
        let closer = (d - coarse_ms).abs() < (best.0 - coarse_ms).abs();
        if score > best.1 .0 || (score == best.1 .0 && closer) {
            best = (d, (score, matched));
        }
    }
    if best.1 .1 < MIN_ONSET_MATCHES {
        return coarse_ms;
    }
    best.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic xorshift so the "random" scene is the same every run.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// A 60 s window of conversational speech: utterances of 0.6-3 s with
    /// pauses of 0.3-4 s, as ms intervals in VIDEO time from `start`.
    fn dialogue(rng: &mut Rng, start: i64, len: i64) -> Vec<(i64, i64)> {
        let mut out = Vec::new();
        let mut t = start + rng.below(1500) as i64;
        while t < start + len {
            let dur = 600 + rng.below(2400) as i64;
            out.push((t, (t + dur).min(start + len)));
            t += dur + 300 + rng.below(3700) as i64;
        }
        out
    }

    fn grid(intervals: &[(i64, i64)], start: i64, n: usize) -> Vec<bool> {
        let mut g = vec![false; n];
        for &(a, b) in intervals {
            for i in 0..n {
                let t = start + i as i64 * BIN_MS;
                if t >= a && t < b {
                    g[i] = true;
                }
            }
        }
        g
    }

    const WINDOW_START: i64 = 600_000;
    const WINDOW_LEN: i64 = 60_000;
    const N: usize = (WINDOW_LEN / BIN_MS) as usize;

    /// Subtitles that run EARLY by 1.73 s (cue time = speech time - 1730),
    /// with cue edges jittered like real timing and the VAD flipping 10% of
    /// bins, must come back as delay +1730 (the renderer shows cue at
    /// v - delay). Cues exist across the whole "film" so the shifted range is
    /// populated, like a real track.
    #[test]
    fn finds_a_known_offset_through_noise() {
        let mut rng = Rng(0x9E3779B97F4A7C15);
        let speech_iv = dialogue(&mut rng, WINDOW_START - 60_000, WINDOW_LEN + 120_000);
        let cues: Vec<(i64, i64)> = speech_iv
            .iter()
            .map(|&(a, b)| {
                let ja = rng.below(300) as i64 - 150;
                let jb = rng.below(300) as i64 - 150;
                (a - 1730 + ja, b - 1730 + jb)
            })
            .collect();
        let mut speech = grid(&speech_iv, WINDOW_START, N);
        for s in speech.iter_mut() {
            if rng.below(10) == 0 {
                *s = !*s;
            }
        }
        match correlate(&speech, WINDOW_START, &cues) {
            Outcome::Synced { delay_ms, confidence, margin, .. } => {
                // ±150 ms of edge jitter bounds how well ANY method can place
                // the peak; the fine control exists for the remainder.
                assert!((delay_ms - 1730).abs() <= 100, "delay {delay_ms} (r={confidence:.3}, margin={margin:.3})");
                assert!(confidence > 0.5, "confidence {confidence}");
            }
            other => panic!("expected Synced, got {other:?}"),
        }
    }

    /// Subtitles that run LATE come back as a negative delay; sign is the
    /// whole point, a flipped one is worse than no answer.
    #[test]
    fn late_subtitles_give_a_negative_delay() {
        let mut rng = Rng(0xD1B54A32D192ED03);
        let speech_iv = dialogue(&mut rng, WINDOW_START - 60_000, WINDOW_LEN + 120_000);
        let cues: Vec<(i64, i64)> = speech_iv.iter().map(|&(a, b)| (a + 4200, b + 4200)).collect();
        let speech = grid(&speech_iv, WINDOW_START, N);
        match correlate(&speech, WINDOW_START, &cues) {
            Outcome::Synced { delay_ms, .. } => assert!((delay_ms + 4200).abs() <= 20, "delay {delay_ms}"),
            other => panic!("expected Synced, got {other:?}"),
        }
    }

    /// Real subtitles stay up well past the last word. That slack makes the
    /// overlap match a plateau; the start-edge refinement must still return
    /// the delay that puts each line on its first word (here: cues run 2.0 s
    /// early and linger 0.7 s after the speech ends).
    #[test]
    fn cue_tails_do_not_shift_the_answer() {
        let mut rng = Rng(0xA5A5A5A5DEADBEEF);
        let speech_iv = dialogue(&mut rng, WINDOW_START - 60_000, WINDOW_LEN + 120_000);
        let cues: Vec<(i64, i64)> = speech_iv.iter().map(|&(a, b)| (a - 2000, b - 2000 + 700)).collect();
        let speech = grid(&speech_iv, WINDOW_START, N);
        match correlate(&speech, WINDOW_START, &cues) {
            Outcome::Synced { delay_ms, .. } => assert!((delay_ms - 2000).abs() <= 20, "delay {delay_ms}"),
            other => panic!("expected Synced, got {other:?}"),
        }
    }

    /// Music / an action scene: (almost) no voiced bins - say so instead of
    /// fitting the cues to silence.
    #[test]
    fn no_speech_is_reported_not_guessed() {
        let mut rng = Rng(7);
        let cues = dialogue(&mut rng, WINDOW_START - 60_000, WINDOW_LEN + 120_000);
        let mut speech = vec![false; N];
        speech[100..200].iter_mut().for_each(|s| *s = true);
        assert!(matches!(correlate(&speech, WINDOW_START, &cues), Outcome::NoDialogue { .. }));
    }

    /// A track whose lines all sit elsewhere in the film (nothing within the
    /// shifted range) cannot be aligned here.
    #[test]
    fn cues_elsewhere_in_the_film_are_no_cues() {
        let mut rng = Rng(11);
        let speech = grid(&dialogue(&mut rng, WINDOW_START, WINDOW_LEN), WINDOW_START, N);
        let cues = dialogue(&mut rng, 0, 120_000);
        assert_eq!(correlate(&speech, WINDOW_START, &cues), Outcome::NoCues);
    }

    /// Strictly periodic speech against periodic cues: every period is as good
    /// a match as the next, and the answer must admit it.
    #[test]
    fn a_rhythmic_scene_is_ambiguous() {
        let period = 4_000;
        let speech_iv: Vec<(i64, i64)> =
            (0..40).map(|k| (WINDOW_START - 40_000 + k * period, WINDOW_START - 40_000 + k * period + 1_500)).collect();
        let cues: Vec<(i64, i64)> = speech_iv.iter().map(|&(a, b)| (a - 900, b - 900)).collect();
        let speech = grid(&speech_iv, WINDOW_START, N);
        assert!(matches!(correlate(&speech, WINDOW_START, &cues), Outcome::Ambiguous { .. }));
    }

    /// The reader takes exactly the shadow's output shape and refuses others.
    /// `tag` 1 is plain PCM; 0xFFFE is the EXTENSIBLE header mpv actually
    /// writes (22 extra bytes: cbSize, valid bits, channel mask, sub-format
    /// GUID whose first two bytes carry the real tag).
    #[test]
    fn wav_reader_reads_the_shadow_shape_only() {
        let build = |tag: u16, channels: u16, rate: u32, samples: &[i16], declared: u32| {
            let extensible = tag == 0xFFFE;
            let mut b = Vec::new();
            b.extend_from_slice(b"RIFF");
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(b"WAVE");
            b.extend_from_slice(b"fmt ");
            b.extend_from_slice(&(if extensible { 40u32 } else { 16u32 }).to_le_bytes());
            b.extend_from_slice(&tag.to_le_bytes());
            b.extend_from_slice(&channels.to_le_bytes());
            b.extend_from_slice(&rate.to_le_bytes());
            b.extend_from_slice(&(rate * 2).to_le_bytes());
            b.extend_from_slice(&2u16.to_le_bytes());
            b.extend_from_slice(&16u16.to_le_bytes());
            if extensible {
                b.extend_from_slice(&22u16.to_le_bytes()); // cbSize
                b.extend_from_slice(&16u16.to_le_bytes()); // valid bits
                b.extend_from_slice(&4u32.to_le_bytes()); // channel mask
                b.extend_from_slice(&1u16.to_le_bytes()); // sub-format: PCM
                b.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71]);
            }
            // A LIST chunk in between, odd-sized (tests the word alignment).
            b.extend_from_slice(b"LIST");
            b.extend_from_slice(&3u32.to_le_bytes());
            b.extend_from_slice(&[1, 2, 3, 0]);
            b.extend_from_slice(b"data");
            b.extend_from_slice(&declared.to_le_bytes());
            for s in samples {
                b.extend_from_slice(&s.to_le_bytes());
            }
            b
        };
        let samples = [0i16, 1000, -1000, i16::MAX, i16::MIN];
        assert_eq!(parse_wav_s16_mono(&build(1, 1, 16_000, &samples, 10)).unwrap(), samples);
        assert_eq!(parse_wav_s16_mono(&build(0xFFFE, 1, 16_000, &samples, 10)).unwrap(), samples);
        // Unfinalised size field (0): samples run to end of file.
        assert_eq!(parse_wav_s16_mono(&build(1, 1, 16_000, &samples, 0)).unwrap(), samples);
        // Oversized size field: clamp to what is there.
        assert_eq!(parse_wav_s16_mono(&build(1, 1, 16_000, &samples, 999)).unwrap(), samples);
        assert!(parse_wav_s16_mono(&build(1, 2, 16_000, &samples, 10)).is_err());
        assert!(parse_wav_s16_mono(&build(1, 1, 44_100, &samples, 10)).is_err());
        assert!(parse_wav_s16_mono(&build(3, 1, 16_000, &samples, 10)).is_err()); // IEEE float
        assert!(parse_wav_s16_mono(b"not a wav at all").is_err());
    }

    /// Dev diagnostic, not a test: decode the local speech fixture in slices
    /// and print per-second RMS + voiced fraction, to see what the shadow mpv
    /// actually hands over. Needs libmpv-2.dll next to the test exe and the
    /// range server on 8766. `cargo test --lib decode_diag -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn decode_diag() {
        let url = "http://127.0.0.1:8766/speech-clip.mp4";
        let track = AudioTrack::new(1).unwrap();
        let (start, samples) = decode_available(url, track, 0.0, 48.0).expect("decode_available");
        println!("run starts at {start:.2}s, {} samples ({:.2}s)", samples.len(), samples.len() as f64 / SAMPLE_RATE as f64);
        let speech = speech_bins(&samples).expect("vad");
        for (sec, chunk) in samples.chunks(SAMPLE_RATE as usize).enumerate() {
            let rms = (chunk.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / chunk.len() as f64).sqrt();
            let bins = &speech[(sec * 100).min(speech.len())..((sec + 1) * 100).min(speech.len())];
            let voiced = bins.iter().filter(|&&b| b).count();
            println!("t={sec:>3}s rms={rms:>7.0} voiced={voiced:>3}/100");
        }
        let single = decode_pcm(url, track, 0.0, 48.0).expect("single decode");
        println!("single decode: {} samples; first 10s equal to sliced: {}", single.len(), single[..160000] == samples[..160000]);
    }

    /// The 0.1.53 bug: the shadow had no `aid`, so it decoded the file's
    /// default track whatever the viewer listened to. The requested track is
    /// in the options, as mpv's id, and nothing else picks one.
    #[test]
    fn the_shadow_decodes_the_requested_track() {
        let options = shadow_options("C:/t/x.wav", AudioTrack::new(2).unwrap(), 12.5, 10.0);
        let get = |name: &str| {
            let found: Vec<&String> = options.iter().filter(|(n, _)| *n == name).map(|(_, v)| v).collect();
            assert_eq!(found.len(), 1, "{name} set exactly once: {options:?}");
            found[0].clone()
        };
        assert_eq!(get("aid"), "2");
        assert_eq!(get("audio-file-auto"), "no");
        assert_eq!(get("start"), "12.500");
        assert_eq!(get("length"), "10.000");
        assert_eq!(get("pause"), "yes", "held until the selected track is checked");
        assert_eq!(get("ao-pcm-file"), "C:/t/x.wav");
        assert!(AudioTrack::new(0).is_err(), "mpv ids start at 1");
    }

    /// Shaped like the shipped libmpv's `track-list` for the dual-audio
    /// report (English default off, Italian default on, Japanese), with the
    /// viewer's English track selected in the shadow.
    const DUAL_AUDIO: &str = r#"[
        {"id": 1, "type": "video", "selected": false},
        {"id": 1, "type": "audio", "lang": "eng", "title": "English", "default": false, "selected": true, "ff-index": 1},
        {"id": 2, "type": "audio", "lang": "ita", "default": true, "selected": false, "ff-index": 2},
        {"id": 3, "type": "audio", "lang": "jpn", "selected": false, "ff-index": 3},
        {"id": 1, "type": "sub", "lang": "eng", "selected": false}
    ]"#;

    /// The selected track is confirmed and described; a track the file does
    /// not have, or one mpv did not select, is an error naming what is there
    /// (never a quiet decode of the default).
    #[test]
    fn a_missing_or_unselected_track_fails_loudly() {
        assert_eq!(selected_audio_track(DUAL_AUDIO, AudioTrack::new(1).unwrap()), Ok("1 (eng, English)".into()));
        let unselected = selected_audio_track(DUAL_AUDIO, AudioTrack::new(2).unwrap()).unwrap_err();
        assert!(unselected.starts_with(NO_SUCH_TRACK) && unselected.contains("did not select"), "{unselected}");
        let missing = selected_audio_track(DUAL_AUDIO, AudioTrack::new(4).unwrap()).unwrap_err();
        assert!(missing.starts_with(NO_SUCH_TRACK), "{missing}");
        assert!(missing.contains("1 (eng, English), 2 (ita), 3 (jpn)"), "{missing}");
        let silent = selected_audio_track(r#"[{"id": 1, "type": "video", "selected": true}]"#, AudioTrack::new(1).unwrap()).unwrap_err();
        assert!(silent.contains("audio tracks: none"), "{silent}");
        assert!(selected_audio_track("not json", AudioTrack::new(1).unwrap()).is_err());
    }

    /// The decoded track's language tag, the AI subtitles' prior on what is
    /// spoken: the requested track's own, none when it carries none.
    #[test]
    fn the_decoded_tracks_tag_is_its_own() {
        assert_eq!(track_tag(DUAL_AUDIO, AudioTrack::new(1).unwrap()).as_deref(), Some("eng"));
        assert_eq!(track_tag(DUAL_AUDIO, AudioTrack::new(3).unwrap()).as_deref(), Some("jpn"));
        assert_eq!(track_tag(r#"[{"id": 1, "type": "audio", "selected": true}]"#, AudioTrack::new(1).unwrap()), None);
        assert_eq!(track_tag(DUAL_AUDIO, AudioTrack::new(9).unwrap()), None);
    }

    /// Review 1, P3-5: mpv not answering `track-list` is a failed READ, not a
    /// file without audio tracks (it used to read as "audio tracks: none").
    #[test]
    fn an_unreadable_track_list_says_so() {
        let error = audio_track_from(None, AudioTrack::new(1).unwrap()).unwrap_err();
        assert!(error.contains("could not read track-list"), "{error}");
        assert!(!error.starts_with(NO_SUCH_TRACK) && !error.contains("none"), "{error}");
        assert_eq!(audio_track_from(Some(DUAL_AUDIO.into()), AudioTrack::new(1).unwrap()), Ok("1 (eng, English)".into()));
    }

    /// The VAD path itself: a 200 Hz tone-with-harmonics burst reads as voiced
    /// where it plays and silence does not (sanity that the C library is
    /// linked and framed right, not a quality claim).
    #[test]
    fn vad_marks_a_voiced_burst_and_not_silence() {
        let secs = 2;
        let mut samples = vec![0i16; SAMPLE_RATE as usize * secs];
        for (i, s) in samples.iter_mut().enumerate().take(SAMPLE_RATE as usize) {
            let t = i as f64 / SAMPLE_RATE as f64;
            let v = (1..6).map(|h| (2.0 * std::f64::consts::PI * 200.0 * h as f64 * t).sin() / h as f64).sum::<f64>();
            *s = (v * 6000.0) as i16;
        }
        let bins = speech_bins(&samples).unwrap();
        assert_eq!(bins.len(), (secs as i64 * 1000 / BIN_MS) as usize);
        let first_half = bins[..bins.len() / 2].iter().filter(|&&b| b).count();
        let second_half = bins[bins.len() / 2..].iter().filter(|&&b| b).count();
        assert!(first_half > bins.len() / 4, "burst voiced bins: {first_half}");
        // The VAD keeps a short hangover after speech ends (~100 ms); beyond
        // that, silence must read as silence.
        assert!(second_half <= 20, "silence voiced bins: {second_half}");
    }
}
