//! Rillio measurement hooks (see vendor/README-RILLIO.md, Change 3). Every
//! call site is `emit(|| ...)`: with no sink installed it is one atomic load
//! and nothing is built. Only the swarm probe harness
//! (`crates/streaming-server/examples/swarm_probe.rs`) installs a sink; the
//! app never does.

use std::net::SocketAddr;
use std::sync::OnceLock;
use std::time::Duration;

use librqbit_core::hash_id::Id20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerSource {
    Dht,
    Tracker,
    /// Peers handed back from the metadata resolution (`initial_peers`).
    Initial,
    Pex,
    Incoming,
}

#[derive(Debug, Clone)]
pub enum ProbeEvent {
    /// A peer address came out of a discovery source (duplicates included).
    Discovered { info_hash: Id20, addr: SocketAddr, source: PeerSource },
    /// The peer adder may dial this address: it got a dial permit after
    /// waiting `waited`. `available_after` is dial permits left,
    /// `live_available` live-peer permits free at that moment.
    PermitAcquired { info_hash: Id20, addr: SocketAddr, waited: Duration, available_after: usize, live_available: usize },
    /// A dial waited for one of the global dial slots and then issued connect().
    DialSyscall { addr: SocketAddr, slot_wait: Duration, syscall: Duration, slots_available_after: usize },
    /// TCP connect returned for an outgoing peer.
    TcpConnected { info_hash: Id20, addr: SocketAddr, elapsed: Duration },
    /// BitTorrent handshake completed.
    Handshaked { info_hash: Id20, addr: SocketAddr, incoming: bool },
    Unchoked { info_hash: Id20, addr: SocketAddr },
    Choked { info_hash: Id20, addr: SocketAddr },
    /// The connection task ended. `error: None` = we closed it (not needed).
    Died { info_hash: Id20, addr: SocketAddr, incoming: bool, error: Option<String>, fetched_bytes: u64 },
}

type Sink = Box<dyn Fn(ProbeEvent) + Send + Sync>;
static SINK: OnceLock<Sink> = OnceLock::new();

/// Install the process-wide sink. `false` if one was already installed.
pub fn install(sink: impl Fn(ProbeEvent) + Send + Sync + 'static) -> bool {
    SINK.set(Box::new(sink)).is_ok()
}

#[inline]
pub(crate) fn emit(make: impl FnOnce() -> ProbeEvent) {
    if let Some(sink) = SINK.get() {
        sink(make());
    }
}

/// Measurement arm "direct": bind outgoing peer sockets (and the DHT socket)
/// to this local address so they leave by that interface's route instead of
/// a tunnel's. Unset = normal behaviour.
pub(crate) fn bind_ip() -> Option<std::net::IpAddr> {
    static BIND: OnceLock<Option<std::net::IpAddr>> = OnceLock::new();
    *BIND.get_or_init(|| std::env::var("RILLIO_PROBE_BIND_IP").ok().and_then(|v| v.trim().parse().ok()))
}
