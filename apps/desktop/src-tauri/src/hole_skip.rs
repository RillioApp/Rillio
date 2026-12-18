//! The shell's half of holes in a playing torrent (the engine's half, the
//! one owner of "is this a hole", is `rillio_streaming_server::holes`).
//!
//! Two jobs, both ending in the same move ([`seek_releasing`]):
//!
//! 1. A SEEK ALWAYS WORKS. mpv runs a seek on its demuxer thread, after the
//!    read that thread is in returns (demux.c `thread_work`), and nothing
//!    interrupts a stream read but closing the stream. A read parked on a
//!    missing piece therefore held every seek until the file was closed.
//!    Now each seek of the player ([`seek_releasing`]) releases the read of
//!    the playing torrent that is parked at that moment: it returns at once,
//!    and the demuxer thread runs the seek. A seek mpv answers from its own
//!    cache releases nothing; when it lands in another cached range than the
//!    one the parked read feeds, that read is no longer where playback waits,
//!    and the engine is told so (`Engine::bypass_player_reads`): its hole is
//!    never skipped from the end of the other range.
//! 2. SKIP THE HOLE. The engine reports a hole under the player's read
//!    ([`HoleEvent`]); the read may be parked far ahead of the playhead
//!    (mpv reads ahead; on HTTP minutes of it). The [`Skipper`] keeps the
//!    report and moves the player past the gap only once playback is
//!    actually stuck there ([`Stall`]) and the engine still calls it a hole.
//!    It lands short rather than long ([`plan`]) and steps on from a landing
//!    that fell inside the gap; the player shows "Skipped 0:04, no peer has
//!    this part" (`rillio-hole-skipped`) only once playback runs past the
//!    landing. When unsure, it does not skip: a false skip is worse than a
//!    stall, and the viewer's own seek always works.
//!
//! What a released read hands mpv (a read error over `rillio://`, for any
//! reread of the released offset within the release window; one read's worth
//! of zeros over HTTP), and why the release follows the seek: see
//! `stream_cb::PlayerSource`, `rillio_streaming_server::stream` and the
//! measurements behind them.

use std::ops::Range;
use std::time::{Duration, Instant};

use rillio_streaming_server::holes::HoleEvent;
use rillio_streaming_server::Engine;
use serde_json::Value;

use crate::mpv::Mpv;

/// How far past the estimated end of the gap (see [`plan`]) a landing aims.
/// mpv's seek starts decoding at the keyframe at or before the target; a
/// typical streaming encode puts one every 2 s (x264's default keyint is
/// 250 frames, about 10 s, but scene cuts add many). Two seconds clears the
/// common case; a landing whose keyframe still falls in the gap is stepped on
/// from ([`LANDING_STEP_SECS`]).
pub(crate) const LANDING_MARGIN_SECS: f64 = 2.0;

/// The first step on from a landing that fell inside the gap; it doubles
/// each time. The first landing errs short ([`plan`]), so a landing whose
/// keyframe lies in the gap is expected where the gap's bitrate is under the
/// one it was estimated at: mpv then stays in its seek (`seeking` yes,
/// `time-pos` the target), its read parked in the gap (measured 2026-12-18
/// on the end-to-end tests). Four seconds is two keyframe intervals of a
/// typical encode.
pub(crate) const LANDING_STEP_SECS: f64 = 4.0;

/// Landings tried for one gap before the skipper gives up on it (with the
/// doubling above, 4 + 8 + 16 + 32 + 64 s past the first try). Past that
/// the estimate is far off and skipping blindly through more of the video
/// is worse than waiting: playback stays where it is, no notice is shown,
/// and the viewer's own seek still works.
pub(crate) const MAX_LANDINGS: u32 = 6;

/// How long a landing's seek must have been under way, its read parked in
/// the gap on a piece nobody has, before the skipper calls it stuck and
/// steps on. A landing on data that is there plays within a quarter second
/// (measured: 211 to 231 ms); and a seek releases a read that close to its
/// jump only once `rillio_streaming_server::holes::JUMP_GRACE` is over, so a
/// step any sooner would wait for that anyway.
pub(crate) const LANDING_STUCK: Duration = rillio_streaming_server::holes::JUMP_GRACE;

/// How far before its target playback may report itself and still be at the
/// landing: mpv's precise seek resumes at the target, give or take a few
/// frames at any common frame rate.
pub(crate) const LANDED_SLACK_SECS: f64 = 0.25;

/// A landing must leave at least this much of the file to play; a gap that
/// runs this close to the end has nothing worth landing on.
pub(crate) const END_GUARD_SECS: f64 = 5.0;

/// How close the playhead must be to the end of what the demuxer holds for
/// a stall to be "at the gap": the read is parked at the gap, so the data
/// the demuxer holds ends there. Measured 2026-12-18 at a stall on a parked
/// read (stream_cb `measure_release_arms_on_mkv_and_mp4`,
/// `measure_http_release_arms_on_mkv_and_mp4`): `cache-end` 0.67 to 0.75 s
/// past `time-pos` over `rillio://`, MKV and MP4. mpv pauses for cache when
/// what is left drops under its `cache-pause-wait` (1 s by default); two
/// seconds covers audio and video packets ending at different times.
pub(crate) const STALL_AT_GAP_SECS: f64 = 2.0;

/// How often the skipper looks at the player while a report or a landing
/// waits: a stall is seen within this long. A quarter second is under the
/// human sense of "it froze", and reading a few mpv properties that often
/// costs nothing.
pub(crate) const SKIP_POLL: Duration = Duration::from_millis(250);

/// The info hash of a player url the engine serves: `rillio://<ih>/<idx>`
/// or the local server's `http://127.0.0.1:<port>/<ih>/<idx>...`. Lower
/// case. `None` for anything else (a direct or remote url has no torrent).
pub(crate) fn stream_info_hash(url: &str) -> Option<String> {
    let rest = url.strip_prefix("rillio://").or_else(|| {
        let after = url.strip_prefix("http://")?;
        let host = after.split('/').next()?;
        let local = host.starts_with("127.0.0.1:") || host.starts_with("localhost:") || host == "127.0.0.1";
        local.then(|| &after[host.len()..])
    })?;
    let ih = rest.trim_start_matches('/').split(['/', '?', '#']).next()?;
    (ih.len() == 40 && ih.bytes().all(|b| b.is_ascii_hexdigit())).then(|| ih.to_ascii_lowercase())
}

