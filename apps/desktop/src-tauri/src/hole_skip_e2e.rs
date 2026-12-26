//! End to end (see the declaration in hole_skip.rs): a real engine (A), a
//! loopback seeder missing pieces (B), the production libmpv playing CPU
//! only and muted, and hole_skip's seek and skipper, driven the way the
//! shell's skipper thread drives them.

use super::*;
use crate::mpv::MpvEvent;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use librqbit::{AddTorrent, AddTorrentOptions};
use librqbit_sha1_wrapper::{ISha1, Sha1};
use rillio_streaming_server::engine::{write_torrent_settings, EngineEnv, Pick};
use rillio_streaming_server::holes::{PlayerReader, Role};
use rillio_streaming_server::types::TorrentSettings;

/// Failure bound only: how long a broken build may hang.
const HANG: Duration = Duration::from_secs(90);
/// "Promptly": a seek while parked must be playing at its target within it.
const PROMPT: Duration = Duration::from_secs(1);
/// "Playing" at a spot: the clock past it by this much.
const PLAYING_PROOF: f64 = 0.25;
/// How long the skipper is watched to hold a report while the viewer has
/// paused at the gap (a few of its polls).
const HOLD_PROOF: Duration = Duration::from_secs(2);
/// The announce interval the silent trackers ask for: longer than any test.
const TRACKER_INTERVAL_SECS: u32 = 1800;

