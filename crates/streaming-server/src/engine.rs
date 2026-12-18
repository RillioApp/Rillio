//! Torrent engine - a thin wrapper over one librqbit [`Session`] shared across
//! the whole server: DHT + injected trackers for peer discovery and batched
//! disk writes.
//!
//! Incoming connections: OFF by default (owner 2026-12-06,
//! [`crate::types::INCOMING_DEFAULT`]), offered on the player's
//! slow-download screen and in Settings. Why off: the gain is unmeasured on
//! the owner's network; Windows Firewall prompts on first use; anyone in the
//! swarm can then connect and download from this machine, with upload
//! uncapped. Once the user turns them on, they are accepted only while
//! someone wants a torrent's bytes (a player reading it, an add in progress,
//! an explicit "download to cache"; [`Engine::wanted_now`]) and only for
//! those torrents. A listener (and a UPnP request to the router)
//! exists from the moment a stream starts until shortly after nothing is
//! wanted, so an idle Rillio has no open port. While it is open, the address
//! and port are listed in tracker, DHT and peer-exchange answers for the
//! wanted torrents, so more peers can find and reach this machine; the rest
//! of the cache is neither announced nor served to incoming peers. A user
//! who turns it off stays off; a bring-your-own SOCKS5 proxy
//! (RILLIO_SOCKS_PROXY) keeps it off. See [`incoming_wanted`] and
//! [`Engine::apply_incoming`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use librqbit::{
    torrent_from_bytes, AddTorrent, ByteBuf, ManagedTorrent, Session, SessionOptions,
    SessionPersistenceConfig,
};

use librqbit_core::hash_id::Id20;

use crate::{storage, types};

/// Handle to one managed torrent. librqbit defines this alias internally but
/// does not re-export it, so we mirror it.
pub type Handle = Arc<ManagedTorrent>;

/// How long a stream/create waits for a torrent to become streamable before
/// giving up. This must exceed librqbit's initial full-file checksum pass, which
/// for a large title (tens of GiB) can run ~a minute on a fresh add - the
/// torrent stays `Initializing` (not streamable) that whole time. Too short a
/// wait 500s the stream open mid-validation. (Removing that delay entirely is a
/// follow-up: a lazy response body that returns headers immediately and blocks
/// only the body until the torrent goes live.)
///
/// The same bound caps the step before it, resolving a magnet's metadata
/// from the swarm ([`Engine::resolve_metadata`]), which librqbit would
/// otherwise wait on forever.
const METADATA_TIMEOUT: Duration = Duration::from_secs(180);

/// Default public trackers announced to for every torrent, after the
/// torrent's own (an addon stream's or magnet's trackers). Without them DHT is
/// the only peer source for an infohash-only stream and less-popular content
/// gets zero peers. The list began as the blob's (server.js:71921 /
/// getDefaults). Pruned 2026-12-04 of the six whose names no longer resolve
/// (checked against 1.1.1.1 and 8.8.8.8): open.demonoid.ch and
/// run.publictracker.xyz (no such name), tracker.0x7c0.com, opentracker.io and
/// bt.rer.lol (no address record), open.dstud.io (0.0.0.0). A name that
/// resolves is no promise the tracker answers; re-check with
/// `swarm_probe trackers` before adding one.
///
/// These MUST reach a magnet through its `&tr=` params, not through
/// `AddTorrentOptions::trackers` - see [`magnet_with_trackers`].
const DEFAULT_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.demonii.com:1337/announce",
    "udp://open.tracker.cl:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://tracker.therarbg.to:6969/announce",
    "udp://tracker.qu.ax:6969/announce",
    "udp://tracker.dler.org:6969/announce",
    "udp://tracker.bittor.pw:1337/announce",
    "udp://tracker-udp.gbitt.info:80/announce",
    "udp://leet-tracker.moe:1337/announce",
    "udp://explodie.org:6969/announce",
];

/// Filename of the persisted torrent preferences, under the cache root. Written
/// by `POST /torrent-settings` (the settings page toggles).
const TORRENT_PREFS_FILE: &str = "torrent-settings.json";

/// The version this build writes. Files without a `version` key were written
/// by 0.1.x up to this change; see [`parse_torrent_settings`].
const TORRENT_PREFS_VERSION: u64 = 2;

/// Read the persisted torrent preferences from the cache root. The engine
/// does this ONCE, at start, and holds the result (see
/// [`Engine::update_torrent_settings`], the one write path).
///
/// - No file: nothing was ever chosen, the defaults apply.
/// - A file that exists but cannot be read, is empty or is not JSON (a crash
///   mid-write by an older build, which wrote in place, or another program
///   holding it): incoming connections and streaming mode are both OFF,
///   logged loudly. The file may hold a choice this build cannot see, so
///   each reads as its safe side: no open port, and nothing swept from the
///   cache (streaming mode deletes watched titles; a user who turned it off
///   asked to keep them).
pub fn read_torrent_settings(cache_dir: &Path) -> types::TorrentSettings {
    let path = cache_dir.join(TORRENT_PREFS_FILE);
    let unreadable = |why: String| {
        tracing::error!(
            path = %path.display(),
            "torrent settings unreadable ({why}); incoming connections and streaming mode stay OFF until chosen again"
        );
        types::TorrentSettings { listen_choice: Some(false), streaming_mode: false, ..types::TorrentSettings::default() }
    };
    match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<serde_json::Value>(&bytes) {
            Ok(value) if value.is_object() => parse_torrent_settings(&value),
            Ok(other) => unreadable(format!("not a JSON object: {other}")),
            Err(e) => unreadable(format!("not JSON: {e:#}")),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => types::TorrentSettings::default(),
        Err(e) => unreadable(format!("{e:#}")),
    }
}

/// The file format, and how "never chose" is told apart from "chose off".
///
/// Version 2 (this build): `{"version":2, "listenChoice":bool (present only
/// once the user chose), "listenEnabled":bool, "streamingMode":bool,
/// "probeColour":bool}`. A file without `probeColour` (any older one) reads
/// it as [`types::PROBE_COLOUR_DEFAULT`].
/// `listenEnabled` is the effective value, written for an older app version
/// reading the same cache root after a downgrade; this build ignores it in a
/// v2 file.
///
/// No `version` key (every build before this one): `listenEnabled`, when
/// present, IS the user's choice, whichever value it holds. Only a missing
/// key means "never chose". Fail closed: since 0.1.24 either toggle wrote
/// both keys, so a `false` there may be the old default carried along by a
/// streaming-mode click rather than a refusal, and the file cannot tell which;
/// it is kept as a refusal (review 2026-12-04, finding F1).
pub fn parse_torrent_settings(value: &serde_json::Value) -> types::TorrentSettings {
    let streaming_mode = value
        .get("streamingMode")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or_else(types::default_streaming_mode);
    let key = if value.get("version").is_some() { "listenChoice" } else { "listenEnabled" };
    let listen_choice = value.get(key).and_then(serde_json::Value::as_bool);
    let probe_colour = value
        .get("probeColour")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(types::PROBE_COLOUR_DEFAULT);
    types::TorrentSettings { listen_choice, streaming_mode, probe_colour }
}

/// Persist the torrent preferences in the version 2 format, atomically: a
/// temporary file in the same folder, renamed over the old one, so a reader
/// (an older build, a crash) never sees half a file.
pub fn write_torrent_settings(cache_dir: &Path, settings: &types::TorrentSettings) -> anyhow::Result<()> {
    let mut body = serde_json::json!({
        "version": TORRENT_PREFS_VERSION,
        "listenEnabled": settings.listen_on(),
        "streamingMode": settings.streaming_mode,
        "probeColour": settings.probe_colour,
    });
    if let Some(choice) = settings.listen_choice {
        body["listenChoice"] = serde_json::Value::Bool(choice);
    }
    write_durably(&cache_dir.join(TORRENT_PREFS_FILE), &serde_json::to_vec(&body).expect("JSON value serializes"))
}

/// The configured SOCKS proxy (`RILLIO_SOCKS_PROXY`), the one place it is read.
/// A proxy keeps incoming connections off: a listener would publish the real
/// address the proxy exists to hide.
pub fn socks_proxy_from_env() -> Option<String> {
    std::env::var("RILLIO_SOCKS_PROXY").ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// Why incoming connections are off, or `Ok` when they should be open now.
/// The one rule behind the listener: the user did not refuse, no proxy is
/// set, and someone wants a torrent's bytes now (see [`Engine::wanted_now`];
/// an idle Rillio has no open port). Open is only for the torrents wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IncomingOff {
    Proxy,
    Refused,
    Idle,
}

pub fn incoming_wanted(listen_on: bool, proxy: bool, active: bool) -> Result<(), IncomingOff> {
    if proxy {
        Err(IncomingOff::Proxy)
    } else if !listen_on {
        Err(IncomingOff::Refused)
    } else if !active {
        Err(IncomingOff::Idle)
    } else {
        Ok(())
    }
}

/// The ports tried for incoming connections, first free wins: BitTorrent's
/// customary range (librqbit's and rqbit's default, and the range this engine
/// used when the listener was a startup option).
const INCOMING_PORTS: std::ops::Range<u16> = 6881..6889;

/// How long a peer connection may go without a message (or a write may
/// block) before it is dropped: dead and stalled peers free their slot.
pub const PEER_READ_WRITE_TIMEOUT: Duration = Duration::from_secs(60);

/// How often an otherwise silent connection sends a keep-alive. Half of
/// [`PEER_READ_WRITE_TIMEOUT`], so one late keep-alive does not end it.
/// librqbit's default (120 s) is longer than our timeout, so two engines with
/// nothing to ask of each other dropped their connection every 60 s, and an
/// incoming peer dropped that way is never redialed (measured on the loopback
/// swarm of `tests/torrent_holes.rs`: the seeder without the missing piece
/// died 60 s after its last piece). Reaches each torrent's peers through
/// vendored Change 11 (`tests/idle_peers_stay_connected.rs`).
pub const PEER_KEEP_ALIVE: Duration = Duration::from_secs(30);

/// How often the supervisor re-checks "is a torrent wanted" without being
/// woken. A product choice, not a measurement: the longest a port may
/// outlive the last reader or download (a stream closing, a finish or a pause
/// inside librqbit has no hook to wake it from; and closing a moment late is
/// cheaper than closing and reopening across a player's reconnect). Adds, a
/// stream opening, pause, resume, removal and setting changes wake it at once.
pub const INCOMING_RECHECK: Duration = Duration::from_secs(5);

/// The engine side of incoming connections (vendored librqbit's Change 7:
/// the session opens and closes its listener on request, for the torrents
/// named). One rule, [`incoming_wanted`], applied by [`Engine::apply_incoming`].
pub(crate) struct IncomingCtl {
    /// What to open and the inputs fixed at start. `None` for an engine built
    /// around a session it did not open (tests): nothing is ever opened.
    plan: Option<IncomingPlan>,
    /// Wakes the supervisor early.
    poke: tokio::sync::Notify,
    /// Adds in progress, by torrent, from the moment the metadata is in hand
    /// until the torrent's initial check is over (see `add_source`). An add
    /// is a play or an explicit download, so it is wanted; counting it keeps
    /// the port from closing and reopening between registration and live.
    starting: Mutex<HashMap<Id20, usize>>,
    /// Held by [`Engine::apply_incoming`] from decision to applied.
    applying: tokio::sync::Mutex<()>,
    /// The last decision and bind failure, for the view and to log changes
    /// once instead of every pass.
    last: Mutex<IncomingLast>,
}

#[derive(Clone)]
struct IncomingPlan {
    cfg: librqbit::IncomingConfig,
    /// A SOCKS proxy is configured ([`socks_proxy_from_env`]).
    proxy: bool,
    /// `RILLIO_TORRENT_LISTEN=1|0`, a developer override of the user's choice.
    env_override: Option<bool>,
}

/// The engine's inputs from the process environment, read in one place.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct EngineEnv {
    /// `RILLIO_SOCKS_PROXY`: bring-your-own SOCKS5 proxy (privacy): peers see
    /// the proxy's address, not yours. We never ship a curated proxy list: a
    /// stranger's free proxy sees your address and all traffic, and often
    /// cannot carry UDP (breaks DHT). Trust is the user's to bring.
    pub socks_proxy: Option<String>,
    /// `RILLIO_TORRENT_LISTEN=1|true|0|false`: overrides the user's choice
    /// (a developer switch; a dev shell sets 0 to avoid the firewall prompt).
    pub listen_override: Option<bool>,
    /// `RILLIO_INCOMING_BIND`: the address the engine receives on (the
    /// incoming-peer listener and the DHT socket). All interfaces by default.
    /// Tests do not read it: they build their engines with
    /// [`EngineEnv::local_only`] (a socket on all interfaces makes Windows
    /// ask the user to allow every new test binary).
    pub incoming_bind: std::net::IpAddr,
    /// The ports tried, first free wins. [`INCOMING_PORTS`] in the app; a
    /// test gives each engine its own so parallel tests cannot answer on
    /// each other's port.
    pub incoming_ports: std::ops::Range<u16>,
    /// Ask the router to forward the port (UPnP). Derived: on unless the
    /// listener is on the loopback address, which no router can forward to
    /// (so tests never touch the network's router).
    pub upnp: bool,
    /// Where a source's own trackers may point ([`crate::trackers`]):
    /// public addresses in the app; loopback only for a local-only engine.
    pub tracker_reach: crate::trackers::TrackerReach,
    /// The trackers every managed add announces to after the source's own
    /// ([`DEFAULT_TRACKERS`] in the app; none for a local-only engine).
    pub default_trackers: Vec<String>,
    /// Run a DHT node. On in the app; off for a local-only engine, whose
    /// node would bootstrap from public routers.
    pub dht: bool,
    /// The trackers a peer search for a stuck playback adds ([`crate::holes`]):
    /// the bundled public list in the app; none for a local-only engine (it
    /// reaches no public tracker of its own accord; a test sets its own).
    pub search_trackers: Vec<String>,
}

impl EngineEnv {
    pub fn from_env() -> anyhow::Result<Self> {
        let listen_override = match std::env::var("RILLIO_TORRENT_LISTEN") {
            Err(_) => None,
            Ok(v) => match v.trim() {
                "1" | "true" => Some(true),
                "0" | "false" => Some(false),
                "" => None,
                other => anyhow::bail!("RILLIO_TORRENT_LISTEN={other:?}: expected 1, true, 0 or false"),
            },
        };
        let incoming_bind = match std::env::var("RILLIO_INCOMING_BIND") {
            Err(_) => std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
            Ok(v) => v.trim().parse().with_context(|| format!("RILLIO_INCOMING_BIND={v:?} is not an IP address"))?,
        };
        Ok(Self {
            socks_proxy: socks_proxy_from_env(),
            listen_override,
            incoming_bind,
            incoming_ports: INCOMING_PORTS,
            upnp: !incoming_bind.is_loopback(),
            tracker_reach: crate::trackers::TrackerReach::Public,
            default_trackers: DEFAULT_TRACKERS.iter().map(|t| t.to_string()).collect(),
            dht: true,
            search_trackers: DEFAULT_TRACKERS.iter().map(|t| t.to_string()).collect(),
        })
    }

    /// Reachable from this machine only and reaching nothing outside it, and
    /// nothing read from the environment: the listener (when the rule opens
    /// it) is on the loopback address, on a port the system picks, with no
    /// UPnP; no DHT; no bundled public tracker on any add or search; a
    /// source's own trackers only on loopback, a magnet's and a `.torrent`
    /// blob's alike (a blob's web seeds and DHT nodes are left out). Tests
    /// and tools build engines
    /// this way, so no test binary ever listens on the network, raises a
    /// firewall prompt, asks the router for a mapping, or talks to anything
    /// off the machine (tests/local_only_stays_local.rs).
    pub fn local_only() -> Self {
        Self {
            socks_proxy: None,
            listen_override: None,
            incoming_bind: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            incoming_ports: LOCAL_ONLY_PORTS,
            upnp: false,
            tracker_reach: crate::trackers::TrackerReach::LoopbackOnly,
            default_trackers: Vec::new(),
            dht: false,
            search_trackers: Vec::new(),
        }
    }
}

/// How many MiB of downloaded blocks may wait in memory for the disk
/// (librqbit's `defer_writes_up_to`). Past it, the download waits for the
/// disk instead of growing the queue.
///
/// Measured 2026-12-04 (scratch bench, a 2 GiB stream over loopback from a
/// local seeder, cache on E: = Samsung 870 QVO, download cap lifted, about
/// 210 MB/s, 2-4 alternating runs each): complete 9.6-11.9 s at 32, 9.7-10.6 s
/// at 256, 9.7-11.0 s with the old unbounded queue, inside each other's
/// spread; first byte 0.17-0.28 s for all; peak working set 56-65 MiB at
/// 32, about 295 MiB at 256, 297-640 MiB unbounded (it grows with how far
/// the download outruns the disk). The 2 GiB stayed inside the drive's SLC
/// cache, so sustained QLC writes were not reached.
const DEFER_WRITES_MIB: usize = 32;

/// "Any free port" (port 0: the system picks one when the listener opens).
const LOCAL_ONLY_PORTS: std::ops::Range<u16> = 0..1;

#[derive(Default)]
struct IncomingLast {
    decision: Option<Result<(), IncomingOff>>,
    error: Option<String>,
}

impl IncomingCtl {
    fn inert() -> Self {
        Self::with_plan(None)
    }

    fn with_plan(plan: Option<IncomingPlan>) -> Self {
        Self {
            plan,
            poke: tokio::sync::Notify::new(),
            starting: Mutex::new(HashMap::new()),
            applying: tokio::sync::Mutex::new(()),
            last: Mutex::new(IncomingLast::default()),
        }
    }
}

/// Counts one add of `.1` as starting while it lives; dropping it wakes the
/// supervisor, which closes the port if nothing else is wanted.
struct StartingGuard(Arc<IncomingCtl>, Id20);

impl Drop for StartingGuard {
    fn drop(&mut self) {
        {
            let mut starting = self.0.starting.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(n) = starting.get_mut(&self.1) {
                *n -= 1;
                if *n == 0 {
                    starting.remove(&self.1);
                }
            }
        }
        self.0.poke.notify_one();
    }
}

/// Parse a KiB/s rate limit from an env var into librqbit's bytes-per-second
/// `NonZeroU32`. Unset / 0 / invalid ⇒ `None` (uncapped).
fn rate_limit_from_env(var: &str) -> Option<std::num::NonZeroU32> {
    std::env::var(var)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .and_then(|kib| kib.checked_mul(1024))
        .and_then(std::num::NonZeroU32::new)
}

/// The one rule for the trackers a fresh add announces to, whichever way the
/// torrent arrives (the stream route's `?tr=`, a `/create` `tracker:` source,
/// a recovery record): the source's own trackers first, in their order, then
/// [`DEFAULT_TRACKERS`], each url once. Returned as the magnet the add
/// resolves, with every tracker a `&tr=` param. `own` must already be vetted
/// ([`Engine::vetted_trackers`]): this only builds the uri.
///
/// librqbit 8.1.1 honours `AddTorrentOptions::trackers` ONLY on the `.torrent`
/// bytes path (session.rs extends the announce-list with them). The MAGNET path
/// builds its tracker list purely from `magnet.trackers` and drops `opts.trackers`
/// on the floor. Every infohash-only add - the stream route AND /cache/download -
/// goes through `get_or_create_for_file` -> a bare `magnet:?xt=urn:btih:<ih>`, so the
/// injection above was silently dead for ALL of them: those torrents ran DHT-only
/// and less-popular titles sat at 0 peers / 0 bytes forever (the exact failure the
/// DEFAULT_TRACKERS doc warns about). Putting them in the URI is the only channel
/// librqbit reads. Values are percent-encoded; `Magnet::parse` reads them back
/// through `url::Url::query_pairs`, which decodes.
fn magnet_with_trackers(info_hash: &str, own: &[String], defaults: &[String]) -> String {
    let mut out = format!("magnet:?xt=urn:btih:{info_hash}");
    let mut seen = std::collections::HashSet::new();
    let own = own.iter().map(|t| t.trim()).filter(|t| !t.is_empty());
    for tracker in own.chain(defaults.iter().map(String::as_str)) {
        if seen.insert(tracker) {
            out.push_str("&tr=");
            out.extend(form_urlencoded::byte_serialize(tracker.as_bytes()));
        }
    }
    out
}

/// Options for every add that creates a managed torrent. The download
/// selection is a REQUIRED argument, not an optional field left to its
/// default: librqbit's default (`only_files: None`) means "every file", and
/// leaving it there on every add is exactly how streaming one episode of a
/// season pack used to download the whole pack. Every caller states which
/// files it wants (see [`Pick`]).
fn add_torrent_options(only_files: Vec<usize>, default_trackers: &[String]) -> librqbit::AddTorrentOptions {
    librqbit::AddTorrentOptions {
        only_files: Some(only_files),
        // The engine's default trackers ([`EngineEnv::default_trackers`]).
        // Honoured on the .torrent-bytes path only. Every managed add is one
        // (see Engine::add_source), but a magnet's metadata resolution before
        // it ignores this, which is why magnets also carry them in the URI.
        trackers: Some(default_trackers.to_vec()),
        // Reuse existing cache files instead of failing on them. With
        // allow_overwrite=false librqbit's fs storage opens files with
        // `create_new` (fs.rs), so re-adding a torrent whose files already exist
        // - the normal "close the app, reopen, replay the same title" flow, and
        // any add after a partial download - fails init ("file is None" / "error
        // creating a new file") and the stream 500s. `overwrite: true` opens
        // existing files with truncate(false): the initial checksum pass
        // validates what's on disk and playback RESUMES. Safe under our sandbox -
        // ConfinedStorage still confines every path before init runs, so this
        // only ever reuses files already under the cache root.
        overwrite: true,
        ..Default::default()
    }
}

/// Which files a NEW torrent downloads from the moment it is added.
///
/// There is deliberately no "everything" variant: no caller wants a whole
/// torrent by default. Fetching more is always an explicit act (the Cache
/// page's `/cache/select`).
pub enum Pick<'a> {
    /// The caller already knows the files (a numeric stream index, a preload's
    /// `fileIdx`). Handed straight to librqbit as `only_files`, which validates
    /// the indices against the real file list and refuses the add if one is out
    /// of range; no decision over the file list is needed.
    Files(Vec<usize>),
    /// Decided from the file list, which a magnet only has once its metadata
    /// arrives. See [`Engine::add_source`] for how that stays add-time. `Ok(vec![])`
    /// is a valid answer: the torrent is added with nothing downloading (a
    /// browsed season pack before any episode is played).
    Decide(&'a (dyn Fn(&[types::File]) -> anyhow::Result<Vec<usize>> + Send + Sync)),
}

/// The one file a playback request names.
pub enum FileRef<'a> {
    /// A plain index (`/{ih}/7`, the rillio:// byte plane, a preload fileIdx).
    Index(usize),
    /// Needs the file list to resolve (`/{ih}/-1`, a filename, a `?f=`
    /// selector). `None` means the request names no file of this torrent.
    Resolve(&'a (dyn Fn(&[types::File]) -> Option<usize> + Send + Sync)),
}

impl FileRef<'_> {
    fn resolve(&self, files: &[types::File]) -> anyhow::Result<usize> {
        match self {
            FileRef::Index(i) if *i < files.len() => Ok(*i),
            FileRef::Index(i) => {
                anyhow::bail!("file index {i} is out of range ({} files)", files.len())
            }
            FileRef::Resolve(resolve) => {
                resolve(files).context("the request does not name a file of this torrent")
            }
        }
    }
}

/// The wire `File` for one torrent entry. Shared by [`Engine::files`] (a
/// managed torrent's metadata) and the pre-add file list of [`Engine::add_source`],
/// so a selection decided before the add addresses exactly the indices the
/// stream route resolves afterwards.
fn wire_file(relative: &Path, length: u64, offset: u64) -> types::File {
    let path = relative.to_string_lossy().replace('\\', "/");
    let name = relative
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.clone());
    types::File { name, path, length, offset }
}

/// BitTorrent tuning knobs the web's torrent-profile selector drives (POST
/// `/settings`) and `GET /settings` reports back, and which the stats `opts`
/// echo reflects.
///
/// IMPORTANT - librqbit 8.1.1 can only honor ONE of these for real: the
/// download-speed HARD limit, applied as the session-wide download rate cap
/// (`Session::ratelimits`, live-tunable via `set_download_bps`). The rest are
/// stored and reported so the profile selector round-trips, but librqbit has NO
/// knob for them, so they are documented as report-only rather than silently
/// pretended-applied (fail loud):
///   - `max_connections`: librqbit hardcodes a 128 live-peer semaphore
///     (`torrent_state/live`: `Semaphore::new(128)`); no public override exists.
///   - soft limit / min_peers / handshake+request timeouts: no librqbit analog.
/// See [`Engine::apply_bt_profile`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BtProfile {
    pub max_connections: u64,
    pub handshake_timeout: u64,
    pub request_timeout: u64,
    pub download_speed_soft_limit: f64,
    pub download_speed_hard_limit: f64,
    pub min_peers_for_stable: u64,
}

impl BtProfile {
    /// Aggressive default so a fresh install downloads fast out of the box.
    /// Byte-for-byte the web `TORRENT_PROFILES["ultra fast"]` entry, so a clean
    /// profile shows "ultra fast" (not "custom") in Settings.
    pub const ULTRA_FAST: BtProfile = BtProfile {
        max_connections: 400,
        handshake_timeout: 25_000,
        request_timeout: 6_000,
        download_speed_soft_limit: 8_388_608.0,
        download_speed_hard_limit: 78_643_200.0,
        min_peers_for_stable: 10,
    };
}

/// Clamp a bytes/sec download cap (an `f64` from the web profile) to librqbit's
/// `NonZeroU32`. Non-finite / sub-1-byte => `None` (uncapped).
fn download_bps_from(bytes_per_sec: f64) -> Option<std::num::NonZeroU32> {
    if !bytes_per_sec.is_finite() || bytes_per_sec < 1.0 {
        return None;
    }
    std::num::NonZeroU32::new(bytes_per_sec.min(u32::MAX as f64) as u32)
}

/// Insert `(info_hash, file_id)` into the prefetch-dedup set, returning `true`
/// only if it was newly inserted (i.e. the caller owns the one prefetch for that
/// pair). A poisoned lock yields `false` (skip - the prefetch is best-effort).
/// Split out from [`Engine::mark_prefetch`] so the dedup logic is unit-testable
/// without standing up a full librqbit session.
fn mark_prefetch_in(
    set: &Mutex<HashSet<(String, usize)>>,
    info_hash: &str,
    file_id: usize,
) -> bool {
    match set.lock() {
        Ok(mut s) => s.insert((info_hash.to_owned(), file_id)),
        Err(_) => false,
    }
}

/// What [`Engine::remove_all`] did, torrent by torrent. Returned to the
/// caller as it is: "remove everything" that silently kept something would
/// read as a cache that is empty when it is not.
#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveAllReport {
    /// Removed, data and all.
    pub removed: Vec<String>,
    /// Waiting to be restored: not removed, nothing of theirs touched.
    pub skipped: Vec<String>,
    /// Asked for and not (fully) done, with the reason.
    pub failed: Vec<RemoveAllFailure>,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveAllFailure {
    pub info_hash: String,
    pub error: String,
}

