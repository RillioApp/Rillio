//! A magnet's own trackers are announced to on both ways a torrent arrives:
//! the stream route (`GET /{ih}/{idx}?tr=...`, as the core builds the url for
//! an addon stream that lists trackers: its `sources` as they are,
//! `tracker:<url>` and `dht:<ih>`) and `POST /{ih}/create` (its
//! `peerSearch` `tracker:` sources). One rule decides it, in the engine
//! (`magnet_with_trackers`, after `trackers::vetted`). The engine is built
//! local-only, so its trackers may be on loopback.
//!
//! Each "tracker" is a local UDP socket that only records what reaches it. A
//! UDP tracker announce starts with a connect request whose first 8 bytes are
//! the protocol id 0x41727101980 (BEP 15), so the gate is that packet
//! arriving. The infohashes are ones nobody serves: the adds never resolve,
//! and that does not matter, the announce goes out while the metadata is
//! looked for. The timeout only turns a missing announce into a failure
//! instead of a hang; it is not what the test measures.

use std::time::Duration;

use rillio_streaming_server::{router, Config, Engine};

/// BEP 15 connect request: protocol id, big endian.
const UDP_TRACKER_PROTOCOL_ID: u64 = 0x0417_2710_1980;

async fn first_connect_request(tracker: &tokio::net::UdpSocket, what: &str) {
    let mut buf = [0u8; 2048];
    let (n, _) = tokio::time::timeout(Duration::from_secs(60), tracker.recv_from(&mut buf))
        .await
        .unwrap_or_else(|_| panic!("{what}: the magnet's own tracker was never announced to"))
        .unwrap();
    assert!(n >= 16, "{what}: a connect request is 16 bytes, got {n}");
    assert_eq!(
        u64::from_be_bytes(buf[..8].try_into().unwrap()),
        UDP_TRACKER_PROTOCOL_ID,
        "{what}: the first packet is a BEP 15 connect request"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_stream_route_and_create_both_announce_to_the_magnets_own_trackers() {
    use tower::ServiceExt;

    let dir = std::env::temp_dir().join(format!("rillio-magnet-trackers-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let engine = Engine::new(dir.clone()).await.unwrap();
    let app = router(Config::local(dir.clone()), engine.clone());

    let stream_tracker = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let create_tracker = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let stream_tr = format!("udp://127.0.0.1:{}/announce", stream_tracker.local_addr().unwrap().port());
    let create_tr = format!("udp://127.0.0.1:{}/announce", create_tracker.local_addr().unwrap().port());

    // Infohashes nobody serves.
    let ih_stream = "5e".repeat(20);
    let ih_create = "c7".repeat(20);

    // Exactly what the core puts on the url (crates/core stream.rs: the
    // stream's `sources` as `tr=` params, prefixes and all).
    let enc = |s: &str| -> String { url::form_urlencoded::byte_serialize(s.as_bytes()).collect() };
    let stream_req = axum::http::Request::builder()
        .uri(format!("/{ih_stream}/0?tr={}&tr={}", enc(&format!("dht:{ih_stream}")), enc(&format!("tracker:{stream_tr}"))))
        .body(axum::body::Body::empty())
        .unwrap();
    let a = app.clone();
    let stream_call = tokio::spawn(async move { a.oneshot(stream_req).await });

    let body = serde_json::json!({
        "torrent": { "infoHash": ih_create },
        "peerSearch": {
            "sources": [format!("dht:{ih_create}"), format!("tracker:{create_tr}")],
            "min": 40,
            "max": 200
        },
        "guessFileIdx": {}
    });
    let create_req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/{ih_create}/create"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let a = app.clone();
    let create_call = tokio::spawn(async move { a.oneshot(create_req).await });

    first_connect_request(&stream_tracker, "stream route ?tr=").await;
    first_connect_request(&create_tracker, "/create tracker: source").await;

    stream_call.abort();
    create_call.abort();
    engine.session().stop().await;
    drop(app);
    drop(engine);
    let _ = std::fs::remove_dir_all(&dir);
}
