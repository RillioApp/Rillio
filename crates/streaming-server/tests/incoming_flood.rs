//! A flood of incoming connections that never send a handshake cannot grow
//! memory or sockets without bound (vendor/README-RILLIO.md, Change 7):
//! at most `MAX_PENDING_INCOMING` wait for their handshake at once (one more
//! is closed on accept), and each waits at most the handshake deadline (the
//! dial side's connect timeout, not upstream's 60 s read/write timeout).
//!
//! A librqbit session on loopback, open for no torrent. Gates: the session's
//! own count of pending handshakes, and a connection seeing its end. The one
//! clock in here only bounds how long a broken build may hang before failing.

use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::time::Duration;

use librqbit::{IncomingConfig, PeerConnectionOptions, Session, SessionOptions, MAX_PENDING_INCOMING};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

/// Failure bound only: how long a broken build may hang before it fails.
const HANG: Duration = Duration::from_secs(60);

async fn session(tag: &str, handshake_deadline: Duration) -> (std::sync::Arc<Session>, u16, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("rillio-incoming-flood-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let session = Session::new_with_opts(
        dir.clone(),
        SessionOptions {
            disable_dht: true,
            disable_dht_persistence: true,
            persistence: None,
            peer_opts: Some(PeerConnectionOptions { connect_timeout: Some(handshake_deadline), ..Default::default() }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let port = session
        .set_incoming(Some(IncomingConfig { bind: Ipv4Addr::LOCALHOST.into(), ports: 0..1, upnp: false }), HashSet::new())
        .await
        .unwrap()
        .expect("listening");
    (session, port, dir)
}

/// Read until the other side closes (or resets) the connection.
async fn closed_by_the_engine(conn: &mut TcpStream) {
    let mut buf = [0u8; 64];
    loop {
        match tokio::time::timeout(HANG, conn.read(&mut buf)).await.expect("the engine kept the connection") {
            Ok(0) | Err(_) => return,
            Ok(_) => panic!("the engine sent bytes to a peer that sent no handshake"),
        }
    }
}

async fn pending_reaches(session: &Session, n: usize) {
    tokio::time::timeout(HANG, async {
        while session.incoming_status().pending != n {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("pending handshakes never reached {n}: {:?}", session.incoming_status()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_connection_past_the_pending_bound_is_closed_on_accept() {
    // A deadline no test run reaches: only the bound can close anything.
    let (session, port, dir) = session("bound", HANG * 10).await;
    let mut silent = Vec::with_capacity(MAX_PENDING_INCOMING);
    for _ in 0..MAX_PENDING_INCOMING {
        silent.push(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.unwrap());
    }
    // Gate: every one of them is waiting for its handshake.
    pending_reaches(&session, MAX_PENDING_INCOMING).await;

    let mut one_more = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.unwrap();
    closed_by_the_engine(&mut one_more).await;
    assert_eq!(session.incoming_status().pending, MAX_PENDING_INCOMING, "the waiting ones are untouched");

    drop(silent);
    session.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_connection_is_closed_at_the_handshake_deadline() {
    // Shortest deadline the options can express: the test then waits on the
    // engine closing the connection, not on a clock of its own.
    const DEADLINE: Duration = Duration::from_millis(1);
    let (session, port, dir) = session("deadline", DEADLINE).await;
    let mut silent = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.unwrap();
    closed_by_the_engine(&mut silent).await;
    pending_reaches(&session, 0).await;
    session.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}
