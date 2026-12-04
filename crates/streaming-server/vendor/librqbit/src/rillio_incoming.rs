//! RILLIO (vendor/README-RILLIO.md, Change 7): incoming peer connections
//! that start and stop on a live session.
//!
//! 8.1.1 fixed the listener at `Session` construction: a port range in the
//! options meant a listener (and, optionally, UPnP) for the session's whole
//! life, none meant never. Here the session owns an [`IncomingState`] and
//! [`crate::Session::set_incoming`] moves it between two states:
//!
//! - closed: no listener, no UPnP, the announced port is none;
//! - open: a listener bound to the first free port of the range, a task
//!   accepting on it, optionally a UPnP task asking the router to forward
//!   the port, and that port announced.
//!
//! Every change of the announced port is published on a watch channel; each
//! live torrent's peer adder listens to it and replaces its peer stream
//! (trackers and DHT), so the swarm hears the new port at once instead of at
//! the next announce interval. Closing cancels the run's token: the accept
//! task ends and drops the listener (the port closes), the UPnP task deletes
//! its mapping. Connections already accepted stay up.

use std::net::IpAddr;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{bail, Context};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};
use url::Url;

/// What an open state listens on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingConfig {
    /// The listener's address: unspecified (all interfaces) in the app, the
    /// loopback address in tests (no firewall prompt for a test binary).
    pub bind: IpAddr,
    /// The first port of the range that is free is used.
    pub ports: Range<u16>,
    /// Ask the router (UPnP IGD) to forward the port.
    pub upnp: bool,
}

