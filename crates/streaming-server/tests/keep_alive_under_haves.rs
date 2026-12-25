//! A keep-alive goes out on time while pieces complete (vendored librqbit
//! Change 11, review round 3 of fix/torrent-holes, F4).
//!
//! librqbit's writer waited for its next message under a fresh
//! `timeout(keep_alive_interval)` each time round its loop, and a completed
//! piece's Have broadcast that the peer does not need (it has the piece)
//! went round the loop without writing anything. So while pieces completed
//! more often than the interval, a peer that has them heard nothing at all,
//! and an engine that drops a connection silent for
//! [`PEER_READ_WRITE_TIMEOUT`] (ours) dropped us.
//!
//! B here is a bare peer speaking the wire protocol by hand: it has every
//! piece and never unchokes, so the engine under test (A) never asks it for
//! anything and every Have A broadcasts is one B does not need. A downloads
//! the torrent from C, a real seeder, held to about a piece a second. Every
//! message A sends B is timed; the longest silence must stay under the
//! keep-alive interval plus a margin.

use std::net::{Ipv4Addr, SocketAddr};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use librqbit::{AddTorrent, AddTorrentOptions};
use librqbit_sha1_wrapper::{ISha1, Sha1};
use rillio_streaming_server::engine::{EngineEnv, Handle, PEER_KEEP_ALIVE, PEER_READ_WRITE_TIMEOUT};
use rillio_streaming_server::Engine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PIECE: usize = 16_384;
/// Enough pieces to keep A downloading past the observation window at the
/// rate below.
const PIECES: usize = 64;
/// A's download rate: about a piece a second, so Have broadcasts come
/// far more often than the keep-alive interval.
const DOWNLOAD_BPS: u32 = PIECE as u32;
/// How long A's writes to B are watched: past one keep-alive interval by
/// half of one.
const WATCH: Duration = Duration::from_secs(PEER_KEEP_ALIVE.as_secs() * 3 / 2);
/// What a keep-alive may come late by: the writer's own wake-up and the
/// loopback.
const SLACK: Duration = Duration::from_secs(2);
/// Failure bound only.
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
    let dir = std::env::temp_dir().join(format!("rillio-keepalive-{tag}-{}", std::process::id()));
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

/// What B heard from A: when, and the message id (`None`: a keep-alive).
type Heard = Arc<Mutex<Vec<(Instant, Option<u8>)>>>;