/// Shared torrent engine handle. Cheap to clone (`Arc` inside).
#[derive(Clone)]
pub struct Engine {
    session: Arc<Session>,
    /// How long an add may spend resolving a torrent's metadata from the
    /// swarm. [`METADATA_TIMEOUT`] always; a field only so the tests can
    /// shorten it instead of waiting minutes.
    resolve_timeout: Duration,
    /// Where a source's own trackers may point (see [`EngineEnv::tracker_reach`]).
    tracker_reach: crate::trackers::TrackerReach,
    /// What every managed add announces to after the source's own trackers
    /// (see [`EngineEnv::default_trackers`]).
    default_trackers: Arc<Vec<String>>,
    /// Absolute cache root; torrents whose files would escape it are refused.
    cache_root: Arc<PathBuf>,
    /// Last time each torrent (by lowercase hex infohash) was streamed or queried.
    /// Drives cache-cap eviction: least-recently-used torrents go first, and a
    /// recently-touched (i.e. currently-playing) one is protected. See
    /// [`Engine::touch`] and [`Engine::enforce_cache_cap`].
    last_access: Arc<Mutex<HashMap<String, Instant>>>,
    /// infohash -> unix epoch ms the torrent entered the cache (see
    /// [`Self::added_at_stamped`]); persisted as `added.json`.
    added: Arc<Mutex<HashMap<String, u64>>>,
    /// (infohash, file_id) pairs whose tail (MKV Cues) has already been
    /// prefetched, so we warm each file's Cues at most once per session. See
    /// [`Engine::mark_prefetch`] and the tail-prefetch in stream.rs.
    prefetched: Arc<Mutex<HashSet<(String, usize)>>>,
    /// Current BitTorrent tuning profile (the web torrent-profile selector).
    /// Only its download HARD limit is live-applied to the session; the rest is
    /// stored for `/settings` reporting and the stats `opts` echo. See
    /// [`BtProfile`] and [`Engine::apply_bt_profile`].
    bt: Arc<Mutex<BtProfile>>,
    /// The torrent preferences (`torrent-settings.json`): read once at start,
    /// changed only through [`Engine::update_torrent_settings`], which writes
    /// the file first and this copy after. Every reader (the incoming rule,
    /// the ephemeral sweeper, the settings page) reads this, never the file,
    /// so a write in progress or a damaged file cannot change a decision.
    torrent_settings: Arc<Mutex<types::TorrentSettings>>,
    /// Lowercase hex infohashes the user chose to KEEP ("download to cache"):
    /// the cache-cap sweeper never evicts these. Persisted to
    /// [`PINS_FILE`] in the cache root, loaded at [`Engine::new`].
    pinned: Arc<Mutex<HashSet<String>>>,
    /// Lowercase hex infohash -> unix time (seconds) the player reported the
    /// stream WATCHED (>= ~90% through). Streaming mode's ephemeral sweeper
    /// deletes un-pinned entries a while after this mark; pinned ("kept")
    /// entries are never touched. Persisted to [`WATCHED_FILE`] so a watched
    /// stream still cleans up after a restart.
    watched: Arc<Mutex<HashMap<String, u64>>>,
    /// Lowercase hex infohash -> the addon metadata the media was matched to
    /// (see [`CacheMeta`]). Persisted to [`META_FILE`] so a title identified
    /// once stays identified across restarts.
    meta: Arc<Mutex<HashMap<String, CacheMeta>>>,
    /// Serializes every download-selection change. A selection change is a
    /// read-modify-write of librqbit's `only_files` (read the list, add or drop
    /// a file, write the whole list back), and two unserialized ones (two first
    /// plays of different episodes, a play beside a Cache page toggle) each
    /// write back a list missing the other's file. Held from the read through
    /// librqbit's write; the only way to change a selection is through
    /// [`Engine::update_selection`], which takes it.
    ///
    /// One lock per engine, not per torrent: the critical section is a
    /// synchronous librqbit update plus librqbit's persistence write, and that
    /// write already takes a session-wide lock on `session.json`, so selection
    /// changes on different torrents were serialized anyway. A per-infohash map
    /// would add entries to clean up on every remove for no real concurrency.
    selection: Arc<tokio::sync::Mutex<()>>,
    /// Infohashes the startup guard kept out of the session because their
    /// saved metadata was unusable (see [`set_aside_unrestorable`]). Fixed at
    /// start; for the embedder's log.
    set_aside_at_start: Arc<Vec<String>>,
    /// librqbit's persistence folder (`<cache>/session`), where our metadata
    /// copies and set-aside records live beside its files.
    session_dir: Arc<PathBuf>,
    /// The torrents currently set aside, by infohash. They are not in the
    /// session; the cache list shows them with their issue, and they leave
    /// this map when restored or removed.
    unrestored: Arc<Mutex<HashMap<String, Unrestored>>>,
    /// THE MUTATION GATE. One lock for every operation that changes which
    /// index points at a torrent's data, held for the whole of the operation:
    ///
    /// - EVERY registration of a torrent ([`Engine::add_source`]): the
    ///   decision "in the session / has a recovery record / new" and the
    ///   registration it leads to are one step, so none can interleave with
    ///   another. A set-aside torrent goes back one way only
    ///   ([`Engine::register_from_record`]), whoever asked: background
    ///   restore, "fetch again", or a play of that hash;
    /// - removal of one torrent ([`Engine::remove`]) or of all
    ///   ([`Engine::remove_all`]);
    /// - everything that makes librqbit rewrite a session entry: pause,
    ///   resume, a selection change (see [`Engine::still_managed`]).
    ///
    /// How long it is held: a registration is local work only (write the
    /// metadata copy, librqbit registers and persists the torrent and SPAWNS
    /// its check; measured about 20 ms each, 24 torrents in 0.5 s at start);
    /// a removal is librqbit's delete (index, then one unlink per file).
    ///
    /// The invariant they keep, at every instant, including after a crash or a
    /// failed step:
    ///
    /// 1. EVERY DATA FOLDER OR FILE WE DOWNLOADED IS REFERENCED BY AT LEAST
    ///    ONE DURABLE INDEX: its entry in librqbit's `session.json`, or a
    ///    recovery record under `session/unrestored/`. A record is written
    ///    durably before its entry leaves `session.json` (startup guard), and
    ///    is NOT deleted when the torrent is restored: librqbit does not sync
    ///    `session.json`, so the record stays until a later start reads the
    ///    entry back from disk. Being in both is harmless; being in neither is
    ///    what must never happen.
    /// 2. DATA IS ONLY EVER DELETED BY librqbit, FOR A TORRENT IN THE SESSION,
    ///    FROM THAT TORRENT'S OWN FILE LIST. Nothing here deletes data on the
    ///    strength of a recorded folder: a set-aside torrent cannot be removed
    ///    until it is restored, and says so. A removal that did not fully
    ///    happen (a file librqbit could not delete, a record left behind) is
    ///    an error to the caller, never a success.
    ///
    /// LOCK ORDER, the only one: [`Engine::selection`], then this gate, then
    /// whatever librqbit locks inside the call made under them. The gate is
    /// never held while waiting for `selection`, and no caller waits for a
    /// gate-owning task (a registration, a restore, a removal) while holding
    /// `selection`: the one path that holds both, a selection write, takes the
    /// gate itself, directly, as the inner lock. Everything else takes the
    /// gate alone.
    ///
    /// A selection write stays under the gate on purpose. librqbit rewrites
    /// the session entry of whatever handle it is given, so the write has to
    /// be serialized with removal or it can put a removed torrent's entry
    /// back. The price is that whatever blocks inside librqbit's
    /// `update_only_files` blocks the gate, which is why the deadlock that
    /// call had is fixed at its source (vendor/README-RILLIO.md) and pinned by
    /// `tests/selection_vs_peer_churn.rs`.
    ///
    /// What is deliberately NOT under the gate: waiting on the swarm for a
    /// set-aside torrent's metadata (minutes, and it changes nothing on disk;
    /// the gate is taken afterwards and the record re-checked), and the
    /// in-memory reason of a failed restore (record files are written once and
    /// never rewritten, so there is no late write to race a removal).
    gate: Arc<tokio::sync::Mutex<()>>,
    /// ONE ENGINE PER CACHE. The exclusive lock on `session/engine.lock`,
    /// taken by [`Engine::new`] before it reads or rewrites anything and held
    /// until the session is stopped (in practice: until the process is gone,
    /// the operating system drops it with the handle).
    ///
    /// Two engines on one cache was not hypothetical (2026-10-13 18:14 and
    /// 18:28, and earlier days): a relaunch while the previous process was
    /// still exiting started a second full instance, whose engine restored
    /// the same `session.json` on another port. Each engine rewrites that
    /// index and the fastresume bitfields from its OWN memory, so the last
    /// writer silently drops what the other added or removed, and both write
    /// piece data into the same files. With the lock the second engine does
    /// not start: `Engine::new` fails with the reason, and the embedder
    /// retries until the first one has let go.
    ///
    /// `None` for an engine built around a session it did not open
    /// ([`Engine::from_session`], tests).
    cache_lock: Arc<Mutex<Option<std::fs::File>>>,
    /// What colour format each torrent file is, as learnt from the file
    /// (see [`crate::colour`]). Outlives the torrents: removal does not touch it.
    colour: Arc<crate::colour::ColourStore>,
    /// Torrents that are in the engine ONLY because a colour probe asked for
    /// them ([`Engine::probe_claim`]), with who holds each. Such a torrent is
    /// not the user's: the cache list does not show it, nothing marks it
    /// watched or kept, it lives in a folder of its own
    /// ([`Engine::probe_folder`]), and when its last holder lets go
    /// ([`Engine::probe_release`]) it is removed with its bytes. Any play of
    /// it, or any add by the user, ADOPTS it ([`Engine::adopt`]): it leaves
    /// this map and is from then on an ordinary download.
    ///
    /// Changed ONLY under [`Engine::gate`]: a claim, an adoption and a
    /// release's "is it still a probe, then remove it" are each one step under
    /// that lock, so a play can never be handed a torrent a release is
    /// removing, nor a release remove one a play adopted.
    ///
    /// The infohashes are persisted to [`PROBES_FILE`] so a probe torrent a
    /// crash left behind is removed at the next start instead of turning up in
    /// the cache as a download nobody made; the holders are not (a restart
    /// ends every read).
    probes: Arc<Mutex<HashMap<String, ProbeOwners>>>,
    /// Incoming connections: open while a torrent is active, the user did not
    /// refuse, and no proxy is configured. See [`Engine::apply_incoming`].
    incoming: Arc<IncomingCtl>,
    /// Player reads parked on missing pieces: release, peer search, hole
    /// verdicts ([`crate::holes`]).
    holes: Arc<crate::holes::HoleHub>,
    /// Test-only pause points ([`Checkpoint`]).
    #[cfg(test)]
    holds: Arc<Mutex<HashMap<Checkpoint, Hold>>>,
}

/// A named point inside an engine operation where a TEST can stop it, run
/// something else, and let it go on: races proven in a fixed order, with no
/// clock. Only tests arm them; elsewhere [`Engine::checkpoint`] is empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Checkpoint {
    /// A probe release has decided to remove its torrent, not yet removed it.
    ReleaseDecided,
    /// A play has the torrent's handle in hand, not yet returned it.
    PlayHasHandle,
}

#[cfg(test)]
struct Hold {
    reached: tokio::sync::oneshot::Sender<()>,
    go: tokio::sync::oneshot::Receiver<()>,
}

/// Filename of the persisted probe set (see [`Engine::probes`]), under the
/// cache root.
const PROBES_FILE: &str = "probes.json";

/// Read the persisted probe set. Absent => empty. Unreadable or malformed is
/// logged loud and read as empty (on doubt, never delete): the only cost is
/// that a probe torrent left by a crash stays in the cache as an ordinary
/// (visible, removable) entry.
fn read_probes(cache_dir: &Path) -> HashSet<String> {
    match std::fs::read(cache_dir.join(PROBES_FILE)) {
        Ok(bytes) => serde_json::from_slice::<Vec<String>>(&bytes)
            .map(|v| v.into_iter().collect())
            .unwrap_or_else(|e| {
                tracing::error!("probes: {PROBES_FILE} is unreadable ({e}); a probe left by a crash will show in the cache");
                HashSet::new()
            }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashSet::new(),
        Err(e) => {
            tracing::error!("probes: reading {PROBES_FILE} failed ({e}); a probe left by a crash will show in the cache");
            HashSet::new()
        }
    }
}

/// Persist the probe set, whole or not at all (temporary file, then a
/// rename). The caller decides what a failure means: refusing a claim,
/// failing an adoption loudly (see [`Engine::adopt_gated`]).
fn write_probes<'a>(cache_dir: &Path, probes: impl Iterator<Item = &'a String>) -> anyhow::Result<()> {
    let mut list: Vec<&String> = probes.collect();
    list.sort();
    let body = serde_json::to_vec(&list).expect("probe list serializes");
    write_durably(&cache_dir.join(PROBES_FILE), &body).with_context(|| format!("saving {PROBES_FILE}"))
}

/// Who asked for a probe ([`Engine::probe_claim`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeAsk {
    /// The picker, on its own: only while the viewer turned probing on.
    Automatic,
    /// The viewer, from a stream's info window: a click, like Play.
    Viewer,
}

/// Who holds one probe torrent (see [`Engine::probes`]). One slot per kind
/// of asker, each holding the token of its latest claim: the info window's
/// "Read again" replaces its own claim instead of stacking a second one, and
/// a late release of a replaced claim changes nothing. The torrent goes when
/// both slots are empty.
#[derive(Debug, Default)]
struct ProbeOwners {
    viewer: Option<u64>,
    automatic: Option<u64>,
    /// Claims whose read is still running. While none is, a held probe
    /// torrent is paused ([`Engine::probe_read_done`]): it is kept (for Play)
    /// but takes no more of the swarm.
    reading: HashSet<u64>,
}

impl ProbeOwners {
    fn slot(&mut self, asked: ProbeAsk) -> &mut Option<u64> {
        match asked {
            ProbeAsk::Viewer => &mut self.viewer,
            ProbeAsk::Automatic => &mut self.automatic,
        }
    }

    fn held(&self) -> bool {
        self.viewer.is_some() || self.automatic.is_some()
    }
}

/// One asker's hold on a probe torrent ([`Engine::probe_claim`]): what
/// [`Engine::probe_fetch`], [`Engine::probe_read_done`] and
/// [`Engine::probe_release`] take. Every claim must be released, whatever
/// happened to its read.
#[derive(Debug, Clone)]
pub struct ProbeClaim {
    info_hash: String,
    asked: ProbeAsk,
    token: u64,
}

impl ProbeClaim {
    pub fn info_hash(&self) -> &str {
        &self.info_hash
    }
}

static NEXT_PROBE_CLAIM: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Who an add is for ([`Engine::add_source`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// The user (a play, an add): a probe torrent it finds becomes theirs.
    User,
    /// A colour probe: registered in its own folder, only while held.
    Probe,
}

/// Under the cache root, the folder that holds every probe torrent's own
/// folder (see [`Engine::probe_folder`]).
const PROBES_DIR: &str = "probes";

/// Take the cache's engine lock (see [`Engine::cache_lock`]), or say who has it.
fn lock_cache(session_dir: &Path) -> anyhow::Result<std::fs::File> {
    std::fs::create_dir_all(session_dir).with_context(|| format!("creating {session_dir:?}"))?;
    let path = session_dir.join("engine.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening the cache lock {path:?}"))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => anyhow::bail!(
            "another Rillio is still using this cache ({}); the streaming engine starts once it has exited",
            session_dir.parent().unwrap_or(session_dir).display()
        ),
        Err(std::fs::TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking the cache lock {path:?}"))
        }
    }
}

/// Filename of the persisted pin set, under the cache root.
const PINS_FILE: &str = "pins.json";

/// Read the persisted pin set. Absent/unreadable/malformed => empty (nothing
/// pinned) - pins are cache-keeping hints, not integrity data.
fn read_pins(cache_dir: &std::path::Path) -> HashSet<String> {
    std::fs::read(cache_dir.join(PINS_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
        .map(|v| v.into_iter().collect())
        .unwrap_or_default()
}

/// Persist the pin set. Loud on failure: an unsaved pin silently un-pins on the
/// next start, which the sweeper could then evict.
fn write_pins(cache_dir: &std::path::Path, pins: &HashSet<String>) {
    let list: Vec<&String> = pins.iter().collect();
    let body = serde_json::to_vec(&list).expect("pin list serializes");
    if let Err(e) = std::fs::write(cache_dir.join(PINS_FILE), body) {
        tracing::error!("pins: persisting {PINS_FILE} failed: {e}");
    }
}

/// Filename of the persisted per-torrent metadata sidecar, under the cache root.
const META_FILE: &str = "cache-meta.json";

/// What the app knows about the media inside a torrent: the addon metadata it
/// was matched to. Written either when playback starts from a real title in the
/// app (we already have all of this) or, for a torrent that arrived without
/// context, after searching the installed addons by its release name.
///
/// Deliberately opaque here: the server does not interpret these fields, it
/// stores and returns them, so the web can evolve the shape (extra art, a
/// release year, an episode label) without a server change. Only the sidecar's
/// map shape is the server's business.
pub type CacheMeta = serde_json::Value;

fn read_meta(cache_dir: &std::path::Path) -> HashMap<String, CacheMeta> {
    std::fs::read(cache_dir.join(META_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<HashMap<String, CacheMeta>>(&bytes).ok())
        .unwrap_or_default()
}

/// Persist the metadata sidecar. Loud on failure: losing it means the Cache
/// page falls back to scene filenames, which is exactly the state this exists
/// to fix.
fn write_meta(cache_dir: &std::path::Path, meta: &HashMap<String, CacheMeta>) {
    let body = serde_json::to_vec(meta).expect("cache metadata serializes");
    if let Err(e) = std::fs::write(cache_dir.join(META_FILE), body) {
        tracing::error!("cache-meta: persisting {META_FILE} failed: {e}");
    }
}

/// Filename of the persisted watched map, under the cache root.
const WATCHED_FILE: &str = "watched.json";

/// Read the persisted watched map. Absent/unreadable/malformed => empty -
/// watched marks are cleanup hints, not integrity data.
fn read_watched(cache_dir: &std::path::Path) -> HashMap<String, u64> {
    std::fs::read(cache_dir.join(WATCHED_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<HashMap<String, u64>>(&bytes).ok())
        .unwrap_or_default()
}

/// Persist the watched map. Loud on failure: a lost mark means a watched stream
/// silently never cleans up (the failure direction is at least data-safe).
fn write_watched(cache_dir: &std::path::Path, watched: &HashMap<String, u64>) {
    let body = serde_json::to_vec(watched).expect("watched map serializes");
    if let Err(e) = std::fs::write(cache_dir.join(WATCHED_FILE), body) {
        tracing::error!("watched: persisting {WATCHED_FILE} failed: {e}");
    }
}

/// Filename of the persisted added-at map (unix epoch MILLISECONDS, matching
/// what `Date` on the web side consumes directly), under the cache root.
const ADDED_FILE: &str = "added.json";

/// Read the persisted added-at map. Absent/unreadable/malformed => empty -
/// added dates are presentation hints (the Cache page's sort), not integrity
/// data; missing entries are backfilled from on-disk file times (see
/// [`Engine::added_at_stamped`]).
fn read_added(cache_dir: &std::path::Path) -> HashMap<String, u64> {
    std::fs::read(cache_dir.join(ADDED_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<HashMap<String, u64>>(&bytes).ok())
        .unwrap_or_default()
}

/// Persist the added-at map. Loud on failure: a lost stamp re-backfills from
/// file times on the next list, so the failure direction is only a possibly
/// drifting sort date.
fn write_added(cache_dir: &std::path::Path, added: &HashMap<String, u64>) {
    let body = serde_json::to_vec(added).expect("added map serializes");
    if let Err(e) = std::fs::write(cache_dir.join(ADDED_FILE), body) {
        tracing::error!("added: persisting {ADDED_FILE} failed: {e}");
    }
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Stale-fastresume guard
// ---------------------------------------------------------------------------
//
// librqbit 8.1.1 persists per-torrent fastresume under `<cache_root>/session/`:
// `session.json` (per-torrent output_folder), `<infohash>.bitv` (the raw
// BitTorrent have-bitfield, Msb0) and `<infohash>.torrent` (metainfo). On
// restore it TRUSTS the .bitv unconditionally: if the bitfield says "have all"
// but the data files at output_folder are gone (moved/deleted externally),
// librqbit preallocates fresh zero-filled files, reports the torrent 100%
// complete, and the stream route serves gigabytes of zeros (mpv dies with
// "unrecognized file format"). Silent corruption; the guard below runs BEFORE
// the Session is constructed and deletes the .bitv of any torrent whose claimed
// progress provably has no data behind it, forcing a clean re-download instead.

/// How many bytes of a file's head (and tail) the zero-prealloc check samples.
/// Never full reads: 64 KiB from each end is enough to tell a preallocated
/// zero-filled file from real media (which always has nonzero structure).
const ZERO_SAMPLE_LEN: u64 = 64 * 1024;

/// One torrent entry of librqbit's `session/session.json`, reduced to the two
/// fields the guard needs. Unknown fields are ignored, and the file itself is
/// never rewritten, so the rest of the entry stays untouched.
#[derive(serde::Deserialize)]
struct PersistedTorrentEntry {
    info_hash: String,
    output_folder: PathBuf,
}

/// The `session.json` shape (`{"torrents": {"<id>": {...}}}`).
#[derive(serde::Deserialize)]
struct PersistedSessionDb {
    torrents: HashMap<String, PersistedTorrentEntry>,
}

fn bitv_path(session_dir: &Path, info_hash: &str) -> PathBuf {
    session_dir.join(format!("{info_hash}.bitv"))
}

/// Whether the raw bitfield claims EVERY piece is downloaded. BitTorrent
/// bitfields are Msb0 (piece 0 = highest bit of byte 0); trailing pad bits of
/// the last byte are ignored.
fn bitv_claims_all_pieces(bitv: &[u8], num_pieces: usize) -> bool {
    if num_pieces == 0 {
        return false;
    }
    let full_bytes = num_pieces / 8;
    let rem_bits = num_pieces % 8;
    if bitv.len() < full_bytes + usize::from(rem_bits > 0) {
        return false;
    }
    if !bitv[..full_bytes].iter().all(|&b| b == 0xFF) {
        return false;
    }
    if rem_bits > 0 {
        let mask = 0xFFu8 << (8 - rem_bits);
        if bitv[full_bytes] & mask != mask {
            return false;
        }
    }
    true
}

/// Sample the first and last [`ZERO_SAMPLE_LEN`] bytes of `path`. `true` means
/// every sampled byte is zero, i.e. the file looks like a fresh preallocation
/// rather than downloaded data. Errors propagate (caller keeps the fastresume
/// when it cannot verify).
fn file_head_tail_all_zeros(path: &Path) -> anyhow::Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).with_context(|| format!("opening {path:?}"))?;
    let len = f.metadata().with_context(|| format!("stat {path:?}"))?.len();
    if len == 0 {
        // An existing but empty file carries no data; equivalent to all-zero.
        return Ok(true);
    }
    let head = len.min(ZERO_SAMPLE_LEN) as usize;
    let mut buf = vec![0u8; head];
    f.read_exact(&mut buf).with_context(|| format!("reading head of {path:?}"))?;
    if buf.iter().any(|&b| b != 0) {
        return Ok(false);
    }
    if len > ZERO_SAMPLE_LEN {
        let tail = ZERO_SAMPLE_LEN.min(len - ZERO_SAMPLE_LEN) as usize;
        f.seek(SeekFrom::End(-(tail as i64)))
            .with_context(|| format!("seeking tail of {path:?}"))?;
        let mut buf = vec![0u8; tail];
        f.read_exact(&mut buf).with_context(|| format!("reading tail of {path:?}"))?;
        if buf.iter().any(|&b| b != 0) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Decide whether one torrent's fastresume is provably stale. Returns
/// `Some(reason)` when the .bitv must be invalidated, `None` to keep it, and
/// `Err` when it cannot be verified (caller keeps it and warns).
///
/// Deliberately conservative, two rules only:
/// 1. The .bitv claims progress (any bit set) but NONE of the torrent's
///    payload files exist at the recorded output_folder: a fully absent
///    download. Partially-moved trees (some files still present) are kept.
/// 2. The .bitv claims EVERY piece, all payload files exist, and every one of
///    them samples all-zero at head and tail: the zero-preallocated corpse a
///    previous run left behind after trusting rule-1 state. A false positive
///    here only costs a re-hash/re-download; the data files themselves are
///    never touched.
fn check_fastresume_stale(
    session_dir: &Path,
    entry: &PersistedTorrentEntry,
) -> anyhow::Result<Option<&'static str>> {
    let torrent_file = session_dir.join(format!("{}.torrent", entry.info_hash));
    // No bitfield means nothing to verify, whatever the metadata file is.
    if !bitv_path(session_dir, &entry.info_hash).exists() {
        return Ok(None);
    }
    let torrent_raw = std::fs::read(&torrent_file)
        .with_context(|| format!("reading {torrent_file:?} (cannot enumerate expected files)"))?;
    check_fastresume_stale_with(session_dir, entry, &torrent_raw)
}

/// [`check_fastresume_stale`] with the torrent's metadata in hand rather than
/// read from `<hash>.torrent`: a torrent being RESTORED has its metadata from
/// wherever the restore got it, and its old bitfield is still on disk. The
/// same question must be asked then, or a set-aside torrent whose data went
/// missing while it waited comes back complete on the strength of that
/// bitfield (librqbit's own fastresume validation treats only read ERRORS as
/// a broken bitfield, not a piece that fails its hash).
fn check_fastresume_stale_with(
    session_dir: &Path,
    entry: &PersistedTorrentEntry,
    torrent_raw: &[u8],
) -> anyhow::Result<Option<&'static str>> {
    let bitv_bytes = match std::fs::read(bitv_path(session_dir, &entry.info_hash)) {
        Ok(b) => b,
        // No fastresume, nothing to invalidate.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("reading .bitv"),
    };
    if bitv_bytes.iter().all(|&b| b == 0) {
        // Claims no progress; a full initial check runs anyway.
        return Ok(None);
    }
    let meta = torrent_from_bytes::<ByteBuf>(torrent_raw).context("parsing the torrent's metadata")?;

    // Payload files only: bep-47 padding files are never written to disk, and
    // zero-length files prove nothing about downloaded data.
    let files: Vec<PathBuf> = meta
        .info
        .iter_file_details()
        .context("listing torrent files")?
        .filter(|fd| !fd.attrs().padding && fd.len > 0)
        .map(|fd| fd.filename.to_pathbuf())
        .collect::<anyhow::Result<_>>()?;
    if files.is_empty() {
        return Ok(None);
    }

    let existing: Vec<PathBuf> = files
        .iter()
        .map(|rel| entry.output_folder.join(rel))
        .filter(|p| p.is_file())
        .collect();
    if existing.is_empty() {
        return Ok(Some("no data files exist at the recorded output folder"));
    }

    let num_pieces = meta.info.pieces.as_ref().len() / 20;
    if existing.len() == files.len() && bitv_claims_all_pieces(&bitv_bytes, num_pieces) {
        for path in &existing {
            if !file_head_tail_all_zeros(path)? {
                return Ok(None);
            }
        }
        return Ok(Some(
            "bitfield claims complete but every data file samples all-zero (stale preallocation)",
        ));
    }
    Ok(None)
}

/// Startup guard: walk `session.json` and delete the `.bitv` of every torrent
/// whose fastresume is provably stale (see [`check_fastresume_stale`]), so the
/// librqbit [`Session`] constructed right after never trusts it. The
/// `.torrent` file stays so metadata survives and the torrent re-adds without
/// a magnet round-trip; librqbit then runs a fresh initial check and
/// re-downloads instead of serving zeros. Every invalidation and every
/// entry that cannot be verified is logged loudly.
fn invalidate_stale_fastresume(session_dir: &Path) {
    let db_path = session_dir.join("session.json");
    let raw = match std::fs::read(&db_path) {
        Ok(b) => b,
        // Fresh install / first boot: no persisted session, nothing to guard.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            tracing::warn!("fastresume-guard: cannot read {db_path:?}: {e}; skipping guard");
            return;
        }
    };
    let db: PersistedSessionDb = match serde_json::from_slice(&raw) {
        Ok(db) => db,
        Err(e) => {
            // Malformed db: librqbit itself fails loud constructing the
            // session; not this guard's call to delete anything.
            tracing::warn!("fastresume-guard: {db_path:?} unparseable ({e}); leaving it to librqbit");
            return;
        }
    };
    for entry in db.torrents.values() {
        // The infohash names files we join onto session_dir; only the exact
        // 40-char lowercase-hex shape librqbit writes is trusted.
        let ih = entry.info_hash.as_str();
        if ih.len() != 40 || !ih.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
            tracing::warn!("fastresume-guard: skipping malformed info_hash {ih:?} in {db_path:?}");
            continue;
        }
        match check_fastresume_stale(session_dir, entry) {
            Ok(Some(reason)) => {
                let bitv = bitv_path(session_dir, ih);
                match std::fs::remove_file(&bitv) {
                    Ok(()) => tracing::warn!(
                        "fastresume-guard: invalidated fastresume for {ih} ({reason}); \
                         output_folder={:?}; deleted {bitv:?} so librqbit re-checks instead of \
                         trusting stale state and serving zeros",
                        entry.output_folder,
                    ),
                    Err(e) => tracing::warn!(
                        "fastresume-guard: {ih} is stale ({reason}) but deleting {bitv:?} \
                         failed: {e}; librqbit may resume corrupt state"
                    ),
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(
                "fastresume-guard: cannot verify {ih}: {e:#}; keeping its fastresume as-is"
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Unrestorable-entry guard
// ---------------------------------------------------------------------------
//
// librqbit 8.1.1 restores a session by re-adding every entry of
// `session/session.json` and AWAITS all of those adds inside
// `Session::new_with_opts`. An entry whose `<infohash>.torrent` is missing or
// empty is restored as a bare magnet (session_persistence `into_add_torrent`),
// and a magnet add waits for a peer to deliver the metadata with NO deadline.
// One such entry that nobody can serve therefore kept the session, and with it
// the whole streaming server, from ever existing: no cache list, no cached
// cards, no playback, on every launch. It is reachable in the field because
// librqbit rewrites every `.torrent` at every start (open, truncate, write),
// so a process killed at the wrong moment leaves one empty.
//
// The guard below runs BEFORE the session is built, like the fastresume guard
// above: every entry whose saved metadata is unusable is moved out of
// `session.json` into `session/unrestored.json`, so librqbit never sees it,
// and the engine restores those entries itself afterwards, in the background
// and bounded (see [`Engine::restore_set_aside`]). Nothing on disk is deleted:
// the data files and the fastresume bitfield stay, so a restored torrent
// resumes instead of downloading again.

//
// Two things make the guard exact and safe:
//
// - OUR OWN COPY of every torrent's metadata, `session/metadata/<hash>.torrent`,
//   written durably (temp file, sync, rename) when a torrent is added and
//   backfilled at start for torrents that predate it. librqbit's own
//   `<hash>.torrent` is rewritten non-atomically at every start, which is how
//   one ends up empty; ours is only ever replaced whole. An unusable
//   `<hash>.torrent` is HEALED from the copy before the session is built:
//   offline, exact, and the torrent is never set aside at all.
// - ONE RECORD FILE PER set-aside torrent, `session/unrestored/<hash>.json`,
//   for the entries with no copy to heal from (anything poisoned before the
//   copies existed). There is no shared index to rewrite, so recording one
//   torrent cannot lose another, and an unreadable record affects only itself.
//   A record is made durable BEFORE its entry leaves `session.json`: the worst
//   a crash can leave is an entry in both, which the next start resolves, never
//   in neither.

/// Directory of our own metadata copies, under `session/`.
const METADATA_COPY_DIR: &str = "metadata";
/// Directory of the per-torrent records of set-aside torrents, under `session/`.
const UNRESTORED_DIR: &str = "unrestored";
/// How often the background restore tries the torrents still set aside again.
const RESTORE_RETRY_EVERY: Duration = Duration::from_secs(600);

/// A torrent set aside at startup: librqbit's own persisted fields for it
/// (kept verbatim so it goes back exactly where it was: same folder, same
/// selection, same paused state), plus why it is waiting.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Unrestored {
    pub(crate) info_hash: String,
    #[serde(default)]
    trackers: Vec<String>,
    pub(crate) output_folder: PathBuf,
    #[serde(default)]
    only_files: Option<Vec<usize>>,
    #[serde(default)]
    is_paused: bool,
    /// The last reason it could not be restored, for the Cache window.
    #[serde(default)]
    pub(crate) reason: String,
}

fn is_persisted_info_hash(ih: &str) -> bool {
    ih.len() == 40 && ih.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn saved_torrent_path(session_dir: &Path, info_hash: &str) -> PathBuf {
    session_dir.join(format!("{info_hash}.torrent"))
}

fn metadata_copy_path(session_dir: &Path, info_hash: &str) -> PathBuf {
    session_dir.join(METADATA_COPY_DIR).join(format!("{info_hash}.torrent"))
}

fn record_path(session_dir: &Path, info_hash: &str) -> PathBuf {
    session_dir.join(UNRESTORED_DIR).join(format!("{info_hash}.json"))
}

/// The `.torrent` at `path` if it is usable as the metadata of `info_hash`:
/// present, not empty, parseable, and of that torrent. `Err` carries why not.
fn usable_torrent_bytes(path: &Path, info_hash: &str) -> anyhow::Result<Vec<u8>> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {path:?}"))?;
    if bytes.is_empty() {
        anyhow::bail!("{path:?} is empty");
    }
    let meta = torrent_from_bytes::<ByteBuf>(&bytes).with_context(|| format!("parsing {path:?}"))?;
    if meta.info_hash.as_string() != info_hash {
        anyhow::bail!("{path:?} is the metadata of {}, not of {info_hash}", meta.info_hash.as_string());
    }
    Ok(bytes)
}

/// Write `bytes` to `path` through a synced temp file and a write-through
/// replace. Used for every index file this code writes: recovery records,
/// metadata copies, and its rewrite of `session.json`.
///
/// What is guaranteed when this returns `Ok`:
/// - the temp file's CONTENT is on stable storage: `sync_all` is
///   `FlushFileBuffers` on its handle (fsync elsewhere);
/// - the replace is atomic for a reader: `path` is the old file or the whole
///   new one, never a mixture or a half-written file;
/// - on Windows the replace is `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING |
///   MOVEFILE_WRITE_THROUGH`. Microsoft documents `MOVEFILE_WRITE_THROUGH` as
///   the call not returning until the file is actually moved on the disk
///   (<https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-movefileexw>).
///   That is the documented primitive for "the rename has reached the disk";
///   the same page spells the flush out for a move done as copy-and-delete,
///   and a same-directory replace like this one is a rename, so what is relied
///   on here is the flag's first sentence;
/// - elsewhere (the Android build): rename, then fsync of the parent
///   directory, which is what makes a rename durable on a POSIX file system.
///
/// What is not: anything about hardware that acknowledges a flush it has not
/// performed. Callers still order their writes so that the worst outcome of a
/// lost write is an entry in both indexes, never in neither (see the mutation
/// protocol on `Engine::gate`).
fn write_durably(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let dir = path.parent().context("write_durably: the path has no parent")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {dir:?}"))?;
    let mut tmp_name = path.file_name().context("write_durably: the path has no file name")?.to_owned();
    tmp_name.push(".tmp");
    let tmp = dir.join(tmp_name);
    {
        let mut f = std::fs::File::create(&tmp).with_context(|| format!("creating {tmp:?}"))?;
        f.write_all(bytes).with_context(|| format!("writing {tmp:?}"))?;
        f.sync_all().with_context(|| format!("syncing {tmp:?}"))?;
    }
    replace_write_through(&tmp, path).with_context(|| format!("replacing {path:?} with {tmp:?}"))
}

/// Replace `to` with `from` and do not return before the move is on disk.
#[cfg(windows)]
fn replace_write_through(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    // kernel32, declared here rather than through a bindings crate: one
    // function, no new dependency.
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    let wide = |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain(std::iter::once(0)).collect() };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both pointers are to NUL-terminated UTF-16 buffers that outlive
    // the call; the function reads them and nothing else.
    let moved = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) };
    if moved == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_write_through(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)?;
    // A rename is durable once its directory is.
    match to.parent() {
        Some(dir) => std::fs::File::open(dir)?.sync_all(),
        None => Ok(()),
    }
}

/// The full paths of a torrent's files, for checking after a removal that
/// they are gone. `Err` when either half is unknown: a removal that cannot
/// say where the files were must not go on to conclude that none is left
/// (and, for a restored torrent, delete the record that is their only other
/// index). An empty list is only ever the answer for a torrent with no files.
fn payload_paths(
    folder: Option<PathBuf>,
    relative_files: anyhow::Result<Vec<PathBuf>>,
) -> anyhow::Result<Vec<PathBuf>> {
    let folder = folder.context("the folder its files are in could not be determined")?;
    let relative_files = relative_files.context("its file list could not be determined")?;
    Ok(relative_files.iter().map(|file| folder.join(file)).collect())
}

#[cfg(test)]
mod payload_paths_tests {
    use super::*;

    /// The state the review constructed: a torrent in the session whose
    /// folder is not known. It used to yield an empty file list, so the
    /// "is anything left?" check passed with nothing checked.
    #[test]
    fn an_unknown_folder_is_an_error_not_an_empty_file_list() {
        let files = Ok(vec![PathBuf::from("a.mkv")]);
        let err = payload_paths(None, files).unwrap_err();
        assert!(format!("{err:#}").contains("folder"), "{err:#}");
    }

    #[test]
    fn an_unknown_file_list_is_an_error_too() {
        let err = payload_paths(Some(PathBuf::from("cache")), Err(anyhow::anyhow!("torrent is not resolved")))
            .unwrap_err();
        assert!(format!("{err:#}").contains("file list"), "{err:#}");
    }

    #[test]
    fn known_folder_and_files_give_every_path() {
        let paths =
            payload_paths(Some(PathBuf::from("cache/Pack")), Ok(vec![PathBuf::from("a.mkv"), PathBuf::from("b.mkv")]))
                .unwrap();
        assert_eq!(paths, vec![PathBuf::from("cache/Pack").join("a.mkv"), PathBuf::from("cache/Pack").join("b.mkv")]);
    }
}

/// Remove a file that may not exist. Any other failure is the caller's to act
/// on: used where a file left behind would be wrong (a recovery record
/// surviving the removal of its torrent).
fn remove_file_strict(path: &Path) -> anyhow::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("deleting {path:?}")),
    }
}

/// Path comparison for ownership proofs. Windows paths are case-insensitive,
/// so both sides are compared component by component, lowercased; that only
/// ever makes two paths MORE alike, which is the safe direction for a check
/// whose "they overlap" answer means "delete nothing".
fn path_key(path: &Path) -> Vec<String> {
    path.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect()
}

fn same_path(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b)
}