fn make_torrent(name: &str, data: &[u8], piece: usize) -> Vec<u8> {
    let mut info = Vec::new();
    info.extend_from_slice(format!("d6:lengthi{}e", data.len()).as_bytes());
    info.extend_from_slice(format!("4:name{}:{name}", name.len()).as_bytes());
    info.extend_from_slice(format!("12:piece lengthi{piece}e").as_bytes());
    info.extend_from_slice(format!("6:pieces{}:", data.len().div_ceil(piece) * 20).as_bytes());
    for chunk in data.chunks(piece) {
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

/// Wait until playback is stuck: the clock still for a second, and mpv
/// waiting for data (on a busy machine the clock alone stands still too).
fn stalled(mpv: &Mpv) -> f64 {
    let mut last = (f64::NAN, Instant::now());
    until("playback stalls", HANG, || {
        let t = num(mpv, "time-pos").unwrap_or(f64::NAN);
        if (t - last.0).abs() > 0.01 || last.0.is_nan() {
            last = (t, Instant::now());
        }
        last.1.elapsed() > Duration::from_secs(1) && mpv.get_property_string("paused-for-cache").as_deref() == Some("yes")
    });
    last.0
}

/// The demuxer's cached ranges and where the data it reads ends, short.
fn ranges(mpv: &Mpv) -> String {
    let Some(state) = mpv.get_property_string("demuxer-cache-state") else { return "no cache state".into() };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&state) else { return state };
    format!("seekable-ranges {} cache-end {} reader-pts {}", v["seekable-ranges"], v["cache-end"], v["reader-pts"])
}

/// A loopback UDP tracker (BEP 15) that knows no peers. A local-only engine
/// has no DHT, so the torrent gets one as its own (a torrent with no peer
/// source has nothing to search with) and A's search another to announce to
/// (a search with nothing new to search with never runs, and a hole is
/// judged only after a round of its own).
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

/// What one look of the skipper did.
#[derive(Debug, Clone, PartialEq)]
enum Did {
    Offer { id: u64 },
    Withdrawn,
    Seek { target: f64, released: usize },
    Notice { skipped: f64 },
    GaveUp { back_to: f64 },
}

/// One look of the skipper, as the shell makes it (`shell::look`).
fn look(mpv: &Arc<Mpv>, rig: &Rig, seeks: &PlayerSeeks, load: u64, skipper: &mut Skipper) -> Vec<Did> {
    let looked = super::look(mpv, &rig.a, &mut seeks.lock(), load, skipper);
    if matches!(looked, Looked::Landed { .. } | Looked::GaveUp { .. }) {
        seeks.see_through(mpv, &rig.a);
    }
    match looked {
        Looked::Nothing => Vec::new(),
        Looked::Offered { id } => vec![Did::Offer { id }],
        Looked::Withdrawn => vec![Did::Withdrawn],
        Looked::Landed { target, released, .. } => vec![Did::Seek { target, released }],
        Looked::Skipped { skipped } => vec![Did::Notice { skipped }],
        Looked::GaveUp { back_to } => vec![Did::GaveUp { back_to }],
    }
}

/// Look until the skipper makes its offer: its id. Anything it does before
/// that fails.
fn offered(mpv: &Arc<Mpv>, rig: &Rig, seeks: &PlayerSeeks, load: u64, skipper: &mut Skipper) -> u64 {
    let started = Instant::now();
    loop {
        match look(mpv, rig, seeks, load, skipper).as_slice() {
            [] => {}
            [Did::Offer { id }] => return *id,
            other => panic!("an offer, before anything else: {other:?}"),
        }
        assert!(started.elapsed() < HANG, "an offer within {HANG:?}: {:?}", Moment::from_player(mpv, load, seeks.lock().viewer_seeks()));
        std::thread::sleep(SKIP_POLL);
    }
}

/// The swarm: A, the engine under test (its own loopback tracker, and one
/// for its search), and B, a seeder with everything but `missing` (pieces).
/// A gets everything B has before the player starts: a player started with
/// no peer parks on the first piece and spends the one search a local-only
/// engine can run on it, and the hole's park would never get a round of its
/// own.
struct Rig {
    rt: tokio::runtime::Runtime,
    a: Engine,
    seeders: Vec<Engine>,
    ih: String,
    name: String,
    torrent: Vec<u8>,
    pieces: usize,
    file_len: u64,
    holes: tokio::sync::broadcast::Receiver<HoleEvent>,
    /// Opens A's port (not the player's reader: it never parks, so nothing
    /// searches before the player reaches the hole).
    reachable: Option<PlayerReader>,
    port: u16,
    dirs: Vec<PathBuf>,
}

impl Rig {
    fn new(tag: &str, name: &str, data: &[u8], piece: usize, missing: std::ops::Range<usize>) -> Rig {
        let pieces = data.len().div_ceil(piece);
        let torrent = make_torrent(name, data, piece);
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
        let a_dir = fresh_dir(&format!("{tag}-a"));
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
        let holes = a.subscribe_holes();
        let handle = a.get(&ih).unwrap();
        let reachable = {
            let _in_runtime = rt.enter();
            a.player_reader(&handle, 0, Role::Other).unwrap()
        };
        rt.block_on(a.apply_incoming());
        let port = a.session().subscribe_incoming().borrow().port_for(&handle.info_hash()).expect("a read torrent listens");
        let mut rig = Rig {
            rt,
            a,
            seeders: Vec::new(),
            ih,
            name: name.to_owned(),
            torrent,
            pieces,
            file_len: data.len() as u64,
            holes,
            reachable: Some(reachable),
            port,
            dirs: vec![a_dir],
        };
        let mut part = data.to_vec();
        part[(missing.start * piece).min(data.len())..(missing.end * piece).min(data.len())].fill(0);
        rig.add_seeder(&format!("{tag}-b"), &part);
        until("A gets everything B has", HANG, || (0..pieces).filter(|p| !missing.contains(p)).all(|p| rig.had(p)));
        rig
    }

    /// A seeder with `data` (zeroed pieces fail its check: it lacks them)
    /// dials A.
    fn add_seeder(&mut self, tag: &str, data: &[u8]) {
        let dir = fresh_dir(tag);
        std::fs::write(dir.join(&self.name), data).unwrap();
        let (torrent, port) = (self.torrent.clone(), self.port);
        let seeder = self.rt.block_on(async {
            let s = Engine::new_with_env(dir.clone(), EngineEnv { listen_override: Some(false), ..EngineEnv::local_only() }).await.unwrap();
            s.session()
                .add_torrent(
                    AddTorrent::from_bytes(torrent),
                    Some(AddTorrentOptions {
                        overwrite: true,
                        output_folder: Some(dir.to_str().unwrap().to_owned()),
                        initial_peers: Some(vec![SocketAddr::from((Ipv4Addr::LOCALHOST, port))]),
                        disable_trackers: true,
                        ..Default::default()
                    }),
                )
                .await
                .unwrap();
            s
        });
        self.seeders.push(seeder);
        self.dirs.push(dir);
    }

    fn had(&self, p: usize) -> bool {
        self.a.get(&self.ih).unwrap().piece_picture(p as u32..p as u32 + 1).is_ok_and(|pic| pic.first_is_had())
    }

    /// The engine's stream route on a loopback port: the player's url.
    fn http_url(&self) -> String {
        let listener = self.rt.block_on(tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = rillio_streaming_server::router(rillio_streaming_server::Config::local(self.a.cache_root().to_path_buf()), self.a.clone());
        self.rt.spawn(async move { axum::serve(listener, app).await.unwrap() });
        player_url(&format!("http://127.0.0.1:{port}/{}/0", self.ih))
    }

    /// The next hole report, showing what the engine sees while it waits. The
    /// read may not be the first one parked at the gap: over HTTP the player's
    /// first connection may get there just before the seek opens another
    /// (measured 2026-12-26: 1 ms before, in about half the runs), and the
    /// one search that ran is older than the new read's park.
    fn wait_hole(&mut self, missing: usize) -> HoleEvent {
        let started = Instant::now();
        let mut stood_in = started;
        loop {
            self.stand_in_for_the_dht(&mut stood_in);
            if let Ok(event) = self.rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), self.holes.recv()).await }) {
                let event = event.unwrap();
                eprintln!("[rig] hole reported {:?} after waiting: bytes {}..{}", started.elapsed(), event.gap_start, event.gap_end);
                return event;
            }
            let handle = self.a.get(&self.ih).unwrap();
            eprintln!(
                "[rig]   {:?}: {:?}, search round {:?}",
                started.elapsed(),
                handle.piece_picture(missing as u32..self.pieces as u32),
                handle.peer_search_round().map(|r| (r.generation, r.ran, r.at.elapsed())),
            );
            assert!(started.elapsed() < HANG, "a hole report within {HANG:?}");
        }
    }

    /// The rig's stand-in for the DHT, every [`DHT_STAND_IN`] since `last`:
    /// a later park (a stuck landing's, say) is judged only after a search
    /// round of its own that ran (review round 4, B3). In the app every round runs a DHT
    /// lookup; a local-only engine has none, and its one search tracker was
    /// announced to in the first round, so later rounds would have nothing
    /// new to search with and no later park would ever get a verdict. A
    /// fresh silent tracker every few seconds gives each round something new,
    /// as the DHT does.
    fn stand_in_for_the_dht(&self, last: &mut Instant) {
        if last.elapsed() >= DHT_STAND_IN {
            let url = tauri::Url::parse(&silent_tracker(&self.rt)).unwrap();
            self.a.get(&self.ih).unwrap().search_peers_now(&[url]).unwrap();
            *last = Instant::now();
        }
    }

    fn finish(mut self) {
        {
            let _in_runtime = self.rt.enter();
            self.reachable.take();
        }
        let (a, seeders) = (self.a.clone(), std::mem::take(&mut self.seeders));
        self.rt.block_on(async {
            for s in seeders {
                s.session().stop().await;
            }
            a.session().stop().await;
        });
        for dir in &self.dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// The player, as the shell builds it (no cache option: mpv's own default,
/// as in `shell::Controller::create`), CPU only, muted, no window, with its
/// seeks (load 1).
fn player(rig: &Rig, url: &str, extra: &[(&str, &str)]) -> (Arc<Mpv>, PlayerSeeks) {
    let mpv = Mpv::load(&test_media::libmpv()).expect("load libmpv");
    crate::stream_cb::register(&mpv, crate::stream_cb::EngineSources::new(rig.a.clone(), rig.rt.handle().clone())).unwrap();
    // network-timeout as the shell sets it.
    for (k, v) in [("vo", "null"), ("ao", "null"), ("hwdec", "no"), ("idle", "yes"), ("config", "no"), ("terminal", "no"), ("network-timeout", "600")] {
        mpv.set_option(k, v).unwrap();
    }
    for (k, v) in extra {
        mpv.set_option(k, v).unwrap();
    }
    mpv.initialize().unwrap();
    mpv.command(&["loadfile", url]).unwrap();
    until("mpv opens the file", HANG, || num(&mpv, "duration").is_some_and(|d| d > 1.0));
    (Arc::new(mpv), PlayerSeeks::default())
}

/// The viewer's seek to `target`, once mpv takes one (it refuses a seek until
/// playback started).
fn seek_when_taken(mpv: &Arc<Mpv>, rig: &Rig, seeks: &PlayerSeeks, target: f64) -> usize {
    let mut released = 0;
    until("mpv takes the seek", HANG, || match seeks.seek(mpv, Some(&rig.a), target) {
        Ok(n) => {
            released = n;
            true
        }
        Err(_) => false,
    });
    released
}

fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("rillio_streaming_server::holes=debug,rillio_desktop_lib::hole_skip=debug")
        .with_writer(std::io::stderr)
        .try_init();
}

#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole.mkv and hole.mkv.packets.csv (commands: hole_skip::test_media)"]
fn a_hole_is_offered_never_skipped_unasked_and_the_click_plays_past_it() {
    run_main("hole.mkv");
}

/// The same on MP4.
#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole.mp4 and hole.mp4.packets.csv (commands: hole_skip::test_media)"]
fn the_hole_in_an_mp4_is_offered_and_skipped_on_the_click_too() {
    run_main("hole.mp4");
}