/// The url the player loads for `url`: a local HTTP stream url gets
/// `player=1`, which marks the response as the player's (only the player's
/// reads are released, never a seek preview's or an external player's).
/// Anything else is loaded as it is.
pub(crate) fn player_url(url: &str) -> String {
    if !url.starts_with("http://") || stream_info_hash(url).is_none() {
        return url.to_owned();
    }
    let (base, fragment) = match url.split_once('#') {
        Some((base, fragment)) => (base, Some(fragment)),
        None => (url, None),
    };
    let sep = if base.contains('?') { '&' } else { '?' };
    match fragment {
        Some(fragment) => format!("{base}{sep}player=1#{fragment}"),
        None => format!("{base}{sep}player=1"),
    }
}

/// `demuxer-cache-state`'s `seekable-ranges` and `cache-end`.
fn cache_ranges(cache_state: Option<&str>) -> (Vec<(f64, f64)>, Option<f64>) {
    let Some(state) = cache_state.and_then(|s| serde_json::from_str::<Value>(s).ok()) else {
        return (Vec::new(), None);
    };
    let ranges = state
        .get("seekable-ranges")
        .and_then(Value::as_array)
        .map(|ranges| {
            ranges
                .iter()
                .filter_map(|r| Some((r.get("start")?.as_f64()?, r.get("end")?.as_f64()?)))
                .collect()
        })
        .unwrap_or_default();
    (ranges, state.get("cache-end").and_then(Value::as_f64))
}

/// Whether `target` (seconds) is inside what mpv's demuxer already holds
/// (`demuxer-cache-state` `seekable-ranges`). Such a seek is answered from
/// memory with no stream seek, so a release would let the demuxer thread
/// read stand-in bytes into its cache: it is not released.
pub(crate) fn cached(cache_state: Option<&str>, target: f64) -> bool {
    cache_ranges(cache_state).0.iter().any(|&(start, end)| start <= target && target <= end)
}

/// Whether a seek to `target`, answered from the cache, stays in the range
/// playback is in at `position`: the one the demuxer is reading into, fed by
/// the read that may be parked. That range is the one with the latest start
/// at or before `position` (mpv keeps its ranges apart, merging any that
/// meet), and it holds data to `cache-end`, past its last seekable point
/// (measured 2026-12-18, `hole_skip::e2e` over HTTP: the range read into
/// listed as 36.0 to 37.958 s with `cache-end` 39.833 s and playback at
/// 39.08 s). Unknown is "not the same range".
pub(crate) fn same_range(cache_state: Option<&str>, position: Option<f64>, target: f64) -> bool {
    let (ranges, cache_end) = cache_ranges(cache_state);
    let Some(position) = position else { return false };
    let current = ranges
        .iter()
        .filter(|&&(start, _)| start <= position)
        .max_by(|a, b| a.0.total_cmp(&b.0));
    current.is_some_and(|&(start, end)| start <= target && target <= end.max(cache_end.unwrap_or(end)))
}

/// Seek the player to `target` seconds. A seek mpv answers from its demuxer
/// cache releases nothing; if it leaves the range the demuxer reads into,
/// the parked read of the playing torrent is marked bypassed (its hole is
/// not where playback will wait). Any other seek releases the read of the
/// playing torrent that is parked now, so a read parked on a missing piece
/// does not hold it (one within `rillio_streaming_server::holes::JUMP_GRACE`
/// of the reader's jump only once that is over). Returns how many parked
/// reads were released at once.
pub(crate) fn seek_releasing(mpv: &Mpv, engine: Option<&Engine>, target: f64) -> Result<usize, String> {
    let cache_state = mpv.get_property_string("demuxer-cache-state");
    let from_cache = cached(cache_state.as_deref(), target);
    let torrent = mpv.get_property_string("path").as_deref().and_then(stream_info_hash);
    let (Some(ih), Some(engine)) = (torrent, engine) else {
        mpv.set_property("time-pos", &format!("{target:.3}"))?;
        return Ok(0);
    };
    if from_cache {
        let position = mpv.get_property_string("time-pos").and_then(|v| v.parse().ok());
        // BEFORE the seek is queued: the skipper must never see a stall at
        // the end of the other range as the parked read's.
        if !same_range(cache_state.as_deref(), position, target) {
            let bypassed = engine.bypass_player_reads(&ih);
            tracing::debug!("holes: seek to {target:.3}s from the cache, into another range: {bypassed} parked player reads of {ih} bypassed");
        }
        mpv.set_property("time-pos", &format!("{target:.3}"))?;
        return Ok(0);
    }
    mpv.set_property("time-pos", &format!("{target:.3}"))?;
    // AFTER the seek is queued: released before it, the stand-in is read
    // and the read parks again before the seek is there to run (measured,
    // stream_cb::PlayerSource).
    let released = engine.release_player_reads(&ih);
    tracing::debug!("holes: seek to {target:.3}s released {released} parked player reads of {ih}");
    Ok(released)
}

/// The player's state, as the skipper reads it to tell "playback is stuck
/// at the gap" from "a read is parked ahead of the playhead" (mpv reads
/// ahead: on HTTP minutes of it; a seek back inside the demuxer cache, or a
/// pause, leaves the read parked ahead too).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Stall {
    user_paused: Option<bool>,
    /// mpv's `seeking`: a seek is queued or running. Meanwhile `time-pos`
    /// reports the seek's target, not where playback is stuck.
    seeking: Option<bool>,
    paused_for_cache: Option<bool>,
    position: Option<f64>,
    /// `demuxer-cache-state` `cache-end`: the time the data the demuxer
    /// holds ends at.
    cache_end: Option<f64>,
}