/// Write a set-aside torrent's record and prove it is there: written through
/// [`write_durably`], then opened again from disk and compared. Only after
/// this returns `Ok` may the torrent's entry leave `session.json`.
///
/// The record's replace is write-through (see [`write_durably`]), so it is on
/// disk before this returns, and `session.json` is rewritten only after that.
/// A power loss can therefore leave the entry in both indexes (the next start
/// resolves it) or still only in `session.json` (the next start sets it aside
/// again), not in neither, short of a disk that acknowledges a flush it did
/// not perform. Were that ever to happen, the torrent would be missing from
/// the Cache window with its data untouched on disk: nothing in this code
/// deletes data it has no index for.
fn write_record_verified(session_dir: &Path, record: &Unrestored) -> anyhow::Result<()> {
    let path = record_path(session_dir, &record.info_hash);
    let ih = &record.info_hash;
    write_durably(&path, &serde_json::to_vec(record)?).with_context(|| format!("recording {ih} as set aside"))?;
    let read_back: Unrestored = serde_json::from_slice(
        &std::fs::read(&path).with_context(|| format!("reading the record of {ih} back from {path:?}"))?,
    )
    .with_context(|| format!("the record of {ih} at {path:?} does not read back"))?;
    if &read_back != record {
        anyhow::bail!("the record of {ih} at {path:?} reads back different from what was written");
    }
    Ok(())
}

/// Remove a file that may not exist; anything else going wrong is logged.
/// Only for files whose survival is harmless.
fn remove_file_logged(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::error!("restore-guard: removing {path:?} failed: {e}"),
    }
}

/// Every readable record under `session/unrestored/`. A record that cannot be
/// read or parsed is left exactly as it is and reported: it is somebody's
/// only pointer to their data, and this code never rewrites what it could not
/// read.
fn read_records(session_dir: &Path) -> Vec<Unrestored> {
    let dir = session_dir.join(UNRESTORED_DIR);
    let listing = match std::fs::read_dir(&dir) {
        Ok(listing) => listing,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            tracing::error!("restore-guard: cannot list {dir:?}: {e}; the torrents recorded there are not retried this run");
            return Vec::new();
        }
    };
    let mut records = Vec::new();
    for entry in listing.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let parsed = std::fs::read(&path)
            .with_context(|| format!("reading {path:?}"))
            .and_then(|bytes| {
                serde_json::from_slice::<Unrestored>(&bytes).with_context(|| format!("parsing {path:?}"))
            });
        match parsed {
            Ok(record) if path.file_stem().and_then(|s| s.to_str()) == Some(record.info_hash.as_str()) => {
                records.push(record)
            }
            Ok(record) => tracing::error!(
                "restore-guard: {path:?} names {} and is left untouched", record.info_hash
            ),
            Err(e) => tracing::error!("restore-guard: {e:#}; the record is left untouched and not retried this run"),
        }
    }
    records
}

/// What the startup guard found and did.
struct Prepared {
    /// Every torrent set aside, old and new.
    set_aside: Vec<Unrestored>,
}

/// Startup guard, run BEFORE the librqbit session is built. For every entry of
/// `session.json`: back up its metadata if we hold no copy yet, heal an
/// unusable `<hash>.torrent` from our copy, and set aside (record, then remove
/// from `session.json`) the ones that have neither. Then drop records made
/// redundant by an entry that is in the session with usable metadata.
///
/// `Err` only when an entry had to be set aside and its record could not be
/// made durable: the engine then refuses to start (loudly, and the embedder
/// retries) rather than either wait forever on that entry or drop it from the
/// only index that knows where its data is.
fn prepare_session(session_dir: &Path) -> anyhow::Result<Prepared> {
    let db_path = session_dir.join("session.json");
    let raw = match std::fs::read(&db_path) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            tracing::warn!("restore-guard: cannot read {db_path:?}: {e}; skipping guard");
            None
        }
    };
    let mut db: Option<serde_json::Value> = raw.and_then(|raw| match serde_json::from_slice(&raw) {
        Ok(db) => Some(db),
        Err(e) => {
            tracing::warn!("restore-guard: {db_path:?} unparseable ({e}); leaving it to librqbit");
            None
        }
    });

    let mut in_session: HashSet<String> = HashSet::new();
    if let Some(torrents) = db.as_mut().and_then(|db| db.get_mut("torrents")).and_then(|t| t.as_object_mut()) {
        let mut remove_ids: Vec<String> = Vec::new();
        for (id, entry) in torrents.iter() {
            let Ok(mut parsed) = serde_json::from_value::<Unrestored>(entry.clone()) else {
                tracing::warn!("restore-guard: skipping unreadable entry {id} in {db_path:?}");
                continue;
            };
            let ih = parsed.info_hash.clone();
            if !is_persisted_info_hash(&ih) {
                tracing::warn!("restore-guard: skipping malformed info_hash {ih:?} in {db_path:?}");
                continue;
            }
            let saved_path = saved_torrent_path(session_dir, &ih);
            let copy_path = metadata_copy_path(session_dir, &ih);
            let saved = usable_torrent_bytes(&saved_path, &ih);
            let copy = usable_torrent_bytes(&copy_path, &ih);
            match (saved, copy) {
                (Ok(_), Ok(_)) => {}
                (Ok(bytes), Err(_)) => {
                    if let Err(e) = write_durably(&copy_path, &bytes) {
                        tracing::error!("restore-guard: backing up the metadata of {ih} failed: {e:#}");
                    }
                }
                (Err(why), Ok(bytes)) => match write_durably(&saved_path, &bytes) {
                    Ok(()) => tracing::warn!(
                        "restore-guard: healed the saved metadata of {ih} from our copy ({why:#})"
                    ),
                    Err(e) => {
                        // Could not put it back: it must still not reach
                        // librqbit as a bare magnet. Set aside; the restore
                        // has the copy, so it needs no peer.
                        tracing::error!("restore-guard: healing {ih} from our copy failed ({e:#}); setting it aside");
                        parsed.reason = format!("its saved metadata could not be rewritten: {e:#}");
                        write_record_verified(session_dir, &parsed)?;
                        remove_ids.push(id.clone());
                        continue;
                    }
                },
                (Err(why), Err(_)) => {
                    tracing::error!(
                        "restore-guard: {ih} has no usable saved metadata ({why:#}) and no copy of \
                         ours; setting it aside so it cannot hold up the engine. Its files and \
                         progress on disk are kept and it is restored in the background."
                    );
                    parsed.reason = "Its saved details were lost. Waiting to get them again from other peers.".into();
                    // Written and READ BACK before the entry leaves
                    // session.json (below).
                    write_record_verified(session_dir, &parsed)?;
                    remove_ids.push(id.clone());
                    continue;
                }
            }
            in_session.insert(ih);
        }
        if !remove_ids.is_empty() {
            for id in &remove_ids {
                torrents.remove(id);
            }
            let body = serde_json::to_vec(db.as_ref().expect("db is Some here"))?;
            write_durably(&db_path, &body).with_context(|| {
                format!("rewriting {db_path:?} without the entries set aside (their records are written)")
            })?;
        }
    }

    // A record whose torrent is in the session with usable metadata is stale
    // (a restore that finished without clearing it, or a crash between the two
    // writes above that the heal has since resolved): drop it, never re-add.
    let mut set_aside = Vec::new();
    for record in read_records(session_dir) {
        if in_session.contains(&record.info_hash) {
            tracing::warn!("restore-guard: {} is in the session; dropping its stale record", record.info_hash);
            remove_file_logged(&record_path(session_dir, &record.info_hash));
        } else {
            set_aside.push(record);
        }
    }

    // Metadata copies are NOT cleaned up here. A copy is deleted in exactly
    // one place, the successful end of its torrent's removal; one left behind
    // by an add that was cancelled before librqbit registered it is a few KB
    // nothing reads, and deciding at start that a copy is unreferenced needs a
    // proof (every entry and record read correctly) this code cannot give.
    Ok(Prepared { set_aside })
}

impl Engine {
    /// Bootstrap the session rooted at `cache_dir`. librqbit lays out per-torrent
    /// subfolders beneath it.
    ///
    /// All torrent storage goes through [`ConfinedStorageFactory`]: every file is
    /// confined under `cache_dir` (path-traversal guard) and created
    /// non-executable. There is no per-torrent size cap - a streaming server
    /// plays a window of a torrent regardless of its total size.
    ///
    /// This engine is reachable from this machine only and reaches nothing
    /// off it ([`EngineEnv::local_only`]): what tests and tools build. The app builds its engine with
    /// [`Engine::new_from_env`].
    pub async fn new(cache_dir: PathBuf) -> anyhow::Result<Self> {
        Self::new_with_env(cache_dir, EngineEnv::local_only()).await
    }

    /// The app's engine: [`Engine::new`] with the incoming-connection inputs
    /// read from the environment ([`EngineEnv::from_env`]): all interfaces
    /// and UPnP by default, a SOCKS proxy if one is set.
    pub async fn new_from_env(cache_dir: PathBuf) -> anyhow::Result<Self> {
        Self::new_with_env(cache_dir, EngineEnv::from_env()?).await
    }

