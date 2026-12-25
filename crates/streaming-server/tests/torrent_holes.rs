//! A hole in a playing torrent (src/holes.rs), on a loopback swarm: the
//! engine under test (A) streams a file whose one seeder (B) is missing a
//! piece (B's copy of it is zeroed, so B's own check counts it as missing and
//! B never advertises it). Then a second seeder (C) with the whole file
//! arrives.
//!
//! What it proves, in order:
//! (a) before: a plain FileStream read parks on the missing piece and never
//!     returns, so a player whose demuxer thread runs a queued seek only
//!     between reads (mpv demux.c `thread_work`) cannot seek while parked;
//! (b) after: the parked player read searches for peers (the torrent's
//!     tracker hears a new announce), the hole is reported with its exact
//!     byte range, a release frees the parked read promptly, and the seek
//!     past the gap reads real bytes; over HTTP too, for the player's
//!     response only;
//! (c) the missing piece is never marked as had;
//! (d) when a peer with the piece shows up, it downloads normally and reads
//!     back as the real bytes.
//!
//! The clocks in here only bound how long a broken build may hang, except
//! PARK_PROOF, the time a parked read is watched to stay parked.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use librqbit::{AddTorrent, AddTorrentOptions};
use librqbit_sha1_wrapper::{ISha1, Sha1};
use rillio_streaming_server::engine::{write_torrent_settings, EngineEnv, Handle, Pick};
use librqbit::PieceStop;
use rillio_streaming_server::holes::{
    PlayerReader, ReadOutcome, Role, DIALS_PATIENCE, JUMP_GRACE, MIN_SEARCH_INTERVAL, RELEASE_WINDOW, SEARCH_SETTLE, WATCH_TICK,
};
use rillio_streaming_server::types::TorrentSettings;
use rillio_streaming_server::{router, Config, Engine};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const PIECE: usize = 16_384;
const PIECES: usize = 16;
/// The piece B does not have.
const MISSING: usize = 6;
/// Failure bound only: how long a broken build may hang before it fails.
const HANG: Duration = Duration::from_secs(60);
/// How long a parked read is watched to stay parked (the "before" proof and
/// the "a released reader is waited for again after its seek" proof).
const PARK_PROOF: Duration = Duration::from_secs(3);
/// The bound on "promptly": a seek while parked must take effect within it.
const PROMPT: Duration = Duration::from_secs(1);
/// The verdict needs a settled search round, and peers whose pieces are not
/// known may hold it up to DIALS_PATIENCE more (in this test, A's own
/// address, which a seeder passes on by PEX, is dialed and never answers as
/// a peer), plus a few ticks of polling.
fn verdict_bound() -> Duration {
    SEARCH_SETTLE + DIALS_PATIENCE + WATCH_TICK * 5
}

/// How long a holder being redialed is watched not to be judged a hole:
/// well past the latest a hole verdict could come ([`verdict_bound`]).
fn redial_watch() -> Duration {
    verdict_bound() + WATCH_TICK * 5
}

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

/// The same torrent with an announce url (outside the info dict, so the
/// infohash is unchanged).
fn with_tracker(torrent: &[u8], url: &str) -> Vec<u8> {
    let mut out = format!("d8:announce{}:{url}", url.len()).into_bytes();
    out.extend_from_slice(&torrent[1..]);
    out
}