/// The viewer seeks by hand while the offer stands: it plays at once, the
/// offer is withdrawn, and a click on it that was already on its way moves
/// nothing.
#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole.mkv (commands: hole_skip::test_media)"]
fn the_viewers_own_seek_plays_and_ends_the_offer() {
    init_tracing();
    const PIECE: usize = 256 * 1024;
    let data = std::fs::read(test_media::path("hole.mkv")).unwrap();
    let missing = data.len().div_ceil(PIECE) / 2;
    let mut rig = Rig::new("own-seek", "hole.mkv", &data, PIECE, missing..missing + 1);
    let (mpv, seeks) = player(&rig, &crate::stream_cb::format_url(&rig.ih, 0), &[]);
    let load = 1;
    let duration = num(&mpv, "duration").unwrap();
    let time = |piece: usize| (piece * PIECE) as f64 / data.len() as f64 * duration;
    seek_when_taken(&mpv, &rig, &seeks, time(missing) - 5.0);
    let stuck = stalled(&mpv);
    let mut skipper = Skipper::default();
    skipper.report(rig.wait_hole(missing));
    let id = offered(&mpv, &rig, &seeks, load, &mut skipper);
    let target = time(missing + 1) + 5.0;
    let released = seeks.seek(&mpv, Some(&rig.a), target).unwrap();
    let sought = Instant::now();
    skipper.click(id);
    let did = look(&mpv, &rig, &seeks, load, &mut skipper);
    assert_eq!(did, vec![Did::Withdrawn], "the first look after the viewer's seek");
    let took = until("the viewer's seek past the gap plays", HANG, || {
        let did = look(&mpv, &rig, &seeks, load, &mut skipper);
        assert!(did.is_empty(), "nothing is offered or moved after it: {did:?}");
        num(&mpv, "time-pos").is_some_and(|t| t >= target + PLAYING_PROOF)
    });
    eprintln!("[own seek] stalled at {stuck:.2}s; the viewer's seek to {target:.1}s released {released}, playing after {took:?}, now at {:?}", num(&mpv, "time-pos"));
    assert_eq!(released, 1, "the player's one parked read");
    assert!(sought.elapsed() < PROMPT + Duration::from_secs_f64(PLAYING_PROOF), "the viewer's seek plays at once ({:?})", sought.elapsed());
    drop(mpv);
    rig.finish();
}

/// Review round 5: over the HTTP route no skip is offered (mpv's demuxer
/// cache is on there, and with it ranges a stall at the
/// end of is not the parked read's). Playback runs into the gap and stalls;
/// the engine reports the hole and still calls it one; the skipper, fed the
/// report and looking at a player stuck at the gap, does nothing. The
/// viewer's own seek past the gap still plays at once.
#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole.mkv (commands: hole_skip::test_media)"]
fn over_http_a_hole_is_never_offered_and_the_viewers_seek_still_works() {
    init_tracing();
    const PIECE: usize = 256 * 1024;
    let data = std::fs::read(test_media::path("hole.mkv")).unwrap();
    let pieces = data.len().div_ceil(PIECE);
    let missing = pieces / 2;
    let mut rig = Rig::new("http-gate", "hole.mkv", &data, PIECE, missing..missing + 1);
    let url = rig.http_url();
    let (mpv, seeks) = player(&rig, &url, &[]);
    let load = 1;
    let duration = num(&mpv, "duration").unwrap();
    let gap = (missing * PIECE) as u64..((missing + 1) * PIECE) as u64;
    let file_len = rig.file_len;
    let gap_time = move |byte: u64| byte as f64 / file_len as f64 * duration;
    seek_when_taken(&mpv, &rig, &seeks, gap_time(gap.start) - 5.0);
    let stuck = stalled(&mpv);
    let event = rig.wait_hole(missing);
    assert_eq!(rig.a.open_hole(event.reader, event.at), Some(gap.clone()), "still a hole, the read still parked there");
    let stall = Moment::from_player(&mpv, load, seeks.lock().viewer_seeks()).stall;
    assert_eq!(stall.stalled_at_gap(), Ok(()), "playback is stuck at the gap (the case under test): {stall:?}");
    let mut skipper = Skipper::default();
    let watched = Instant::now();
    let mut did = Vec::new();
    let mut judged = 0;
    while watched.elapsed() < HTTP_WATCH && did.is_empty() {
        // The report again before each look: the skipper drops it on this
        // route, and a look with none to judge proves nothing.
        assert_eq!(rig.a.open_hole(event.reader, event.at), Some(gap.clone()), "the report is still true");
        skipper.report(event.clone());
        did = look(&mpv, &rig, &seeks, load, &mut skipper);
        assert!(!skipper.waiting(), "judged and dropped: the HTTP route");
        judged += 1;
        std::thread::sleep(SKIP_POLL);
    }
    let at = num(&mpv, "time-pos");
    eprintln!("[http] stalled at {stuck:.2}s; the skipper did {did:?} in {:?}, {judged} reports judged; playback at {at:?}", watched.elapsed());
    assert!(judged > 1, "a watch, not one look");
    assert!(did.is_empty(), "over HTTP the skipper offers nothing and never moves the player: {did:?}");
    assert!(at.is_some_and(|t| (t - stuck).abs() < PLAYING_PROOF), "playback is still where it stalled ({at:?})");
    let target = gap_time(gap.end) + 5.0;
    let released = seeks.seek(&mpv, Some(&rig.a), target).unwrap();
    let took = until("the viewer's seek past the gap plays", HANG, || num(&mpv, "time-pos").is_some_and(|t| t >= target + PLAYING_PROOF));
    eprintln!("[http] the viewer's seek to {target:.1}s released {released}, playing after {took:?}");
    assert!(took < PROMPT + Duration::from_secs_f64(PLAYING_PROOF), "the viewer's seek plays at once ({took:?})");
    drop(mpv);
    rig.finish();
}

