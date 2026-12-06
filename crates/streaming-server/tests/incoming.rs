//! Incoming peer connections follow one rule (vendor/README-RILLIO.md,
//! Change 7; `incoming_wanted` and `Engine::wanted_now` in src/engine.rs):
//! once the user turned them on (off by default, owner 2026-12-06), open
//! while someone wants a torrent's bytes (a reader, an add, an explicit
//! download), only for the torrents wanted, unless a SOCKS proxy is set.
//!
//! The gates are the engines' own steps (`apply_incoming`, the announce
//! watch, a torrent completing, a handshake answered or refused); the one
//! clock in here only bounds how long a broken build may hang before failing.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use librqbit::{AddTorrent, AddTorrentOptions};
use librqbit_sha1_wrapper::{ISha1, Sha1};
use rillio_streaming_server::engine::{write_torrent_settings, EngineEnv, Handle, Pick};
use rillio_streaming_server::types::{TorrentSettings, TorrentSettingsPatch, INCOMING_DEFAULT};
use rillio_streaming_server::Engine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PIECE: usize = 16_384;
const PIECES: usize = 4;
/// Failure bound only: how long a broken build may hang before it fails.
const HANG: Duration = Duration::from_secs(60);
const SETTINGS_FILE: &str = "torrent-settings.json";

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

/// A folder of this process's own (other worktrees may run these tests at
/// the same time); removed by [`Cleanup`].
fn fresh_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rillio-incoming-{tag}-{}", std::process::id()));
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

/// Loopback, no UPnP, and a port the system picks when the listener opens
/// (no free-port check that another test could race).
fn loopback_env() -> EngineEnv {
    EngineEnv::local_only()
}

