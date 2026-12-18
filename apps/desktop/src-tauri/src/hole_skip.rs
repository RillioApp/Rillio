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
//!    and the demuxer thread runs the seek.
//! 2. SKIP THE HOLE. The engine reports a hole under the player's read
//!    ([`HoleEvent`]); the read may be parked far ahead of the playhead
//!    (mpv reads ahead; on HTTP minutes of it). The [`Skipper`] keeps the
//!    report and moves the player past the gap only once playback is
//!    actually stuck there ([`Stall`]) and the engine still calls it a hole;
//!    the player then shows "Skipped 0:04, no peer has this part"
//!    (`rillio-hole-skipped`). When unsure, it does not skip: a false skip
//!    is worse than a stall, and the viewer's own seek always works.
//!
//! What a released read hands mpv (a read error over `rillio://`, for any
//! reread of the released offset within the release window; one read's worth
//! of zeros over HTTP), and why the release follows the seek: see
//! `stream_cb::PlayerSource`, `rillio_streaming_server::stream` and the
//! measurements behind them.

use std::ops::Range;

use rillio_streaming_server::holes::HoleEvent;
use rillio_streaming_server::Engine;
use serde_json::Value;

use crate::mpv::Mpv;

/// How far past the estimated end of the gap (see [`plan`]) the first
/// landing aims.
/// mpv's seek starts decoding at the keyframe at or before the target; a
/// typical streaming encode puts one every 2 s (x264's default keyint is
/// 250 frames, about 10 s, but scene cuts add many). Two seconds clears the
/// common case; a landing that still falls in the gap is moved further
/// ([`LANDING_STEP_SECS`]).
pub(crate) const LANDING_MARGIN_SECS: f64 = 2.0;

/// The first step further when a landing fell in the same gap again; it
/// doubles each time. The gap's length in time is estimated at the file's
/// average bitrate, exact only for a constant-bitrate file; this is what
/// corrects a landing that fell short. Known limit (measured 2026-12-18 on
/// the end-to-end test, a seek whose keyframe lies in the gap): mpv then
/// stays in its seek (`seeking` yes, `paused-for-cache` no, `time-pos` the
/// target, past `cache-end`), which [`Stall::stalled_at_gap`] does not count
/// as a stall, so no further landing is made and playback waits there; the
/// viewer's own seek still works.
pub(crate) const LANDING_STEP_SECS: f64 = 4.0;

/// Landings tried for one gap before the skipper gives up on it (with the
/// doubling above, 4 + 8 + 16 + 32 + 64 s past the first try). Past that
/// the estimate is far off and skipping blindly through more of the video
/// is worse than waiting: playback stays where it is, and the viewer's own
/// seek still works.
pub(crate) const MAX_LANDINGS: u32 = 6;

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

/// How often the skipper looks at the player while a report waits for the
/// playhead to reach the gap: a stall is seen within this long. A quarter
/// second is under the human sense of "it froze", and reading four mpv
/// properties that often costs nothing.
pub(crate) const SKIP_POLL: std::time::Duration = std::time::Duration::from_millis(250);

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

/// Whether `target` (seconds) is inside what mpv's demuxer already holds
/// (`demuxer-cache-state` `seekable-ranges`). Such a seek is answered from
/// memory with no stream seek, so a release would let the demuxer thread
/// read stand-in bytes into its cache: it is not released.
pub(crate) fn cached(cache_state: Option<&str>, target: f64) -> bool {
    let Some(state) = cache_state.and_then(|s| serde_json::from_str::<Value>(s).ok()) else {
        return false;
    };
    state
        .get("seekable-ranges")
        .and_then(Value::as_array)
        .is_some_and(|ranges| {
            ranges.iter().any(|r| {
                let (Some(start), Some(end)) = (r.get("start").and_then(Value::as_f64), r.get("end").and_then(Value::as_f64)) else {
                    return false;
                };
                start <= target && target <= end
            })
        })
}

/// Seek the player to `target` seconds; unless mpv answers it from its
/// demuxer cache, release the read of the playing torrent that is parked
/// now, so a read parked on a missing piece does not hold the seek (a read
/// the reader jumped to, such as MKV's index read, only once it has been
/// parked `rillio_streaming_server::holes::JUMP_GRACE`). Returns how many
/// parked reads were released at once.
pub(crate) fn seek_releasing(mpv: &Mpv, engine: Option<&Engine>, target: f64) -> Result<usize, String> {
    let from_cache = cached(mpv.get_property_string("demuxer-cache-state").as_deref(), target);
    let torrent = mpv.get_property_string("path").as_deref().and_then(stream_info_hash);
    mpv.set_property("time-pos", &format!("{target:.3}"))?;
    // AFTER the seek is queued: released before it, the stand-in is read
    // and the read parks again before the seek is there to run (measured,
    // stream_cb::PlayerSource).
    match (from_cache, torrent, engine) {
        (false, Some(ih), Some(engine)) => {
            let released = engine.release_player_reads(&ih);
            tracing::debug!("holes: seek to {target:.3}s released {released} parked player reads of {ih}");
            Ok(released)
        }
        _ => Ok(0),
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
        let cache_end = cache_state
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| v.get("cache-end").and_then(Value::as_f64));
        Self { user_paused: flag(pause), seeking: flag(seeking), paused_for_cache: flag(paused_for_cache), position, cache_end }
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

/// What the skipper remembers of the gap it last landed past.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Landing {
    /// The player's load it happened in (a new `loadfile` forgets it).
    load: u64,
    info_hash: String,
    file_idx: usize,
    /// The gap, file bytes.
    gap: Range<u64>,
    /// The playback position when the read first stalled on it.
    stalled_at: f64,
    target: f64,
    landings: u32,
}

