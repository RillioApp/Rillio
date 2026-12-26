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
//!    the demuxer thread runs the seek. Only a read that began before the
//!    seek is ever released, and it is asked for again until the seek ran
//!    ([`Seeks::ask_again`]). A seek mpv answers from its own cache (the HTTP
//!    route only, see 2) releases nothing.
//!    Over `rillio://` "ran" is mpv's own count of the seeks its demuxer
//!    thread ran ([`demuxer_seeks`]), looked at while the read is parked: a
//!    seek past the gap whose keyframe mpv still holds in its stream buffer,
//!    just before the gap, runs with no seek of the stream, and the demuxer
//!    reads on to the gap. That read waits like any other
//!    (`e2e::a_seek_past_the_gap_from_a_keyframe_in_mpvs_buffer_waits_at_the_gap`;
//!    released, it was the end of the file to mpv).
//! 2. OFFER TO SKIP THE HOLE, NEVER SKIP IT UNASKED (Michael 2026-12-26:
//!    "lets make it a gap skip button, never automatic"). The engine reports
//!    a hole under the player's read ([`HoleEvent`]); the read may be parked
//!    ahead of the playhead (mpv reads ahead). The [`Skipper`] keeps the
//!    report and makes the viewer an offer ([`Step::Offer`]) once playback is
//!    actually stuck there ([`Stall`]) and the engine still calls it a hole.
//!    Every look judges a standing offer again, and it is withdrawn on the
//!    first look at which one of its conditions no longer holds (the piece
//!    came, a peer has it, a pause, a seek, another load). The viewer's click
//!    names the offer it is for, and that same judgement is made once more
//!    under the seek lock before the player moves: an offer that no longer
//!    stands moves nothing.
//!    Offers are made only while the player reads over `rillio://` with no
//!    seekable cache. There mpv
//!    keeps no cached ranges (`cache=auto` leaves the cache off for a stream
//!    that is not a network one: `seekable-ranges` stays empty, measured by
//!    `e2e::the_byte_plane_keeps_no_cached_ranges`), so every seek is a
//!    stream seek and every stall is at the read the demuxer is in. Over the
//!    HTTP route mpv caches ranges, and a stall at the end of one is not the
//!    parked read's (review rounds 3 to 5), so there nothing is offered:
//!    playback stalls, the engine still searches, and the viewer's seek past
//!    the gap works (1).
//!    The rest is the one skip a click asked for.
//!    A landing errs short rather than long, stepping on from a landing that
//!    fell inside the gap by what the landings measured ([`plan`], [`aim`],
//!    [`Skipper`]), and only while each landing moves the read further into
//!    the gap. A landing that fell into a next gap, one starting within the
//!    landing's margin past the first ([`LANDING_MARGIN_SECS`] of video at its
//!    rate), steps past that one too on the same click. That is deliberate:
//!    the click asked to get past the missing part to video that plays, and
//!    at most about those 2 s of playable video between the gaps are lost (a
//!    second gap playback reaches by itself gets an offer of its own).
//!    A landing that is long all the same (a gap denser than anything
//!    measured before it) is stepped back, by the byte the engine saw its
//!    read start at ([`Skipper::step_back`]).
//!    From the click on the player says that it is skipping ahead, until the
//!    outcome or the landing's end ([`Looked`]). It shows "Skipped 0:04" only
//!    once playback runs past the landing, or its read is past the gap and
//!    parked on a next one (whose own
//!    report then gets an offer of its own); a skip given up on goes back to
//!    where playback stalled and says it failed. Keyframes further apart than
//!    a landing's step are such a case: the read cannot be shown to move on. A
//!    gap given up on is not offered again in that load. A seek of the
//!    viewer's ends a landing in flight, with no outcome shown. A torrent whose peer
//!    search is refused (every private one) never gets the engine's verdict,
//!    so nothing is ever offered there (`rillio_streaming_server::holes`).
//!
//! What a released read hands mpv (a read error over `rillio://`; one read's
//! worth of zeros over HTTP), and why the release follows the seek: see
//! `stream_cb::PlayerSource`, `rillio_streaming_server::stream` and the
//! measurements behind them.

use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use rillio_streaming_server::holes::{HoleEvent, ParkedHole, JUMP_GRACE};
use rillio_streaming_server::Engine;
use serde_json::Value;

use crate::mpv::Mpv;

/// How far past the estimated end of the gap a landing aims ([`aim`]).
/// mpv's seek starts decoding at the keyframe at or before the target; a
/// typical streaming encode puts one every 2 s (x264's default keyint is 250
/// frames, about 10 s, but scene cuts add many). Two seconds clears the
/// common case; a landing whose keyframe still falls in the gap is stepped on
/// from.
pub(crate) const LANDING_MARGIN_SECS: f64 = 2.0;

/// Landings tried for one gap before the skipper gives up on it and puts
/// playback back where it stalled. Every landing after the first was stuck
/// inside the gap by the engine's own verdict, so none of them skipped any
/// video; what they cost is time, each one waiting for its park's verdict
/// (a settled search of its own, `SEARCH_SETTLE` and up to
/// `MIN_SEARCH_INTERVAL` before it). The stepped case needs seven in the
/// worst case measured (`tests::steps_past_a_gap_converge_from_the_short_side`:
/// a 16 s gap that starts in an 8 Mb/s part and ends in a 0.5 Mb/s one);
/// ten leaves room and still ends a hopeless case in minutes.
pub(crate) const MAX_LANDINGS: u32 = 10;

/// Landings past one gap stepped back for landing long
/// ([`Skipper::step_back`]) before the skipper gives up. Each one is made
/// from a better measurement than the last: the dense gaps tried need one
/// (dense video after it too) or three (sparse video right after it,
/// `tests::a_landing_past_a_gap_denser_than_the_rate_is_stepped_back`). Five
/// leaves room; past it the measurements do not converge, and a stall is
/// better than a long skip.
pub(crate) const MAX_STEP_BACKS: u32 = 5;

/// How long past a landing the skipper waits for mpv to know the playing
/// bitrate before it calls the skip done without it
/// ([`Skipper::step_back`]): mpv measures it over half a second of packets
/// and more, which the decode from the keyframe up to the landing usually
/// covers.
pub(crate) const BITRATE_WAIT_SECS: f64 = 1.0;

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

/// How soon a seek that still has not run asks again after an ask that
/// released a read. Over HTTP a release hands mpv one body chunk of zeros (64
/// KiB), and a demuxer that resyncs needs them up to the gap's end before it
/// looks at the queued seek: at this pace the rest of a 4 MiB piece takes
/// about 1.3 s. Over `rillio://` a release fails one read, and MKV reads the
/// offset three times before it runs the seek (stream_cb
/// `measure_release_arms_on_mkv_and_mp4`): two more asks. An ask that
/// released nothing waits [`SKIP_POLL`], or this long too within
/// [`REREAD_SOON`] over `rillio://`.
pub(crate) const ASK_ON: Duration = Duration::from_millis(20);

/// How long after a release (or the seek) a read of the demuxer's is expected
/// to park at the gap: it rereads at once, so half a second is a wide margin.
const REREAD_SOON: Duration = Duration::from_millis(500);

/// How long after a seek is queued mpv may not report it (`seeking`) yet: its
/// core takes the seek up on its next round, milliseconds later on an idle
/// machine, so half a second is a wide margin.
const SEEK_TOLD: Duration = Duration::from_millis(500);

/// How long a seek may go on with nothing released for it before it counts as
/// held for good. A read that holds a seek is released at the latest
/// [`JUMP_GRACE`] after its jump, so twice that is well past any release still
/// to come.
const SEEK_HELD: Duration = Duration::from_secs(2 * JUMP_GRACE.as_secs());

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

/// How many seeks mpv's demuxer thread ran, from `demuxer-cache-state` (demux.c
/// counts one as it starts to run it). mpv's `seeking` does not tell: it
/// stays on until playback restarts at the target, long after the demuxer
/// ran the seek (measured 2026-12-26: on until the file ended). `None` with no
/// demuxer (no file loaded).
pub(crate) fn demuxer_seeks(cache_state: Option<&str>) -> Option<u64> {
    let state = serde_json::from_str::<Value>(cache_state?).ok()?;
    let count = state.get("debug-low-level-seeks").and_then(Value::as_u64);
    if count.is_none() {
        tracing::error!("holes: this libmpv's demuxer-cache-state has no debug-low-level-seeks: whether a seek ran cannot be told, and one past a gap may end the file");
    }
    count
}

/// What a seek does to the player and the engine ([`Seeks::seek_with`]).
pub(crate) trait SeekOps {
    fn set_time(&mut self, target: f64) -> Result<(), String>;
    /// Where the playing torrent's reads stand (`Engine::player_read_mark`);
    /// `None` when what plays is no torrent of the engine's.
    fn mark(&mut self) -> Option<u64>;
    /// How many seeks the demuxer ran ([`demuxer_seeks`]), when the thread
    /// that runs them is the one in the parked read: over `rillio://`.
    /// `None` over HTTP, where the parked read is the server's: mpv may run
    /// a seek and then read on through the old response to get there, so
    /// that read may hold the seek still.
    fn ran(&mut self) -> Option<u64>;
    /// Release the playing torrent's parked reads that began before `mark`,
    /// if [`Self::ran`] still answers `ran` while they are parked; how many.
    fn release(&mut self, mark: u64, ran: Option<u64>) -> usize;
    /// mpv's `seeking` and `demuxer-cache-state`.
    fn seeking(&mut self) -> Option<bool>;
    fn cache_state(&mut self) -> Option<String>;
}

/// A seek that was queued and may not have run yet.
#[derive(Debug, Clone, PartialEq)]
struct Queued {
    /// Which seek of the player's ([`Seeks::count`]).
    seek: u64,
    target: f64,
    /// Where the torrent's reads stood before it was queued: only a read
    /// begun before that holds it (`Engine::release_player_reads`).
    mark: u64,
    /// The seeks the demuxer had run before it was queued ([`SeekOps::ran`]).
    ran: Option<u64>,
    at: Instant,
    /// Since when nothing was released for it: when it was queued, or the
    /// last release.
    quiet_since: Instant,
    /// Whether to say so, once, when it is held ([`SEEK_HELD`]): the viewer's
    /// seeks only. A landing's read may well wait that long for its verdict,
    /// and the skipper follows it.
    tell_held: bool,
}

impl Queued {
    /// Whether to log now that it is held: once a seek.
    fn held(&mut self, now: Instant) -> bool {
        now.saturating_duration_since(self.quiet_since) >= SEEK_HELD && std::mem::take(&mut self.tell_held)
    }
}

/// The player's seeks: the one way the viewer's seek and the skipper's
/// landings reach mpv (review round 4, B7: the shell keeps it behind one
/// lock per player, held by the skipper across a whole look, so a viewer's
/// seek is never overwritten by a landing decided before it). It counts the
/// viewer's seeks (review round 5, N5): a landing in flight ends at the
/// viewer's next seek, wherever that seek goes.
#[derive(Debug, Default)]
pub(crate) struct Seeks {
    viewer_seeks: u64,
    /// All seeks, the skipper's too.
    count: u64,
    /// The latest seek, while a read may still hold it.
    queued: Option<Queued>,
}

impl Seeks {
    /// How many seeks the viewer made so far (never the skipper's).
    pub(crate) fn viewer_seeks(&self) -> u64 {
        self.viewer_seeks
    }

    /// The viewer's seek of the player to `target` seconds: see
    /// [`Self::seek_with`]. Counted whether or not mpv takes it (one it
    /// refuses ends a landing too: the viewer wanted to be elsewhere).
    fn seek(&mut self, mpv: &Mpv, engine: Option<&Engine>, target: f64) -> Result<usize, String> {
        self.viewer_seeks += 1;
        self.seek_with(target, &mut PlayerOps::new(mpv, engine))
    }