fn flag(v: Option<&str>) -> Option<bool> {
    match v? {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

impl Stall {
    /// From mpv's `pause`, `seeking`, `paused-for-cache`, `time-pos` and
    /// `demuxer-cache-state`, as strings.
    pub(crate) fn read(
        pause: Option<&str>,
        seeking: Option<&str>,
        paused_for_cache: Option<&str>,
        position: Option<f64>,
        cache_state: Option<&str>,
    ) -> Self {
        Self {
            user_paused: flag(pause),
            seeking: flag(seeking),
            paused_for_cache: flag(paused_for_cache),
            position,
            cache_end: cache_ranges(cache_state).1,
        }
    }

    pub(crate) fn from_player(mpv: &Mpv) -> Self {
        Self::read(
            mpv.get_property_string("pause").as_deref(),
            mpv.get_property_string("seeking").as_deref(),
            mpv.get_property_string("paused-for-cache").as_deref(),
            mpv.get_property_string("time-pos").and_then(|v| v.parse().ok()),
            mpv.get_property_string("demuxer-cache-state").as_deref(),
        )
    }

    pub(crate) fn position(&self) -> Option<f64> {
        self.position
    }

    /// The time the data the demuxer holds ends at.
    pub(crate) fn held_until(&self) -> Option<f64> {
        self.cache_end
    }

    /// `Ok` only when playback is stuck at the end of what the demuxer
    /// holds, by mpv's own account, not paused by the viewer and with no
    /// seek under way. Anything unknown is "not stalled": a false skip is
    /// worse than a stall.
    pub(crate) fn stalled_at_gap(&self) -> Result<(), String> {
        match self.user_paused {
            Some(false) => {}
            Some(true) => return Err("paused by the viewer".into()),
            None => return Err("pause state unknown".into()),
        }
        // While a seek is queued, `time-pos` is its target: a skip computed
        // from it would chain onto the skip before (review round 2: 4, 8,
        // 16, 32, 64 s in a row).
        match self.seeking {
            Some(false) => {}
            Some(true) => return Err("a seek is under way".into()),
            None => return Err("seek state unknown".into()),
        }
        if self.paused_for_cache != Some(true) {
            return Err(format!("not waiting for data (paused-for-cache {:?})", self.paused_for_cache));
        }
        let (Some(position), Some(cache_end)) = (self.position, self.cache_end) else {
            return Err("position or cache end unknown".into());
        };
        if position > cache_end {
            return Err(format!("the playhead ({position:.1}s) is past the data held ({cache_end:.1}s): not stuck at its end"));
        }
        if cache_end - position > STALL_AT_GAP_SECS {
            return Err(format!("{:.1}s of data still ahead of the playhead", cache_end - position));
        }
        Ok(())
    }
}

/// A landing past a gap, from its seek until playback runs past it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Landing {
    /// The player's load it happened in (a new `loadfile` drops it).
    load: u64,
    info_hash: String,
    file_idx: usize,
    /// The gap, file bytes.
    gap: Range<u64>,
    /// The playback position when the read first stalled on it.
    stalled_at: f64,
    target: f64,
    landings: u32,
    /// When its seek was made ([`Skipper::landed`]).
    seeked_at: Instant,
}

impl Landing {
    /// The bytes a read stuck on this landing may be parked in: from the
    /// gap's start on (a landing that fell into a second gap after this one
    /// is stuck all the same).
    pub(crate) fn stuck_bytes(&self) -> Range<u64> {
        self.gap.start..u64::MAX
    }

    pub(crate) fn info_hash(&self) -> &str {
        &self.info_hash
    }

    pub(crate) fn file_idx(&self) -> usize {
        self.file_idx
    }
}

/// Where the first landing past a hole aims, given the playing file's
/// duration, the position playback is stuck at, the time the data the
/// demuxer holds ends at (`held_until`, mpv's `cache-end`) and the playing
/// bitrate (mpv's `video-bitrate` plus `audio-bitrate`, bits per second).
/// `None`: nothing to land on.
///
/// The data the demuxer holds ends where the read is parked (`event.at`), so
/// the landing is the rest of the gap past `held_until`, plus
/// [`LANDING_MARGIN_SECS`]. The gap's bytes are turned into time at the
/// higher of the file's average bitrate and the playing one: the estimate
/// errs short, never long (review round 3, F3: a gap in a dense part
/// converted at the average landed 3.1 s past the first keyframe after it,
/// measured on `hole_skip::e2e` with vbr.mkv). A landing that falls short,
/// inside the gap, is stepped on from ([`Skipper`]). Only the gap's own
/// bytes are converted, so a bitrate that varies elsewhere in the file cannot
/// turn a short gap into a long skip (review round 2). The anchor is
/// `held_until`, not the playhead: the playhead stops short of it by what the
/// demuxer still holds ([`STALL_AT_GAP_SECS`] at most).
pub(crate) fn plan(event: &HoleEvent, duration: f64, position: f64, held_until: f64, bitrate: Option<f64>) -> Result<f64, String> {
    if !(duration.is_finite() && duration > 0.0) || event.file_len == 0 {
        return Err("the playing file has no duration".into());
    }
    let average = event.file_len as f64 / duration;
    let playing = bitrate.filter(|b| b.is_finite()).map_or(0.0, |b| b / 8.0);
    let bytes_per_sec = average.max(playing);
    let rest_of_gap = event.gap_end.saturating_sub(event.at) as f64 / bytes_per_sec;
    let target = held_until.max(position) + rest_of_gap + LANDING_MARGIN_SECS;
    if target > duration - END_GUARD_SECS {
        return Err(format!("the gap runs to {target:.1}s of {duration:.1}s, nothing left to land on"));
    }
    Ok(target)
}

/// What the skipper reads of the player at one moment.
#[derive(Debug, Clone)]
pub(crate) struct Moment {
    /// The player's load count (shell `Controller::load_count`).
    pub load: u64,
    /// The torrent the player has open (its `path`), if any.
    pub torrent: Option<String>,
    pub duration: Option<f64>,
    pub stall: Stall,
    /// mpv's `video-bitrate` plus `audio-bitrate`, bits per second, when the
    /// video's is known.
    pub bitrate: Option<f64>,
    pub at: Instant,
}

impl Moment {
    pub(crate) fn from_player(mpv: &Mpv, load: u64) -> Self {
        let num = |name: &str| mpv.get_property_string(name).and_then(|v| v.parse::<f64>().ok());
        Self {
            load,
            torrent: mpv.get_property_string("path").as_deref().and_then(stream_info_hash),
            duration: num("duration"),
            stall: Stall::from_player(mpv),
            bitrate: num("video-bitrate").map(|v| v + num("audio-bitrate").unwrap_or(0.0)),
            at: Instant::now(),
        }
    }
}

/// What the skipper decided on one look.
#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    /// Nothing waits.
    Idle,
    /// The report or the landing waits.
    Wait(String),
    /// The report or the landing is dropped; nothing is shown.
    Drop(String),
    /// Seek to `target`; call [`Skipper::landed`] once the seek is made.
    Land { target: f64, landing: Landing },
    /// Playback runs past the landing: tell the viewer `skipped` seconds
    /// were skipped since the stall.
    Skipped { skipped: f64 },
}

