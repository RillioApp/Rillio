//! The shell's half of holes in a playing torrent (the engine's half, the
//! one owner of "is this a hole", is `rillio_streaming_server::holes`).
//!
//! Two jobs, both ending in the same move ([`Seeks::seek`]):
//!
//! 1. A SEEK ALWAYS WORKS. mpv runs a seek on its demuxer thread, after the
//!    read that thread is in returns (demux.c `thread_work`), and nothing
//!    interrupts a stream read but closing the stream. A read parked on a
//!    missing piece therefore held every seek until the file was closed.
//!    Now each seek of the player ([`Seeks::seek`]) releases the read of the
//!    playing torrent that is parked at that moment: it returns at once, and
//!    the demuxer thread runs the seek. A seek mpv answers from its own cache
//!    releases nothing; when it leaves the range the demuxer reads into, the
//!    parked read is no longer where playback waits, and the engine is told
//!    so (`Engine::bypass_player_reads`): its hole is never skipped from the
//!    end of the other range. Where that range starts is what the shell's
//!    own seeks say, never what `seekable-ranges` lists ([`Seeks`]).
//! 2. SKIP THE HOLE. The engine reports a hole under the player's read
//!    ([`HoleEvent`]); the read may be parked far ahead of the playhead
//!    (mpv reads ahead; on HTTP minutes of it). The [`Skipper`] keeps the
//!    report and moves the player past the gap only once playback is
//!    actually stuck there ([`Stall`]) and the engine still calls it a hole.
//!    It lands on the first keyframe past the gap when the file's own index
//!    says where that is, and otherwise short rather than long, stepping on
//!    from a landing that fell inside the gap by what the landings measured
//!    ([`plan`], [`Skipper`]). The player shows "Skipped 0:04, no peer has
//!    this part" (`rillio-hole-skipped`) only once playback runs past the
//!    landing; a skip given up on goes back to where playback stalled and
//!    shows nothing. When unsure, it does not skip: a false skip is worse than
//!    a stall, and the viewer's own seek always works.
//!
//! What a released read hands mpv (a read error over `rillio://`, for any
//! reread of the released offset within the release window; one read's worth
//! of zeros over HTTP), and why the release follows the seek: see
//! `stream_cb::PlayerSource`, `rillio_streaming_server::stream` and the
//! measurements behind them.

use std::ops::Range;
use std::time::{Duration, Instant};

use rillio_streaming_server::holes::{HoleEvent, ParkId, ParkedHole};
use rillio_streaming_server::Engine;
use serde_json::Value;

use crate::mpv::Mpv;

/// How far past the estimated end of the gap a landing without an index
/// aims ([`plan`], [`Skipper`]). mpv's seek starts decoding at the keyframe
/// at or before the target; a typical streaming encode puts one every 2 s
/// (x264's default keyint is 250 frames, about 10 s, but scene cuts add
/// many). Two seconds clears the common case; a landing whose keyframe still
/// falls in the gap is stepped on from.
pub(crate) const LANDING_MARGIN_SECS: f64 = 2.0;

/// How far past an indexed keyframe's time a landing on it aims. mpv's
/// precise seek starts at the keyframe at or before the target, so a target
/// a hair past the keyframe keeps a rounding of the target (or an MP4 edit
/// list shifting its decode times by a frame or two) from picking the
/// keyframe before it, inside the gap. Fifty milliseconds is about a frame
/// at common rates: the viewer misses at most that one frame.
pub(crate) const ON_KEYFRAME_SECS: f64 = 0.05;

/// Landings tried for one gap before the skipper gives up on it and puts
/// playback back where it stalled. Every landing after the first was stuck
/// inside the gap by the engine's own verdict, so none of them skipped any
/// video; what they cost is time, each one waiting for its park's verdict
/// (a settled search of its own, `SEARCH_SETTLE` and up to
/// `MIN_SEARCH_INTERVAL` before it). The stepped case needs seven in the
/// worst case measured (`tests::steps_past_a_gap_converge_from_the_short_side`:
/// a 16 s gap that starts in an 8 Mb/s part and ends in a 0.5 Mb/s one);
/// ten leaves room and still ends a hopeless case in minutes. A file whose
/// index is here lands on the first try.
pub(crate) const MAX_LANDINGS: u32 = 10;

/// How far before its target playback may report itself and still be at the
/// landing, and how far past it counts as running past it: mpv's precise
/// seek resumes at the target, give or take a few frames at any common frame
/// rate.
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

/// Where the range mpv's demuxer reads into starts, as the shell's own
/// seeks say (review round 4, B1). Never inferred from `seekable-ranges`:
/// mpv lists a range only to its last complete GOP, so the range read into
/// may hold data past its listed end, or be listed not at all (one
/// incomplete GOP), and an older range then looks like the one read into.
#[derive(Debug, Clone, PartialEq)]
enum ReadInto {
    /// Not known: every seek answered from the cache bypasses.
    Unknown,
    /// Playback is in the range read into, which starts at `start` seconds:
    /// the load's start, or the target of the last stream seek (the range
    /// starts at the keyframe at or before it; a seek between the two counts
    /// as leaving it, which errs on the bypass side).
    In { start: f64 },
    /// A seek answered from the cache took playback out of it. `end`: the
    /// time its data reached then (`cache-end`); `parks`: the reads parked
    /// then, now bypassed. Playback may come back to it only while those very
    /// parks are still parked: once one returns, mpv's demuxer reads into the
    /// range playback is in.
    Left { start: f64, end: f64, parks: Vec<ParkId> },
}

/// What one seek does about the playing torrent's parked read.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SeekPlan {
    /// Not answered from the cache: a stream seek. The parked read is
    /// released once the seek is queued.
    Release,
    /// From the cache, inside the range read into: nothing to do.
    Stay,
    /// From the cache, out of the range read into, or where it is not known:
    /// the parked reads are bypassed before the seek is queued.
    Bypass,
    /// From the cache, back into the range read into, whose parks are still
    /// the ones bypassed on leaving it: they count again once the seek is
    /// queued.
    Return(Vec<ParkId>),
}

/// What a seek does to the player and the engine ([`Seeks::seek_with`]).
pub(crate) trait SeekOps {
    fn set_time(&mut self, target: f64) -> Result<(), String>;
    /// Release the parked reads of the playing torrent; how many at once.
    fn release(&mut self) -> usize;
    /// Bypass them; the parks marked.
    fn bypass(&mut self) -> Vec<ParkId>;
    /// Count `parks` again, if they are all still those parks.
    fn unbypass(&mut self, parks: &[ParkId]) -> bool;
}

/// The player's seeks: the one way the viewer's seek and the skipper's
/// landings reach mpv (review round 4, B7: the shell keeps it behind one
/// lock per player, held by the skipper across a whole look, so a viewer's
/// seek is never overwritten by a landing decided before it).
#[derive(Debug)]
pub(crate) struct Seeks {
    load: u64,
    read_into: ReadInto,
}

impl Default for Seeks {
    fn default() -> Self {
        Self { load: 0, read_into: ReadInto::Unknown }
    }
}

