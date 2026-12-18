//! An engine built local-only ([`EngineEnv::local_only`], what every test
//! and tool builds with `Engine::new`) reaches nothing outside this machine:
//! no DHT, no bundled public tracker (on a `.torrent` add, a magnet add or a
//! peer search), no UPnP, and so no peer address from off the machine.
//!
//! Review round 2 of fix/torrent-holes found a public address (this
//! machine's own, as a public tracker saw it) in the peer list of a
//! local-only test: every managed add announced to the bundled public
//! trackers, and the DHT bootstrapped from public routers.
//!
//! Two kinds of proof: what the engine is set up to talk to (the DHT, each
//! torrent's tracker list), and what it heard while it ran (every peer
//! address a discovery source handed it and every address it dialed, through
//! librqbit's probe sink, which is why this test needs the `probe` feature).

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use librqbit::rillio_probe::ProbeEvent;
use librqbit_sha1_wrapper::{ISha1, Sha1};
use rillio_streaming_server::engine::Pick;
use rillio_streaming_server::holes::Role;
use rillio_streaming_server::Engine;

const PIECE: usize = 16_384;

/// How long the engine runs while what it hears is recorded. Measured before
/// the fix (2026-12-18, this test): the first off-machine address arrived
/// within this window on every run (see the report of review round 2).
const OBSERVE: Duration = Duration::from_secs(15);

fn torrent_with_tracker(name: &str, data: &[u8], tracker: &str) -> Vec<u8> {
    torrent_with_trackers(name, data, &[tracker])
}

/// A `.torrent` whose `announce` is the first of `trackers` and whose
/// `announce-list` names each, one tier apiece.
fn torrent_with_trackers(name: &str, data: &[u8], trackers: &[&str]) -> Vec<u8> {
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
    let mut t = format!("d8:announce{}:{}13:announce-listl", trackers[0].len(), trackers[0]).into_bytes();
    for tracker in trackers {
        t.extend_from_slice(format!("l{}:{tracker}e", tracker.len()).as_bytes());
    }
    t.extend_from_slice(b"e4:info");
    t.extend_from_slice(&info);
    t.extend_from_slice(b"e");
    t
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_only_engine_reaches_nothing_off_this_machine() {
    let heard: Arc<Mutex<Vec<(SocketAddr, String)>>> = Arc::default();
    {
        let heard = heard.clone();
        assert!(
            librqbit::rillio_probe::install(move |event| {
                let seen = match event {
                    ProbeEvent::Discovered { addr, source, .. } => Some((addr, format!("discovered from {source:?}"))),
                    ProbeEvent::DialSyscall { addr, .. } => Some((addr, "dialed".to_owned())),
                    ProbeEvent::Handshaked { addr, incoming, .. } => Some((addr, format!("handshaked (incoming {incoming})"))),
                    _ => None,
                };
                if let Some(seen) = seen {
                    heard.lock().unwrap().push(seen);
                }
            }),
            "this test binary installs the only probe sink"
        );
    }
    let dir = std::env::temp_dir().join(format!("rillio-local-only-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let engine = Engine::new(dir.clone()).await.unwrap();

    // Everything wrong is collected and reported at the end, all at once.
    let mut wrong: Vec<String> = Vec::new();

    // Set up to talk to nobody else: no DHT.
    if engine.session().get_dht().is_some() {
        wrong.push("it runs a DHT (which bootstraps from public routers)".into());
    }

    // A `.torrent` add with a loopback tracker of its own, read by a player
    // (which opens the incoming port), and a peer search for it.
    let tracker = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let tracker_url = format!("udp://127.0.0.1:{}/announce", tracker.local_addr().unwrap().port());
    let data: Vec<u8> = (0..4 * PIECE).map(|i| (i as u8) ^ (std::process::id() as u8)).collect();
    let handle = engine.add_blob(torrent_with_tracker("local-only.bin", &data, &tracker_url), Pick::Files(vec![0])).await.unwrap();
    handle.wait_until_initialized().await.unwrap();
    let trackers: Vec<String> = handle.shared().trackers.iter().map(|t| t.to_string()).collect();
    if trackers != vec![tracker_url.clone()] {
        wrong.push(format!("a `.torrent` add announces to {} trackers, not just its own loopback one: {trackers:?}", trackers.len()));
    }
    // A `.torrent` whose own list also names a tracker off this machine
    // (review round 3, F7): only the loopback one is announced to. 0.0.0.0
    // stands for any address off the machine; a packet for it never leaves
    // the machine, so the run that showed this check failing sent nothing.
    let off_machine = "udp://0.0.0.0:6969/announce";
    let other: Vec<u8> = data.iter().map(|b| b ^ 0x5a).collect();
    let mixed = engine
        .add_blob(torrent_with_trackers("mixed.bin", &other, &[off_machine, &tracker_url]), Pick::Files(vec![0]))
        .await
        .unwrap();
    mixed.wait_until_initialized().await.unwrap();
    let trackers: Vec<String> = mixed.shared().trackers.iter().map(|t| t.to_string()).collect();
    if trackers != vec![tracker_url.clone()] {
        wrong.push(format!("a `.torrent` naming a tracker off this machine announces to {trackers:?}, not just its loopback one"));
    }
    let _player = engine.player_reader(&handle, 0, Role::Player).unwrap();
    engine.apply_incoming().await;
    let searched = handle.search_peers_now(&[]);

    // A magnet add (the stream route's and /create's path), for an infohash
    // nobody serves: it stays resolving while the window runs.
    let magnet = {
        let engine = engine.clone();
        let own = vec![tracker_url.clone()];
        tokio::spawn(async move { engine.add_magnet(&"7c".repeat(20), &own, Pick::Files(vec![0])).await })
    };

    tokio::time::sleep(OBSERVE).await;
    magnet.abort();
    eprintln!("[local-only] search: {searched:?}, round {:?}", handle.peer_search_round());
    let heard = heard.lock().unwrap().clone();
    let off: Vec<&(SocketAddr, String)> = heard.iter().filter(|(addr, _)| !addr.ip().is_loopback()).collect();
    eprintln!("[local-only] {} peer addresses heard or dialed, {} off this machine: {off:?}", heard.len(), off.len());
    if !off.is_empty() {
        wrong.push(format!("it heard of or dialed {} addresses off this machine: {off:?}", off.len()));
    }
    assert!(wrong.is_empty(), "a local-only engine reaches off this machine:\n{}", wrong.join("\n"));

    engine.session().stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}
