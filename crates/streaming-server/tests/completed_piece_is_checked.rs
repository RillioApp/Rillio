//! A piece whose last chunk is being written when its peer dies is still
//! checked, and downloads (vendored librqbit Change 10).
//!
//! The race, as review round 2 of fix/torrent-holes met it (the setup of
//! `torrent_holes::a_holder_being_redialed_is_never_a_hole` failed once,
//! one piece never arriving): a peer's chunk passes the steal check and goes
//! to the disk writer; the peer dies (here: its corrupt piece fails its
//! hash), and Change 9 releases its reserved pieces, resetting their chunk
//! bits; then the write marks its chunk, which completes the piece. Before
//! Change 10 the writer found no reservation and returned without checking:
//! every chunk bit set, the piece neither had nor queued for a check, so the
//! next peer's copy was "done by someone else" and the piece never
//! downloaded.
//!
//! The probe sink (why this test needs the `probe` feature) holds each write
//! between the steal check and the marking for [`WRITE_HOLD`], so the death
//! lands inside the window every run; the second seeder (B) connects only
//! after the death, so nobody re-reserves the piece while the write is held.
//! Measured on 2026-12-18 before the fix: 3 runs of 3 lost piece 7 (had
//! every piece but 6 and 7 after 20 s); after it, 3 of 3 pass in about 4 s.
//! Review round 3 added the check that the piece, once had, is not
//! downloaded again (it was, from B, until a had piece left the queue).

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use librqbit::rillio_probe::ProbeEvent;
use librqbit::{AddTorrent, AddTorrentOptions};
use librqbit_sha1_wrapper::{ISha1, Sha1};
use rillio_streaming_server::engine::{EngineEnv, Handle};
use rillio_streaming_server::Engine;

const PIECE: usize = 16_384;
const PIECES: usize = 16;
/// The piece C serves corrupt (and B lacks), so C dies on it.
const CORRUPT: usize = 6;
/// How long the sink holds every write between the steal check and the
/// marking: far longer than a peer's death takes to be handled on loopback
/// (well under a millisecond), short enough that 16 pieces stay quick.
const WRITE_HOLD: Duration = Duration::from_millis(50);
/// Failure bound only: how long a broken build may hang before it fails.
const HANG: Duration = Duration::from_secs(20);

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
    let dir = std::env::temp_dir().join(format!("rillio-checked-{tag}-{}", std::process::id()));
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

fn have(handle: &Handle, piece: usize) -> bool {
    handle.piece_picture(piece as u32..piece as u32 + 1).map(|p| p.first_is_had()).unwrap_or(false)
}