impl Seeks {
    /// Load `load` was made with mpv's `start` option `start` (`None` or
    /// "none": from the beginning). A start that is not plain seconds leaves
    /// the range read into unknown.
    pub(crate) fn loaded(&mut self, load: u64, start: Option<&str>) {
        self.load = load;
        self.read_into = match start.filter(|s| *s != "none") {
            None => ReadInto::In { start: 0.0 },
            Some(s) => s.parse::<f64>().ok().filter(|s| s.is_finite() && *s >= 0.0).map_or(ReadInto::Unknown, |start| ReadInto::In { start }),
        };
    }

    /// What a seek to `target` in load `load` does, given whether mpv
    /// answers it from its cache and the time the data of the range playback
    /// is in reaches (`cache-end`).
    pub(crate) fn plan(&self, load: u64, cached: bool, cache_end: Option<f64>, target: f64) -> SeekPlan {
        if !cached {
            return SeekPlan::Release;
        }
        let read_into = if load == self.load { &self.read_into } else { &ReadInto::Unknown };
        match read_into {
            ReadInto::Unknown => SeekPlan::Bypass,
            ReadInto::In { start } => {
                if target >= *start && cache_end.is_some_and(|end| target <= end) {
                    SeekPlan::Stay
                } else {
                    SeekPlan::Bypass
                }
            }
            ReadInto::Left { start, end, parks } => {
                if target >= *start && target <= *end && !parks.is_empty() {
                    SeekPlan::Return(parks.clone())
                } else {
                    SeekPlan::Bypass
                }
            }
        }
    }

    /// Seek the player to `target` seconds in load `load`. A seek mpv answers
    /// from its cache releases nothing; one that leaves the range read into
    /// bypasses the playing torrent's parked read first, and one that comes
    /// back into it while the same parks are parked counts them again. Any
    /// other seek releases the parked read once the seek is queued, so a read
    /// parked on a missing piece does not hold it (one within
    /// `rillio_streaming_server::holes::JUMP_GRACE` of the reader's jump only
    /// once that is over). Returns how many parked reads were released at
    /// once.
    pub(crate) fn seek(&mut self, mpv: &Mpv, engine: Option<&Engine>, load: u64, target: f64) -> Result<usize, String> {
        let cache_state = mpv.get_property_string("demuxer-cache-state");
        let torrent = mpv.get_property_string("path").as_deref().and_then(stream_info_hash);
        let mut ops = PlayerOps { mpv, swarm: torrent.zip(engine) };
        self.seek_with(load, target, cache_state.as_deref(), &mut ops)
    }

    /// [`Self::seek`], with what it does to the player and the engine in
    /// `ops`.
    pub(crate) fn seek_with(&mut self, load: u64, target: f64, cache_state: Option<&str>, ops: &mut impl SeekOps) -> Result<usize, String> {
        let cache_end = cache_ranges(cache_state).1;
        let plan = self.plan(load, cached(cache_state, target), cache_end, target);
        tracing::debug!("holes: seek to {target:.3}s (load {load}): {plan:?}; the range read into {:?}, cache-end {cache_end:?}", self.read_into);
        if load != self.load {
            // A load this never saw made (cannot happen: the shell records
            // each under the same lock): nothing about it is known.
            self.load = load;
            self.read_into = ReadInto::Unknown;
        }
        match plan {
            SeekPlan::Release => {
                ops.set_time(target)?;
                // AFTER the seek is queued: released before it, the
                // stand-in is read and the read parks again before the seek
                // is there to run (measured, stream_cb::PlayerSource).
                let released = ops.release();
                self.read_into = ReadInto::In { start: target };
                tracing::debug!("holes: seek to {target:.3}s released {released} parked player reads");
                Ok(released)
            }
            SeekPlan::Stay => {
                ops.set_time(target)?;
                Ok(0)
            }
            SeekPlan::Bypass => {
                // BEFORE the seek is queued: the skipper must never see a
                // stall at the end of another range as the parked read's.
                let parks = ops.bypass();
                tracing::debug!("holes: seek to {target:.3}s from the cache, out of the range read into: {} parked player reads bypassed", parks.len());
                if let ReadInto::In { start } = self.read_into {
                    // With no cache-end reported, nothing past its start
                    // counts as the range: a seek back bypasses.
                    self.read_into = ReadInto::Left { start, end: cache_end.unwrap_or(start), parks };
                }
                ops.set_time(target)?;
                Ok(0)
            }
            SeekPlan::Return(parks) => {
                ops.set_time(target)?;
                // AFTER the seek is queued: playback is not back on those
                // reads before it.
                if ops.unbypass(&parks) {
                    if let ReadInto::Left { start, .. } = self.read_into {
                        self.read_into = ReadInto::In { start };
                    }
                    tracing::debug!("holes: seek to {target:.3}s from the cache, back into the range read into: its parked reads count again");
                } else {
                    // One of them returned: the demuxer may read into
                    // another range now. Bypass whatever is parked.
                    let parks = ops.bypass();
                    tracing::debug!("holes: seek to {target:.3}s from the cache: the reads bypassed on leaving it moved on; {} parked player reads bypassed", parks.len());
                }
                Ok(0)
            }
        }
    }
}

/// [`SeekOps`] on the player and, when it plays a torrent of the engine,
/// the engine.
struct PlayerOps<'a> {
    mpv: &'a Mpv,
    swarm: Option<(String, &'a Engine)>,
}

impl SeekOps for PlayerOps<'_> {
    fn set_time(&mut self, target: f64) -> Result<(), String> {
        self.mpv.set_property("time-pos", &format!("{target:.3}"))
    }

    fn release(&mut self) -> usize {
        self.swarm.as_ref().map_or(0, |(ih, engine)| engine.release_player_reads(ih))
    }

    fn bypass(&mut self) -> Vec<ParkId> {
        self.swarm.as_ref().map_or_else(Vec::new, |(ih, engine)| engine.bypass_player_reads(ih))
    }

    fn unbypass(&mut self, parks: &[ParkId]) -> bool {
        self.swarm.as_ref().is_some_and(|(ih, engine)| engine.unbypass_player_reads(ih, parks))
    }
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

/// What the skipper asks the engine (a trait so the tests can answer).
pub(crate) trait Swarm {
    /// `Engine::open_hole` for the report's read: the gap while the read is
    /// still parked where it was reported and the verdict is still a hole.
    fn open_hole(&self, event: &HoleEvent) -> Option<Range<u64>>;
    /// `Engine::player_hole`: where the player's read of the file is
    /// parked, and on which gap, while that park's own verdict is a hole.
    fn player_hole(&self, info_hash: &str, file_idx: usize) -> Option<ParkedHole>;
    /// `Engine::keyframe_from`: the time of the first keyframe whose reads
    /// all start at or past byte `from`, by the file's index, when it is
    /// here.
    fn keyframe_from(&self, info_hash: &str, file_idx: usize, from: u64) -> Option<f64>;
}

