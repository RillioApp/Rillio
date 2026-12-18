//! Two engines with nothing to ask of each other stay connected
//! ([`PEER_KEEP_ALIVE`], vendored librqbit Change 11).
//!
//! Before: librqbit sent a keep-alive every 120 s while the engine drops a
//! connection silent for [`PEER_READ_WRITE_TIMEOUT`] (60 s), so an idle
//! connection between two engines died at 60 s, and an incoming peer that
//! dies is never redialed. Review round 2 of fix/torrent-holes saw it as the
//! seeder without the missing piece dying 60 s after its last piece.
//!
//! A and B both lack the same piece and have everything else: neither is
//! interested in the other, and neither is finished, so nothing but the
//! keep-alives crosses the connection. It is watched past the timeout.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use librqbit::{AddTorrent, AddTorrentOptions};
use librqbit_sha1_wrapper::{ISha1, Sha1};
use rillio_streaming_server::engine::{EngineEnv, Handle, PEER_KEEP_ALIVE, PEER_READ_WRITE_TIMEOUT};
use rillio_streaming_server::Engine;

const PIECE: usize = 16_384;
const PIECES: usize = 4;
/// The piece neither engine has.
const MISSING: usize = 2;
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
    let dir = std::env::temp_dir().join(format!("rillio-idle-{tag}-{}", std::process::id()));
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

/// Every peer of `handle` as "address state errors=N".
fn peers(handle: &Handle) -> Vec<String> {
    let snapshot = handle.live().expect("live").per_peer_stats_snapshot(serde_json::from_str(r#"{"state":"All"}"#).unwrap());
    let mut out: Vec<String> =
        snapshot.peers.iter().map(|(addr, p)| format!("{addr} {} errors={}", p.state, p.counters.errors)).collect();
    out.sort();
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_connection_outlives_the_read_timeout() {
    assert!(PEER_KEEP_ALIVE < PEER_READ_WRITE_TIMEOUT, "a keep-alive comes before the timeout");
    let name = "idle.bin";
    let salt = std::process::id() as u8;
    let data: Vec<u8> = (0..PIECES * PIECE).map(|i| (i as u8).wrapping_mul(7) ^ (i >> 10) as u8 ^ salt).collect();
    let mut part = data.clone();
    part[MISSING * PIECE..(MISSING + 1) * PIECE].fill(0);
    let torrent = make_torrent(name, &data);
    let (a_dir, b_dir) = (fresh_dir("a"), fresh_dir("b"));
    let _cleanup = Cleanup(vec![a_dir.clone(), b_dir.clone()]);
    std::fs::write(a_dir.join(name), &part).unwrap();
    std::fs::write(b_dir.join(name), &part).unwrap();

    // A listens; B dials it (on A, B is an incoming peer: never redialed).
    let a = Engine::new_with_env(a_dir.clone(), EngineEnv::local_only()).await.unwrap();
    let a_handle = add(&a, &a_dir, torrent.clone(), Vec::new()).await;
    let a_port = a
        .session()
        .set_incoming(
            Some(librqbit::IncomingConfig { bind: Ipv4Addr::LOCALHOST.into(), ports: 0..1, upnp: false }),
            std::collections::HashSet::from([a_handle.info_hash()]),
        )
        .await
        .unwrap()
        .expect("A listens");
    let b = Engine::new_with_env(b_dir.clone(), EngineEnv { listen_override: Some(false), ..EngineEnv::local_only() }).await.unwrap();
    let b_handle = add(&b, &b_dir, torrent, vec![SocketAddr::from((Ipv4Addr::LOCALHOST, a_port))]).await;

    let deadline = Instant::now() + HANG;
    while a_handle.live().expect("live").stats_snapshot().peer_stats.live == 0 {
        assert!(Instant::now() < deadline, "B connects to A: not within {HANG:?}; {:?}", peers(&a_handle));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let connected = Instant::now();

    // Past the read timeout by one keep-alive interval: without keep-alives
    // the connection would have been dropped by then.
    tokio::time::sleep(PEER_READ_WRITE_TIMEOUT + PEER_KEEP_ALIVE).await;
    // A's own address, which B passes on by PEX, is dialed and refused as
    // ourselves: not the connection under test.
    let own = format!("127.0.0.1:{a_port} ");
    let on_a: Vec<String> = peers(&a_handle).into_iter().filter(|p| !p.starts_with(&own)).collect();
    let on_b = peers(&b_handle);
    eprintln!("[idle] after {:?} idle: on A {on_a:?}; on B {on_b:?}", connected.elapsed());
    assert!(
        on_a.len() == 1 && on_a[0].ends_with("live errors=0"),
        "B is still connected to A, never dropped: on A {on_a:?}"
    );
    assert!(on_b.iter().any(|p| p.ends_with("live errors=0")), "and A to B: on B {on_b:?}");

    b.session().stop().await;
    a.session().stop().await;
}