    /// The skipper's landing, not the viewer's: how many parked reads were
    /// released, and the mark its own read begins after.
    fn land(&mut self, target: f64, ops: &mut impl SeekOps) -> Result<(usize, u64), String> {
        let released = self.seek_with(target, ops)?;
        // Cannot happen on the byte plane, with no seekable cache.
        let queued = self.queued.as_mut().ok_or("it was no seek of the playing torrent's stream")?;
        queued.tell_held = false;
        Ok((released, queued.mark))
    }

    /// The player loads another file: no seek of the last one is left to run.
    pub(crate) fn new_load(&mut self) {
        self.queued = None;
    }

    /// Seek to `target` seconds. A seek mpv answers from its cache (only
    /// ever over the HTTP route: over `rillio://` mpv keeps no seekable
    /// cache) releases nothing: the demuxer thread would read the released
    /// read's stand-in into its cache. Any other seek releases the playing
    /// torrent's parked read once the seek is queued, so a read parked on a
    /// missing piece does not hold it. Returns how many parked reads were
    /// released at once; [`Self::ask_again`] sees to the rest.
    ///
    /// The mark is taken BEFORE the seek is queued: mpv may run it before
    /// this returns, and the seek's own read may by then be parked on a hole
    /// (round 7: over HTTP it was, 2 ms after its connection opened, and the
    /// release meant for the old connection's read went to it).
    pub(crate) fn seek_with(&mut self, target: f64, ops: &mut impl SeekOps) -> Result<usize, String> {
        self.count += 1;
        // Whatever the last seek still waited for: this one replaces it.
        self.queued = None;
        let from_cache = cached(ops.cache_state().as_deref(), target);
        let mark = ops.mark();
        let ran = ops.ran();
        ops.set_time(target)?;
        if from_cache {
            tracing::debug!("holes: seek to {target:.3}s answered from mpv's cache: nothing released");
            return Ok(0);
        }
        let Some(mark) = mark else { return Ok(0) };
        let at = Instant::now();
        self.queued = Some(Queued { seek: self.count, target, mark, ran, at, quiet_since: at, tell_held: true });
        // AFTER the seek is queued: released before it, the stand-in is read
        // and the read parks again before the seek is there to run
        // (measured, stream_cb::PlayerSource).
        let released = ops.release(mark, ran);
        tracing::debug!("holes: seek to {target:.3}s released {released} parked player reads");
        Ok(released)
    }

    /// Seek number `seek` may still be held by a read: one refused so far
    /// (within `rillio_streaming_server::holes::JUMP_GRACE` of its reader's
    /// jump), one that parked only after the seek was queued, or the next
    /// read of a demuxer that resyncs through the gap. Release it again, for
    /// as long as mpv is still in that seek. How long to wait before the next
    /// ask; `None` once the seek ran (or is answered from the cache, or
    /// another took its place), and nothing is ever released for it again.
    pub(crate) fn ask_again(&mut self, seek: u64, now: Instant, ops: &mut impl SeekOps) -> Option<Duration> {
        let queued = self.queued.as_mut().filter(|q| q.seek == seek)?;
        let ran = queued.ran.is_some() && ops.ran() != queued.ran;
        let seeking = ops.seeking() == Some(true);
        if !ran && !seeking && now.saturating_duration_since(queued.at) < SEEK_TOLD {
            // Queued, and mpv does not say so yet: a read failed now would
            // have no seek behind it.
            return Some(ASK_ON);
        }
        if ran || !seeking || cached(ops.cache_state().as_deref(), queued.target) {
            self.queued = None;
            return None;
        }
        let released = ops.release(queued.mark, queued.ran);
        if released == 0 {
            if queued.held(now) {
                tracing::error!(
                    "holes: the seek to {:.3}s is still not done, {SEEK_HELD:?} with no read of an earlier one to release: it waits for its own data, or behind an earlier seek's read that reached the engine after it (rillio_streaming_server::holes, known limit)",
                    queued.target
                );
            }
            // Over the byte plane the demuxer's next read of a released
            // offset is on its way (measured 2026-12-26: not parked yet
            // 20 ms later on a busy machine, twice in one seek).
            let soon = queued.ran.is_some() && now.saturating_duration_since(queued.quiet_since) < REREAD_SOON;
            return Some(if soon { ASK_ON } else { SKIP_POLL });
        }
        queued.quiet_since = now;
        tracing::debug!("holes: the seek to {:.3}s had not run yet: released {released} more parked player reads", queued.target);
        Some(ASK_ON)
    }
}

/// The player's [`Seeks`] behind their lock, with what sees a queued seek
/// through ([`Seeks::ask_again`]).
#[derive(Debug, Default)]
pub(crate) struct PlayerSeeks(Arc<Mutex<Seeks>>);

impl PlayerSeeks {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Seeks> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The viewer's seek ([`Seeks::seek`]), seen through.
    pub(crate) fn seek(&self, mpv: &Arc<Mpv>, engine: Option<&Engine>, target: f64) -> Result<usize, String> {
        let released = self.lock().seek(mpv, engine, target)?;
        if let Some(engine) = engine {
            self.see_through(mpv, engine);
        }
        Ok(released)
    }

    /// Ask again for the seek queued last, if one is, until it ran. On a
    /// thread of its own: it waits, and most seeks are over within a look or
    /// two. Over `rillio://` the first look comes [`ASK_ON`] after the seek
    /// (MKV needs more than the first release); over HTTP, where a release
    /// feeds the demuxer zeros it may read past a seek it already ran,
    /// [`SEEK_TOLD`] after it.
    pub(crate) fn see_through(&self, mpv: &Arc<Mpv>, engine: &Engine) {
        let Some((seek, first)) = self.lock().queued.as_ref().map(|q| (q.seek, if q.ran.is_some() { ASK_ON } else { SEEK_TOLD })) else { return };
        let (seeks, mpv, engine): (Weak<Mutex<Seeks>>, Weak<Mpv>, Engine) = (Arc::downgrade(&self.0), Arc::downgrade(mpv), engine.clone());
        let spawned = std::thread::Builder::new().name("seek-through".into()).spawn(move || {
            let mut wait = first;
            loop {
                std::thread::sleep(wait);
                let (Some(seeks), Some(mpv)) = (seeks.upgrade(), mpv.upgrade()) else { return };
                let next = seeks.lock().unwrap_or_else(|e| e.into_inner()).ask_again(seek, Instant::now(), &mut PlayerOps::new(&mpv, Some(&engine)));
                let Some(next) = next else { return };
                wait = next;
            }
        });
        if let Err(e) = spawned {
            tracing::error!("holes: could not start the thread that sees a seek through: {e}");
        }
    }
}

/// [`SeekOps`] on the player and, when it plays a torrent of the engine,
/// the engine.
struct PlayerOps<'a> {
    mpv: &'a Mpv,
    swarm: Option<(String, &'a Engine)>,
    /// It plays over `rillio://`.
    byte_plane: bool,
}

impl<'a> PlayerOps<'a> {
    fn new(mpv: &'a Mpv, engine: Option<&'a Engine>) -> Self {
        let path = mpv.get_property_string("path");
        let torrent = path.as_deref().and_then(stream_info_hash);
        Self { mpv, swarm: torrent.zip(engine), byte_plane: path.is_some_and(|p| p.starts_with("rillio://")) }
    }
}

