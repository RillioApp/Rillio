//! The shell's half of holes in a playing torrent (the engine's half, the
//! one owner of "is this a hole", is `rillio_streaming_server::holes`).
//!
//! Two jobs, both ending in the same move ([`seek_releasing`]):
//!
//! 1. A SEEK ALWAYS WORKS. mpv runs a seek on its demuxer thread, after the
//!    read that thread is in returns (demux.c `thread_work`), and nothing
//!    interrupts a stream read but closing the stream. A read parked on a
//!    missing piece therefore held every seek until the file was closed.
//!    Now each seek of the player ([`seek_releasing`]) releases the player's
//!    readers of the playing torrent: the parked read returns at once,
//!    the demuxer thread runs the seek, and the seek ends the release.
//! 2. SKIP THE HOLE. When the engine reports a hole under the player's read
//!    ([`HoleEvent`]), the skipper ([`plan`]) works out a time past the gap
//!    and seeks there the same way, and the player shows "Skipped 0:04, no
//!    peer has this part" (`rillio-hole-skipped`).
//!
//! What a released read hands mpv (an error over `rillio://`, zeros over
//! HTTP), and why the release follows the seek: see `stream_cb::PlayerSource`,
//! `rillio_streaming_server::stream` and the measurements behind them.

use rillio_streaming_server::holes::HoleEvent;
use rillio_streaming_server::Engine;
use serde_json::Value;

use crate::mpv::Mpv;

/// How far past the estimated end of the gap the first landing aims.
/// mpv's seek starts decoding at the keyframe at or before the target; a
/// typical streaming encode puts one every 2 s (x264's default keyint is
/// 250 frames, about 10 s, but scene cuts add many). Two seconds clears the
/// common case; a landing that still falls in the gap is moved further
/// ([`LANDING_STEP_SECS`]).
pub(crate) const LANDING_MARGIN_SECS: f64 = 2.0;

/// The first step further when a landing fell in the same gap again; it
/// doubles each time. The byte-to-time estimate is an average bitrate,
/// exact only for a constant-bitrate file; this is what corrects it.
pub(crate) const LANDING_STEP_SECS: f64 = 4.0;

/// Landings tried for one gap before the skipper gives up on it (with the
/// doubling above, 4 + 8 + 16 + 32 + 64 + 128 s past the first try). Past
/// that the estimate is far off and skipping blindly through more of the
/// video is worse than waiting: playback stays where it is, and the
/// viewer's own seek still works.
pub(crate) const MAX_LANDINGS: u32 = 6;

/// A landing must leave at least this much of the file to play; a gap that
/// runs this close to the end has nothing worth landing on.
pub(crate) const END_GUARD_SECS: f64 = 5.0;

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
/// demuxer cache, release the player's reads of the playing torrent so a
/// read parked on a missing piece does not hold the seek. Returns how many
/// readers were released.
pub(crate) fn seek_releasing(mpv: &Mpv, engine: Option<&Engine>, target: f64) -> Result<usize, String> {
    let from_cache = cached(mpv.get_property_string("demuxer-cache-state").as_deref(), target);
    let torrent = mpv.get_property_string("path").as_deref().and_then(stream_info_hash);
    mpv.set_property("time-pos", &format!("{target:.3}"))?;
    // AFTER the seek is queued: released before it, the stand-in reaches
    // the decoder (measured, stream_cb::PlayerSource).
    match (from_cache, torrent, engine) {
        (false, Some(ih), Some(engine)) => {
            let released = engine.release_player_reads(&ih);
            tracing::debug!("holes: seek to {target:.3}s released {released} player reads of {ih}");
            Ok(released)
        }
        _ => Ok(0),
    }
}

/// What the skipper remembers of the gap it last landed past.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Landing {
    info_hash: String,
    file_idx: usize,
    /// End of the gap, file bytes.
    gap_end: u64,
    /// The playback position when the read first stalled on it.
    stalled_at: f64,
    target: f64,
    landings: u32,
}

/// What to do about a hole event.
#[derive(Debug, PartialEq)]
pub(crate) enum Plan {
    /// Seek to `target`; the viewer has skipped `skipped` seconds since the
    /// stall.
    Seek { target: f64, skipped: f64, landing: Landing },
    /// Do not skip; the reason is logged.
    Stay(String),
}

