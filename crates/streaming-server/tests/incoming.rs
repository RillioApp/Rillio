//! Incoming peer connections follow one rule (owner decision 2026-12-04;
//! vendor/README-RILLIO.md, Change 7; `incoming_wanted` in src/engine.rs):
//! open while a torrent is downloading, unless the user turned them off or a
//! SOCKS proxy is configured.
//!
//! Two engines on loopback, each holding half of one torrent's pieces. The
//! engine under test accepts incoming connections; the other has them off and
//! is told the first one's port. The only connection between them is the one
//! the second engine opens, so every byte either side gets crosses a
//! connection the engine under test ACCEPTED. The gates are the engines' own
//! steps (`apply_incoming`, the port watch, a torrent completing); the one
//! clock in here only bounds how long a broken build may hang before failing.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use librqbit::{AddTorrent, AddTorrentOptions};
use librqbit_sha1_wrapper::{ISha1, Sha1};
use rillio_streaming_server::engine::{write_torrent_settings, EngineEnv, Pick};
use rillio_streaming_server::types::{TorrentSettings, TorrentSettingsPatch};
use rillio_streaming_server::Engine;

const PIECE: usize = 16_384;
const PIECES: usize = 4;
/// Failure bound only: how long a broken build may hang before it fails.
const HANG: Duration = Duration::from_secs(60);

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
    let dir = std::env::temp_dir().join(format!("rillio-incoming-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Loopback, no UPnP, and a port of this engine's own (one the system just
/// handed out), so parallel tests never answer on each other's port.
fn loopback_env() -> EngineEnv {
    let free = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
    EngineEnv {
        socks_proxy: None,
        listen_override: None,
        incoming_bind: Ipv4Addr::LOCALHOST.into(),
        incoming_ports: free..free + 1,
        upnp: false,
    }
}

/// Data no other test shares, so its infohash is this test's alone.
fn payload(tag: &str) -> Vec<u8> {
    (0..PIECES * PIECE).map(|i| (i as u8) ^ (tag.len() as u8) ^ (std::process::id() as u8)).collect()
}

/// `data` with every piece outside `have` zeroed (it then fails its hash, so
/// the initial check counts it as missing).
fn write_part(dir: &Path, name: &str, data: &[u8], have: std::ops::Range<usize>) {
    let mut part = vec![0u8; data.len()];
    for p in have {
        part[p * PIECE..(p + 1) * PIECE].copy_from_slice(&data[p * PIECE..(p + 1) * PIECE]);
    }
    std::fs::write(dir.join(name), part).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn opens_while_downloading_exchanges_data_with_an_inbound_peer_and_closes_when_idle() {
    let name = "incoming.bin";
    let data = payload("open");
    let torrent = make_torrent(name, &data);

    // The engine under test: never chose, so incoming is on. Holds the first half.
    let a_dir = fresh_dir("a");
    write_part(&a_dir, name, &data, 0..PIECES / 2);
    let a = Engine::new_with_env(a_dir, loopback_env()).await.unwrap();
    let mut port_rx = a.session().subscribe_incoming_port();

    // Nothing active: no port.
    a.apply_incoming().await;
    let view = a.incoming_view();
    assert_eq!((view.state, view.port), ("waiting", None), "an idle engine has no open port");

    // A download starts: the port opens.
    let a_handle = a.add_blob(torrent.clone(), Pick::Files(vec![0])).await.unwrap();
    tokio::time::timeout(HANG, a_handle.wait_until_initialized()).await.unwrap().unwrap();
    assert_eq!(a_handle.stats().progress_bytes, (PIECES / 2 * PIECE) as u64, "A starts with its half");
    a.apply_incoming().await;
    let port = port_rx.borrow_and_update().expect("a downloading torrent opens the listener");
    let view = a.incoming_view();
    assert_eq!((view.state, view.port, view.peers_connected), ("open", Some(port), 0));

    // The other engine: incoming off, the second half, A's port as its one peer.
    let b_dir = fresh_dir("b");
    write_part(&b_dir, name, &data, PIECES / 2..PIECES);
    let b = Engine::new_with_env(b_dir.clone(), EngineEnv { listen_override: Some(false), ..loopback_env() })
        .await
        .unwrap();
    let b_handle = b
        .session()
        .add_torrent(
            AddTorrent::from_bytes(torrent),
            Some(AddTorrentOptions {
                overwrite: true,
                output_folder: Some(b_dir.to_str().unwrap().to_owned()),
                initial_peers: Some(vec![SocketAddr::from((Ipv4Addr::LOCALHOST, port))]),
                disable_trackers: true,
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();

    // Gate: both complete, so data went both ways over B's connection to A.
    tokio::time::timeout(HANG, a_handle.wait_until_completed()).await.expect("A got nothing from B").unwrap();
    tokio::time::timeout(HANG, b_handle.wait_until_completed()).await.expect("B got nothing from A").unwrap();
    b.apply_incoming().await;
    assert_eq!(b.session().tcp_listen_port(), None, "B never listened: the connection was B's, inbound to A");
    assert!(a.incoming_view().peers_connected >= 1, "A accepted the connection");
    let folder = a.output_folder(&a_handle.info_hash().as_string()).unwrap();
    assert_eq!(std::fs::read(folder.join(name)).unwrap(), data);

    // Finished, nothing else active: the port closes.
    a.apply_incoming().await;
    assert_eq!(*port_rx.borrow_and_update(), None, "an idle engine closes the listener");
    let view = a.incoming_view();
    assert_eq!((view.state, view.port), ("waiting", None));
    assert!(
        tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.is_err(),
        "nothing accepts on the old port"
    );

    b.session().stop().await;
    a.session().stop().await;
}

/// A torrent that stays active: nobody has its data, so it never finishes.
fn never_finishing(tag: &str) -> Vec<u8> {
    make_torrent(&format!("{tag}.bin"), &payload(tag))
}

/// The user's answer, written before an engine starts on `dir`.
fn chose_before_start(dir: &Path, choice: bool) {
    write_torrent_settings(dir, &TorrentSettings { listen_choice: Some(choice), ..TorrentSettings::default() })
        .unwrap();
}

/// The user's answer, given to a running engine (the settings page's path).
async fn choose(engine: &Engine, choice: bool) {
    engine
        .update_torrent_settings(TorrentSettingsPatch { listen_enabled: Some(choice), streaming_mode: None })
        .await
        .unwrap();
}

const SETTINGS_FILE: &str = "torrent-settings.json";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_user_who_chose_off_stays_off_and_on_applies_at_once() {
    let dir = fresh_dir("chose-off");
    chose_before_start(&dir, false);
    let engine = Engine::new_with_env(dir.clone(), loopback_env()).await.unwrap();

    let handle = engine.add_blob(never_finishing("off"), Pick::Files(vec![0])).await.unwrap();
    tokio::time::timeout(HANG, handle.wait_until_initialized()).await.unwrap().unwrap();
    engine.apply_incoming().await;
    let view = engine.incoming_view();
    assert_eq!((view.state, view.port), ("off", None), "a download does not override the user's no");

    // The same torrent, the choice flipped: it was the choice that kept it closed.
    choose(&engine, true).await;
    let view = engine.incoming_view();
    assert_eq!(view.state, "open");
    assert!(view.port.is_some());

    engine.session().stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// The engine reads the settings file once and holds the choice: a damaged
/// file under a running engine changes nothing, and an engine that starts on
/// a damaged file reads it as OFF. A write that fails leaves the held choice
/// as it was (the port stays closed) and is reported.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_or_unwritable_settings_file_never_opens_the_port() {
    let dir = fresh_dir("damaged");
    let engine = Engine::new_with_env(dir.clone(), loopback_env()).await.unwrap();
    choose(&engine, false).await;
    let handle = engine.add_blob(never_finishing("damaged"), Pick::Files(vec![0])).await.unwrap();
    tokio::time::timeout(HANG, handle.wait_until_initialized()).await.unwrap().unwrap();

    // Gate: the file is damaged under the running engine (an older build's
    // in-place write cut short), then the rule is applied.
    for damaged in [&b""[..], b"{\"version\":2,\"listenCho"] {
        std::fs::write(dir.join(SETTINGS_FILE), damaged).unwrap();
        engine.apply_incoming().await;
        assert_eq!(engine.incoming_view().state, "off", "the held choice decides, not the file");
    }

    // Gate: another program holds the file open with no sharing, so the
    // engine's write (a rename over it) cannot land. The write fails loudly and
    // the held refusal stays.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.join(SETTINGS_FILE)).unwrap();
        let refused = engine
            .update_torrent_settings(TorrentSettingsPatch { listen_enabled: Some(true), streaming_mode: None })
            .await;
        assert!(refused.is_err(), "a write that did not land is an error");
        engine.apply_incoming().await;
        assert_eq!(engine.incoming_view().state, "off", "a failed write changes nothing");
        assert_eq!(engine.torrent_settings().listen_choice, Some(false));
        drop(held);
    }
    engine.session().stop().await;

    // A start on a damaged file: off, never the default.
    std::fs::write(dir.join(SETTINGS_FILE), b"").unwrap();
    let restarted = Engine::new_with_env(dir.clone(), loopback_env()).await.unwrap();
    assert_eq!(restarted.torrent_settings().listen_choice, Some(false));
    restarted.apply_incoming().await;
    assert_eq!(restarted.incoming_view().state, "off");
    restarted.session().stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// A UDP tracker (BEP 15) that answers connects and reports the port of every
/// announce. It never answers an announce: librqbit then waits out its retry,
/// so each announce that arrives is one the engine sent of its own accord.
async fn tracker(sock: tokio::net::UdpSocket, ports: tokio::sync::mpsc::UnboundedSender<u16>) {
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
            // Announce: the port is the u16 at offset 96.
            (1, 98..) => {
                let _ = ports.send(u16::from_be_bytes([buf[96], buf[97]]));
            }
            _ => {}
        }
    }
}

async fn next_port(ports: &mut tokio::sync::mpsc::UnboundedReceiver<u16>) -> u16 {
    tokio::time::timeout(HANG, ports.recv()).await.expect("no announce arrived").unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trackers_hear_the_real_port_and_hear_again_when_it_changes() {
    let sock = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("udp://127.0.0.1:{}/announce", sock.local_addr().unwrap().port());
    let (tx, mut ports) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(tracker(sock, tx));

    let dir = fresh_dir("announce");
    let engine = Engine::new_with_env(dir.clone(), loopback_env()).await.unwrap();
    // The same torrent with an announce url (outside the info dict, so the
    // infohash is unchanged).
    let bare = never_finishing("announce");
    let mut torrent = format!("d8:announce{}:{url}", url.len()).into_bytes();
    torrent.extend_from_slice(&bare[1..]);
    let handle = engine.add_blob(torrent, Pick::Files(vec![0])).await.unwrap();
    tokio::time::timeout(HANG, handle.wait_until_initialized()).await.unwrap().unwrap();
    engine.apply_incoming().await;
    let open = engine.incoming_view().port.expect("open while downloading");

    // The first announce already carries the port: the add opened it first.
    assert_eq!(next_port(&mut ports).await, open, "the first announce names the listening port");

    // Turned off: the trackers hear port 0 at once, not at the next interval.
    choose(&engine, false).await;
    assert_eq!(next_port(&mut ports).await, 0, "closing re-announces without a port");

    // And back on.
    choose(&engine, true).await;
    let reopened = engine.incoming_view().port.expect("open again");
    assert_eq!(next_port(&mut ports).await, reopened, "reopening re-announces the port");

    engine.session().stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proxy_keeps_it_off_whatever_the_choice() {
    let dir = fresh_dir("proxy");
    chose_before_start(&dir, true);
    // Nothing listens there: the outgoing side fails, which is not what is tested.
    let env = EngineEnv { socks_proxy: Some("socks5://127.0.0.1:9".to_owned()), ..loopback_env() };
    let engine = Engine::new_with_env(dir, env).await.unwrap();

    let handle = engine.add_blob(never_finishing("proxy"), Pick::Files(vec![0])).await.unwrap();
    tokio::time::timeout(HANG, handle.wait_until_initialized()).await.unwrap().unwrap();
    engine.apply_incoming().await;
    let view = engine.incoming_view();
    assert_eq!((view.state, view.port), ("proxy", None));
    assert_eq!(engine.session().tcp_listen_port(), None, "no listener: the address behind the proxy is never published");

    engine.session().stop().await;
}