/// Data no other test shares, so its infohash is this test's alone.
fn payload(tag: &str) -> Vec<u8> {
    (0..PIECES * PIECE).map(|i| (i as u8) ^ (tag.len() as u8) ^ (std::process::id() as u8) ^ tag.as_bytes()[0]).collect()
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

/// A torrent that keeps downloading: nobody has its data, so it never finishes.
fn never_finishing(tag: &str) -> Vec<u8> {
    make_torrent(&format!("{tag}.bin"), &payload(tag))
}

/// A reader on the torrent's file, as a player's stream is (open until dropped).
fn read(handle: &Handle) -> impl Send {
    handle.clone().stream(0).unwrap()
}

async fn added(engine: &Engine, torrent: Vec<u8>) -> Handle {
    let handle = engine.add_blob(torrent, Pick::Files(vec![0])).await.unwrap();
    tokio::time::timeout(HANG, handle.wait_until_initialized()).await.unwrap().unwrap();
    handle
}

/// The user's answer, written before an engine starts on `dir`.
fn chose_before_start(dir: &Path, choice: bool) {
    write_torrent_settings(dir, &TorrentSettings { listen_choice: Some(choice), ..TorrentSettings::default() })
        .unwrap();
}

/// The user's answer, given to a running engine (the settings page's path).
async fn choose(engine: &Engine, choice: bool) {
    engine
        .update_torrent_settings(TorrentSettingsPatch { listen_enabled: Some(choice), streaming_mode: None, probe_colour: None })
        .await
        .unwrap();
}

/// A BitTorrent handshake for `info_hash` on a fresh connection to `port`:
/// `true` if the engine answered with its own handshake, `false` if it
/// closed the connection.
async fn handshake_answered(port: u16, info_hash: [u8; 20]) -> bool {
    let mut conn = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.unwrap();
    let mut hello = vec![19u8];
    hello.extend_from_slice(b"BitTorrent protocol");
    hello.extend_from_slice(&[0u8; 8]);
    hello.extend_from_slice(&info_hash);
    hello.extend_from_slice(b"-TS0001-incomingtest");
    conn.write_all(&hello).await.unwrap();
    let mut reply = [0u8; 68];
    match tokio::time::timeout(HANG, conn.read_exact(&mut reply)).await.expect("neither answered nor closed") {
        Ok(_) => {
            assert_eq!(&reply[28..48], &info_hash, "the answer is for the torrent asked");
            true
        }
        Err(_) => false,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn opens_for_a_reader_exchanges_data_with_an_inbound_peer_and_closes_when_done() {
    let name = "incoming.bin";
    let data = payload("open");
    let torrent = make_torrent(name, &data);

    // The engine under test: incoming chosen on. Holds the first half.
    let a_dir = fresh_dir("a");
    let b_dir = fresh_dir("b");
    let _cleanup = Cleanup(vec![a_dir.clone(), b_dir.clone()]);
    chose_before_start(&a_dir, true);
    write_part(&a_dir, name, &data, 0..PIECES / 2);
    let a = Engine::new_with_env(a_dir, loopback_env()).await.unwrap();
    let mut announced = a.session().subscribe_incoming();

    // Nothing wanted: no port.
    a.apply_incoming().await;
    let view = a.incoming_view();
    assert_eq!((view.state, view.port), ("waiting", None), "an idle engine has no open port");

    // A player reads it: the port opens, for this torrent.
    let a_handle = added(&a, torrent.clone()).await;
    assert_eq!(a_handle.stats().progress_bytes, (PIECES / 2 * PIECE) as u64, "A starts with its half");
    let reader = read(&a_handle);
    a.apply_incoming().await;
    let port = announced.borrow_and_update().port_for(&a_handle.info_hash()).expect("a read torrent is announced");
    let view = a.incoming_view();
    assert_eq!((view.state, view.port, view.peers_connected), ("open", Some(port), 0));

    // The other engine: incoming off, the second half, A's port as its one peer.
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
    assert!(a.incoming_view().peers_connected >= 1, "A took B as a live peer");
    let folder = a.output_folder(&a_handle.info_hash().as_string()).unwrap();
    assert_eq!(std::fs::read(folder.join(name)).unwrap(), data);

    // Finished (the reader is still open, but no bytes are wanted): closed.
    a.apply_incoming().await;
    assert_eq!(announced.borrow_and_update().port, None, "a finished torrent closes the listener");
    let view = a.incoming_view();
    assert_eq!((view.state, view.port), ("waiting", None));
    assert!(
        tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.is_err(),
        "nothing accepts on the old port"
    );
    drop(reader);

    b.session().stop().await;
    a.session().stop().await;
}

/// "Wanted" is demand, not "unfinished": a torrent that keeps downloading
/// with nobody reading it (what librqbit does with every unpaused torrent it
/// restores at launch) keeps the port closed; a reader or a pin (an explicit
/// download) opens it, for that torrent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restored_download_nobody_reads_keeps_the_port_closed() {
    let dir = fresh_dir("restored");
    let _cleanup = Cleanup(vec![dir.clone()]);
    chose_before_start(&dir, true);
    let first = Engine::new_with_env(dir.clone(), loopback_env()).await.unwrap();
    let handle = added(&first, never_finishing("restored")).await;
    let ih = handle.info_hash();
    first.session().stop().await;
    drop(handle);

    // Launch: librqbit restores it, and it downloads again.
    let engine = Engine::new_with_env(dir.clone(), loopback_env()).await.unwrap();
    let handle = engine.get(&ih.as_string()).expect("restored at launch");
    tokio::time::timeout(HANG, handle.wait_until_initialized()).await.unwrap().unwrap();
    assert!(
        handle.with_state(|s| matches!(s, librqbit::ManagedTorrentState::Live(_))) && !handle.stats().finished,
        "a restored unfinished torrent is live and downloading at launch"
    );
    engine.apply_incoming().await;
    let view = engine.incoming_view();
    assert_eq!((view.state, view.port), ("waiting", None), "a restored download nobody reads opens nothing");

    // A player opens it: open. Gate: the supervisor is woken by the stream
    // itself; the explicit apply makes the check deterministic.
    let reader = read(&handle);
    engine.apply_incoming().await;
    assert_eq!(engine.incoming_view().state, "open");
    drop(reader);
    engine.apply_incoming().await;
    assert_eq!(engine.incoming_view().state, "waiting", "the reader left");

    // "Download to cache" (a pin) while it downloads: open with no reader.
    engine.set_pinned(&ih.as_string(), true);
    engine.apply_incoming().await;
    assert_eq!(engine.incoming_view().state, "open");
    engine.set_pinned(&ih.as_string(), false);
    engine.apply_incoming().await;
    assert_eq!(engine.incoming_view().state, "waiting");

    engine.session().stop().await;
}

/// While one torrent is read, the rest of the cache is neither announced
/// nor served: a handshake for a torrent nobody wants is refused, and only
/// the wanted torrent's trackers hear the port.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_wanted_torrent_is_announced_and_served() {
    let sock_read = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let sock_idle = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url_read = format!("udp://127.0.0.1:{}/announce", sock_read.local_addr().unwrap().port());
    let url_idle = format!("udp://127.0.0.1:{}/announce", sock_idle.local_addr().unwrap().port());
    let (tx_read, mut ports_read) = tokio::sync::mpsc::unbounded_channel();
    let (tx_idle, mut ports_idle) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(tracker(sock_read, tx_read));
    tokio::spawn(tracker(sock_idle, tx_idle));

    let dir = fresh_dir("only-wanted");
    let _cleanup = Cleanup(vec![dir.clone()]);
    chose_before_start(&dir, true);
    let engine = Engine::new_with_env(dir.clone(), loopback_env()).await.unwrap();

    // The idle one: added (its add is wanted, so it announces the port);
    // nobody reads it, so once the add lets go it announces "no port".
    let idle = added(&engine, with_tracker(&never_finishing("idle"), &url_idle)).await;
    assert_ne!(next_port(&mut ports_idle).await, 0, "the add itself is wanted");
    assert_eq!(next_port(&mut ports_idle).await, 0, "settled with no reader: no port");

    // The read one: the reader takes over from the add, so its trackers
    // hear the port once and nothing in between.
    let read_one = added(&engine, with_tracker(&never_finishing("readone"), &url_read)).await;
    let reader = read(&read_one);
    engine.apply_incoming().await;
    let port = engine.incoming_view().port.expect("open for the read torrent");
    assert_eq!(next_port(&mut ports_read).await, port, "the read torrent's trackers hear the port");

    // The cache is not served: a handshake for the idle torrent is refused,
    // one for the read torrent is answered.
    assert!(!handshake_answered(port, idle.info_hash().0).await, "an unwanted torrent takes no incoming peer");
    assert!(handshake_answered(port, read_one.info_hash().0).await);

    // The port closes: the read torrent re-announces, the idle one never
    // heard it and does not either. Gate for the idle side: its next
    // announce is the one a pin causes (an explicit download), nothing before.
    drop(reader);
    engine.apply_incoming().await;
    assert_eq!(next_port(&mut ports_read).await, 0, "closing re-announces without a port");
    engine.set_pinned(&idle.info_hash().as_string(), true);
    engine.apply_incoming().await;
    let reopened = engine.incoming_view().port.expect("open for the pinned torrent");
    assert_eq!(
        next_port(&mut ports_idle).await,
        reopened,
        "the idle torrent heard nothing while another torrent's port opened and closed"
    );

    engine.session().stop().await;
}

/// When no port can be bound, every pass fails again; that must not wake the
/// torrents (each wake used to re-announce to every tracker and restart the
/// DHT search: a storm every few seconds).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bind_that_keeps_failing_wakes_no_torrent() {
    let taken = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = taken.local_addr().unwrap().port();
    let sock = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("udp://127.0.0.1:{}/announce", sock.local_addr().unwrap().port());
    let (tx, mut ports) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(tracker(sock, tx));

    let dir = fresh_dir("storm");
    let _cleanup = Cleanup(vec![dir.clone()]);
    chose_before_start(&dir, true);
    let engine = Engine::new_with_env(dir.clone(), EngineEnv { incoming_ports: port..port + 1, ..loopback_env() })
        .await
        .unwrap();
    let handle = added(&engine, with_tracker(&never_finishing("storm"), &url)).await;
    let reader = read(&handle);
    engine.apply_incoming().await;
    assert_eq!(engine.incoming_view().state, "failed", "the one port is taken");
    assert_eq!(next_port(&mut ports).await, 0, "the add announces no port: none could be opened");

    // Gate: subscribed now; three more failing passes must publish nothing.
    let announced = engine.session().subscribe_incoming();
    for _ in 0..3 {
        engine.apply_incoming().await;
    }
    assert!(!announced.has_changed().unwrap(), "a repeated failure publishes no change");

    // The port is freed: the next pass opens it, and the next announce the
    // tracker hears is that port (no repeated "0" before it).
    drop(taken);
    engine.apply_incoming().await;
    assert_eq!(engine.incoming_view().port, Some(port));
    assert_eq!(next_port(&mut ports).await, port);
    drop(reader);
    engine.session().stop().await;
}