/// Where to land for `event`, given the playing file's duration, the
/// position playback stopped at, and the last landing (if any).
///
/// The first landing maps the gap's end to time by the file's average
/// bitrate (`gap_end / file_len * duration`) plus [`LANDING_MARGIN_SECS`].
/// A later event for the same gap (same file, the gap ending at or before
/// the remembered end: the landing fell inside it) moves strictly further,
/// [`LANDING_STEP_SECS`] doubled per try, so it can never loop on one spot.
pub(crate) fn plan(event: &HoleEvent, playing: (&str, usize), duration: f64, position: f64, last: Option<&Landing>) -> Plan {
    if (event.info_hash.as_str(), event.file_idx) != playing {
        return Plan::Stay(format!("the hole is in {}#{}, not in the file playing", event.info_hash, event.file_idx));
    }
    if !(duration.is_finite() && duration > 0.0) || event.file_len == 0 {
        return Plan::Stay("the playing file has no duration".into());
    }
    let estimate = event.gap_end as f64 / event.file_len as f64 * duration + LANDING_MARGIN_SECS;
    let again = last.filter(|l| l.info_hash == event.info_hash && l.file_idx == event.file_idx && event.gap_end <= l.gap_end);
    let (target, landing) = match again {
        Some(l) if l.landings >= MAX_LANDINGS => {
            return Plan::Stay(format!("{} landings past this gap fell inside it; staying", l.landings));
        }
        Some(l) => {
            let step = LANDING_STEP_SECS * f64::from(1u32 << l.landings.saturating_sub(1).min(16));
            let target = estimate.max(l.target + step);
            (target, Landing { target, landings: l.landings + 1, ..l.clone() })
        }
        None => {
            let target = estimate.max(position + LANDING_STEP_SECS);
            let landing = Landing {
                info_hash: event.info_hash.clone(),
                file_idx: event.file_idx,
                gap_end: event.gap_end,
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

#[cfg(test)]
mod tests {
    use super::*;

    const IH: &str = "0123456789abcdef0123456789abcdef01234567";

    fn event(gap_end: u64) -> HoleEvent {
        HoleEvent {
            reader: 1,
            info_hash: IH.into(),
            file_idx: 0,
            at: 400,
            gap_start: 400,
            gap_end,
            file_len: 1000,
            live_peers: 1,
        }
    }

    #[test]
    fn stream_urls_name_their_torrent_and_nothing_else_does() {
        assert_eq!(stream_info_hash(&format!("rillio://{IH}/3")).as_deref(), Some(IH));
        assert_eq!(stream_info_hash(&format!("http://127.0.0.1:51234/{IH}/0?tr=x")).as_deref(), Some(IH));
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
    fn the_first_landing_maps_the_gap_end_by_average_bitrate() {
        // Gap ends at 50% of a 100 s file: 50 s + margin.
        match plan(&event(500), (IH, 0), 100.0, 39.0, None) {
            Plan::Seek { target, skipped, .. } => {
                assert_eq!(target, 50.0 + LANDING_MARGIN_SECS);
                assert_eq!(skipped, target - 39.0);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_landing_inside_the_same_gap_moves_strictly_further_and_gives_up_at_last() {
        let Plan::Seek { landing, target: first, .. } = plan(&event(500), (IH, 0), 1000.0, 400.0, None) else { panic!() };
        let mut last = landing;
        let mut previous = first;
        for _ in 1..MAX_LANDINGS {
            match plan(&event(500), (IH, 0), 1000.0, 400.0, Some(&last)) {
                Plan::Seek { target, skipped, landing } => {
                    assert!(target > previous, "{target} must be past {previous}");
                    assert_eq!(skipped, target - 400.0, "counted from the first stall");
                    previous = target;
                    last = landing;
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(matches!(plan(&event(500), (IH, 0), 1000.0, 400.0, Some(&last)), Plan::Stay(_)), "never loops forever");
    }

    #[test]
    fn a_new_gap_further_on_starts_over() {
        let Plan::Seek { landing, .. } = plan(&event(500), (IH, 0), 1000.0, 400.0, None) else { panic!() };
        match plan(&event(800), (IH, 0), 1000.0, 600.0, Some(&landing)) {
            Plan::Seek { target, .. } => assert_eq!(target, 800.0 + LANDING_MARGIN_SECS),
            other => panic!("{other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // END TO END: a real engine, a loopback swarm missing one piece, the
    // production libmpv playing over rillio://, and this module's seek and
    // skip.
    // -----------------------------------------------------------------------

    mod e2e {
        use super::super::*;
        use std::net::{Ipv4Addr, SocketAddr};
        use std::path::{Path, PathBuf};
        use std::time::{Duration, Instant};

        use librqbit::{AddTorrent, AddTorrentOptions};
        use librqbit_sha1_wrapper::{ISha1, Sha1};
        use rillio_streaming_server::engine::{write_torrent_settings, EngineEnv, Pick};
        use rillio_streaming_server::types::TorrentSettings;

        /// 256 KiB pieces: the 8 MiB test file has 32, a common streaming size.
        const PIECE: usize = 256 * 1024;
        /// Failure bound only: how long a broken build may hang.
        const HANG: Duration = Duration::from_secs(60);
        /// "Promptly": a seek while parked must be playing at its target within it.
        const PROMPT: Duration = Duration::from_secs(1);
        /// "Playing" at a spot: the clock past it by this much.
        const PLAYING_PROOF: f64 = 0.25;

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

        #[test]
        #[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA (hole.mkv)"]
        fn a_seek_while_parked_plays_at_once_and_the_hole_is_skipped() {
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
            let (a, ih) = rt.block_on(async {
                let a = Engine::new_with_env(a_dir.clone(), EngineEnv::local_only()).await.unwrap();
                let handle = a.add_blob(torrent.clone(), Pick::Files(vec![0])).await.unwrap();
                handle.wait_until_initialized().await.unwrap();
                (a, Engine::info_hash_hex(&handle))
            });
            let mut holes = a.subscribe_holes();

            // The player, as the shell builds it (CPU only, muted, no window).
            let mpv = Mpv::load(&dll).expect("load libmpv");
            crate::stream_cb::register(&mpv, crate::stream_cb::EngineSources::new(a.clone(), rt.handle().clone())).unwrap();
            for (k, v) in [("vo", "null"), ("ao", "null"), ("hwdec", "no"), ("idle", "yes"), ("config", "no"), ("terminal", "no")] {
                mpv.set_option(k, v).unwrap();
            }
            mpv.initialize().unwrap();
            mpv.command(&["loadfile", &crate::stream_cb::format_url(&ih, 0)]).unwrap();

            // The player's reader opens A's port; B (everything but one piece) dials it.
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

            until("mpv opens the file", HANG, || num(&mpv, "duration").is_some_and(|d| d > 1.0));
            let duration = num(&mpv, "duration").unwrap();
            let file_len = data.len() as u64;
            let gap = (missing * PIECE) as u64..((missing + 1) * PIECE) as u64;
            let gap_time = |byte: u64| byte as f64 / file_len as f64 * duration;
            eprintln!("[e2e] {pieces} pieces of {PIECE}, piece {missing} missing: bytes {gap:?}, about {:.1}s..{:.1}s of {duration:.1}s", gap_time(gap.start), gap_time(gap.end));

            // Play into the hole.
            mpv.command(&["seek", &format!("{:.3}", gap_time(gap.start) - 5.0), "absolute"]).unwrap();
            let stuck = stalled(&mpv);
            eprintln!("[e2e] stalled at {stuck:.2}s");

            // 1. The viewer seeks past the hole while the read is parked.
            let target = gap_time(gap.end) + 5.0;
            let started = Instant::now();
            let released = seek_releasing(&mpv, Some(&a), target).unwrap();
            let took = until("the seek plays at its target", HANG, || num(&mpv, "time-pos").is_some_and(|t| t >= target + PLAYING_PROOF));
            eprintln!("[e2e] viewer seek {stuck:.2}s -> {target:.2}s while parked: released {released} reader(s), playing there after {took:?} (includes {PLAYING_PROOF}s of playback) [{:?} since the call]", started.elapsed());
            assert_eq!(released, 1, "the player's one reader");
            assert!(took < PROMPT + Duration::from_secs_f64(PLAYING_PROOF), "a seek while parked plays at once ({took:?})");

            // 2. Back before the hole: the read parks again, the engine reports
            // the hole, and the skipper's plan moves playback past it.
            while holes.try_recv().is_ok() {}
            seek_releasing(&mpv, Some(&a), gap_time(gap.start) - 4.0).unwrap();
            let stuck = stalled(&mpv);
            let event = rt.block_on(async { tokio::time::timeout(HANG, holes.recv()).await }).expect("a hole report").unwrap();
            eprintln!("[e2e] stalled again at {stuck:.2}s; hole reported: bytes {}..{}", event.gap_start, event.gap_end);
            assert_eq!((event.gap_start, event.gap_end), (gap.start, gap.end), "the hole is exactly the missing piece");
            let position = num(&mpv, "time-pos").unwrap();
            let Plan::Seek { target, skipped, .. } = plan(&event, (&ih, 0), duration, position, None) else { panic!("the skipper stays") };
            let started = Instant::now();
            seek_releasing(&mpv, Some(&a), target).unwrap();
            let took = until("the skip plays past the hole", HANG, || num(&mpv, "time-pos").is_some_and(|t| t >= target + PLAYING_PROOF));
            eprintln!("[e2e] skipped {skipped:.1}s ({position:.2}s -> {target:.2}s), playing after {took:?} [{:?}]", started.elapsed());
            assert!(target > gap_time(gap.end), "the landing is past the gap");
            let at = num(&mpv, "time-pos").unwrap();
            until("playback goes on after the skip", HANG, || num(&mpv, "time-pos").is_some_and(|t| t > at + 1.0));

            // Nothing played made the piece "had".
            let have = a.get(&ih).unwrap().piece_picture(missing as u32..missing as u32 + 1).unwrap().have[0];
            assert!(!have, "the missing piece is never marked as had");

            drop(mpv);
            rt.block_on(async {
                b.session().stop().await;
                a.session().stop().await;
            });
            drop(rt);
            let _ = std::fs::remove_dir_all(&a_dir);
            let _ = std::fs::remove_dir_all(&b_dir);
        }
    }

    #[test]
    fn never_skips_backwards_or_off_the_end_or_in_another_file() {
        // The estimate says the gap ends before where playback stopped.
        let Plan::Seek { target, .. } = plan(&event(100), (IH, 0), 100.0, 30.0, None) else { panic!() };
        assert_eq!(target, 30.0 + LANDING_STEP_SECS);
        assert!(matches!(plan(&event(990), (IH, 0), 100.0, 90.0, None), Plan::Stay(_)), "nothing left to land on");
        assert!(matches!(plan(&event(500), (IH, 1), 100.0, 30.0, None), Plan::Stay(_)), "another file");
    }
}