/// What to do about a hole event, once playback is stuck at it.
#[derive(Debug, PartialEq)]
pub(crate) enum Plan {
    /// Seek to `target`; the viewer has skipped `skipped` seconds since the
    /// stall.
    Seek { target: f64, skipped: f64, landing: Landing },
    /// Do not skip; the reason is logged.
    Stay(String),
}

/// Where to land for `event` (its gap as the engine has it now), given the
/// playing file's duration, the position playback is stuck at, the time the
/// data the demuxer holds ends at (`held_until`, mpv's `cache-end`), the
/// player's load, and the last landing (if any).
///
/// The first landing is anchored on the stall: the data the demuxer holds
/// ends where the read is parked (`event.at`), so it lands the rest of the
/// gap past `held_until`, mapped to time by the file's average bitrate
/// (`(gap_end - at) / file_len * duration`), plus [`LANDING_MARGIN_SECS`].
/// Only the gap's own bytes go through the average, so a file whose bitrate
/// varies cannot turn a short gap into a long skip (mapping the gap's end
/// from the start of the file did: review round 2, 39 s for a 3 s gap).
/// The anchor is `held_until`, not the playhead: the playhead stops short
/// of it by what the demuxer still holds ([`STALL_AT_GAP_SECS`] at most), and
/// measured on the end-to-end test, a landing anchored on the playhead
/// (29.58 s + 4 s) found its keyframe (32.0 s) inside the gap (to 32.3 s).
/// Where the gap's bitrate is under the average the landing falls short,
/// inside the gap, and the next landing moves further. It is the same gap
/// again only when, in the same load and file, the read
/// is parked inside the remembered gap and playback is at or past where it
/// first stalled on it (the landing fell inside it); then it moves strictly
/// further, [`LANDING_STEP_SECS`] doubled per try, so it can never loop on
/// one spot. Anything else (another gap, or this one rewatched after a seek
/// back) starts over.
pub(crate) fn plan(event: &HoleEvent, duration: f64, position: f64, held_until: f64, load: u64, last: Option<&Landing>) -> Plan {
    if !(duration.is_finite() && duration > 0.0) || event.file_len == 0 {
        return Plan::Stay("the playing file has no duration".into());
    }
    let rest_of_gap = event.gap_end.saturating_sub(event.at) as f64 / event.file_len as f64 * duration;
    let estimate = held_until.max(position) + rest_of_gap + LANDING_MARGIN_SECS;
    let again = last.filter(|l| {
        l.load == load
            && l.info_hash == event.info_hash
            && l.file_idx == event.file_idx
            && l.gap.contains(&event.at)
            && position >= l.stalled_at
    });
    let (target, landing) = match again {
        Some(l) if l.landings >= MAX_LANDINGS => {
            return Plan::Stay(format!("{} landings past this gap fell inside it; staying", l.landings));
        }
        Some(l) => {
            // landings is 1..MAX_LANDINGS here: steps 4, 8, 16, ... s.
            let step = LANDING_STEP_SECS * 2f64.powi(l.landings as i32 - 1);
            let target = estimate.max(l.target + step);
            (target, Landing { target, landings: l.landings + 1, ..l.clone() })
        }
        None => {
            let target = estimate.max(position + LANDING_STEP_SECS);
            let landing = Landing {
                load,
                info_hash: event.info_hash.clone(),
                file_idx: event.file_idx,
                gap: event.gap_start..event.gap_end,
                stalled_at: position,
                target,
                landings: 1,
            };
            (target, landing)
        }
    };
    if target > duration - END_GUARD_SECS {
        return Plan::Stay(format!("the gap runs to {target:.1}s of {duration:.1}s, nothing left to land on"));
    }
    Plan::Seek { target, skipped: target - landing.stalled_at, landing }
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
}

/// What the skipper decided on one look.
#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    /// Nothing waits.
    Idle,
    /// The report waits: playback is not stuck at the gap (yet).
    Wait(String),
    /// The report is dropped.
    Drop(String),
    /// Seek past the gap; call [`Skipper::landed`] once the seek is made.
    Skip { target: f64, skipped: f64, landing: Landing },
}

/// The hole skipper's memory: the latest report waiting for the playhead,
/// and the last landing.
#[derive(Debug, Default)]
pub(crate) struct Skipper {
    pending: Option<HoleEvent>,
    last: Option<Landing>,
}

impl Skipper {
    /// A new report replaces any older one: it is the newest park.
    pub(crate) fn report(&mut self, event: HoleEvent) {
        self.pending = Some(event);
    }

    pub(crate) fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn pending(&self) -> Option<&HoleEvent> {
        self.pending.as_ref()
    }

