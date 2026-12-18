//! End to end (see the declaration in hole_skip.rs): a real engine (A), a
//! loopback seeder missing pieces (B), the production libmpv playing CPU
//! only and muted, and hole_skip's seek and skipper, driven the way the
//! shell's skipper thread drives them.

use super::*;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use librqbit::{AddTorrent, AddTorrentOptions};
use librqbit_sha1_wrapper::{ISha1, Sha1};
use rillio_streaming_server::engine::{write_torrent_settings, EngineEnv, Pick};
use rillio_streaming_server::holes::{PlayerReader, Role, DIALS_PATIENCE, SEARCH_SETTLE};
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
/// How long past the verdict's due time (SEARCH_SETTLE + DIALS_PATIENCE
/// after a park) a test watches for a report that must not lead anywhere:
/// the verdict is re-made every WATCH_TICK, so a few ticks would do; twenty
/// seconds also covers a slow machine.
const VERDICT_SLACK: Duration = Duration::from_secs(20);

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

/// Wait until playback is stuck: the clock still for a second.
fn stalled(mpv: &Mpv) -> f64 {
    let mut last = (f64::NAN, Instant::now());
    until("playback stalls", HANG, || {
        let t = num(mpv, "time-pos").unwrap_or(f64::NAN);
        if (t - last.0).abs() > 0.01 || last.0.is_nan() {
            last = (t, Instant::now());
        }
        last.1.elapsed() > Duration::from_secs(1)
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
    Seek { target: f64, released: usize },
    Notice { skipped: f64 },
    GaveUp { back_to: f64 },
}

/// The engine with the file's index hidden: what the skipper has for a
/// file whose index is not here (or a container without one).
struct NoIndex<'a>(EngineSwarm<'a>);

impl Swarm for NoIndex<'_> {
    fn open_hole(&self, event: &HoleEvent) -> Option<std::ops::Range<u64>> {
        self.0.open_hole(event)
    }

    fn player_hole(&self, info_hash: &str, file_idx: usize) -> Option<rillio_streaming_server::holes::ParkedHole> {
        self.0.player_hole(info_hash, file_idx)
    }

    fn keyframe_from(&self, _: &str, _: usize, _: u64) -> Option<f64> {
        None
    }
}

/// Where the file's keyframes come from in a test.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Index {
    /// The file's own index, as the shell reads it.
    Read,
    /// Hidden: the skipper steps by what its landings measure.
    Hidden,
}