    /// [`Engine::new`] with the environment's inputs given instead of read,
    /// so a test can run engines with different ones in one process.
    #[doc(hidden)]
    pub async fn new_with_env(cache_dir: PathBuf, env: EngineEnv) -> anyhow::Result<Self> {
        let cache_root = storage::absolutize(&cache_dir)?;

        // DIAGNOSIS AID, off unless RILLIO_HOLD_CONNECT_MS is a positive number:
        // every outgoing peer dial then sleeps that many milliseconds on the
        // thread that issues its connect(), which is what a kernel socket filter
        // holding the call does to it (AdGuard's socket driver, 2026-10-13: 20 s
        // per dead address). It lets a dev shell or the standalone server be
        // measured under held dials on a machine that has no such filter. See
        // tests/held_connect.rs for the automated form.
        if let Some(ms) = std::env::var("RILLIO_HOLD_CONNECT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|ms| *ms > 0)
        {
            tracing::warn!("RILLIO_HOLD_CONNECT_MS={ms}: every outgoing peer dial is held {ms} ms (diagnosis aid)");
            librqbit::rillio_test_hooks::hold_outgoing_connects(Duration::from_millis(ms));
        }

        // Incoming connections are NOT a session option any more: the
        // supervisor started below opens and closes them on the live session
        // (see `apply_incoming`). A SOCKS5 proxy only tunnels OUTBOUND, so a
        // listener would publish the real address past it; the proxy keeps
        // incoming off, decided in `incoming_wanted`.
        let plan = IncomingPlan {
            cfg: librqbit::IncomingConfig { bind: env.incoming_bind, ports: env.incoming_ports, upnp: env.upnp },
            proxy: env.socks_proxy.is_some(),
            env_override: env.listen_override,
        };
        let socks_proxy = env.socks_proxy;

        let opts = SessionOptions {
            // DHT on in the app: with trackers off it is the only peer source
            // for a magnet. Off for a local-only engine (EngineEnv::dht).
            disable_dht: !env.dht,
            // No DHT routing-table cache file. A streaming server does not need a
            // persisted peer cache, and the shared cache path otherwise serializes
            // multiple Session instances (e.g. concurrent tests) onto one file.
            disable_dht_persistence: true,
            // The DHT receives where incoming peers do: all interfaces in the
            // app, loopback for a local-only engine (tests never receive from
            // the network or raise a firewall prompt).
            dht_listen_ip: Some(env.incoming_bind),
            listen_port_range: None,
            enable_upnp_port_forwarding: false,
            socks_proxy_url: socks_proxy,
            // Batch disk writes (hold up to 32 MiB in memory before flushing) so
            // per-write fsync stalls don't cap throughput once a well-seeded title
            // starts saturating the pipe. The unit is MiB: librqbit sizes the
            // write queue as `mb * 1024 * 1024 / (CHUNK_SIZE + 300)` items
            // (vendor session.rs), so this was `32 * 1024 * 1024` (about 2.1e9
            // queue slots, no bound at all) until review round 1.
            defer_writes_up_to: Some(DEFER_WRITES_MIB),
            // Drop dead/slow peers faster so their connection slots recycle to live
            // ones instead of sitting idle on a stalled handshake.
            peer_opts: Some(librqbit::PeerConnectionOptions {
                connect_timeout: Some(Duration::from_secs(10)),
                read_write_timeout: Some(PEER_READ_WRITE_TIMEOUT),
                keep_alive_interval: Some(PEER_KEEP_ALIVE),
            }),
            // Optional rate caps (KiB/s via env, uncapped by default). A modest
            // UPLOAD cap is the useful one: on an asymmetric link, a saturated
            // upstream delays the TCP ACKs for your downloads, so capping upload
            // can raise DOWNLOAD throughput. Download cap is there for parity.
            // The download cap defaults to the ultra-fast profile's HARD limit
            // (~75 MiB/s, effectively uncapped for any home link), so a fresh
            // install downloads aggressively. A user switching torrent profiles
            // re-applies this live (see `apply_bt_profile`). The explicit env
            // knob still wins at startup for a hard operator override.
            ratelimits: librqbit::limits::LimitsConfig {
                upload_bps: rate_limit_from_env("RILLIO_UPLOAD_LIMIT_KBPS"),
                download_bps: rate_limit_from_env("RILLIO_DOWNLOAD_LIMIT_KBPS")
                    .or_else(|| download_bps_from(BtProfile::ULTRA_FAST.download_speed_hard_limit)),
            },
            // Persist torrent state + fast-resume so a restart RESUMES instantly
            // instead of re-hashing the whole file (~a minute for a 31 GiB title).
            // librqbit's persistence store type-checks for its native
            // FilesystemStorageFactory, so we use that (default_storage_factory
            // None) rather than a wrapper. Path confinement is instead asserted at
            // add time ([`Engine::assert_confined`]) and already enforced by
            // librqbit-core (parse-time ".." rejection). See storage.rs.
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(cache_dir.join("session")),
            }),
            fastresume: true,
            default_storage_factory: None,
            ..Default::default()
        };
        let session_dir = cache_dir.join("session");
        // Before ANYTHING below reads or rewrites the cache's index: the guards
        // that follow already rewrite `session.json` and delete fastresume
        // files, which must not happen under a running engine's feet.
        let cache_lock = lock_cache(&session_dir)?;
        // Entries librqbit could only restore as a bare magnet must be out of
        // its sight BEFORE the session is built: it awaits every restore, and
        // a magnet nobody serves never finishes.
        let prepared = prepare_session(&session_dir)?;
        // Stale fastresume must be invalidated BEFORE the session is built:
        // librqbit trusts the persisted bitfields at restore time, and a
        // "have all" bitfield over missing files silently becomes zero-filled
        // preallocations served as a 100%-complete stream. AFTER the guard
        // above, not before: this check needs each torrent's file list, which
        // it reads from `<hash>.torrent`, and for a torrent whose file was
        // empty until the guard healed it a moment ago it could verify nothing
        // (it keeps a fastresume it cannot verify).
        invalidate_stale_fastresume(&session_dir);
        let session = Session::new_with_opts(cache_dir, opts).await?;
        let mut engine = Self::from_session(session, cache_root);
        engine.tracker_reach = env.tracker_reach;
        engine.default_trackers = Arc::new(env.default_trackers);
        engine.holes = Arc::new(crate::holes::HoleHub::new(&env.search_trackers));
        engine.cache_lock = Arc::new(Mutex::new(Some(cache_lock)));
        {
            // The lock belongs to the running session, not to the last clone of
            // this handle (the sweepers keep clones for good): a stopped
            // session no longer touches the cache, so another engine may open
            // it (a restart inside one process, as the tests do).
            let held = engine.cache_lock.clone();
            let stop = engine.session.cancellation_token().clone();
            tokio::spawn(async move {
                stop.cancelled().await;
                held.lock().unwrap_or_else(|e| e.into_inner()).take();
            });
        }
        engine.incoming = Arc::new(IncomingCtl::with_plan(Some(plan)));
        {
            let supervisor = engine.clone();
            let stop = engine.session.cancellation_token().clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = stop.cancelled() => {}
                    _ = supervisor.supervise_incoming() => {}
                }
            });
        }
        engine.set_aside_at_start =
            Arc::new(prepared.set_aside.iter().map(|entry| entry.info_hash.clone()).collect());
        engine.unrestored = Arc::new(Mutex::new(
            prepared.set_aside.into_iter().map(|entry| (entry.info_hash.clone(), entry)).collect(),
        ));
        if !engine.set_aside_at_start.is_empty() {
            let restorer = engine.clone();
            let stop = engine.session.cancellation_token().clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = stop.cancelled() => {}
                    _ = restorer.restore_set_aside_in_background() => {}
                }
            });
        }
        engine.remove_leftover_probes().await;
        Ok(engine)
    }

    /// Probe torrents a previous run left behind (it ended mid-probe): out
    /// through the ordinary removal, so they never surface as a download.
    ///
    /// Fail safe: a leftover with ANY sign of being the user's is never
    /// removed. It is adopted instead (kept hidden and marked if even that
    /// fails, and tried again at the next start). See
    /// [`Engine::signs_of_the_user`].
    async fn remove_leftover_probes(&self) {
        let leftover: Vec<String> = self.probes.lock().map(|p| p.keys().cloned().collect()).unwrap_or_default();
        for ih in leftover {
            let _gate = self.gate.lock().await;
            let signs = self.signs_of_the_user(&ih);
            if !signs.is_empty() {
                tracing::warn!("probes: {ih} is marked as a leftover probe but {}; kept as the user's, not removed", signs.join(", "));
                if let Err(e) = self.adopt_gated(&ih).await {
                    tracing::error!("probes: {ih} stays hidden (not removed): {e:#}");
                }
                continue;
            }
            // Held by nobody (nothing runs yet), so the ordinary release step.
            match self.remove_probe_gated(&ih).await {
                Ok(found) => tracing::info!("probes: removed {ih}, left by an interrupted colour probe (in the engine: {found})"),
                // Kept marked, so the next start tries again; still hidden.
                Err(e) => tracing::error!("probes: a leftover probe torrent could not be removed: {e:#}"),
            }
        }
    }

    /// Why a torrent marked as a probe may be the user's after all, empty
    /// when nothing says so. A probe never gets any of these: an added date
    /// (stamped only for the user's torrents and on adoption), a watched
    /// mark, a pin or cache meta (set from the Cache page and the player),
    /// or files anywhere but its own `<cache root>/probes/<infohash>/`.
    fn signs_of_the_user(&self, info_hash: &str) -> Vec<String> {
        let mut signs = Vec::new();
        if self.added_at(info_hash).is_some() {
            signs.push("it has an added date".to_owned());
        }
        if self.is_watched(info_hash) {
            signs.push("it is marked watched".to_owned());
        }
        if self.is_pinned(info_hash) {
            signs.push("it is pinned".to_owned());
        }
        if self.meta(info_hash).is_some() {
            signs.push("it has cache meta".to_owned());
        }
        if let Some(folder) = self.output_folder(info_hash) {
            let own = self.cache_root.join(PROBES_DIR).join(info_hash);
            let inside = storage::absolutize(&folder).is_ok_and(|folder| folder.starts_with(&own));
            if !inside {
                signs.push(format!("its files are in {folder:?}, not in its probe folder"));
            }
        }
        signs
    }

    /// The torrents currently set aside (see the unrestorable-entry guard),
    /// for the cache list.
    pub(crate) fn unrestored(&self) -> Vec<Unrestored> {
        self.unrestored.lock().map(|m| m.values().cloned().collect()).unwrap_or_default()
    }

    /// The cache root every download lives under (absolute).
    pub fn cache_root(&self) -> &Path {
        self.cache_root.as_path()
    }

    pub(crate) fn is_cache_root(&self, folder: &Path) -> bool {
        storage::absolutize(folder).is_ok_and(|folder| same_path(&folder, &self.cache_root))
    }

    fn is_set_aside(&self, info_hash: &str) -> bool {
        self.unrestored.lock().map(|m| m.contains_key(info_hash)).unwrap_or(false)
    }

    /// Where a managed torrent's files live (the folder librqbit was given
    /// for it), when known.
    ///
    /// DERIVED from librqbit's own handle for the torrent, never remembered
    /// here: the folder exists exactly as long as the torrent is in the
    /// session, and no cancelled or failed step of ours can leave it missing
    /// or stale. librqbit keeps the field private to its crate and exposes it
    /// through its `api` listing, which reads it straight off each handle.
    pub fn output_folder(&self, info_hash: &str) -> Option<PathBuf> {
        self.output_folders().remove(info_hash)
    }

    /// [`Engine::output_folder`] for every torrent in the session at once.
    pub fn output_folders(&self) -> HashMap<String, PathBuf> {
        librqbit::api::Api::new(self.session.clone(), None)
            .api_torrent_list()
            .torrents
            .into_iter()
            .map(|torrent| (torrent.info_hash, PathBuf::from(torrent.output_folder)))
            .collect()
    }

    /// A persisted output folder is only honoured inside the cache root: the
    /// record it comes from is a file on disk, and a folder outside the root
    /// would let it aim writes (or a removal) anywhere.
    fn confined_folder(&self, folder: &Path) -> anyhow::Result<PathBuf> {
        let absolute = storage::absolutize(folder)?;
        if !absolute.starts_with(self.cache_root.as_path()) {
            anyhow::bail!("{absolute:?} is outside the cache root {:?}", self.cache_root);
        }
        Ok(absolute)
    }

    /// Keep trying the set-aside torrents, off the startup path: once now, then
    /// every [`RESTORE_RETRY_EVERY`] for the ones still waiting.
    async fn restore_set_aside_in_background(&self) {
        loop {
            for ih in self.unrestored().into_iter().map(|record| record.info_hash) {
                // The user may have removed it, or asked for it themselves.
                if self.is_set_aside(&ih) {
                    let _ = self.restore_one(&ih).await;
                }
            }
            if self.unrestored().is_empty() {
                return;
            }
            tokio::time::sleep(RESTORE_RETRY_EVERY).await;
        }
    }

    /// Put one set-aside torrent back, exactly where it was: same folder, same
    /// selection, same paused state. Its files and fastresume bitfield were
    /// never touched, so it resumes instead of downloading again.
    ///
    /// The metadata comes from whatever we hold (the saved `.torrent` if it is
    /// usable again, our own copy), and only otherwise from the swarm: a magnet
    /// with its persisted trackers plus the defaults, bounded by
    /// [`Engine::resolve_timeout`]. That wait happens OUTSIDE the restore gate;
    /// the add itself and the clearing of the record happen inside it, so a
    /// removal (which takes the same gate and drops the record first) can never
    /// be undone by a restore that was already under way.
    ///
    /// A failure is recorded as the torrent's reason (for the Cache window) and
    /// returned. Two attempts may overlap (the background retry waiting on the
    /// swarm, and a "fetch again" that now finds the metadata on disk): the
    /// gate lets one add it, and the other finds it done.
    pub(crate) async fn restore_one(&self, info_hash: &str) -> anyhow::Result<()> {
        let record = self
            .unrestored
            .lock()
            .ok()
            .and_then(|m| m.get(info_hash).cloned())
            .with_context(|| format!("{info_hash} is not waiting to be restored"))?;
        let result = self.restore_record(&record).await;
        match &result {
            Ok(()) => tracing::warn!("restore-guard: {info_hash} is restored"),
            Err(e) => {
                tracing::error!(
                    "restore-guard: {info_hash} could not be restored ({e:#}); its files stay on \
                     disk and it is tried again later"
                );
                // Still set aside (not removed meanwhile): say why. In memory
                // only: the record FILE is written once, when the torrent is
                // set aside, and never rewritten, so no late write can bring
                // back a record a removal has just deleted.
                if let Ok(mut m) = self.unrestored.lock() {
                    if let Some(known) = m.get_mut(info_hash) {
                        known.reason = format!("{e:#}");
                    }
                }
            }
        }
        result
    }

    async fn restore_record(&self, record: &Unrestored) -> anyhow::Result<()> {
        let ih = record.info_hash.as_str();
        let held = usable_torrent_bytes(&saved_torrent_path(&self.session_dir, ih), ih)
            .or_else(|_| usable_torrent_bytes(&metadata_copy_path(&self.session_dir, ih), ih));
        let bytes = match held {
            Ok(bytes) => bytes,
            Err(_) => {
                // A record written by an older build may hold trackers that
                // were never vetted.
                let own = self.vetted_trackers(&record.trackers).await;
                let magnet = magnet_with_trackers(ih, &own, &self.default_trackers);
                self.resolve_metadata(AddTorrent::from_url(magnet)).await?.torrent_bytes.to_vec()
            }
        };
        let handle = self.register_from_record(record, bytes.into(), Vec::new()).await?;
        // A probe a crash left set aside is gone again (see
        // `settle_restored_probe_gated`): nothing to pause.
        if !self.get(ih).is_some_and(|live| Arc::ptr_eq(&live, &handle)) {
            return Ok(());
        }
        if record.is_paused {
            // librqbit refuses to pause a torrent that is still checking.
            let _ = tokio::time::timeout(METADATA_TIMEOUT, handle.wait_until_initialized()).await;
            self.pause(&handle).await?;
        }
        Ok(())
    }

    /// The ONE way a set-aside torrent enters the session, whoever asks (the
    /// background restore, "fetch again", or an ordinary play of that hash):
    /// under the gate, into the folder and with the selection its record
    /// holds. The record FILE is deliberately left in place: librqbit writes
    /// `session.json` without syncing it, so when this add returns the session
    /// entry is not yet durable, and until it is, the record is the durable
    /// index of the data. The next start finds the entry in `session.json` and
    /// drops the record then (see [`prepare_session`]); a removal deletes it.
    async fn register_from_record(
        &self,
        record: &Unrestored,
        torrent_bytes: bytes::Bytes,
        initial_peers: Vec<std::net::SocketAddr>,
    ) -> anyhow::Result<Handle> {
        // A task that owns the gate, like every registration and removal: the
        // request that asked for the restore can be dropped without ending it
        // between librqbit's add and the clearing of the waiting entry.
        let engine = self.clone();
        let record = record.clone();
        tokio::spawn(async move {
            let _gate = engine.gate.clone().lock_owned().await;
            let handle = engine.restore_gated(&record, torrent_bytes, initial_peers).await?;
            engine.settle_restored_probe_gated(&record.info_hash, &handle).await;
            Ok(handle)
        })
        .await
        .context("the restore task ended abnormally")?
    }

    /// A probe torrent a crash left set aside comes back through the restore
    /// as it was: whole-file selection, unpaused, marked (so hidden from the
    /// Cache) and held by nobody, so no release would ever come. Settled in
    /// the restore's own gated step, by the rule the start applies to
    /// leftovers ([`Engine::remove_leftover_probes`]): no sign of the user,
    /// removed with its bytes; any sign, the user's. A probe a claim of this
    /// run holds is left to that claim's release. Whatever cannot be settled
    /// is paused (taking nothing more from the swarm) and stays marked, so
    /// the next start tries again.
    async fn settle_restored_probe_gated(&self, info_hash: &str, handle: &Handle) {
        let held = match self.probes.lock() {
            Ok(probes) => probes.get(info_hash).map(ProbeOwners::held),
            Err(_) => {
                tracing::error!("probes: {info_hash} restored, but the probe lock is poisoned; not settled");
                return;
            }
        };
        // Not a probe (the common case), or one a claim of this run holds.
        if held != Some(false) {
            return;
        }
        let signs = self.signs_of_the_user(info_hash);
        let settled = if signs.is_empty() {
            self.remove_probe_gated(info_hash).await.map(|found| {
                tracing::info!("probes: removed {info_hash}, a probe torrent a crash left set aside (restored: {found})");
            })
        } else {
            tracing::warn!("probes: {info_hash} came back from its restore marked as a probe but {}; kept as the user's", signs.join(", "));
            self.adopt_gated(info_hash).await
        };
        if let Err(e) = settled {
            tracing::error!("probes: {info_hash}, a probe torrent a crash left set aside, could not be settled: {e:#}");
            if self.get(info_hash).is_some_and(|live| Arc::ptr_eq(&live, handle)) && !handle.is_paused() {
                if let Err(e) = self.session.pause(handle).await {
                    tracing::error!("probes: {info_hash} could not be paused either; it downloads, hidden, until the next start: {e:#}");
                }
            }
        }
    }

    /// [`Engine::register_from_record`] for a caller that holds the gate.
    async fn restore_gated(
        &self,
        record: &Unrestored,
        torrent_bytes: bytes::Bytes,
        initial_peers: Vec<std::net::SocketAddr>,
    ) -> anyhow::Result<Handle> {
        let ih = record.info_hash.as_str();
        if !self.is_set_aside(ih) {
            // Another attempt restored it meanwhile, or it was removed.
            return self.get(ih).with_context(|| format!("{ih} was removed while it was being restored"));
        }
        let folder = self.confined_folder(&record.output_folder)?;
        // The bitfield it left behind is only as good as the data still under
        // it: ask the startup guard's question now, with the metadata the
        // restore has, before librqbit loads it.
        let persisted = PersistedTorrentEntry { info_hash: ih.to_owned(), output_folder: folder.clone() };
        match check_fastresume_stale_with(&self.session_dir, &persisted, &torrent_bytes) {
            Ok(Some(reason)) => {
                tracing::warn!("restore {ih}: its old fastresume is stale ({reason}); it will be re-checked from disk");
                remove_file_strict(&bitv_path(&self.session_dir, ih))
                    .with_context(|| format!("{ih}: its stale fastresume could not be cleared"))?;
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("restore {ih}: cannot verify its old fastresume: {e:#}; keeping it"),
        }
        let selection = match &record.only_files {
            Some(only) => only.clone(),
            // A legacy "every file" selection, kept as it was persisted.
            None => {
                let meta = torrent_from_bytes::<ByteBuf>(&torrent_bytes).context("parsing the metadata")?;
                let count = meta.info.iter_file_details().context("listing the torrent's files")?.count();
                (0..count).collect()
            }
        };
        let handle = self.register(ih, torrent_bytes, selection, folder, initial_peers).await?;
        if let Ok(mut m) = self.unrestored.lock() {
            m.remove(ih);
        }
        Ok(handle)
    }

    /// "Fetch again": try now to get what a torrent with an issue is missing
    /// (see `cache_api::Issue`), without ever taking anything out of an index.
    ///
    /// - Set aside (metadata lost): run its restore now.
    /// - In librqbit's error state: start it again, which re-initializes it
    ///   with a full check of what is on disk.
    /// - Anything else is refused. There is no "re-check" of a torrent that is
    ///   in the session: librqbit offers none, and building one out of "delete
    ///   the entry, add it back" would leave the data unindexed if anything
    ///   went wrong in between.
    pub async fn refetch(&self, info_hash: &str) -> anyhow::Result<()> {
        if self.is_set_aside(info_hash) {
            return self.restore_one(info_hash).await;
        }
        let handle = self.get(info_hash).with_context(|| format!("{info_hash} is not in the cache"))?;
        if matches!(handle.stats().state, librqbit::TorrentStatsState::Error) {
            let _gate = self.gate.lock().await;
            self.still_managed(&handle)?;
            return self.session.unpause(&handle).await.context("starting the torrent again failed");
        }
        anyhow::bail!("there is nothing to fetch again for this download")
    }

    /// The engine around an already-built session, reading the persisted
    /// sidecars (pins, watched marks, metadata, added dates) from `cache_root`.
    fn from_session(session: Arc<Session>, cache_root: PathBuf) -> Self {
        let pinned = read_pins(&cache_root);
        let watched = read_watched(&cache_root);
        let meta = read_meta(&cache_root);
        let added = read_added(&cache_root);
        // Read back with nobody holding them: a restart ended every read.
        let probes: HashMap<String, ProbeOwners> =
            read_probes(&cache_root).into_iter().map(|ih| (ih, ProbeOwners::default())).collect();
        let colour = crate::colour::ColourStore::open(&cache_root);
        let torrent_settings = read_torrent_settings(&cache_root);
        let cache_root_session = cache_root.join("session");
        Self {
            session,
            resolve_timeout: METADATA_TIMEOUT,
            cache_root: Arc::new(cache_root),
            last_access: Arc::new(Mutex::new(HashMap::new())),
            prefetched: Arc::new(Mutex::new(HashSet::new())),
            bt: Arc::new(Mutex::new(BtProfile::ULTRA_FAST)),
            torrent_settings: Arc::new(Mutex::new(torrent_settings)),
            pinned: Arc::new(Mutex::new(pinned)),
            watched: Arc::new(Mutex::new(watched)),
            meta: Arc::new(Mutex::new(meta)),
            added: Arc::new(Mutex::new(added)),
            selection: Arc::new(tokio::sync::Mutex::new(())),
            set_aside_at_start: Arc::new(Vec::new()),
            session_dir: Arc::new(cache_root_session),
            unrestored: Arc::new(Mutex::new(HashMap::new())),
            gate: Arc::new(tokio::sync::Mutex::new(())),
            cache_lock: Arc::new(Mutex::new(None)),
            probes: Arc::new(Mutex::new(probes)),
            colour: Arc::new(colour),
            #[cfg(test)]
            holds: Arc::new(Mutex::new(HashMap::new())),
            incoming: Arc::new(IncomingCtl::inert()),
            // Reaching nothing until told otherwise: an engine built straight
            // from a session (tests) has no default or search trackers and
            // takes loopback trackers only; `new_with_env` sets the env's.
            holes: Arc::new(crate::holes::HoleHub::new::<&str>(&[])),
            tracker_reach: crate::trackers::TrackerReach::LoopbackOnly,
            default_trackers: Arc::new(Vec::new()),
        }
    }

    /// Re-apply the incoming rule whenever woken (a poke, a file stream
    /// opening), and every [`INCOMING_RECHECK`] regardless.
    async fn supervise_incoming(&self) {
        let mut streams_opened = self.session.subscribe_streams_opened();
        loop {
            self.apply_incoming().await;
            tokio::select! {
                _ = self.incoming.poke.notified() => {}
                changed = streams_opened.changed() => {
                    if changed.is_err() {
                        return; // the session is gone
                    }
                }
                _ = tokio::time::sleep(INCOMING_RECHECK) => {}
            }
        }
    }

    /// Wake the supervisor: something that decides "wanted" or the user's
    /// choice changed.
    pub(crate) fn poke_incoming(&self) {
        self.incoming.poke.notify_one();
    }

    /// The torrents someone wants bytes of right now, the one owner of that
    /// quantity (incoming connections are open for exactly these):
    ///
    /// - an add in progress (a play or an explicit download; see
    ///   [`IncomingCtl::starting`]);
    /// - a live (not paused) torrent whose selected files are not complete and
    ///   that either has a file stream open on it (a player reading, a seek
    ///   preview: librqbit's own count of readers) or is pinned (an explicit
    ///   "download to cache", including the next-episode preload, in
    ///   progress).
    ///
    /// Not wanted either: a probe torrent only an AUTOMATIC probe holds
    /// ([`Engine::is_demand`]), whatever reads it.
    ///
    /// Not wanted: a finished torrent (it stays live for as long as it is
    /// cached), and an unfinished one nobody reads. librqbit restores every
    /// unpaused torrent at launch and it downloads its selection again in the
    /// background, so a half-downloaded title or a dead swarm would otherwise
    /// open the port at every launch before anything is played.
    pub fn wanted_now(&self) -> HashSet<Id20> {
        let mut wanted: HashSet<Id20> =
            self.incoming.starting.lock().unwrap_or_else(|e| e.into_inner()).keys().copied().collect();
        let pinned = self.pinned.lock().map(|p| p.clone()).unwrap_or_default();
        // Probe torrents no viewer holds (see `is_demand`), read before and
        // apart from librqbit's torrent list (no lock held under another).
        let automatic_only: HashSet<String> = self
            .probes
            .lock()
            .map(|p| p.iter().filter(|(_, owners)| owners.viewer.is_none()).map(|(ih, _)| ih.clone()).collect())
            .unwrap_or_default();
        let downloading_for_someone: Vec<Id20> = self.session.with_torrents(|it| {
            it.map(|(_, h)| h)
                .filter(|h| {
                    h.with_state(|s| matches!(s, librqbit::ManagedTorrentState::Live(_)))
                        && !h.stats().finished
                        && (h.open_streams() > 0 || pinned.contains(&Self::info_hash_hex(h)))
                        && !automatic_only.contains(&Self::info_hash_hex(h))
                })
                .map(|h| h.info_hash())
                .collect()
        });
        wanted.extend(downloading_for_someone);
        wanted
    }

    /// Whether this torrent's reads may count as someone wanting it (the
    /// incoming rule, [`Engine::wanted_now`]). Every torrent of the user's
    /// does. A probe torrent does only while the VIEWER holds it (the info
    /// window, a click, like Play). An automatic probe (the picker, with "Check
    /// HDR before playing" on) holds an open reader too, but joins a swarm
    /// nobody chose to play: it must never open the port, nor be let in
    /// through one.
    fn is_demand(&self, info_hash: &str) -> bool {
        self.probes
            .lock()
            .map(|p| p.get(info_hash).is_none_or(|owners| owners.viewer.is_some()))
            .unwrap_or(false)
    }

    /// Apply the one rule ([`incoming_wanted`]) to the session now. Logs a
    /// change of decision, and a bind failure, once each. Public for the
    /// tests, which use it as their gate instead of waiting on the supervisor.
    #[doc(hidden)]
    pub async fn apply_incoming(&self) {
        let Some(plan) = self.incoming.plan.clone() else { return };
        // Decide and apply as one step: two passes interleaved could apply an
        // older decision last (the supervisor's "idle" after an add's "wanted").
        let _applying = self.incoming.applying.lock().await;
        let listen_on = plan.env_override.unwrap_or_else(|| self.torrent_settings().listen_on());
        let wanted = self.wanted_now();
        let decision = incoming_wanted(listen_on, plan.proxy, !wanted.is_empty());
        let result = self.session.set_incoming(decision.is_ok().then(|| plan.cfg.clone()), wanted).await;
        let error = result.as_ref().err().map(|e| format!("{e:#}"));
        let mut last = self.incoming.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.decision != Some(decision) {
            match (decision, &result) {
                (Ok(()), Ok(Some(port))) => tracing::info!("incoming connections: open on port {port}"),
                (Ok(()), _) => {}
                (Err(why), _) => tracing::info!("incoming connections: closed ({why:?})"),
            }
        }
        if error != last.error {
            match &error {
                Some(e) => tracing::error!("incoming connections: no port could be opened: {e}"),
                None if last.error.is_some() => tracing::info!("incoming connections: a port opened after all"),
                None => {}
            }
        }
        *last = IncomingLast { decision: Some(decision), error };
    }

    /// Count an add of `info_hash` as starting (see [`IncomingCtl::starting`])
    /// and apply the rule before it registers, so its first announces carry
    /// the port.
    async fn incoming_starting(&self, info_hash: Id20) -> StartingGuard {
        *self.incoming.starting.lock().unwrap_or_else(|e| e.into_inner()).entry(info_hash).or_default() += 1;
        let guard = StartingGuard(self.incoming.clone(), info_hash);
        self.apply_incoming().await;
        guard
    }

    /// What incoming connections are doing right now, for the settings page.
    pub fn incoming_view(&self) -> types::IncomingView {
        let status = self.session.incoming_status();
        let last = self.incoming.last.lock().unwrap_or_else(|e| e.into_inner());
        let state = match (status.port, last.decision, &last.error) {
            (Some(_), _, _) => "open",
            (None, Some(Err(IncomingOff::Proxy)), _) => "proxy",
            (None, Some(Err(IncomingOff::Refused)), _) => "off",
            (None, Some(Err(IncomingOff::Idle)), _) => "waiting",
            (None, _, Some(_)) => "failed",
            // Not applied yet (the first pass runs at start), or an engine
            // that never opens anything.
            (None, _, None) => if self.incoming.plan.is_some() { "waiting" } else { "off" },
        };
        let (upnp, upnp_detail) = match status.upnp {
            librqbit::UpnpStatus::Off => ("off", None),
            librqbit::UpnpStatus::Searching => ("searching", None),
            librqbit::UpnpStatus::Mapped { gateway } => ("mapped", Some(gateway)),
            librqbit::UpnpStatus::NoRouter => ("no-router", None),
            librqbit::UpnpStatus::Refused { reason } => ("refused", Some(reason)),
        };
        types::IncomingView {
            state,
            port: status.port,
            upnp,
            upnp_detail,
            peers_connected: status.accepted,
            error: last.error.clone(),
        }
    }

    /// The torrent preferences as the engine holds them.
    pub fn torrent_settings(&self) -> types::TorrentSettings {
        *self.torrent_settings.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The one write path for the torrent preferences: merge `patch`, write
    /// the file (atomically), and only once it is on disk change the copy
    /// every reader uses, then apply incoming connections. A failed write
    /// changes nothing and is returned. Writes are serialized by the lock on
    /// the held copy, so two changes cannot lose each other.
    pub async fn update_torrent_settings(&self, patch: types::TorrentSettingsPatch) -> anyhow::Result<()> {
        {
            let mut held = self.torrent_settings.lock().unwrap_or_else(|e| e.into_inner());
            let mut next = *held;
            if let Some(choice) = patch.listen_enabled {
                next.listen_choice = Some(choice);
            }
            if let Some(streaming_mode) = patch.streaming_mode {
                next.streaming_mode = streaming_mode;
            }
            if let Some(probe_colour) = patch.probe_colour {
                next.probe_colour = probe_colour;
            }
            write_torrent_settings(&self.cache_root, &next).context("saving the torrent settings")?;
            *held = next;
        }
        self.apply_incoming().await;
        Ok(())
    }

    /// The settings page's view: the stored preferences and the truth.
    pub fn torrent_settings_view(&self) -> types::TorrentSettingsView {
        let settings = self.torrent_settings();
        types::TorrentSettingsView {
            listen_enabled: settings.listen_on(),
            listen_chosen: settings.listen_choice.is_some(),
            streaming_mode: settings.streaming_mode,
            probe_colour: settings.probe_colour,
            incoming: self.incoming_view(),
        }
    }

    /// Stop here if a test asked to (see [`Checkpoint`]): tell the test it is
    /// reached, then wait for its go.
    #[cfg(test)]
    async fn checkpoint(&self, at: Checkpoint) {
        let hold = self.holds.lock().unwrap().remove(&at);
        if let Some(Hold { reached, go }) = hold {
            let _ = reached.send(());
            let _ = go.await;
        }
    }

    #[cfg(not(test))]
    async fn checkpoint(&self, _at: Checkpoint) {}

    /// Arm `at`: the next operation to reach it stops there. Returns the
    /// "reached" signal and the "go" switch.
    #[cfg(test)]
    fn hold_at(&self, at: Checkpoint) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
        let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
        let (go_tx, go_rx) = tokio::sync::oneshot::channel();
        self.holds.lock().unwrap().insert(at, Hold { reached: reached_tx, go: go_rx });
        (reached_rx, go_tx)
    }

    /// The torrents this start kept out of the session because their saved
    /// metadata was unusable; they are being restored in the background. An
    /// embedder with a durable log should write these down.
    pub fn set_aside_at_start(&self) -> &[String] {
        &self.set_aside_at_start
    }

    /// When this torrent entered the cache, as unix epoch milliseconds.
    ///
    /// The stamp is written on add ([`Self::stamp_added_if_new`]); a torrent
    /// that predates the stamping (an existing cache) is backfilled ONCE from
    /// its files' on-disk times - the oldest creation time among them, which on
    /// Windows is the moment the download was first written - and the backfill
    /// is persisted so the date never drifts afterwards. No file times at all
    /// (metadata still resolving) leaves the map alone and reports "now"
    /// transiently, so a just-added magnet sorts newest instead of at 1970.
    pub fn added_at_stamped(&self, info_hash: &str, handle: &Handle) -> u64 {
        if let Ok(map) = self.added.lock() {
            if let Some(&at) = map.get(info_hash) {
                return at;
            }
        }
        let oldest_file_time: Option<u64> = Self::files(handle)
            .iter()
            .filter_map(|file| {
                let meta = std::fs::metadata(self.cache_root.join(&file.path)).ok()?;
                let time = meta.created().or_else(|_| meta.modified()).ok()?;
                let ms = time.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64;
                Some(ms)
            })
            .min();
        match oldest_file_time {
            Some(at) => {
                if let Ok(mut map) = self.added.lock() {
                    map.insert(info_hash.to_owned(), at);
                    write_added(&self.cache_root, &map);
                }
                at
            }
            None => now_epoch_ms(),
        }
    }

    /// The stored added time of a torrent, if it was ever stamped.
    pub fn added_at(&self, info_hash: &str) -> Option<u64> {
        self.added.lock().ok().and_then(|map| map.get(info_hash).copied())
    }

    /// Stamp a torrent's added time if it has none; persists immediately.
    pub fn stamp_added_if_new(&self, info_hash: &str) {
        if let Ok(mut map) = self.added.lock() {
            if !map.contains_key(info_hash) {
                map.insert(info_hash.to_owned(), now_epoch_ms());
                write_added(&self.cache_root, &map);
            }
        }
    }

    /// Drop a torrent's added stamp; persists immediately. Deletion cleanup:
    /// a re-add of the same infohash is a NEW cache entry and must date from
    /// its re-add, not the original download.
    fn clear_added(&self, info_hash: &str) {
        if let Ok(mut map) = self.added.lock() {
            if map.remove(info_hash).is_some() {
                write_added(&self.cache_root, &map);
            }
        }
    }

    /// The stored metadata for a torrent, if it has been identified.
    pub fn meta(&self, info_hash: &str) -> Option<CacheMeta> {
        self.meta.lock().ok().and_then(|m| m.get(info_hash).cloned())
    }

    /// Store (or clear) a torrent's metadata; persists immediately.
    pub fn set_meta(&self, info_hash: &str, meta: Option<CacheMeta>) {
        if let Ok(mut m) = self.meta.lock() {
            match meta {
                Some(value) => {
                    if m.get(info_hash) == Some(&value) {
                        return;
                    }
                    m.insert(info_hash.to_owned(), value);
                }
                None => {
                    if m.remove(info_hash).is_none() {
                        return;
                    }
                }
            }
            write_meta(&self.cache_root, &m);
        }
    }

    /// Whether the user pinned this torrent ("download to cache").
    pub fn is_pinned(&self, info_hash: &str) -> bool {
        self.pinned
            .lock()
            .map(|p| p.contains(info_hash))
            .unwrap_or(false)
    }

    /// Pin or unpin a torrent; persists immediately.
    pub fn set_pinned(&self, info_hash: &str, pinned: bool) {
        if let Ok(mut p) = self.pinned.lock() {
            let changed = if pinned {
                p.insert(info_hash.to_owned())
            } else {
                p.remove(info_hash)
            };
            if changed {
                write_pins(&self.cache_root, &p);
            }
        }
        // A pin is an explicit download: it decides "wanted".
        self.poke_incoming();
    }

    /// Whether the player marked this torrent watched (streaming mode).
    pub fn is_watched(&self, info_hash: &str) -> bool {
        self.watched
            .lock()
            .map(|w| w.contains_key(info_hash))
            .unwrap_or(false)
    }

    /// When the player marked this torrent watched, unix epoch MILLISECONDS
    /// (stored in seconds: the sweeper's grace clock), or None if it is not.
    pub fn watched_at(&self, info_hash: &str) -> Option<u64> {
        self.watched
            .lock()
            .ok()
            .and_then(|w| w.get(info_hash).copied())
            .map(|secs| secs.saturating_mul(1000))
    }

    /// Mark or unmark a torrent watched; persists immediately. Marking stamps
    /// the current unix time - the ephemeral sweeper's grace clock starts here.
    pub fn set_watched(&self, info_hash: &str, watched: bool) {
        if let Ok(mut w) = self.watched.lock() {
            let changed = if watched {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                w.insert(info_hash.to_owned(), now).is_none()
            } else {
                w.remove(info_hash).is_some()
            };
            if changed {
                write_watched(&self.cache_root, &w);
            }
        }
    }

    /// Streaming mode's ephemeral sweep: delete torrents the player marked
    /// watched, once the mark is at least `ttl` old - late enough that
    /// "rewatch that scene" and the previous-episode-while-the-next-plays cases
    /// survive. Never touches pinned ("kept") torrents, anything streamed or
    /// queried within `grace` (active playback), and does nothing at all while
    /// streaming mode is off (read from the held settings each sweep, so
    /// flipping the toggle applies live). Watched marks whose torrent is gone
    /// (deleted manually) are pruned so the map cannot grow stale entries.
    pub async fn sweep_watched(&self, ttl: Duration, grace: Duration) {
        if !self.torrent_settings().streaming_mode {
            return;
        }
        let watched = self.watched.lock().map(|w| w.clone()).unwrap_or_default();
        if watched.is_empty() {
            return;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let managed: HashSet<String> = self.all().iter().map(Self::info_hash_hex).collect();
        let last = self.last_access.lock().map(|m| m.clone()).unwrap_or_default();
        for (ih, marked_at) in watched {
            if !managed.contains(&ih) {
                // A set-aside torrent is not in the session but is still in
                // the cache: its mark waits with it.
                if !self.is_set_aside(&ih) {
                    self.set_watched(&ih, false);
                }
                continue;
            }
            if self.is_pinned(&ih) {
                continue;
            }
            if now.saturating_sub(marked_at) < ttl.as_secs() {
                continue;
            }
            if last.get(&ih).is_some_and(|t| t.elapsed() < grace) {
                continue;
            }
            match self.remove(&ih).await {
                Ok(true) => {
                    if let Ok(mut m) = self.last_access.lock() {
                        m.remove(&ih);
                    }
                    tracing::info!("streaming-mode: cleaned up watched stream {ih}");
                }
                Ok(false) => {}
                Err(e) => tracing::error!("streaming-mode: {e:#}"),
            }
        }
    }

    /// Pause a live torrent (the Cached page's per-row pause button).
    ///
    /// Idempotent: already-paused is success. Everything else is REPORTED, not
    /// swallowed - librqbit refuses to pause a torrent that is still hash-checking
    /// ("torrent is initializing, can't pause"), and this used to drop that into a
    /// warn! while `/cache/pause` still answered {"success": true}. A pause during
    /// the check therefore did nothing, said it worked, and the download carried
    /// on: the other half of the "pause sometimes doesn't work" report.
    pub async fn pause(&self, handle: &Handle) -> anyhow::Result<()> {
        let _gate = self.gate.lock().await;
        self.still_managed(handle)?;
        if handle.is_paused() {
            return Ok(());
        }
        let paused = self.session.pause(handle).await.context("pause failed");
        self.poke_incoming();
        paused
    }

    /// For the operations that make librqbit rewrite a torrent's session entry
    /// (pause, resume, a selection change): they run under the gate and only
    /// on a handle that is still THE torrent in the session. librqbit persists
    /// the entry of whatever handle it is given, so one of these landing just
    /// after a removal would write the removed torrent's entry back into
    /// `session.json`, with no metadata file behind it.
    fn still_managed(&self, handle: &Handle) -> anyhow::Result<()> {
        let ih = Self::info_hash_hex(handle);
        match self.get(&ih) {
            Some(current) if Arc::ptr_eq(&current, handle) => Ok(()),
            _ => anyhow::bail!("{ih} is no longer in the cache"),
        }
    }

    /// Resume a paused torrent (a disk-full write error pauses it; the user
    /// fixing the disk and retrying expects it to pick back up).
    /// Idempotent: not-paused is success. See [`Engine::pause`] for why failures
    /// propagate instead of becoming a warn!.
    pub async fn unpause(&self, handle: &Handle) -> anyhow::Result<()> {
        let _gate = self.gate.lock().await;
        self.still_managed(handle)?;
        if !handle.is_paused() {
            return Ok(());
        }
        let resumed = self.session.unpause(handle).await.context("unpause failed");
        self.poke_incoming();
        resumed
    }

    /// Make sure `file_idx` is downloading: the invariant every playback entry
    /// point (stream route, rillio:// byte plane, /cache/download) needs.
    ///
    /// - An explicit selection (`Some`) only ever GROWS here: the file joins
    ///   it, nothing the user or an earlier play selected is dropped. Already
    ///   selected is a no-op with no librqbit call, which matters because mpv
    ///   opens many connections per title and every one lands here.
    /// - `None` ("every file") is never produced by this code any more: every
    ///   add states its selection ([`Pick`]) and every update is explicit. It
    ///   only survives on torrents added before that fix (restored from
    ///   `session/session.json` with `only_files: null`), and there it was
    ///   never anyone's choice - `/cache/select` on such a torrent always
    ///   writes an explicit list. So the first play NARROWS it: to the played
    ///   file plus every file already COMPLETE on disk. Nothing downloaded is
    ///   discarded or hidden (deselecting never deletes bytes, and complete
    ///   files stay selected so the Cache page still counts them); partial
    ///   files of unplayed episodes stop growing, keeping what they have.
    ///
    /// Fails loud: librqbit refuses a selection change while the torrent is
    /// still hash-checking ("can't update initializing torrent"), and the
    /// caller must not serve a stream that silently keeps pulling the pack.
    pub async fn ensure_selected(&self, handle: &Handle, file_idx: usize) -> anyhow::Result<()> {
        // Lock-free fast path for the common case, every mpv connection to a
        // file already downloading. Safe without the lock: this function only
        // ever GROWS a selection, so "already in it" needs no write; a
        // concurrent deselect racing it is the same as that deselect landing
        // just after. Anything else re-checks under the lock below.
        if handle.only_files().is_some_and(|only| only.contains(&file_idx)) {
            return Ok(());
        }
        let ih = Self::info_hash_hex(handle);
        self.update_selection(handle, |current| {
            Ok(match current {
                Some(only) if only.contains(&file_idx) => None,
                Some(mut only) => {
                    only.push(file_idx);
                    only.sort_unstable();
                    tracing::info!("selection {ih}: adding file {file_idx} -> {only:?}");
                    Some(only)
                }
                None => {
                    let files = Self::files(handle);
                    let progress = handle.stats().file_progress;
                    let mut keep: Vec<usize> = files
                        .iter()
                        .enumerate()
                        .filter(|(i, f)| f.length > 0 && progress.get(*i) == Some(&f.length))
                        .map(|(i, _)| i)
                        .collect();
                    if !keep.contains(&file_idx) {
                        keep.push(file_idx);
                        keep.sort_unstable();
                    }
                    tracing::warn!(
                        "selection {ih}: legacy all-files selection ({} files) narrowed on play \
                         of file {file_idx} to {keep:?} (the played file + files already \
                         complete on disk); no bytes on disk are touched",
                        files.len()
                    );
                    Some(keep)
                }
            })
        })
        .await
        .with_context(|| format!("selecting file {file_idx} of {ih} failed"))
    }

    /// Add one file to the download selection or drop it (the Cache page's
    /// per-file toggles). Unlike [`Engine::ensure_selected`] this can also
    /// REMOVE a file, so it is the path for "stop downloading that extra".
    ///
    /// Dropping the last selected file is allowed: nothing selected is a real
    /// state, the one a browsed season pack is added in (see [`Pick::Decide`]),
    /// so the Cache page must be able to reach it too. The torrent stays
    /// cached, downloading nothing, and its file browser can pick files again.
    /// A legacy all-files selection (`None`) is read as every file, so a toggle
    /// on it writes an explicit list.
    pub async fn set_file_selected(
        &self,
        handle: &Handle,
        file_idx: usize,
        selected: bool,
    ) -> anyhow::Result<()> {
        let count = Self::files(handle).len();
        if file_idx >= count {
            anyhow::bail!("file index {file_idx} is out of range ({count} files)");
        }
        self.update_selection(handle, |current| {
            let mut next: Vec<usize> = match current {
                Some(only) => only.into_iter().filter(|&i| i < count).collect(),
                None => (0..count).collect(),
            };
            if selected {
                if next.contains(&file_idx) {
                    return Ok(None);
                }
                next.push(file_idx);
                next.sort_unstable();
            } else {
                if !next.contains(&file_idx) {
                    return Ok(None);
                }
                next.retain(|&i| i != file_idx);
            }
            Ok(Some(next))
        })
        .await
        .context("updating the file selection failed")
    }

    /// The one place a download selection changes. `change` gets the current
    /// selection (`None` = librqbit's "every file") and returns the new one,
    /// or `None` for "leave it as it is" (no librqbit call, no persistence
    /// write). The read and the write happen under [`Engine::selection`], so a
    /// concurrent change can never be overwritten by a list read before it.
    ///
    /// The lock is held across librqbit's `session.json` write too: its
    /// `Session::update_only_files` applies the selection and then awaits the
    /// persistence update in one call, and the write is not exposed on its own.
    /// That write already serializes session-wide inside librqbit, so holding
    /// ours across it adds no real contention, and the no-change case (the
    /// common one, see the fast path in [`Engine::ensure_selected`]) never
    /// reaches it.
    async fn update_selection(
        &self,
        handle: &Handle,
        change: impl FnOnce(Option<Vec<usize>>) -> anyhow::Result<Option<Vec<usize>>>,
    ) -> anyhow::Result<()> {
        let _serialized = self.selection.lock().await;
        let Some(next) = change(handle.only_files())? else {
            return Ok(());
        };
        // Only the write takes the gate (see `still_managed`); the common
        // "already selected" case above never reaches it.
        let _gate = self.gate.lock().await;
        self.still_managed(handle)?;
        self.session.update_only_files(handle, &next.into_iter().collect()).await
    }

    /// The current BitTorrent profile (for `GET /settings` and the stats echo).
    pub fn bt_profile(&self) -> BtProfile {
        self.bt.lock().map(|g| *g).unwrap_or(BtProfile::ULTRA_FAST)
    }

    /// Apply a BitTorrent profile from `POST /settings`. The download-speed HARD
    /// limit takes effect LIVE on the whole session (all torrents, via
    /// librqbit's `Session::ratelimits`). Every other field is stored for
    /// reporting only - librqbit 8.1.1 exposes no knob for them (see
    /// [`BtProfile`]), so we do NOT pretend otherwise.
    pub fn apply_bt_profile(&self, profile: BtProfile) {
        if let Ok(mut g) = self.bt.lock() {
            *g = profile;
        }
        self.session
            .ratelimits
            .set_download_bps(download_bps_from(profile.download_speed_hard_limit));
        tracing::info!(
            "bt-profile applied: download cap ~{} B/s live (max_connections={} reported \
             but librqbit caps live peers at 128; soft/min-peers/timeouts report-only)",
            profile.download_speed_hard_limit,
            profile.max_connections,
        );
    }

    /// Claim the tail prefetch for `(info_hash, file_id)`. Returns `true` only
    /// the FIRST time a pair is seen, so the caller spawns the Cues-warming task
    /// at most once per file. A poisoned lock yields `false` (skip - the
    /// prefetch is best-effort, never load-bearing).
    pub fn mark_prefetch(&self, info_hash: &str, file_id: usize) -> bool {
        mark_prefetch_in(&self.prefetched, info_hash, file_id)
    }

    /// Record that `info_hash` (lowercase hex) was just streamed/queried. Called
    /// from the stream, stats and create routes so the cache sweeper can tell an
    /// actively-used torrent from a stale one.
    pub fn touch(&self, info_hash: &str) {
        if let Ok(mut m) = self.last_access.lock() {
            m.insert(info_hash.to_owned(), Instant::now());
        }
    }

    /// Approximate on-disk cache weight: bytes downloaded (and thus written to the
    /// cache root) across all managed torrents.
    pub fn cache_bytes(&self) -> u64 {
        self.session
            .with_torrents(|it| it.map(|(_, h)| h.stats().progress_bytes).sum())
    }

    /// Enforce a `cap`-byte cache by evicting least-recently-used torrents (which
    /// deletes their cached files) until under the cap. A torrent touched within
    /// `grace` is never evicted, so the currently-playing title is safe. Loud: logs
    /// every eviction and warns if it cannot reach the cap (only active torrents
    /// remain). Adds are never refused by size - the bound is applied here.
    pub async fn enforce_cache_cap(&self, cap: u64, grace: Duration) {
        let mut used = self.cache_bytes();
        if used <= cap {
            return;
        }

        let now = Instant::now();
        let last = self.last_access.lock().map(|m| m.clone()).unwrap_or_default();
        // (infohash, bytes, idle-duration). Unknown touch => most idle (evict first).
        let mut candidates: Vec<(String, u64, Duration)> = self
            .all()
            .iter()
            .map(|h| {
                let ih = Self::info_hash_hex(h);
                let bytes = h.stats().progress_bytes;
                let idle = last.get(&ih).map(|t| now.duration_since(*t)).unwrap_or(Duration::MAX);
                (ih, bytes, idle)
            })
            // Protect anything touched within the grace window (active playback)
            // and anything the user pinned ("download to cache" keeps).
            .filter(|(ih, _, idle)| *idle >= grace && !self.is_pinned(ih))
            .collect();
        // Most idle first.
        candidates.sort_by(|a, b| b.2.cmp(&a.2));

        tracing::warn!("cache-cap: usage ~{used} over cap {cap}; evicting idle torrents");
        for (ih, bytes, _) in candidates {
            if used <= cap {
                break;
            }
            let removed = match self.remove(&ih).await {
                Ok(removed) => removed,
                Err(e) => {
                    tracing::error!("cache-cap: {e:#}");
                    false
                }
            };
            if removed {
                if let Ok(mut m) = self.last_access.lock() {
                    m.remove(&ih);
                }
                used = used.saturating_sub(bytes);
                tracing::warn!("cache-cap: evicted {ih} (~{bytes} bytes), usage now ~{used}/{cap}");
            }
        }
        if used > cap {
            tracing::warn!(
                "cache-cap: still ~{used} bytes over {cap} after evicting idle torrents \
                 (active torrents are protected)"
            );
        }
    }

    /// Refuse a torrent whose files would resolve outside the cache root. A
    /// belt-and-suspenders assertion over librqbit-core's own parse-time
    /// rejection. If metadata has not resolved we cannot enumerate the files, so
    /// we fail loud (deny) rather than let the check pass vacuously on an empty
    /// list; callers only run this once metadata is expected to be present.
    fn assert_confined(&self, handle: &Handle) -> anyhow::Result<()> {
        let files: Vec<PathBuf> = handle
            .with_metadata(|m| m.file_infos.iter().map(|fi| fi.relative_filename.clone()).collect())
            .context("assert_confined: torrent metadata not resolved, cannot verify confinement")?;
        storage::assert_confined(&self.cache_root, files.iter().map(PathBuf::as_path))
    }

    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }

    /// Add a raw `.torrent` blob (`POST /create`), downloading only `pick`.
    /// Metadata is immediate. Re-adding a managed torrent returns it untouched.
    pub async fn add_blob(&self, bytes: Vec<u8>, pick: Pick<'_>) -> anyhow::Result<Handle> {
        let bytes = match self.tracker_reach {
            crate::trackers::TrackerReach::LoopbackOnly => self.loopback_only_blob(&bytes).await?,
            // The app's blobs keep their own list (an open item of review
            // round 3: they are not vetted like a magnet's trackers yet).
            crate::trackers::TrackerReach::Public => bytes,
        };
        // A user's add: a probe torrent it finds becomes theirs, inside the
        // registration step (see `add_source`).
        self.add_source(AddTorrent::from_bytes(bytes), pick, Owner::User).await
    }

    /// A local-only engine's copy of a `.torrent` blob: the same info dict
    /// (so the same infohash), and of its own trackers only those
    /// [`Engine::vetted_trackers`] keeps (and the engine's defaults it
    /// names), as `announce` and a one-tier-each `announce-list`. Everything
    /// else outside the info dict is left out, web seeds and DHT nodes
    /// included: nothing in a blob reaches off this machine (review round 3,
    /// F7; [`EngineEnv::local_only`]).
    async fn loopback_only_blob(&self, bytes: &[u8]) -> anyhow::Result<Vec<u8>> {
        let parsed = librqbit_core::torrent_metainfo::torrent_from_bytes_ext::<ByteBuf>(bytes)
            .context("parsing the torrent's metadata")?;
        let own: Vec<String> =
            parsed.meta.iter_announce().map(|t| String::from_utf8_lossy(t.as_ref()).into_owned()).collect();
        let vetted = self.vetted_trackers(&own).await;
        let mut kept: Vec<&String> = Vec::new();
        for t in &own {
            if (vetted.contains(t) || self.default_trackers.iter().any(|d| d == t)) && !kept.contains(&t) {
                kept.push(t);
            }
        }
        let refused: Vec<&String> = own.iter().filter(|t| !kept.contains(t)).collect();
        if !refused.is_empty() {
            tracing::info!("local-only engine: a .torrent's trackers {refused:?} are not announced to");
        }
        let mut out = b"d".to_vec();
        if let Some(first) = kept.first() {
            out.extend_from_slice(format!("8:announce{}:{first}13:announce-listl", first.len()).as_bytes());
            for t in &kept {
                out.extend_from_slice(format!("l{}:{t}e", t.len()).as_bytes());
            }
            out.push(b'e');
        }
        out.extend_from_slice(b"4:info");
        out.extend_from_slice(parsed.info_bytes.as_ref());
        out.push(b'e');
        let rebuilt = torrent_from_bytes::<ByteBuf>(&out).context("bug: the rebuilt .torrent does not parse")?;
        anyhow::ensure!(
            rebuilt.info_hash == parsed.meta.info_hash,
            "bug: the rebuilt .torrent changed the infohash ({} to {})",
            parsed.meta.info_hash.as_string(),
            rebuilt.info_hash.as_string()
        );
        Ok(out)
    }

    /// The one place a torrent enters the session. The selection is set AT ADD
    /// TIME, so no byte of an unwanted file is ever requested and no unwanted
    /// file is ever preallocated (librqbit's initial check sizes only the
    /// selected files).
    ///
    /// Every add is two steps. First the metadata is resolved on its own
    /// ([`Engine::resolve_metadata`], librqbit's `list_only`: the metadata
    /// comes back as a complete `.torrent` carrying the magnet's trackers and
    /// nothing is created), bounded by [`Engine::resolve_timeout`]. Then those
    /// `.torrent` bytes are added with the selection set, handing the peers
    /// met during resolution back as `initial_peers` so the real add does not
    /// start its swarm cold. [`Pick::Decide`] needs the file list in between;
    /// [`Pick::Files`] goes the same way so that the one step that waits on the
    /// swarm is always the bounded one that creates nothing. (A single-step
    /// magnet add resolves INSIDE `add_torrent`, and abandoning it at a
    /// deadline could land between librqbit registering the torrent and
    /// starting it, leaving a torrent that exists and never runs.)
    ///
    /// Rejected alternatives: add-then-narrow and add-paused-then-select both
    /// create the torrent with every file selected first, and librqbit's
    /// initial check then preallocates every selected file on disk (a paused
    /// add still initializes), so a 100 GB pack reserves 100 GB before the
    /// selection lands; add-then-narrow additionally races the swarm for the
    /// unwanted pieces.
    ///
    /// A new torrent goes into librqbit's default folder (the cache root, plus
    /// a folder named after the torrent when it has several files). A hash
    /// that has a RECOVERY RECORD is not new, whatever asked for it: its data
    /// is already on disk somewhere the record names, so it is handed to
    /// [`Engine::register_from_record`] and the caller's `pick` is set aside
    /// (a playback caller then selects its file on the restored torrent, as it
    /// does for any torrent that already exists).
    ///
    /// `owner` decides the rest of the step. A USER add that finds a probe
    /// torrent (in the session, or registered by this very add after a probe
    /// claimed the hash) adopts it before the gate is let go, so no release
    /// can come between. A PROBE add registers only while its claim is still
    /// held (a release that came first leaves nothing to register), in the
    /// probe's own folder, and never over a path another torrent owns.
    async fn add_source(&self, add: AddTorrent<'_>, pick: Pick<'_>, owner: Owner) -> anyhow::Result<Handle> {
        let listed = self.resolve_metadata(add).await?;
        let info_hash = listed.info_hash.as_string();
        // Wanted from here until the torrent's initial check is over
        // (incoming connections, see `incoming_starting`). Not earlier: the
        // metadata resolution above announces no port whatever the state
        // (librqbit's list_only add never does). A probe's add counts only
        // when the viewer asked for it (see `is_demand`): an automatic probe
        // never opens the port.
        let starting = if owner == Owner::User || self.is_demand(&info_hash) {
            Some(self.incoming_starting(listed.info_hash).await)
        } else {
            None
        };
        // The new torrent's files, relative to its folder, for the shared-path
        // guard. Needed for a new registration only.
        let relative: anyhow::Result<Vec<PathBuf>> = listed
            .info
            .iter_file_details()
            .context("listing the torrent's files")
            .and_then(|files| files.map(|fd| fd.filename.to_pathbuf()).collect());
        // What a NEW torrent would download, worked out here because the
        // caller's `pick` borrows and cannot go into the task below. It is a
        // pure function of the file list; an error in it only matters, and is
        // only raised, if the torrent turns out to be new.
        let selection: anyhow::Result<Vec<usize>> = match pick {
            Pick::Files(files) => Ok(files),
            Pick::Decide(decide) => (|| {
                let mut offset = 0u64;
                let files: Vec<types::File> = listed
                    .info
                    .iter_file_details()
                    .context("listing the torrent's files")?
                    .map(|fd| {
                        let file = wire_file(&fd.filename.to_pathbuf()?, fd.len, offset);
                        offset += fd.len;
                        Ok(file)
                    })
                    .collect::<anyhow::Result<_>>()?;
                let selection = decide(&files)?;
                tracing::info!("add {info_hash}: selecting {selection:?} of {} files", files.len());
                Ok(selection)
            })(),
        };
        // The metadata was resolved OUTSIDE the gate (it can take minutes and
        // changes nothing). The rest is ONE transaction in a task that owns
        // the gate, like a removal: the decision (in the session, has a
        // recovery record, or new) and the registration it leads to. Taken
        // apart, a play racing the background restore could register the
        // torrent a second way; left on the caller's future, a request dropped
        // inside librqbit's add would end the transaction half-way.
        let engine = self.clone();
        let handle = tokio::spawn(async move {
            let _gate = engine.gate.clone().lock_owned().await;
            // A concurrent add of the same torrent may have landed while we
            // resolved: its selection stands, and re-adding would only come
            // back as AlreadyManaged anyway. A probe reads it where it is.
            if let Some(handle) = engine.get(&info_hash) {
                if owner == Owner::User {
                    engine.adopt_gated(&info_hash).await?;
                }
                return Ok(handle);
            }
            let record = engine.unrestored.lock().ok().and_then(|m| m.get(&info_hash).cloned());
            if let Some(record) = record {
                if owner == Owner::Probe {
                    anyhow::bail!("{info_hash} is set aside; a probe does not restore it");
                }
                tracing::warn!("add {info_hash}: it is set aside; restoring it from its record instead of adding it anew");
                let handle = engine.restore_gated(&record, listed.torrent_bytes, listed.seen_peers).await?;
                // A probe left set aside by a crash, restored by the user's
                // add: theirs now, like any other user add of a probe.
                engine.adopt_gated(&info_hash).await?;
                return Ok(handle);
            }
            let relative = relative?;
            match owner {
                Owner::Probe => {
                    let held = engine.probes.lock().map(|p| p.get(&info_hash).is_some_and(ProbeOwners::held)).unwrap_or(false);
                    if !held {
                        anyhow::bail!("{info_hash}: the probe was released before its metadata arrived; nothing was added");
                    }
                    let folder = engine.probe_folder(&info_hash, &listed.output_folder)?;
                    engine.refuse_shared_paths(&info_hash, &folder, &relative, false)?;
                    engine.register(&info_hash, listed.torrent_bytes, selection?, folder, listed.seen_peers).await
                }
                Owner::User => {
                    engine.refuse_shared_paths(&info_hash, &listed.output_folder, &relative, true)?;
                    let handle = engine
                        .register(&info_hash, listed.torrent_bytes, selection?, listed.output_folder, listed.seen_peers)
                        .await?;
                    // A probe may have claimed this hash while we resolved;
                    // the torrent is the user's. If that cannot be saved the
                    // add fails, and what THIS add registered goes again:
                    // left, it would download hidden (still marked) with
                    // nobody holding it, after the play was told it failed.
                    if let Err(adopt) = engine.adopt_gated(&info_hash).await {
                        if let Err(e) = engine.remove_gated(&info_hash).await {
                            tracing::error!("add {info_hash}: the failed add's torrent could not be taken out again: {e:#}");
                        }
                        return Err(adopt);
                    }
                    Ok(handle)
                }
            }
        })
        .await
        .context("the registration task ended abnormally")??;
        // Still starting while librqbit checks the files (a checking torrent
        // has no reader yet), and after that until a reader takes over or
        // one recheck interval passes: the caller (the stream route, the
        // byte plane) opens its stream only once the torrent is live, and
        // without the hand-over the port closed and reopened in between,
        // re-announcing twice (seen in the incoming test's log, 2026-12-04).
        // An add nobody reads (a pinned download counts on its own) lets go
        // after the interval.
        let checked = handle.clone();
        let mut opened = self.session.subscribe_streams_opened();
        tokio::spawn(async move {
            let _ = tokio::time::timeout(METADATA_TIMEOUT, checked.wait_until_initialized()).await;
            let handed_over = async {
                while checked.open_streams() == 0 {
                    if opened.changed().await.is_err() {
                        return;
                    }
                }
            };
            let _ = tokio::time::timeout(INCOMING_RECHECK, handed_over).await;
            drop(starting);
        });
        Ok(handle)
    }

    /// Hand a torrent whose metadata is in hand to librqbit: `selection` is
    /// what downloads, `folder` is where its files live. Never waits on the
    /// swarm: it only registers, persists and starts the torrent.
    async fn register(
        &self,
        info_hash: &str,
        torrent_bytes: bytes::Bytes,
        selection: Vec<usize>,
        folder: PathBuf,
        initial_peers: Vec<std::net::SocketAddr>,
    ) -> anyhow::Result<Handle> {
        let info_hash = info_hash.to_owned();
        let mut opts = add_torrent_options(selection, &self.default_trackers);
        if !initial_peers.is_empty() {
            opts.initial_peers = Some(initial_peers);
        }
        opts.output_folder =
            Some(folder.to_str().context("the output folder is not valid unicode")?.to_owned());
        // Our own copy of the metadata, whole or not at all, written BEFORE
        // librqbit hears of the torrent (see the unrestorable-entry guard). Its
        // own `<hash>.torrent` is opened with truncate and written after an
        // await: an add cancelled in between (the request behind it went away)
        // leaves that file empty with the torrent already registered, and the
        // next selection change persists the entry. Measured: 1 in 400 adds
        // cancelled part-way. With the copy on disk first, any entry librqbit
        // can ever persist is one the next start can heal offline. Not fatal
        // if it fails: a start backfills copies from librqbit's files.
        if let Err(e) = write_durably(&metadata_copy_path(&self.session_dir, &info_hash), &torrent_bytes) {
            tracing::error!("add {info_hash}: keeping a copy of its metadata failed: {e:#}");
        }
        let resp = self
            .session
            .add_torrent(AddTorrent::TorrentFileBytes(torrent_bytes), Some(opts))
            .await?;
        let handle = match resp {
            librqbit::AddTorrentResponse::Added(_, handle) => {
                self.reject_if_unconfined(&handle).await?;
                handle
            }
            // librqbit already had it and applied none of these options. Where
            // it lives is read off its handle (see `output_folder`), so there
            // is nothing here to get wrong.
            librqbit::AddTorrentResponse::AlreadyManaged(_, handle) => handle,
            librqbit::AddTorrentResponse::ListOnly(_) => anyhow::bail!("add_torrent returned list-only"),
        };
        // A probe torrent is not in the cache yet: it is stamped when (if)
        // the user adopts it, so "has an added date" stays a sign of the
        // user's own torrent (see remove_leftover_probes).
        let info_hash = Self::info_hash_hex(&handle);
        if !self.is_probe(&info_hash) {
            self.stamp_added_if_new(&info_hash);
        }
        Ok(handle)
    }

    /// Resolve a source's metadata without creating a torrent (librqbit's
    /// `list_only`), bounded by [`Engine::resolve_timeout`].
    ///
    /// librqbit waits for a magnet's metadata with no deadline (its
    /// `resolve_magnet` polls the DHT/tracker peer stream until a peer
    /// delivers), so a magnet nobody can serve used to hang its request
    /// forever. Giving up here is clean by construction: a `list_only` add
    /// never registers anything in the session, and dropping it drops the
    /// DHT search (its peer stream aborts its task on drop), the tracker
    /// announces and the metadata connections (all owned by the future, none
    /// spawned). A `.torrent` blob carries its metadata and resolves at once.
    async fn resolve_metadata(
        &self,
        add: AddTorrent<'_>,
    ) -> anyhow::Result<librqbit::ListOnlyResponse> {
        let list_only = librqbit::AddTorrentOptions { list_only: true, ..Default::default() };
        let resolved =
            tokio::time::timeout(self.resolve_timeout, self.session.add_torrent(add, Some(list_only)))
                .await
                .map_err(|_| {
                    anyhow::anyhow!(
                        "no peer delivered the torrent's metadata within {:?}; nothing was added",
                        self.resolve_timeout
                    )
                })?
                .context("resolving the torrent's metadata")?;
        match resolved {
            librqbit::AddTorrentResponse::ListOnly(listed) => Ok(listed),
            _ => anyhow::bail!("bug: a list_only add created a torrent"),
        }
    }

    /// Tear the torrent back down (and its files) if it escapes the cache.
    async fn reject_if_unconfined(&self, handle: &Handle) -> anyhow::Result<()> {
        if let Err(e) = self.assert_confined(handle) {
            // Straight to librqbit, not through `remove`: this runs inside
            // adds that may already hold the gate, and the torrent was only
            // just registered, so there is nothing else of it to clear but
            // the metadata copy.
            let ih = Self::info_hash_hex(handle);
            match self.session.delete(handle.id().into(), Self::DELETE_FILES_ON_REMOVE).await {
                Ok(()) => remove_file_logged(&metadata_copy_path(&self.session_dir, &ih)),
                // Still in the session, as far as we know: its copy stays.
                Err(e) => tracing::error!("rejecting unconfined torrent {ih}: taking it back out failed: {e:#}"),
            }
            return Err(e);
        }
        Ok(())
    }

    /// A source's own trackers that may be announced to
    /// ([`crate::trackers::vetted`]; the defaults are left out, they are
    /// added anyway).
    async fn vetted_trackers(&self, own: &[String]) -> Vec<String> {
        crate::trackers::vetted(own, &self.default_trackers, self.tracker_reach).await
    }

    /// Get-or-create a torrent from its infohash and the source's own trackers
    /// (`POST /:ih/create`, and the auto-create behind
    /// [`Engine::get_or_create_for_file`]), downloading only `pick` if it is
    /// new. The trackers announced to are decided by [`magnet_with_trackers`].
    /// An already-managed torrent is returned as it is, selection and trackers
    /// untouched and WITHOUT re-adding (see [`Engine::get_or_create_for_file`]
    /// for why a re-add is harmful), which also skips a pointless metadata
    /// round trip to the swarm. Waits, bounded, for the hash check so files
    /// are available for index resolution. The torrent is the user's from
    /// then on (a probe torrent is adopted before its handle is used, see
    /// [`Engine::user_handle`]).
    pub async fn add_magnet(
        &self,
        info_hash: &str,
        own_trackers: &[String],
        pick: Pick<'_>,
    ) -> anyhow::Result<Handle> {
        self.add_magnet_for(info_hash, own_trackers, pick, Owner::User).await
    }

    /// [`Engine::add_magnet`] for `owner`: the user's adds and plays adopt a
    /// probe torrent they find, the colour probe's own add leaves it marked.
    /// Either way the source's own trackers go through the same vetting
    /// ([`Engine::vetted_trackers`]) before anything announces to them.
    async fn add_magnet_for(
        &self,
        info_hash: &str,
        own_trackers: &[String],
        pick: Pick<'_>,
        owner: Owner,
    ) -> anyhow::Result<Handle> {
        let present = match owner {
            Owner::User => self.user_handle(info_hash).await?,
            Owner::Probe => self.get(info_hash),
        };
        let handle = match present {
            Some(handle) => handle,
            None => {
                let own = self.vetted_trackers(own_trackers).await;
                let magnet = magnet_with_trackers(info_hash, &own, &self.default_trackers);
                self.add_source(AddTorrent::from_url(magnet), pick, owner).await?
            }
        };
        // Bounded wait: a magnet with no reachable peers must not hang the request.
        let _ = tokio::time::timeout(METADATA_TIMEOUT, handle.wait_until_initialized()).await;
        Ok(handle)
    }

    /// The torrent the user is about to use, if it is in the session: a probe
    /// torrent becomes theirs FIRST ([`Engine::adopt_gated`]), under the gate,
    /// and the handle is read again after, so it is never one a release is
    /// removing or removed. `None` when absent (the caller adds it; that add
    /// adopts inside its own registration step).
    ///
    /// Lock-free in the common case, a torrent that is no probe (every mpv
    /// connection of a play lands here). Read in this order: the handle, then
    /// the mark, then the handle again. A torrent unmarked and in the session
    /// is never marked again while it stays (a claim only marks a hash that is
    /// absent or already marked), and a release unmarks only AFTER it removed,
    /// so "unmarked, and still the same handle" means it is the user's.
    async fn user_handle(&self, info_hash: &str) -> anyhow::Result<Option<Handle>> {
        let Some(first) = self.get(info_hash) else { return Ok(None) };
        if !self.is_probe(info_hash) && self.get(info_hash).is_some_and(|again| Arc::ptr_eq(&again, &first)) {
            return Ok(Some(first));
        }
        let _gate = self.gate.lock().await;
        self.adopt_gated(info_hash).await?;
        let handle = self.get(info_hash);
        self.checkpoint(Checkpoint::PlayHasHandle).await;
        Ok(handle)
    }

    /// Get-or-create by infohash for PLAYING one file, and make sure that file
    /// is downloading ([`Engine::ensure_selected`]). Returns the handle and the
    /// resolved file index. Every playback entry point goes through here: the
    /// stream route, the rillio:// byte plane, and `/cache/download`.
    ///
    /// A new torrent is added with ONLY that file selected. A known index goes
    /// to librqbit directly ([`Pick::Files`], the common `/{ih}/7` case); one
    /// that needs the file list is decided from it ([`Pick::Decide`]), and if
    /// it names no file the add is refused outright,
    /// nothing is added and nothing downloads.
    ///
    /// Crucially, if the torrent is already managed it returns the LIVE handle
    /// without re-adding: the media player opens many connections per title
    /// (header read, mkv-index seek, read-ahead), and calling `add_torrent`
    /// again on a live torrent resets it to the `initializing` state
    /// (`overwrite: true` re-runs storage init), which makes the concurrent
    /// stream reads fail with "invalid state: initializing" and playback abort.
    ///
    /// `own_trackers` are the source's own (the stream url's `tr=` params),
    /// used only by a fresh add, the same way `/create` uses its `tracker:`
    /// sources (see [`magnet_with_trackers`]).
    pub async fn get_or_create_for_file(
        &self,
        info_hash: &str,
        file: FileRef<'_>,
        own_trackers: &[String],
    ) -> anyhow::Result<(Handle, usize)> {
        // Playing it makes it the user's, whoever added it (see `probes`),
        // BEFORE the handle is used.
        let handle = match self.user_handle(info_hash).await? {
            Some(handle) => {
                // Already managed: make sure metadata is ready, but never re-add.
                let _ =
                    tokio::time::timeout(METADATA_TIMEOUT, handle.wait_until_initialized()).await;
                handle
            }
            None => {
                let decide = |files: &[types::File]| file.resolve(files).map(|i| vec![i]);
                let pick = match &file {
                    FileRef::Index(i) => Pick::Files(vec![*i]),
                    FileRef::Resolve(_) => Pick::Decide(&decide),
                };
                self.add_magnet(info_hash, own_trackers, pick).await?
            }
        };
        let files = Self::files(&handle);
        if files.is_empty() {
            anyhow::bail!("{info_hash}: metadata not resolved (no files)");
        }
        let idx = file.resolve(&files).with_context(|| format!("{info_hash}"))?;
        // A no-op for the fresh add above (it already selected exactly idx);
        // real work for a torrent that was already managed.
        self.ensure_selected(&handle, idx).await?;
        Ok((handle, idx))
    }

    /// [`Engine::get_or_create_for_file`] WITHOUT the create, for the
    /// rillio:// byte plane: a play of a torrent already in the session
    /// (adopted, metadata awaited, file selected), or `None` when it is not
    /// there. The byte plane runs inside mpv's open, which has no cancel; an
    /// add there would carry no trackers of the stream's and wait out the
    /// metadata bound. Absent (never added, or removed meanwhile, say by a
    /// probe release that won the gate after the caller looked), the open
    /// is refused and the player's HTTP retry adds it with its trackers.
    pub async fn played_file(&self, info_hash: &str, file_idx: usize) -> anyhow::Result<Option<(Handle, usize)>> {
        let Some(handle) = self.user_handle(info_hash).await? else { return Ok(None) };
        let _ = tokio::time::timeout(METADATA_TIMEOUT, handle.wait_until_initialized()).await;
        let files = Self::files(&handle);
        if files.is_empty() {
            anyhow::bail!("{info_hash}: metadata not resolved (no files)");
        }
        let idx = FileRef::Index(file_idx).resolve(&files).with_context(|| format!("{info_hash}"))?;
        self.ensure_selected(&handle, idx).await?;
        Ok(Some((handle, idx)))
    }

    // ------------------------------------------------------------------
    // Colour probes
    // ------------------------------------------------------------------

    /// The colour store (see [`crate::colour`]).
    pub fn colour(&self) -> &crate::colour::ColourStore {
        &self.colour
    }

    /// The file `/<ih>/-1` streams (no `f=` hints): the stream route's own
    /// guess, so a kind measured on that url is recorded under the file it
    /// was. `None` while the torrent is absent or its metadata unknown.
    pub fn main_file(&self, info_hash: &str) -> Option<usize> {
        let files = Self::files(&self.get(info_hash)?);
        usize::try_from(crate::torrent::guess_file_idx(&files)).ok()
    }

    /// Whether the viewer turned colour probing on (the persisted setting,
    /// read per call so a change applies at once). Probing joins swarms of
    /// streams the viewer did not choose to play, so the engine refuses a
    /// probe add while it is off, whatever asked.
    pub fn probing_enabled(&self) -> bool {
        self.torrent_settings().probe_colour
    }

    /// Whether this torrent is in the engine only for a colour probe.
    pub fn is_probe(&self, info_hash: &str) -> bool {
        self.probes.lock().map(|p| p.contains_key(info_hash)).unwrap_or(false)
    }

    /// The viewer chose to play a probe torrent (Play in the stream info
    /// window): it is theirs from now on, an ordinary download, whatever its
    /// read is doing. A hash that is no probe is left as it is.
    pub async fn adopt(&self, info_hash: &str) -> anyhow::Result<()> {
        let _gate = self.gate.lock().await;
        self.adopt_gated(info_hash).await
    }

    /// [`Engine::adopt`] under the gate the caller holds. Two steps, each
    /// failing the adoption loudly and leaving the torrent a probe, so the
    /// next play tries again:
    /// 1. a probe paused after its read is RESUMED first. Resumed after the
    ///    unmark, a failed resume would leave the user's torrent paused with
    ///    nothing to resume it (every later play sees "not a probe" and goes
    ///    straight to the handle): a silent stall instead of an error.
    /// 2. the mark leaves the file, then memory: a mark left on disk for a
    ///    torrent the user took would remove it at the next start (on doubt,
    ///    never delete).
    async fn adopt_gated(&self, info_hash: &str) -> anyhow::Result<()> {
        if !self.is_probe(info_hash) {
            return Ok(());
        }
        let handle = self.get(info_hash);
        if let Some(handle) = &handle {
            if handle.is_paused() {
                self.session
                    .unpause(handle)
                    .await
                    .with_context(|| format!("{info_hash} could not be made the user's: resuming the paused probe torrent failed"))?;
            }
        }
        {
            let mut probes = self.probes.lock().map_err(|_| anyhow::anyhow!("probe lock poisoned"))?;
            if !probes.contains_key(info_hash) {
                return Ok(());
            }
            write_probes(&self.cache_root, probes.keys().filter(|k| *k != info_hash)).with_context(|| {
                format!("{info_hash} could not be made the user's: the probe list could not be saved")
            })?;
            probes.remove(info_hash);
        }
        // In the cache from now on (a probe is not stamped, see register).
        if handle.is_some() {
            self.stamp_added_if_new(info_hash);
        }
        tracing::info!("probes: {info_hash} is the user's now (played or added during its probe); the probe will not remove it");
        Ok(())
    }

    /// The mark of a probe torrent that is gone (removed, or never
    /// registered). Memory and probes.json must say the same thing: the mark
    /// leaves memory only once the file no longer lists it. A failed write
    /// KEEPS the mark in memory and fails loudly. Dropping it from memory
    /// alone would let a user add of the same hash skip its adoption (memory:
    /// "no probe") while the file still says "probe", and the next start's
    /// leftover removal would delete the user's torrent. Kept, the next user
    /// add adopts it (writing the list again, or failing loudly itself).
    fn forget_probe_gated(&self, info_hash: &str) -> anyhow::Result<()> {
        let mut probes = self.probes.lock().map_err(|_| anyhow::anyhow!("probe lock poisoned"))?;
        if !probes.contains_key(info_hash) {
            return Ok(());
        }
        write_probes(&self.cache_root, probes.keys().filter(|k| *k != info_hash)).with_context(|| {
            format!("{info_hash} is gone, but the probe list could not be saved; it stays marked as a probe")
        })?;
        probes.remove(info_hash);
        Ok(())
    }

    /// The first step of a colour probe: hold `info_hash` for `asked`.
    /// `None` for a torrent that is the user's (in the cache, or set aside):
    /// a probe never touches it (its selection, its recency, its bytes); the
    /// info window then reads it where it is. Refused outright for the
    /// automatic probe while probing is off.
    ///
    /// A hash another probe already holds is JOINED: one torrent, one owner
    /// entry, released when its last holder lets go (the automatic probe and
    /// the info window never tear down each other's torrent). This asker's
    /// slot takes the new claim, replacing an older claim of the same asker.
    /// A probe torrent paused after an earlier read resumes for this one.
    ///
    /// One step under the gate, like the adoptions and releases it races.
    pub async fn probe_claim(&self, info_hash: &str, asked: ProbeAsk) -> anyhow::Result<Option<ProbeClaim>> {
        if asked == ProbeAsk::Automatic && !self.probing_enabled() {
            anyhow::bail!("colour probing is off");
        }
        let _gate = self.gate.lock().await;
        if self.is_set_aside(info_hash) {
            return Ok(None);
        }
        let present = self.get(info_hash);
        let token = NEXT_PROBE_CLAIM.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut probes = self.probes.lock().map_err(|_| anyhow::anyhow!("probe lock poisoned"))?;
            let known = probes.contains_key(info_hash);
            if present.is_some() && !known {
                return Ok(None);
            }
            if !known {
                // Persisted before anything can be added: a crash from here on
                // finds the mark and removes what the probe left.
                write_probes(&self.cache_root, probes.keys().chain(std::iter::once(&info_hash.to_owned())))
                    .context("the probe is refused: its mark could not be saved")?;
            }
            let owners = probes.entry(info_hash.to_owned()).or_default();
            *owners.slot(asked) = Some(token);
            owners.reading.insert(token);
        }
        if let Some(handle) = present.filter(|h| h.is_paused()) {
            if let Err(e) = self.session.unpause(&handle).await {
                tracing::warn!("probe {info_hash}: resuming the paused probe torrent for another read failed: {e:#}");
            }
        }
        // Who holds it decides whether it is demand (`is_demand`).
        self.poke_incoming();
        Ok(Some(ProbeClaim { info_hash: info_hash.to_owned(), asked, token }))
    }

    /// Fetch a claimed probe torrent: added (only `file` selected, in the
    /// probe's own folder, announcing to the stream's own `trackers` and our
    /// defaults) unless it is already in the engine. Returns the handle and
    /// the resolved file. `file` is the file's index, or `None` for the
    /// stream that names none (resolved the way the stream route resolves
    /// `/<ih>/-1`).
    pub async fn probe_fetch(&self, claim: &ProbeClaim, file: Option<usize>, trackers: &[String]) -> anyhow::Result<(Handle, usize)> {
        let info_hash = claim.info_hash.as_str();
        let main_file = |files: &[types::File]| usize::try_from(crate::torrent::guess_file_idx(files)).ok();
        let file = match file {
            Some(i) => FileRef::Index(i),
            None => FileRef::Resolve(&main_file),
        };
        let decide = |files: &[types::File]| file.resolve(files).map(|i| vec![i]);
        let pick = match &file {
            FileRef::Index(i) => Pick::Files(vec![*i]),
            FileRef::Resolve(_) => Pick::Decide(&decide),
        };
        // The stream's own trackers, vetted like any source's
        // ([`Engine::vetted_trackers`]): a probe announces where a play of
        // the stream would, never anywhere a play would not.
        let handle = self.add_magnet_for(info_hash, trackers, pick, Owner::Probe).await?;
        let files = Self::files(&handle);
        if files.is_empty() {
            anyhow::bail!("{info_hash}: metadata not resolved (no files)");
        }
        let file = file.resolve(&files).with_context(|| info_hash.to_owned())?;
        Ok((handle, file))
    }

    /// A claim's read is over (whatever its outcome). When no read of the
    /// torrent runs any more and it is still a probe, it is PAUSED: kept for
    /// Play, taking nothing more from the swarm. Play resumes it
    /// ([`Engine::adopt_gated`]), another read resumes it
    /// ([`Engine::probe_claim`]).
    pub async fn probe_read_done(&self, claim: &ProbeClaim) {
        let info_hash = claim.info_hash.as_str();
        let _gate = self.gate.lock().await;
        let idle = self
            .probes
            .lock()
            .map(|mut p| {
                p.get_mut(info_hash).is_some_and(|owners| {
                    owners.reading.remove(&claim.token);
                    owners.reading.is_empty()
                })
            })
            .unwrap_or(false);
        if !idle {
            return;
        }
        let Some(handle) = self.get(info_hash) else { return };
        if handle.is_paused() {
            return;
        }
        match self.session.pause(&handle).await {
            Ok(()) => tracing::info!("probe {info_hash}: read done; paused until it is played or released"),
            Err(e) => tracing::warn!("probe {info_hash}: pausing after its read failed: {e:#}; it downloads until it is released"),
        }
    }

    /// Where a NEW probe torrent's files go: `<cache root>/probes/<infohash>/`
    /// (plus the torrent's own folder name for a multi-file torrent, as
    /// librqbit lays any torrent out). The path depends on the infohash, not
    /// on the file names, so a probe can never be given (and on release
    /// delete) a path that another torrent with the same file name owns.
    ///
    /// `listed_folder` is where librqbit would have put it (the cache root,
    /// or the cache root plus the torrent's name).
    fn probe_folder(&self, info_hash: &str, listed_folder: &Path) -> anyhow::Result<PathBuf> {
        let root = self.cache_root.join(PROBES_DIR).join(info_hash);
        let listed = storage::absolutize(listed_folder)?;
        let below = listed
            .strip_prefix(self.cache_root.as_path())
            .with_context(|| format!("{info_hash}: its folder {listed:?} is outside the cache root"))?;
        self.confined_folder(&root.join(below))
    }

    /// Refuse a new registration whose files would share a path with a
    /// torrent already in the session (only with PROBE torrents when
    /// `only_probes`): one torrent's removal deletes its paths, so two that
    /// share one lose data. Probes never share (see [`Engine::probe_folder`]);
    /// this is the guard that keeps it so whatever names torrents carry.
    fn refuse_shared_paths(&self, info_hash: &str, folder: &Path, relative: &[PathBuf], only_probes: bool) -> anyhow::Result<()> {
        let folders = self.output_folders();
        for handle in self.all() {
            let other = Self::info_hash_hex(&handle);
            if other == info_hash || (only_probes && !self.is_probe(&other)) {
                continue;
            }
            let Some(other_folder) = folders.get(&other) else { continue };
            let Ok(theirs) = handle.with_metadata(|m| m.file_infos.iter().map(|fi| other_folder.join(&fi.relative_filename)).collect::<Vec<_>>()) else {
                continue;
            };
            for mine in relative.iter().map(|r| folder.join(r)) {
                if theirs.iter().any(|t| same_path(t, &mine)) {
                    anyhow::bail!("{info_hash} was not added: its file {mine:?} would be a file of {other}");
                }
            }
        }
        Ok(())
    }

    /// The bytes of file `idx` of a torrent already in the engine, for the
    /// prober's headless player. Unlike every playback open this neither
    /// adopts the torrent nor touches its selection, recency or watched state:
    /// a read, not a play. Never adds: an absent torrent is refused.
    pub fn head_stream(
        &self,
        info_hash: &str,
        idx: usize,
    ) -> anyhow::Result<(impl tokio::io::AsyncRead + tokio::io::AsyncSeek + Send + Unpin, u64)> {
        let handle = self.get(info_hash).with_context(|| format!("{info_hash}: not in the engine"))?;
        let len = Self::files(&handle)
            .get(idx)
            .with_context(|| format!("{info_hash}: no file {idx}"))?
            .length;
        Ok((handle.stream(idx)?, len))
    }

    /// A reader of file `file_idx` of `handle` that a player reads through:
    /// parks on missing pieces like a `FileStream`, searches for peers and
    /// reports holes while it does, and can be released
    /// ([`Self::release_player_reads`]). See [`crate::holes`].
    pub fn player_reader(
        &self,
        handle: &Handle,
        file_idx: usize,
        role: crate::holes::Role,
    ) -> anyhow::Result<crate::holes::PlayerReader> {
        crate::holes::PlayerReader::open(&self.holes, handle, file_idx, role)
    }

    /// Release the parked read of every player reader of `info_hash`: that
    /// one read returns at once without its piece (one the reader jumped to,
    /// once it has been parked [`crate::holes::JUMP_GRACE`]); the reader's
    /// next read waits again. Call it only once the player has queued a seek
    /// that reopens the stream (its demuxer then discards whatever the
    /// released read gave). Returns how many parked player reads were
    /// released at once.
    pub fn release_player_reads(&self, info_hash: &str) -> usize {
        self.holes.release_player_reads(&info_hash.to_ascii_lowercase())
    }

    /// Holes the player's reads are parked on, as they are found.
    pub fn subscribe_holes(&self) -> tokio::sync::broadcast::Receiver<crate::holes::HoleEvent> {
        self.holes.subscribe()
    }

    /// The gap (file offsets) player reader `reader` is parked on at `at`,
    /// while the verdict on it is still a hole (re-made every
    /// [`crate::holes::WATCH_TICK`]); `None` once the read moved on, got its
    /// piece, or a peer is known to have it.
    pub fn open_hole(&self, reader: u64, at: u64) -> Option<std::ops::Range<u64>> {
        self.holes.open_hole(reader, at)
    }

    /// The player answered a seek from its own cache, into data the parked
    /// read of `info_hash` does not feed: that read is not where playback
    /// waits, so its hole is never reported or skipped (it is still released
    /// by a seek). Ends when the read returns, or with
    /// [`Self::unbypass_player_reads`]. Returns the parks marked. See
    /// [`crate::holes`].
    pub fn bypass_player_reads(&self, info_hash: &str) -> Vec<crate::holes::ParkId> {
        self.holes.bypass_player_reads(&info_hash.to_ascii_lowercase())
    }

    /// The player seeked back, from its cache, into the data the parks
    /// `parks` (from [`Self::bypass_player_reads`]) feed: they count again,
    /// if every one is still that same park. False, changing nothing, when
    /// any of them returned since.
    pub fn unbypass_player_reads(&self, info_hash: &str, parks: &[crate::holes::ParkId]) -> bool {
        self.holes.unbypass_player_reads(&info_hash.to_ascii_lowercase(), parks)
    }

    /// Where the player's read of `info_hash`'s file `file_idx` is parked
    /// and the gap, while that park's own latest verdict is a hole (and it is
    /// not bypassed); `None` otherwise. What a player's landing inside a gap
    /// looks like once the engine is sure: it will not move on its own.
    pub fn player_hole(&self, info_hash: &str, file_idx: usize) -> Option<crate::holes::ParkedHole> {
        self.holes.player_hole(&info_hash.to_ascii_lowercase(), file_idx)
    }

    /// The earliest keyframe of `info_hash`'s file `file_idx` whose reads
    /// all start at or past byte `from`, by the file's own index (Matroska
    /// Cues, MP4 sample tables; [`crate::keyframes`]), when the index is
    /// here. Reads only pieces this side has; never waits for one. Async
    /// only because librqbit's file stream is made inside a runtime.
    pub async fn keyframe_from(&self, info_hash: &str, file_idx: usize, from: u64) -> Option<crate::keyframes::Keyframe> {
        use futures_util::FutureExt;
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let handle = self.get(&info_hash.to_ascii_lowercase())?;
        let (offset, len, piece_len) = handle
            .with_metadata(|m| {
                let file = m.file_infos.get(file_idx)?;
                Some((file.offset_in_torrent, file.len, m.lengths.default_piece_length() as u64))
            })
            .ok()
            .flatten()?;
        let mut stream = Arc::clone(&handle).stream(file_idx).ok()?;
        let mut read = |at: u64, n: usize| -> Option<Vec<u8>> {
            let n = (n as u64).min(len.checked_sub(at)?) as usize;
            if n == 0 {
                return Some(Vec::new());
            }
            let pieces = ((offset + at) / piece_len) as u32..((offset + at + n as u64 - 1) / piece_len) as u32 + 1;
            if !pieces.into_iter().all(|p| handle.piece_picture(p..p + 1).is_ok_and(|pic| pic.first_is_had())) {
                return None;
            }
            // Had pieces answer at once; anything else is no index.
            stream.seek(std::io::SeekFrom::Start(at)).now_or_never()?.ok()?;
            let mut buf = vec![0u8; n];
            let mut got = 0;
            while got < n {
                match stream.read(&mut buf[got..]).now_or_never()?.ok()? {
                    0 => return None,
                    k => got += k,
                }
            }
            Some(buf)
        };
        let keyframes = crate::keyframes::matroska(len, &mut read).or_else(|| crate::keyframes::mp4(len, &mut read))?;
        crate::keyframes::first_from(&keyframes, from)
    }

    /// What the swarm delivered to this torrent so far, in bytes (the cost
    /// of a probe). `None` while it is absent or not live.
    pub fn fetched_bytes(&self, info_hash: &str) -> Option<u64> {
        self.get(info_hash)?.stats().live.map(|live| live.snapshot.fetched_bytes)
    }

    /// Let go of a claim, whatever its read did. When it was the torrent's
    /// last holder and the torrent is still a probe, it is removed with its
    /// bytes. Returns whether a torrent was removed.
    ///
    /// "Is it still a probe, held by nobody" and the removal are ONE step
    /// under the gate (in a task of its own, like [`Engine::remove`], so a
    /// caller that goes away cannot cut it in half). A play or add of it
    /// adopts under the same gate, so either it came first (the torrent is
    /// the user's and stays) or the removal did (the play then adds anew).
    /// Releasing before the probe's add registered is fine: that add finds
    /// the claim gone and registers nothing.
    pub async fn probe_release(&self, claim: &ProbeClaim) -> anyhow::Result<bool> {
        let engine = self.clone();
        let claim = claim.clone();
        tokio::spawn(async move {
            let _gate = engine.gate.clone().lock_owned().await;
            let last = {
                let mut probes = engine.probes.lock().map_err(|_| anyhow::anyhow!("probe lock poisoned"))?;
                let Some(owners) = probes.get_mut(&claim.info_hash) else { return Ok(false) };
                owners.reading.remove(&claim.token);
                let slot = owners.slot(claim.asked);
                if *slot == Some(claim.token) {
                    *slot = None;
                }
                !owners.held()
            };
            if !last {
                return Ok(false);
            }
            engine.checkpoint(Checkpoint::ReleaseDecided).await;
            engine.remove_probe_gated(&claim.info_hash).await
        })
        .await
        .context("the probe release task ended abnormally")?
    }

    /// Remove a probe torrent held by nobody, and its mark (the gate held).
    /// A failed removal keeps the mark: still hidden, removed at the next
    /// start.
    async fn remove_probe_gated(&self, info_hash: &str) -> anyhow::Result<bool> {
        let removed = self.remove_gated(info_hash).await?;
        // Gone, or never registered: either way not a probe any more.
        self.forget_probe_gated(info_hash)?;
        Ok(removed)
    }

    /// The empty folders a removed probe torrent leaves under
    /// `<cache root>/probes/<infohash>/`. Only empty folders go
    /// (`remove_dir` refuses one that is not), never a file.
    fn tidy_probe_folder(&self, info_hash: &str) {
        fn remove_empty(dir: &Path) {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    if entry.file_type().is_ok_and(|t| t.is_dir()) {
                        remove_empty(&entry.path());
                    }
                }
            }
            let _ = std::fs::remove_dir(dir);
        }
        let folder = self.cache_root.join(PROBES_DIR).join(info_hash);
        remove_empty(&folder);
        if folder.exists() {
            tracing::warn!("probes: {folder:?} still holds files after its torrent was removed; left as it is");
        }
    }

    /// Lowercase hex infohash of a handle. Uses librqbit-core's stable
    /// `Id20::as_string` (`hex::encode` of the raw 20 bytes), NOT Debug
    /// formatting, since every `Engine::get`/`remove`/stats lookup keys off this.
    pub fn info_hash_hex(handle: &Handle) -> String {
        handle.info_hash().as_string()
    }

    /// Look up an already-managed torrent by infohash WITHOUT creating one.
    /// Stats routes use this: an unknown infohash yields `null`, not an add.
    pub fn get(&self, info_hash: &str) -> Option<Handle> {
        self.session.with_torrents(|it| {
            it.filter(|(_, h)| Self::info_hash_hex(h) == info_hash)
                .map(|(_, h)| h.clone())
                .next()
        })
    }

    /// Handles of all managed torrents (for the aggregate `/stats.json`).
    pub fn all(&self) -> Vec<Handle> {
        self.session.with_torrents(|it| it.map(|(_, h)| h.clone()).collect())
    }

    // delete_files: removing a torrent also deletes its cached files.
    //
    // The spec suggested keep-files (delete_files=false) to mirror the blob's
    // `destroy`, but librqbit 8.1.1 cannot re-add a torrent whose files still
    // exist in its output folder - the second add fails during init with
    // "setting length for file ...: file is None". Since remove→re-add is a real
    // flow, we delete files: a clean teardown that re-adds cleanly, and the
    // natural meaning of "remove" (free the cache) for a streaming server.
    const DELETE_FILES_ON_REMOVE: bool = true;

    /// Stop and forget a torrent by infohash (`GET /:ih/remove`). No-op if not
    /// managed. Returns whether one was found - the route responds `200 {}`
    /// either way (blob parity).
    ///
    /// `Ok(true)` removed, `Ok(false)` nothing by that hash, `Err` refused or
    /// not fully done (see [`Engine::remove_gated`]).
    ///
    /// The whole removal is ONE transaction in a task of its own, and that
    /// task owns the gate: librqbit's delete, the check that the files are
    /// gone, and the bookkeeping. The request that asked for it can be dropped
    /// at any await (a client that went away); the transaction then still runs
    /// to its end with the gate held, so nothing can register that hash, or
    /// anything else, in the middle of it.
    pub async fn remove(&self, info_hash: &str) -> anyhow::Result<bool> {
        let engine = self.clone();
        let info_hash = info_hash.to_owned();
        tokio::spawn(async move {
            let _gate = engine.gate.clone().lock_owned().await;
            let removed = engine.remove_gated(&info_hash).await;
            engine.poke_incoming();
            removed
        })
        .await
        .context("the removal task ended abnormally")?
    }

    /// What a client is told when it asks to remove a set-aside torrent.
    pub(crate) const SET_ASIDE_REMOVAL_REFUSAL: &'static str = "it can be removed once it is restored";

    /// [`Engine::remove`] for a caller that already holds the gate.
    ///
    /// ONLY a torrent that is in the session is ever removed, and it is
    /// librqbit that deletes its files, from the torrent's own file list. A
    /// set-aside torrent is refused outright: without its metadata we do not
    /// know which files are its own, and this code does not delete data on the
    /// strength of a recorded folder path. Restored, it is an ordinary torrent
    /// and this same removal applies.
    async fn remove_gated(&self, info_hash: &str) -> anyhow::Result<bool> {
        let target = self.session.with_torrents(|it| {
            it.filter(|(_, h)| Self::info_hash_hex(h) == info_hash)
                .map(|(id, h)| (id, h.clone()))
                .next()
        });
        let Some((id, handle)) = target else {
            if self.is_set_aside(info_hash) {
                anyhow::bail!("{info_hash} was not removed: {}", Self::SET_ASIDE_REMOVAL_REFUSAL);
            }
            return Ok(false);
        };
        // Where its files are, for checking afterwards that they are gone:
        // librqbit drops the torrent from its index first and only LOGS a
        // file it could not delete (one a player still holds open, say).
        // Worked out BEFORE anything is deleted, and required: "where its
        // files are is not known" is never read as "nothing is left".
        let relative: anyhow::Result<Vec<PathBuf>> = handle
            .with_metadata(|m| m.file_infos.iter().map(|fi| fi.relative_filename.clone()).collect());
        let files = payload_paths(self.output_folder(info_hash), relative)
            .with_context(|| format!("{info_hash} was not removed"))?;
        drop(handle);
        self.session
            .delete(id.into(), Self::DELETE_FILES_ON_REMOVE)
            .await
            .with_context(|| format!("removing {info_hash} from the torrent engine failed"))?;
        // FIRST: is its data really gone? A file is "left" unless it is known
        // to be absent (or is one of the empty files librqbit creates for
        // files nobody selected): a path that cannot be examined counts.
        let left: Vec<&PathBuf> = files
            .iter()
            .filter(|path| match std::fs::metadata(path) {
                Ok(meta) => meta.is_file() && meta.len() > 0,
                Err(e) => e.kind() != std::io::ErrorKind::NotFound,
            })
            .collect();
        if !left.is_empty() {
            // A record retained from this torrent's restore STAYS: data is
            // still on disk, and the record is now the only index of it. The
            // torrent is listed again as waiting, with that data, which is the
            // truth. Without such a record there is nothing to fall back on:
            // librqbit dropped the torrent from its index before it tried to
            // unlink the files and only logs the ones it could not (as it did
            // in v0.1.48 and before, where this was silent). No new index is
            // invented for that case; it is reported, with the file named.
            let record = std::fs::read(record_path(&self.session_dir, info_hash))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Unrestored>(&bytes).ok());
            let kept = record.is_some();
            if let (Some(record), Ok(mut waiting)) = (record, self.unrestored.lock()) {
                waiting.insert(info_hash.to_owned(), record);
            }
            anyhow::bail!(
                "{info_hash} is out of the torrent engine, but {} of its files could not be deleted and are still on disk (first: {:?}); {}",
                left.len(),
                left[0],
                if kept { "it stays listed, waiting to be restored" } else { "it is no longer listed" }
            );
        }
        // Nothing of its data is left, so a record retained from its restore
        // (see `register_from_record`) can go. A crash before this line
        // leaves a record with nothing behind it: the next start lists it as
        // waiting, and its restore comes back as a torrent with nothing
        // downloaded (the bitfield went with the delete), never as one that
        // claims data.
        if is_persisted_info_hash(info_hash) {
            remove_file_strict(&record_path(&self.session_dir, info_hash)).with_context(|| {
                format!("{info_hash} is removed, but its restore record is not: it will be listed as waiting at the next start")
            })?;
        }
        // The successful end of the removal: the ONE place a metadata copy
        // is deleted.
        if is_persisted_info_hash(info_hash) {
            remove_file_logged(&metadata_copy_path(&self.session_dir, info_hash));
        }
        // And it is not waiting for anything any more.
        if let Ok(mut waiting) = self.unrestored.lock() {
            waiting.remove(info_hash);
        }
        // A deleted torrent must not leave a stale pin behind (it would
        // shield a future re-add of the same infohash from eviction), nor a
        // stale watched mark (it would schedule a future re-add for
        // cleanup the moment it appears).
        self.set_pinned(info_hash, false);
        self.set_watched(info_hash, false);
        self.set_meta(info_hash, None);
        self.clear_added(info_hash);
        // A probe torrent (or one the user adopted from a probe) lived in a
        // folder of its own; its empty folders go with it.
        self.tidy_probe_folder(info_hash);
        // Gone, so not a probe any more either (a failed save keeps the mark
        // and fails the removal loudly, see forget_probe_gated). The colour
        // store is NOT cleared: what the file is outlives its bytes
        // (crate::colour).
        self.forget_probe_gated(info_hash)?;
        Ok(true)
    }

    /// Stop and forget every torrent in the session (`POST /removeAll`): each
    /// one through the same removal as a single torrent. Set-aside torrents are left alone (see [`Engine::remove_gated`]) and
    /// reported as skipped; a removal that failed is reported with why.
    ///
    /// The gate is taken PER TORRENT, not for the batch: each removal is its
    /// own transaction (see [`Engine::remove`]), and a play of something else
    /// waits for one of them at most, not for the whole cache to be deleted.
    pub async fn remove_all(&self) -> RemoveAllReport {
        let mut report = RemoveAllReport::default();
        for ih in self.all().iter().map(Self::info_hash_hex) {
            match self.remove(&ih).await {
                Ok(_) => report.removed.push(ih),
                Err(e) => {
                    tracing::error!("removeAll: {e:#}");
                    report.failed.push(RemoveAllFailure { info_hash: ih, error: format!("{e:#}") });
                }
            }
        }
        report.skipped = self.unrestored().into_iter().map(|record| record.info_hash).collect();
        if !report.skipped.is_empty() {
            tracing::warn!(
                "removeAll: left {} torrent(s) waiting to be restored alone: {}",
                report.skipped.len(),
                Self::SET_ASIDE_REMOVAL_REFUSAL
            );
        }
        report
    }

    /// The torrent's files as the wire `File` shape. Empty if metadata is not
    /// yet resolved (magnet still fetching).
    /// The torrent's payload files with their indices in [`Engine::files`]:
    /// BEP 47 padding files (alignment filler, never written, listed by some
    /// creators such as archive.org between every pair of files) left out.
    pub fn payload_files(handle: &Handle) -> Vec<(usize, types::File)> {
        handle
            .with_metadata(|m| {
                m.file_infos
                    .iter()
                    .enumerate()
                    .filter(|(_, fi)| !fi.attrs.padding)
                    .map(|(i, fi)| (i, wire_file(&fi.relative_filename, fi.len, fi.offset_in_torrent)))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn files(handle: &Handle) -> Vec<types::File> {
        handle
            .with_metadata(|m| {
                m.file_infos
                    .iter()
                    .map(|fi| wire_file(&fi.relative_filename, fi.len, fi.offset_in_torrent))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Build the `getStatistics` object (server.js:18294-18338). `idx`, when a
    /// valid file index, merges the per-file `stream*` fields. Swarm/peer
    /// counters are stubbed in M1 and made real in M2.
    pub fn statistics(
        &self,
        handle: &Handle,
        cache_path: String,
        peer_search: types::PeerSearch,
        idx: Option<usize>,
    ) -> types::Statistics {
        let files = Self::files(handle);
        let stats = handle.stats();
        // Echo the live torrent profile so the stats menu reflects the selected
        // profile (the download cap is real; the rest is report-only).
        let bt = self.bt_profile();
        // Live metrics: speeds (Speed.mbps is megabits/s; blob reports bytes/s,
        // ×125_000) and peer counts. `peers` = connected; `queued` = queued.
        let (download_speed, upload_speed, peers, queued) = stats
            .live
            .as_ref()
            .map(|l| {
                (
                    l.download_speed.mbps * 125_000.0,
                    l.upload_speed.mbps * 125_000.0,
                    l.snapshot.peer_stats.live as u64,
                    l.snapshot.peer_stats.queued as u64,
                )
            })
            .unwrap_or((0.0, 0.0, 0, 0));

        let (stream_len, stream_name, stream_progress) = match idx {
            Some(i) => files
                .get(i)
                .map(|f| {
                    let done = stats.file_progress.get(i).copied().unwrap_or(0);
                    let frac = if f.length > 0 {
                        done as f64 / f.length as f64
                    } else {
                        0.0
                    };
                    (f.length, f.name.clone(), frac)
                })
                .unwrap_or((0, String::new(), 0.0)),
            None => (0, String::new(), 0.0),
        };

        types::Statistics {
            name: handle.name().unwrap_or_default(),
            info_hash: Self::info_hash_hex(handle),
            files,
            sources: vec![],
            opts: types::Options {
                connections: Some(bt.max_connections),
                dht: false,
                growler: types::Growler {
                    flood: 0,
                    pulse: Some(bt.download_speed_hard_limit as u64),
                },
                handshake_timeout: Some(bt.handshake_timeout),
                path: cache_path,
                peer_search,
                swarm_cap: types::SwarmCap {
                    max_speed: Some(bt.download_speed_soft_limit),
                    min_peers: Some(bt.min_peers_for_stable),
                },
                timeout: Some(bt.request_timeout),
                tracker: false,
                r#virtual: true,
            },
            download_speed,
            upload_speed,
            downloaded: stats.progress_bytes,
            uploaded: stats.uploaded_bytes,
            unchoked: 0,
            peers,
            queued,
            unique: 0,
            connection_tries: 0,
            peer_search_running: false,
            stream_len,
            stream_name,
            stream_progress,
            swarm_connections: 0,
            swarm_paused: handle.is_paused(),
            swarm_size: 0,
            // "initializing" | "live" | "paused" | "error" (librqbit state),
            // plus the failure text (e.g. a disk-full write error) so the
            // player can explain a dead stream to the user.
            engine_state: format!("{:?}", stats.state).to_lowercase(),
            engine_error: stats.error.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Mutex;

    use super::{
        magnet_with_trackers, mark_prefetch_in, parse_torrent_settings, read_torrent_settings,
        write_torrent_settings, DEFAULT_TRACKERS, TORRENT_PREFS_FILE,
    };
    use crate::types::TorrentSettings;

    /// The app's default trackers, as `EngineEnv::from_env` gives them.
    fn defaults() -> Vec<String> {
        DEFAULT_TRACKERS.iter().map(|t| t.to_string()).collect()
    }

    // The contract that matters is not the string we build, it is what librqbit
    // parses back out of it - that is the step where opts.trackers was silently
    // dropped and left every infohash-only add on DHT alone.
    #[test]
    fn librqbit_parses_our_default_trackers_out_of_a_bare_magnet() {
        let parsed =
            librqbit::Magnet::parse(&magnet_with_trackers(&"a".repeat(40), &[], &defaults())).unwrap();
        assert_eq!(
            parsed.trackers,
            DEFAULT_TRACKERS.iter().map(|t| t.to_string()).collect::<Vec<_>>(),
            "percent-encoded &tr= params must decode back to the exact tracker urls"
        );
    }

    #[test]
    fn a_sources_own_trackers_come_first_and_each_url_is_announced_once() {
        let own = vec![
            "udp://addon.example:1337/announce".to_owned(),
            // One of ours, listed by the addon too.
            DEFAULT_TRACKERS[1].to_owned(),
            " udp://addon.example:1337/announce ".to_owned(),
            String::new(),
        ];
        let parsed =
            librqbit::Magnet::parse(&magnet_with_trackers(&"b".repeat(40), &own, &defaults())).unwrap();
        let mut expected = vec!["udp://addon.example:1337/announce".to_owned(), DEFAULT_TRACKERS[1].to_owned()];
        expected.extend(DEFAULT_TRACKERS.iter().filter(|t| **t != DEFAULT_TRACKERS[1]).map(|t| t.to_string()));
        assert_eq!(parsed.trackers, expected);
    }

    #[test]
    fn mark_prefetch_dedups_per_infohash_and_file() {
        let set = Mutex::new(HashSet::new());
        // First claim of a pair wins.
        assert!(mark_prefetch_in(&set, "abc", 0));
        // Repeat of the same pair is refused.
        assert!(!mark_prefetch_in(&set, "abc", 0));
        // A different file in the same torrent is a distinct claim.
        assert!(mark_prefetch_in(&set, "abc", 1));
        assert!(!mark_prefetch_in(&set, "abc", 1));
        // A different torrent, same file index, is also distinct.
        assert!(mark_prefetch_in(&set, "def", 0));
        assert!(!mark_prefetch_in(&set, "def", 0));
    }

    /// Each test gets its own dir, unique per process too, so parallel runs
    /// (and other worktrees' runs) don't clobber the shared file.
    fn fresh_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rillio-torrent-prefs-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn settings_from(json: &str) -> TorrentSettings {
        parse_torrent_settings(&serde_json::from_str(json).unwrap())
    }

    /// Both defaults: the rule must hold whichever one `INCOMING_DEFAULT` is.
    const DEFAULTS: [bool; 2] = [true, false];

    #[test]
    fn no_file_means_never_chosen_so_the_default_applies() {
        let dir = fresh_dir("absent");
        let s = read_torrent_settings(&dir);
        assert_eq!(s, TorrentSettings { listen_choice: None, streaming_mode: true, ..TorrentSettings::default() });
        for default in DEFAULTS {
            assert_eq!(s.listen_on_with(default), default);
        }
        assert_eq!(s.listen_on(), crate::types::INCOMING_DEFAULT, "the one default is the one read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_choice_roundtrips_both_ways_and_keeps_streaming_mode() {
        let dir = fresh_dir("roundtrip");
        write_torrent_settings(&dir, &TorrentSettings { listen_choice: None, streaming_mode: false, ..TorrentSettings::default() }).unwrap();
        assert_eq!(read_torrent_settings(&dir).listen_choice, None, "writing other settings is not a choice");
        for choice in [false, true] {
            write_torrent_settings(&dir, &TorrentSettings { listen_choice: Some(choice), streaming_mode: false, ..TorrentSettings::default() })
                .unwrap();
            let read = read_torrent_settings(&dir);
            assert_eq!(read, TorrentSettings { listen_choice: Some(choice), streaming_mode: false, ..TorrentSettings::default() });
            for default in DEFAULTS {
                assert_eq!(read.listen_on_with(default), choice, "a choice beats either default");
            }
        }
        let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from(TORRENT_PREFS_FILE)], "the write leaves no temp file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn colour_probing_roundtrips_and_an_older_file_reads_its_default() {
        let dir = fresh_dir("probe-colour");
        for on in [true, false] {
            let wanted = TorrentSettings { probe_colour: on, listen_choice: Some(false), ..TorrentSettings::default() };
            write_torrent_settings(&dir, &wanted).unwrap();
            assert_eq!(read_torrent_settings(&dir), wanted, "probe_colour {on} survives the file and keeps the rest");
        }
        for older in [serde_json::json!({ "listenEnabled": false, "streamingMode": true }), serde_json::json!({ "version": 2 })] {
            assert_eq!(parse_torrent_settings(&older).probe_colour, crate::types::PROBE_COLOUR_DEFAULT, "{older}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_v2_file_tells_an_older_build_the_effective_value() {
        let dir = fresh_dir("v2-compat");
        write_torrent_settings(&dir, &TorrentSettings::default()).unwrap();
        let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join(TORRENT_PREFS_FILE)).unwrap()).unwrap();
        assert_eq!(raw["version"], 2);
        assert_eq!(raw["listenEnabled"], crate::types::INCOMING_DEFAULT);
        assert!(raw.get("listenChoice").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The legacy rule (see `parse_torrent_settings`): in a file without a
    /// version, `listenEnabled` is the choice in every shape; only a missing
    /// key is "never chose".
    #[test]
    fn legacy_files_keep_listen_enabled_as_the_choice_in_every_shape() {
        for (json, choice) in [
            (r#"{"listenEnabled":false}"#, Some(false)),
            (r#"{"listenEnabled":true}"#, Some(true)),
            (r#"{"listenEnabled":true,"streamingMode":false}"#, Some(true)),
            // 0.1.24 on: maybe the old default carried along, maybe a refusal.
            // Kept as a refusal (fail closed).
            (r#"{"listenEnabled":false,"streamingMode":false}"#, Some(false)),
            (r#"{"listenEnabled":false,"streamingMode":true}"#, Some(false)),
            (r#"{"streamingMode":false}"#, None),
            (r#"{}"#, None),
        ] {
            let read = settings_from(json);
            assert_eq!(read.listen_choice, choice, "{json}");
            for default in DEFAULTS {
                assert_eq!(read.listen_on_with(default), choice.unwrap_or(default), "{json}, default {default}");
            }
        }
        // A v2 file is read as written, whatever its effective value says.
        assert_eq!(settings_from(r#"{"version":2,"listenEnabled":true,"streamingMode":true}"#).listen_choice, None);
        assert_eq!(
            settings_from(r#"{"version":2,"listenChoice":false,"listenEnabled":false,"streamingMode":true}"#)
                .listen_choice,
            Some(false)
        );
    }

    /// A file that exists but cannot be used reads as incoming OFF and
    /// streaming mode OFF, never as the defaults: it may hold a refusal of
    /// either, and OFF is the safe side of both (no open port; the sweeper
    /// deletes nothing a user who turned streaming mode off asked to keep).
    #[test]
    fn a_damaged_file_reads_as_incoming_off_and_streaming_mode_off() {
        let dir = fresh_dir("damaged");
        assert!(crate::types::default_streaming_mode(), "the default is ON, so OFF here is the damaged-file rule");
        for bytes in [&b""[..], b"{ not valid json", b"{\"version\":2,\"listenCho", b"null", b"[true]"] {
            std::fs::write(dir.join(TORRENT_PREFS_FILE), bytes).unwrap();
            let read = read_torrent_settings(&dir);
            let what = String::from_utf8_lossy(bytes);
            assert_eq!(read.listen_choice, Some(false), "{what:?}");
            assert!(!read.streaming_mode, "{what:?}: streaming mode reads OFF");
            for default in DEFAULTS {
                assert!(!read.listen_on_with(default));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_one_rule_a_proxy_beats_a_choice_beats_activity() {
        use super::{incoming_wanted, IncomingOff};
        assert_eq!(incoming_wanted(true, false, true), Ok(()));
        assert_eq!(incoming_wanted(true, false, false), Err(IncomingOff::Idle));
        assert_eq!(incoming_wanted(false, false, true), Err(IncomingOff::Refused));
        assert_eq!(incoming_wanted(true, true, true), Err(IncomingOff::Proxy));
        assert_eq!(incoming_wanted(false, true, true), Err(IncomingOff::Proxy));
    }

    // -----------------------------------------------------------------------
    // Stale-fastresume guard
    // -----------------------------------------------------------------------

    use super::{bitv_claims_all_pieces, invalidate_stale_fastresume};

    const IH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    /// Minimal valid single-file torrent metainfo (16 KiB pieces). Bencode
    /// dict keys are already in the required sorted order.
    fn single_file_torrent(name: &str, length: u64, num_pieces: usize) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"d4:infod6:lengthi");
        out.extend_from_slice(length.to_string().as_bytes());
        out.extend_from_slice(b"e4:name");
        out.extend_from_slice(format!("{}:{name}", name.len()).as_bytes());
        out.extend_from_slice(b"12:piece lengthi16384e6:pieces");
        out.extend_from_slice(format!("{}:", num_pieces * 20).as_bytes());
        out.extend(std::iter::repeat(0x11u8).take(num_pieces * 20));
        out.extend_from_slice(b"ee");
        out
    }

    /// Minimal valid two-file torrent metainfo (`a.bin` + `b.bin`, 16 KiB each).
    fn two_file_torrent() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(
            b"d4:infod5:filesl\
              d6:lengthi16384e4:pathl5:a.binee\
              d6:lengthi16384e4:pathl5:b.binee\
              e4:name3:dir12:piece lengthi16384e6:pieces40:",
        );
        out.extend(std::iter::repeat(0x11u8).take(40));
        out.extend_from_slice(b"ee");
        out
    }

    /// Fabricate a librqbit session dir: session.json + .torrent + .bitv.
    /// Returns (session_dir, output_folder, bitv_path).
    fn fake_session(
        tag: &str,
        torrent_bytes: &[u8],
        bitv: &[u8],
    ) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let root = fresh_dir(&format!("fastresume-{tag}"));
        let session_dir = root.join("session");
        let out_dir = root.join("out");
        std::fs::create_dir_all(&session_dir).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();
        let db = serde_json::json!({
            "torrents": {
                "0": {
                    "info_hash": IH,
                    "trackers": [],
                    "output_folder": out_dir,
                    "only_files": null,
                    "is_paused": false,
                }
            }
        });
        std::fs::write(session_dir.join("session.json"), serde_json::to_vec(&db).unwrap())
            .unwrap();
        std::fs::write(session_dir.join(format!("{IH}.torrent")), torrent_bytes).unwrap();
        let bitv_path = session_dir.join(format!("{IH}.bitv"));
        std::fs::write(&bitv_path, bitv).unwrap();
        (session_dir, out_dir, bitv_path)
    }

    #[test]
    fn stale_bitv_over_fully_missing_files_is_invalidated() {
        // 3 pieces claimed complete (Msb0: top 3 bits), but no data file at all.
        let (session_dir, _out, bitv) =
            fake_session("missing", &single_file_torrent("file.bin", 40960, 3), &[0xE0]);
        invalidate_stale_fastresume(&session_dir);
        assert!(!bitv.exists(), "stale .bitv must be deleted");
        // Metadata and the session db survive so the torrent re-adds cleanly.
        assert!(session_dir.join(format!("{IH}.torrent")).exists());
        assert!(session_dir.join("session.json").exists());
    }

    #[test]
    fn bitv_over_real_data_is_kept() {
        let (session_dir, out, bitv) =
            fake_session("real", &single_file_torrent("file.bin", 40960, 3), &[0xE0]);
        std::fs::write(out.join("file.bin"), vec![0x42u8; 40960]).unwrap();
        invalidate_stale_fastresume(&session_dir);
        assert!(bitv.exists(), "fastresume over real data must survive");
    }

    #[test]
    fn complete_bitv_over_zero_filled_files_is_invalidated() {
        // The already-corrupted variant: librqbit preallocated zeros on a
        // previous run and the bitfield still claims 100%.
        let (session_dir, out, bitv) =
            fake_session("zeros", &single_file_torrent("file.bin", 40960, 3), &[0xE0]);
        std::fs::write(out.join("file.bin"), vec![0u8; 40960]).unwrap();
        invalidate_stale_fastresume(&session_dir);
        assert!(!bitv.exists(), "complete-but-all-zero fastresume must be deleted");
        // The data files are never touched, only the bitfield.
        assert!(out.join("file.bin").exists());
    }

    #[test]
    fn partial_bitv_over_zero_filled_file_is_kept() {
        // Claims only piece 0 of 3: a legit in-progress download whose data
        // happens to be zeros must NOT be nuked (the zero check requires a
        // complete bitfield).
        let (session_dir, out, bitv) =
            fake_session("partial", &single_file_torrent("file.bin", 40960, 3), &[0x80]);
        std::fs::write(out.join("file.bin"), vec![0u8; 40960]).unwrap();
        invalidate_stale_fastresume(&session_dir);
        assert!(bitv.exists());
    }

    #[test]
    fn empty_bitv_is_left_alone() {
        // All-zero bitfield claims nothing; missing files prove nothing.
        let (session_dir, _out, bitv) =
            fake_session("empty", &single_file_torrent("file.bin", 40960, 3), &[0x00]);
        invalidate_stale_fastresume(&session_dir);
        assert!(bitv.exists());
    }

    #[test]
    fn unverifiable_torrent_keeps_fastresume() {
        // Without the .torrent we cannot enumerate expected files: keep.
        let (session_dir, _out, bitv) =
            fake_session("noverify", &single_file_torrent("file.bin", 40960, 3), &[0xFF]);
        std::fs::remove_file(session_dir.join(format!("{IH}.torrent"))).unwrap();
        invalidate_stale_fastresume(&session_dir);
        assert!(bitv.exists());
    }

    #[test]
    fn partially_present_multi_file_torrent_is_kept() {
        // One of two files still exists: a partially-moved tree, not a fully
        // absent download. Conservative rule: keep.
        let (session_dir, out, bitv) = fake_session("multi", &two_file_torrent(), &[0x80]);
        std::fs::write(out.join("a.bin"), vec![0x42u8; 16384]).unwrap();
        invalidate_stale_fastresume(&session_dir);
        assert!(bitv.exists());
    }

    #[test]
    fn fully_missing_multi_file_torrent_is_invalidated() {
        let (session_dir, _out, bitv) = fake_session("multi-gone", &two_file_torrent(), &[0x80]);
        invalidate_stale_fastresume(&session_dir);
        assert!(!bitv.exists());
    }

    #[test]
    fn missing_session_json_is_a_noop() {
        let dir = fresh_dir("fastresume-fresh");
        // Must not panic or create anything on a fresh boot.
        invalidate_stale_fastresume(&dir.join("session"));
    }

    // -----------------------------------------------------------------------
    // Metadata resolution is bounded
    // -----------------------------------------------------------------------

    use super::{
        metadata_copy_path, read_probes, write_probes, Checkpoint, Engine, FileRef, Owner, Pick, ProbeAsk, ProbeClaim, ProbeOwners,
        Unrestored, PROBES_DIR,
    };
    use std::sync::Arc;

    /// An engine that can never reach anything outside this machine: no DHT,
    /// no listener, no persistence, and a short resolve bound so a test does
    /// not wait out the production one.
    async fn offline_engine(tag: &str, resolve_timeout: std::time::Duration) -> Engine {
        let dir = fresh_dir(&format!("offline-{tag}"));
        let session = librqbit::Session::new_with_opts(
            dir.clone(),
            librqbit::SessionOptions {
                disable_dht: true,
                disable_dht_persistence: true,
                listen_port_range: None,
                enable_upnp_port_forwarding: false,
                persistence: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut engine = Engine::from_session(session, dir);
        engine.resolve_timeout = resolve_timeout;
        engine
    }

    /// A magnet for an infohash nobody has, whose only peer source is a UDP
    /// tracker that receives every announce and never answers: the shape of a
    /// real magnet whose swarm never delivers metadata. Returns the magnet, its
    /// infohash, and the socket (kept alive so the port stays silent, not
    /// refused).
    fn unanswerable_magnet(seed: u8) -> (String, String, std::net::UdpSocket) {
        let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let ih = format!("{seed:02x}{nanos:038x}");
        let magnet = format!("magnet:?xt=urn:btih:{ih}&tr=udp%3A%2F%2F127.0.0.1%3A{port}%2Fannounce");
        (magnet, ih, silent)
    }

    /// librqbit resolves a magnet's metadata with no deadline, so a magnet whose
    /// peers never deliver it used to hang its request forever. Both add shapes
    /// (a known file index, and a selection decided from the file list) must
    /// fail loud within the bound and leave nothing behind in the session.
    #[tokio::test]
    async fn a_magnet_whose_metadata_never_arrives_fails_within_the_bound() {
        let bound = std::time::Duration::from_secs(2);
        let engine = offline_engine("resolve-timeout", bound).await;
        let decide = |_: &[crate::types::File]| Ok(vec![0]);
        for (seed, pick) in [(1u8, Pick::Files(vec![0])), (2u8, Pick::Decide(&decide))] {
            let (magnet, ih, _silent) = unanswerable_magnet(seed);
            let started = std::time::Instant::now();
            let outcome = tokio::time::timeout(
                bound * 10,
                engine.add_source(librqbit::AddTorrent::from_url(magnet), pick, Owner::User),
            )
            .await
            .unwrap_or_else(|_| panic!("the add of {ih} hung past 10x its {bound:?} bound"));
            let err = match outcome {
                Ok(handle) => panic!("an unresolvable magnet was added: {:?}", handle.info_hash()),
                Err(e) => format!("{e:#}"),
            };
            assert!(started.elapsed() >= bound, "gave up before the bound: {:?}", started.elapsed());
            assert!(err.contains("metadata"), "the error must say what timed out: {err}");
            assert!(engine.get(&ih).is_none(), "a timed-out add left {ih} in the session");
            assert!(engine.all().is_empty(), "a timed-out add left a torrent behind");
        }
    }

    // -----------------------------------------------------------------------
    // Colour probes: what a probe may add, and what it may take away
    // -----------------------------------------------------------------------

    fn set_probing(engine: &Engine, on: bool) {
        engine.torrent_settings.lock().unwrap().probe_colour = on;
    }

    /// A torrent the engine can hold offline (metadata from the bytes, no
    /// peers). `name` makes each test's infohash its own.
    fn probe_torrent(name: &str) -> Vec<u8> {
        single_file_torrent(name, 16384, 1)
    }

    fn ih_of(bytes: &[u8]) -> String {
        librqbit::torrent_from_bytes::<librqbit::ByteBuf>(bytes).unwrap().info_hash.as_string()
    }

    /// Claim `bytes`'s torrent for `asked` and add it as the PROBE does (in
    /// its own folder, unadopted), from the bytes so no swarm is needed.
    async fn probe_as(engine: &Engine, bytes: Vec<u8>, asked: ProbeAsk) -> anyhow::Result<(String, ProbeClaim)> {
        let ih = ih_of(&bytes);
        let claim = engine.probe_claim(&ih, asked).await?.expect("not in the cache, so it is the probe's to add");
        engine.add_source(librqbit::AddTorrent::from_bytes(bytes), Pick::Files(vec![0]), Owner::Probe).await?;
        Ok((ih, claim))
    }

    async fn add_as_probe(engine: &Engine, bytes: Vec<u8>) -> (String, ProbeClaim) {
        probe_as(engine, bytes, ProbeAsk::Automatic).await.unwrap()
    }

    /// The error of a step that must fail (handles have no `Debug`).
    fn refused<T>(result: anyhow::Result<T>) -> anyhow::Error {
        match result {
            Ok(_) => panic!("this step had to fail and did not"),
            Err(e) => e,
        }
    }

    fn persisted_probes(engine: &Engine) -> HashSet<String> {
        read_probes(engine.cache_root())
    }

    #[tokio::test]
    async fn a_probe_is_refused_while_the_setting_is_off_and_it_is_off_by_default() {
        let engine = offline_engine("probe-off", std::time::Duration::from_secs(2)).await;
        assert!(!crate::types::PROBE_COLOUR_DEFAULT);
        assert!(!engine.probing_enabled());
        let err = engine.probe_claim(IH, ProbeAsk::Automatic).await.unwrap_err();
        assert!(format!("{err:#}").contains("off"), "{err:#}");
        assert!(!engine.is_probe(IH));
        assert!(persisted_probes(&engine).is_empty());
        // The viewer's own ask (the info window) is a click, like Play: the
        // automatic-probe setting does not gate it.
        assert!(engine.probe_claim(IH, ProbeAsk::Viewer).await.unwrap().is_some());
        assert!(engine.is_probe(IH));
    }

    #[tokio::test]
    async fn a_torrent_already_in_the_cache_is_never_claimed_nor_removed() {
        let engine = offline_engine("probe-cached", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let handle = engine.add_blob(probe_torrent("kept.bin"), Pick::Files(vec![0])).await.unwrap();
        let ih = Engine::info_hash_hex(&handle);
        for asked in [ProbeAsk::Automatic, ProbeAsk::Viewer] {
            assert!(engine.probe_claim(&ih, asked).await.unwrap().is_none(), "a cached torrent must read as in the cache");
        }
        assert!(!engine.is_probe(&ih));
        // Even a claim that names it (a late one) takes nothing away.
        let forged = ProbeClaim { info_hash: ih.clone(), asked: ProbeAsk::Viewer, token: 0 };
        assert!(!engine.probe_release(&forged).await.unwrap(), "release removed a torrent the probe never added");
        assert!(engine.get(&ih).is_some(), "the cached torrent is gone");
    }

    #[tokio::test]
    async fn a_released_probe_leaves_nothing_behind() {
        let engine = offline_engine("probe-release", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let (ih, claim) = add_as_probe(&engine, probe_torrent("probe.bin")).await;
        assert!(engine.is_probe(&ih));
        assert!(persisted_probes(&engine).contains(&ih), "a crash now must find the mark");
        let folder = engine.output_folder(&ih).unwrap();
        assert!(folder.starts_with(engine.cache_root().join("probes").join(&ih)), "a probe lives in its own folder: {folder:?}");
        assert!(engine.probe_release(&claim).await.unwrap());
        assert!(engine.get(&ih).is_none(), "the probe torrent is still in the session");
        assert!(!engine.is_probe(&ih));
        assert!(persisted_probes(&engine).is_empty());
        assert!(!engine.cache_root().join("probes").join(&ih).exists(), "the probe's folder is left behind");
    }

    #[tokio::test]
    async fn a_probe_the_user_plays_or_adds_meanwhile_becomes_theirs() {
        let engine = offline_engine("probe-adopt", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        // Played: the playback entry point finds the probe's live torrent.
        let (played, played_claim) = add_as_probe(&engine, probe_torrent("played.bin")).await;
        engine.get_or_create_for_file(&played, FileRef::Index(0), &[]).await.unwrap();
        // Added: the user's own add of the same torrent.
        let bytes = probe_torrent("added.bin");
        let (added, added_claim) = add_as_probe(&engine, bytes.clone()).await;
        engine.add_blob(bytes, Pick::Files(vec![0])).await.unwrap();
        for (ih, claim) in [(&played, &played_claim), (&added, &added_claim)] {
            assert!(!engine.is_probe(ih), "{ih} is the user's now");
            assert!(!engine.probe_release(claim).await.unwrap(), "the probe removed {ih}, which the user took");
            assert!(engine.get(ih).is_some());
        }
        assert!(persisted_probes(&engine).is_empty());
    }

    /// B2, the decision: an adopted probe torrent stays where the probe put
    /// it (no move), and is an ordinary download there: the cache list sees
    /// it, "View location" finds its file, and removing it takes its files
    /// and its folder.
    #[tokio::test]
    async fn an_adopted_probe_stays_in_its_folder_as_an_ordinary_download() {
        let engine = offline_engine("probe-adopted-folder", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let (ih, claim) = add_as_probe(&engine, probe_torrent("adopted.bin")).await;
        engine.adopt(&ih).await.unwrap();
        assert!(!engine.is_probe(&ih));
        assert!(!engine.probe_release(&claim).await.unwrap());
        let probe_dir = engine.cache_root().join("probes").join(&ih);
        assert!(engine.output_folder(&ih).unwrap().starts_with(&probe_dir));
        match engine.locate(&ih, Some(0)) {
            Ok(crate::location::Location::Item(path)) => assert!(path.ends_with("adopted.bin"), "{path:?}"),
            other => panic!("View location did not find the adopted probe's file: {other:?}"),
        }
        assert!(engine.remove(&ih).await.unwrap());
        assert!(!probe_dir.exists(), "its folder is left behind");
    }

    /// B2, the general guard: whatever names torrents carry, a probe is never
    /// registered over a file another torrent owns. A user torrent whose one
    /// file is `probes/<the probe's infohash>/clash.bin`, exactly where the
    /// probe's would go.
    #[tokio::test]
    async fn a_probe_whose_path_another_torrent_owns_is_refused() {
        let engine = offline_engine("probe-shared-path", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let probe_bytes = single_file_torrent("clash.bin", 16384, 1);
        let probe_ih = ih_of(&probe_bytes);
        let mut users = Vec::new();
        users.extend_from_slice(b"d4:infod5:filesld6:lengthi16384e4:pathl6:probes40:");
        users.extend_from_slice(probe_ih.as_bytes());
        users.extend_from_slice(b"9:clash.bineee4:name4:pack12:piece lengthi16384e6:pieces20:");
        users.extend(std::iter::repeat(0x22u8).take(20));
        users.extend_from_slice(b"ee");
        let user = engine.add_blob(users, Pick::Files(vec![0])).await.unwrap();
        user.wait_until_initialized().await.unwrap();
        let folder = engine.output_folder(&Engine::info_hash_hex(&user)).unwrap();
        let relative = user.with_metadata(|m| m.file_infos[0].relative_filename.clone()).unwrap();
        let path = folder.join(relative);
        assert!(
            super::same_path(&path, &engine.cache_root().join("probes").join(&probe_ih).join("clash.bin")),
            "the fixture must own the probe's path: {path:?}"
        );
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, vec![0x42u8; 16384]).unwrap();
        let err = probe_as(&engine, probe_bytes, ProbeAsk::Viewer).await.unwrap_err();
        assert!(format!("{err:#}").contains("would be a file of"), "{err:#}");
        assert!(engine.get(&probe_ih).is_none());
        assert_eq!(std::fs::read(&path).unwrap(), vec![0x42u8; 16384]);
    }

    /// P2: the automatic probe and the info window share one probe torrent:
    /// either letting go leaves it to the other, the last one removes it. A
    /// replaced claim (the window's "Read again") releases nothing.
    #[tokio::test]
    async fn a_probe_torrent_goes_only_when_its_last_holder_lets_go() {
        let engine = offline_engine("probe-shared", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let bytes = probe_torrent("shared.bin");
        let (ih, automatic) = probe_as(&engine, bytes.clone(), ProbeAsk::Automatic).await.unwrap();
        let (_, first_read) = probe_as(&engine, bytes.clone(), ProbeAsk::Viewer).await.unwrap();
        let (_, read_again) = probe_as(&engine, bytes, ProbeAsk::Viewer).await.unwrap();
        assert!(!engine.probe_release(&automatic).await.unwrap(), "the automatic probe removed the window's torrent");
        assert!(!engine.probe_release(&first_read).await.unwrap(), "a replaced claim removed the torrent");
        assert!(engine.get(&ih).is_some());
        assert!(engine.probe_release(&read_again).await.unwrap(), "the last holder's release must remove it");
        assert!(engine.get(&ih).is_none());
        assert!(!engine.is_probe(&ih));
    }

    /// P2: released while its metadata was still on the way (the window
    /// closed while connecting): the add that arrives later registers nothing.
    #[tokio::test]
    async fn a_probe_released_before_its_add_lands_adds_nothing() {
        let engine = offline_engine("probe-early-release", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let bytes = probe_torrent("early.bin");
        let ih = ih_of(&bytes);
        let claim = engine.probe_claim(&ih, ProbeAsk::Viewer).await.unwrap().unwrap();
        assert!(!engine.probe_release(&claim).await.unwrap(), "nothing was in the session to remove");
        assert!(!engine.is_probe(&ih));
        let err = refused(engine.add_source(librqbit::AddTorrent::from_bytes(bytes), Pick::Files(vec![0]), Owner::Probe).await);
        assert!(format!("{err:#}").contains("released"), "{err:#}");
        assert!(engine.get(&ih).is_none(), "a released probe was added after all");
    }

    /// P2: a probe torrent whose read is over is paused (kept for Play,
    /// taking nothing more); another read resumes it, and so does Play.
    #[tokio::test]
    async fn a_probe_pauses_when_its_reads_are_over_and_resumes_for_play() {
        let engine = offline_engine("probe-pause", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let bytes = probe_torrent("paused.bin");
        let (ih, first) = probe_as(&engine, bytes.clone(), ProbeAsk::Viewer).await.unwrap();
        let handle = engine.get(&ih).unwrap();
        handle.wait_until_initialized().await.unwrap();
        engine.probe_read_done(&first).await;
        assert!(handle.is_paused(), "a probe whose read is over still downloads");
        let (_, again) = probe_as(&engine, bytes, ProbeAsk::Viewer).await.unwrap();
        assert!(!handle.is_paused(), "a new read must resume it");
        engine.probe_read_done(&again).await;
        assert!(handle.is_paused());
        let (played, _) = engine.get_or_create_for_file(&ih, FileRef::Index(0), &[]).await.unwrap();
        assert!(!played.is_paused(), "Play must resume the paused probe torrent");
        assert!(!engine.is_probe(&ih));
    }

    /// P3: the adoption writes the probe list first; when that write fails
    /// the play fails loudly and the torrent stays a probe (a stale mark on
    /// disk would remove the user's torrent at the next start). Once the
    /// write works again, the play goes through.
    #[tokio::test]
    async fn an_adoption_whose_probe_list_cannot_be_saved_fails_loudly() {
        let engine = offline_engine("probe-adopt-write", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let (ih, _claim) = add_as_probe(&engine, probe_torrent("unsaved.bin")).await;
        // The temporary file's name taken by a folder: the save cannot happen.
        let blocker = engine.cache_root().join("probes.json.tmp");
        std::fs::create_dir_all(&blocker).unwrap();
        let err = refused(engine.get_or_create_for_file(&ih, FileRef::Index(0), &[]).await);
        assert!(format!("{err:#}").contains("could not be made the user's"), "{err:#}");
        assert!(engine.is_probe(&ih));
        assert!(persisted_probes(&engine).contains(&ih));
        std::fs::remove_dir_all(&blocker).unwrap();
        engine.get_or_create_for_file(&ih, FileRef::Index(0), &[]).await.unwrap();
        assert!(!engine.is_probe(&ih));
        assert!(persisted_probes(&engine).is_empty());
    }

    /// Review 2, finding 1: a probe announces to the stream's own trackers
    /// only through the vetting every source's trackers go through
    /// (crate::trackers). The same loopback tracker is refused by the app's
    /// reach (public addresses only) and announced to by a local-only one,
    /// so the probe's trackers reach the announce through that rule and no
    /// other way. Each tracker is a UDP socket that only records what reaches
    /// it; the infohash is one nobody serves.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_probe_announces_to_its_streams_trackers_only_as_the_vetting_allows() {
        use crate::trackers::TrackerReach;
        for (seed, reach, announced) in [(0xa1u8, TrackerReach::Public, false), (0xa2u8, TrackerReach::LoopbackOnly, true)] {
            let mut engine = offline_engine(&format!("probe-vetted-{seed:02x}"), std::time::Duration::from_secs(3)).await;
            engine.tracker_reach = reach;
            let tracker = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let own = vec![format!("udp://127.0.0.1:{}/announce", tracker.local_addr().unwrap().port())];
            let (_, ih, _silent) = unanswerable_magnet(seed);
            let claim = engine.probe_claim(&ih, ProbeAsk::Viewer).await.unwrap().expect("nobody has it");
            let mut buf = [0u8; 2048];
            let (fetched, heard) = tokio::join!(
                engine.probe_fetch(&claim, Some(0), &own),
                tokio::time::timeout(std::time::Duration::from_secs(5), tracker.recv_from(&mut buf)),
            );
            assert!(fetched.is_err(), "nobody serves {ih}, so nothing can be fetched");
            assert_eq!(heard.is_ok(), announced, "{reach:?}: the probe's own loopback tracker");
            engine.probe_release(&claim).await.unwrap();
        }
    }

    /// The incoming rule (release 0.1.53): an AUTOMATIC probe reading its
    /// torrent is not demand, so it never opens the port nor lets peers in
    /// for that torrent; the viewer's own read (the info window) is, like a
    /// play; the user's torrent always is.
    #[tokio::test]
    async fn an_automatic_probe_is_not_demand_for_incoming_connections() {
        let engine = offline_engine("probe-demand", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let (ih, _auto) = add_as_probe(&engine, probe_torrent("demand-auto.bin")).await;
        let handle = engine.get(&ih).unwrap();
        handle.wait_until_initialized().await.unwrap();
        let _reader = handle.clone().stream(0).unwrap();
        assert!(handle.open_streams() > 0, "the probe's read holds an open reader");
        assert!(!engine.wanted_now().contains(&handle.info_hash()), "an automatic probe counted as demand");
        // The viewer asks for the same torrent: a click, so demand.
        let _viewer = engine.probe_claim(&ih, ProbeAsk::Viewer).await.unwrap().unwrap();
        assert!(engine.wanted_now().contains(&handle.info_hash()), "the viewer's read is demand");
        // The user's own torrent, read: demand, as before.
        let users = engine.add_blob(probe_torrent("demand-user.bin"), Pick::Files(vec![0])).await.unwrap();
        users.wait_until_initialized().await.unwrap();
        let _user_reader = users.clone().stream(0).unwrap();
        assert!(engine.wanted_now().contains(&users.info_hash()));
    }

    /// Review 3, finding 1: the rillio:// byte plane checks "in the session",
    /// then opens. A probe release finishing in between must make the open a
    /// refusal ("not in the session": the player's HTTP retry adds it with
    /// the stream's own trackers), never an add on mpv's open thread with
    /// default trackers only and a 180 s metadata wait.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_byte_plane_open_racing_a_probe_release_is_refused_never_an_add() {
        let engine = offline_engine("plane-race", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let (ih, claim) = add_as_probe(&engine, probe_torrent("plane-raced.bin")).await;
        // The byte plane's presence check passes now.
        assert!(engine.get(&ih).is_some());
        let (reached, go) = engine.hold_at(Checkpoint::ReleaseDecided);
        let release = tokio::spawn({
            let engine = engine.clone();
            async move { engine.probe_release(&claim).await }
        });
        reached.await.unwrap();
        let mut open = tokio::spawn({
            let engine = engine.clone();
            let ih = ih.clone();
            async move { engine.played_file(&ih, 0).await.map(|found| found.is_some()) }
        });
        let early = tokio::time::timeout(LET_RUN, &mut open).await.ok();
        go.send(()).unwrap();
        assert!(release.await.unwrap().unwrap(), "the release removed the probe torrent");
        let found = match early {
            Some(joined) => joined,
            None => open.await,
        }
        .unwrap()
        .expect("the open must be a plain refusal, not a failed add");
        assert!(!found, "the open found a torrent the release removed");
        assert!(engine.get(&ih).is_none(), "the byte plane added the torrent back");
    }

    /// Review 3, finding 2: a probe torrent set aside at a start after a
    /// crash mid-probe is restored in the background. Restored as it was, it
    /// would download its whole file, hidden (marked) and held by nobody, for
    /// the whole run. With no sign of the user it goes with its bytes; with
    /// one it is the user's (the leftover rule at start).
    #[tokio::test]
    async fn a_crash_left_probe_restored_in_the_background_is_removed_or_adopted() {
        for (name, users) in [("crash-left.bin", false), ("crash-left-users.bin", true)] {
            let engine = offline_engine(&format!("restore-probe-{users}"), std::time::Duration::from_secs(2)).await;
            let bytes = probe_torrent(name);
            let ih = ih_of(&bytes);
            // What the crash left: the mark, and (set aside at start) a record
            // whose metadata is usable again.
            {
                let mut probes = engine.probes.lock().unwrap();
                probes.insert(ih.clone(), ProbeOwners::default());
                write_probes(engine.cache_root(), probes.keys()).unwrap();
            }
            let copy = metadata_copy_path(&engine.session_dir, &ih);
            std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
            std::fs::write(&copy, &bytes).unwrap();
            let folder = engine.cache_root().join(PROBES_DIR).join(&ih);
            engine.unrestored.lock().unwrap().insert(
                ih.clone(),
                Unrestored { info_hash: ih.clone(), trackers: vec![], output_folder: folder, only_files: Some(vec![0]), is_paused: false, reason: String::new() },
            );
            if users {
                engine.stamp_added_if_new(&ih);
            }
            engine.restore_one(&ih).await.unwrap();
            assert!(!engine.is_probe(&ih), "users={users}: still marked as a probe after its restore");
            assert!(persisted_probes(&engine).is_empty(), "users={users}");
            assert_eq!(engine.get(&ih).is_some(), users, "users={users}: in the session after its restore");
        }
    }

    /// Review 3, finding 3: a user add registers a torrent a probe had
    /// claimed (not yet added), and the adoption's save fails. The add fails
    /// loudly, and leaves nothing it registered downloading hidden.
    #[tokio::test]
    async fn a_user_add_whose_adoption_cannot_be_saved_leaves_nothing_downloading() {
        let engine = offline_engine("adopt-save-add", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let bytes = probe_torrent("claimed-first.bin");
        let ih = ih_of(&bytes);
        let _claim = engine.probe_claim(&ih, ProbeAsk::Automatic).await.unwrap().expect("nobody has it");
        let blocker = engine.cache_root().join("probes.json.tmp");
        std::fs::create_dir_all(&blocker).unwrap();
        let err = refused(engine.add_blob(bytes, Pick::Files(vec![0])).await);
        assert!(format!("{err:#}").contains("could not be made the user's"), "{err:#}");
        assert!(engine.get(&ih).is_none(), "the failed add left a hidden torrent in the session");
        assert!(engine.is_probe(&ih), "the probe's own claim stays");
    }

    /// How long a test lets a step that may be blocked run before going on.
    /// A liveness bound only: no assertion depends on it, the order that
    /// matters is fixed by the checkpoint.
    const LET_RUN: std::time::Duration = std::time::Duration::from_secs(2);

    /// B1, release first: a probe release has decided to remove its torrent
    /// when the user adds (plays) it. Whatever the order inside, the user ends
    /// with a live torrent that is theirs, never a handle the release removed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_user_add_during_a_probe_release_ends_with_the_users_torrent() {
        let engine = offline_engine("b1-release-first", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let bytes = probe_torrent("raced.bin");
        let (ih, claim) = add_as_probe(&engine, bytes.clone()).await;
        let (reached, go) = engine.hold_at(Checkpoint::ReleaseDecided);
        let release = tokio::spawn({
            let engine = engine.clone();
            async move { engine.probe_release(&claim).await }
        });
        reached.await.unwrap();
        let mut add = tokio::spawn({
            let engine = engine.clone();
            async move { engine.add_blob(bytes, Pick::Files(vec![0])).await }
        });
        let early = tokio::time::timeout(LET_RUN, &mut add).await.ok();
        go.send(()).unwrap();
        release.await.unwrap().unwrap();
        let added = match early {
            Some(joined) => joined,
            None => add.await,
        }
        .unwrap()
        .unwrap();
        let live = engine.get(&ih).expect("the user's add ended with no torrent in the session");
        assert!(Arc::ptr_eq(&live, &added), "the user holds a handle the release removed");
        assert!(!engine.is_probe(&ih), "the user's torrent is still marked as a probe");
        let (played, _) = engine.get_or_create_for_file(&ih, FileRef::Index(0), &[]).await.unwrap();
        assert!(Arc::ptr_eq(&played, &live));
    }

    /// B1, play first: a play has the probe torrent's handle in hand when the
    /// probe releases. The release must leave it: the play is the user's.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_release_during_a_play_leaves_the_played_torrent() {
        let engine = offline_engine("b1-play-first", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let (ih, claim) = add_as_probe(&engine, probe_torrent("played-raced.bin")).await;
        let (reached, go) = engine.hold_at(Checkpoint::PlayHasHandle);
        let play = tokio::spawn({
            let engine = engine.clone();
            let ih = ih.clone();
            async move { engine.get_or_create_for_file(&ih, FileRef::Index(0), &[]).await }
        });
        reached.await.unwrap();
        let mut release = tokio::spawn({
            let engine = engine.clone();
            async move { engine.probe_release(&claim).await }
        });
        let early = tokio::time::timeout(LET_RUN, &mut release).await.ok();
        go.send(()).unwrap();
        let (handle, _) = play.await.unwrap().unwrap();
        let removed = match early {
            Some(joined) => joined,
            None => release.await,
        }
        .unwrap()
        .unwrap();
        assert!(!removed, "the release removed a torrent being played");
        let live = engine.get(&ih).expect("the played torrent is gone");
        assert!(Arc::ptr_eq(&live, &handle), "the play returned a handle that is no longer the torrent");
        assert!(!engine.is_probe(&ih));
    }

    /// B2: a probe torrent whose file has the same name as a torrent already
    /// in the cache (another upload of the same release) must neither write
    /// into that file nor delete it when the probe ends.
    #[tokio::test]
    async fn a_probe_never_touches_the_file_of_another_torrent_with_the_same_name() {
        let engine = offline_engine("b2-same-name", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let users = engine.add_blob(single_file_torrent("same.bin", 16384, 1), Pick::Files(vec![0])).await.unwrap();
        users.wait_until_initialized().await.unwrap();
        let path = engine.cache_root().join("same.bin");
        let data = vec![0x42u8; 16384];
        std::fs::write(&path, &data).unwrap();
        // Same name, different torrent (another length, so another infohash).
        let (probe, claim) = add_as_probe(&engine, single_file_torrent("same.bin", 32768, 2)).await;
        assert_ne!(probe, Engine::info_hash_hex(&users));
        if let Some(handle) = engine.get(&probe) {
            let _ = handle.wait_until_initialized().await;
        }
        engine.probe_release(&claim).await.unwrap();
        let left = std::fs::read(&path).expect("the probe deleted the user's file");
        assert_eq!(left, data, "the probe changed the user's file");
        assert!(engine.get(&Engine::info_hash_hex(&users)).is_some());
    }

    #[tokio::test]
    async fn a_probe_left_by_an_interrupted_run_is_removed_at_the_next_start() {
        let engine = offline_engine("probe-leftover", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let (ih, _claim) = add_as_probe(&engine, probe_torrent("leftover.bin")).await;
        // The run ends here, mid-probe: its mark is on disk. The next start
        // reads it and takes the probe out the ordinary way.
        let restarted = Engine::from_session(engine.session.clone(), engine.cache_root().to_owned());
        assert!(restarted.is_probe(&ih));
        restarted.remove_leftover_probes().await;
        assert!(restarted.get(&ih).is_none());
        assert!(!restarted.is_probe(&ih));
        assert!(persisted_probes(&restarted).is_empty());
    }

    /// Review 2, P2: a release whose probe-list save fails must not drop the
    /// mark from memory alone. Memory would say "no probe" while the file
    /// still says "probe": the user's add of the same torrent right after
    /// (close the info window, Play) would skip its adoption, and the next
    /// start would remove the user's torrent as a leftover probe.
    #[tokio::test]
    async fn a_release_whose_probe_list_cannot_be_saved_never_costs_the_user_their_torrent() {
        let engine = offline_engine("probe-release-write", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let bytes = probe_torrent("release-unsaved.bin");
        let (ih, claim) = add_as_probe(&engine, bytes.clone()).await;
        // The temporary file's name taken by a folder: the save cannot happen.
        let blocker = engine.cache_root().join("probes.json.tmp");
        std::fs::create_dir_all(&blocker).unwrap();
        let released = engine.probe_release(&claim).await;
        assert!(engine.get(&ih).is_none(), "the release must still take the probe torrent out");
        std::fs::remove_dir_all(&blocker).unwrap();
        // The user plays the same torrent right after.
        engine.add_blob(bytes, Pick::Files(vec![0])).await.unwrap();
        assert!(engine.get(&ih).is_some());
        // The next start must keep it.
        let restarted = Engine::from_session(engine.session.clone(), engine.cache_root().to_owned());
        restarted.remove_leftover_probes().await;
        assert!(restarted.get(&ih).is_some(), "the next start removed the user's torrent as a leftover probe");
        assert!(!restarted.is_probe(&ih));
        assert!(persisted_probes(&restarted).is_empty());
        // And the failed save was not silent.
        let err = released.expect_err("a release whose probe list could not be saved reported success");
        assert!(format!("{err:#}").contains("could not be saved"), "{err:#}");
    }

    /// Review 2, P2: the next start never removes a leftover probe that
    /// shows any sign of being the user's; it adopts it instead.
    #[tokio::test]
    async fn a_leftover_probe_with_a_sign_of_the_user_is_kept_at_the_next_start() {
        let engine = offline_engine("probe-leftover-signs", std::time::Duration::from_secs(2)).await;
        set_probing(&engine, true);
        let (pinned, _a) = add_as_probe(&engine, probe_torrent("leftover-pinned.bin")).await;
        let (plain, _b) = add_as_probe(&engine, probe_torrent("leftover-plain.bin")).await;
        assert!(engine.added_at(&plain).is_none(), "a probe must not get an added date");
        engine.set_pinned(&pinned, true);
        let restarted = Engine::from_session(engine.session.clone(), engine.cache_root().to_owned());
        restarted.remove_leftover_probes().await;
        assert!(restarted.get(&pinned).is_some(), "a pinned leftover probe was removed");
        assert!(!restarted.is_probe(&pinned), "a leftover with a sign of the user is the user's");
        assert!(restarted.get(&plain).is_none(), "a plain leftover probe still goes");
        assert!(persisted_probes(&restarted).is_empty());
    }

    #[test]
    fn bitv_claims_all_pieces_handles_partial_last_byte() {
        // 3 pieces in one byte: top 3 bits (Msb0).
        assert!(bitv_claims_all_pieces(&[0xE0], 3));
        // Pad bits beyond the piece count are ignored.
        assert!(bitv_claims_all_pieces(&[0xFF], 3));
        // Missing piece 2.
        assert!(!bitv_claims_all_pieces(&[0xC0], 3));
        // Exact multiple of 8.
        assert!(bitv_claims_all_pieces(&[0xFF], 8));
        assert!(!bitv_claims_all_pieces(&[0xFE], 8));
        // 9 pieces need two bytes.
        assert!(bitv_claims_all_pieces(&[0xFF, 0x80], 9));
        assert!(!bitv_claims_all_pieces(&[0xFF], 9));
        // Degenerate inputs claim nothing.
        assert!(!bitv_claims_all_pieces(&[], 1));
        assert!(!bitv_claims_all_pieces(&[0xFF], 0));
    }
}