    /// Drop the waiting report (there is no player to move).
    pub(crate) fn forget(&mut self, why: &str) {
        if let Some(event) = self.pending.take() {
            tracing::info!("holes: {}#{}: not skipping: {why}", event.info_hash, event.file_idx);
        }
    }

    /// One look. `open` is the engine's answer, now, for the pending
    /// report's read (`Engine::open_hole`): the gap while the read is still
    /// parked where it was reported and the verdict is still a hole.
    pub(crate) fn step(&mut self, now: &Moment, open: Option<Range<u64>>) -> Step {
        if self.last.as_ref().is_some_and(|l| l.load != now.load) {
            self.last = None;
        }
        let Some(event) = self.pending.as_ref() else {
            return Step::Idle;
        };
        if now.torrent.as_deref() != Some(event.info_hash.as_str()) {
            self.pending = None;
            return Step::Drop("the player no longer plays that torrent".into());
        }
        let Some(gap) = open else {
            self.pending = None;
            return Step::Drop("the read moved on, got its piece, or a peer has it now".into());
        };
        if let Err(reason) = now.stall.stalled_at_gap() {
            return Step::Wait(reason);
        }
        let (Some(duration), Some(position), Some(held_until)) = (now.duration, now.stall.position(), now.stall.held_until()) else {
            return Step::Wait("the player reports no duration, position or cache end".into());
        };
        let event = HoleEvent { gap_start: gap.start, gap_end: gap.end, ..event.clone() };
        self.pending = None;
        match plan(&event, duration, position, held_until, now.load, self.last.as_ref()) {
            Plan::Seek { target, skipped, landing } => Step::Skip { target, skipped, landing },
            Plan::Stay(reason) => Step::Drop(reason),
        }
    }