/// The hole skipper's memory: the latest report waiting for the playhead,
/// and the landing in flight.
#[derive(Debug, Default)]
pub(crate) struct Skipper {
    pending: Option<HoleEvent>,
    landing: Option<Landing>,
}

impl Skipper {
    /// A new report replaces any older one: it is the newest park.
    pub(crate) fn report(&mut self, event: HoleEvent) {
        self.pending = Some(event);
    }

    pub(crate) fn waiting(&self) -> bool {
        self.pending.is_some() || self.landing.is_some()
    }

    pub(crate) fn pending(&self) -> Option<&HoleEvent> {
        self.pending.as_ref()
    }

    /// Drop what waits (there is no player to move).
    pub(crate) fn forget(&mut self, why: &str) {
        if let Some(event) = self.pending.take() {
            tracing::info!("holes: {}#{}: not skipping: {why}", event.info_hash, event.file_idx);
        }
        if let Some(landing) = self.landing.take() {
            tracing::info!("holes: {}#{}: landing at {:.1}s dropped: {why}", landing.info_hash, landing.file_idx, landing.target);
        }
    }

    /// One look. `open` is the engine's answer, now, for the pending
    /// report's read (`Engine::open_hole`): the gap while the read is still
    /// parked where it was reported and the verdict is still a hole. `stuck`
    /// is the engine's answer for the landing in flight
    /// (`Engine::player_parked_in` over [`Landing::stuck_bytes`]): where a
    /// player read is parked on a piece nobody has, if one is.
    pub(crate) fn step(
        &mut self,
        now: &Moment,
        open: impl FnOnce(&HoleEvent) -> Option<Range<u64>>,
        stuck: impl FnOnce(&Landing) -> Option<u64>,
    ) -> Step {
        if let Some(landing) = &self.landing {
            // A report from the landing's gap on is the landing's own read.
            if self.pending.as_ref().is_some_and(|e| {
                e.info_hash == landing.info_hash && e.file_idx == landing.file_idx && e.at >= landing.gap.start
            }) {
                self.pending = None;
            }
            return self.follow(now, stuck);
        }
        let Some(event) = self.pending.as_ref() else {
            return Step::Idle;
        };
        if now.torrent.as_deref() != Some(event.info_hash.as_str()) {
            self.pending = None;
            return Step::Drop("the player no longer plays that torrent".into());
        }
        let Some(gap) = open(event) else {
            self.pending = None;
            return Step::Drop("the read moved on, got its piece, a peer has it now, or playback left it".into());
        };
        if let Err(reason) = now.stall.stalled_at_gap() {
            return Step::Wait(reason);
        }
        let (Some(duration), Some(position), Some(held_until)) = (now.duration, now.stall.position(), now.stall.held_until()) else {
            return Step::Wait("the player reports no duration, position or cache end".into());
        };
        let event = HoleEvent { gap_start: gap.start, gap_end: gap.end, ..self.pending.take().expect("checked above") };
        match plan(&event, duration, position, held_until, now.bitrate) {
            Ok(target) => Step::Land {
                target,
                landing: Landing {
                    load: now.load,
                    info_hash: event.info_hash,
                    file_idx: event.file_idx,
                    gap: event.gap_start..event.gap_end,
                    stalled_at: position,
                    target,
                    landings: 1,
                    seeked_at: now.at,
                },
            },
            Err(reason) => Step::Drop(reason),
        }
    }

    /// The landing in flight: resumed past it, stuck in the gap, or left.
    fn follow(&mut self, now: &Moment, stuck: impl FnOnce(&Landing) -> Option<u64>) -> Step {
        let landing = self.landing.clone().expect("a landing in flight");
        let landing = &landing;
        if now.load != landing.load || now.torrent.as_deref() != Some(landing.info_hash.as_str()) {
            self.landing = None;
            return Step::Drop("the player moved on to another load".into());
        }
        let Some(position) = now.stall.position else {
            return Step::Wait("position unknown".into());
        };
        let since = now.at.saturating_duration_since(landing.seeked_at);
        // The seek was just queued: mpv may not report it yet.
        if since < SKIP_POLL {
            return Step::Wait("the landing's seek was just made".into());
        }
        match now.stall.seeking {
            None => Step::Wait("seek state unknown".into()),
            Some(false) => {
                if position < landing.target - LANDED_SLACK_SECS {
                    self.landing = None;
                    return Step::Drop(format!("playback is at {position:.1}s, before the landing at {:.1}s: the viewer moved", landing.target));
                }
                // Playback runs past the gap, unless the read it needs is
                // still parked in it.
                if stuck(landing).is_some() {
                    return Step::Wait("a read is still parked in the gap".into());
                }
                let skipped = landing.target - landing.stalled_at;
                self.landing = None;
                Step::Skipped { skipped }
            }
            Some(true) => {
                // While a seek runs, time-pos is its target: another target
                // is the viewer's own seek.
                if (position - landing.target).abs() > LANDED_SLACK_SECS {
                    self.landing = None;
                    return Step::Drop(format!("a seek to {position:.1}s, not the landing at {:.1}s: the viewer moved", landing.target));
                }
                if since < LANDING_STUCK {
                    return Step::Wait("the landing's seek is under way".into());
                }
                if now.stall.user_paused != Some(false) {
                    return Step::Wait("paused by the viewer".into());
                }
                let Some(parked_at) = stuck(landing) else {
                    return Step::Wait("the landing's seek waits on data a peer may bring".into());
                };
                if landing.landings >= MAX_LANDINGS {
                    let landings = landing.landings;
                    self.landing = None;
                    return Step::Drop(format!("{landings} landings past this gap fell inside it; staying"));
                }
                // landings is 1..MAX_LANDINGS here: steps 4, 8, 16, ... s,
                // from the last landing, never from where mpv is.
                let target = landing.target + LANDING_STEP_SECS * 2f64.powi(landing.landings as i32 - 1);
                if let Some(duration) = now.duration.filter(|d| target > d - END_GUARD_SECS) {
                    self.landing = None;
                    return Step::Drop(format!("the gap runs to {target:.1}s of {duration:.1}s, nothing left to land on"));
                }
                tracing::info!(
                    "holes: {}#{}: the landing at {:.1}s is stuck (read parked at byte {parked_at}); landing at {target:.1}s",
                    landing.info_hash,
                    landing.file_idx,
                    landing.target
                );
                let landing = Landing { target, landings: landing.landings + 1, seeked_at: now.at, ..landing.clone() };
                self.landing = None;
                Step::Land { target, landing }
            }
        }
    }