async fn add(engine: &Engine, dir: &std::path::Path, torrent: Vec<u8>, peers: Vec<SocketAddr>) -> Handle {
    let handle = engine
        .session()
        .add_torrent(
            AddTorrent::from_bytes(torrent),
            Some(AddTorrentOptions {
                overwrite: true,
                output_folder: Some(dir.to_str().unwrap().to_owned()),
                initial_peers: Some(peers),
                disable_trackers: true,
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    tokio::time::timeout(HANG, handle.wait_until_initialized()).await.unwrap().unwrap();
    handle
}

async fn listen(engine: &Engine, handle: &Handle) -> u16 {
    engine
        .session()
        .set_incoming(
            Some(librqbit::IncomingConfig { bind: Ipv4Addr::LOCALHOST.into(), ports: 0..1, upnp: false }),
            std::collections::HashSet::from([handle.info_hash()]),
        )
        .await
        .unwrap()
        .expect("listens")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_piece_completed_after_its_peer_died_is_checked_and_had() {
    // Every write start and every death, in order of arrival.
    let writes: Arc<Mutex<Vec<(Instant, SocketAddr, u32)>>> = Arc::default();
    let deaths: Arc<Mutex<Vec<(Instant, SocketAddr)>>> = Arc::default();
    {
        let (writes, deaths) = (writes.clone(), deaths.clone());
        assert!(
            librqbit::rillio_probe::install(move |event| match event {
                ProbeEvent::ChunkWriteStarting { addr, piece, .. } => {
                    writes.lock().unwrap().push((Instant::now(), addr, piece));
                    std::thread::sleep(WRITE_HOLD);
                }
                ProbeEvent::Died { addr, incoming: false, .. } => deaths.lock().unwrap().push((Instant::now(), addr)),
                _ => {}
            }),
            "this test binary installs the only probe sink"
        );
    }

    let name = "checked.bin";
    let salt = std::process::id() as u8;
    let data: Vec<u8> = (0..PIECES * PIECE).map(|i| (i as u8).wrapping_mul(13) ^ (i >> 9) as u8 ^ salt).collect();
    let torrent = make_torrent(name, &data);
    let (a_dir, b_dir, c_dir) = (fresh_dir("a"), fresh_dir("b"), fresh_dir("c"));
    let _cleanup = Cleanup(vec![a_dir.clone(), b_dir.clone(), c_dir.clone()]);

    // C: the whole file, verified, then its copy of CORRUPT goes bad.
    std::fs::write(c_dir.join(name), &data).unwrap();
    let c = Engine::new_with_env(c_dir.clone(), EngineEnv::local_only()).await.unwrap();
    let c_handle = add(&c, &c_dir, torrent.clone(), Vec::new()).await;
    let c_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, listen(&c, &c_handle).await));
    {
        use std::io::{Seek, Write};
        let mut f = std::fs::OpenOptions::new().write(true).open(c_dir.join(name)).unwrap();
        f.seek(std::io::SeekFrom::Start((CORRUPT * PIECE) as u64)).unwrap();
        f.write_all(&vec![0xEE; PIECE]).unwrap();
    }

    // A dials C and downloads from it until CORRUPT fails its hash and C dies.
    let a = Engine::new_with_env(a_dir.clone(), EngineEnv::local_only()).await.unwrap();
    let handle = add(&a, &a_dir, torrent.clone(), vec![c_addr]).await;
    let a_port = listen(&a, &handle).await;
    let deadline = Instant::now() + HANG;
    let died_at = loop {
        if let Some((at, _)) = deaths.lock().unwrap().iter().find(|(_, addr)| *addr == c_addr) {
            break *at;
        }
        assert!(Instant::now() < deadline, "C dies on its corrupt piece: not within {HANG:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    // The race was set up: a write of one of C's good pieces was held across
    // C's death (else this test proves nothing).
    let held: Vec<(Instant, u32)> = writes
        .lock()
        .unwrap()
        .iter()
        .filter(|(at, addr, piece)| *addr == c_addr && *piece as usize != CORRUPT && *at <= died_at && died_at < *at + WRITE_HOLD)
        .map(|(at, _, piece)| (*at, *piece))
        .collect();
    let held_pieces: Vec<u32> = held.iter().map(|(_, piece)| *piece).collect();
    eprintln!("[checked] C died; writes of C's held across the death: pieces {held_pieces:?}");
    let held_until = held.iter().map(|(at, _)| *at + WRITE_HOLD).max().expect("a write of C's was held across C's death");
    // Those writes finish before anyone else can reserve their pieces again:
    // B starts only once the last hold is over (a reservation by B inside
    // the hold would hide the race, as C's write would then complete B's
    // reservation and check the piece).
    tokio::time::sleep_until((held_until + WRITE_HOLD).into()).await;
    let held = held_pieces;

    // B: every piece but CORRUPT, dialing A only now.
    let mut part = data.clone();
    part[CORRUPT * PIECE..(CORRUPT + 1) * PIECE].fill(0);
    std::fs::write(b_dir.join(name), part).unwrap();
    let b = Engine::new_with_env(b_dir.clone(), EngineEnv { listen_override: Some(false), ..EngineEnv::local_only() }).await.unwrap();
    let _b_handle = add(&b, &b_dir, torrent, vec![SocketAddr::from((Ipv4Addr::LOCALHOST, a_port))]).await;

    let deadline = Instant::now() + HANG;
    while !(0..PIECES).filter(|&p| p != CORRUPT).all(|p| have(&handle, p)) {
        assert!(
            Instant::now() < deadline,
            "A gets every piece but the corrupt one: not within {HANG:?}; had {:?}, held {held:?}",
            (0..PIECES).filter(|&p| have(&handle, p)).collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!have(&handle, CORRUPT), "the corrupt piece is never had");
    // Review round 3, F6: C's death put its pieces back in the download
    // queue, and the late write then completed and checked one of them.
    // Had, it leaves the queue: nobody downloads it again (a copy that
    // completed it a second time would count it, and announce it, twice).
    let again: Vec<(SocketAddr, u32)> = writes
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, addr, piece)| *addr != c_addr && held.contains(piece))
        .map(|(_, addr, piece)| (*addr, *piece))
        .collect();
    assert!(again.is_empty(), "a piece completed by the late write was downloaded again: {again:?}");
    let folder = a_dir.join(name);
    let on_disk = std::fs::read(&folder).unwrap();
    for p in (0..PIECES).filter(|&p| p != CORRUPT) {
        assert_eq!(&on_disk[p * PIECE..(p + 1) * PIECE], &data[p * PIECE..(p + 1) * PIECE], "piece {p} on disk is the real bytes");
    }

    b.session().stop().await;
    c.session().stop().await;
    a.session().stop().await;
}