/// Round 7: a demuxer that lost its place in the gap (mpv's "Corrupt file
/// detected", after zeros that start on a Matroska element) scans on for the
/// next cluster, through zeros too, and looks at no queued seek until it
/// finds one. One release gives it one body chunk of zeros, and the read
/// parks again; the viewer's seek is asked for until it runs.
#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole.mkv (commands: hole_skip::test_media)"]
fn over_http_the_viewers_seek_gets_a_resyncing_demuxer_through_the_gap() {
    init_tracing();
    const PIECE: usize = 256 * 1024;
    let data = std::fs::read(test_media::path("hole.mkv")).unwrap();
    let missing = data.len().div_ceil(PIECE) / 2;
    let rig = Rig::new("http-resync", "hole.mkv", &data, PIECE, missing..missing + 1);
    let (mpv, seeks) = player(&rig, &rig.http_url(), &[]);
    let duration = num(&mpv, "duration").unwrap();
    let time = |piece: usize| (piece * PIECE) as f64 / rig.file_len as f64 * duration;
    seek_when_taken(&mpv, &rig, &seeks, time(missing) - 5.0);
    // Zeros with no seek to run: the demuxer resyncs and parks in the gap.
    until("zeros into the demuxer", HANG, || rig.a.release_player_reads(&rig.ih, rig.a.player_read_mark(), || true) == 1);
    let stuck = stalled(&mpv);
    let target = time(missing + 1) + 5.0;
    let released = seeks.seek(&mpv, Some(&rig.a), target).unwrap();
    let took = until("the viewer's seek past the gap plays", HANG, || num(&mpv, "time-pos").is_some_and(|t| t >= target + PLAYING_PROOF));
    eprintln!("[http resync] stalled at {stuck:.2}s; the viewer's seek to {target:.1}s released {released} at once, playing after {took:?}");
    assert!(took < RESYNC_PROMPT, "the viewer's seek plays soon ({took:?})");
    drop(mpv);
    rig.finish();
}

/// "Soon" for a seek held by a resync: SEEK_TOLD before it is asked for
/// again, a few asks ASK_ON apart for the 256 KiB gap, and the seek itself.
const RESYNC_PROMPT: Duration = Duration::from_secs(3);

/// hole.mkv's and hole.mp4's keyframe interval (`-g 48` at 24 frames a
/// second, see `hole_skip::test_media`; their packet lists show one every
/// 2 s exactly).
const HOLE_KEYFRAME_SECS: f64 = 2.0;

/// Failure bound only: how long [`run_main`] follows the landings past
/// [`HANG`]. Each stuck landing waits for its own park's verdict (a search
/// round of its own, `MIN_SEARCH_INTERVAL` 20 s apart, then up to
/// `SEARCH_SETTLE` + `DIALS_PATIENCE`); five minutes covers several.
const STEPPED_WATCH: Duration = Duration::from_secs(300);

/// How long [`run_main`] lets the offer stand before the click. The automatic
/// skip this replaced landed 40 to 60 s after the stall, a poll after the
/// report; this is a minute after the offer, so later than it ever did.
const OFFER_STANDS: Duration = Duration::from_secs(60);

/// How long [`over_http_a_hole_is_never_offered_and_the_viewers_seek_still_works`]
/// watches the skipper after the report: the report comes with the verdict,
/// so a skipper that would offer or move does so within a poll or two
/// (before review round 5 it landed 251 ms after the report); ten seconds is
/// up to forty polls, each judging the report anew.
const HTTP_WATCH: Duration = Duration::from_secs(10);

/// Review round 5: the skipper moves the player only on the byte plane,
/// because there mpv keeps no cached ranges with the shell's settings (no
/// cache option: `cache=auto` leaves the cache off for a stream that is not
/// a network one), so no seek is answered from a cache and no stall is at
/// the end of a range other than the one the parked read feeds. Here every
/// move that made one over HTTP (review round 3, F1: play from the start,
/// seek ahead into the gap, stall there, seek back to the start) lists no
/// seekable range at any point, and the seek back is a stream seek. If mpv
/// ever lists one (a libmpv or settings change), the skipper drops its
/// reports there too (`Moment::seekable_ranges`).
#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole.mkv (commands: hole_skip::test_media)"]
fn the_byte_plane_keeps_no_cached_ranges() {
    init_tracing();
    const PIECE: usize = 256 * 1024;
    let data = std::fs::read(test_media::path("hole.mkv")).unwrap();
    let pieces = data.len().div_ceil(PIECE);
    // About two thirds in: room for an older range well before it.
    let missing = pieces * 2 / 3;
    let rig = Rig::new("rillio-cache", "hole.mkv", &data, PIECE, missing..missing + 1);
    let (mpv, seeks) = player(&rig, &crate::stream_cb::format_url(&rig.ih, 0), &[]);
    let duration = num(&mpv, "duration").unwrap();
    let gap_start = (missing * PIECE) as f64 / rig.file_len as f64 * duration;
    let options = ["cache", "demuxer-seekable-cache", "cache-secs", "demuxer-max-bytes"].map(|o| (o, mpv.get_property_string(&format!("options/{o}"))));
    eprintln!("[cache] mpv options {options:?}; piece {missing} missing, about {gap_start:.1}s");
    let listed = |mpv: &Mpv, at: &str| {
        let state = mpv.get_property_string("demuxer-cache-state");
        let n = cache_ranges(state.as_deref()).0.len();
        eprintln!("[cache] {at}: {n} seekable ranges; {}", ranges(mpv));
        n
    };
    let mut most = 0;
    until("playback runs", HANG, || num(&mpv, "time-pos").is_some_and(|t| t > 5.0));
    most = most.max(listed(&mpv, "playing from the start"));
    let ahead = gap_start - 3.0;
    let released = seeks.seek(&mpv, Some(&rig.a), ahead).unwrap();
    let at_gap = stalled(&mpv);
    most = most.max(listed(&mpv, &format!("seeked to {ahead:.1}s (released {released}), stalled at {at_gap:.2}s")));
    assert!(at_gap > ahead && at_gap < gap_start + 0.5, "stalled at the gap: {at_gap:.2}s");
    let back = 2.0;
    let from_cache = cached(mpv.get_property_string("demuxer-cache-state").as_deref(), back);
    let released = seeks.seek(&mpv, Some(&rig.a), back).unwrap();
    until("playback runs from the start again", HANG, || num(&mpv, "time-pos").is_some_and(|t| t > back + 1.0 && t < gap_start - 5.0));
    most = most.max(listed(&mpv, &format!("seeked back to {back}s (from the cache {from_cache}, released {released})")));
    until("playback runs on", HANG, || num(&mpv, "time-pos").is_some_and(|t| t > back + 4.0));
    most = most.max(listed(&mpv, "playing on"));
    eprintln!("[cache] most seekable ranges listed at once: {most}");
    assert!(!from_cache, "the seek back is a stream seek, not answered from a cache");
    assert_eq!(most, 0, "the byte plane lists no seekable range");
    drop(mpv);
    rig.finish();
}