    /// The seek of a [`Step::Land`] was made at `at`.
    pub(crate) fn landed(&mut self, landing: Landing, at: Instant) {
        self.landing = Some(Landing { seeked_at: at, ..landing });
    }
}

/// What one look of the skipper did.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Looked {
    Nothing,
    /// The player was moved to `target`.
    Landed { target: f64, released: usize },
    /// Playback runs past the landing: the viewer is told `skipped` seconds
    /// were skipped.
    Skipped { skipped: f64 },
}

/// One look of the skipper at the player of load `load`, the move made
/// (the shell's skipper thread, and the end-to-end tests).
pub(crate) fn look(mpv: &Mpv, engine: &Engine, load: u64, skipper: &mut Skipper) -> Looked {
    if !skipper.waiting() {
        return Looked::Nothing;
    }
    let now = Moment::from_player(mpv, load);
    let step = skipper.step(
        &now,
        |event| engine.open_hole(event.reader, event.at),
        |landing| engine.player_parked_in(landing.info_hash(), landing.file_idx(), landing.stuck_bytes()),
    );
    match step {
        Step::Idle | Step::Wait(_) => Looked::Nothing,
        Step::Drop(reason) => {
            tracing::info!("holes: not skipping: {reason}");
            Looked::Nothing
        }
        Step::Land { target, landing } => {
            let position = now.stall.position().unwrap_or(f64::NAN);
            tracing::warn!(
                "holes: {}#{}: playback stuck at {position:.1}s, no peer has bytes {}..{}; landing at {target:.1}s",
                landing.info_hash,
                landing.file_idx,
                landing.gap.start,
                landing.gap.end
            );
            match seek_releasing(mpv, Some(engine), target) {
                Ok(released) => {
                    skipper.landed(landing, Instant::now());
                    Looked::Landed { target, released }
                }
                Err(e) => {
                    tracing::error!("holes: the landing at {target:.1}s failed: {e}");
                    Looked::Nothing
                }
            }
        }
        Step::Skipped { skipped } => {
            tracing::info!("holes: playback runs past the landing: skipped {skipped:.1}s");
            Looked::Skipped { skipped }
        }
    }
}

/// The generated media the ignored playback tests and measurements read
/// (here and in `stream_cb`), all from the folder `RILLIO_HOLE_MEDIA` names,
/// next to `RILLIO_LIBMPV` (a `libmpv-2.dll`). Made with ffmpeg, from the
/// folder itself:
///
/// ```text
/// # hole.mkv, hole.mp4: a constant 1 Mb/s, a keyframe every 2 s
/// ffmpeg -f lavfi -i testsrc2=size=640x360:rate=24:duration=60
///   -f lavfi -i sine=frequency=440:sample_rate=48000:duration=60
///   -c:v libx264 -preset veryfast -b:v 1M -g 48 -c:a aac -b:a 96k hole.mkv
/// (the same with -movflags +faststart before the name: hole.mp4)
///
/// # hole-g12.mkv, hole-g12.mp4: the same with a keyframe every half second
/// (the same with -g 12: hole-g12.mkv, and with -movflags +faststart: hole-g12.mp4)
///
/// # vbr.mkv: 25 s at about 0.5 Mb/s, 20 s of noise at about 8 Mb/s, 15 s at
/// # about 0.5 Mb/s; a keyframe every 2 s exactly
/// ffmpeg -f lavfi -i testsrc2=size=640x360:rate=24:duration=25
///   -f lavfi -i testsrc2=size=640x360:rate=24:duration=20
///   -f lavfi -i testsrc2=size=640x360:rate=24:duration=15
///   -f lavfi -i sine=frequency=440:sample_rate=48000:duration=60
///   -filter_complex "[1:v]noise=alls=60:allf=t+u[h];[0:v][h][2:v]concat=n=3:v=1:a=0[v]"
///   -map "[v]" -map 3:a -c:v libx264 -preset veryfast -crf 26 -maxrate 8M -bufsize 8M
///   -g 48 -keyint_min 48 -sc_threshold 0 -c:a aac -b:a 96k vbr.mkv
///
/// # vbr.packets.csv: "seconds,byte,flags" of each video packet of vbr.mkv
/// # (a keyframe's flags start with K)
/// ffprobe -v error -select_streams v:0 -show_entries packet=pts_time,pos,flags
///   -of csv=p=0 vbr.mkv > vbr.packets.csv
/// ```
#[cfg(test)]
pub(crate) mod test_media {
    use std::path::PathBuf;

    /// `name` in the media folder; a missing variable or file fails with what
    /// to make (see the module doc for the commands).
    pub(crate) fn path(name: &str) -> PathBuf {
        let dir = std::env::var("RILLIO_HOLE_MEDIA")
            .unwrap_or_else(|_| panic!("RILLIO_HOLE_MEDIA is not set: the folder with {name} (commands: hole_skip::test_media)"));
        let path = PathBuf::from(dir).join(name);
        assert!(path.is_file(), "{} is missing: make it with the ffmpeg command in hole_skip::test_media", path.display());
        path
    }