/// What the router said about forwarding the port. None of these is an
/// error: a network without UPnP is normal, peers can still reach a port
/// forwarded by hand or a machine that is not behind NAT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpnpStatus {
    /// Not asked: UPnP is off, or the state is closed.
    Off,
    /// Looking for a router that answers UPnP.
    Searching,
    /// A router forwards the port to this machine.
    Mapped { gateway: String },
    /// No router answered the search.
    NoRouter,
    /// A router answered and did not forward the port.
    Refused { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingStatus {
    /// The listening port; none when closed.
    pub port: Option<u16>,
    pub upnp: UpnpStatus,
    /// Incoming connections handed to a torrent since the session started.
    pub accepted: u64,
}

pub(crate) struct Run {
    pub(crate) cfg: IncomingConfig,
    pub(crate) port: u16,
    pub(crate) token: CancellationToken,
}

pub(crate) struct IncomingState {
    /// The open run, if any. A tokio mutex: opening awaits the bind, and
    /// opens and closes must not interleave.
    pub(crate) run: tokio::sync::Mutex<Option<Run>>,
    port_tx: tokio::sync::watch::Sender<Option<u16>>,
    /// (run generation, status). A UPnP task writes only while its own run
    /// is the current one, so a late answer cannot describe a closed run.
    upnp: parking_lot::Mutex<(u64, UpnpStatus)>,
    generation: AtomicU64,
    accepted: AtomicU64,
}

impl IncomingState {
    pub(crate) fn new() -> Self {
        Self {
            run: tokio::sync::Mutex::new(None),
            port_tx: tokio::sync::watch::channel(None).0,
            upnp: parking_lot::Mutex::new((0, UpnpStatus::Off)),
            generation: AtomicU64::new(0),
            accepted: AtomicU64::new(0),
        }
    }

    pub(crate) fn port(&self) -> Option<u16> {
        *self.port_tx.borrow()
    }

    pub(crate) fn subscribe(&self) -> tokio::sync::watch::Receiver<Option<u16>> {
        self.port_tx.subscribe()
    }

    /// Start a new generation with this UPnP status and announce `port`.
    pub(crate) fn begin(&self, port: Option<u16>, upnp: UpnpStatus) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        *self.upnp.lock() = (generation, upnp);
        self.port_tx.send_replace(port);
        generation
    }

    pub(crate) fn set_upnp(&self, generation: u64, status: UpnpStatus) -> bool {
        let mut g = self.upnp.lock();
        if g.0 != generation || g.1 == status {
            return false;
        }
        g.1 = status;
        true
    }

    pub(crate) fn count_accepted(&self) {
        self.accepted.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn status(&self) -> IncomingStatus {
        IncomingStatus {
            port: self.port(),
            upnp: self.upnp.lock().1.clone(),
            accepted: self.accepted.load(Ordering::Relaxed),
        }
    }
}

pub(crate) async fn bind_first_free(bind: IpAddr, ports: Range<u16>) -> anyhow::Result<(TcpListener, u16)> {
    for port in ports.clone() {
        match TcpListener::bind((bind, port)).await {
            Ok(l) => return Ok((l, port)),
            Err(e) => debug!("error listening on {bind}:{port}: {e:#}"),
        }
    }
    bail!("no free TCP port on {bind} in {ports:?}");
}

// ---------------------------------------------------------------------------
// UPnP port forwarding with a status. librqbit-upnp's forwarder only logs and
// never ends; this keeps its discovery and its numbers (a 60 s lease renewed
// at half of it, a 10 s search; librqbit-upnp 1.0.0 defaults) and adds what a
// closable, observable run needs: an answer for the UI and a DeletePortMapping
// when the run closes.
// ---------------------------------------------------------------------------

const UPNP_SEARCH_TIMEOUT: Duration = Duration::from_secs(10);
const UPNP_LEASE: Duration = Duration::from_secs(60);
/// A router that did not answer is searched for again this often (the run
/// may outlive a router reboot or a network change).
const UPNP_RESEARCH_INTERVAL: Duration = Duration::from_secs(60);
const WAN_IP_CONNECTION: &str = "urn:schemas-upnp-org:service:WANIPConnection:1";
/// How long a DeletePortMapping may take when the run closes; past it the
/// lease runs out on its own (at most [`UPNP_LEASE`]).
const UPNP_DELETE_BOUND: Duration = Duration::from_secs(3);

struct Mapping {
    control_url: Url,
    local_ip: IpAddr,
}

async fn find_gateways() -> anyhow::Result<Vec<Mapping>> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    librqbit_upnp::discover_once(&tx, librqbit_upnp::SSDP_SEARCH_WAN_IPCONNECTION_ST, UPNP_SEARCH_TIMEOUT)
        .await
        .context("UPnP search")?;
    drop(tx);
    let mut out = Vec::new();
    while let Some(found) = rx.recv().await {
        let desc = match librqbit_upnp::discover_services(found.location.clone()).await {
            Ok(d) => d,
            Err(e) => {
                debug!("UPnP: reading {} failed: {e:#}", found.location);
                continue;
            }
        };
        let local_ip = match librqbit_upnp::get_local_ip_relative_to(found.received_from) {
            Ok(ip) => ip,
            Err(e) => {
                debug!("UPnP: no local address towards {}: {e:#}", found.received_from);
                continue;
            }
        };
        for device in &desc.devices {
            for (_, service) in device.iter_services(tracing::Span::none()) {
                if service.service_type != WAN_IP_CONNECTION {
                    continue;
                }
                if let Ok(control_url) = found.location.join(&service.control_url) {
                    if !out.iter().any(|m: &Mapping| m.control_url == control_url) {
                        out.push(Mapping { control_url, local_ip });
                    }
                }
            }
        }
    }
    Ok(out)
}

async fn soap(control_url: &Url, action: &str, args: &str) -> anyhow::Result<()> {
    let body = format!(
        r#"<?xml version="1.0"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/"><s:Body><u:{action} xmlns:u="{WAN_IP_CONNECTION}">{args}</u:{action}></s:Body></s:Envelope>"#
    );
    let resp = reqwest::Client::new()
        .post(control_url.clone())
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        .header("SOAPAction", format!("\"{WAN_IP_CONNECTION}#{action}\""))
        .body(body)
        .send()
        .await
        .context("sending")?;
    let status = resp.status();
    if status.is_success() {
        return Ok(());
    }
    let text = resp.text().await.unwrap_or_default();
    let tag = |name: &str| {
        let open = format!("<{name}>");
        let start = text.find(&open)? + open.len();
        let end = text[start..].find(&format!("</{name}>"))?;
        Some(text[start..start + end].trim().to_owned())
    };
    match (tag("errorCode"), tag("errorDescription")) {
        (Some(code), Some(desc)) => bail!("{status}: UPnP error {code} {desc}"),
        (Some(code), None) => bail!("{status}: UPnP error {code}"),
        _ => bail!("{status}"),
    }
}