fn run_main(name: &str) {
    init_tracing();
    const PIECE: usize = 256 * 1024;
    let data = std::fs::read(test_media::path(name)).unwrap();
    let pieces = data.len().div_ceil(PIECE);
    let missing = pieces / 2;
    let mut rig = Rig::new(&format!("main-{}", name.replace('.', "-")), name, &data, PIECE, missing..missing + 1);
    let (mpv, seeks) = player(&rig, &crate::stream_cb::format_url(&rig.ih, 0), &[]);
    let load = 1;
    let duration = num(&mpv, "duration").unwrap();
    let gap = (missing * PIECE) as u64..((missing + 1) * PIECE) as u64;
    let file_len = rig.file_len;
    let gap_time = |byte: u64| byte as f64 / file_len as f64 * duration;
    eprintln!("[e2e] {pieces} pieces of {PIECE}, piece {missing} missing: bytes {gap:?}, about {:.1}s..{:.1}s of {duration:.1}s", gap_time(gap.start), gap_time(gap.end));

    // 1. Play into the hole. (`seek` is refused until playback started.)
    // The read parks; the engine searches and, once its round settled,
    // reports the hole.
    seek_when_taken(&mpv, &rig, &seeks, gap_time(gap.start) - 5.0);
    let stuck = stalled(&mpv);
    eprintln!("[e2e] stalled at {stuck:.2}s: {:?}", Moment::from_player(&mpv, load, seeks.lock().viewer_seeks()).stall);
    let event = rig.wait_hole(missing);
    assert_eq!((event.gap_start, event.gap_end), (gap.start, gap.end), "the hole is exactly the missing piece");
    assert_eq!(rig.a.open_hole(event.reader, event.at), Some(gap.clone()), "still a hole, and the read still parked there");

    // 2. Stuck at the gap: the offer. The viewer pauses there: it is
    // withdrawn, a click on it moves nothing, and none is made while paused.
    let mut skipper = Skipper::default();
    skipper.report(event.clone());
    let first = offered(&mpv, &rig, &seeks, load, &mut skipper);
    mpv.set_property("pause", "yes").unwrap();
    skipper.click(first);
    assert_eq!(look(&mpv, &rig, &seeks, load, &mut skipper), vec![Did::Withdrawn], "paused by the viewer");
    let held_from = Instant::now();
    while held_from.elapsed() < HOLD_PROOF {
        let did = look(&mpv, &rig, &seeks, load, &mut skipper);
        assert!(did.is_empty(), "paused by the viewer: {did:?}");
        std::thread::sleep(SKIP_POLL);
    }
    mpv.set_property("pause", "no").unwrap();

    // 3. Playing again and still stuck: offered again, and for as long as
    // nobody clicks the player is not moved and the one offer stands.
    let id = offered(&mpv, &rig, &seeks, load, &mut skipper);
    assert_ne!(id, first, "an offer of its own");
    let stands_from = Instant::now();
    while stands_from.elapsed() < OFFER_STANDS {
        let did = look(&mpv, &rig, &seeks, load, &mut skipper);
        assert!(did.is_empty(), "unasked, {:?} into the offer: {did:?}", stands_from.elapsed());
        std::thread::sleep(SKIP_POLL);
    }
    let still_at = num(&mpv, "time-pos");
    eprintln!("[e2e] {name}: the offer stood {:?}, playback at {still_at:?} (stalled at {stuck:.2}s)", stands_from.elapsed());
    assert!(still_at.is_some_and(|t| (t - stuck).abs() < PLAYING_PROOF), "playback is where it stalled ({still_at:?})");

    // 4. The click: the landing, a seek while the
    // read is parked (the same call as the viewer's own seek). A landing
    // whose keyframe still lies in the gap (hole.mp4: the 32 s keyframe
    // starts inside it) is stuck there and stepped on from; every landing
    // is such a seek while parked.
    skipper.click(id);
    let (_, keys) = packets(&format!("{name}.packets.csv"));
    let first_keyframe_after = keys.iter().find(|(_, p)| *p >= gap.end).expect("a keyframe after the gap").0;
    let mut landings: Vec<(f64, usize, Instant)> = Vec::new();
    let mut notice = None;
    let mut resumed = None;
    let mut stood_in = Instant::now();
    let started = Instant::now();
    while resumed.is_none() || notice.is_none() {
        rig.stand_in_for_the_dht(&mut stood_in);
        for d in look(&mpv, &rig, &seeks, load, &mut skipper) {
            eprintln!("[e2e] {name}: +{:.1}s {d:?} (time-pos {:?})", started.elapsed().as_secs_f64(), num(&mpv, "time-pos"));
            match d {
                Did::Seek { target, released } => landings.push((target, released, Instant::now())),
                Did::Notice { skipped } => notice = Some((skipped, num(&mpv, "time-pos"), landings.len())),
                other => panic!("[e2e] {name}: {other:?} after landings {landings:?}"),
            }
        }
        if let (None, Some(&(target, _, at))) = (resumed, landings.last()) {
            let playing_past = num(&mpv, "time-pos").is_some_and(|t| t >= target + PLAYING_PROOF) && mpv.get_property_string("seeking").as_deref() == Some("no");
            if playing_past {
                resumed = Some(at.elapsed());
            }
        }
        assert!(started.elapsed() < HANG + STEPPED_WATCH, "[e2e] {name}: no resumed skip within {:?}: landings {landings:?}", HANG + STEPPED_WATCH);
        std::thread::sleep(Duration::from_millis(10));
    }
    let (skipped, shown_at, shown_after) = notice.unwrap();
    let took = resumed.unwrap();
    let &(target, _, _) = landings.last().unwrap();
    let past = target - first_keyframe_after;
    let bound = LANDING_MARGIN_SECS + HOLE_KEYFRAME_SECS;
    eprintln!(
        "[e2e] {name}: skipped {skipped:.1}s ({stuck:.2}s -> {target:.2}s) in {} landing(s) {:?}; the first released {} parked read(s); the last played past target + {PLAYING_PROOF}s after {took:?}; notice at time-pos {shown_at:?}; {past:.2}s past the first keyframe after the gap ({first_keyframe_after}s, bound {bound}s)",
        landings.len(),
        landings.iter().map(|l| l.0).collect::<Vec<_>>(),
        landings[0].1,
    );
    assert_eq!(landings[0].1, 1, "the player's one parked read");
    assert!(took < PROMPT + Duration::from_secs_f64(PLAYING_PROOF), "the last landing, a seek while parked, plays at once ({took:?})");
    assert_eq!(shown_after, landings.len(), "the notice after the last landing");
    assert!(shown_at.is_some_and(|t| t >= target), "the notice once playback is past the landing ({shown_at:?})");
    assert!(past >= 0.0, "the landing is past the gap");
    assert!(past <= bound, "the landing is past the first keyframe after the gap by at most the margin and one keyframe interval: {past:.2}s");
    let at = num(&mpv, "time-pos").unwrap();
    until("playback goes on after the skip", HANG, || num(&mpv, "time-pos").is_some_and(|t| t > at + 1.0));
    assert_eq!(rig.a.open_hole(event.reader, event.at), None, "the read moved on: the old report is stale");
    assert!(!rig.had(missing), "the missing piece is never marked as had");

    drop(mpv);
    rig.finish();
}