/// B: accept A, shake hands, say it has every piece, never unchoke, and log
/// every message A sends. It keeps A from timing it out with keep-alives of
/// its own.
async fn bare_seeder(listener: tokio::net::TcpListener, info_hash: [u8; 20], heard: Heard) {
    let (stream, _) = listener.accept().await.unwrap();
    let (mut rd, mut wr) = tokio::io::split(stream);
    let mut theirs = [0u8; 68];
    rd.read_exact(&mut theirs).await.unwrap();
    assert_eq!(&theirs[28..48], &info_hash, "A asks for this torrent");
    let mut hello = vec![19u8];
    hello.extend_from_slice(b"BitTorrent protocol");
    hello.extend_from_slice(&[0; 8]); // no extensions: no PEX, no metadata exchange
    hello.extend_from_slice(&info_hash);
    hello.extend_from_slice(b"-XX0001-barepeer0001");
    let bits = PIECES.div_ceil(8);
    let mut bitfield = vec![0xffu8; bits];
    if PIECES % 8 != 0 {
        bitfield[bits - 1] = 0xffu8 << (8 - PIECES % 8);
    }
    hello.extend_from_slice(&((bits + 1) as u32).to_be_bytes());
    hello.push(5);
    hello.extend_from_slice(&bitfield);
    wr.write_all(&hello).await.unwrap();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            if wr.write_all(&[0, 0, 0, 0]).await.is_err() {
                return;
            }
        }
    });
    loop {
        let mut len = [0u8; 4];
        if rd.read_exact(&mut len).await.is_err() {
            return;
        }
        let len = u32::from_be_bytes(len) as usize;
        if len == 0 {
            heard.lock().unwrap().push((Instant::now(), None));
            continue;
        }
        let mut body = vec![0u8; len];
        if rd.read_exact(&mut body).await.is_err() {
            return;
        }
        heard.lock().unwrap().push((Instant::now(), Some(body[0])));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_that_needs_no_have_still_gets_its_keep_alive() {
    assert!(PEER_KEEP_ALIVE + SLACK < PEER_READ_WRITE_TIMEOUT, "a keep-alive comes before the timeout");
    let name = "haves.bin";
    let salt = std::process::id() as u8;
    let data: Vec<u8> = (0..PIECES * PIECE).map(|i| (i as u8).wrapping_mul(13) ^ (i >> 11) as u8 ^ salt).collect();
    let torrent = make_torrent(name, &data);
    let info_hash: [u8; 20] = librqbit::torrent_from_bytes::<librqbit::ByteBuf>(&torrent).unwrap().info_hash.0;
    let (a_dir, c_dir) = (fresh_dir("a"), fresh_dir("c"));
    let _cleanup = Cleanup(vec![a_dir.clone(), c_dir.clone()]);
    std::fs::write(c_dir.join(name), &data).unwrap();

    let heard: Heard = Arc::default();
    let b = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let b_addr = b.local_addr().unwrap();
    tokio::spawn(bare_seeder(b, info_hash, heard.clone()));

    // A dials B; C dials A and seeds it, slowly.
    let a = Engine::new_with_env(a_dir.clone(), EngineEnv::local_only()).await.unwrap();
    a.session().ratelimits.set_download_bps(NonZeroU32::new(DOWNLOAD_BPS));
    let a_handle = add(&a, &a_dir, torrent.clone(), vec![b_addr]).await;
    let a_port = a
        .session()
        .set_incoming(
            Some(librqbit::IncomingConfig { bind: Ipv4Addr::LOCALHOST.into(), ports: 0..1, upnp: false }),
            std::collections::HashSet::from([a_handle.info_hash()]),
        )
        .await
        .unwrap()
        .expect("A listens");
    let c = Engine::new_with_env(c_dir.clone(), EngineEnv { listen_override: Some(false), ..EngineEnv::local_only() }).await.unwrap();
    let _c_handle = add(&c, &c_dir, torrent, vec![SocketAddr::from((Ipv4Addr::LOCALHOST, a_port))]).await;

    let deadline = Instant::now() + HANG;
    while heard.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "A talks to B: not within {HANG:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let watched_from = Instant::now();
    let had_before = a_handle.stats().progress_bytes;
    tokio::time::sleep(WATCH).await;
    let watched_to = Instant::now();
    let had_after = a_handle.stats().progress_bytes;

    let heard = heard.lock().unwrap().clone();
    let times: Vec<Instant> = std::iter::once(watched_from)
        .chain(heard.iter().map(|(t, _)| *t).filter(|t| *t > watched_from && *t <= watched_to))
        .chain(std::iter::once(watched_to))
        .collect();
    let longest = times.windows(2).map(|w| w[1] - w[0]).max().unwrap();
    let pieces_meanwhile = (had_after - had_before) / PIECE as u64;
    let summary: Vec<String> = heard
        .iter()
        .map(|(t, id)| format!("+{:.1}s {}", t.saturating_duration_since(watched_from).as_secs_f64(), id.map_or("keep-alive".into(), |i| format!("id {i}"))))
        .collect();
    eprintln!(
        "[haves] {pieces_meanwhile} pieces completed in the {WATCH:?} watched; B heard {summary:?}; the longest silence {longest:?} (keep-alive every {PEER_KEEP_ALIVE:?})"
    );
    assert!(
        pieces_meanwhile as u128 >= WATCH.as_millis() / 2000,
        "pieces kept completing while A's writes to B were watched (the case under test): {pieces_meanwhile}"
    );
    assert!(had_after < (PIECES * PIECE) as u64, "and A was still downloading at the end");
    assert!(longest <= PEER_KEEP_ALIVE + SLACK, "A went silent towards B for {longest:?}, past the keep-alive interval {PEER_KEEP_ALIVE:?}");

    c.session().stop().await;
    a.session().stop().await;
}
