//! A dial in flight does not hold a live-peer slot (vendor/README-RILLIO.md,
//! Change 6).
//!
//! librqbit 8.1.1 took one of a torrent's 128 live-peer permits BEFORE
//! dialing and kept it until the attempt ended. Measured 2026-12-04: only
//! 13-15% of dialed peers ever answer the handshake, and a dead one holds its
//! permit for 10 s, so the permits sat at 0 with up to 900 peers queued.
//! Now an attempt holds a dial permit (its own bound) and takes a live permit
//! only when the peer answers the handshake.
//!
//! The test holds every outgoing dial (the test hook models a filter that
//! holds connect()), offers the torrent far more peers than it may dial, and
//! reads the probe events. The gate is the count of dial permits handed out;
//! nothing waits on a clock.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::mpsc;

use librqbit::rillio_probe::{self, ProbeEvent};
use librqbit::{AddTorrent, AddTorrentOptions, Session, SessionOptions};
use librqbit_sha1_wrapper::{ISha1, Sha1};

const PIECE: usize = 16_384;
/// The vendored limits (live/mod.rs MAX_LIVE_PEERS, MAX_DIALS_IN_FLIGHT).
const LIVE: usize = 128;
const DIALS: usize = 128;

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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dials_in_flight_leave_every_live_slot_free() {
    let (tx, rx) = mpsc::channel::<(usize, usize)>();
    let tx = std::sync::Mutex::new(tx);
    rillio_probe::install(move |e| {
        if let ProbeEvent::PermitAcquired { available_after, live_available, .. } = e {
            let _ = tx.lock().unwrap().send((available_after, live_available));
        }
    });
    // No dial completes while the test looks: each is held before connect()
    // until the test releases them.
    librqbit::rillio_test_hooks::hold_outgoing_connects_until_released();

    let dir = std::env::temp_dir().join(format!("rillio-dial-permits-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let session = Session::new_with_opts(
        dir.clone(),
        SessionOptions {
            disable_dht: true,
            disable_dht_persistence: true,
            persistence: None,
            listen_port_range: None,
            enable_upnp_port_forwarding: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // Three times as many peers as may be dialed at once.
    let peers: Vec<SocketAddr> = (0..3 * DIALS as u16)
        .map(|i| SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 20_000 + i)))
        .collect();
    let data = vec![1u8; 4 * PIECE];
    session
        .add_torrent(
            AddTorrent::from_bytes(make_torrent("dial.bin", &data)),
            Some(AddTorrentOptions {
                overwrite: true,
                output_folder: Some(dir.to_str().unwrap().to_owned()),
                initial_peers: Some(peers),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

    // Gate: the first DIALS dial permits. Each one must find every live slot
    // free: an attempt that has not handshaked holds none.
    let mut last_dial_avail = usize::MAX;
    for n in 0..DIALS {
        let (dial_avail, live_avail) = rx.recv().unwrap();
        assert_eq!(live_avail, LIVE, "dial #{n} found a live slot taken by a dial in flight");
        last_dial_avail = dial_avail;
    }
    assert_eq!(last_dial_avail, 0, "the dial stage is bounded at {DIALS} attempts in flight");

    librqbit::rillio_test_hooks::release_outgoing_connects();
    session.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}