/// Fixed 2026-12-26: a seek past a gap whose keyframe lies just before that
/// gap, within what mpv's stream buffer (128 KiB) still holds, and the next
/// keyframe past the seek's target. The demuxer runs it with no seek of the
/// stream, reads on from the keyframe and meets the gap again: that read is
/// the seek's own and waits for its piece. It used to be released (mpv says
/// `seeking` all the while), and mpv took the read error, with no seek queued
/// behind it, for the end of the file. Now the viewer's own seek waits at the
/// gap, a click's landing is given up on, and the next seek plays.
#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole-g240.mkv and hole-g240.mkv.packets.csv (commands: hole_skip::test_media)"]
fn a_seek_past_the_gap_from_a_keyframe_in_mpvs_buffer_waits_at_the_gap() {
    init_tracing();
    const PIECE: usize = 32 * 1024;
    let data = std::fs::read(test_media::path("hole-g240.mkv")).unwrap();
    let (_, keys) = packets("hole-g240.mkv.packets.csv");
    let key = keyframe_from(&keys, 29.9);
    // The second piece after the keyframe's: the keyframe itself is had.
    let missing = key.1 as usize / PIECE + 2;
    for click in [false, true] {
        let mut rig = Rig::new(&format!("in-buffer-{click}"), "hole-g240.mkv", &data, PIECE, missing..missing + 1);
        let (mpv, seeks) = player(&rig, &crate::stream_cb::format_url(&rig.ih, 0), &[]);
        let load = 1;
        seek_when_taken(&mpv, &rig, &seeks, key.0 - 4.0);
        let stuck = stalled(&mpv);
        assert!(stuck < key.0, "stuck before the keyframe is shown: {stuck:.2}s");
        // What came before the seek under test.
        while !matches!(mpv.wait_event(0.0), MpvEvent::Empty) {}
        let demuxer_ran = || demuxer_seeks(mpv.get_property_string("demuxer-cache-state").as_deref());
        let ran = demuxer_ran().expect("mpv counts its demuxer's seeks");
        rig.a.mark_player_seeks(&rig.ih, 0);
        let mut skipper = Skipper::default();
        let target = if click {
            skipper.report(rig.wait_hole(missing));
            let id = offered(&mpv, &rig, &seeks, load, &mut skipper);
            skipper.click(id);
            match look(&mpv, &rig, &seeks, load, &mut skipper).as_slice() {
                [Did::Seek { target, .. }] => *target,
                other => panic!("the click's landing: {other:?}"),
            }
        } else {
            let target = stuck + LANDING_MARGIN_SECS;
            seeks.seek(&mpv, Some(&rig.a), target).unwrap();
            target
        };
        let sought = Instant::now();
        let mut ended = None;
        let mut watch = |what: &str, watched: Duration| {
            let from = Instant::now();
            while from.elapsed() < watched {
                if let MpvEvent::EndFile { reason, .. } = mpv.wait_event(0.01) {
                    ended = Some(reason);
                }
                assert_eq!(ended, None, "click {click}: the file ended {:?} after the seek ({what})", sought.elapsed());
            }
        };
        watch("the seek", PARK_WATCH);
        let (now_ran, sought_to, seeking) = (demuxer_ran(), rig.a.lowest_player_seek(&rig.ih, 0), mpv.get_property_string("seeking"));
        eprintln!(
            "[buffer] click {click}: keyframe {:.2}s, {} bytes before the gap; stalled at {stuck:.2}s, seek to {target:.2}s; the file goes on after {:?}; demuxer seeks {ran} -> {now_ran:?}, stream seek to {sought_to:?}, seeking {seeking:?}",
            key.0,
            missing * PIECE - key.1 as usize,
            sought.elapsed()
        );
        assert_eq!((now_ran, sought_to), (Some(ran + 1), None), "the demuxer ran the seek, from mpv's buffer (the case under test)");
        assert_eq!(seeking.as_deref(), Some("yes"), "the seek waits for the gap's data");
        if click {
            let gave_up = loop {
                match look(&mpv, &rig, &seeks, load, &mut skipper).as_slice() {
                    [] => {}
                    [Did::GaveUp { back_to }] => break *back_to,
                    other => panic!("the landing is given up on: {other:?}"),
                }
                watch("until the landing is given up on", SKIP_POLL);
                assert!(sought.elapsed() < HANG, "the landing is given up on within {HANG:?}");
            };
            eprintln!("[buffer] the landing was given up on after {:?}, back to {gave_up:.2}s", sought.elapsed());
            watch("the seek back", HOLD_PROOF);
        }
        // The player is not dead: the viewer's next seek plays.
        let back = key.0 - 6.0;
        let released = seeks.seek(&mpv, Some(&rig.a), back).unwrap();
        let took = until("the next seek plays", HANG, || num(&mpv, "time-pos").is_some_and(|t| t >= back + PLAYING_PROOF && t < stuck - 1.0));
        eprintln!("[buffer] click {click}: the next seek, back to {back:.1}s, released {released}, playing after {took:?}");
        if !click {
            assert_eq!(released, 1, "the seek was waiting in one read, parked at the gap");
        }
        drop(mpv);
        rig.finish();
    }
}

/// How long the seek above is watched for the file's end: well over the
/// 0.5 s in which the bug showed after the release, which itself may come
/// JUMP_GRACE (5 s) after the reader's last jump.
const PARK_WATCH: Duration = Duration::from_secs(9);
/// The video packets of a test file and its keyframes (seconds, byte), from
/// its ffprobe packet list `csv` (see `hole_skip::test_media`).
fn packets(csv: &str) -> (Vec<(f64, u64)>, Vec<(f64, u64)>) {
    let text = std::fs::read_to_string(test_media::path(csv)).unwrap();
    let mut all = Vec::new();
    let mut keys = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let mut f = line.split(',');
        let (Some(t), Some(pos), Some(flags)) = (f.next(), f.next(), f.next()) else { panic!("{csv}: {line:?}") };
        let (t, pos): (f64, u64) = (t.parse().unwrap(), pos.parse().unwrap());
        all.push((t, pos));
        if flags.starts_with('K') {
            keys.push((t, pos));
        }
    }
    (all, keys)
}

/// What a skip over a VBR gap came to.
#[derive(Debug)]
struct VbrSkip {
    /// The earliest time the gap hides (video packets at or past its start).
    gap_start: f64,
    /// The first keyframe after the gap: the earliest playable spot past it.
    first_keyframe_after: f64,
    stalled_at: f64,
    landings: Vec<f64>,
    /// When playback was first seen playing past the gap, since the first
    /// landing; and the notice, with the clock it was shown at.
    resumed_after: Option<Duration>,
    notice: Option<(f64, Option<f64>, Duration)>,
}

/// vbr.mkv's pieces in the tests below.
const VBR_PIECE: usize = 512 * 1024;

/// How often the rig gives A's search a new tracker ([`Rig::stand_in_for_the_dht`]):
/// well under `MIN_SEARCH_INTERVAL` (20 s), so every search round the engine
/// asks for finds one.
const DHT_STAND_IN: Duration = Duration::from_secs(5);