/// One look of the skipper: the shell's own ([`super::look`]), its index
/// hidden when `index` says so.
fn look(mpv: &Mpv, rig: &Rig, seeks: &mut Seeks, load: u64, skipper: &mut Skipper, index: Index) -> Vec<Did> {
    let swarm = EngineSwarm { engine: &rig.a, runtime: rig.rt.handle() };
    let looked = match index {
        Index::Read => super::look_with(mpv, &rig.a, &swarm, seeks, load, skipper),
        Index::Hidden => super::look_with(mpv, &rig.a, &NoIndex(swarm), seeks, load, skipper),
    };
    match looked {
        Looked::Nothing => Vec::new(),
        Looked::Landed { target, released } => vec![Did::Seek { target, released }],
        Looked::Skipped { skipped } => vec![Did::Notice { skipped }],
        Looked::GaveUp { back_to } => vec![Did::GaveUp { back_to }],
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

    /// The next hole report, showing what the engine sees while it waits.
    fn wait_hole(&mut self, missing: usize) -> HoleEvent {
        let started = Instant::now();
        loop {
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

/// The player, as the shell builds it, CPU only, muted, no window, with its
/// seeks (load 1, from the start).
fn player(rig: &Rig, url: &str, extra: &[(&str, &str)]) -> (Mpv, Seeks) {
    let mpv = Mpv::load(&test_media::libmpv()).expect("load libmpv");
    crate::stream_cb::register(&mpv, crate::stream_cb::EngineSources::new(rig.a.clone(), rig.rt.handle().clone())).unwrap();
    for (k, v) in [("vo", "null"), ("ao", "null"), ("hwdec", "no"), ("idle", "yes"), ("config", "no"), ("terminal", "no")] {
        mpv.set_option(k, v).unwrap();
    }
    for (k, v) in extra {
        mpv.set_option(k, v).unwrap();
    }
    mpv.initialize().unwrap();
    mpv.command(&["loadfile", url]).unwrap();
    let mut seeks = Seeks::default();
    seeks.loaded(1, None);
    until("mpv opens the file", HANG, || num(&mpv, "duration").is_some_and(|d| d > 1.0));
    (mpv, seeks)
}

/// The viewer's seek to `target`, once mpv takes one (it refuses a seek until
/// playback started).
fn seek_when_taken(mpv: &Mpv, rig: &Rig, seeks: &mut Seeks, load: u64, target: f64) -> usize {
    let mut released = 0;
    until("mpv takes the seek", HANG, || match seeks.seek(mpv, Some(&rig.a), load, target) {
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
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole.mkv (commands: hole_skip::test_media)"]
fn a_seek_while_parked_plays_at_once_and_the_hole_is_skipped_only_when_stuck_at_it() {
    run_main("hole.mkv");
}

/// The same on MP4 (review round 4, B2): the landing comes from its sample
/// tables (stss, stco, stsc, stts) rather than Matroska Cues.
#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole.mp4 (commands: hole_skip::test_media)"]
fn the_hole_in_an_mp4_is_skipped_to_its_indexed_keyframe() {
    run_main("hole.mp4");
}

fn run_main(name: &str) {
    init_tracing();
    const PIECE: usize = 256 * 1024;
    let data = std::fs::read(test_media::path(name)).unwrap();
    let pieces = data.len().div_ceil(PIECE);
    let missing = pieces / 2;
    let mut rig = Rig::new(&format!("main-{}", name.replace('.', "-")), name, &data, PIECE, missing..missing + 1);
    let (mpv, mut seeks) = player(&rig, &crate::stream_cb::format_url(&rig.ih, 0), &[]);
    let load = 1;
    let duration = num(&mpv, "duration").unwrap();
    let gap = (missing * PIECE) as u64..((missing + 1) * PIECE) as u64;
    let file_len = rig.file_len;
    let gap_time = |byte: u64| byte as f64 / file_len as f64 * duration;
    eprintln!("[e2e] {pieces} pieces of {PIECE}, piece {missing} missing: bytes {gap:?}, about {:.1}s..{:.1}s of {duration:.1}s", gap_time(gap.start), gap_time(gap.end));

    // 1. Play into the hole. (`seek` is refused until playback started.)
    // The read parks; the engine searches and, once its round settled,
    // reports the hole.
    seek_when_taken(&mpv, &rig, &mut seeks, load, gap_time(gap.start) - 5.0);
    let stuck = stalled(&mpv);
    eprintln!("[e2e] stalled at {stuck:.2}s: {:?}", Stall::from_player(&mpv));
    let event = rig.wait_hole(missing);
    assert_eq!((event.gap_start, event.gap_end), (gap.start, gap.end), "the hole is exactly the missing piece");
    assert_eq!(rig.a.open_hole(event.reader, event.at), Some(gap.clone()), "still a hole, and the read still parked there");

    // 2. The viewer has paused at the gap: the skipper holds the report.
    let mut skipper = Skipper::default();
    skipper.report(event.clone());
    mpv.set_property("pause", "yes").unwrap();
    let held_from = Instant::now();
    while held_from.elapsed() < HOLD_PROOF {
        let did = look(&mpv, &rig, &mut seeks, load, &mut skipper, Index::Read);
        assert!(did.is_empty(), "paused by the viewer: {did:?}");
        std::thread::sleep(SKIP_POLL);
    }
    mpv.set_property("pause", "no").unwrap();

    // 3. Playing again and stuck at the gap: the skip, a seek while the read
    // is parked (the same call as the viewer's own seek).
    let mut did = Vec::new();
    until("the skipper seeks once playback is stuck again", HANG, || {
        did = look(&mpv, &rig, &mut seeks, load, &mut skipper, Index::Read);
        !did.is_empty()
    });
    let started = Instant::now();
    let Some(&Did::Seek { target, released }) = did.first() else { panic!("the skipper did not seek: {did:?}") };
    let keyframe = rig.rt.block_on(rig.a.keyframe_from(&rig.ih, 0, gap.end)).expect("the file's index names a keyframe past the gap");
    eprintln!("[e2e] {name}: the index's first keyframe past the gap: {keyframe:?}; landing at {target:.3}s");
    assert!((target - (keyframe.secs + ON_KEYFRAME_SECS)).abs() < 1e-3, "the landing is the index's keyframe ({keyframe:?}): {target:.3}s");
    assert!(!did.iter().any(|d| matches!(d, Did::Notice { .. })), "no notice before playback is past the gap: {did:?}");
    let mut notice = None;
    let took = until("the skip plays past the hole", HANG, || {
        for d in look(&mpv, &rig, &mut seeks, load, &mut skipper, Index::Read) {
            if let Did::Notice { skipped } = d {
                notice = Some((skipped, num(&mpv, "time-pos")));
            }
        }
        num(&mpv, "time-pos").is_some_and(|t| t >= target + PLAYING_PROOF)
    });
    until("the notice, once playback is past the gap", HANG, || {
        for d in look(&mpv, &rig, &mut seeks, load, &mut skipper, Index::Read) {
            if let Did::Notice { skipped } = d {
                notice = Some((skipped, num(&mpv, "time-pos")));
            }
        }
        notice.is_some()
    });
    let (skipped, shown_at) = notice.unwrap();
    eprintln!(
        "[e2e] skipped {skipped:.1}s ({stuck:.2}s -> {target:.2}s) while parked: released {released} parked read(s), the clock past target + {PLAYING_PROOF}s after {took:?} [{:?} since the call]; notice at time-pos {shown_at:?}",
        started.elapsed()
    );
    assert_eq!(released, 1, "the player's one parked read");
    assert!(took < PROMPT + Duration::from_secs_f64(PLAYING_PROOF), "a seek while parked plays at once ({took:?})");
    assert!(shown_at.is_some_and(|t| t >= target), "the notice once playback is past the landing ({shown_at:?})");
    assert!(target > gap_time(gap.end), "the landing is past the gap");
    let gap_secs = gap_time(gap.end) - gap_time(gap.start);
    // The read is parked at the gap's start, so the skip is what the demuxer
    // still held (STALL_AT_GAP_SECS at most), the gap (at the average bitrate)
    // and the margin.
    let bound = STALL_AT_GAP_SECS + gap_secs + LANDING_MARGIN_SECS;
    assert!(skipped <= bound + 1e-6, "the skip is the gap's length past the stall: {skipped:.2}s, bound {bound:.2}s");
    let at = num(&mpv, "time-pos").unwrap();
    until("playback goes on after the skip", HANG, || num(&mpv, "time-pos").is_some_and(|t| t > at + 1.0));
    assert_eq!(rig.a.open_hole(event.reader, event.at), None, "the read moved on: the old report is stale");
    assert!(!rig.had(missing), "the missing piece is never marked as had");

    drop(mpv);
    rig.finish();
}

/// Which transport the player reads through.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Transport {
    Rillio,
    Http,
}

/// Review round 3, F1: the read is parked at the gap G, its verdict not in
/// yet, and the viewer seeks back into an older cached range that ends at R,
/// before G. mpv answers that seek from its cache (no release), plays to R
/// and waits there for data: the demuxer thread that would read past R is
/// the one parked at G. Then the report for G comes. Skipping from R would
/// skip downloaded video with "no peer has this part".
///
/// The older range ends at R because the player's read-ahead is held to a
/// few seconds here (`cache-secs`); in the app it ends where the download
/// was when the viewer seeked away. Same ranges, same parked read.
///
/// The seek ahead lands `lead` seconds before the gap. Review round 4, B1:
/// one second before it (hole.mkv has a keyframe every 2 s), the range read
/// into holds no complete GOP, so mpv does not list it among its seekable
/// ranges at all.
fn run_cached_range(transport: Transport, lead: f64) {
    init_tracing();
    const PIECE: usize = 256 * 1024;
    let data = std::fs::read(test_media::path("hole.mkv")).unwrap();
    let pieces = data.len().div_ceil(PIECE);
    // About two thirds in: room for an older range well before it.
    let missing = pieces * 2 / 3;
    let mut rig = Rig::new(&format!("{transport:?}").to_lowercase(), "hole.mkv", &data, PIECE, missing..missing + 1);
    let url = match transport {
        Transport::Rillio => crate::stream_cb::format_url(&rig.ih, 0),
        Transport::Http => rig.http_url(),
    };
    // network-timeout: an HTTP read parked past mpv's default (60 s) is not
    // what is measured here.
    let (mpv, mut seeks) = player(&rig, &url, &[("cache-secs", "3"), ("network-timeout", "600")]);
    let load = 1;
    let duration = num(&mpv, "duration").unwrap();
    let gap = (missing * PIECE) as u64..((missing + 1) * PIECE) as u64;
    let gap_start = gap.start as f64 / rig.file_len as f64 * duration;
    eprintln!("[f1 {transport:?}] cache {:?}; piece {missing} missing, about {gap_start:.1}s", mpv.get_property_string("cache"));
    let mut most_ranges = 0usize;
    let mut count_ranges = |mpv: &Mpv| {
        let n = mpv
            .get_property_string("demuxer-cache-state")
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| v["seekable-ranges"].as_array().map(Vec::len))
            .unwrap_or(0);
        most_ranges = most_ranges.max(n);
    };

    // An older range from the start: play a few seconds.
    until("playback runs", HANG, || num(&mpv, "time-pos").is_some_and(|t| t > 5.0));
    count_ranges(&mpv);
    eprintln!("[f1 {transport:?}] at {:?}: {}", num(&mpv, "time-pos"), ranges(&mpv));
    // Away from it, ahead (not cached: a stream seek), and play into the gap.
    let ahead = gap_start - lead;
    let parks_after = Instant::now();
    let released = seeks.seek(&mpv, Some(&rig.a), load, ahead).unwrap();
    let at_gap = stalled(&mpv);
    count_ranges(&mpv);
    eprintln!("[f1 {transport:?}] seek to {ahead:.1}s released {released}; stalled at {at_gap:.2}s: {}", ranges(&mpv));
    // Back into the older range: answered from the cache where it is one.
    let back = 2.0;
    let from_cache = cached(mpv.get_property_string("demuxer-cache-state").as_deref(), back);
    let released = seeks.seek(&mpv, Some(&rig.a), load, back).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    count_ranges(&mpv);
    eprintln!("[f1 {transport:?}] seek back to {back:.1}s: from the cache {from_cache}, released {released}; then {}", ranges(&mpv));
    let at_r = stalled(&mpv);
    count_ranges(&mpv);
    eprintln!("[f1 {transport:?}] stalled at {at_r:.2}s: {:?}; {}", Stall::from_player(&mpv), ranges(&mpv));
    if transport == Transport::Rillio {
        eprintln!("[f1 {transport:?}] most seekable ranges at once: {most_ranges}");
        drop(mpv);
        rig.finish();
        return;
    }
    assert!(from_cache, "over HTTP the seek back is answered from the cache (the scenario)");
    assert!(at_r < gap_start - 2.0, "playback stalls at the end of the older range, well before the gap: {at_r:.2}s");

    // The verdict on the read parked at G is due SEARCH_SETTLE +
    // DIALS_PATIENCE after its park (before the fix it was reported then,
    // 40.1 s after the park, and skipped from R). The skipper, fed whatever
    // is reported, must not move the player from R until well past that.
    let watch_until = parks_after + SEARCH_SETTLE + DIALS_PATIENCE + VERDICT_SLACK;
    let mut skipper = Skipper::default();
    let mut reports = Vec::new();
    let mut did = Vec::new();
    while Instant::now() < watch_until && did.is_empty() {
        while let Ok(event) = rig.holes.try_recv() {
            reports.push(event.clone());
            skipper.report(event);
        }
        did = look(&mpv, &rig, &mut seeks, load, &mut skipper, Index::Read);
        std::thread::sleep(SKIP_POLL);
    }
    let open = reports.iter().map(|e| rig.a.open_hole(e.reader, e.at)).collect::<Vec<_>>();
    let at_end = num(&mpv, "time-pos");
    eprintln!(
        "[f1 {transport:?}] watched to {:?} after the park: reports {reports:?}, open {open:?}, skipper did {did:?}, playback at {at_end:?}",
        watch_until - parks_after
    );
    assert!(did.is_empty(), "a stall at the end of another cached range ({at_r:.2}s) is not the hole at {gap_start:.1}s: the skipper did {did:?}");
    assert!(at_end.is_some_and(|t| (t - at_r).abs() < PLAYING_PROOF), "playback is still where it stalled ({at_end:?})");

    // Review round 4, B6: back into the range read into. Answered from the
    // cache (where mpv lists it), playback runs to the gap on the read
    // bypassed before: it counts again, its verdict is reported within a few
    // watch ticks, and the skipper lands past the gap.
    let back_in = ahead + 0.5;
    let state = mpv.get_property_string("demuxer-cache-state");
    if cached(state.as_deref(), back_in) {
        let released = seeks.seek(&mpv, Some(&rig.a), load, back_in).unwrap();
        let started = Instant::now();
        let mut did = Vec::new();
        until("the skipper lands past the gap, back on the read bypassed before", HANG, || {
            while let Ok(event) = rig.holes.try_recv() {
                skipper.report(event);
            }
            did = look(&mpv, &rig, &mut seeks, load, &mut skipper, Index::Read);
            std::thread::sleep(SKIP_POLL);
            !did.is_empty()
        });
        eprintln!("[f1 {transport:?}] seek back into the range read into ({back_in:.1}s, from the cache, released {released}): {did:?} after {:?}", started.elapsed());
        assert_eq!(released, 0, "from the cache: nothing released");
        assert!(matches!(did.first(), Some(Did::Seek { target, .. }) if *target > gap_start), "a landing past the gap: {did:?}");
    } else {
        eprintln!("[f1 {transport:?}] {back_in:.1}s is not listed as cached ({state:?}): the seek back into the range read into is a stream seek, not measured here");
    }

    // And the viewer's own seek still works, past the gap.
    let target = (gap.end as f64 / rig.file_len as f64 * duration) + 5.0;
    let released = seeks.seek(&mpv, Some(&rig.a), load, target).unwrap();
    let took = until("the viewer's seek past the gap plays", HANG, || num(&mpv, "time-pos").is_some_and(|t| t >= target + PLAYING_PROOF));
    eprintln!("[f1 {transport:?}] the viewer's seek to {target:.1}s released {released}, playing after {took:?}");
    assert!(took < PROMPT + Duration::from_secs_f64(PLAYING_PROOF), "the viewer's seek plays at once ({took:?})");
    drop(mpv);
    rig.finish();
}

#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole.mkv (commands: hole_skip::test_media)"]
fn a_stall_at_the_end_of_another_cached_range_is_never_skipped_over_http() {
    run_cached_range(Transport::Http, 3.0);
}

#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole.mkv (commands: hole_skip::test_media)"]
fn a_stall_at_the_end_of_another_cached_range_is_never_skipped_while_the_read_into_one_is_unlisted() {
    run_cached_range(Transport::Http, 1.0);
}

#[test]
#[ignore = "measurement: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with hole.mkv (commands: hole_skip::test_media)"]
fn measure_cached_ranges_over_rillio() {
    run_cached_range(Transport::Rillio, 3.0);
}

/// A video keyframe of vbr.mkv: seconds, byte.
fn vbr_keyframes() -> (Vec<(f64, u64)>, Vec<(f64, u64)>) {
    let csv = std::fs::read_to_string(test_media::path("vbr.packets.csv")).unwrap();
    let mut all = Vec::new();
    let mut keys = Vec::new();
    for line in csv.lines().filter(|l| !l.trim().is_empty()) {
        let mut f = line.split(',');
        let (Some(t), Some(pos), Some(flags)) = (f.next(), f.next(), f.next()) else { panic!("vbr.packets.csv: {line:?}") };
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

/// How often the rig gives A's search a new tracker in [`run_vbr`] (its
/// stand-in for the DHT): well under `MIN_SEARCH_INTERVAL` (20 s), so every
/// search round the engine asks for finds one.
const DHT_STAND_IN: Duration = Duration::from_secs(5);

/// The first keyframe of vbr.mkv at or after `secs`: seconds, byte.
fn keyframe_from(keys: &[(f64, u64)], secs: f64) -> (f64, u64) {
    *keys.iter().find(|(t, _)| *t >= secs).expect("a keyframe")
}

/// Play vbr.mkv (pieces of [`VBR_PIECE`]) into a gap of the pieces `pick`
/// chooses from its keyframes, let the skipper do its work for `watch`
/// after the first landing, and say what happened.
fn run_vbr(tag: &str, index: Index, pick: impl Fn(&[(f64, u64)]) -> std::ops::Range<usize>, watch: Duration) -> VbrSkip {
    init_tracing();
    const PIECE: usize = VBR_PIECE;
    let data = std::fs::read(test_media::path("vbr.mkv")).unwrap();
    let (packets, keys) = vbr_keyframes();
    let missing = pick(&keys);
    let gap = (missing.start * PIECE) as u64..((missing.end * PIECE) as u64).min(data.len() as u64);
    let gap_start = packets.iter().filter(|(_, p)| *p >= gap.start).map(|(t, _)| *t).fold(f64::INFINITY, f64::min);
    let first_keyframe_after = keys.iter().find(|(_, p)| *p >= gap.end).expect("a keyframe after the gap").0;
    eprintln!("[vbr {tag}] pieces {missing:?} missing: bytes {gap:?}, video {gap_start:.2}s on, the first keyframe after it at {first_keyframe_after:.2}s; index {index:?}");
    let mut rig = Rig::new(&format!("vbr-{tag}"), "vbr.mkv", &data, PIECE, missing.clone());
    let (mpv, mut seeks) = player(&rig, &crate::stream_cb::format_url(&rig.ih, 0), &[]);
    let load = 1;
    seek_when_taken(&mpv, &rig, &mut seeks, load, gap_start - 4.0);
    let stalled_at = stalled(&mpv);
    eprintln!(
        "[vbr {tag}] stalled at {stalled_at:.2}s: {:?}; video-bitrate {:?} audio-bitrate {:?}",
        Stall::from_player(&mpv),
        num(&mpv, "video-bitrate"),
        num(&mpv, "audio-bitrate")
    );
    let event = rig.wait_hole(missing.start);
    let mut skipper = Skipper::default();
    skipper.report(event);
    let mut out = VbrSkip { gap_start, first_keyframe_after, stalled_at, landings: Vec::new(), resumed_after: None, notice: None };
    let mut first_landing = None;
    let started = Instant::now();
    let mut stood_in = Instant::now();
    loop {
        // The rig's stand-in for the DHT: a stuck landing's park is judged
        // only after a search round of its own that ran (review round 4,
        // B3). In the app every round runs a DHT lookup; a local-only engine
        // has none, and its one search tracker was announced to in the first
        // round, so later rounds would have nothing new to search with and no
        // later park would ever get a verdict. A fresh silent tracker every
        // few seconds gives each round something new, as the DHT does.
        if stood_in.elapsed() >= DHT_STAND_IN {
            let url = tauri::Url::parse(&silent_tracker(&rig.rt)).unwrap();
            rig.a.get(&rig.ih).unwrap().search_peers_now(&[url]).unwrap();
            stood_in = Instant::now();
        }
        for did in look(&mpv, &rig, &mut seeks, load, &mut skipper, index) {
            eprintln!("[vbr {tag}] +{:.1}s {did:?} (time-pos {:?})", started.elapsed().as_secs_f64(), num(&mpv, "time-pos"));
            match did {
                Did::Seek { target, .. } => {
                    out.landings.push(target);
                    first_landing.get_or_insert_with(Instant::now);
                }
                Did::Notice { skipped } => {
                    out.notice = Some((skipped, num(&mpv, "time-pos"), first_landing.map_or(Duration::ZERO, |t| t.elapsed())))
                }
                Did::GaveUp { back_to } => panic!("[vbr {tag}] gave up, back to {back_to:.2}s, after landings {:?}", out.landings),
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
/// (Here with the file's index hidden: the measured path.)
#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with vbr.mkv and vbr.packets.csv (commands: hole_skip::test_media)"]
fn a_gap_in_a_dense_part_skips_no_more_than_the_margin_past_it() {
    let out = run_vbr("dense", Index::Hidden, dense_gap, Duration::from_secs(30));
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

/// vbr.mkv's keyframe interval (`-g 48 -keyint_min 48 -sc_threshold 0` at
/// 24 frames a second, see `hole_skip::test_media`).
const VBR_KEYFRAME_SECS: f64 = 2.0;

/// Review round 4, B2: with the file's index (vbr.mkv's Cues), the one
/// landing is the first keyframe after the gap, in the dense case and in the
/// sparse one, where the bitrates mislead most.
#[test]
#[ignore = "end to end: needs RILLIO_LIBMPV and RILLIO_HOLE_MEDIA with vbr.mkv and vbr.packets.csv (commands: hole_skip::test_media)"]
fn with_the_index_the_landing_is_the_first_keyframe_after_the_gap() {
    for (tag, pick) in [("dense-indexed", dense_gap as fn(&[(f64, u64)]) -> std::ops::Range<usize>), ("sparse-indexed", sparse_gap)] {
        let out = run_vbr(tag, Index::Read, pick, Duration::from_secs(30));
        eprintln!("[vbr {tag}] landings {:?}; the first keyframe after the gap {:.2}s", out.landings, out.first_keyframe_after);
        assert_eq!(out.landings.len(), 1, "[{tag}] one landing: {out:?}");
        let past = out.landings[0] - out.first_keyframe_after;
        assert!((past - ON_KEYFRAME_SECS).abs() < 0.01, "[{tag}] the landing is the first keyframe after the gap: {past:.3}s past it");
        assert!(out.resumed_after.is_some(), "[{tag}] playback resumes past the gap: {out:?}");
        assert!(out.notice.is_some(), "[{tag}] the notice: {out:?}");
    }
}

/// Review round 3, F2, and round 4, B2: a gap from the dense part into the
/// sparse part after it (vbr.mkv's 8 Mb/s noise, then 0.5 Mb/s), the
/// file's index hidden. Converted at the playing bitrate its bytes stand for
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
    let out = run_vbr("sparse", Index::Hidden, sparse_gap, Duration::from_secs(400));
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
    let (mpv, mut seeks) = player(&rig, &crate::stream_cb::format_url(&rig.ih, 0), &extra);
    let duration = num(&mpv, "duration").unwrap();
    until("playback starts", HANG, || num(&mpv, "time-pos").is_some_and(|t| t > 0.5));

    // Two seeks in quick succession, as a viewer clicking twice.
    let (first, second) = (duration * 0.5, duration * 0.6);
    let r1 = seeks.seek(&mpv, Some(&rig.a), 1, first).unwrap();
    eprintln!("[n6] seek 1 to {first:.1}s released {r1} parked read(s)");
    std::thread::sleep(Duration::from_millis(150));
    let r2 = seeks.seek(&mpv, Some(&rig.a), 1, second).unwrap();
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
