//! Rillio measurement hooks (see vendor/README-RILLIO.md, Change 3). Every
//! call site is `emit(|| ...)`. All of it is behind the `rillio-probe`
//! feature, which only the swarm probe harness
//! (`crates/streaming-server/examples/swarm_probe.rs`) and the tests that
//! measure with it turn on (through the streaming server's `probe` feature):
//! without it there is no sink to install, `emit` compiles to nothing and no
//! environment variable is read, so the app's binary cannot be steered by
//! `RILLIO_PROBE_BIND_IP`.

use std::net::SocketAddr;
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
    /// A received chunk passed the steal check (the piece is still `addr`'s)
    /// and is about to be written and marked (Change 10). Emitted on the
    /// disk writer's thread: a sink that sleeps here holds the write between
    /// the check and the marking, which is how
    /// `tests/completed_piece_is_checked.rs` reproduces the race.
    ChunkWriteStarting { info_hash: Id20, addr: SocketAddr, piece: u32 },
}

#[cfg(feature = "rillio-probe")]
mod sink {
    use super::ProbeEvent;
    use std::sync::OnceLock;

    type Sink = Box<dyn Fn(ProbeEvent) + Send + Sync>;
    pub(super) static SINK: OnceLock<Sink> = OnceLock::new();
}

/// Install the process-wide sink. `false` if one was already installed.
#[cfg(feature = "rillio-probe")]
pub fn install(sink: impl Fn(ProbeEvent) + Send + Sync + 'static) -> bool {
    sink::SINK.set(Box::new(sink)).is_ok()
}

#[cfg(feature = "rillio-probe")]
#[inline]
pub(crate) fn emit(make: impl FnOnce() -> ProbeEvent) {
    if let Some(sink) = sink::SINK.get() {
        sink(make());
    }
}

#[cfg(not(feature = "rillio-probe"))]
#[inline(always)]
pub(crate) fn emit(_make: impl FnOnce() -> ProbeEvent) {}

/// Measurement arm "direct": bind outgoing peer sockets (and the DHT socket)
/// to this local address so they leave by that interface's route instead of
/// a tunnel's. Unset = normal behaviour.
#[cfg(feature = "rillio-probe")]
pub(crate) fn bind_ip() -> Option<std::net::IpAddr> {
    use std::sync::OnceLock;
    static BIND: OnceLock<Option<std::net::IpAddr>> = OnceLock::new();
    *BIND.get_or_init(|| std::env::var("RILLIO_PROBE_BIND_IP").ok().and_then(|v| v.trim().parse().ok()))
}

/// Without the probe feature nothing overrides the binds.
#[cfg(not(feature = "rillio-probe"))]
#[inline(always)]
pub(crate) fn bind_ip() -> Option<std::net::IpAddr> {
    None
}