/// The first keyframe of vbr.mkv at or after `secs`: seconds, byte.
fn keyframe_from(keys: &[(f64, u64)], secs: f64) -> (f64, u64) {
    *keys.iter().find(|(t, _)| *t >= secs).expect("a keyframe")
}

/// Play vbr.mkv (pieces of [`VBR_PIECE`]) into a gap of the pieces `pick`
/// chooses from its keyframes, let the skipper do its work for `watch`
/// after the first landing, and say what happened.
fn run_vbr(tag: &str, pick: impl Fn(&[(f64, u64)]) -> std::ops::Range<usize>, watch: Duration) -> VbrSkip {
    init_tracing();
    const PIECE: usize = VBR_PIECE;
    let data = std::fs::read(test_media::path("vbr.mkv")).unwrap();
    let (packets, keys) = packets("vbr.packets.csv");
    let missing = pick(&keys);
    let gap = (missing.start * PIECE) as u64..((missing.end * PIECE) as u64).min(data.len() as u64);
    let gap_start = packets.iter().filter(|(_, p)| *p >= gap.start).map(|(t, _)| *t).fold(f64::INFINITY, f64::min);
    let first_keyframe_after = keys.iter().find(|(_, p)| *p >= gap.end).expect("a keyframe after the gap").0;
    eprintln!("[vbr {tag}] pieces {missing:?} missing: bytes {gap:?}, video {gap_start:.2}s on, the first keyframe after it at {first_keyframe_after:.2}s");
    let mut rig = Rig::new(&format!("vbr-{tag}"), "vbr.mkv", &data, PIECE, missing.clone());
    let (mpv, seeks) = player(&rig, &crate::stream_cb::format_url(&rig.ih, 0), &[]);
    let load = 1;
    seek_when_taken(&mpv, &rig, &seeks, gap_start - 4.0);
    let stalled_at = stalled(&mpv);
    eprintln!(
        "[vbr {tag}] stalled at {stalled_at:.2}s: {:?}; video-bitrate {:?} audio-bitrate {:?}",
        Moment::from_player(&mpv, load, seeks.lock().viewer_seeks()).stall,
        num(&mpv, "video-bitrate"),
        num(&mpv, "audio-bitrate")
    );
    let event = rig.wait_hole(missing.start);
    let mut skipper = Skipper::default();
    skipper.report(event);
    // The viewer clicks at once.
    let id = offered(&mpv, &rig, &seeks, load, &mut skipper);
    skipper.click(id);
    let mut out = VbrSkip { gap_start, first_keyframe_after, stalled_at, landings: Vec::new(), resumed_after: None, notice: None };
    let mut first_landing = None;
    let started = Instant::now();
    let mut stood_in = Instant::now();
    loop {
        rig.stand_in_for_the_dht(&mut stood_in);
        for did in look(&mpv, &rig, &seeks, load, &mut skipper) {
            eprintln!(
                "[vbr {tag}] +{:.1}s {did:?} (time-pos {:?}, video-bitrate {:?}, lowest seek {:?})",
                started.elapsed().as_secs_f64(),
                num(&mpv, "time-pos"),
                num(&mpv, "video-bitrate"),
                rig.a.lowest_player_seek(&rig.ih, 0)
            );
            match did {
                Did::Seek { target, .. } => {
                    out.landings.push(target);
                    first_landing.get_or_insert_with(Instant::now);
                }
                Did::Notice { skipped } => {
                    out.notice = Some((skipped, num(&mpv, "time-pos"), first_landing.map_or(Duration::ZERO, |t| t.elapsed())))
                }
                other => panic!("[vbr {tag}] {other:?} after landings {:?}", out.landings),
            }
        }
        let playing_past = num(&mpv, "time-pos").is_some_and(|t| t > first_keyframe_after + PLAYING_PROOF)
            && mpv.get_property_string("seeking").as_deref() == Some("no");
        if let (true, None, Some(t)) = (playing_past, out.resumed_after, first_landing) {
            out.resumed_after = Some(t.elapsed());
        }
        if first_landing.is_some_and(|t| t.elapsed() > watch) || (out.resumed_after.is_some() && out.notice.is_some()) {
            break;
        }
        assert!(started.elapsed() < HANG + watch, "[vbr {tag}] no landing within {HANG:?}");
        std::thread::sleep(SKIP_POLL);
    }
    eprintln!("[vbr {tag}] {out:?}; at the end time-pos {:?} seeking {:?}", num(&mpv, "time-pos"), mpv.get_property_string("seeking"));
    drop(mpv);
    rig.finish();
    out
}

/// Review round 3, F3: a gap in a part of the file whose bitrate is far
/// above the file's average (vbr.mkv's 8 Mb/s noise, against about 3 Mb/s
/// on average). Converted at the average, its bytes stand for more time than
/// they hold, and the landing skips watchable video. Converted at the
/// playing bitrate, it errs short: the landing is past the first keyframe
/// after the gap by no more than the margin. The gap is the two pieces just
/// before the one holding the 36 s keyframe, so that keyframe is the first
/// playable spot after it, under half a second past its end.
#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with vbr.mkv and vbr.packets.csv (commands: hole_skip::test_media)"]
fn a_gap_in_a_dense_part_skips_no_more_than_the_margin_past_it() {
    let out = run_vbr("dense", dense_gap, Duration::from_secs(30));
    let landed = *out.landings.last().expect("a landing");
    let past = landed - out.first_keyframe_after;
    eprintln!(
        "[vbr dense] stalled at {:.2}s, landed at {landed:.2}s: {past:.2}s past the first keyframe after the gap ({:.2}s of gap)",
        out.stalled_at,
        out.first_keyframe_after - out.gap_start
    );
    assert!(out.resumed_after.is_some(), "playback resumes past the gap: {out:?}");
    assert!(past <= LANDING_MARGIN_SECS + 0.25, "watchable video skipped past the gap: {past:.2}s (margin {LANDING_MARGIN_SECS}s)");
}

/// The dense case's gap: the two pieces just before the one holding the
/// 36 s keyframe.
fn dense_gap(keys: &[(f64, u64)]) -> std::ops::Range<usize> {
    let holding = keyframe_from(keys, 36.0).1 as usize / VBR_PIECE;
    holding - 2..holding
}

/// The sparse case's gap: the piece holding the 46 s keyframe, the first
/// after the dense part; it runs on into the sparse part for seconds.
fn sparse_gap(keys: &[(f64, u64)]) -> std::ops::Range<usize> {
    let holding = keyframe_from(keys, 45.0).1 as usize / VBR_PIECE;
    holding..holding + 1
}