/// A user who never chose gets [`INCOMING_DEFAULT`], whichever way it is
/// set (the other tests choose explicitly, so they test the mechanics, not
/// the default).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_user_who_never_chose_gets_the_default() {
    let dir = fresh_dir("never-chose");
    let _cleanup = Cleanup(vec![dir.clone()]);
    let engine = Engine::new_with_env(dir.clone(), loopback_env()).await.unwrap();
    assert_eq!(engine.torrent_settings().listen_choice, None, "no file: never chose");

    let handle = added(&engine, never_finishing("never")).await;
    let reader = read(&handle);
    engine.apply_incoming().await;
    let view = engine.incoming_view();
    if INCOMING_DEFAULT {
        assert_eq!(view.state, "open");
        assert!(view.port.is_some());
    } else {
        assert_eq!((view.state, view.port), ("off", None));
    }

    drop(reader);
    engine.session().stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_user_who_chose_off_stays_off_and_on_applies_at_once() {
    let dir = fresh_dir("chose-off");
    let _cleanup = Cleanup(vec![dir.clone()]);
    chose_before_start(&dir, false);
    let engine = Engine::new_with_env(dir.clone(), loopback_env()).await.unwrap();

    let handle = added(&engine, never_finishing("off")).await;
    let reader = read(&handle);
    engine.apply_incoming().await;
    let view = engine.incoming_view();
    assert_eq!((view.state, view.port), ("off", None), "a reader does not override the user's no");

    // The same torrent, the choice flipped: it was the choice that kept it closed.
    choose(&engine, true).await;
    let view = engine.incoming_view();
    assert_eq!(view.state, "open");
    assert!(view.port.is_some());

    drop(reader);
    engine.session().stop().await;
}