/// [`Swarm`] on the engine. `runtime` is the engine's: the keyframe lookup
/// opens a file stream, which librqbit makes inside a runtime.
pub(crate) struct EngineSwarm<'a> {
    pub engine: &'a Engine,
    pub runtime: &'a tokio::runtime::Handle,
}

impl Swarm for EngineSwarm<'_> {
    fn open_hole(&self, event: &HoleEvent) -> Option<Range<u64>> {
        self.engine.open_hole(event.reader, event.at)
    }

    fn player_hole(&self, info_hash: &str, file_idx: usize) -> Option<ParkedHole> {
        self.engine.player_hole(info_hash, file_idx)
    }

    fn keyframe_from(&self, info_hash: &str, file_idx: usize, from: u64) -> Option<f64> {
        self.runtime.block_on(self.engine.keyframe_from(info_hash, file_idx, from)).map(|k| k.secs)
    }
}

fn overlaps(a: &Range<u64>, b: &Range<u64>) -> bool {
    a.start < b.end && b.start < a.end
}

/// A landing past a gap, from its seek until playback runs past it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Landing {
    /// The player's load it happened in (a new `loadfile` drops it).
    load: u64,
    info_hash: String,
    file_idx: usize,
    /// The gap being landed past, file bytes.
    gap: Range<u64>,
    /// Where the first gap of this skip started (a landing may fall into the
    /// next gap and step on past that one too).
    first_gap_start: u64,
    /// The playback position when the read first stalled on it.
    stalled_at: f64,
    /// The stall, as a measured point: the time the data held ended at and
    /// the byte the read was parked at.
    stall_point: (f64, u64),
    /// The bytes a second the landings convert the gap's bytes at: the
    /// highest any measurement showed ([`plan`], [`Skipper`]).
    rate: f64,
    target: f64,
    /// Aimed at a keyframe the file's index named.
    exact: bool,
    landings: u32,
    /// When its seek was made ([`Skipper::landed`]).
    seeked_at: Instant,
}

/// Where a landing aims without an index: from a measured point (a time,
/// and the byte a read from there starts at), the rest of the gap at `rate`
/// bytes a second, plus [`LANDING_MARGIN_SECS`].
///
/// The bound: if the gap's bitrate from the point on is at most `rate`, the
/// first keyframe past the gap, K, is at or after the point's keyframe plus
/// the rest of the gap at `rate`, so the landing is at most the margin plus
/// the distance from the point's keyframe to the point past K. From the
/// stall that distance is nil (the data held ends there); from a landing it
/// is at most the keyframe interval it fell in. A gap denser than `rate`
/// lands longer than that.
fn aim(from: (f64, u64), gap_end: u64, rate: f64) -> f64 {
    from.0 + gap_end.saturating_sub(from.1) as f64 / rate + LANDING_MARGIN_SECS
}

/// The first landing past a hole: its target, the rate it converted at,
/// and whether the file's index named it. Given the playing file's duration,
/// the position playback is stuck at, the time the data the demuxer holds
/// ends at (`held_until`, mpv's `cache-end`), the playing bitrate (mpv's
/// `video-bitrate` plus `audio-bitrate`, bits per second) and the index's
/// first keyframe past the gap. `Err`: nothing to land on.
///
/// With the index the landing is that keyframe ([`ON_KEYFRAME_SECS`] past
/// it): exact. Without it the data the demuxer holds ends where the read is
/// parked (`event.at`), so the landing [`aim`]s from there: the rest of the
/// gap past `held_until`, at the higher of the file's average bitrate and
/// the playing one, plus [`LANDING_MARGIN_SECS`]. It errs short whenever the
/// gap is no denser than that rate (review round 3, F3: converted at the
/// average, a gap in a dense part landed 3.1 s past the first keyframe after
/// it); a gap denser than both lands long by the difference (review round 4,
/// B2 corrected the claim that it never does). Only the gap's own bytes are
/// converted, so a bitrate that varies elsewhere in the file cannot turn a
/// short gap into a long skip (review round 2). The anchor is `held_until`,
/// not the playhead: the playhead stops short of it by what the demuxer still
/// holds ([`STALL_AT_GAP_SECS`] at most). An index keyframe at or before
/// `held_until` contradicts what is playing and is not used.
pub(crate) fn plan(event: &HoleEvent, duration: f64, position: f64, held_until: f64, bitrate: Option<f64>, keyframe: Option<f64>) -> Result<(f64, f64, bool), String> {
    if !(duration.is_finite() && duration > 0.0) || event.file_len == 0 {
        return Err("the playing file has no duration".into());
    }
    let average = event.file_len as f64 / duration;
    let playing = bitrate.filter(|b| b.is_finite()).map_or(0.0, |b| b / 8.0);
    let rate = average.max(playing);
    let from = held_until.max(position);
    let (target, exact) = match keyframe.filter(|&k| k.is_finite() && k > from) {
        Some(k) => (k + ON_KEYFRAME_SECS, true),
        None => (aim((from, event.at), event.gap_end, rate), false),
    };
    if target > duration - END_GUARD_SECS {
        return Err(format!("the gap runs to {target:.1}s of {duration:.1}s, nothing left to land on"));
    }
    Ok((target, rate, exact))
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
    /// The landings found no way past the gap: seek back to `back_to` (where
    /// playback stalled) and show nothing. Its reports are dropped from now
    /// on, for this load.
    GiveUp { back_to: f64, reason: String },
}

/// A gap the skipper gave up on, for the rest of a load.
#[derive(Debug, Clone)]
struct GivenUp {
    load: u64,
    info_hash: String,
    file_idx: usize,
    gap: Range<u64>,
}

/// The hole skipper's memory: the latest report waiting for the playhead,
/// the landing in flight, and the gaps given up on.
#[derive(Debug, Default)]
pub(crate) struct Skipper {
    pending: Option<HoleEvent>,
    landing: Option<Landing>,
    given_up: Vec<GivenUp>,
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