fn fresh_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rillio-holes-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Cleanup(Vec<PathBuf>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for dir in &self.0 {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Synthetic data no other test shares (its infohash is this run's alone).
fn payload() -> Vec<u8> {
    let salt = std::process::id() as u8;
    (0..PIECES * PIECE).map(|i| (i as u8).wrapping_mul(31) ^ (i >> 8) as u8 ^ salt).collect()
}

/// `data` with piece `missing` zeroed (it fails its hash: the seeder's
/// initial check counts it as missing).
fn write_all_but(dir: &Path, name: &str, data: &[u8], missing: usize) {
    let mut part = data.to_vec();
    part[missing * PIECE..(missing + 1) * PIECE].fill(0);
    std::fs::write(dir.join(name), part).unwrap();
}

/// A seeder engine that never listens and dials `peer` itself.
async fn seeder(dir: &Path, torrent: Vec<u8>, peer: u16) -> (Engine, Handle) {
    let engine = Engine::new_with_env(dir.to_path_buf(), EngineEnv { listen_override: Some(false), ..EngineEnv::local_only() })
        .await
        .unwrap();
    let handle = engine
        .session()
        .add_torrent(
            AddTorrent::from_bytes(torrent),
            Some(AddTorrentOptions {
                overwrite: true,
                output_folder: Some(dir.to_str().unwrap().to_owned()),
                initial_peers: Some(vec![SocketAddr::from((Ipv4Addr::LOCALHOST, peer))]),
                disable_trackers: true,
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    (engine, handle)
}

/// The announce interval the test trackers ask for: far longer than any test
/// runs, so every announce after the first is one the engine sent ahead of
/// the tracker's schedule.
const TRACKER_INTERVAL_SECS: u32 = 1800;

/// A UDP tracker (BEP 15) that answers connects and announces (interval
/// [`TRACKER_INTERVAL_SECS`], peers `peers`) and reports each announce.
async fn tracker(sock: tokio::net::UdpSocket, peers: Vec<std::net::SocketAddrV4>, announces: tokio::sync::mpsc::UnboundedSender<Instant>) {
    let mut buf = [0u8; 2048];
    loop {
        let Ok((n, from)) = sock.recv_from(&mut buf).await else { return };
        let action = u32::from_be_bytes(buf[8..12].try_into().unwrap());
        let tid = &buf[12..16];
        match (action, n) {
            (0, 16..) => {
                let mut reply = 0u32.to_be_bytes().to_vec();
                reply.extend_from_slice(tid);
                reply.extend_from_slice(&0x5EED_u64.to_be_bytes());
                let _ = sock.send_to(&reply, from).await;
            }
            (1, 98..) => {
                let _ = announces.send(Instant::now());
                let mut reply = 1u32.to_be_bytes().to_vec();
                reply.extend_from_slice(tid);
                reply.extend_from_slice(&TRACKER_INTERVAL_SECS.to_be_bytes());
                reply.extend_from_slice(&0u32.to_be_bytes());
                reply.extend_from_slice(&(peers.len() as u32).to_be_bytes());
                for peer in &peers {
                    reply.extend_from_slice(&peer.ip().octets());
                    reply.extend_from_slice(&peer.port().to_be_bytes());
                }
                let _ = sock.send_to(&reply, from).await;
            }
            _ => {}
        }
    }
}

/// A tracker on a loopback port: its announce url and what it reports.
async fn start_tracker(peers: Vec<std::net::SocketAddrV4>) -> (String, tokio::sync::mpsc::UnboundedReceiver<Instant>) {
    let sock = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("udp://127.0.0.1:{}/announce", sock.local_addr().unwrap().port());
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(tracker(sock, peers, tx));
    (url, rx)
}

async fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + HANG;
    while !ok() {
        assert!(Instant::now() < deadline, "{what}: not within {HANG:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Every peer of `handle`: address, state, errors, pieces fetched (for a
/// failure message).
fn peers(handle: &Handle) -> String {
    let Some(live) = handle.live() else { return "not live".into() };
    // Every state (librqbit's filter type is not exported; it deserializes).
    let snapshot = live.per_peer_stats_snapshot(serde_json::from_str(r#"{"state":"All"}"#).unwrap());
    let mut out: Vec<String> = snapshot
        .peers
        .iter()
        .map(|(addr, p)| format!("{addr} {} errors={} pieces={}", p.state, p.counters.errors, p.counters.downloaded_and_checked_pieces))
        .collect();
    out.sort();
    out.join("; ")
}

/// How much of the file before a park the helper below reads, as a player
/// does on its way to it.
const LEAD: u64 = 1000;

/// Ask for the release of the player's read as the shell does while its seek
/// has not run: again and again, until one is given.
async fn release_when_due(a: &Engine, ih: &str) {
    while a.release_player_reads(ih, a.player_read_mark()) == 0 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Read up to `offset` (from `LEAD` bytes before it, JUMP_GRACE after the
/// seek there), so that the next read there continues the reader's data
/// long after its last jump, as a player's read at a hole does (a read
/// within JUMP_GRACE of a jump is released only once that is over).
async fn read_up_to(player: &mut PlayerReader, offset: u64) {
    player.seek(offset - LEAD).await.unwrap();
    tokio::time::sleep(JUMP_GRACE).await;
    let mut buf = vec![0u8; LEAD as usize];
    while player.position() < offset {
        let room = (offset - player.position()) as usize;
        match player.read(&mut buf[..room]).await.unwrap() {
            ReadOutcome::Data(_) => {}
            other => panic!("the bytes before {offset} read: {other:?}"),
        }
    }
}

fn have(handle: &Handle, piece: usize) -> bool {
    handle.piece_picture(piece as u32..piece as u32 + 1).map(|p| p.first_is_had()).unwrap_or(false)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hole_is_searched_reported_skipped_and_still_downloads_when_a_peer_brings_it() {
    let name = "holes.bin";
    let data = payload();
    let bare = make_torrent(name, &data);

    // The torrent's own tracker, and one a search adds (as the app adds its
    // bundled public trackers).
    let (url, mut announces) = start_tracker(Vec::new()).await;
    let (extra_url, mut extra_announces) = start_tracker(Vec::new()).await;

    let (a_dir, b_dir, c_dir) = (fresh_dir("a"), fresh_dir("b"), fresh_dir("c"));
    let _cleanup = Cleanup(vec![a_dir.clone(), b_dir.clone(), c_dir.clone()]);

    // A, the engine under test. Incoming on, so the seeders can dial it.
    write_torrent_settings(&a_dir, &TorrentSettings { listen_choice: Some(true), ..TorrentSettings::default() }).unwrap();
    let a = Engine::new_with_env(a_dir, EngineEnv { search_trackers: vec![extra_url.clone()], ..EngineEnv::local_only() })
        .await
        .unwrap();
    let handle = a.add_blob(with_tracker(&bare, &url), Pick::Files(vec![0])).await.unwrap();
    tokio::time::timeout(HANG, handle.wait_until_initialized()).await.unwrap().unwrap();
    let ih = handle.info_hash().as_string();
    let mut holes = a.subscribe_holes();

    // The player's reader. A reader is what makes A reachable.
    let mut player = a.player_reader(&handle, 0, Role::Player).unwrap();
    a.apply_incoming().await;
    let port = a.session().subscribe_incoming().borrow().port_for(&handle.info_hash()).expect("a read torrent listens");

    // B: everything but piece MISSING.
    write_all_but(&b_dir, name, &data, MISSING);
    let (b, b_handle) = seeder(&b_dir, bare.clone(), port).await;
    tokio::time::timeout(HANG, b_handle.wait_until_initialized()).await.unwrap().unwrap();
    assert_eq!(b_handle.stats().progress_bytes, ((PIECES - 1) * PIECE) as u64, "B has all but one piece");

    // A gets everything B has.
    wait_for("A downloads B's pieces", || (0..PIECES).filter(|&p| p != MISSING).all(|p| have(&handle, p))).await;
    assert!(!have(&handle, MISSING));
    let picture = handle.piece_picture(MISSING as u32..MISSING as u32 + 1).unwrap();
    assert_eq!((picture.unclaimed, picture.live_peers, picture.stop), (1, 1, None), "B is connected and does not advertise the piece");
    // The walk stops at the first piece had: the next one.
    let picture = handle.piece_picture(MISSING as u32..PIECES as u32).unwrap();
    assert_eq!((picture.unclaimed, picture.stop), (1, Some(PieceStop::Had)));

    // (a) BEFORE: a plain FileStream read parks on the piece and stays parked,
    // so a demuxer thread that would run a queued seek after this read never
    // gets to run it.
    let mut raw = Handle::clone(&handle).stream(0).unwrap();
    raw.seek(std::io::SeekFrom::Start((MISSING * PIECE) as u64)).await.unwrap();
    let mut buf = vec![0u8; 64 * 1024];
    let parked = tokio::time::timeout(PARK_PROOF, raw.read(&mut buf)).await;
    assert!(parked.is_err(), "a plain read of the missing piece parks (it returned {parked:?})");
    eprintln!("[before] a plain FileStream read of piece {MISSING} was still parked after {PARK_PROOF:?}; a seek queued behind it cannot run");
    drop(raw);

    // The torrent's own tracker heard A's first announce and set its
    // interval; quiet both channels: what arrives from here on is the
    // search's doing.
    tokio::time::timeout(HANG, announces.recv()).await.expect("A announced to the torrent's tracker").unwrap();
    tokio::time::sleep(WATCH_TICK).await;
    while announces.try_recv().is_ok() {}
    assert!(extra_announces.try_recv().is_err(), "the search's tracker is not announced to before a search");
    assert_eq!(a.release_player_reads(&ih, a.player_read_mark()), 0, "no read is parked: nothing is released");
    let round_before = handle.peer_search_round();

    // (b) AFTER: the player's read parks; the engine searches, then reports
    // the hole; the "shell" releases the read, which returns at once.
    read_up_to(&mut player, (MISSING * PIECE) as u64).await;
    let parked_at = Instant::now();
    let (outcome, (announced, event, released_at, released)) = tokio::join!(player.read(&mut buf), async {
        let announced = tokio::time::timeout(HANG, extra_announces.recv()).await.expect("the parked read searched").unwrap();
        let event = tokio::time::timeout(verdict_bound(), holes.recv()).await.unwrap_or_else(|_| {
            panic!(
                "no hole verdict: picture {:?}, round {:?}, peers {}",
                handle.piece_picture(MISSING as u32..PIECES as u32),
                handle.peer_search_round(),
                peers(&handle)
            )
        });
        let event = event.unwrap();
        let open = a.open_hole(event.reader, event.at);
        assert_eq!(open, Some(event.gap_start..event.gap_end), "the read is still parked on the reported hole");
        let released_at = Instant::now();
        let released = a.release_player_reads(&ih, a.player_read_mark());
        (announced, event, released_at, released)
    });
    let returned = Instant::now();
    let round = handle.peer_search_round().expect("a search round ran");
    eprintln!(
        "[after] search: round {round:?} (before the park: {round_before:?}), first announce to the added tracker {:?} after the park; hole reported {:?} after the park: {event:?}",
        announced.duration_since(parked_at),
        released_at.duration_since(parked_at)
    );
    assert!(round.ran && round.at >= parked_at, "the round the verdict waited for ran, after the park");
    assert!(announced.duration_since(parked_at) < WATCH_TICK * 3, "the search starts as soon as no connected peer has the piece");
    assert_eq!(event.reader, player.id(), "the player's reader reported it");
    assert!(
        released_at.duration_since(round.at) >= SEARCH_SETTLE,
        "judged only after the round had SEARCH_SETTLE to bring peers in"
    );
    assert!(announces.try_recv().is_err(), "the torrent's own tracker is never announced to ahead of its interval");
    assert!(extra_announces.try_recv().is_err(), "the added tracker hears one first announce, then its interval applies");
    assert_eq!(event.info_hash, ih);
    assert_eq!((event.file_idx, event.at), (0, (MISSING * PIECE) as u64));
    assert_eq!((event.gap_start, event.gap_end), ((MISSING * PIECE) as u64, ((MISSING + 1) * PIECE) as u64), "the gap is exactly the missing piece");
    assert_eq!((event.file_len, event.live_peers), (data.len() as u64, 1));
    assert!(released >= 1, "the player's reader was released");
    let release_latency = returned.duration_since(released_at);
    eprintln!("[after] released parked read returned {outcome:?} after {release_latency:?}");
    assert_eq!(outcome.unwrap(), ReadOutcome::Released(PIECE), "a released read of the missing piece answers at once, to the piece's end");
    assert!(release_latency < PROMPT, "a release frees the parked read promptly ({release_latency:?})");
    // A demuxer that reads the same offset again before it runs the seek
    // (MKV's resync does) is answered too, within the window.
    let again = tokio::time::timeout(PROMPT, player.read(&mut buf)).await.expect("a reread at the released offset answers at once");
    assert_eq!(again.unwrap(), ReadOutcome::Released(PIECE));
    assert!(a.open_hole(event.reader, event.at).is_none(), "a read that returned is no longer parked on the hole");

    // The demuxer, back from its read, runs the queued seek: past the gap.
    let seek_started = Instant::now();
    player.seek(event.gap_end).await.unwrap();
    let n = match player.read(&mut buf).await.unwrap() {
        ReadOutcome::Data(n) => n,
        other => panic!("past the gap the file reads: {other:?}"),
    };
    eprintln!("[after] seek past the gap + first read: {:?}", seek_started.elapsed());
    assert_eq!(&buf[..n], &data[event.gap_end as usize..event.gap_end as usize + n], "real bytes after the gap");

    // (c) Nothing above made the piece "had".
    assert!(!have(&handle, MISSING), "the missing piece is never marked as had");
    assert_eq!(handle.stats().progress_bytes, ((PIECES - 1) * PIECE) as u64, "progress excludes the missing piece");

    // A seek ends a release: the missing piece is waited for again, even
    // inside the window (where a reread without a seek is answered, above).
    read_up_to(&mut player, (MISSING * PIECE) as u64).await;
    let (outcome, released_at) = tokio::join!(player.read(&mut buf), async {
        wait_for("the read parks", || a.release_player_reads(&ih, a.player_read_mark()) == 1).await;
        Instant::now()
    });
    assert_eq!(outcome.unwrap(), ReadOutcome::Released(PIECE));
    player.seek((MISSING * PIECE) as u64).await.unwrap();
    let seeked_after = released_at.elapsed();
    assert!(seeked_after < RELEASE_WINDOW, "the seek comes inside the release window ({seeked_after:?}), so the window cannot be what ends it");
    assert!(
        tokio::time::timeout(PARK_PROOF, player.read(&mut buf)).await.is_err(),
        "after its seek a released reader parks on a missing piece again"
    );
    // A release with no seek after it (mpv answered the seek from its
    // buffer) ends with its window: the offset is waited for again.
    read_up_to(&mut player, (MISSING * PIECE) as u64).await;
    let (outcome, ()) = tokio::join!(player.read(&mut buf), async {
        wait_for("the read parks", || a.release_player_reads(&ih, a.player_read_mark()) == 1).await;
    });
    assert_eq!(outcome.unwrap(), ReadOutcome::Released(PIECE));
    tokio::time::sleep(RELEASE_WINDOW).await;
    assert!(
        tokio::time::timeout(PARK_PROOF, player.read(&mut buf)).await.is_err(),
        "past the release window, the same offset parks again"
    );

    // A read the reader jumped to (a seek and no data since, as MKV's read
    // of its index on a first seek) is not released at once: released, the
    // player would lose its index. The ask is refused, not remembered; asked
    // again, it is granted JUMP_GRACE after the jump, so a seek still always
    // works.
    player.seek((MISSING * PIECE) as u64 + 1).await.unwrap();
    let jumped_at = Instant::now();
    let (outcome, asked) = tokio::join!(player.read(&mut buf), async {
        tokio::time::sleep(WATCH_TICK).await;
        assert_eq!(a.release_player_reads(&ih, a.player_read_mark()), 0, "a read the reader jumped to is not released at once");
        let asked = Instant::now();
        release_when_due(&a, &ih).await;
        asked
    });
    let returned = jumped_at.elapsed();
    eprintln!("[jump] a read jumped to, asked to be released {:?} after the jump, returned {outcome:?} after {returned:?}", asked.duration_since(jumped_at));
    assert_eq!(outcome.unwrap(), ReadOutcome::Released(PIECE - 1));
    assert!(returned >= JUMP_GRACE && returned < JUMP_GRACE + PROMPT, "released once parked JUMP_GRACE ({returned:?})");

    // The same when data flowed after the jump before the read parked (review
    // round 3, F5: MKV's index spanning two pieces, the first had, the
    // second not): held until JUMP_GRACE after the jump.
    let lead = (MISSING * PIECE) as u64 - LEAD;
    player.seek(lead).await.unwrap();
    let jumped_at = Instant::now();
    let mut first = vec![0u8; LEAD as usize];
    assert_eq!(player.read(&mut first).await.unwrap(), ReadOutcome::Data(LEAD as usize), "the bytes before the missing piece");
    let (outcome, released_at_once) = tokio::join!(player.read(&mut buf), async {
        tokio::time::sleep(WATCH_TICK).await;
        let at_once = a.release_player_reads(&ih, a.player_read_mark());
        release_when_due(&a, &ih).await;
        at_once
    });
    let returned = jumped_at.elapsed();
    eprintln!("[jump] data then a park, right after a jump: released at once {released_at_once}, returned {outcome:?} after {returned:?}");
    assert_eq!(released_at_once, 0, "a read parked right after data that followed a jump is held like the jump");
    assert_eq!(outcome.unwrap(), ReadOutcome::Released(PIECE));
    assert!(returned >= JUMP_GRACE && returned < JUMP_GRACE + PROMPT, "released JUMP_GRACE after the jump ({returned:?})");
    while holes.try_recv().is_ok() {}

    // (b) over HTTP: the player's response (`?player=1`) is released, another
    // reader of the same bytes is not.
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let app = router(Config::local(a.cache_root().to_path_buf()), a.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    // From LEAD bytes before the piece, as a player plays into it.
    let range = format!("bytes={}-", (MISSING * PIECE) as u64 - LEAD);
    let mut players = client.get(format!("{base}/{ih}/0?player=1")).header("Range", &range).send().await.unwrap();
    let mut preview = client.get(format!("{base}/{ih}/0")).header("Range", &range).send().await.unwrap();
    assert_eq!(players.status(), 206);
    for response in [&mut players, &mut preview] {
        let mut lead = 0;
        while lead < LEAD as usize {
            lead += tokio::time::timeout(HANG, response.chunk()).await.expect("the bytes before the piece").unwrap().unwrap().len();
        }
        assert_eq!(lead, LEAD as usize, "the bytes before the piece, and no more");
    }
    assert!(tokio::time::timeout(PARK_PROOF, players.chunk()).await.is_err(), "the player's response parks on the missing piece");
    // A response opens its reader at the range's start: a jump. A player
    // plays on from it before it meets a hole.
    tokio::time::sleep(JUMP_GRACE).await;
    let released_at = Instant::now();
    a.release_player_reads(&ih, a.player_read_mark());
    let chunk = tokio::time::timeout(PROMPT, players.chunk()).await.expect("released promptly").unwrap().unwrap();
    eprintln!("[http] player response released after {:?}: {} bytes", released_at.elapsed(), chunk.len());
    assert!(!chunk.is_empty() && chunk.len() <= PIECE && chunk.iter().all(|&b| b == 0), "the stand-in is zeros, at most to the piece's end");
    assert!(tokio::time::timeout(PARK_PROOF, preview.chunk()).await.is_err(), "a reader that is not the player's is never released");
    assert!(!have(&handle, MISSING), "the zeros went to that response only");
    drop((players, preview));

    // (d) C, a librqbit seeder with the whole file, dials in: the piece
    // downloads as usual. (Before vendored Change 9 a finished librqbit hung
    // up on a leecher whose `interested` had not arrived yet, and the stale
    // reservation that left behind made A ask B for the piece, so B hung up
    // too: A lost every peer.)
    std::fs::write(c_dir.join(name), &data).unwrap();
    let (c, c_handle) = seeder(&c_dir, bare.clone(), port).await;
    tokio::time::timeout(HANG, c_handle.wait_until_initialized()).await.unwrap().unwrap();
    let c_started = Instant::now();
    wait_for("A downloads the missing piece from C", || have(&handle, MISSING)).await;
    eprintln!("[d] the missing piece arrived from C {:?} after C started", c_started.elapsed());
    player.seek((MISSING * PIECE) as u64).await.unwrap();
    let n = match tokio::time::timeout(HANG, player.read(&mut buf)).await.unwrap().unwrap() {
        ReadOutcome::Data(n) => n,
        other => panic!("the piece reads once it is had: {other:?}"),
    };
    assert_eq!(&buf[..n], &data[MISSING * PIECE..MISSING * PIECE + n], "the real bytes, not a stand-in");
    tokio::time::timeout(HANG, handle.wait_until_completed()).await.unwrap().unwrap();
    let folder = a.output_folder(&ih).unwrap();
    assert_eq!(std::fs::read(folder.join(name)).unwrap(), data, "the file on disk is whole and exact");

    // The HTTP route's body serves the real bytes: the whole file, and a
    // range that starts and ends inside pieces.
    let whole = client.get(format!("{base}/{ih}/0?player=1")).send().await.unwrap().bytes().await.unwrap();
    assert_eq!(&whole[..], &data[..], "a full GET is the file");
    let (from, to) = (MISSING * PIECE - 1000, (MISSING + 2) * PIECE + 77);
    let part = client
        .get(format!("{base}/{ih}/0"))
        .header("Range", format!("bytes={from}-{to}"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(&part[..], &data[from..=to], "a range is exactly its bytes");
    server.abort();

    drop(player);
    c.session().stop().await;
    b.session().stop().await;
    a.session().stop().await;
}

/// A holder that keeps failing (here: it advertises the piece and serves it
/// corrupt, so every try ends in a failed hash check, a disconnect and a
/// redial after librqbit's backoff) is never judged a hole: while it is
/// retried, the pieces it advertised are not "nobody's". Watched past
/// SEARCH_SETTLE + DIALS_PATIENCE, after which a peer merely not heard from
/// stops holding the verdict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_holder_being_redialed_is_never_a_hole() {
    let name = "holes-redial.bin";
    let data: Vec<u8> = payload().iter().map(|b| b ^ 0x5A).collect();
    let bare = make_torrent(name, &data);
    let (a_dir, b_dir, c_dir) = (fresh_dir("ra"), fresh_dir("rb"), fresh_dir("rc"));
    let _cleanup = Cleanup(vec![a_dir.clone(), b_dir.clone(), c_dir.clone()]);

    // C: the whole file, listening, so A dials it (an outgoing peer is the
    // one librqbit redials).
    std::fs::write(c_dir.join(name), &data).unwrap();
    let c = Engine::new_with_env(c_dir.clone(), EngineEnv::local_only()).await.unwrap();
    let c_handle = c
        .session()
        .add_torrent(
            AddTorrent::from_bytes(bare.clone()),
            Some(AddTorrentOptions {
                overwrite: true,
                output_folder: Some(c_dir.to_str().unwrap().to_owned()),
                disable_trackers: true,
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    tokio::time::timeout(HANG, c_handle.wait_until_initialized()).await.unwrap().unwrap();
    assert_eq!(c_handle.stats().progress_bytes, data.len() as u64, "C has the whole file");
    let c_port = c
        .session()
        .set_incoming(
            Some(librqbit::IncomingConfig { bind: Ipv4Addr::LOCALHOST.into(), ports: 0..1, upnp: false }),
            std::collections::HashSet::from([c_handle.info_hash()]),
        )
        .await
        .unwrap()
        .expect("C listens");
    // C's copy of the piece goes bad after C verified it: C still advertises
    // it and serves what is on disk.
    {
        use std::io::{Seek, Write};
        let mut f = std::fs::OpenOptions::new().write(true).open(c_dir.join(name)).unwrap();
        f.seek(std::io::SeekFrom::Start((MISSING * PIECE) as u64)).unwrap();
        f.write_all(&vec![0xEE; PIECE]).unwrap();
    }

    // A learns C's address from the torrent's tracker. A search adds a
    // tracker of its own (a local-only engine has no DHT), so the verdict's
    // search round runs and this test is not passed by a search that never
    // happened.
    let (url, _announces) = start_tracker(vec![std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, c_port)]).await;
    let (search_url, mut search_announces) = start_tracker(Vec::new()).await;
    write_torrent_settings(&a_dir, &TorrentSettings { listen_choice: Some(true), ..TorrentSettings::default() }).unwrap();
    let a = Engine::new_with_env(a_dir, EngineEnv { search_trackers: vec![search_url], ..EngineEnv::local_only() }).await.unwrap();
    let handle = a.add_blob(with_tracker(&bare, &url), Pick::Files(vec![0])).await.unwrap();
    tokio::time::timeout(HANG, handle.wait_until_initialized()).await.unwrap().unwrap();
    let ih = handle.info_hash().as_string();
    let mut holes = a.subscribe_holes();
    let mut player = a.player_reader(&handle, 0, Role::Player).unwrap();
    a.apply_incoming().await;
    let port = a.session().subscribe_incoming().borrow().port_for(&handle.info_hash()).expect("a read torrent listens");

    // B: a live peer without the piece (so "no peers" is not why there is
    // no hole).
    write_all_but(&b_dir, name, &data, MISSING);
    let (b, b_handle) = seeder(&b_dir, bare.clone(), port).await;
    tokio::time::timeout(HANG, b_handle.wait_until_initialized()).await.unwrap().unwrap();
    // C dies on its corrupt piece while A downloads from it. A piece of C's
    // whose last write was under way then was once never checked, so this
    // setup lost it (review round 2; vendored Change 10,
    // tests/completed_piece_is_checked.rs).
    let deadline = Instant::now() + HANG;
    while !(0..PIECES).filter(|&p| p != MISSING).all(|p| have(&handle, p)) {
        assert!(
            Instant::now() < deadline,
            "A downloads everything else: not within {HANG:?}; had {:?}; peers {}",
            (0..PIECES).filter(|&p| have(&handle, p)).collect::<Vec<_>>(),
            peers(&handle)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The player parks on the piece only C has (corrupt).
    // Every tick of the watch, the piece is claimed (C live, or waiting to be
    // redialed with what it advertised): never "nobody's", so the verdict's
    // clock never starts. Were it ever unclaimed, A would search (on its
    // search tracker) and could judge a hole, and this test would fail.
    player.seek((MISSING * PIECE) as u64).await.unwrap();
    let watch = redial_watch();
    let mut buf = vec![0u8; PIECE];
    let mut unclaimed = Vec::new();
    {
        let read = player.read(&mut buf);
        tokio::pin!(read);
        let started = Instant::now();
        while started.elapsed() < watch {
            tokio::select! {
                read = &mut read => panic!("the corrupt piece never verifies: {read:?}"),
                event = holes.recv() => panic!("a holder being redialed was judged a hole: {event:?}"),
                () = tokio::time::sleep(WATCH_TICK) => {
                    let picture = handle.piece_picture(MISSING as u32..PIECES as u32).unwrap();
                    if picture.unclaimed != 0 {
                        unclaimed.push((started.elapsed(), picture, peers(&handle)));
                    }
                }
            }
        }
    }
    assert!(unclaimed.is_empty(), "the piece C advertised went unclaimed while C was redialed: {unclaimed:?}");
    assert!(search_announces.try_recv().is_err(), "nothing was searched: the piece always had a holder");
    let c_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, c_port)).to_string();
    let c_errors = handle
        .live()
        .expect("live")
        .per_peer_stats_snapshot(serde_json::from_str(r#"{"state":"All"}"#).unwrap())
        .peers
        .get(&c_addr)
        .map(|p| p.counters.errors);
    eprintln!("[redial] {ih}: no hole for {watch:?} while C ({c_addr}) failed and was redialed ({c_errors:?} errors): {}", peers(&handle));
    assert!(
        c_errors.is_some_and(|e| e >= 2),
        "C's corrupt piece made it fail, and it was redialed and failed again (else this proves nothing): {c_errors:?}"
    );
    assert!(!have(&handle, MISSING), "the corrupt piece is never had");

    drop(player);
    b.session().stop().await;
    c.session().stop().await;
    a.session().stop().await;
}

/// A (the engine under test: its own silent tracker, a search tracker,
/// reachable) and B (a seeder with everything but piece MISSING), A having
/// everything B has.
struct Swarm {
    a: Engine,
    handle: Handle,
    ih: String,
    b: Engine,
    holes: tokio::sync::broadcast::Receiver<rillio_streaming_server::holes::HoleEvent>,
    player: PlayerReader,
    _cleanup: Cleanup,
}

async fn swarm(tag: &str, name: &str, data: &[u8]) -> Swarm {
    let bare = make_torrent(name, data);
    let (url, _) = start_tracker(Vec::new()).await;
    let (search_url, _) = start_tracker(Vec::new()).await;
    let (a_dir, b_dir) = (fresh_dir(&format!("{tag}a")), fresh_dir(&format!("{tag}b")));
    let cleanup = Cleanup(vec![a_dir.clone(), b_dir.clone()]);
    write_torrent_settings(&a_dir, &TorrentSettings { listen_choice: Some(true), ..TorrentSettings::default() }).unwrap();
    let a = Engine::new_with_env(a_dir, EngineEnv { search_trackers: vec![search_url], ..EngineEnv::local_only() }).await.unwrap();
    let handle = a.add_blob(with_tracker(&bare, &url), Pick::Files(vec![0])).await.unwrap();
    tokio::time::timeout(HANG, handle.wait_until_initialized()).await.unwrap().unwrap();
    let ih = handle.info_hash().as_string();
    let holes = a.subscribe_holes();
    let player = a.player_reader(&handle, 0, Role::Player).unwrap();
    a.apply_incoming().await;
    let port = a.session().subscribe_incoming().borrow().port_for(&handle.info_hash()).expect("a read torrent listens");
    write_all_but(&b_dir, name, data, MISSING);
    let (b, b_handle) = seeder(&b_dir, bare, port).await;
    tokio::time::timeout(HANG, b_handle.wait_until_initialized()).await.unwrap().unwrap();
    wait_for("A downloads B's pieces", || (0..PIECES).filter(|&p| p != MISSING).all(|p| have(&handle, p))).await;
    Swarm { a, handle, ih, b, holes, player, _cleanup: cleanup }
}

/// Review round 4, B3: a player read parked on a missing piece is "stuck"
/// (what the shell steps a landing on from) only while its own park's
/// latest verdict is a hole: not before that verdict, though every peer
/// connected lacks the piece and none is left to try (a search may still
/// bring one), and not while no peer is connected at all (a blip).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_park_is_stuck_only_on_its_own_hole_verdict() {
    let data: Vec<u8> = payload().iter().map(|b| b ^ 0x3C).collect();
    let Swarm { a, handle, ih, b, mut holes, mut player, _cleanup } = swarm("k", "holes-stuck.bin", &data).await;
    let gap = (MISSING * PIECE) as u64..((MISSING + 1) * PIECE) as u64;
    let mut buf = vec![0u8; PIECE];
    read_up_to(&mut player, gap.start).await;
    let parked_at = Instant::now();
    let (outcome, checks) = tokio::join!(player.read(&mut buf), async {
        // Parked, every peer known tried: all that is missing is the verdict.
        tokio::time::sleep(WATCH_TICK * 2).await;
        wait_for("every peer tried", || handle.piece_picture(MISSING as u32..MISSING as u32 + 1).is_ok_and(|p| p.untried_peers == 0)).await;
        let mark = a.player_read_mark();
        let stuck = || {
            a.player_hole(&ih, 0).map(|h| {
                assert!(h.jump <= mark, "the read began before a mark taken now: jump {}, mark {mark}", h.jump);
                (h.at, h.gap)
            })
        };
        let before = (parked_at.elapsed(), stuck());
        let event = tokio::time::timeout(verdict_bound(), holes.recv()).await.expect("a hole verdict").unwrap();
        let on_verdict = stuck();
        // B goes: no peer at all. The verdict is "no peers", not a hole.
        b.session().stop().await;
        wait_for("B is gone", || handle.piece_picture(MISSING as u32..MISSING as u32 + 1).is_ok_and(|p| p.live_peers == 0)).await;
        tokio::time::sleep(WATCH_TICK * 3).await;
        let peerless = stuck();
        a.release_player_reads(&ih, a.player_read_mark());
        (before, event, on_verdict, peerless)
    });
    let ((before_after, before), event, on_verdict, peerless) = checks;
    eprintln!("[stuck] {before_after:?} after the park, before its verdict: {before:?}; on the verdict ({event:?}): {on_verdict:?}; peerless: {peerless:?}; the read {outcome:?}");
    assert!(before_after < SEARCH_SETTLE, "checked before any verdict could be made ({before_after:?})");
    assert_eq!(before, None, "not stuck before its own verdict: a search may still bring a peer");
    assert_eq!(on_verdict, Some((gap.start, gap.clone())), "stuck once its own verdict is a hole, on its gap");
    assert_eq!(peerless, None, "not stuck while no peer is connected: no verdict of a hole");

    // Review round 6, F2: where a seek of the player's starts reading, the
    // lowest of its stream seeks since the mark, the player's readers only.
    let mut other = a.player_reader(&handle, 0, Role::Other).unwrap();
    a.mark_player_seeks(&ih, 0);
    other.seek(1).await.unwrap();
    assert_eq!(a.lowest_player_seek(&ih, 0), None, "not sought since the mark");
    for to in [(PIECES - 1) * PIECE, 2 * PIECE, 3 * PIECE] {
        player.seek(to as u64).await.unwrap();
    }
    assert_eq!(a.lowest_player_seek(&ih, 0), Some(2 * PIECE as u64), "neither the index at the end nor a later seek on");
    drop(other);
    drop(player);
    a.session().stop().await;
}

/// A park abandoned before its verdict (the viewer seeked away and back)
/// never lends its search round to the next park on the same piece. The
/// second park comes inside MIN_SEARCH_INTERVAL, so it cannot search at once,
/// and its later search has nothing new to search with (a local-only engine
/// has no DHT, and the one search tracker was announced to already), so no
/// round of its own ever runs: it must get no verdict at all. Were the first
/// park's round counted, the hole would be reported once that round settled
/// (at the latest SEARCH_SETTLE + DIALS_PATIENCE after it, `verdict_bound`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_earlier_parks_search_never_settles_a_new_park() {
    let name = "holes-stale.bin";
    let data: Vec<u8> = payload().iter().map(|b| b ^ 0xA5).collect();
    let bare = make_torrent(name, &data);
    // The torrent's own tracker (a torrent with no peer source at all has no
    // peer adder to search with), and the one a search adds.
    let (url, _announces) = start_tracker(Vec::new()).await;
    let (search_url, mut search_announces) = start_tracker(Vec::new()).await;
    let (a_dir, b_dir) = (fresh_dir("sa"), fresh_dir("sb"));
    let _cleanup = Cleanup(vec![a_dir.clone(), b_dir.clone()]);

    write_torrent_settings(&a_dir, &TorrentSettings { listen_choice: Some(true), ..TorrentSettings::default() }).unwrap();
    let a = Engine::new_with_env(a_dir, EngineEnv { search_trackers: vec![search_url], ..EngineEnv::local_only() }).await.unwrap();
    let handle = a.add_blob(with_tracker(&bare, &url), Pick::Files(vec![0])).await.unwrap();
    tokio::time::timeout(HANG, handle.wait_until_initialized()).await.unwrap().unwrap();
    let ih = handle.info_hash().as_string();
    let mut holes = a.subscribe_holes();
    let mut player = a.player_reader(&handle, 0, Role::Player).unwrap();
    a.apply_incoming().await;
    let port = a.session().subscribe_incoming().borrow().port_for(&handle.info_hash()).expect("a read torrent listens");

    // B: everything but the piece, so a hole is all there is to find.
    write_all_but(&b_dir, name, &data, MISSING);
    let (b, b_handle) = seeder(&b_dir, bare.clone(), port).await;
    tokio::time::timeout(HANG, b_handle.wait_until_initialized()).await.unwrap().unwrap();
    wait_for("A downloads B's pieces", || (0..PIECES).filter(|&p| p != MISSING).all(|p| have(&handle, p))).await;

    // The first park: its search runs (the first announce to the search
    // tracker), then the viewer's seek releases it before any verdict.
    let mut buf = vec![0u8; PIECE];
    read_up_to(&mut player, (MISSING * PIECE) as u64).await;
    let first_park = Instant::now();
    let (outcome, first_round) = tokio::join!(player.read(&mut buf), async {
        tokio::time::timeout(HANG, search_announces.recv()).await.expect("the first park searched").unwrap();
        let mut first_round = None;
        wait_for("the first park's search round runs", || {
            first_round = handle.peer_search_round().filter(|r| r.ran && r.at >= first_park);
            first_round.is_some()
        })
        .await;
        wait_for("the first park is released", || a.release_player_reads(&ih, a.player_read_mark()) == 1).await;
        first_round.unwrap()
    });
    assert_eq!(outcome.unwrap(), ReadOutcome::Released(PIECE));

    // The second park, on the same piece.
    player.seek((MISSING * PIECE) as u64).await.unwrap();
    let second_park = Instant::now();
    assert!(
        second_park.duration_since(first_round.at) < MIN_SEARCH_INTERVAL,
        "the second park comes inside the search interval: its own search has to wait"
    );
    let watch_until = first_round.at + verdict_bound() + WATCH_TICK * 5;
    {
        let read = player.read(&mut buf);
        tokio::pin!(read);
        tokio::select! {
            read = &mut read => panic!("the missing piece never arrives: {read:?}"),
            event = holes.recv() => panic!(
                "the second park was judged on the first park's round {first_round:?} ({:?} after the second park; its own round: {:?}): {event:?}",
                second_park.elapsed(),
                handle.peer_search_round()
            ),
            () = tokio::time::sleep_until(watch_until.into()) => {}
        }
    }
    let latest = handle.peer_search_round().expect("a round");
    eprintln!(
        "[stale] no verdict for {:?} after the second park ({:?} after the first park's round {first_round:?}); the second park's search: {latest:?}",
        second_park.elapsed(),
        first_round.at.elapsed()
    );
    assert!(
        latest.generation > first_round.generation && !latest.ran,
        "the second park asked a search of its own, and it had nothing to search with"
    );
    assert!(search_announces.try_recv().is_err(), "the search tracker is never announced to ahead of its interval");

    drop(player);
    b.session().stop().await;
    a.session().stop().await;
}

/// Ask for a release with `mark` again and again for `long`, as the shell
/// does while its seek has not run; how many were given.
async fn asked_for(a: &Engine, ih: &str, mark: u64, long: Duration) -> usize {
    let started = Instant::now();
    let mut released = 0;
    while started.elapsed() < long {
        released += a.release_player_reads(ih, mark);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    released
}

/// Round 7: a release belongs to the seek it is asked for. Once that seek
/// ran, its own read, parked on a missing piece, is never answered without
/// it, however long the asks go on; nor is a read answered long after an ask
/// that was refused. Both ways the player's seek runs: its reader seeks (the
/// byte plane), or it opens a new one (HTTP).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_release_never_answers_a_read_begun_after_its_seek() {
    let data: Vec<u8> = payload().iter().map(|b| b ^ 0x5A).collect();
    let Swarm { a, handle, ih, b, mut player, _cleanup, .. } = swarm("late", "holes-late-release.bin", &data).await;
    let mut buf = vec![0u8; PIECE];
    let gap = (MISSING * PIECE) as u64;
    let past_the_grace = JUMP_GRACE + PARK_PROOF * 2;

    // The byte plane: the seek ran, its reader reads from the new spot.
    let mark = a.player_read_mark();
    player.seek(gap).await.unwrap();
    let (read, released) = tokio::join!(tokio::time::timeout(past_the_grace, player.read(&mut buf)), asked_for(&a, &ih, mark, past_the_grace));
    assert!(read.is_err(), "the seek's own read was answered without its piece: {read:?}");
    assert_eq!(released, 0, "nothing the seek waited for is left to release");

    // HTTP: the seek opened a reader of its own.
    let mark = a.player_read_mark();
    drop(player);
    let mut player = a.player_reader(&handle, 0, Role::Player).unwrap();
    player.seek(gap).await.unwrap();
    let (read, released) = tokio::join!(tokio::time::timeout(past_the_grace, player.read(&mut buf)), asked_for(&a, &ih, mark, past_the_grace));
    assert!(read.is_err(), "the new reader's read was answered without its piece: {read:?}");
    assert_eq!(released, 0);

    // A refused ask (JUMP_GRACE) is not remembered: with no further ask, the
    // read waits for its piece past the grace. (To another offset: a seek to
    // where the reader already is is no jump.)
    player.seek(gap + 1).await.unwrap();
    let (read, refused) = tokio::join!(tokio::time::timeout(past_the_grace, player.read(&mut buf)), async {
        tokio::time::sleep(WATCH_TICK).await;
        a.release_player_reads(&ih, a.player_read_mark())
    });
    assert_eq!(refused, 0, "asked within JUMP_GRACE");
    assert!(read.is_err(), "a refused ask answered the read later: {read:?}");
    drop(player);
    b.session().stop().await;
    a.session().stop().await;
}

/// The viewer holds an arrow key across a hole, over HTTP: an earlier seek's
/// request came in, and while it is still being opened the last seek is
/// queued and takes its mark. The earlier request's reader opens after that
/// mark and parks on the hole, with the last seek queued behind it: it is
/// released for that seek. The last seek's own request comes in after its
/// mark, and is not, however long the asks go on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reader_an_earlier_seek_asked_for_is_released_though_it_opened_after_the_mark() {
    let data: Vec<u8> = payload().iter().map(|b| b ^ 0x69).collect();
    let Swarm { a, handle, ih, b, player, _cleanup, .. } = swarm("held", "holes-late-reader.bin", &data).await;
    drop(player);
    let mut buf = vec![0u8; PIECE];
    let gap = (MISSING * PIECE) as u64;
    let past_the_grace = JUMP_GRACE + PARK_PROOF * 2;

    let earlier = a.player_request();
    let mark = a.player_read_mark();
    let mut reader = a.player_reader_at(&handle, 0, Role::Player, gap, earlier).await.unwrap();
    let (read, ()) = tokio::join!(tokio::time::timeout(past_the_grace, reader.read(&mut buf)), async {
        let deadline = Instant::now() + past_the_grace;
        while a.release_player_reads(&ih, mark) == 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    let read = read.expect("the last seek is held by the earlier one's read, and nothing releases it").unwrap();
    assert_eq!(read, ReadOutcome::Released(PIECE));
    drop(reader);

    let mark = a.player_read_mark();
    let own = a.player_request();
    let mut reader = a.player_reader_at(&handle, 0, Role::Player, gap, own).await.unwrap();
    let (read, released) = tokio::join!(tokio::time::timeout(past_the_grace, reader.read(&mut buf)), asked_for(&a, &ih, mark, past_the_grace));
    assert!(read.is_err(), "the seek's own read was answered without its piece: {read:?}");
    assert_eq!(released, 0, "nothing the seek waited for is left to release");
    drop(reader);
    b.session().stop().await;
    a.session().stop().await;
}