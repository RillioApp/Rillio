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
use rillio_streaming_server::holes::{ReadOutcome, Role, SEARCH_SETTLE, WATCH_TICK};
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
/// The verdict needs a settled search round plus a tick or two of polling.
fn verdict_bound() -> Duration {
    SEARCH_SETTLE + WATCH_TICK * 5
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

/// A UDP tracker (BEP 15) that answers connects and counts announces. It
/// never answers an announce, so librqbit waits out its retry: every announce
/// that arrives is one the engine sent of its own accord.
async fn tracker(sock: tokio::net::UdpSocket, announces: tokio::sync::mpsc::UnboundedSender<Instant>) {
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
            }
            _ => {}
        }
    }
}

async fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + HANG;
    while !ok() {
        assert!(Instant::now() < deadline, "{what}: not within {HANG:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn have(handle: &Handle, piece: usize) -> bool {
    handle.piece_picture(piece as u32..piece as u32 + 1).map(|p| p.have[0]).unwrap_or(false)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hole_is_searched_reported_skipped_and_still_downloads_when_a_peer_brings_it() {
    let name = "holes.bin";
    let data = payload();
    let bare = make_torrent(name, &data);

    let sock = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("udp://127.0.0.1:{}/announce", sock.local_addr().unwrap().port());
    let (announce_tx, mut announces) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(tracker(sock, announce_tx));

    let (a_dir, b_dir, c_dir) = (fresh_dir("a"), fresh_dir("b"), fresh_dir("c"));
    let _cleanup = Cleanup(vec![a_dir.clone(), b_dir.clone(), c_dir.clone()]);

    // A, the engine under test. Incoming on, so the seeders can dial it.
    write_torrent_settings(&a_dir, &TorrentSettings { listen_choice: Some(true), ..TorrentSettings::default() }).unwrap();
    let a = Engine::new_with_env(a_dir, EngineEnv::local_only()).await.unwrap();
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
    assert_eq!((picture.holders[0], picture.live_peers), (0, 1), "B is connected and does not advertise the piece");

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

    // Quiet the tracker channel: what arrives from here on is the search's.
    tokio::time::sleep(WATCH_TICK).await;
    while announces.try_recv().is_ok() {}

    // (b) AFTER: the player's read parks; the engine searches, then reports
    // the hole; the "shell" releases the read, which returns at once.
    player.seek((MISSING * PIECE) as u64).await.unwrap();
    let parked_at = Instant::now();
    let (outcome, (announced, event, released_at, released)) = tokio::join!(player.read(&mut buf), async {
        let announced = tokio::time::timeout(HANG, announces.recv()).await.expect("the parked read searched").unwrap();
        let event = tokio::time::timeout(verdict_bound(), holes.recv()).await.expect("a hole verdict").unwrap();
        let released_at = Instant::now();
        let released = a.release_player_reads(&ih);
        (announced, event, released_at, released)
    });
    let returned = Instant::now();
    eprintln!(
        "[after] search announce {:?} after the park; hole reported {:?} after the park: {event:?}",
        announced.duration_since(parked_at),
        released_at.duration_since(parked_at)
    );
    assert!(announced.duration_since(parked_at) < WATCH_TICK * 3, "the search starts as soon as no connected peer has the piece");
    assert_eq!(event.info_hash, ih);
    assert_eq!((event.file_idx, event.at), (0, (MISSING * PIECE) as u64));
    assert_eq!((event.gap_start, event.gap_end), ((MISSING * PIECE) as u64, ((MISSING + 1) * PIECE) as u64), "the gap is exactly the missing piece");
    assert_eq!((event.file_len, event.live_peers), (data.len() as u64, 1));
    assert!(released >= 1, "the player's reader was released");
    let release_latency = returned.duration_since(released_at);
    eprintln!("[after] released parked read returned {outcome:?} after {release_latency:?}");
    assert_eq!(outcome.unwrap(), ReadOutcome::Released(PIECE), "a released read of the missing piece answers at once, to the piece's end");
    assert!(release_latency < PROMPT, "a release frees the parked read promptly ({release_latency:?})");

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

    // The release ended with the seek: the missing piece is waited for again.
    player.seek((MISSING * PIECE) as u64).await.unwrap();
    assert!(
        tokio::time::timeout(PARK_PROOF, player.read(&mut buf)).await.is_err(),
        "after its seek a released reader parks on a missing piece again"
    );
    while holes.try_recv().is_ok() {}

    // (b) over HTTP: the player's response (`?player=1`) is released, another
    // reader of the same bytes is not.
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let app = router(Config::local(a.cache_root().to_path_buf()), a.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let range = format!("bytes={}-", MISSING * PIECE);
    let mut players = client.get(format!("{base}/{ih}/0?player=1")).header("Range", &range).send().await.unwrap();
    let mut preview = client.get(format!("{base}/{ih}/0")).header("Range", &range).send().await.unwrap();
    assert_eq!(players.status(), 206);
    assert!(tokio::time::timeout(PARK_PROOF, players.chunk()).await.is_err(), "the player's response parks on the missing piece");
    let released_at = Instant::now();
    a.release_player_reads(&ih);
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