    /// One look. A report waits while a landing is in flight (review round
    /// 4, B4: it may be a second gap's) and is judged once the landing ends:
    /// `swarm.open_hole` drops it then if it went stale.
    pub(crate) fn step(&mut self, now: &Moment, swarm: &impl Swarm) -> Step {
        self.given_up.retain(|g| g.load == now.load);
        if self.landing.is_some() {
            return self.follow(now, swarm);
        }
        let Some(event) = self.pending.as_ref() else {
            return Step::Idle;
        };
        if now.torrent.as_deref() != Some(event.info_hash.as_str()) {
            self.pending = None;
            return Step::Drop("the player no longer plays that torrent".into());
        }
        let reported = event.gap_start..event.gap_end;
        if self.given_up.iter().any(|g| g.info_hash == event.info_hash && g.file_idx == event.file_idx && overlaps(&g.gap, &reported)) {
            self.pending = None;
            return Step::Drop("a gap given up on: playback stays where it stalled".into());
        }
        let Some(gap) = swarm.open_hole(event) else {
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
        let keyframe = swarm.keyframe_from(&event.info_hash, event.file_idx, event.gap_end);
        match plan(&event, duration, position, held_until, now.bitrate, keyframe) {
            Ok((target, rate, exact)) => Step::Land {
                target,
                landing: Landing {
                    load: now.load,
                    info_hash: event.info_hash,
                    file_idx: event.file_idx,
                    gap: event.gap_start..event.gap_end,
                    first_gap_start: event.gap_start,
                    stalled_at: position,
                    stall_point: (held_until.max(position), event.at),
                    rate,
                    target,
                    exact,
                    landings: 1,
                    seeked_at: now.at,
                },
            },
            Err(reason) => {
                self.given_up.push(GivenUp { load: now.load, info_hash: event.info_hash, file_idx: event.file_idx, gap: event.gap_start..event.gap_end });
                Step::Drop(reason)
            }
        }
    }

    /// The landing in flight: resumed past it, stuck in the gap, or left.
    fn follow(&mut self, now: &Moment, swarm: &impl Swarm) -> Step {
        let landing = self.landing.clone().expect("a landing in flight");
        if now.load != landing.load || now.torrent.as_deref() != Some(landing.info_hash.as_str()) {
            self.landing = None;
            return Step::Drop("the player moved on to another load".into());
        }
        let Some(position) = now.stall.position else {
            return Step::Wait("position unknown".into());
        };
        // The seek was just queued: mpv may not report it yet.
        if now.at.saturating_duration_since(landing.seeked_at) < SKIP_POLL {
            return Step::Wait("the landing's seek was just made".into());
        }
        match now.stall.seeking {
            None => Step::Wait("seek state unknown".into()),
            Some(false) => {
                if position < landing.target - LANDED_SLACK_SECS {
                    self.landing = None;
                    return Step::Drop(format!("playback is at {position:.1}s, before the landing at {:.1}s: the viewer moved", landing.target));
                }
                // Past the landing: done, whatever is parked further on
                // (review round 4, B4: read-ahead in a second gap).
                if position >= landing.target + LANDED_SLACK_SECS {
                    self.landing = None;
                    return Step::Skipped { skipped: landing.target - landing.stalled_at };
                }
                // At the landing, not past it yet: stuck there only on its
                // own gap's verdict.
                if now.stall.user_paused == Some(false) && now.stall.paused_for_cache == Some(true) {
                    if let Some(hole) = swarm.player_hole(&landing.info_hash, landing.file_idx).filter(|h| overlaps(&h.gap, &landing.gap)) {
                        return self.step_on(&landing, hole, now, swarm);
                    }
                }
                Step::Wait("playing from the landing".into())
            }
            Some(true) => {
                // While a seek runs, time-pos is its target: another target
                // is the viewer's own seek.
                if (position - landing.target).abs() > LANDED_SLACK_SECS {
                    self.landing = None;
                    return Step::Drop(format!("a seek to {position:.1}s, not the landing at {:.1}s: the viewer moved", landing.target));
                }
                if now.stall.user_paused != Some(false) {
                    return Step::Wait("paused by the viewer".into());
                }
                // Stuck only on the engine's own verdict on the landing's
                // park (review round 4, B3): a peer may still bring it.
                match swarm.player_hole(&landing.info_hash, landing.file_idx) {
                    None => Step::Wait("the landing's seek waits on data a peer may bring".into()),
                    Some(hole) if overlaps(&hole.gap, &landing.gap) => self.step_on(&landing, hole, now, swarm),
                    // mpv's one reader is the landing's: parked on a hole
                    // past this gap, the landing fell into the next one.
                    Some(hole) if hole.gap.start >= landing.gap.end => self.step_on(&landing, hole, now, swarm),
                    Some(_) => Step::Wait("a hole before the landing's gap: not the landing's read".into()),
                }
            }
        }
    }

    /// The landing is stuck: its read is parked at `hole.at` on `hole.gap`,
    /// by the engine's verdict. Land again, on the index's keyframe past the
    /// gap if there is one past this landing, otherwise [`aim`]ing from this
    /// landing's point at the highest rate measured so far: every step errs
    /// short of the gap's end at the rates seen, and moves on by at least
    /// [`LANDING_MARGIN_SECS`].
    fn step_on(&mut self, landing: &Landing, hole: ParkedHole, now: &Moment, swarm: &impl Swarm) -> Step {
        let gap = if overlaps(&hole.gap, &landing.gap) {
            landing.gap.start.min(hole.gap.start)..landing.gap.end.max(hole.gap.end)
        } else {
            hole.gap.clone()
        };
        let landing = Landing { gap, ..landing.clone() };
        if landing.landings >= MAX_LANDINGS {
            return self.give_up(&landing, format!("{} landings past this gap fell inside it", landing.landings));
        }
        let point = (landing.target, hole.at);
        let (h0, a0) = landing.stall_point;
        // The bytes a second between the stall and this landing: at least
        // that much the gap holds (the landing's keyframe is at or before its
        // target, so this under-counts it).
        let secant = if point.1 > a0 && point.0 > h0 { (point.1 - a0) as f64 / (point.0 - h0) } else { 0.0 };
        let rate = landing.rate.max(secant);
        let keyframe = swarm.keyframe_from(&landing.info_hash, landing.file_idx, landing.gap.end).filter(|&k| k + ON_KEYFRAME_SECS > landing.target);
        let (target, exact) = match keyframe {
            Some(k) => (k + ON_KEYFRAME_SECS, true),
            None => (aim(point, landing.gap.end, rate), false),
        };
        if let Some(duration) = now.duration.filter(|d| target > d - END_GUARD_SECS) {
            return self.give_up(&landing, format!("the gap runs to {target:.1}s of {duration:.1}s, nothing left to land on"));
        }
        tracing::info!(
            "holes: {}#{}: the landing at {:.1}s is stuck (read parked at byte {} in bytes {}..{}); landing at {target:.1}s ({})",
            landing.info_hash,
            landing.file_idx,
            landing.target,
            hole.at,
            landing.gap.start,
            landing.gap.end,
            if exact { "the index's keyframe" } else { "measured" }
        );
        self.landing = None;
        Step::Land { target, landing: Landing { target, rate, exact, landings: landing.landings + 1, seeked_at: now.at, ..landing } }
    }

    /// Give up on `landing`'s gap for the rest of the load: back to where
    /// playback stalled, nothing shown (review round 4, B5).
    fn give_up(&mut self, landing: &Landing, reason: String) -> Step {
        self.landing = None;
        self.given_up.push(GivenUp {
            load: landing.load,
            info_hash: landing.info_hash.clone(),
            file_idx: landing.file_idx,
            gap: landing.first_gap_start.min(landing.gap.start)..landing.gap.end,
        });
        Step::GiveUp { back_to: landing.stalled_at, reason }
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
    /// The skip was given up on: the player was put back at `back_to`.
    GaveUp { back_to: f64 },
}

/// One look of the skipper at the player of load `load`, the move made
/// (the shell's skipper thread, and the end-to-end tests). `seeks` is the
/// player's, held for the whole look ([`Seeks`]); `runtime` the engine's.
pub(crate) fn look(mpv: &Mpv, engine: &Engine, runtime: &tokio::runtime::Handle, seeks: &mut Seeks, load: u64, skipper: &mut Skipper) -> Looked {
    look_with(mpv, engine, &EngineSwarm { engine, runtime }, seeks, load, skipper)
}

/// [`look`], asking the engine through `swarm` (the end-to-end tests hide
/// the file's index with it).
pub(crate) fn look_with(mpv: &Mpv, engine: &Engine, swarm: &impl Swarm, seeks: &mut Seeks, load: u64, skipper: &mut Skipper) -> Looked {
    if !skipper.waiting() {
        return Looked::Nothing;
    }
    let now = Moment::from_player(mpv, load);
    let step = skipper.step(&now, swarm);
    match step {
        Step::Idle | Step::Wait(_) => Looked::Nothing,
        Step::Drop(reason) => {
            tracing::info!("holes: not skipping: {reason}");
            Looked::Nothing
        }
        Step::Land { target, landing } => {
            let position = now.stall.position().unwrap_or(f64::NAN);
            tracing::warn!(
                "holes: {}#{}: playback stuck at {position:.1}s, no peer has bytes {}..{}; landing at {target:.1}s ({}, landing {})",
                landing.info_hash,
                landing.file_idx,
                landing.gap.start,
                landing.gap.end,
                if landing.exact { "the index's keyframe past the gap" } else { "no index here: measured, short of the gap's end" },
                landing.landings
            );
            match seeks.seek(mpv, Some(engine), load, target) {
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
        Step::GiveUp { back_to, reason } => {
            tracing::warn!("holes: giving up on the skip ({reason}); back to {back_to:.1}s, where playback stalled");
            if let Err(e) = seeks.seek(mpv, Some(engine), load, back_to) {
                tracing::error!("holes: the seek back to {back_to:.1}s failed: {e}");
            }
            Looked::GaveUp { back_to }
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

    /// The engine's answers, as a test sets them.
    #[derive(Default)]
    struct Answers {
        open: Option<Range<u64>>,
        hole: Option<ParkedHole>,
        keyframe: Option<f64>,
    }

    impl Swarm for Answers {
        fn open_hole(&self, _: &HoleEvent) -> Option<Range<u64>> {
            self.open.clone()
        }

        fn player_hole(&self, _: &str, _: usize) -> Option<ParkedHole> {
            self.hole.clone()
        }

        fn keyframe_from(&self, _: &str, _: usize, _: u64) -> Option<f64> {
            self.keyframe
        }
    }

    fn open(gap: Option<Range<u64>>) -> Answers {
        Answers { open: gap, ..Answers::default() }
    }

    /// The landing's read parked at `at` on `gap`, by the engine's verdict.
    fn parked(at: u64, gap: Range<u64>) -> Answers {
        Answers { hole: Some(ParkedHole { at, gap }), ..Answers::default() }
    }

    /// A step with the engine answering "still a hole: `gap`", no stuck
    /// read and no index.
    fn step(skipper: &mut Skipper, now: &Moment, gap: Option<Range<u64>>) -> Step {
        skipper.step(now, &open(gap))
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

    /// What a seek did, as [`Seeks::seek_with`] tells its [`SeekOps`].
    #[derive(Debug, Clone, PartialEq)]
    enum Op {
        Set(f64),
        Release,
        Bypass,
        Unbypass(bool),
    }

    /// A player and an engine for [`Seeks`]: one read parked, park number
    /// `park`; `returned` once it has come back (a later one parked).
    struct FakeOps {
        ops: Vec<Op>,
        park: u64,
        bypassed: Option<u64>,
    }

    impl FakeOps {
        fn new() -> Self {
            Self { ops: Vec::new(), park: 1, bypassed: None }
        }

        /// The parked read returned and the next one parked.
        fn next_park(&mut self) {
            self.park += 1;
            self.bypassed = None;
        }

        fn take(&mut self) -> Vec<Op> {
            std::mem::take(&mut self.ops)
        }
    }

    impl SeekOps for FakeOps {
        fn set_time(&mut self, target: f64) -> Result<(), String> {
            self.ops.push(Op::Set(target));
            Ok(())
        }

        fn release(&mut self) -> usize {
            self.ops.push(Op::Release);
            1
        }

        fn bypass(&mut self) -> Vec<ParkId> {
            self.ops.push(Op::Bypass);
            self.bypassed = Some(self.park);
            vec![ParkId { reader: 7, park: self.park }]
        }

        fn unbypass(&mut self, parks: &[ParkId]) -> bool {
            let back = self.bypassed.is_some_and(|p| parks == [ParkId { reader: 7, park: p }]);
            if back {
                self.bypassed = None;
            }
            self.ops.push(Op::Unbypass(back));
            back
        }
    }

    /// `demuxer-cache-state` with `ranges` listed and `cache-end`.
    fn cache(ranges: &[(f64, f64)], end: f64) -> String {
        let listed: Vec<String> = ranges.iter().map(|(s, e)| format!(r#"{{"start":{s},"end":{e}}}"#)).collect();
        format!(r#"{{"seekable-ranges":[{}],"cache-end":{end}}}"#, listed.join(","))
    }

    #[test]
    fn a_cached_seek_before_the_range_read_into_bypasses_however_the_ranges_are_listed() {
        // Review round 4, B1 (measured on hole_skip::e2e over HTTP): watched
        // 0 to 8 s, then a seek to 38.9 s, one second before the gap. The
        // range read into holds one incomplete GOP: mpv does not list it.
        // Stalled at the gap, it lists only the older range, with the data
        // read into ending at 39.833 s.
        let mut seeks = Seeks::default();
        seeks.loaded(1, None);
        let mut ops = FakeOps::new();
        let watched = cache(&[(0.0, 7.958)], 8.875);
        seeks.seek_with(1, 38.9, Some(&watched), &mut ops).unwrap();
        assert_eq!(ops.take(), vec![Op::Set(38.9), Op::Release], "not cached: a stream seek, released");
        let at_gap = cache(&[(0.0, 7.958)], 39.833);
        seeks.seek_with(1, 2.0, Some(&at_gap), &mut ops).unwrap();
        assert_eq!(ops.take(), vec![Op::Bypass, Op::Set(2.0)], "back into the older range: bypassed before the seek");
    }

    #[test]
    fn a_cached_seek_inside_the_range_read_into_stays_and_one_back_into_it_counts_its_parks_again() {
        let mut seeks = Seeks::default();
        seeks.loaded(1, None);
        let mut ops = FakeOps::new();
        // Playing from 300 s, the data read into reaching 305 s; an older
        // range 0 to 58 s.
        seeks.seek_with(1, 300.0, Some(&cache(&[(0.0, 57.958)], 58.5)), &mut ops).unwrap();
        ops.take();
        let state = cache(&[(0.0, 57.958), (300.0, 303.958)], 305.0);
        seeks.seek_with(1, 303.5, Some(&state), &mut ops).unwrap();
        assert_eq!(ops.take(), vec![Op::Set(303.5)], "inside it: nothing to do");
        // Out of it (into the older range), then back into it while the
        // read bypassed on leaving is still parked (review round 4, B6).
        seeks.seek_with(1, 30.0, Some(&state), &mut ops).unwrap();
        assert_eq!(ops.take(), vec![Op::Bypass, Op::Set(30.0)]);
        let in_older = cache(&[(0.0, 57.958), (300.0, 303.958)], 58.5);
        seeks.seek_with(1, 302.0, Some(&in_older), &mut ops).unwrap();
        assert_eq!(ops.take(), vec![Op::Set(302.0), Op::Unbypass(true)], "back in: its parks count again, after the seek");
        seeks.seek_with(1, 303.0, Some(&state), &mut ops).unwrap();
        assert_eq!(ops.take(), vec![Op::Set(303.0)], "in it again");
        // Out again; meanwhile the parked read returns and another parks
        // (mpv's demuxer reads into the older range now): coming back must
        // not count that one.
        seeks.seek_with(1, 30.0, Some(&state), &mut ops).unwrap();
        ops.take();
        ops.next_park();
        seeks.seek_with(1, 302.0, Some(&in_older), &mut ops).unwrap();
        assert_eq!(ops.take(), vec![Op::Set(302.0), Op::Unbypass(false), Op::Bypass], "another read is parked: bypassed");
        // Past the data read into, into a later cached range: bypassed.
        let mut seeks = Seeks::default();
        seeks.loaded(1, None);
        seeks.seek_with(1, 300.0, None, &mut ops).unwrap();
        ops.take();
        let later = cache(&[(300.0, 303.958), (400.0, 450.0)], 305.0);
        seeks.seek_with(1, 420.0, Some(&later), &mut ops).unwrap();
        assert_eq!(ops.take(), vec![Op::Bypass, Op::Set(420.0)]);
    }

    #[test]
    fn where_the_range_read_into_starts_is_not_known_every_cached_seek_bypasses() {
        let state = cache(&[(0.0, 50.0)], 50.0);
        let mut ops = FakeOps::new();
        // A start that is not plain seconds.
        let mut seeks = Seeks::default();
        seeks.loaded(1, Some("50%"));
        seeks.seek_with(1, 10.0, Some(&state), &mut ops).unwrap();
        assert_eq!(ops.take(), vec![Op::Bypass, Op::Set(10.0)]);
        // A load it did not see made.
        let mut seeks = Seeks::default();
        seeks.loaded(1, None);
        seeks.seek_with(2, 10.0, Some(&state), &mut ops).unwrap();
        assert_eq!(ops.take(), vec![Op::Bypass, Op::Set(10.0)]);
        // A load from 40 s: a seek back before that is out of it.
        let mut seeks = Seeks::default();
        seeks.loaded(1, Some("40"));
        seeks.seek_with(1, 45.0, Some(&state), &mut ops).unwrap();
        assert_eq!(ops.take(), vec![Op::Set(45.0)], "inside it");
        seeks.seek_with(1, 10.0, Some(&state), &mut ops).unwrap();
        assert_eq!(ops.take(), vec![Op::Bypass, Op::Set(10.0)]);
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
        assert_eq!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, None, None), Ok((39.0 + HELD + 10.0 + LANDING_MARGIN_SECS, 10.0, false)));
    }

    #[test]
    fn the_first_landing_errs_short_at_the_playing_bitrate() {
        // Review round 3, F3. The file averages 10 bytes/s; it plays at 40
        // bytes/s (320 b/s) here: the gap's 100 bytes are 2.5 s, not 10.
        assert_eq!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, Some(320.0), None), Ok((39.0 + HELD + 2.5 + LANDING_MARGIN_SECS, 40.0, false)));
        // Playing under the average: the average, the shorter of the two.
        assert_eq!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, Some(8.0), None), Ok((39.0 + HELD + 10.0 + LANDING_MARGIN_SECS, 10.0, false)));
        // Nonsense is ignored.
        assert_eq!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, Some(f64::NAN), None), Ok((39.0 + HELD + 10.0 + LANDING_MARGIN_SECS, 10.0, false)));
    }

    #[test]
    fn the_first_landing_is_the_indexed_keyframe_past_the_gap() {
        // Review round 4, B2: the file's index names the first keyframe past
        // the gap; the landing is a hair past it, whatever the bitrates.
        assert_eq!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, Some(320.0), Some(46.0)), Ok((46.0 + ON_KEYFRAME_SECS, 40.0, true)));
        // A keyframe at or before the data held contradicts what plays: not
        // used.
        assert_eq!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, None, Some(39.5)), Ok((39.0 + HELD + 10.0 + LANDING_MARGIN_SECS, 10.0, false)));
        assert!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, None, Some(96.0)).is_err(), "nothing left to land on");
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
        let (target, _, _) = plan(&event(500), 100.0, stall, stall + HELD, None, None).unwrap();
        let skipped = target - stall;
        assert!(skipped <= bound + 1e-9, "skipped {skipped:.1}s for a gap of {gap_at_average_bitrate:.1}s at the average bitrate (bound {bound:.2}s)");
    }

    #[test]
    fn never_skips_backwards_or_off_the_end() {
        // A gap that, as reported, ends before the read (cannot happen; no
        // negative skip if it did): past the data held by the margin.
        assert_eq!(plan(&event(100), 100.0, 30.0, 30.0 + HELD, None, None).map(|p| p.0), Ok(30.0 + HELD + LANDING_MARGIN_SECS));
        assert!(plan(&event_at(400, 990), 100.0, 40.0, 40.0 + HELD, None, None).is_err(), "nothing left to land on");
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
        // At the landing, not past it yet.
        assert!(matches!(step(&mut skipper, &moment_at(1, resumed_at(target), later(600)), None), Step::Wait(_)));
        // Playing past it.
        match step(&mut skipper, &moment_at(1, resumed_at(target + LANDED_SLACK_SECS), later(900)), None) {
            Step::Skipped { skipped } => assert_eq!(skipped, target - 39.0, "counted from the stall"),
            other => panic!("{other:?}"),
        }
        assert!(!skipper.waiting(), "done");
    }

    #[test]
    fn a_landing_is_stuck_only_on_its_own_gaps_verdict() {
        // Review round 4, B3: the engine names where the player's read is
        // parked only on that park's own hole verdict; the skipper steps on
        // only from one in the landing's gap (or past it, while mpv is in
        // the landing's seek: the landing fell into the next gap).
        let start = t0();
        let later = start + Duration::from_secs(60);
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        assert!(matches!(skipper.step(&moment_at(1, seeking_to(target), later), &Answers::default()), Step::Wait(_)), "no verdict: wait");
        let before = parked(100, 100..150);
        assert!(matches!(skipper.step(&moment_at(1, seeking_to(target), later), &before), Step::Wait(_)), "a hole before the landing's gap is not the landing's");
        assert!(matches!(skipper.step(&moment_at(1, seeking_to(target), later), &parked(450, 400..500)), Step::Land { .. }), "its own gap");
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        match skipper.step(&moment_at(1, seeking_to(target), later), &parked(620, 600..700)) {
            Step::Land { landing, .. } => assert_eq!(landing.gap, 600..700, "the next gap is the one landed past now"),
            other => panic!("{other:?}"),
        }
        // Resumed at the landing and waiting for data: only its own gap.
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        let waiting = playing(Some("yes"), Some(target), Some(&format!(r#"{{"cache-end":{}}}"#, target + 0.5)));
        assert!(matches!(skipper.step(&moment_at(1, waiting.clone(), later), &parked(620, 600..700)), Step::Wait(_)));
        assert!(matches!(skipper.step(&moment_at(1, waiting, later), &parked(450, 400..500)), Step::Land { .. }));
    }

    #[test]
    fn a_stuck_landing_steps_on_by_what_it_measured_and_gives_up_back_where_playback_stalled() {
        // The landing's keyframe lies in the gap: mpv stays in its seek with
        // its read parked there, the engine's verdict a hole.
        let start = t0();
        let mut skipper = Skipper::default();
        let first = landed(&mut skipper, start);
        // A long file, so the steps do not reach its end first.
        let long = |stall: Stall, at: Instant| Moment { duration: Some(10_000.0), ..moment_at(1, stall, at) };
        let mut at = start;
        let mut previous = first;
        let mut rate = 10.0;
        for n in 1..MAX_LANDINGS {
            at += Duration::from_secs(60);
            // Parked 10 bytes further into the gap each time.
            let parked_at = 400 + 10 * n as u64;
            match skipper.step(&long(seeking_to(previous), at), &parked(parked_at, 400..500)) {
                Step::Land { target, landing } => {
                    // From the stall point (39.75 s, byte 400) to here.
                    let secant = (parked_at - 400) as f64 / (previous - (39.0 + HELD));
                    rate = f64::max(rate, secant);
                    let aimed = previous + (500 - parked_at) as f64 / rate + LANDING_MARGIN_SECS;
                    assert!((target - aimed).abs() < 1e-9, "landing {n}: {target} from the last landing, by the rate measured ({aimed})");
                    assert!(target >= previous + LANDING_MARGIN_SECS, "moves on");
                    previous = target;
                    skipper.landed(landing, at);
                }
                other => panic!("{other:?}"),
            }
        }
        // The last landing is stuck too: give up, back to the stall.
        at += Duration::from_secs(60);
        match skipper.step(&long(seeking_to(previous), at), &parked(499, 400..500)) {
            Step::GiveUp { back_to, .. } => assert_eq!(back_to, 39.0, "back where playback stalled"),
            other => panic!("{other:?}"),
        }
        assert!(!skipper.waiting(), "nothing waits, nothing is shown");
        // A step that would land past the end gives up the same way.
        let mut skipper = Skipper::default();
        let first = landed(&mut skipper, start);
        let short_file = Moment { duration: Some(first + END_GUARD_SECS + 1.0), ..moment_at(1, seeking_to(first), start + Duration::from_secs(60)) };
        assert!(matches!(skipper.step(&short_file, &parked(450, 400..500)), Step::GiveUp { back_to, .. } if back_to == 39.0));
    }

    #[test]
    fn a_stuck_landing_steps_on_to_the_indexed_keyframe_once_it_is_here() {
        let start = t0();
        let mut skipper = Skipper::default();
        let first = landed(&mut skipper, start);
        let stuck = Answers { keyframe: Some(first + 3.0), ..parked(450, 400..500) };
        match skipper.step(&moment_at(1, seeking_to(first), start + Duration::from_secs(60)), &stuck) {
            Step::Land { target, .. } => assert_eq!(target, first + 3.0 + ON_KEYFRAME_SECS),
            other => panic!("{other:?}"),
        }
        // An indexed landing that is stuck anyway (its keyframe's reads in
        // the gap after all) is not landed on again: measured steps go on.
        let mut skipper = Skipper::default();
        let first = landed(&mut skipper, start);
        let same = Answers { keyframe: Some(first - ON_KEYFRAME_SECS), ..parked(450, 400..500) };
        match skipper.step(&moment_at(1, seeking_to(first), start + Duration::from_secs(60)), &same) {
            Step::Land { target, landing } => assert!(target > first && !landing.exact, "{target}"),
            other => panic!("{other:?}"),
        }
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
    fn a_report_during_a_landing_waits_for_it_to_end() {
        // Review round 4, B4: read-ahead parked in a second gap, reported
        // while the landing past the first is in flight: kept, and judged
        // once the landing is done.
        let start = t0();
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        skipper.report(event_at(600, 700));
        let _ = skipper.step(&moment_at(1, seeking_to(target), start + SKIP_POLL), &open(Some(600..700)));
        assert!(skipper.pending().is_some(), "the second gap's report waits for the landing to end");
        let done = skipper.step(&moment_at(1, resumed_at(target + 1.0), start + Duration::from_secs(1)), &open(Some(600..700)));
        assert!(matches!(done, Step::Skipped { .. }), "{done:?}");
        // Then the second gap is the one waited on.
        let stuck = skipper.step(&moment_at(1, stuck_at(59.0), start + Duration::from_secs(20)), &open(Some(600..700)));
        assert!(matches!(stuck, Step::Land { ref landing, .. } if landing.gap == (600..700)), "{stuck:?}");
    }

    #[test]
    fn playback_past_the_landing_is_a_skip_whatever_is_parked_ahead() {
        // Review round 4, B4: playing well past the landing, its read-ahead
        // parked in a second gap: the first skip is done.
        let start = t0();
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        let step = skipper.step(&moment_at(1, resumed_at(target + 1.0), start + Duration::from_secs(1)), &parked(650, 600..700));
        assert!(matches!(step, Step::Skipped { .. }), "{step:?}");
    }

    #[test]
    fn a_gap_given_up_on_is_not_tried_again() {
        // Review round 4, B5: past MAX_LANDINGS the skipper gives up; the
        // gap's next report (its read parks there again) must not start
        // the landings over, in this load.
        let start = t0();
        let mut skipper = Skipper::default();
        landed(&mut skipper, start);
        let long = |stall: Stall, at: Instant| Moment { duration: Some(1000.0), ..moment_at(1, stall, at) };
        let mut at = start;
        let gave_up = loop {
            at += Duration::from_secs(60);
            let target = skipper.landing.as_ref().expect("a landing in flight").target;
            match skipper.step(&long(seeking_to(target), at), &parked(450, 400..500)) {
                Step::Land { landing, .. } => skipper.landed(landing, at),
                other => break other,
            }
        };
        assert!(matches!(gave_up, Step::GiveUp { back_to, .. } if back_to == 39.0), "{gave_up:?}");
        skipper.report(event(500));
        let again = skipper.step(&long(stuck_at(39.0), at + Duration::from_secs(60)), &open(Some(400..500)));
        assert!(matches!(again, Step::Drop(_)), "the given-up gap started over: {again:?}");
        // The next load tries again.
        skipper.report(event(500));
        let next_load = skipper.step(&Moment { load: 2, ..long(stuck_at(39.0), at + Duration::from_secs(60)) }, &open(Some(400..500)));
        assert!(matches!(next_load, Step::Land { .. }), "{next_load:?}");
    }

    /// A simulated file for the landing tests: a keyframe every `key`
    /// seconds, `dense` bytes a second before `switch` s and `sparse` after.
    struct SimFile {
        key: f64,
        dense: f64,
        sparse: f64,
        switch: f64,
        duration: f64,
    }

    impl SimFile {
        fn byte(&self, t: f64) -> u64 {
            let b = if t < self.switch { t * self.dense } else { self.switch * self.dense + (t - self.switch) * self.sparse };
            b.round() as u64
        }

        fn len(&self) -> u64 {
            self.byte(self.duration)
        }

        /// The keyframe a seek to `t` starts from.
        fn keyframe_at_or_before(&self, t: f64) -> f64 {
            (t / self.key).floor() * self.key
        }

        /// The first keyframe whose bytes start at or past `byte`.
        fn first_keyframe_from(&self, byte: u64) -> f64 {
            let mut k = 0.0;
            while self.byte(k) < byte {
                k += self.key;
            }
            k
        }
    }

    /// Drive the skipper over `gap` of `file` from a stall at `stall`, as mpv
    /// and the engine answer: a landing whose keyframe's bytes start in the
    /// gap stays in its seek with its read parked there, judged a hole. No
    /// index. The landings, and the landing playback resumed at (or the step
    /// that ended it otherwise).
    fn stepped_over(file: &SimFile, gap: Range<u64>, stall: f64) -> (Vec<f64>, Result<f64, Step>) {
        let event = HoleEvent { reader: 1, info_hash: IH.into(), file_idx: 0, at: gap.start, gap_start: gap.start, gap_end: gap.end, file_len: file.len(), live_peers: 1 };
        let playing = file.dense * 8.0;
        let moment = |stall: Stall, at: Instant| Moment { load: 1, torrent: Some(IH.into()), duration: Some(file.duration), stall, bitrate: Some(playing), at };
        let mut skipper = Skipper::default();
        skipper.report(event);
        let mut now = t0();
        let mut landings = Vec::new();
        let mut answers = open(Some(gap.clone()));
        let state = format!(r#"{{"cache-end":{}}}"#, stall + HELD);
        let mut stall_state = Stall::read(Some("no"), Some("no"), Some("yes"), Some(stall), Some(&state));
        for _ in 0..40 {
            match skipper.step(&moment(stall_state.clone(), now), &answers) {
                Step::Land { target, landing } => {
                    landings.push(target);
                    skipper.landed(landing, now);
                    let key = file.keyframe_at_or_before(target);
                    if file.byte(key) >= gap.end {
                        return (landings, Ok(target));
                    }
                    answers = parked(file.byte(key).max(gap.start), gap.clone());
                    stall_state = seeking_to(target);
                }
                Step::Wait(_) => {}
                other => return (landings, Err(other)),
            }
            now += Duration::from_secs(60);
        }
        (landings, Err(Step::Wait("still waiting after 40 looks".into())))
    }

    #[test]
    fn steps_past_a_gap_converge_from_the_short_side() {
        // Review round 4, B2. 8 Mb/s, then 0.5 Mb/s from 100 s; a keyframe
        // every 2 s. The gap runs from 99 s to 115.5 s, so the first keyframe
        // after it is 116 s. The first landing, at the dense bitrate, falls
        // short; the steps after it must not land long: playback resumes no
        // further past 116 s than the margin plus one keyframe interval.
        let file = SimFile { key: 2.0, dense: 1_000_000.0, sparse: 62_500.0, switch: 100.0, duration: 600.0 };
        let gap = file.byte(99.0)..file.byte(115.5);
        let first_after = file.first_keyframe_from(gap.end);
        assert_eq!(first_after, 116.0);
        let (landings, resumed) = stepped_over(&file, gap, 99.0 - HELD);
        eprintln!("[b2] landings {landings:?}, resumed at {resumed:?}, the first keyframe after the gap {first_after}");
        let resumed = resumed.expect("playback resumes past the gap");
        // Seven landings (measured with this test: 102.97, 105.81, 108.53,
        // 111.0, 113.34, 115.56, 117.66 s): a first one short by the dense
        // part's rate, then steps of about the margin through the sparse
        // part; playback resumes 1.66 s past 116 s.
        let bound = LANDING_MARGIN_SECS + file.key;
        assert!(resumed - first_after <= bound + 1e-9, "skipped {:.2}s of watchable video past the gap (bound {bound}s)", resumed - first_after);
        assert!(landings.len() as u32 <= MAX_LANDINGS);
    }

    #[test]
    fn steps_stay_within_the_bound_across_gaps_and_keyframe_intervals() {
        // The same bound over a sweep: gaps from 2 to 30 s, starting in the
        // dense part or the sparse one, keyframes every 1 to 10 s. Wherever
        // the gap's bitrate is at most the playing one (the bound's
        // condition), playback resumes at most the margin plus one keyframe
        // interval past the first keyframe after the gap, or the skipper
        // gives up and puts playback back where it stalled. Without an index
        // the steps through a sparse part are about the margin each, so a
        // long sparse gap is given up on: a stall, never a long skip.
        let mut worst = (0.0f64, String::new());
        let mut gave_up = Vec::new();
        for key in [1.0, 2.0, 4.0, 10.0] {
            for start in [60.0, 99.0, 103.0] {
                for len in [2.0, 5.0, 10.0, 16.5, 30.0] {
                    let file = SimFile { key, dense: 1_000_000.0, sparse: 62_500.0, switch: 100.0, duration: 600.0 };
                    let gap = file.byte(start)..file.byte(start + len);
                    let first_after = file.first_keyframe_from(gap.end);
                    let case = format!("keyframes every {key}s, gap {start}..{}s", start + len);
                    match stepped_over(&file, gap, start - HELD) {
                        (landings, Ok(resumed)) => {
                            let past = resumed - first_after;
                            let bound = LANDING_MARGIN_SECS + key;
                            assert!(past <= bound + 1e-9, "{case}: {past:.2}s past (bound {bound}s), landings {landings:?}");
                            if past > worst.0 {
                                worst = (past, format!("{case}, {} landings", landings.len()));
                            }
                        }
                        (landings, Err(Step::GiveUp { back_to, .. })) => {
                            assert_eq!(back_to, start - HELD, "{case}: back where playback stalled");
                            assert_eq!(landings.len() as u32, MAX_LANDINGS, "{case}: given up only after every landing");
                            gave_up.push(case);
                        }
                        (landings, Err(other)) => panic!("{case}: {other:?} after landings {landings:?}"),
                    }
                }
            }
        }
        eprintln!("[b2] resumed past {} of 60 gaps; the most past the first keyframe after the gap: {worst:?}; given up on: {gave_up:?}", 60 - gave_up.len());
    }
}

/// END TO END: a real engine, a loopback swarm missing pieces, the
/// production libmpv playing over `rillio://` or the HTTP route, and this
/// module's seek and skipper. Ignored by default (they need libmpv and the
/// media of [`test_media`]).
#[cfg(test)]
#[path = "hole_skip_e2e.rs"]
mod e2e;