    /// The seek of a [`Step::Skip`] was made.
    pub(crate) fn landed(&mut self, landing: Landing) {
        self.last = Some(landing);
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

    fn moment(load: u64, stall: Stall) -> Moment {
        Moment { load, torrent: Some(IH.into()), duration: Some(100.0), stall }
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
        match plan(&event(500), 100.0, 39.0, 39.0 + HELD, 1, None) {
            Plan::Seek { target, skipped, .. } => {
                assert_eq!(target, 39.0 + HELD + 10.0 + LANDING_MARGIN_SECS);
                assert_eq!(skipped, target - 39.0);
            }
            other => panic!("{other:?}"),
        }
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
        match plan(&event(500), 100.0, stall, stall + HELD, 1, None) {
            Plan::Seek { skipped, .. } => assert!(
                skipped <= bound + 1e-9,
                "skipped {skipped:.1}s for a gap of {gap_at_average_bitrate:.1}s at the average bitrate (bound {bound:.2}s)"
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_landing_inside_the_same_gap_moves_strictly_further_and_gives_up_at_last() {
        let Plan::Seek { landing, target: first, .. } = plan(&event(500), 1000.0, 400.0, 400.0 + HELD, 1, None) else { panic!() };
        let mut last = landing;
        let mut previous = first;
        for _ in 1..MAX_LANDINGS {
            // The landing fell inside the gap: the read parks further in it,
            // playback stuck at or after the first stall.
            match plan(&event_at(450, 500), 1000.0, 401.0, 401.0 + HELD, 1, Some(&last)) {
                Plan::Seek { target, skipped, landing } => {
                    assert!(target > previous, "{target} must be past {previous}");
                    assert_eq!(skipped, target - 400.0, "counted from the first stall");
                    previous = target;
                    last = landing;
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(matches!(plan(&event_at(450, 500), 1000.0, 401.0, 401.0 + HELD, 1, Some(&last)), Plan::Stay(_)), "never loops forever");
    }

    #[test]
    fn an_earlier_gap_a_rewatch_or_a_new_load_starts_over() {
        // Landed past gap B (600..700).
        let Plan::Seek { landing: past_b, .. } = plan(&event_at(600, 700), 1000.0, 600.0, 600.0 + HELD, 1, None) else { panic!() };
        // The viewer seeks back before gap A (400..500): A is a new gap.
        match plan(&event(500), 1000.0, 390.0, 390.0 + HELD, 1, Some(&past_b)) {
            Plan::Seek { target, landing, .. } => {
                assert_eq!(target, 390.0 + HELD + 100.0 + LANDING_MARGIN_SECS, "A from its own estimate, not from B's landing");
                assert_eq!(landing.landings, 1);
            }
            other => panic!("{other:?}"),
        }
        // B rewatched after a seek back to before where it first stalled.
        match plan(&event_at(600, 700), 1000.0, 550.0, 550.0 + HELD, 1, Some(&past_b)) {
            Plan::Seek { landing, .. } => assert_eq!(landing.landings, 1, "a rewatch is a first landing"),
            other => panic!("{other:?}"),
        }
        // The same gap in a new load (the episode replayed).
        match plan(&event_at(650, 700), 1000.0, 600.0, 600.0 + HELD, 2, Some(&past_b)) {
            Plan::Seek { landing, .. } => assert_eq!(landing.landings, 1, "a new load forgets the last landing"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn never_skips_backwards_or_off_the_end() {
        // A gap shorter than the least step: the least step.
        let Plan::Seek { target, .. } = plan(&event(401), 100.0, 30.0, 30.0 + HELD, 1, None) else { panic!() };
        assert_eq!(target, 30.0 + LANDING_STEP_SECS);
        // A gap that, as reported, ends before the read (cannot happen; no
        // negative skip if it did).
        let Plan::Seek { target, .. } = plan(&event(100), 100.0, 30.0, 30.0 + HELD, 1, None) else { panic!() };
        assert_eq!(target, 30.0 + LANDING_STEP_SECS);
        assert!(matches!(plan(&event_at(400, 990), 100.0, 40.0, 40.0 + HELD, 1, None), Plan::Stay(_)), "nothing left to land on");
    }

    #[test]
    fn a_report_waits_for_the_stall_and_is_dropped_once_stale() {
        let mut skipper = Skipper::default();
        assert_eq!(skipper.step(&moment(1, stuck_at(39.0)), None), Step::Idle);
        skipper.report(event(500));
        // The read is parked ahead; playback still plays.
        let ahead = playing(Some("no"), Some(20.0), Some(r#"{"cache-end":38.0}"#));
        assert!(matches!(skipper.step(&moment(1, ahead), Some(400..500)), Step::Wait(_)));
        // The viewer paused at the gap.
        let paused = Stall::read(Some("yes"), Some("no"), Some("yes"), Some(39.0), Some(r#"{"cache-end":39.75}"#));
        assert!(matches!(skipper.step(&moment(1, paused), Some(400..500)), Step::Wait(_)));
        assert!(skipper.waiting(), "kept while it waits");
        // Stuck at the gap: the gap as the engine has it NOW is used.
        match skipper.step(&moment(1, stuck_at(39.0)), Some(400..600)) {
            Step::Skip { target, landing, .. } => {
                // 200 bytes past the parked read: 20 s past the data held.
                assert_eq!(target, 39.0 + HELD + 20.0 + LANDING_MARGIN_SECS);
                skipper.landed(landing);
            }
            other => panic!("{other:?}"),
        }
        assert!(!skipper.waiting());

        // Stale reports are dropped: the read moved on or a peer has it ...
        skipper.report(event(500));
        assert!(matches!(skipper.step(&moment(1, stuck_at(39.0)), None), Step::Drop(_)));
        // ... or the player plays something else.
        skipper.report(event(500));
        let elsewhere = Moment { torrent: None, ..moment(1, stuck_at(39.0)) };
        assert!(matches!(skipper.step(&elsewhere, Some(400..500)), Step::Drop(_)));
    }

    #[test]
    fn a_new_load_forgets_the_last_landing() {
        let mut skipper = Skipper::default();
        skipper.report(event(500));
        let Step::Skip { landing, .. } = skipper.step(&moment(1, stuck_at(39.0)), Some(400..500)) else { panic!() };
        skipper.landed(landing);
        // The episode is loaded again and stalls inside the same gap.
        skipper.report(event_at(450, 500));
        match skipper.step(&moment(2, stuck_at(40.0)), Some(450..500)) {
            Step::Skip { landing, .. } => assert_eq!(landing.landings, 1),
            other => panic!("{other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // END TO END: a real engine, a loopback swarm missing one piece, the
    // production libmpv playing over rillio://, and this module's seek and
    // skipper.
    // -----------------------------------------------------------------------

    mod e2e {
        use super::super::*;
        use std::net::{Ipv4Addr, SocketAddr};
        use std::path::{Path, PathBuf};
        use std::time::{Duration, Instant};

        use librqbit::{AddTorrent, AddTorrentOptions};
        use librqbit_sha1_wrapper::{ISha1, Sha1};
        use rillio_streaming_server::engine::{write_torrent_settings, EngineEnv, Pick};
        use rillio_streaming_server::holes::Role;
        use rillio_streaming_server::types::TorrentSettings;

        /// 256 KiB pieces: the 8 MiB test file has 32, a common streaming size.
        const PIECE: usize = 256 * 1024;
        /// Failure bound only: how long a broken build may hang.
        const HANG: Duration = Duration::from_secs(90);
        /// "Promptly": a seek while parked must be playing at its target within it.
        const PROMPT: Duration = Duration::from_secs(1);
        /// "Playing" at a spot: the clock past it by this much.
        const PLAYING_PROOF: f64 = 0.25;
        /// How long the skipper is watched to hold a report while the viewer
        /// has paused at the gap (a few of its polls).
        const HOLD_PROOF: Duration = Duration::from_secs(2);

        fn make_torrent(name: &str, data: &[u8]) -> Vec<u8> {
            let mut info = Vec::new();
            info.extend_from_slice(format!("d6:lengthi{}e", data.len()).as_bytes());
            info.extend_from_slice(format!("4:name{}:{name}", name.len()).as_bytes());
            info.extend_from_slice(format!("12:piece lengthi{PIECE}e").as_bytes());
            info.extend_from_slice(format!("6:pieces{}:", data.len().div_ceil(PIECE) * 20).as_bytes());
            for chunk in data.chunks(PIECE) {
                let mut h = Sha1::new();
                h.update(chunk);
                info.extend_from_slice(&h.finish());
            }
            info.extend_from_slice(b"e");
            let mut t = b"d4:info".to_vec();
            t.extend_from_slice(&info);
            t.extend_from_slice(b"e");
            t
        }

        fn fresh_dir(tag: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!("rillio-hole-e2e-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        fn num(mpv: &Mpv, name: &str) -> Option<f64> {
            mpv.get_property_string(name)?.parse().ok()
        }

        fn until(what: &str, timeout: Duration, mut ok: impl FnMut() -> bool) -> Duration {
            let started = Instant::now();
            while !ok() {
                assert!(started.elapsed() < timeout, "{what}: not within {timeout:?}");
                std::thread::sleep(Duration::from_millis(10));
            }
            started.elapsed()
        }

        /// Wait until playback is stuck: the clock still for a second.
        fn stalled(mpv: &Mpv) -> f64 {
            let mut last = (f64::NAN, Instant::now());
            until("playback stalls on the missing piece", HANG, || {
                let t = num(mpv, "time-pos").unwrap_or(f64::NAN);
                if (t - last.0).abs() > 0.01 || last.0.is_nan() {
                    last = (t, Instant::now());
                }
                last.1.elapsed() > Duration::from_secs(1)
            });
            last.0
        }

        /// The announce interval the search tracker asks for: longer than the
        /// test runs, so it hears one announce.
        const TRACKER_INTERVAL_SECS: u32 = 1800;

        /// A loopback UDP tracker (BEP 15) that knows no peers. A local-only
        /// engine has no DHT, so the torrent gets one as its own (a torrent
        /// with no peer source has nothing to search with) and A's search
        /// another to announce to (a search with nothing new to search with
        /// never runs, and a hole is judged only after a round of its own).
        fn silent_tracker(rt: &tokio::runtime::Runtime) -> String {
            rt.block_on(async {
                let sock = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
                let url = format!("udp://127.0.0.1:{}/announce", sock.local_addr().unwrap().port());
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    while let Ok((n, from)) = sock.recv_from(&mut buf).await {
                        if n < 16 {
                            continue;
                        }
                        let action = u32::from_be_bytes(buf[8..12].try_into().unwrap());
                        let mut reply = action.to_be_bytes().to_vec();
                        reply.extend_from_slice(&buf[12..16]);
                        match (action, n) {
                            (0, _) => reply.extend_from_slice(&0x5EED_u64.to_be_bytes()),
                            (1, 98..) => {
                                reply.extend_from_slice(&TRACKER_INTERVAL_SECS.to_be_bytes());
                                reply.extend_from_slice(&[0; 8]); // leechers, seeders; no peers follow
                            }
                            _ => continue,
                        }
                        let _ = sock.send_to(&reply, from).await;
                    }
                });
                url
            })
        }

        fn moment(mpv: &Mpv, load: u64) -> Moment {
            Moment {
                load,
                torrent: mpv.get_property_string("path").as_deref().and_then(stream_info_hash),
                duration: num(mpv, "duration"),
                stall: Stall::from_player(mpv),
            }
        }

        #[test]
        #[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA (hole.mkv)"]
        fn a_seek_while_parked_plays_at_once_and_the_hole_is_skipped_only_when_stuck_at_it() {
            let _ = tracing_subscriber::fmt()
                .with_env_filter("rillio_streaming_server::holes=debug,rillio_desktop_lib::hole_skip=debug")
                .with_writer(std::io::stderr)
                .try_init();
            let dll = PathBuf::from(std::env::var("RILLIO_LIBMPV").expect("RILLIO_LIBMPV"));
            let media = Path::new(&std::env::var("RILLIO_HOLE_MEDIA").expect("RILLIO_HOLE_MEDIA")).join("hole.mkv");
            let data = std::fs::read(&media).unwrap();
            let pieces = data.len().div_ceil(PIECE);
            let missing = pieces / 2;
            let name = "hole.mkv";
            let torrent = make_torrent(name, &data);

            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
            let (a_dir, b_dir) = (fresh_dir("a"), fresh_dir("b"));

            // A, the engine under test; incoming on so the seeder can dial it.
            write_torrent_settings(&a_dir, &TorrentSettings { listen_choice: Some(true), ..TorrentSettings::default() }).unwrap();
            let search_trackers = vec![silent_tracker(&rt)];
            let own_tracker = silent_tracker(&rt);
            let (a, ih) = rt.block_on(async {
                let a = Engine::new_with_env(a_dir.clone(), EngineEnv { search_trackers, ..EngineEnv::local_only() }).await.unwrap();
                // The announce goes outside the info dict: same infohash.
                let mut with_tracker = format!("d8:announce{}:{own_tracker}", own_tracker.len()).into_bytes();
                with_tracker.extend_from_slice(&torrent[1..]);
                let handle = a.add_blob(with_tracker, Pick::Files(vec![0])).await.unwrap();
                handle.wait_until_initialized().await.unwrap();
                (a, Engine::info_hash_hex(&handle))
            });
            let mut holes = a.subscribe_holes();

            // A reader opens A's port (not the player's: it never parks, so
            // nothing searches before the player reaches the hole); B
            // (everything but one piece) dials it, and A gets what B has
            // before the player starts. (A player started before any peer
            // parks on the first piece and searches then; a second search
            // here has nothing new to search with, so the hole's park would
            // never get a round of its own.)
            let handle = a.get(&ih).unwrap();
            let reachable = {
                let _in_runtime = rt.enter();
                a.player_reader(&handle, 0, Role::Other).unwrap()
            };
            rt.block_on(a.apply_incoming());
            let port = a.session().subscribe_incoming().borrow().port_for(&handle.info_hash()).expect("a read torrent listens");
            let mut part = data.clone();
            part[missing * PIECE..((missing + 1) * PIECE).min(data.len())].fill(0);
            std::fs::write(b_dir.join(name), part).unwrap();
            let b = rt.block_on(async {
                let b = Engine::new_with_env(b_dir.clone(), EngineEnv { listen_override: Some(false), ..EngineEnv::local_only() }).await.unwrap();
                b.session()
                    .add_torrent(
                        AddTorrent::from_bytes(torrent.clone()),
                        Some(AddTorrentOptions {
                            overwrite: true,
                            output_folder: Some(b_dir.to_str().unwrap().to_owned()),
                            initial_peers: Some(vec![SocketAddr::from((Ipv4Addr::LOCALHOST, port))]),
                            disable_trackers: true,
                            ..Default::default()
                        }),
                    )
                    .await
                    .unwrap();
                b
            });
            let had = |p: usize| handle.piece_picture(p as u32..p as u32 + 1).is_ok_and(|pic| pic.first_is_had());
            until("A gets everything B has", HANG, || (0..pieces).filter(|&p| p != missing).all(had));

            // The player, as the shell builds it (CPU only, muted, no window).
            let mpv = Mpv::load(&dll).expect("load libmpv");
            crate::stream_cb::register(&mpv, crate::stream_cb::EngineSources::new(a.clone(), rt.handle().clone())).unwrap();
            for (k, v) in [("vo", "null"), ("ao", "null"), ("hwdec", "no"), ("idle", "yes"), ("config", "no"), ("terminal", "no")] {
                mpv.set_option(k, v).unwrap();
            }
            mpv.initialize().unwrap();
            let load = 1;
            mpv.command(&["loadfile", &crate::stream_cb::format_url(&ih, 0)]).unwrap();

            until("mpv opens the file", HANG, || num(&mpv, "duration").is_some_and(|d| d > 1.0));
            let duration = num(&mpv, "duration").unwrap();
            let file_len = data.len() as u64;
            let gap = (missing * PIECE) as u64..((missing + 1) * PIECE) as u64;
            let gap_time = |byte: u64| byte as f64 / file_len as f64 * duration;
            eprintln!("[e2e] {pieces} pieces of {PIECE}, piece {missing} missing: bytes {gap:?}, about {:.1}s..{:.1}s of {duration:.1}s", gap_time(gap.start), gap_time(gap.end));
            eprintln!("[e2e] the player's cache over rillio://: cache={:?}, playing state {:?}", mpv.get_property_string("cache"), mpv.get_property_string("demuxer-cache-state"));

            // 1. Play into the hole. (`seek` is refused until playback
            // started.) The read parks; the engine searches and, once its
            // round settled, reports the hole. (One park only: a second
            // park's search would have nothing new to search with here.)
            let start_at = format!("{:.3}", gap_time(gap.start) - 5.0);
            until("mpv takes the seek", HANG, || mpv.command(&["seek", &start_at, "absolute"]).is_ok());
            let stuck = stalled(&mpv);
            eprintln!("[e2e] stalled at {stuck:.2}s: {:?}", Stall::from_player(&mpv));
            let reported = Instant::now();
            // Wait for the verdict, showing what the engine sees meanwhile.
            let event = loop {
                if let Ok(event) = rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), holes.recv()).await }) {
                    break event.unwrap();
                }
                let handle = a.get(&ih).unwrap();
                eprintln!(
                    "[e2e]   {:?} after the stall: {:?}, search round {:?}",
                    reported.elapsed(),
                    handle.piece_picture(missing as u32..pieces as u32),
                    handle.peer_search_round().map(|r| (r.generation, r.ran, r.at.elapsed())),
                );
                assert!(reported.elapsed() < HANG, "a hole report within {HANG:?}");
            };
            eprintln!("[e2e] hole reported {:?} after the stall at {stuck:.2}s: bytes {}..{}", reported.elapsed(), event.gap_start, event.gap_end);
            assert_eq!((event.gap_start, event.gap_end), (gap.start, gap.end), "the hole is exactly the missing piece");
            assert_eq!(a.open_hole(event.reader, event.at), Some(gap.clone()), "still a hole, and the read still parked there");

            // 2. The viewer has paused at the gap: the skipper holds the report.
            let mut skipper = Skipper::default();
            skipper.report(event.clone());
            mpv.set_property("pause", "yes").unwrap();
            let held_from = Instant::now();
            while held_from.elapsed() < HOLD_PROOF {
                let step = skipper.step(&moment(&mpv, load), a.open_hole(event.reader, event.at));
                assert!(matches!(step, Step::Wait(_)), "paused by the viewer: {step:?}");
                std::thread::sleep(SKIP_POLL);
            }
            mpv.set_property("pause", "no").unwrap();

            // 3. Playing again and stuck at the gap: the skip, a seek while
            // the read is parked (the same call as the viewer's own seek).
            let mut step = Step::Idle;
            until("the skipper decides once playback is stuck again", HANG, || {
                step = skipper.step(&moment(&mpv, load), a.open_hole(event.reader, event.at));
                !matches!(step, Step::Wait(_))
            });
            let Step::Skip { target, skipped, landing } = step else { panic!("the skipper did not skip: {step:?}") };
            let position = num(&mpv, "time-pos").unwrap();
            let started = Instant::now();
            let released = seek_releasing(&mpv, Some(&a), target).unwrap();
            skipper.landed(landing);
            let took = until("the skip plays past the hole", HANG, || num(&mpv, "time-pos").is_some_and(|t| t >= target + PLAYING_PROOF));
            eprintln!(
                "[e2e] skipped {skipped:.1}s ({position:.2}s -> {target:.2}s) while parked: released {released} parked read(s), the clock past target + {PLAYING_PROOF}s after {took:?} [{:?} since the call]",
                started.elapsed()
            );
            assert_eq!(released, 1, "the player's one parked read");
            assert!(took < PROMPT + Duration::from_secs_f64(PLAYING_PROOF), "a seek while parked plays at once ({took:?})");
            assert!(target > gap_time(gap.end), "the landing is past the gap");
            let gap_secs = gap_time(gap.end) - gap_time(gap.start);
            // The read is parked at the gap's start, so the skip is what the
            // demuxer still held (STALL_AT_GAP_SECS at most), the gap (at the
            // average bitrate) and the margin, or the least step.
            let bound = (STALL_AT_GAP_SECS + gap_secs + LANDING_MARGIN_SECS).max(LANDING_STEP_SECS);
            assert!(skipped <= bound + 1e-6, "the skip is the gap's length past the stall: {skipped:.2}s, bound {bound:.2}s");
            let at = num(&mpv, "time-pos").unwrap();
            until("playback goes on after the skip", HANG, || num(&mpv, "time-pos").is_some_and(|t| t > at + 1.0));
            assert_eq!(a.open_hole(event.reader, event.at), None, "the read moved on: the old report is stale");

            // Nothing played made the piece "had".
            let have = a.get(&ih).unwrap().piece_picture(missing as u32..missing as u32 + 1).unwrap().first_is_had();
            assert!(!have, "the missing piece is never marked as had");

            drop(mpv);
            {
                let _in_runtime = rt.enter();
                drop(reachable);
            }
            rt.block_on(async {
                b.session().stop().await;
                a.session().stop().await;
            });
            drop(rt);
            let _ = std::fs::remove_dir_all(&a_dir);
            let _ = std::fs::remove_dir_all(&b_dir);
        }

        /// The Matroska Cues element's id.
        const CUES_ID: [u8; 4] = [0x1C, 0x53, 0xBB, 0x6B];

        /// Review round 2, N6: does a quick second seek release mpv's read of
        /// the MKV index (Cues, at the end of the file) on a torrent whose end
        /// has not arrived yet? The seeder lacks every piece from the Cues on,
        /// so a read of them parks for as long as the measurement runs. The
        /// engine's debug log (to stderr) names the offset of every release;
        /// mpv's own log goes to `RILLIO_N6_MPV_LOG` when set.
        #[test]
        #[ignore = "measurement: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA (hole.mkv)"]
        fn measure_a_quick_double_seek_before_the_index_arrived() {
            let _ = tracing_subscriber::fmt()
                .with_env_filter("rillio_streaming_server::holes=debug,rillio_desktop_lib::hole_skip=debug")
                .with_writer(std::io::stderr)
                .try_init();
            let dll = PathBuf::from(std::env::var("RILLIO_LIBMPV").expect("RILLIO_LIBMPV"));
            let media = Path::new(&std::env::var("RILLIO_HOLE_MEDIA").expect("RILLIO_HOLE_MEDIA")).join("hole.mkv");
            let data = std::fs::read(&media).unwrap();
            let pieces = data.len().div_ceil(PIECE);
            // The last match: the element itself (the SeekHead near the start
            // names its id too).
            let cues_at = data.windows(CUES_ID.len()).rposition(|w| w == CUES_ID).expect("hole.mkv has Cues");
            let first_missing = cues_at / PIECE;
            eprintln!("[n6] {} bytes, {pieces} pieces; Cues at byte {cues_at} (piece {first_missing}); the seeder lacks pieces {first_missing}..{pieces}", data.len());
            let name = "hole.mkv";
            let torrent = make_torrent(name, &data);

            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
            let (a_dir, b_dir) = (fresh_dir("n6a"), fresh_dir("n6b"));
            write_torrent_settings(&a_dir, &TorrentSettings { listen_choice: Some(true), ..TorrentSettings::default() }).unwrap();
            let search_trackers = vec![silent_tracker(&rt)];
            let own_tracker = silent_tracker(&rt);
            let (a, ih) = rt.block_on(async {
                let a = Engine::new_with_env(a_dir.clone(), EngineEnv { search_trackers, ..EngineEnv::local_only() }).await.unwrap();
                let mut with_tracker = format!("d8:announce{}:{own_tracker}", own_tracker.len()).into_bytes();
                with_tracker.extend_from_slice(&torrent[1..]);
                let handle = a.add_blob(with_tracker, Pick::Files(vec![0])).await.unwrap();
                handle.wait_until_initialized().await.unwrap();
                (a, Engine::info_hash_hex(&handle))
            });

            let mpv = Mpv::load(&dll).expect("load libmpv");
            crate::stream_cb::register(&mpv, crate::stream_cb::EngineSources::new(a.clone(), rt.handle().clone())).unwrap();
            for (k, v) in [("vo", "null"), ("ao", "null"), ("hwdec", "no"), ("idle", "yes"), ("config", "no"), ("terminal", "no")] {
                mpv.set_option(k, v).unwrap();
            }
            if let Ok(log) = std::env::var("RILLIO_N6_MPV_LOG") {
                mpv.set_option("log-file", &log).unwrap();
                mpv.set_option("msg-level", "all=debug").unwrap();
            }
            mpv.initialize().unwrap();
            mpv.command(&["loadfile", &crate::stream_cb::format_url(&ih, 0)]).unwrap();

            let port = {
                let mut port = None;
                until("A opens its port for the player's reader", HANG, || {
                    rt.block_on(a.apply_incoming());
                    let handle = a.get(&ih).unwrap();
                    port = a.session().subscribe_incoming().borrow().port_for(&handle.info_hash());
                    port.is_some()
                });
                port.unwrap()
            };
            let mut part = data.clone();
            part[first_missing * PIECE..].fill(0);
            std::fs::write(b_dir.join(name), part).unwrap();
            let b = rt.block_on(async {
                let b = Engine::new_with_env(b_dir.clone(), EngineEnv { listen_override: Some(false), ..EngineEnv::local_only() }).await.unwrap();
                b.session()
                    .add_torrent(
                        AddTorrent::from_bytes(torrent.clone()),
                        Some(AddTorrentOptions {
                            overwrite: true,
                            output_folder: Some(b_dir.to_str().unwrap().to_owned()),
                            initial_peers: Some(vec![SocketAddr::from((Ipv4Addr::LOCALHOST, port))]),
                            disable_trackers: true,
                            ..Default::default()
                        }),
                    )
                    .await
                    .unwrap();
                b
            });

            let opened = Instant::now();
            let open = std::iter::repeat_with(|| {
                std::thread::sleep(Duration::from_millis(10));
                num(&mpv, "duration")
            })
            .take_while(|_| opened.elapsed() < Duration::from_secs(20))
            .find_map(|d| d.filter(|d| *d > 1.0));
            eprintln!("[n6] mpv opened the file: duration {open:?} after {:?}", opened.elapsed());
            let Some(duration) = open else {
                panic!("mpv did not open the file in 20 s without its last pieces: the Cues are read at open, not deferred");
            };
            until("playback starts", HANG, || num(&mpv, "time-pos").is_some_and(|t| t > 0.5));

            // Two seeks in quick succession, as a viewer clicking twice.
            let (first, second) = (duration * 0.5, duration * 0.6);
            let r1 = seek_releasing(&mpv, Some(&a), first).unwrap();
            eprintln!("[n6] seek 1 to {first:.1}s released {r1} parked read(s)");
            std::thread::sleep(Duration::from_millis(150));
            let r2 = seek_releasing(&mpv, Some(&a), second).unwrap();
            eprintln!("[n6] seek 2 to {second:.1}s, 150 ms later, released {r2} parked read(s)");
            let started = Instant::now();
            // A second seeder, with the whole file, a second later: the index
            // arrives, as it does on a working swarm.
            std::thread::sleep(Duration::from_secs(1));
            let c_dir = fresh_dir("n6c");
            std::fs::write(c_dir.join(name), &data).unwrap();
            let c = rt.block_on(async {
                let c = Engine::new_with_env(c_dir.clone(), EngineEnv { listen_override: Some(false), ..EngineEnv::local_only() }).await.unwrap();
                c.session()
                    .add_torrent(
                        AddTorrent::from_bytes(torrent.clone()),
                        Some(AddTorrentOptions {
                            overwrite: true,
                            output_folder: Some(c_dir.to_str().unwrap().to_owned()),
                            initial_peers: Some(vec![SocketAddr::from((Ipv4Addr::LOCALHOST, port))]),
                            disable_trackers: true,
                            ..Default::default()
                        }),
                    )
                    .await
                    .unwrap();
                c
            });
            eprintln!("[n6] a seeder with the index joined {:?} after seek 2", started.elapsed());
            while started.elapsed() < Duration::from_secs(10) {
                eprintln!(
                    "[n6]   +{:.1}s time-pos {:?} seeking {:?} paused-for-cache {:?}",
                    started.elapsed().as_secs_f64(),
                    num(&mpv, "time-pos"),
                    mpv.get_property_string("seeking"),
                    mpv.get_property_string("paused-for-cache"),
                );
                std::thread::sleep(Duration::from_secs(1));
            }

            drop(mpv);
            rt.block_on(async {
                c.session().stop().await;
                b.session().stop().await;
                a.session().stop().await;
            });
            drop(rt);
            let _ = std::fs::remove_dir_all(&a_dir);
            let _ = std::fs::remove_dir_all(&b_dir);
            let _ = std::fs::remove_dir_all(&c_dir);
        }
    }
}