async fn add_mapping(m: &Mapping, port: u16) -> anyhow::Result<()> {
    soap(
        &m.control_url,
        "AddPortMapping",
        &format!(
            "<NewRemoteHost></NewRemoteHost><NewExternalPort>{port}</NewExternalPort><NewProtocol>TCP</NewProtocol><NewInternalPort>{port}</NewInternalPort><NewInternalClient>{}</NewInternalClient><NewEnabled>1</NewEnabled><NewPortMappingDescription>Rillio</NewPortMappingDescription><NewLeaseDuration>{}</NewLeaseDuration>",
            m.local_ip,
            UPNP_LEASE.as_secs()
        ),
    )
    .await
}

async fn delete_mapping(m: &Mapping, port: u16) -> anyhow::Result<()> {
    soap(
        &m.control_url,
        "DeletePortMapping",
        &format!("<NewRemoteHost></NewRemoteHost><NewExternalPort>{port}</NewExternalPort><NewProtocol>TCP</NewProtocol>"),
    )
    .await
}

fn gateway_name(m: &Mapping) -> String {
    m.control_url.host_str().unwrap_or("router").to_owned()
}

/// The UPnP side of one open run. Ends when `token` is cancelled, after
/// deleting the mappings it made. Each status change is logged once.
pub(crate) async fn upnp_task(
    state: std::sync::Weak<crate::Session>,
    generation: u64,
    port: u16,
    token: CancellationToken,
) {
    let set = |status: UpnpStatus| {
        let Some(session) = state.upgrade() else { return };
        if session.incoming.set_upnp(generation, status.clone()) {
            match &status {
                UpnpStatus::Mapped { gateway } => info!(port, gateway, "UPnP: the router forwards the port"),
                UpnpStatus::NoRouter => info!(port, "UPnP: no router answered; the port is open but not forwarded"),
                UpnpStatus::Refused { reason } => info!(port, reason, "UPnP: the router did not forward the port"),
                UpnpStatus::Searching | UpnpStatus::Off => {}
            }
        }
    };
    let mut mapped: Vec<Mapping> = Vec::new();
    loop {
        if mapped.is_empty() {
            let found = tokio::select! {
                _ = token.cancelled() => break,
                r = find_gateways() => r,
            };
            match found {
                Ok(gateways) if gateways.is_empty() => set(UpnpStatus::NoRouter),
                Ok(gateways) => {
                    let mut refusal = None;
                    for g in gateways {
                        match add_mapping(&g, port).await {
                            Ok(()) => mapped.push(g),
                            Err(e) => refusal = Some(format!("{e:#}")),
                        }
                    }
                    match (mapped.first(), refusal) {
                        (Some(m), _) => set(UpnpStatus::Mapped { gateway: gateway_name(m) }),
                        (None, Some(reason)) => set(UpnpStatus::Refused { reason }),
                        (None, None) => set(UpnpStatus::NoRouter),
                    }
                }
                Err(e) => set(UpnpStatus::Refused { reason: format!("{e:#}") }),
            }
        }
        let wait = if mapped.is_empty() { UPNP_RESEARCH_INTERVAL } else { UPNP_LEASE / 2 };
        tokio::select! {
            _ = token.cancelled() => break,
            _ = tokio::time::sleep(wait) => {}
        }
        // Renew; a router that stops accepting is searched for afresh.
        let mut kept = Vec::new();
        for m in mapped.drain(..) {
            match add_mapping(&m, port).await {
                Ok(()) => kept.push(m),
                Err(e) => debug!("UPnP: renewing at {} failed: {e:#}", m.control_url),
            }
        }
        mapped = kept;
    }
    for m in &mapped {
        match tokio::time::timeout(UPNP_DELETE_BOUND, delete_mapping(m, port)).await {
            Ok(Ok(())) => debug!(port, "UPnP: mapping deleted at {}", m.control_url),
            Ok(Err(e)) => debug!("UPnP: deleting at {} failed (the lease ends it): {e:#}", m.control_url),
            Err(_) => debug!("UPnP: deleting at {} timed out (the lease ends it)", m.control_url),
        }
    }
}