/// The engine reads the settings file once and holds the choice: a damaged
/// file under a running engine changes nothing, and an engine that starts on
/// a damaged file reads it as OFF. A write that fails leaves the held choice
/// as it was (the port stays closed) and is reported.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_or_unwritable_settings_file_never_opens_the_port() {
    let dir = fresh_dir("damaged");
    let _cleanup = Cleanup(vec![dir.clone()]);
    let engine = Engine::new_with_env(dir.clone(), loopback_env()).await.unwrap();
    choose(&engine, false).await;
    let handle = added(&engine, never_finishing("damaged")).await;
    let reader = read(&handle);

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
            .update_torrent_settings(TorrentSettingsPatch { listen_enabled: Some(true), streaming_mode: None, probe_colour: None })
            .await;
        assert!(refused.is_err(), "a write that did not land is an error");
        engine.apply_incoming().await;
        assert_eq!(engine.incoming_view().state, "off", "a failed write changes nothing");
        assert_eq!(engine.torrent_settings().listen_choice, Some(false));
        drop(held);
    }
    drop(reader);
    engine.session().stop().await;

    // A start on a damaged file: off, never the default.
    std::fs::write(dir.join(SETTINGS_FILE), b"").unwrap();
    let restarted = Engine::new_with_env(dir.clone(), loopback_env()).await.unwrap();
    assert_eq!(restarted.torrent_settings().listen_choice, Some(false));
    assert!(!restarted.torrent_settings().streaming_mode, "and streaming mode off: the sweeper keeps everything");
    restarted.apply_incoming().await;
    assert_eq!(restarted.incoming_view().state, "off");
    restarted.session().stop().await;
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
    let _cleanup = Cleanup(vec![dir.clone()]);
    chose_before_start(&dir, true);
    let engine = Engine::new_with_env(dir.clone(), loopback_env()).await.unwrap();
    let handle = engine.add_blob(with_tracker(&never_finishing("announce"), &url), Pick::Files(vec![0])).await.unwrap();
    // The first announce already carries the port: the add opened it first.
    let open = engine.incoming_view().port.expect("open while the add is in progress");
    assert_eq!(next_port(&mut ports).await, open, "the first announce names the listening port");
    tokio::time::timeout(HANG, handle.wait_until_initialized()).await.unwrap().unwrap();
    let reader = read(&handle);
    engine.apply_incoming().await;
    assert_eq!(engine.incoming_view().port, Some(open), "still open: a reader replaced the add");

    // Turned off: the trackers hear port 0 at once, not at the next interval
    // (and nothing before it: the reader took over from the add).
    choose(&engine, false).await;
    assert_eq!(next_port(&mut ports).await, 0, "closing re-announces without a port");

    // And back on.
    choose(&engine, true).await;
    let reopened = engine.incoming_view().port.expect("open again");
    assert_eq!(next_port(&mut ports).await, reopened, "reopening re-announces the port");

    drop(reader);
    engine.session().stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proxy_keeps_it_off_whatever_the_choice() {
    let dir = fresh_dir("proxy");
    let _cleanup = Cleanup(vec![dir.clone()]);
    chose_before_start(&dir, true);
    // Nothing listens there: the outgoing side fails, which is not what is tested.
    let env = EngineEnv { socks_proxy: Some("socks5://127.0.0.1:9".to_owned()), ..loopback_env() };
    let engine = Engine::new_with_env(dir, env).await.unwrap();

    let handle = added(&engine, never_finishing("proxy")).await;
    let reader = read(&handle);
    engine.apply_incoming().await;
    let view = engine.incoming_view();
    assert_eq!((view.state, view.port), ("proxy", None));
    assert_eq!(engine.session().tcp_listen_port(), None, "no listener while a proxy is set");

    drop(reader);
    engine.session().stop().await;
}