impl SeekOps for PlayerOps<'_> {
    fn set_time(&mut self, target: f64) -> Result<(), String> {
        self.mpv.set_property("time-pos", &format!("{target:.3}"))
    }

    fn mark(&mut self) -> Option<u64> {
        self.swarm.as_ref().map(|(_, engine)| engine.player_read_mark())
    }

    fn ran(&mut self) -> Option<u64> {
        self.byte_plane.then(|| demuxer_seeks(self.cache_state().as_deref())).flatten()
    }

    fn release(&mut self, mark: u64, ran: Option<u64>) -> usize {
        let Some((ih, engine)) = self.swarm.clone() else { return 0 };
        engine.release_player_reads(&ih, mark, || self.ran() == ran)
    }

    fn seeking(&mut self) -> Option<bool> {
        flag(self.mpv.get_property_string("seeking").as_deref())
    }

    fn cache_state(&mut self) -> Option<String> {
        self.mpv.get_property_string("demuxer-cache-state")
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
    fn read(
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

    /// The player's own, with its `demuxer-cache-state` already read.
    pub(crate) fn from_player(mpv: &Mpv, cache_state: Option<&str>) -> Self {
        Self::read(
            mpv.get_property_string("pause").as_deref(),
            mpv.get_property_string("seeking").as_deref(),
            mpv.get_property_string("paused-for-cache").as_deref(),
            mpv.get_property_string("time-pos").and_then(|v| v.parse().ok()),
            cache_state,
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
    /// `Engine::mark_player_seeks`: a landing's seek is about to be made.
    fn mark_seeks(&self, info_hash: &str, file_idx: usize);
    /// `Engine::lowest_player_seek`: the byte the player's read started at
    /// for its latest landing ([`Self::mark_seeks`] before each), once it
    /// plays there.
    fn reads_from(&self, info_hash: &str, file_idx: usize) -> Option<u64>;
}

impl Swarm for Engine {
    fn open_hole(&self, event: &HoleEvent) -> Option<Range<u64>> {
        Engine::open_hole(self, event.reader, event.at)
    }

    fn player_hole(&self, info_hash: &str, file_idx: usize) -> Option<ParkedHole> {
        Engine::player_hole(self, info_hash, file_idx)
    }

    fn mark_seeks(&self, info_hash: &str, file_idx: usize) {
        self.mark_player_seeks(info_hash, file_idx)
    }

    fn reads_from(&self, info_hash: &str, file_idx: usize) -> Option<u64> {
        self.lowest_player_seek(info_hash, file_idx)
    }
}

fn overlaps(a: &Range<u64>, b: &Range<u64>) -> bool {
    a.start < b.end && b.start < a.end
}

/// A landing past a gap, from its seek until playback runs past it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Landing {
    info_hash: String,
    file_idx: usize,
    /// The gap being landed past, file bytes.
    gap: Range<u64>,
    /// Where the first gap of this skip started (a landing may fall into the
    /// next gap and step on past that one too).
    first_gap_start: u64,
    /// The playback position when the read first stalled on it.
    stalled_at: f64,
    /// The last point measured before the gap's end, a time and a byte: at
    /// first the stall (the time the data held ended at, the byte the read
    /// was parked at), then each stuck landing (its target, the byte its
    /// read parked at). Its byte only ever grows ([`Skipper::step_on`]).
    last_point: (f64, u64),
    /// The bytes a second the landings convert the gap's bytes at: the
    /// highest any measurement showed ([`plan`], [`Skipper`]).
    rate: f64,
    target: f64,
    landings: u32,
    /// How many of its landings were stepped back ([`MAX_STEP_BACKS`]).
    step_backs: u32,
    /// When its seek was made ([`Skipper::landed`]).
    seeked_at: Instant,
    /// Where the torrent's reads stood before its seek ([`Queued::mark`]): a
    /// read of the landing's own began after it.
    mark: u64,
}

impl Landing {
    /// The one the viewer's click made; the others of its skip follow it.
    fn is_first(&self) -> bool {
        self.landings == 1 && self.step_backs == 0
    }
}

/// Where a landing aims: from a measured point (a time, and the byte a read
/// from there starts at), the rest of the gap at `rate` bytes a second, plus
/// [`LANDING_MARGIN_SECS`].
///
/// The bound, and when it holds. It rests on `from` being a measurement: the
/// stall (the data held ends at that time, the read is parked at that byte),
/// or a stuck landing whose read the player's seek really moved to its
/// keyframe, which it did only if it parked further on than the point before
/// ([`Skipper::step_on`] gives up otherwise: a player that seeks by reading
/// on parks at the gap's start for every target, and the pair measures
/// nothing). Then, if the gap's bitrate from the point on is at most `rate`,
/// the first keyframe past the gap, K, is at or after the point's keyframe
/// plus the rest of the gap at `rate`, and playback resumes at most
/// [`LANDING_MARGIN_SECS`] plus one keyframe interval past K (60-gap sweep:
/// `tests::steps_stay_within_the_bound_across_gaps_and_keyframe_intervals`;
/// end to end on vbr.mkv: `e2e::a_short_landing_is_stepped_on_until_playback_runs_past_the_gap`).
/// A gap DENSER than `rate` breaks the condition and lands long by the
/// difference: [`Skipper::step_back`] corrects that once the landing's read
/// shows where it started.
fn aim(from: (f64, u64), gap_end: u64, rate: f64) -> f64 {
    from.0 + gap_end.saturating_sub(from.1) as f64 / rate + LANDING_MARGIN_SECS
}

/// The first landing past a hole: its target, and the rate it converted at.
/// Given the playing file's duration, the position playback is stuck at,
/// the time the data the demuxer holds ends at (`held_until`, mpv's
/// `cache-end`) and the playing bitrate (mpv's `video-bitrate` plus
/// `audio-bitrate`, bits per second). `Err`: nothing to land on.
///
/// The data the demuxer holds ends where the read is parked (`event.at`), so
/// the landing [`aim`]s from there: the rest of the gap past `held_until`, at
/// the higher of the file's average bitrate and the playing one, plus
/// [`LANDING_MARGIN_SECS`]. It errs short whenever the gap is no denser than
/// that rate (review round 3, F3: converted at the average, a gap in a dense
/// part landed 3.1 s past the first keyframe after it); a gap denser than
/// both lands long by the difference and is stepped back
/// ([`Skipper::step_back`]). Only the gap's
/// own bytes are converted, so a bitrate that varies elsewhere in the file
/// cannot turn a short gap into a long skip (review round 2). The anchor is
/// `held_until`, not the playhead: the playhead stops short of it by what the
/// demuxer still holds ([`STALL_AT_GAP_SECS`] at most).
pub(crate) fn plan(event: &HoleEvent, duration: f64, position: f64, held_until: f64, bitrate: Option<f64>) -> Result<(f64, f64), String> {
    if !(duration.is_finite() && duration > 0.0) || event.file_len == 0 {
        return Err("the playing file has no duration".into());
    }
    let average = event.file_len as f64 / duration;
    let playing = bitrate.filter(|b| b.is_finite()).map_or(0.0, |b| b / 8.0);
    let rate = average.max(playing);
    let target = aim((held_until.max(position), event.at), event.gap_end, rate);
    if target > duration - END_GUARD_SECS {
        return Err(format!("the gap runs to {target:.1}s of {duration:.1}s, nothing left to land on"));
    }
    Ok((target, rate))
}

/// What the skipper reads of the player at one moment.
#[derive(Debug, Clone)]
pub(crate) struct Moment {
    /// The player's load count (shell `Controller::load_count`).
    pub load: u64,
    /// The torrent the player has open (its `path`), if any.
    pub torrent: Option<String>,
    /// The player reads over the byte plane (`rillio://`), not the HTTP
    /// route: the only transport the skipper moves the player on.
    pub byte_plane: bool,
    /// How many ranges mpv's demuxer cache lists as seekable
    /// (`seekable-ranges`): none on the byte plane as the shell sets mpv up.
    pub seekable_ranges: usize,
    pub duration: Option<f64>,
    pub stall: Stall,
    /// mpv's `video-bitrate` plus `audio-bitrate`, bits per second, when the
    /// video's is known.
    pub bitrate: Option<f64>,
    /// [`Seeks::viewer_seeks`] now.
    pub viewer_seeks: u64,
    pub at: Instant,
}

impl Moment {
    pub(crate) fn from_player(mpv: &Mpv, load: u64, viewer_seeks: u64) -> Self {
        let num = |name: &str| mpv.get_property_string(name).and_then(|v| v.parse::<f64>().ok());
        let path = mpv.get_property_string("path");
        let cache_state = mpv.get_property_string("demuxer-cache-state");
        Self {
            load,
            torrent: path.as_deref().and_then(stream_info_hash),
            byte_plane: path.as_deref().is_some_and(|p| p.starts_with("rillio://")),
            seekable_ranges: cache_ranges(cache_state.as_deref()).0.len(),
            duration: num("duration"),
            stall: Stall::from_player(mpv, cache_state.as_deref()),
            bitrate: num("video-bitrate").map(|v| v + num("audio-bitrate").unwrap_or(0.0)),
            viewer_seeks,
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
    /// Playback is stuck at a hole: offer the viewer a skip. The player is
    /// not moved; a click names `id` ([`Skipper::step`]).
    Offer { id: u64 },
    /// The viewer took the offer (or its skip steps on): seek to `target`;
    /// call [`Skipper::landed`] once the seek is made.
    Land { target: f64, landing: Landing },
    /// Playback runs past the landing: tell the viewer `skipped` seconds
    /// were skipped since the stall.
    Skipped { skipped: f64 },
    /// The landings found no way past the gap: seek back to `back_to` (where
    /// playback stalled) and say the skip failed. The gap is not offered
    /// again in this load: the landings would measure the same and end the
    /// same, after minutes; the viewer seeks by hand.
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

/// An offer to skip a hole, standing with the viewer.
#[derive(Debug, Clone, PartialEq)]
struct Offer {
    /// What the click names. Never used twice, so a click on an offer since
    /// withdrawn never takes a later one.
    id: u64,
    /// The parked read it is for: its reader and offset.
    read: (u64, u64),
}

/// The hole skipper's memory: the latest report waiting for the playhead,
/// the offer standing on it, the landing in flight, and the gaps given up on.
#[derive(Debug, Default)]
pub(crate) struct Skipper {
    pending: Option<HoleEvent>,
    offer: Option<Offer>,
    /// Offers made so far: the last one's id.
    offers: u64,
    /// The offer the viewer clicked since the last look ([`Self::click`]).
    clicked: Option<u64>,
    landing: Option<Landing>,
    given_up: Vec<GivenUp>,
    /// The player's load and the viewer's seeks ([`Seeks::viewer_seeks`]) at
    /// the last look. Either one moving on ends the offer or the landing.
    seen: Option<(u64, u64)>,
}

impl Skipper {
    /// A new report replaces any older one: it is the newest park.
    pub(crate) fn report(&mut self, event: HoleEvent) {
        self.pending = Some(event);
    }

    pub(crate) fn waiting(&self) -> bool {
        self.pending.is_some() || self.landing.is_some()
    }

    #[cfg(test)]
    fn pending(&self) -> Option<&HoleEvent> {
        self.pending.as_ref()
    }

    /// Whether the viewer is shown something that has not ended yet: an offer,
    /// or a skip under way.
    fn stands(&self) -> bool {
        self.offer.is_some() || self.landing.is_some()
    }

    /// Drop what waits (there is no player to move). Whether anything stood
    /// with the viewer ([`Self::stands`]).
    pub(crate) fn forget(&mut self, why: &str) -> bool {
        let stood = self.stands();
        if let Some(event) = self.pending.take() {
            tracing::info!("holes: {}#{}: no skip to offer: {why}", event.info_hash, event.file_idx);
        }
        if let Some(landing) = self.landing.take() {
            tracing::info!("holes: {}#{}: landing at {:.1}s dropped: {why}", landing.info_hash, landing.file_idx, landing.target);
        }
        self.offer = None;
        stood
    }

    /// The viewer clicked offer `id`: the next look takes it, if it still
    /// stands then.
    pub(crate) fn click(&mut self, id: u64) {
        self.clicked = Some(id);
    }

    /// One look. The player is moved past a hole only by a click on the offer
    /// that stands, and only if this very look would still make that offer. A
    /// report waits while a landing is in flight (review round 4, B4: it may
    /// be a second gap's) and is judged once the landing ends:
    /// `swarm.open_hole` drops it then if it went stale.
    pub(crate) fn step(&mut self, now: &Moment, swarm: &impl Swarm) -> Step {
        let click = self.clicked.take();
        self.given_up.retain(|g| g.load == now.load);
        let seen = (now.load, now.viewer_seeks);
        let moved_on = self.seen.replace(seen).is_some_and(|before| before != seen);
        if self.landing.is_some() {
            return self.follow(now, swarm, moved_on);
        }
        // It stands again only if this look finds its conditions met.
        let standing = self.offer.take();
        let (read, landing) = match self.first_landing(now, swarm, moved_on) {
            Ok(found) => found,
            Err(step) => return step,
        };
        match standing.filter(|offer| offer.read == read) {
            Some(offer) if click == Some(offer.id) => {
                self.pending = None;
                Step::Land { target: landing.target, landing }
            }
            Some(offer) => {
                self.offer = Some(offer);
                Step::Wait("offered: the viewer's to take".into())
            }
            None => {
                self.offers += 1;
                self.offer = Some(Offer { id: self.offers, read });
                Step::Offer { id: self.offers }
            }
        }
    }

    /// The landing a skip of the waiting report would start with, and the
    /// parked read it is for, while playback is stuck at that hole; else why
    /// there is none. What an offer and the click on it both rest on.
    fn first_landing(&mut self, now: &Moment, swarm: &impl Swarm, moved_on: bool) -> Result<((u64, u64), Landing), Step> {
        let Some(event) = self.pending.as_ref() else {
            return Err(Step::Idle);
        };
        if now.torrent.as_deref() != Some(event.info_hash.as_str()) {
            self.pending = None;
            return Err(Step::Drop("the player no longer plays that torrent".into()));
        }
        if !now.byte_plane {
            let event = self.pending.take().expect("checked above");
            tracing::warn!(
                "holes: {}#{}: no peer has bytes {}..{}; the player reads over the HTTP route, where no skip is offered: playback stalls there, the viewer's seek past it works",
                event.info_hash,
                event.file_idx,
                event.gap_start,
                event.gap_end
            );
            return Err(Step::Drop("the HTTP route: never offered".into()));
        }
        if now.seekable_ranges > 0 {
            // Cannot happen as the shell sets mpv up (the byte plane keeps no
            // seekable cache): a stall could then be at the end of a cached
            // range, not at the parked read.
            let event = self.pending.take().expect("checked above");
            tracing::error!(
                "holes: {}#{}: mpv lists {} seekable cached ranges on the byte plane; its cache settings changed: no skip offered past bytes {}..{}",
                event.info_hash,
                event.file_idx,
                now.seekable_ranges,
                event.gap_start,
                event.gap_end
            );
            return Err(Step::Drop("seekable cached ranges on the byte plane: never offered".into()));
        }
        let reported = event.gap_start..event.gap_end;
        if self.given_up.iter().any(|g| g.info_hash == event.info_hash && g.file_idx == event.file_idx && overlaps(&g.gap, &reported)) {
            self.pending = None;
            return Err(Step::Drop("a gap given up on: not offered again in this load".into()));
        }
        let Some(gap) = swarm.open_hole(event) else {
            self.pending = None;
            return Err(Step::Drop("the read moved on, got its piece, a peer has it now, or playback left it".into()));
        };
        if let Err(reason) = now.stall.stalled_at_gap() {
            return Err(Step::Wait(reason));
        }
        // What mpv reports right after a seek of the viewer's, or a new load,
        // may still be the stall from before it (review round 6, F3): the look
        // after this one tells.
        if moved_on {
            return Err(Step::Wait("the viewer just seeked, or another file loads".into()));
        }
        let (Some(duration), Some(position), Some(held_until)) = (now.duration, now.stall.position(), now.stall.held_until()) else {
            return Err(Step::Wait("the player reports no duration, position or cache end".into()));
        };
        let event = HoleEvent { gap_start: gap.start, gap_end: gap.end, ..event.clone() };
        match plan(&event, duration, position, held_until, now.bitrate) {
            Ok((target, rate)) => Ok((
                (event.reader, event.at),
                Landing {
                    info_hash: event.info_hash,
                    file_idx: event.file_idx,
                    gap: event.gap_start..event.gap_end,
                    first_gap_start: event.gap_start,
                    stalled_at: position,
                    last_point: (held_until.max(position), event.at),
                    rate,
                    target,
                    landings: 1,
                    step_backs: 0,
                    // Both set once its seek is made ([`Self::landed`]).
                    seeked_at: now.at,
                    mark: 0,
                },
            )),
            Err(reason) => {
                self.pending = None;
                tracing::warn!(
                    "holes: {}#{}: stuck at {position:.1}s on bytes {}..{}, no landing estimate: {reason}; playback stays where it stalled",
                    event.info_hash,
                    event.file_idx,
                    event.gap_start,
                    event.gap_end
                );
                self.given_up.push(GivenUp { load: now.load, info_hash: event.info_hash, file_idx: event.file_idx, gap: event.gap_start..event.gap_end });
                Err(Step::Drop(reason))
            }
        }
    }

    /// The landing in flight: resumed past it, stuck in the gap, or left.
    /// `moved_on`: a seek of the viewer's or another load since the last look
    /// (the landing's own seek was made within one). It ends the landing
    /// wherever it went, before anything is read of the player: a seek past
    /// the landing reads like playback running past it (review round 5, N5).
    fn follow(&mut self, now: &Moment, swarm: &impl Swarm, moved_on: bool) -> Step {
        let landing = self.landing.clone().expect("a landing in flight");
        if moved_on || now.torrent.as_deref() != Some(landing.info_hash.as_str()) {
            self.landing = None;
            return Step::Drop("the viewer seeked, or the player moved on to another load: the landing is over, no outcome is shown".into());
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
                    // No seek of the viewer's (that ended the landing above):
                    // mpv's seek did not get there.
                    return self.give_up(&landing, now.load, format!("playback is at {position:.1}s, before the landing at {:.1}s", landing.target));
                }
                let past_it = position >= landing.target + LANDED_SLACK_SECS;
                let waiting = now.stall.user_paused == Some(false) && now.stall.paused_for_cache == Some(true);
                // At the landing, not past it yet: stuck there only on a
                // park's own verdict.
                let hole = match (!past_it && waiting).then(|| self.landings_hole(&landing, swarm, now)) {
                    Some(Err(step)) => return step,
                    Some(Ok(hole)) => hole,
                    None => None,
                };
                if let Some(hole) = hole.as_ref().filter(|h| overlaps(&h.gap, &landing.gap)) {
                    return self.step_on(&landing, hole.clone(), now);
                }
                // Playing past the landing, whatever is parked further on
                // (review round 4, B4: read-ahead in a second gap), or
                // waiting at it on a second gap right after it, which is its
                // own report's to wait on (review round 5, N4): the read got
                // past the landing's gap.
                if past_it || hole.is_some_and(|h| h.gap.start >= landing.gap.end) {
                    let Some(reads_from) = swarm.reads_from(&landing.info_hash, landing.file_idx) else {
                        // Cannot happen on the byte plane: playback past a gap
                        // is a stream seek past it.
                        tracing::error!("holes: {}#{}: playing at {position:.1}s with no stream seek since the landing", landing.info_hash, landing.file_idx);
                        return self.give_up(&landing, now.load, "the engine saw no seek of the landing's".into());
                    };
                    if let Some(step) = self.step_back(&landing, reads_from, now) {
                        return step;
                    }
                    if past_it && now.bitrate.is_none() && position < landing.target + BITRATE_WAIT_SECS {
                        return Step::Wait("the playing bitrate is not known yet".into());
                    }
                    self.landing = None;
                    return Step::Skipped { skipped: landing.target - landing.stalled_at };
                }
                Step::Wait("playing from the landing".into())
            }
            Some(true) => {
                if now.stall.user_paused != Some(false) {
                    return Step::Wait("paused by the viewer".into());
                }
                // Stuck only on the engine's own verdict on the landing's
                // park (review round 4, B3): a peer may still bring it.
                match self.landings_hole(&landing, swarm, now) {
                    Err(step) => step,
                    Ok(None) => Step::Wait("the landing's seek waits on data a peer may bring".into()),
                    Ok(Some(hole)) => self.step_on(&landing, hole, now),
                }
            }
        }
    }

    /// Where the landing's own read is parked, and on which gap, by the
    /// engine's verdict. `Err`: the parked read is one from before the
    /// landing's seek, which says nothing about the landing: on a busy machine
    /// mpv may not run the seek within the release's window, and the old read
    /// parks again where playback stalled, its verdict already made. That
    /// waits: the seek asks for its release until it runs
    /// ([`Seeks::ask_again`]). Not for good: a seek mpv answers from its
    /// stream buffer moves no read at all, and its park stays the old one's.
    /// Past [`SEEK_HELD`] the landing is given up on.
    fn landings_hole(&mut self, landing: &Landing, swarm: &impl Swarm, now: &Moment) -> Result<Option<ParkedHole>, Step> {
        let Some(hole) = swarm.player_hole(&landing.info_hash, landing.file_idx) else { return Ok(None) };
        if hole.jump > landing.mark {
            return Ok(Some(hole));
        }
        if now.at.saturating_duration_since(landing.seeked_at) < SEEK_HELD {
            return Err(Step::Wait("the read from before the landing is parked: the landing's seek has not run".into()));
        }
        Err(self.give_up(landing, now.load, format!("the landing at {:.1}s moved no read in {SEEK_HELD:?}: still parked at byte {}", landing.target, hole.at)))
    }

    /// The landing is stuck: its read is parked at `hole.at` on `hole.gap`,
    /// by the engine's verdict (mpv's one reader is the landing's). Land
    /// again, [`aim`]ing from this landing's point at the highest rate
    /// measured so far: every step errs short of the gap's end at the rates
    /// seen, and moves on by at least [`LANDING_MARGIN_SECS`].
    ///
    /// Only from a park that measures the landing (review round 6, F1), or
    /// the skipper gives up, back to the stall:
    /// - further on than the last point. A read parked no further did not
    ///   follow the target (a player that seeks by reading on, or the same
    ///   keyframe again), and stepping on would only move the target: a peer
    ///   that brings the gap meanwhile would have playback resume there,
    ///   video it could have played skipped.
    /// - in the landing's gap, or on a next one the landing reached: at most
    ///   its margin past the gap. Any other park is not on the way to the
    ///   landing (MKV's index at the end of the file, say).
    fn step_on(&mut self, landing: &Landing, hole: ParkedHole, now: &Moment) -> Step {
        let reach = landing.gap.end + (LANDING_MARGIN_SECS * landing.rate) as u64;
        let gap = if overlaps(&hole.gap, &landing.gap) {
            landing.gap.start.min(hole.gap.start)..landing.gap.end.max(hole.gap.end)
        } else if hole.gap.start >= landing.gap.end && hole.at <= reach {
            // The landing fell into the next gap.
            hole.gap.clone()
        } else {
            return self.give_up(landing, now.load, format!("the landing's read is parked at byte {}, not in the gap nor within its reach past it (byte {reach})", hole.at));
        };
        let (h0, a0) = landing.last_point;
        if hole.at <= a0 {
            return self.give_up(landing, now.load, format!("the landing at {:.1}s did not move the read: parked at byte {}, no further than byte {a0} before it", landing.target, hole.at));
        }
        let landing = Landing { gap, ..landing.clone() };
        if landing.landings >= MAX_LANDINGS {
            return self.give_up(&landing, now.load, format!("{} landings past this gap fell inside it", landing.landings));
        }
        let point = (landing.target, hole.at);
        // The bytes a second between the last point and this landing: at
        // least that much the gap holds (the landing's keyframe is at or
        // before its target, so this under-counts it).
        let rate = landing.rate.max((point.1 - a0) as f64 / (point.0 - h0));
        let target = aim(point, landing.gap.end, rate);
        if let Some(duration) = now.duration.filter(|d| target > d - END_GUARD_SECS) {
            return self.give_up(&landing, now.load, format!("the gap runs to {target:.1}s of {duration:.1}s, nothing left to land on"));
        }
        tracing::info!(
            "holes: {}#{}: the landing at {:.1}s is stuck (read parked at byte {} in bytes {}..{}); landing at {target:.1}s",
            landing.info_hash,
            landing.file_idx,
            landing.target,
            hole.at,
            landing.gap.start,
            landing.gap.end,
        );
        self.landing = None;
        Step::Land { target, landing: Landing { target, rate, last_point: point, landings: landing.landings + 1, seeked_at: now.at, ..landing } }
    }

    /// The landing plays, its read having started at byte `reads_from`: land
    /// again, earlier, if that is too far past the gap (review round 6, F2:
    /// the gap was denser than the rate it was converted at). `None` when it
    /// is not, or when no earlier spot is left to try.
    ///
    /// The bytes between the gap's end and `reads_from` are watchable video
    /// skipped. They are turned into seconds twice, and the longer one
    /// counts:
    /// - at the rate from the last point to here, across the gap: more than
    ///   [`LANDING_MARGIN_SECS`] is too far. A gap no denser than the
    ///   landing's rate never reads as that.
    /// - at the bitrate playing here: that rate is too high when sparse video
    ///   follows a dense gap (few bytes, many seconds). mpv measures it over
    ///   as little as half a second, and the frames between keyframes run at
    ///   about half the average, so only twice the margin is too far.
    ///
    /// The step back never goes to or before the last point plus the margin:
    /// that one is known to lie in the gap (or to be the stall). So every
    /// step back lands past the gap at an earlier spot, or in it at a later
    /// one, and what is left between the two shrinks.
    fn step_back(&mut self, landing: &Landing, reads_from: u64, now: &Moment) -> Option<Step> {
        let past = reads_from.checked_sub(landing.gap.end).filter(|b| *b > 0)? as f64;
        let (h0, a0) = landing.last_point;
        let across = (reads_from - a0) as f64 / (landing.target - h0);
        let by_rate = Some(past / across).filter(|secs| *secs > LANDING_MARGIN_SECS);
        let by_bitrate = now.bitrate.filter(|b| b.is_finite() && *b > 0.0).map(|b| past / (b / 8.0)).filter(|secs| *secs > 2.0 * LANDING_MARGIN_SECS);
        let secs = by_rate.into_iter().chain(by_bitrate).reduce(f64::max)?;
        let target = (landing.target - secs + LANDING_MARGIN_SECS).max(h0 + LANDING_MARGIN_SECS);
        if target > landing.target - LANDED_SLACK_SECS {
            return None;
        }
        if now.stall.user_paused != Some(false) {
            // The picture the viewer paused on stays where it is.
            return Some(Step::Wait("too far past the gap, but paused by the viewer: stepped back once it plays".into()));
        }
        if landing.step_backs >= MAX_STEP_BACKS {
            return Some(self.give_up(landing, now.load, format!("still {secs:.1}s past the gap after {} steps back", landing.step_backs)));
        }
        tracing::info!(
            "holes: {}#{}: the landing at {:.1}s reads from byte {reads_from}, about {secs:.1}s past the gap's end (byte {}); landing back at {target:.1}s",
            landing.info_hash,
            landing.file_idx,
            landing.target,
            landing.gap.end,
        );
        self.landing = None;
        let landing = Landing { target, rate: landing.rate.max(across), step_backs: landing.step_backs + 1, seeked_at: now.at, ..landing.clone() };
        Some(Step::Land { target, landing })
    }

    /// Give up on `landing`'s gap for the rest of the load `load`: back to
    /// where playback stalled (review round 4, B5).
    fn give_up(&mut self, landing: &Landing, load: u64, reason: String) -> Step {
        self.landing = None;
        self.given_up.push(GivenUp {
            load,
            info_hash: landing.info_hash.clone(),
            file_idx: landing.file_idx,
            gap: landing.first_gap_start.min(landing.gap.start)..landing.gap.end,
        });
        Step::GiveUp { back_to: landing.stalled_at, reason }
    }

    /// The seek of a [`Step::Land`] was made at `at`, its own read to begin
    /// after `mark`.
    fn landed(&mut self, landing: Landing, at: Instant, mark: u64) {
        self.landing = Some(Landing { seeked_at: at, mark, ..landing });
    }
}

/// What one look of the skipper did.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Looked {
    Nothing,
    /// The viewer is offered a skip. The player was not moved.
    Offered { id: u64 },
    /// What stood with the viewer no longer does, and has no outcome: an
    /// offer, or a skip under way that a seek of the viewer's or another load
    /// ended. The player was not moved.
    Withdrawn,
    /// The player was moved to `target`, for the viewer's click; `first`: the
    /// skip starts with it.
    Landed { target: f64, released: usize, first: bool },
    /// Playback runs past the landing: the viewer is told `skipped` seconds
    /// were skipped.
    Skipped { skipped: f64 },
    /// The skip was given up on: the player was put back at `back_to`, and
    /// the viewer is told.
    GaveUp { back_to: f64 },
}

/// One look of the skipper at the player of load `load`, the move made if
/// the viewer's click asked for one (the shell's skipper thread, and the
/// end-to-end tests). `seeks` is the player's, held for the whole look
/// ([`Seeks`]).
pub(crate) fn look(mpv: &Mpv, engine: &Engine, seeks: &mut Seeks, load: u64, skipper: &mut Skipper) -> Looked {
    if !skipper.waiting() {
        return Looked::Nothing;
    }
    let now = Moment::from_player(mpv, load, seeks.viewer_seeks());
    act(&now, engine, &mut PlayerOps::new(mpv, Some(engine)), seeks, skipper)
}

/// [`look`] at the moment `now`, on any player and engine.
fn act(now: &Moment, swarm: &impl Swarm, ops: &mut impl SeekOps, seeks: &mut Seeks, skipper: &mut Skipper) -> Looked {
    let stood = skipper.stands();
    let step = match skipper.step(now, swarm) {
        Step::Land { target, landing } => {
            let position = now.stall.position().unwrap_or(f64::NAN);
            tracing::warn!(
                "holes: {}#{}: at {position:.1}s, no peer has bytes {}..{}; landing at {target:.1}s (landing {}, stepped back {} times)",
                landing.info_hash,
                landing.file_idx,
                landing.gap.start,
                landing.gap.end,
                landing.landings,
                landing.step_backs
            );
            swarm.mark_seeks(&landing.info_hash, landing.file_idx);
            match seeks.land(target, ops) {
                Ok((released, mark)) => {
                    let first = landing.is_first();
                    skipper.landed(landing, Instant::now(), mark);
                    return Looked::Landed { target, released, first };
                }
                Err(e) => skipper.give_up(&landing, now.load, format!("mpv refused the landing at {target:.1}s: {e}")),
            }
        }
        // Not an offer in another's place, nor an outcome: those are told.
        step @ (Step::Idle | Step::Wait(_) | Step::Drop(_)) if stood && !skipper.stands() => {
            tracing::info!("holes: the offer, or the skip under way, is withdrawn: {step:?}");
            return Looked::Withdrawn;
        }
        step => step,
    };
    match step {
        Step::Idle | Step::Wait(_) => Looked::Nothing,
        Step::Drop(reason) => {
            tracing::info!("holes: no skip: {reason}");
            Looked::Nothing
        }
        Step::Offer { id } => {
            tracing::info!("holes: playback is stuck at a hole; offering a skip (offer {id})");
            Looked::Offered { id }
        }
        Step::Land { .. } => unreachable!("made or given up above"),
        Step::Skipped { skipped } => {
            tracing::info!("holes: the landing is past the gap: skipped {skipped:.1}s");
            Looked::Skipped { skipped }
        }
        Step::GiveUp { back_to, reason } => {
            tracing::warn!("holes: giving up on the skip ({reason}); back to {back_to:.1}s, where playback stalled");
            if let Err(e) = seeks.seek_with(back_to, ops) {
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
/// # hole.mkv.packets.csv, hole.mp4.packets.csv: their video packets, as
/// # vbr.packets.csv below (the same ffprobe command on each)
///
/// # hole-g12.mkv, hole-g12.mp4: the same with a keyframe every half second
/// (the same with -g 12: hole-g12.mkv, and with -movflags +faststart: hole-g12.mp4)
///
/// # hole-g240.mkv: the same with a keyframe every 10 s (-g 240), and its
/// # packet list hole-g240.mkv.packets.csv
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

    /// On the byte plane, no cached ranges, no seek of the viewer's yet,
    /// playing at the test file's average (1000 bytes in 100 s).
    fn moment_at(load: u64, stall: Stall, at: Instant) -> Moment {
        Moment { load, torrent: Some(IH.into()), byte_plane: true, seekable_ranges: 0, duration: Some(100.0), stall, bitrate: Some(80.0), viewer_seeks: 0, at }
    }

    fn moment(load: u64, stall: Stall) -> Moment {
        moment_at(load, stall, Instant::now())
    }

    /// Where the reads stood before a test's landing: its own read's jump is
    /// the next one ([`parked`]), the read it left behind this one.
    const MARK: u64 = 7;

    /// The engine's answers, as a test sets them.
    #[derive(Default)]
    struct Answers {
        open: Option<Range<u64>>,
        hole: Option<ParkedHole>,
        /// Where the landing's read started; unset: byte 0, never too far.
        reads_from: u64,
    }

    impl Swarm for Answers {
        fn open_hole(&self, _: &HoleEvent) -> Option<Range<u64>> {
            self.open.clone()
        }

        fn player_hole(&self, _: &str, _: usize) -> Option<ParkedHole> {
            self.hole.clone()
        }

        fn mark_seeks(&self, _: &str, _: usize) {}

        fn reads_from(&self, _: &str, _: usize) -> Option<u64> {
            Some(self.reads_from)
        }
    }

    fn open(gap: Option<Range<u64>>) -> Answers {
        Answers { open: gap, ..Answers::default() }
    }

    /// The landing's own read parked at `at` on `gap`, by the engine's verdict.
    fn parked(at: u64, gap: Range<u64>) -> Answers {
        Answers { hole: Some(ParkedHole { at, gap, jump: MARK + 1 }), ..Answers::default() }
    }

    /// A step with the engine answering "still a hole: `gap`" and no stuck
    /// read.
    fn step(skipper: &mut Skipper, now: &Moment, gap: Option<Range<u64>>) -> Step {
        skipper.step(now, &open(gap))
    }

    /// The offer `now` makes, taken by a click at once: the step the click
    /// got, or the step made instead of an offer.
    fn offered_and_clicked(skipper: &mut Skipper, now: &Moment, swarm: &impl Swarm) -> Step {
        match skipper.step(now, swarm) {
            Step::Offer { id } => {
                skipper.click(id);
                skipper.step(now, swarm)
            }
            other => other,
        }
    }

    /// A skipper with an offer standing on the gap 400..500, playback stuck
    /// at 39 s in load 1: with the offer's id.
    fn with_an_offer() -> (Skipper, u64) {
        let mut skipper = Skipper::default();
        skipper.report(event(500));
        match step(&mut skipper, &moment(1, stuck_at(39.0)), Some(400..500)) {
            Step::Offer { id } => (skipper, id),
            other => panic!("an offer: {other:?}"),
        }
    }

    #[test]
    fn a_stuck_hole_is_offered_and_nothing_moves_without_a_click() {
        // Michael 2026-12-26: "a gap skip button, never automatic".
        let (mut skipper, id) = with_an_offer();
        // However long it stands: one offer, no seek.
        let start = t0();
        for look in 1..=400u32 {
            let now = moment_at(1, stuck_at(39.0), start + SKIP_POLL * look);
            let step = step(&mut skipper, &now, Some(400..500));
            assert!(matches!(step, Step::Wait(_)), "look {look}: {step:?}");
        }
        assert!(skipper.waiting(), "the offer still stands");
        // The click: the landing, with the gap as the engine has it now (200
        // bytes past the parked read: 20 s past the data held).
        skipper.click(id);
        match step(&mut skipper, &moment(1, stuck_at(39.0)), Some(400..600)) {
            Step::Land { target, .. } => assert_eq!(target, 39.0 + HELD + 20.0 + LANDING_MARGIN_SECS),
            other => panic!("the click lands: {other:?}"),
        }
    }

    #[test]
    fn an_offer_ends_with_any_of_its_conditions_and_a_click_on_it_then_moves_nothing() {
        let still = || Some(400..500);
        let paused = Stall::read(Some("yes"), Some("no"), Some("yes"), Some(39.0), Some(r#"{"cache-end":39.75}"#));
        let stuck = || moment(1, stuck_at(39.0));
        // What the look after the offer sees, and whether the same hole may
        // be offered again once it is stuck at it as before.
        let endings: Vec<(&str, Moment, Option<Range<u64>>, bool)> = vec![
            ("the piece came, or a peer has it", stuck(), None, false),
            ("the viewer paused", moment(1, paused), still(), true),
            ("playback runs", moment(1, resumed_at(39.0)), still(), true),
            ("a seek is under way", moment(1, seeking_to(60.0)), still(), true),
            ("the viewer seeked, mpv still reports the old stall", Moment { viewer_seeks: 1, ..stuck() }, still(), true),
            ("another load, mpv still reports the old stall", moment(2, stuck_at(39.0)), still(), true),
            ("another torrent", Moment { torrent: Some("f".repeat(40)), ..stuck() }, still(), false),
            ("nothing plays", Moment { torrent: None, ..stuck() }, still(), false),
            ("the HTTP route", Moment { byte_plane: false, ..stuck() }, still(), false),
            ("cached ranges", Moment { seekable_ranges: 1, ..stuck() }, still(), false),
        ];
        for (ending, now, gap, again) in endings {
            // The click comes with the ending, or a look after it.
            for click_with_it in [true, false] {
                let (mut skipper, id) = with_an_offer();
                if click_with_it {
                    skipper.click(id);
                }
                let ended = step(&mut skipper, &now, gap.clone());
                assert!(matches!(ended, Step::Wait(_) | Step::Drop(_)), "{ending}: {ended:?}");
                assert_eq!(skipper.offer, None, "{ending}: withdrawn");
                assert_eq!(skipper.waiting(), again, "{ending}: the report");
                // Stuck there once more: a new offer, never the old click's.
                skipper.click(id);
                let after = step(&mut skipper, &Moment { load: now.load, viewer_seeks: now.viewer_seeks, ..stuck() }, still());
                if again {
                    assert!(matches!(after, Step::Offer { id: new } if new != id), "{ending}: {after:?}");
                } else {
                    assert_eq!(after, Step::Idle, "{ending}");
                }
            }
        }
        // No player at all.
        let (mut skipper, _) = with_an_offer();
        assert!(skipper.forget("no player"), "an offer stood");
        assert!(!skipper.waiting());
        assert!(!skipper.forget("no player"), "nothing stands any more");
        // Nor in the middle of a skip.
        let mut skipper = Skipper::default();
        landed(&mut skipper, t0());
        assert!(skipper.forget("no player"), "a skip was under way");
    }

    #[test]
    fn a_click_takes_the_offer_of_the_read_it_was_made_for_only() {
        // The read moved to another gap: its report replaces the old one, and
        // the offer the viewer saw was not for it.
        let (mut skipper, id) = with_an_offer();
        skipper.report(event_at(600, 700));
        skipper.click(id);
        let other = step(&mut skipper, &moment(1, stuck_at(59.0)), Some(600..700));
        assert!(matches!(other, Step::Offer { id: new } if new != id), "{other:?}");
        // The old offer's click comes in late, with the new one standing.
        skipper.click(id);
        let late = step(&mut skipper, &moment(1, stuck_at(59.0)), Some(600..700));
        assert!(matches!(late, Step::Wait(_)), "{late:?}");
        // The same read reported again (its verdict lapsed for a moment): the
        // same offer.
        let (mut skipper, id) = with_an_offer();
        skipper.report(event(500));
        assert!(matches!(step(&mut skipper, &moment(1, stuck_at(39.0)), Some(400..500)), Step::Wait(_)));
        skipper.click(id);
        assert!(matches!(step(&mut skipper, &moment(1, stuck_at(39.0)), Some(400..500)), Step::Land { .. }));
        // A second click, while the skip it asked for runs: nothing more.
        let (mut skipper, id) = with_an_offer();
        let start = t0();
        skipper.click(id);
        let Step::Land { target, landing } = step(&mut skipper, &moment_at(1, stuck_at(39.0), start), Some(400..500)) else { panic!() };
        skipper.landed(landing, start, MARK);
        skipper.click(id);
        let again = step(&mut skipper, &moment_at(1, seeking_to(target), start + Duration::from_secs(1)), None);
        assert!(matches!(again, Step::Wait(_)), "{again:?}");
    }

    #[test]
    fn a_landing_mpv_did_not_reach_is_given_up_on() {
        // The seek is over and playback is before the landing, with no seek
        // of the viewer's: the viewer who clicked is told it failed.
        let start = t0();
        let mut skipper = Skipper::default();
        landed(&mut skipper, start);
        let step = step(&mut skipper, &moment_at(1, stuck_at(39.0), start + Duration::from_secs(1)), None);
        assert!(matches!(step, Step::GiveUp { back_to, .. } if back_to == 39.0), "{step:?}");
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
    }

    /// A player and an engine for [`Seeks`], as a test sets them.
    #[derive(Default)]
    struct FakeOps {
        ops: Vec<Op>,
        /// The engine's jump count.
        jumps: u64,
        /// The jump the parked read began at.
        read: u64,
        /// The demuxer's seek count, over the byte plane.
        ran: Option<u64>,
        seeking: bool,
        cache: &'static str,
        /// mpv refuses this many seeks.
        refuses: usize,
        /// mpv runs the seek inside `set_time`: the seek's own read parks
        /// before the call returns.
        runs_at_once: bool,
    }

    impl SeekOps for FakeOps {
        fn set_time(&mut self, target: f64) -> Result<(), String> {
            self.ops.push(Op::Set(target));
            if self.refuses > 0 {
                self.refuses -= 1;
                return Err("refused".into());
            }
            if self.runs_at_once {
                self.jumps += 1;
                self.read = self.jumps;
            }
            Ok(())
        }

        fn mark(&mut self) -> Option<u64> {
            Some(self.jumps)
        }

        fn ran(&mut self) -> Option<u64> {
            self.ran
        }

        fn release(&mut self, mark: u64, ran: Option<u64>) -> usize {
            if self.read > mark || self.ran != ran {
                return 0;
            }
            self.ops.push(Op::Release);
            1
        }

        fn seeking(&mut self) -> Option<bool> {
            Some(self.seeking)
        }

        fn cache_state(&mut self) -> Option<String> {
            Some(self.cache.to_owned())
        }
    }

    #[test]
    fn a_seek_releases_the_parked_read_once_it_is_queued_and_one_from_the_cache_nothing() {
        let mut seeks = Seeks::default();
        // The byte plane: no cached ranges, every seek a stream seek.
        let mut ops = FakeOps { cache: r#"{"seekable-ranges":[],"cache-end":39.8}"#, ..FakeOps::default() };
        assert_eq!(seeks.seek_with(38.9, &mut ops), Ok(1));
        assert_eq!(std::mem::take(&mut ops.ops), vec![Op::Set(38.9), Op::Release], "released after the seek is queued");
        // The HTTP route, answered from mpv's cache: nothing released, then
        // or later.
        ops.cache = r#"{"seekable-ranges":[{"start":0.0,"end":7.958}],"cache-end":39.8}"#;
        assert_eq!(seeks.seek_with(2.0, &mut ops), Ok(0));
        ops.seeking = true;
        assert_eq!(seeks.ask_again(2, t0(), &mut ops), None);
        assert_eq!(ops.ops, vec![Op::Set(2.0)]);
    }

    #[test]
    fn a_release_never_reaches_the_seeks_own_read() {
        // Round 7, traced over HTTP: mpv ran the seek before the call that
        // queued it returned, and the seek's own read was parked by then.
        let mut seeks = Seeks::default();
        let mut ops = FakeOps { runs_at_once: true, seeking: true, ..FakeOps::default() };
        assert_eq!(seeks.seek_with(25.4, &mut ops), Ok(0));
        for _ in 0..3 {
            assert_eq!(seeks.ask_again(1, t0(), &mut ops), Some(SKIP_POLL), "still in the seek: a slow piece, say");
        }
        assert_eq!(ops.ops, vec![Op::Set(25.4)], "nothing is released for a seek that ran");
    }

    #[test]
    fn a_seek_is_asked_for_until_it_ran_and_never_after() {
        let mut seeks = Seeks::default();
        let mut ops = FakeOps { seeking: true, ..FakeOps::default() };
        assert_eq!(seeks.seek_with(37.3, &mut ops), Ok(1));
        // mpv's demuxer resyncs: it reads on, and the seek still waits.
        assert_eq!(seeks.ask_again(1, t0(), &mut ops), Some(ASK_ON));
        assert_eq!(seeks.ask_again(1, t0(), &mut ops), Some(ASK_ON));
        ops.ops.clear();
        // The seek ran; the same old read parks again later.
        ops.seeking = false;
        assert_eq!(seeks.ask_again(1, Instant::now() + SEEK_TOLD, &mut ops), None);
        ops.seeking = true;
        assert_eq!(seeks.ask_again(1, t0(), &mut ops), None, "over for good");
        assert_eq!(ops.ops, vec![], "nothing released once the seek ran");
        // A newer seek takes the place of one still held.
        seeks.seek_with(40.0, &mut ops).unwrap();
        seeks.seek_with(50.0, &mut ops).unwrap();
        assert_eq!(seeks.ask_again(2, t0(), &mut ops), None, "the older seek asks for nothing any more");
        assert_eq!(seeks.ask_again(3, t0(), &mut ops), Some(ASK_ON));
        seeks.new_load();
        assert_eq!(seeks.ask_again(3, t0(), &mut ops), None, "another file");
    }

    #[test]
    fn nothing_is_released_once_the_demuxer_ran_the_seek_though_mpv_is_still_in_it() {
        // Measured 2026-12-26: a seek to a keyframe in mpv's stream buffer
        // moves no read (no jump), and mpv says `seeking` until playback
        // restarts at the target. The read then parked at the gap is the
        // seek's own.
        let mut seeks = Seeks::default();
        let mut ops = FakeOps { ran: Some(1), ..FakeOps::default() };
        assert_eq!(seeks.seek_with(31.4, &mut ops), Ok(1));
        ops.ops.clear();
        let queued = seeks.queued.as_ref().unwrap().at;
        assert_eq!(seeks.ask_again(1, queued + ASK_ON, &mut ops), Some(ASK_ON), "mpv does not say yet that it seeks");
        assert_eq!(ops.ops, vec![], "and nothing is released until it does");
        ops.seeking = true;
        assert_eq!(seeks.ask_again(1, queued + ASK_ON * 2, &mut ops), Some(ASK_ON), "MKV's rereads");
        assert_eq!(std::mem::take(&mut ops.ops), vec![Op::Release]);
        ops.read = 1; // stands in for a reread not parked yet
        assert_eq!(seeks.ask_again(1, queued + ASK_ON * 3, &mut ops), Some(ASK_ON), "it parks any moment");
        assert_eq!(seeks.ask_again(1, queued + ASK_ON * 2 + REREAD_SOON, &mut ops), Some(SKIP_POLL), "it did not");
        ops.read = 0;
        ops.ran = Some(2);
        assert_eq!(seeks.ask_again(1, queued + ASK_ON * 3, &mut ops), None, "it ran");
        assert_eq!(ops.ops, vec![]);
    }

    #[test]
    fn the_demuxers_seeks_are_read_from_its_cache_state() {
        assert_eq!(demuxer_seeks(Some(r#"{"seekable-ranges":[],"debug-low-level-seeks":2}"#)), Some(2));
        assert_eq!(demuxer_seeks(None), None, "no file loaded");
    }

    #[test]
    fn a_seek_held_with_nothing_to_release_is_told_once() {
        // Over HTTP an earlier seek's request reached the engine after this
        // one's mark: its read holds the seek and is never released for it.
        let mut seeks = Seeks::default();
        let mut ops = FakeOps { runs_at_once: true, seeking: true, ..FakeOps::default() };
        seeks.seek_with(60.0, &mut ops).unwrap();
        let queued = t0();
        let told = |seeks: &Seeks| !seeks.queued.as_ref().expect("still held").tell_held;
        assert_eq!(seeks.ask_again(1, queued + JUMP_GRACE, &mut ops), Some(SKIP_POLL));
        assert!(!told(&seeks), "a release may still come");
        assert_eq!(seeks.ask_again(1, queued + SEEK_HELD, &mut ops), Some(SKIP_POLL), "still asked for");
        assert!(told(&seeks));
        assert!(!seeks.queued.as_mut().unwrap().held(queued + SEEK_HELD * 2), "once a seek");
        // A release starts the wait again; the next seek is told of anew.
        let mut ops = FakeOps { seeking: true, ..FakeOps::default() };
        seeks.seek_with(61.0, &mut ops).unwrap();
        let queued = t0();
        assert_eq!(seeks.ask_again(2, queued + SEEK_HELD, &mut ops), Some(ASK_ON), "released");
        ops.read = 1; // begun after the mark
        assert_eq!(seeks.ask_again(2, queued + SEEK_HELD + SKIP_POLL, &mut ops), Some(SKIP_POLL));
        assert!(!told(&seeks), "just released: not held");
        assert_eq!(seeks.ask_again(2, queued + SEEK_HELD * 2, &mut ops), Some(SKIP_POLL));
        assert!(told(&seeks));
    }

    /// What the skipper does at `now` ([`act`]).
    fn acted(now: &Moment, swarm: &Answers, ops: &mut FakeOps, skipper: &mut Skipper) -> Looked {
        act(now, swarm, ops, &mut Seeks::default(), skipper)
    }

    #[test]
    fn the_viewer_hears_of_a_skip_from_its_click_to_its_end() {
        let start = t0();
        // The first look after the seek was made (its clock is the real one).
        let later = start + Duration::from_secs(1);
        let ops = &mut FakeOps { jumps: MARK, runs_at_once: true, ..FakeOps::default() };
        let gap = || open(Some(400..500));
        let skipping = |ops: &mut FakeOps| {
            let (mut skipper, id) = with_an_offer();
            skipper.click(id);
            let looked = acted(&moment_at(1, stuck_at(39.0), start), &gap(), ops, &mut skipper);
            let Looked::Landed { target, first: true, .. } = looked else { panic!("the click's landing: {looked:?}") };
            (skipper, target)
        };
        // A later landing of the same skip is not a skip of its own.
        let (mut skipper, target) = skipping(ops);
        let stuck = Answers { hole: Some(ParkedHole { at: 450, gap: 400..500, jump: ops.jumps }), ..Answers::default() };
        let looked = acted(&moment_at(1, seeking_to(target), later), &stuck, ops, &mut skipper);
        let Looked::Landed { target, first: false, .. } = looked else { panic!("{looked:?}") };
        // Its outcome.
        let looked = acted(&moment_at(1, resumed_at(target + 1.0), later + Duration::from_secs(1)), &Answers::default(), ops, &mut skipper);
        assert!(matches!(looked, Looked::Skipped { .. }), "{looked:?}");
        // Or its end without one: the viewer seeks, or another file loads.
        for left in [
            Moment { viewer_seeks: 1, ..moment_at(1, seeking_to(10.0), later) },
            moment_at(2, resumed_at(39.0), later),
            Moment { torrent: None, ..moment_at(1, resumed_at(39.0), later) },
        ] {
            let (mut skipper, _) = skipping(ops);
            assert_eq!(acted(&left, &Answers::default(), ops, &mut skipper), Looked::Withdrawn, "{left:?}");
            assert_eq!(acted(&left, &Answers::default(), ops, &mut skipper), Looked::Nothing, "told once");
        }
    }

    #[test]
    fn a_click_whose_offer_no_longer_holds_is_answered_and_the_next_look_offers_again() {
        // The web shows the skip under way from the click on, so the look
        // that finds the offer gone must end that line.
        let ops = &mut FakeOps::default();
        let (mut skipper, id) = with_an_offer();
        skipper.click(id);
        assert_eq!(acted(&moment(1, resumed_at(39.0)), &open(Some(400..500)), ops, &mut skipper), Looked::Withdrawn);
        assert_eq!(ops.ops, vec![], "the player is not moved");
        let again = acted(&moment(1, stuck_at(39.0)), &open(Some(400..500)), ops, &mut skipper);
        assert!(matches!(again, Looked::Offered { id: new } if new != id), "still stuck: {again:?}");
        // The read moved to another gap: the new offer takes the line's place.
        skipper.report(event_at(600, 700));
        skipper.click(id + 1);
        let other = acted(&moment(1, stuck_at(59.0)), &open(Some(600..700)), ops, &mut skipper);
        assert!(matches!(other, Looked::Offered { .. }), "{other:?}");
    }

    #[test]
    fn a_landing_mpv_refuses_is_a_failed_skip_back_where_playback_stalled() {
        let (mut skipper, id) = with_an_offer();
        skipper.click(id);
        let ops = &mut FakeOps { refuses: 1, ..FakeOps::default() };
        let looked = acted(&moment(1, stuck_at(39.0)), &open(Some(400..500)), ops, &mut skipper);
        assert_eq!(looked, Looked::GaveUp { back_to: 39.0 });
        assert!(matches!(ops.ops[..], [Op::Set(landing), Op::Set(back), Op::Release] if landing > 39.0 && back == 39.0), "{:?}", ops.ops);
        assert!(!skipper.waiting());
        // Not offered again in this load.
        skipper.report(event(500));
        assert_eq!(acted(&moment(1, stuck_at(39.0)), &open(Some(400..500)), ops, &mut skipper), Looked::Nothing);
    }

    #[test]
    fn the_read_from_before_a_landing_says_nothing_about_it() {
        // On a busy machine mpv has not run the landing's seek when the
        // release's window ends: the old read parks again at byte 400, its
        // verdict already a hole.
        let old = |at: u64| Answers { hole: Some(ParkedHole { at, gap: 400..500, jump: MARK }), ..Answers::default() };
        let start = t0();
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        for ms in [500, 750, 2000] {
            let step = skipper.step(&moment_at(1, seeking_to(target), start + Duration::from_millis(ms)), &old(400));
            assert!(matches!(step, Step::Wait(_)), "+{ms} ms: {step:?}");
        }
        // The seek ran: its own read is judged as ever, a step on ...
        let mut ran = skipper;
        let step = ran.step(&moment_at(1, seeking_to(target), start + Duration::from_secs(3)), &parked(450, 400..500));
        assert!(matches!(step, Step::Land { .. }), "{step:?}");
        // ... or, parked no further, given up on.
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        let step = skipper.step(&moment_at(1, seeking_to(target), start + Duration::from_secs(3)), &parked(400, 400..500));
        assert!(matches!(step, Step::GiveUp { back_to, .. } if back_to == 39.0), "{step:?}");
        // A seek that moves no read is not waited on for good.
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        let step = skipper.step(&moment_at(1, seeking_to(target), start + SEEK_HELD), &old(400));
        assert!(matches!(step, Step::GiveUp { back_to, .. } if back_to == 39.0), "{step:?}");
    }

    #[test]
    fn a_landing_is_not_stepped_back_while_the_viewer_has_paused() {
        // The landing is long (its read starts at byte 600, 10 s past the
        // gap's end at this bitrate); the viewer paused just past it.
        let start = t0();
        let long = || Answers { reads_from: 600, ..Answers::default() };
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        let at = target + LANDED_SLACK_SECS;
        let paused = |pause: Option<&str>| Stall::read(pause, Some("no"), Some("no"), Some(at), Some(r#"{"cache-end":99.0}"#));
        for pause in [Some("yes"), None] {
            let step = skipper.step(&moment_at(1, paused(pause), start + Duration::from_secs(1)), &long());
            assert!(matches!(step, Step::Wait(_)), "pause {pause:?}: the picture stays: {step:?}");
        }
        let step = skipper.step(&moment_at(1, paused(Some("no")), start + Duration::from_secs(9)), &long());
        assert!(matches!(step, Step::Land { target: back, .. } if back < target), "playing again: {step:?}");
        // A landing that needs no step back is done, paused or not.
        let mut skipper = Skipper::default();
        landed(&mut skipper, start);
        let step = skipper.step(&moment_at(1, paused(Some("yes")), start + Duration::from_secs(1)), &Answers::default());
        assert!(matches!(step, Step::Skipped { .. }), "{step:?}");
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
        assert_eq!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, None), Ok((39.0 + HELD + 10.0 + LANDING_MARGIN_SECS, 10.0)));
    }

    #[test]
    fn the_first_landing_errs_short_at_the_playing_bitrate() {
        // Review round 3, F3. The file averages 10 bytes/s; it plays at 40
        // bytes/s (320 b/s) here: the gap's 100 bytes are 2.5 s, not 10.
        assert_eq!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, Some(320.0)), Ok((39.0 + HELD + 2.5 + LANDING_MARGIN_SECS, 40.0)));
        // Playing under the average: the average, the shorter of the two.
        assert_eq!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, Some(8.0)), Ok((39.0 + HELD + 10.0 + LANDING_MARGIN_SECS, 10.0)));
        // Nonsense is ignored.
        assert_eq!(plan(&event(500), 100.0, 39.0, 39.0 + HELD, Some(f64::NAN)), Ok((39.0 + HELD + 10.0 + LANDING_MARGIN_SECS, 10.0)));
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
        let (target, _) = plan(&event(500), 100.0, stall, stall + HELD, None).unwrap();
        let skipped = target - stall;
        assert!(skipped <= bound + 1e-9, "skipped {skipped:.1}s for a gap of {gap_at_average_bitrate:.1}s at the average bitrate (bound {bound:.2}s)");
    }

    #[test]
    fn never_skips_backwards_or_off_the_end() {
        // A gap that, as reported, ends before the read (cannot happen; no
        // negative skip if it did): past the data held by the margin.
        assert_eq!(plan(&event(100), 100.0, 30.0, 30.0 + HELD, None).map(|p| p.0), Ok(30.0 + HELD + LANDING_MARGIN_SECS));
        assert!(plan(&event_at(400, 990), 100.0, 40.0, 40.0 + HELD, None).is_err(), "nothing left to land on");
    }

    /// A report for the gap 400..500, stuck at 39 s: the landing, made.
    fn landed(skipper: &mut Skipper, at: Instant) -> f64 {
        skipper.report(event(500));
        let Step::Land { target, landing } = offered_and_clicked(skipper, &moment_at(1, stuck_at(39.0), at), &open(Some(400..500))) else { panic!() };
        skipper.landed(landing, at, MARK);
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
        // Stuck at the gap.
        assert!(matches!(step(&mut skipper, &moment(1, stuck_at(39.0)), Some(400..500)), Step::Offer { .. }));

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
        // only from one in the landing's gap (or just past it, while mpv is
        // in the landing's seek: the landing fell into the next gap).
        let start = t0();
        let later = start + Duration::from_secs(60);
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        assert!(matches!(skipper.step(&moment_at(1, seeking_to(target), later), &Answers::default()), Step::Wait(_)), "no verdict: wait");

        assert!(matches!(skipper.step(&moment_at(1, seeking_to(target), later), &parked(450, 400..500)), Step::Land { .. }), "its own gap");
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        match skipper.step(&moment_at(1, seeking_to(target), later), &parked(510, 505..700)) {
            Step::Land { landing, .. } => assert_eq!(landing.gap, 505..700, "the next gap is the one landed past now"),
            other => panic!("{other:?}"),
        }
        // Resumed at the landing and waiting for data on its own gap: stuck.
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        let waiting = playing(Some("yes"), Some(target), Some(&format!(r#"{{"cache-end":{}}}"#, target + 0.5)));
        assert!(matches!(skipper.step(&moment_at(1, waiting, later), &parked(450, 400..500)), Step::Land { .. }));
    }

    #[test]
    fn a_second_gap_right_past_the_landing_ends_it_and_its_report_takes_over() {
        // Review round 5, N4: the landing's seek is done and playback waits
        // at the landing on a second gap right after it. The landing past the
        // first gap is over (the viewer is told), and the second gap's report
        // is the one waited on now; before, the skipper waited "playing from
        // the landing" for good.
        let start = t0();
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        skipper.report(event_at(600, 700));
        let waiting = playing(Some("yes"), Some(target), Some(&format!(r#"{{"cache-end":{}}}"#, target + 0.5)));
        let second = Answers { open: Some(600..700), hole: Some(ParkedHole { at: 600, gap: 600..700, jump: MARK + 1 }), ..Answers::default() };
        let done = skipper.step(&moment_at(1, waiting.clone(), start + Duration::from_secs(1)), &second);
        assert!(matches!(done, Step::Skipped { skipped } if skipped == target - 39.0), "the first skip is done: {done:?}");
        // An offer of its own: the click was for the first gap.
        let now = moment_at(1, waiting, start + Duration::from_secs(2));
        let next = skipper.step(&now, &second);
        let Step::Offer { id } = next else { panic!("the second gap's report takes over: {next:?}") };
        skipper.click(id);
        let next = skipper.step(&now, &second);
        assert!(matches!(next, Step::Land { ref landing, .. } if landing.gap == (600..700)), "{next:?}");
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
        // The stall point (39.75 s, byte 400), then each stuck landing.
        let mut last = (39.0 + HELD, 400);
        for n in 1..MAX_LANDINGS {
            at += Duration::from_secs(60);
            // Parked 10 bytes further into the gap each time.
            let parked_at = 400 + 10 * n as u64;
            match skipper.step(&long(seeking_to(previous), at), &parked(parked_at, 400..500)) {
                Step::Land { target, landing } => {
                    let secant = (parked_at - last.1) as f64 / (previous - last.0);
                    last = (previous, parked_at);
                    rate = f64::max(rate, secant);
                    let aimed = previous + (500 - parked_at) as f64 / rate + LANDING_MARGIN_SECS;
                    assert!((target - aimed).abs() < 1e-9, "landing {n}: {target} from the last landing, by the rate measured ({aimed})");
                    assert!(target >= previous + LANDING_MARGIN_SECS, "moves on");
                    previous = target;
                    skipper.landed(landing, at, MARK);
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
    fn over_the_http_route_or_with_cached_ranges_a_hole_is_never_offered() {
        // Review round 5: offers are made only on the byte plane with no
        // seekable cache. Stuck at the gap, the hole still open: over HTTP
        // the report is dropped, no offer.
        let mut skipper = Skipper::default();
        skipper.report(event(500));
        let http = Moment { byte_plane: false, ..moment(1, stuck_at(39.0)) };
        assert!(matches!(step(&mut skipper, &http, Some(400..500)), Step::Drop(_)));
        assert!(!skipper.waiting(), "nothing waits on the HTTP route");
        // The byte plane with a cached range listed (the shell's cache
        // settings changed): the same.
        skipper.report(event(500));
        let ranges = Moment { seekable_ranges: 1, ..moment(1, stuck_at(39.0)) };
        assert!(matches!(step(&mut skipper, &ranges, Some(400..500)), Step::Drop(_)));
        // The byte plane as the shell sets it up: the offer.
        skipper.report(event(500));
        assert!(matches!(step(&mut skipper, &moment(1, stuck_at(39.0)), Some(400..500)), Step::Offer { .. }));
    }

    #[test]
    fn a_seek_of_the_viewers_ends_the_landing_wherever_it_goes() {
        // Review round 5, N5: the viewer's seek past the landing (one mpv
        // answers at once) reads exactly like playback running past it; it
        // must end the landing with no notice.
        let start = t0();
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        let after_a_seek = Moment { viewer_seeks: 1, ..moment_at(1, resumed_at(target + 30.0), start + Duration::from_secs(1)) };
        let step = skipper.step(&after_a_seek, &Answers::default());
        assert!(matches!(step, Step::Drop(_)), "the viewer's seek is not a skip: {step:?}");
        assert!(!skipper.waiting());
        // The viewer's seeks before the landing count for nothing.
        let mut skipper = Skipper::default();
        skipper.report(event(500));
        let seeked_before = |stall: Stall, at: Instant| Moment { viewer_seeks: 3, ..moment_at(1, stall, at) };
        let Step::Land { target, landing } = offered_and_clicked(&mut skipper, &seeked_before(stuck_at(39.0), start), &open(Some(400..500))) else { panic!() };
        skipper.landed(landing, start, MARK);
        let past = skipper.step(&seeked_before(resumed_at(target + LANDED_SLACK_SECS), start + Duration::from_secs(1)), &Answers::default());
        assert!(matches!(past, Step::Skipped { .. }), "{past:?}");
    }

    #[test]
    fn a_landing_the_viewer_leaves_is_dropped_without_a_notice() {
        let start = t0();
        let later = start + Duration::from_secs(1);
        let seeked = |stall: Stall| Moment { viewer_seeks: 1, ..moment_at(1, stall, later) };
        // A seek of the viewer's own, elsewhere.
        let mut skipper = Skipper::default();
        landed(&mut skipper, start);
        assert!(matches!(step(&mut skipper, &seeked(seeking_to(10.0)), None), Step::Drop(_)));
        assert!(!skipper.waiting());
        // Playing before the landing (the viewer seeked back).
        let mut skipper = Skipper::default();
        landed(&mut skipper, start);
        assert!(matches!(step(&mut skipper, &seeked(resumed_at(20.0)), None), Step::Drop(_)));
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
        let stuck = offered_and_clicked(&mut skipper, &moment_at(1, stuck_at(59.0), start + Duration::from_secs(20)), &open(Some(600..700)));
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
        // Review round 4, B5: once the skipper gives up, the gap's next
        // report (its read parks there again) must not start the landings
        // over, in this load.
        let start = t0();
        let mut skipper = Skipper::default();
        landed(&mut skipper, start);
        let long = |stall: Stall, at: Instant| Moment { duration: Some(1000.0), ..moment_at(1, stall, at) };
        let mut at = start;
        let gave_up = loop {
            at += Duration::from_secs(60);
            let target = skipper.landing.as_ref().expect("a landing in flight").target;
            match skipper.step(&long(seeking_to(target), at), &parked(450, 400..500)) {
                Step::Land { landing, .. } => skipper.landed(landing, at, MARK),
                other => break other,
            }
        };
        assert!(matches!(gave_up, Step::GiveUp { back_to, .. } if back_to == 39.0), "{gave_up:?}");
        skipper.report(event(500));
        let again = skipper.step(&long(stuck_at(39.0), at + Duration::from_secs(60)), &open(Some(400..500)));
        assert!(matches!(again, Step::Drop(_)), "the given-up gap was offered again: {again:?}");
        // The next load offers it again (its first look sees the load change).
        skipper.report(event(500));
        let next_load = Moment { load: 2, ..long(stuck_at(39.0), at + Duration::from_secs(60)) };
        assert!(matches!(skipper.step(&next_load, &open(Some(400..500))), Step::Wait(_)));
        let offered = skipper.step(&next_load, &open(Some(400..500)));
        assert!(matches!(offered, Step::Offer { .. }), "{offered:?}");
    }

    /// A simulated file for the landing tests: a keyframe every `key`
    /// seconds, and its parts in order, each (seconds, bytes a second).
    struct SimFile {
        key: f64,
        parts: Vec<(f64, f64)>,
    }

    impl SimFile {
        fn duration(&self) -> f64 {
            self.parts.iter().map(|(secs, _)| secs).sum()
        }

        fn byte(&self, t: f64) -> u64 {
            let mut start = 0.0;
            let mut bytes = 0.0;
            for &(secs, rate) in &self.parts {
                bytes += (t - start).clamp(0.0, secs) * rate;
                start += secs;
            }
            bytes.round() as u64
        }

        /// Bytes a second at `t`.
        fn rate_at(&self, t: f64) -> f64 {
            let mut end = 0.0;
            for &(secs, rate) in &self.parts {
                end += secs;
                if t < end {
                    return rate;
                }
            }
            panic!("{t} s is past the file's end");
        }

        fn len(&self) -> u64 {
            self.byte(self.duration())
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

    /// 8 Mb/s and 0.5 Mb/s, bytes a second: the two parts of the simulated
    /// files (vbr.mkv's own).
    const DENSE: f64 = 1_000_000.0;
    const SPARSE: f64 = 62_500.0;

    /// Drive the skipper over `gap` of `file` from a stall at `stall`, as mpv
    /// and the engine answer: a landing whose keyframe's bytes start in the
    /// gap stays in its seek with its read parked there, judged a hole; any
    /// other plays, its read having started at its keyframe. The landings,
    /// and the landing playback resumed at (or the step that ended it
    /// otherwise).
    fn stepped_over(file: &SimFile, gap: Range<u64>, stall: f64) -> (Vec<f64>, Result<f64, Step>) {
        let event = HoleEvent { reader: 1, info_hash: IH.into(), file_idx: 0, at: gap.start, gap_start: gap.start, gap_end: gap.end, file_len: file.len(), live_peers: 1 };
        let moment = |playing_at: f64, stall: Stall, at: Instant| Moment { duration: Some(file.duration()), bitrate: Some(file.rate_at(playing_at) * 8.0), ..moment_at(1, stall, at) };
        let mut playing_at = stall;
        let mut skipper = Skipper::default();
        skipper.report(event);
        let mut now = t0();
        let mut landings = Vec::new();
        let mut answers = open(Some(gap.clone()));
        let state = format!(r#"{{"cache-end":{}}}"#, stall + HELD);
        let mut stall_state = Stall::read(Some("no"), Some("no"), Some("yes"), Some(stall), Some(&state));
        for _ in 0..40 {
            match skipper.step(&moment(playing_at, stall_state.clone(), now), &answers) {
                Step::Land { target, landing } => {
                    landings.push(target);
                    skipper.landed(landing, now, MARK);
                    let key = file.keyframe_at_or_before(target);
                    playing_at = target;
                    if file.byte(key) >= gap.end {
                        answers = Answers { reads_from: file.byte(key), ..Answers::default() };
                        stall_state = resumed_at(target + LANDED_SLACK_SECS);
                    } else {
                        answers = parked(file.byte(key).max(gap.start), gap.clone());
                        stall_state = seeking_to(target);
                    }
                }
                Step::Skipped { .. } => {
                    let landed = *landings.last().expect("a skip has a landing");
                    return (landings, Ok(landed));
                }
                Step::Offer { id } => skipper.click(id),
                Step::Wait(_) => {}
                other => return (landings, Err(other)),
            }
            now += Duration::from_secs(60);
        }
        (landings, Err(Step::Wait("still waiting after 40 looks".into())))
    }

    #[test]
    fn a_landing_past_a_gap_denser_than_the_rate_is_stepped_back() {
        // Review round 6, F2: playback stalls in a sparse part, the gap is
        // the first 4 s of a dense one. Converted at the file's average its
        // bytes stand for far more time than they hold, and the landing
        // skips watchable video. What follows the gap is dense as well, or
        // sparse again (its bytes past the gap are few, its seconds many).
        for (name, after, bound) in [
            ("dense after", DENSE, LANDING_MARGIN_SECS + 2.0),
            ("sparse after", SPARSE, 2.0 * LANDING_MARGIN_SECS + 2.0),
        ] {
            let file = SimFile { key: 2.0, parts: vec![(25.0, SPARSE), (4.5, DENSE), (15.5, after), (15.0, SPARSE), (20.0, DENSE)] };
            let gap = file.byte(25.0)..file.byte(29.0);
            let first_after = file.first_keyframe_from(gap.end);
            assert_eq!(first_after, 30.0);
            let (landings, resumed) = stepped_over(&file, gap, 25.0 - HELD);
            eprintln!("[r6 f2] {name}: landings {landings:?}, resumed at {resumed:?}");
            let past = resumed.expect("playback resumes past the gap") - first_after;
            assert!((0.0..=bound).contains(&past), "{name}: {past:.2}s of watchable video skipped past the gap (bound {bound}s), landings {landings:?}");
        }
    }

    #[test]
    fn a_landing_that_does_not_move_the_read_is_given_up_on() {
        // Review round 6, F1: a player that seeks by reading on (an MKV
        // without its index) parks at the gap's start whatever the target.
        // Stepping on would only move the target: with a peer bringing the
        // gap later, playback resumes there, seconds of video skipped.
        let start = t0();
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        let step = skipper.step(&moment_at(1, seeking_to(target), start + Duration::from_secs(60)), &parked(400, 400..500));
        assert!(matches!(step, Step::GiveUp { back_to, .. } if back_to == 39.0), "the read is where it stalled: {step:?}");
        // The same once a step moved it: the next park must be further on.
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        let Step::Land { target, landing } = skipper.step(&moment_at(1, seeking_to(target), start + Duration::from_secs(60)), &parked(450, 400..500)) else { panic!() };
        skipper.landed(landing, start + Duration::from_secs(60), MARK);
        let step = skipper.step(&moment_at(1, seeking_to(target), start + Duration::from_secs(120)), &parked(450, 400..500));
        assert!(matches!(step, Step::GiveUp { back_to, .. } if back_to == 39.0), "no further than the last landing's: {step:?}");
    }

    #[test]
    fn a_park_out_of_the_landings_reach_is_given_up_on() {
        // Review round 6, F1: the landing's first read is of the index (MKV
        // Cues, at the end of the file), and it is missing too: no next gap
        // to step past. The landing (10 bytes/s, 2 s of margin) reaches byte
        // 520 at most.
        let start = t0();
        let later = start + Duration::from_secs(60);
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        let step = skipper.step(&moment_at(1, seeking_to(target), later), &parked(950, 950..990));
        assert!(matches!(step, Step::GiveUp { back_to, .. } if back_to == 39.0), "the index's gap is not the next one: {step:?}");
        // A park before the landing's gap: not a wait for good either.
        let mut skipper = Skipper::default();
        let target = landed(&mut skipper, start);
        let step = skipper.step(&moment_at(1, seeking_to(target), later), &parked(100, 100..150));
        assert!(matches!(step, Step::GiveUp { back_to, .. } if back_to == 39.0), "a wait nothing ends: {step:?}");
    }

    #[test]
    fn nothing_is_offered_on_the_look_that_first_sees_a_seek_of_the_viewers() {
        // Review round 6, F3: what mpv reports right after the viewer's seek
        // may still be the stall from before it.
        let mut skipper = Skipper::default();
        skipper.report(event(500));
        let ahead = playing(Some("no"), Some(20.0), Some(r#"{"cache-end":38.0}"#));
        assert!(matches!(step(&mut skipper, &moment(1, ahead), Some(400..500)), Step::Wait(_)));
        let seeked = Moment { viewer_seeks: 1, ..moment(1, stuck_at(39.0)) };
        let first = step(&mut skipper, &seeked, Some(400..500));
        assert!(matches!(first, Step::Wait(_)), "{first:?}");
        let second = step(&mut skipper, &seeked, Some(400..500));
        assert!(matches!(second, Step::Offer { .. }), "still stuck a look later: {second:?}");
    }

    #[test]
    fn steps_past_a_gap_converge_from_the_short_side() {
        // Review round 4, B2. 8 Mb/s, then 0.5 Mb/s from 100 s; a keyframe
        // every 2 s. The gap runs from 99 s to 115.5 s, so the first keyframe
        // after it is 116 s. The first landing, at the dense bitrate, falls
        // short; the steps after it must not land long: playback resumes no
        // further past 116 s than the margin plus one keyframe interval.
        let file = SimFile { key: 2.0, parts: vec![(100.0, DENSE), (500.0, SPARSE)] };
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
        // gives up and puts playback back where it stalled: a long sparse
        // gap (its steps are about the margin each), and a landing that did
        // not move the read past the last one's park (keyframes further
        // apart than a step: review round 6, F1). A stall, never a long
        // skip.
        let mut worst = (0.0f64, String::new());
        let mut gave_up = Vec::new();
        for key in [1.0, 2.0, 4.0, 10.0] {
            for start in [60.0, 99.0, 103.0] {
                for len in [2.0, 5.0, 10.0, 16.5, 30.0] {
                    let file = SimFile { key, parts: vec![(100.0, DENSE), (500.0, SPARSE)] };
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
                            gave_up.push(format!("{case} ({} landings)", landings.len()));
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