    pub(crate) fn libmpv() -> PathBuf {
        let dll = PathBuf::from(std::env::var("RILLIO_LIBMPV").expect("RILLIO_LIBMPV is not set: a libmpv-2.dll"));
        assert!(dll.is_file(), "RILLIO_LIBMPV {} is not a file", dll.display());
        dll
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IH: &str = "0123456789abcdef0123456789abcdef01234567";

    /// A read parked at byte 400 of a 1000-byte file, the gap 400..`gap_end`.
    fn event(gap_end: u64) -> HoleEvent {
        event_at(400, gap_end)
    }

    fn event_at(at: u64, gap_end: u64) -> HoleEvent {
        HoleEvent {
            reader: 1,
            info_hash: IH.into(),
            file_idx: 0,
            at,
            gap_start: at,
            gap_end,
            file_len: 1000,
            live_peers: 1,
        }
    }

    /// What the demuxer held past the playhead at a stall on a parked read
    /// (measured, see STALL_AT_GAP_SECS).
    const HELD: f64 = 0.75;

    /// The state mpv reported at a stall on a parked read: waiting for
    /// data, [`HELD`] past the playhead.
    fn stuck_at(position: f64) -> Stall {
        let state = format!(r#"{{"cache-end":{},"underrun":true}}"#, position + HELD);
        Stall::read(Some("no"), Some("no"), Some("yes"), Some(position), Some(&state))
    }

    /// Not paused by the viewer, no seek under way: `paused-for-cache`,
    /// `time-pos` and `demuxer-cache-state` as given.
    fn playing(paused_for_cache: Option<&str>, position: Option<f64>, cache_state: Option<&str>) -> Stall {
        Stall::read(Some("no"), Some("no"), paused_for_cache, position, cache_state)
    }

    /// mpv in a seek to `target` (what it reports while a landing's read is
    /// parked in the gap).
    fn seeking_to(target: f64) -> Stall {
        Stall::read(Some("no"), Some("yes"), Some("no"), Some(target), Some(r#"{"cache-end":0.0}"#))
    }

    /// Playing at `position` after a landing.
    fn resumed_at(position: f64) -> Stall {
        playing(Some("no"), Some(position), Some(&format!(r#"{{"cache-end":{}}}"#, position + 5.0)))
    }

    fn t0() -> Instant {
        Instant::now()
    }

    fn moment_at(load: u64, stall: Stall, at: Instant) -> Moment {
        Moment { load, torrent: Some(IH.into()), duration: Some(100.0), stall, bitrate: None, at }
    }

    fn moment(load: u64, stall: Stall) -> Moment {
        moment_at(load, stall, Instant::now())
    }

    /// A step with the engine answering "still a hole: `open`" and "no read
    /// stuck".
    fn step(skipper: &mut Skipper, now: &Moment, open: Option<Range<u64>>) -> Step {
        skipper.step(now, |_| open, |_| None)
    }

    #[test]
    fn stream_urls_name_their_torrent_and_nothing_else_does() {
        assert_eq!(stream_info_hash(&format!("rillio://{IH}/3")).as_deref(), Some(IH));
        assert_eq!(stream_info_hash(&format!("http://127.0.0.1:51234/{IH}/0?tr=x")).as_deref(), Some(IH));
        assert_eq!(stream_info_hash(&format!("http://127.0.0.1:51234/{IH}/0?f=Show.S01E02.mkv")).as_deref(), Some(IH), "an f= link names its torrent too");
        assert_eq!(stream_info_hash(&format!("http://127.0.0.1:51234/{}/0", IH.to_uppercase())).as_deref(), Some(IH));
        assert_eq!(stream_info_hash(&format!("http://example.com/{IH}/0")), None, "a remote host is not ours");
        assert_eq!(stream_info_hash("http://127.0.0.1:51234/settings"), None);
        assert_eq!(stream_info_hash("https://cdn.example/video.mp4"), None);
    }

    #[test]
    fn only_the_local_http_stream_is_marked_as_the_players() {
        let base = format!("http://127.0.0.1:51234/{IH}/0");
        assert_eq!(player_url(&base), format!("{base}?player=1"));
        assert_eq!(player_url(&format!("{base}?tr=udp%3A%2F%2Fx")), format!("{base}?tr=udp%3A%2F%2Fx&player=1"));
        assert_eq!(player_url(&format!("{base}#t")), format!("{base}?player=1#t"));
        let rillio = format!("rillio://{IH}/0");
        assert_eq!(player_url(&rillio), rillio, "the byte plane is the player's by construction");
        assert_eq!(player_url("https://cdn.example/v.mp4"), "https://cdn.example/v.mp4");
    }

    #[test]
    fn a_target_inside_the_demuxer_cache_is_not_released() {
        let state = r#"{"seekable-ranges":[{"start":10.0,"end":42.5}],"cache-end":42.5}"#;
        assert!(cached(Some(state), 30.0));
        assert!(!cached(Some(state), 60.0));
        assert!(!cached(Some(r#"{"seekable-ranges":[]}"#), 30.0));
        assert!(!cached(None, 30.0), "no cache state: a stream seek");
    }

    #[test]
    fn a_cached_seek_into_another_range_leaves_the_parked_read() {
        // Measured (hole_skip::e2e over HTTP, review round 3, F1): playing
        // at 39.08 s, stalled on the parked read; the range read into is
        // listed to 37.958 s, its data held to 39.833 s.
        let at_gap = r#"{"seekable-ranges":[{"end":37.958,"start":36.0},{"end":7.958,"start":0.0}],"cache-end":39.833}"#;
        assert!(!same_range(Some(at_gap), Some(39.08), 2.0), "back into the older range");
        assert!(same_range(Some(at_gap), Some(39.08), 37.0), "back inside the range the read feeds");
        assert!(same_range(Some(at_gap), Some(39.08), 39.5), "inside it, past its last seekable point");
        // The listed order does not matter.
        let reordered = r#"{"seekable-ranges":[{"end":7.958,"start":0.0},{"end":37.958,"start":36.0}],"cache-end":39.833}"#;
        assert!(!same_range(Some(reordered), Some(39.08), 2.0));
        assert!(same_range(Some(reordered), Some(39.08), 37.0));
        // Unknown is not the same range.
        assert!(!same_range(Some(at_gap), None, 37.0));
        assert!(!same_range(None, Some(39.08), 37.0));
    }

    #[test]
    fn only_a_stall_at_the_end_of_the_held_data_counts() {
        assert_eq!(stuck_at(30.0).stalled_at_gap(), Ok(()));
        // Measured shapes (stream_cb measurements): playing normally,
        // paused by the viewer while stuck.
        let normal = playing(Some("no"), Some(26.0), Some(r#"{"cache-end":27.9}"#));
        assert!(normal.stalled_at_gap().is_err(), "playing");
        let paused = Stall::read(Some("yes"), Some("no"), Some("yes"), Some(29.2), Some(r#"{"cache-end":29.95}"#));
        assert!(paused.stalled_at_gap().is_err(), "the viewer paused");
        // Waiting for data, but with data held well past the playhead (a
        // read parked ahead while something else starves playback).
        let ahead = playing(Some("yes"), Some(10.0), Some(r#"{"cache-end":95.0}"#));
        assert!(ahead.stalled_at_gap().is_err(), "the parked read is ahead of the playhead");
        // Anything unknown is not a stall.
        let held = Some(r#"{"cache-end":10.5}"#);
        assert!(Stall::read(None, Some("no"), Some("yes"), Some(10.0), held).stalled_at_gap().is_err());
        assert!(Stall::read(Some("no"), None, Some("yes"), Some(10.0), held).stalled_at_gap().is_err());
        assert!(playing(None, Some(10.0), held).stalled_at_gap().is_err());
        assert!(playing(Some("yes"), None, held).stalled_at_gap().is_err());
        assert!(playing(Some("yes"), Some(10.0), None).stalled_at_gap().is_err());
    }

    #[test]
    fn a_queued_seek_is_not_a_stall() {
        // Review round 2, N4: with a seek queued behind the parked read
        // (the skip just made, say), `time-pos` reports the seek's target
        // while the data held still ends at the old stall. A skip computed
        // from it would chain: 4, 8, 16, 32, 64 s in a row.
        let state = Some(r#"{"cache-end":30.75,"underrun":true}"#);
        let seeking = Stall::read(Some("no"), Some("yes"), Some("yes"), Some(36.0), state);
        assert!(seeking.stalled_at_gap().is_err(), "a seek is under way");
        // The same, should `seeking` already read "no": the playhead past
        // the end of the data held is not stuck at that end.
        assert!(playing(Some("yes"), Some(36.0), state).stalled_at_gap().is_err(), "the playhead is past the data held");
        // The stall itself, before the seek, is one.
        assert_eq!(playing(Some("yes"), Some(30.0), state).stalled_at_gap(), Ok(()));
    }

    #[test]
    fn the_first_landing_is_the_rest_of_the_gap_past_the_data_held() {
        // Parked at byte 400 of the gap 400..500 in a 1000-byte, 100 s file:
        // 100 bytes, 10 s at the average bitrate, past the data held (to
        // 39.75 s), with playback stuck at 39 s.
        assert_eq!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, None), Ok(39.0 + HELD + 10.0 + LANDING_MARGIN_SECS));
    }

    #[test]
    fn the_first_landing_errs_short_at_the_playing_bitrate() {
        // Review round 3, F3. The file averages 10 bytes/s; it plays at 40
        // bytes/s (320 b/s) here: the gap's 100 bytes are 2.5 s, not 10.
        assert_eq!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, Some(320.0)), Ok(39.0 + HELD + 2.5 + LANDING_MARGIN_SECS));
        // Playing under the average: the average, the shorter of the two.
        assert_eq!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, Some(8.0)), Ok(39.0 + HELD + 10.0 + LANDING_MARGIN_SECS));
        // Nonsense is ignored.
        assert_eq!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, Some(f64::NAN)), Ok(39.0 + HELD + 10.0 + LANDING_MARGIN_SECS));
    }

    #[test]
    fn the_first_skip_is_bounded_by_the_gap_whatever_the_bitrate_before_it() {
        // Review round 2, N1: a variable bitrate file. Its first 20 s take
        // 600 of its 1000 bytes (30 bytes/s), the other 80 s 400 bytes (5
        // bytes/s). The read parks at byte 400, so playback stalls at about
        // 13.3 s; the gap is 100 bytes, about 3.3 s at that bitrate. Mapping
        // the gap's end by the average bitrate (500 of 1000 bytes: 50 s)
        // would skip about 39 s of video the viewer could have watched.
        let stall = 400.0 / 30.0;
        let gap_at_average_bitrate = 100.0 / 1000.0 * 100.0;
        let bound = HELD + gap_at_average_bitrate + LANDING_MARGIN_SECS;
        let target = plan(&event(500), 100.0, stall, stall + HELD, None).unwrap();
        let skipped = target - stall;
        assert!(skipped <= bound + 1e-9, "skipped {skipped:.1}s for a gap of {gap_at_average_bitrate:.1}s at the average bitrate (bound {bound:.2}s)");
    }

    #[test]
    fn never_skips_backwards_or_off_the_end() {
        // A gap that, as reported, ends before the read (cannot happen; no
        // negative skip if it did): past the data held by the margin.
        assert_eq!(plan(&event(100), 100.0, 30.0, 30.0 + HELD, None), Ok(30.0 + HELD + LANDING_MARGIN_SECS));
        assert!(plan(&event_at(400, 990), 100.0, 40.0, 40.0 + HELD, None).is_err(), "nothing left to land on");
    }

    /// A report for the gap 400..500, stuck at 39 s: the landing, made.
    fn landed(skipper: &mut Skipper, at: Instant) -> f64 {
        skipper.report(event(500));
        let Step::Land { target, landing } = step(skipper, &moment_at(1, stuck_at(39.0), at), Some(400..500)) else { panic!() };
        skipper.landed(landing, at);
        target
    }

    #[test]
    fn a_report_waits_for_the_stall_and_is_dropped_once_stale() {
        let mut skipper = Skipper::default();
        assert_eq!(step(&mut skipper, &moment(1, stuck_at(39.0)), None), Step::Idle);
        skipper.report(event(500));
        // The read is parked ahead; playback still plays.
        let ahead = playing(Some("no"), Some(20.0), Some(r#"{"cache-end":38.0}"#));
        assert!(matches!(step(&mut skipper, &moment(1, ahead), Some(400..500)), Step::Wait(_)));
        // The viewer paused at the gap.
        let paused = Stall::read(Some("yes"), Some("no"), Some("yes"), Some(39.0), Some(r#"{"cache-end":39.75}"#));
        assert!(matches!(step(&mut skipper, &moment(1, paused), Some(400..500)), Step::Wait(_)));
        assert!(skipper.waiting(), "kept while it waits");
        // Stuck at the gap: the gap as the engine has it NOW is used.
        match step(&mut skipper, &moment(1, stuck_at(39.0)), Some(400..600)) {
            // 200 bytes past the parked read: 20 s past the data held.
            Step::Land { target, .. } => assert_eq!(target, 39.0 + HELD + 20.0 + LANDING_MARGIN_SECS),
            other => panic!("{other:?}"),
        }

        // Stale reports are dropped: the read moved on, a peer has it, or
        // playback left it ...
        skipper.report(event(500));
        assert!(matches!(step(&mut skipper, &moment(1, stuck_at(39.0)), None), Step::Drop(_)));
        // ... or the player plays something else.
        skipper.report(event(500));
        let elsewhere = Moment { torrent: None, ..moment(1, stuck_at(39.0)) };
        assert!(matches!(step(&mut skipper, &elsewhere, Some(400..500)), Step::Drop(_)));
        assert!(!skipper.waiting());
    }

    #[test]
    fn the_notice_comes_only_once_playback_runs_past_the_landing() {
        // Review round 3, F2: "Skipped" only once playback resumes.
        let start = t0();
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        assert!(skipper.waiting(), "a landing in flight is followed");
        // The seek is under way, its read not stuck (yet).
        let later = |ms: u64| start + Duration::from_millis(ms);
        assert!(matches!(step(&mut skipper, &moment_at(1, seeking_to(target), later(300)), None), Step::Wait(_)));
        // Playing at the landing, but its read still parked in the gap.
        let still_parked = skipper.step(&moment_at(1, resumed_at(target), later(600)), |_| None, |_| Some(450));
        assert!(matches!(still_parked, Step::Wait(_)), "{still_parked:?}");
        // Playing past it.
        match step(&mut skipper, &moment_at(1, resumed_at(target + 0.2), later(900)), None) {
            Step::Skipped { skipped } => assert_eq!(skipped, target - 39.0, "counted from the stall"),
            other => panic!("{other:?}"),
        }
        assert!(!skipper.waiting(), "done");
    }

    #[test]
    fn a_stuck_landing_steps_on_from_itself_and_gives_up_without_a_notice() {
        // Review round 3, F2: the landing's keyframe lies in the gap, so mpv
        // stays in its seek with its read parked there.
        let start = t0();
        let mut skipper = Skipper::default();
        let first = landed(&mut skipper, start);
        // A long file, so the steps do not reach its end first.
        let long = |stall: Stall, at: Instant| Moment { duration: Some(1000.0), ..moment_at(1, stall, at) };
        let mut at = start;
        let mut previous = first;
        let mut steps = Vec::new();
        for n in 1..MAX_LANDINGS {
            // Not stuck before LANDING_STUCK, nor while a peer may bring it.
            let early = long(seeking_to(previous), at + LANDING_STUCK - SKIP_POLL);
            assert!(matches!(skipper.step(&early, |_| None, |_| Some(450)), Step::Wait(_)));
            let waiting = long(seeking_to(previous), at + LANDING_STUCK);
            assert!(matches!(skipper.step(&waiting, |_| None, |_| None), Step::Wait(_)), "no read stuck: wait");
            match skipper.step(&waiting, |_| None, |_| Some(450)) {
                Step::Land { target, landing } => {
                    assert_eq!(target, previous + LANDING_STEP_SECS * 2f64.powi(n as i32 - 1), "from the last landing, doubling");
                    steps.push(target - previous);
                    previous = target;
                    at = waiting.at;
                    skipper.landed(landing, at);
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(steps.len() as u32, MAX_LANDINGS - 1);
        // The last landing is stuck too: give up, no notice.
        match skipper.step(&long(seeking_to(previous), at + LANDING_STUCK), |_| None, |_| Some(450)) {
            Step::Drop(_) => {}
            other => panic!("{other:?}"),
        }
        assert!(!skipper.waiting(), "given up: nothing waits, nothing is shown");
        // A step that would land past the end gives up the same way.
        let mut skipper = Skipper::default();
        let first = landed(&mut skipper, start);
        let short_file = Moment { duration: Some(first + END_GUARD_SECS + 1.0), ..moment_at(1, seeking_to(first), start + LANDING_STUCK) };
        assert!(matches!(skipper.step(&short_file, |_| None, |_| Some(450)), Step::Drop(_)));
    }

    #[test]
    fn a_landing_the_viewer_leaves_is_dropped_without_a_notice() {
        let start = t0();
        let later = start + Duration::from_secs(1);
        // A seek of the viewer's own, elsewhere.
        let mut skipper = Skipper::default();
        landed(&mut skipper, start);
        assert!(matches!(step(&mut skipper, &moment_at(1, seeking_to(10.0), later), None), Step::Drop(_)));
        assert!(!skipper.waiting());
        // Playing before the landing (the viewer seeked back).
        let mut skipper = Skipper::default();
        landed(&mut skipper, start);
        assert!(matches!(step(&mut skipper, &moment_at(1, resumed_at(20.0), later), None), Step::Drop(_)));
        // Another load (the episode replayed or the next one).
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        assert!(matches!(step(&mut skipper, &moment_at(2, resumed_at(target), later), None), Step::Drop(_)));
        assert!(!skipper.waiting());
    }

    #[test]
    fn a_report_from_the_landings_gap_on_is_the_landings_own() {
        let start = t0();
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        // The landing's read parked in the gap and was judged a hole.
        skipper.report(event_at(450, 500));
        assert!(matches!(step(&mut skipper, &moment_at(1, seeking_to(target), start + SKIP_POLL), Some(450..500)), Step::Wait(_)));
        assert!(skipper.pending().is_none(), "dropped: the landing handles it");
        // A report before the gap waits for the landing to end.
        skipper.report(event_at(100, 150));
        assert!(matches!(step(&mut skipper, &moment_at(1, seeking_to(target), start + SKIP_POLL), None), Step::Wait(_)));
        assert!(skipper.pending().is_some());
    }
}

/// END TO END: a real engine, a loopback swarm missing pieces, the
/// production libmpv playing over `rillio://` or the HTTP route, and this
/// module's seek and skipper. Ignored by default (they need libmpv and the
/// media of [`test_media`]).
#[cfg(test)]
#[path = "hole_skip_e2e.rs"]
mod e2e;