/// The gap at the start of the dense part (25 s on), with the stall still in
/// the sparse part: from the piece after the one holding the 24 s keyframe to
/// the one holding the 30 s keyframe, about 4 s of video.
fn dense_gap_after_a_sparse_stall(keys: &[(f64, u64)]) -> std::ops::Range<usize> {
    let holding = |secs: f64| keyframe_from(keys, secs).1 as usize / VBR_PIECE;
    holding(23.9) + 1..holding(29.9)
}

/// Review round 6, F2: the gap is denser than both the file's average and
/// the bitrate playing at the stall, so the first landing is long. The
/// engine sees where its read starts, and it is stepped back: playback
/// resumes past the first keyframe after the gap by at most the margin and
/// one keyframe interval.
#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with vbr.mkv and vbr.packets.csv (commands: hole_skip::test_media)"]
fn a_landing_past_a_gap_denser_than_the_stall_is_stepped_back() {
    let out = run_vbr("sparse-dense", dense_gap_after_a_sparse_stall, Duration::from_secs(120));
    let first = *out.landings.first().expect("a landing");
    let last = *out.landings.last().unwrap();
    let past = last - out.first_keyframe_after;
    let bound = LANDING_MARGIN_SECS + VBR_KEYFRAME_SECS;
    eprintln!(
        "[vbr sparse-dense] stalled at {:.2}s, landings {:?}, the first keyframe after the gap {:.2}s: the last {past:.2}s past it (bound {bound}s)",
        out.stalled_at, out.landings, out.first_keyframe_after
    );
    assert!(first - out.first_keyframe_after > bound, "the first landing is long (the case under test): {first:.2}s");
    assert!(out.notice.is_some(), "playback resumes past the gap: {out:?}");
    assert!((0.0..=bound).contains(&past), "watchable video skipped past the gap: {past:.2}s");
}

/// vbr.mkv's keyframe interval (`-g 48 -keyint_min 48 -sc_threshold 0` at
/// 24 frames a second, see `hole_skip::test_media`).
const VBR_KEYFRAME_SECS: f64 = 2.0;

/// Review round 3, F2, and round 4, B2: a gap from the dense part into the
/// sparse part after it (vbr.mkv's 8 Mb/s noise, then 0.5 Mb/s).
/// Converted at the playing bitrate its bytes stand for
/// far less time than they hold, so the first landing falls inside the gap:
/// mpv stays in its seek. The skipper sees the landing stuck and steps on
/// from it until playback runs past the gap; the notice is shown only then.
/// The steps err short: the last landing is past the first keyframe after
/// the gap by at most the margin and one keyframe interval (the bound holds
/// while the gap's bitrate is at most the rate the landings convert at, here
/// the playing 8 Mb/s against the sparse 0.5 Mb/s).
#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with vbr.mkv and vbr.packets.csv (commands: hole_skip::test_media)"]
fn a_short_landing_is_stepped_on_until_playback_runs_past_the_gap() {
    let out = run_vbr("sparse", sparse_gap, Duration::from_secs(400));
    let first = *out.landings.first().expect("a landing");
    eprintln!("[vbr sparse] landings {:?}; the first keyframe after the gap {:.2}s", out.landings, out.first_keyframe_after);
    assert!(first < out.first_keyframe_after, "the first landing fell short, inside the gap (the case under test): {first:.2}s");
    let resumed = out.resumed_after.expect("playback resumes past the gap");
    let (skipped, shown_at, shown_after) = out.notice.expect("the notice");
    eprintln!("[vbr sparse] resumed {resumed:?} after the first landing; notice \"skipped {skipped:.1}s\" at time-pos {shown_at:?}, {shown_after:?} after it");
    assert!(shown_after >= resumed.saturating_sub(SKIP_POLL), "the notice only once playback runs past the gap");
    let last = *out.landings.last().unwrap();
    let past = last - out.first_keyframe_after;
    let bound = LANDING_MARGIN_SECS + VBR_KEYFRAME_SECS;
    eprintln!("[vbr sparse] the last landing {past:.2}s past the first keyframe after the gap (bound {bound}s)");
    assert!(past >= 0.0, "the last landing is past the gap");
    assert!(past <= bound, "the steps land past the gap by at most the margin and one keyframe interval: {past:.2}s");
}

/// The Matroska Cues element's id.
const CUES_ID: [u8; 4] = [0x1C, 0x53, 0xBB, 0x6B];

/// Review round 2, N6: does a quick second seek release mpv's read of the
/// MKV index (Cues, at the end of the file) on a torrent whose end has not
/// arrived yet? The seeder lacks every piece from the Cues on, so a read of
/// them parks until a second seeder with the whole file joins, a second
/// after the second seek. The engine's debug log (to stderr) names the
/// offset of every release; mpv's own log goes to `RILLIO_N6_MPV_LOG` when
/// set.
#[test]
#[ignore = "measurement: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole.mkv (commands: hole_skip::test_media)"]
fn measure_a_quick_double_seek_before_the_index_arrived() {
    init_tracing();
    const PIECE: usize = 256 * 1024;
    let data = std::fs::read(test_media::path("hole.mkv")).unwrap();
    let pieces = data.len().div_ceil(PIECE);
    // The last match: the element itself (the SeekHead near the start names
    // its id too).
    let cues_at = data.windows(CUES_ID.len()).rposition(|w| w == CUES_ID).expect("hole.mkv has Cues");
    let first_missing = cues_at / PIECE;
    eprintln!("[n6] {} bytes, {pieces} pieces; Cues at byte {cues_at} (piece {first_missing}); the seeder lacks pieces {first_missing}..{pieces}", data.len());
    let mut rig = Rig::new("n6", "hole.mkv", &data, PIECE, first_missing..pieces);
    let mut extra = Vec::new();
    let log = std::env::var("RILLIO_N6_MPV_LOG").ok();
    if let Some(log) = &log {
        extra.push(("log-file", log.as_str()));
        extra.push(("msg-level", "all=debug"));
    }
    let (mpv, seeks) = player(&rig, &crate::stream_cb::format_url(&rig.ih, 0), &extra);
    let duration = num(&mpv, "duration").unwrap();
    until("playback starts", HANG, || num(&mpv, "time-pos").is_some_and(|t| t > 0.5));

    // Two seeks in quick succession, as a viewer clicking twice.
    let (first, second) = (duration * 0.5, duration * 0.6);
    let r1 = seeks.seek(&mpv, Some(&rig.a), first).unwrap();
    eprintln!("[n6] seek 1 to {first:.1}s released {r1} parked read(s)");
    std::thread::sleep(Duration::from_millis(150));
    let r2 = seeks.seek(&mpv, Some(&rig.a), second).unwrap();
    eprintln!("[n6] seek 2 to {second:.1}s, 150 ms later, released {r2} parked read(s)");
    let started = Instant::now();
    // A second seeder, with the whole file, a second later: the index
    // arrives, as it does on a working swarm.
    std::thread::sleep(Duration::from_secs(1));
    rig.add_seeder("n6c", &data);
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
    rig.finish();
}
