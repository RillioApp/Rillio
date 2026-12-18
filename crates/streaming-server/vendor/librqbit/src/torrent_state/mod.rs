pub mod initializing;
pub mod live;
pub mod paused;
pub mod stats;
mod streaming;
pub mod utils;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Weak;
use std::time::Duration;

use anyhow::bail;
use anyhow::Context;
use arc_swap::ArcSwapOption;
use buffers::ByteBufOwned;
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::FutureExt;
use librqbit_core::hash_id::Id20;
use librqbit_core::lengths::Lengths;

use librqbit_core::spawn_utils::spawn_with_cancel;
use librqbit_core::torrent_metainfo::TorrentMetaV1Info;
pub use live::*;
use parking_lot::RwLock;

use tokio::sync::Notify;
use tokio::time::timeout;
use tokio_stream::StreamExt;
use tokio_util::sync::CancellationToken;
use tracing::debug;
use tracing::error_span;
use tracing::trace;
use tracing::warn;

use crate::chunk_tracker::ChunkTracker;
use crate::file_info::FileInfo;
use crate::limits::LimitsConfig;
use crate::session::TorrentId;
use crate::spawn_utils::BlockingSpawner;
use crate::storage::BoxStorageFactory;
use crate::stream_connect::StreamConnector;
use crate::torrent_state::stats::LiveStats;
use crate::type_aliases::DiskWorkQueueSender;
use crate::type_aliases::FileInfos;
use crate::type_aliases::PeerStream;
use crate::Session;

use initializing::TorrentStateInitializing;

use self::paused::TorrentStatePaused;
pub use self::stats::{TorrentStats, TorrentStatsState};
pub use self::streaming::FileStream;

// State machine transitions.
//
// - error -> initializing
// - initializing -> paused
// - paused -> live
// - live -> paused
//
// - initializing -> error
// - live -> error
pub enum ManagedTorrentState {
    Initializing(Arc<TorrentStateInitializing>),
    Paused(TorrentStatePaused),
    Live(Arc<TorrentStateLive>),
    Error(anyhow::Error),

    // This is used when swapping between states, outside world should never see it.
    None,
}

impl ManagedTorrentState {
    pub fn name(&self) -> &'static str {
        match self {
            ManagedTorrentState::Initializing(_) => "initializing",
            ManagedTorrentState::Paused(_) => "paused",
            ManagedTorrentState::Live(_) => "live",
            ManagedTorrentState::Error(_) => "error",
            ManagedTorrentState::None => "<invalid: none>",
        }
    }

    fn assert_paused(self) -> TorrentStatePaused {
        match self {
            Self::Paused(paused) => paused,
            _ => panic!("Expected paused state"),
        }
    }

    pub(crate) fn take(&mut self) -> Self {
        std::mem::replace(self, Self::None)
    }
}

pub(crate) struct ManagedTorrentLocked {
    // The torrent might not be in "paused" state technically,
    // but the intention might be for it to stay paused.
    //
    // This should change only on "unpause".
    pub(crate) paused: bool,
    pub(crate) state: ManagedTorrentState,
    pub(crate) only_files: Option<Vec<usize>>,
}

#[derive(Default)]
pub(crate) struct ManagedTorrentOptions {
    pub force_tracker_interval: Option<Duration>,
    pub peer_connect_timeout: Option<Duration>,
    pub peer_read_write_timeout: Option<Duration>,
    /// RILLIO (vendor/README-RILLIO.md, Change 11): the session's
    /// `PeerConnectionOptions::keep_alive_interval`, which 8.1.1 merged and
    /// then dropped, so every torrent's peers kept the 120 s default.
    pub peer_keep_alive_interval: Option<Duration>,
    pub allow_overwrite: bool,
    pub output_folder: PathBuf,
    pub disk_write_queue: Option<DiskWorkQueueSender>,
    pub ratelimits: LimitsConfig,
    pub initial_peers: Vec<SocketAddr>,
    #[cfg(feature = "disable-upload")]
    pub _disable_upload: bool,
}

impl ManagedTorrentOptions {
    #[cfg(feature = "disable-upload")]
    pub fn disable_upload(&self) -> bool {
        self._disable_upload
    }

    #[cfg(not(feature = "disable-upload"))]
    pub const fn disable_upload(&self) -> bool {
        false
    }
}

// Torrent bencodee "info" + some precomputed fields based on it for frequent access.
pub struct TorrentMetadata {
    pub info: TorrentMetaV1Info<ByteBufOwned>,
    pub torrent_bytes: Bytes,
    pub info_bytes: Bytes,
    pub lengths: Lengths,
    pub file_infos: FileInfos,
    pub name: Option<String>,
}

impl TorrentMetadata {
    pub(crate) fn new(
        info: TorrentMetaV1Info<ByteBufOwned>,
        torrent_bytes: Bytes,
        info_bytes: Bytes,
    ) -> anyhow::Result<Self> {
        let lengths = Lengths::from_torrent(&info)?;
        let file_infos = info
            .iter_file_details_ext(&lengths)?
            .map(|fd| {
                Ok::<_, anyhow::Error>(FileInfo {
                    relative_filename: fd.details.filename.to_pathbuf()?,
                    offset_in_torrent: fd.offset,
                    piece_range: fd.pieces,
                    len: fd.details.len,
                    attrs: fd.details.attrs(),
                })
            })
            .collect::<anyhow::Result<Vec<FileInfo>>>()?;
        let name = info
            .name
            .as_ref()
            .and_then(|n| std::str::from_utf8(n.as_ref()).ok())
            .map(|s| s.to_owned());
        Ok(Self {
            info,
            torrent_bytes,
            info_bytes,
            lengths,
            file_infos,
            name,
        })
    }
}

/// Common information about torrent shared among all possible states.
///
// The reason it's not inlined into ManagedTorrent is to break the Arc cycle:
// ManagedTorrent contains the current torrent state, which in turn needs access to a bunch
// of stuff, but it shouldn't access the state.
pub struct ManagedTorrentShared {
    pub id: TorrentId,
    pub info_hash: Id20,
    pub(crate) spawner: BlockingSpawner,
    pub trackers: HashSet<url::Url>,
    pub peer_id: Id20,
    pub span: tracing::Span,
    pub(crate) options: ManagedTorrentOptions,
    pub(crate) connector: Arc<StreamConnector>,
    pub(crate) storage_factory: BoxStorageFactory,
    pub(crate) session: Weak<Session>,

    // "dn" from magnet link
    pub(crate) magnet_name: Option<String>,
}

pub struct ManagedTorrent {
    // Static torrent configuration that doesn't change.
    pub shared: Arc<ManagedTorrentShared>,
    // Torrent metadata. Maybe be None when the magnet is resolving (not implemented yet)
    pub metadata: ArcSwapOption<TorrentMetadata>,
    pub(crate) state_change_notify: Notify,
    pub(crate) locked: RwLock<ManagedTorrentLocked>,
    /// RILLIO (Change 8): peer searches asked for, by generation. The peer
    /// adder of the live state watches it and starts a new search on a bump.
    pub(crate) peer_search: tokio::sync::watch::Sender<u64>,
    /// RILLIO (Change 8): the latest request the peer adder took up, and
    /// whether anything searched.
    pub(crate) peer_search_rounds: tokio::sync::watch::Sender<Option<PeerSearchRound>>,
    /// RILLIO (Change 8): trackers a search added on top of
    /// `shared.trackers`. Kept for every later peer stream of this torrent
    /// (a port change, an unpause), never persisted.
    pub(crate) extra_trackers: RwLock<HashSet<url::Url>>,
}

/// RILLIO (vendor/README-RILLIO.md, Change 8): from a piece on, the run of
/// pieces this side lacks and no peer is known to have, and what ends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiecePicture {
    /// The first piece described.
    pub first: u32,
    /// Pieces from `first` (`first..first + unclaimed`) not had here and
    /// not known to be had by any peer: no live peer advertises them and no
    /// peer waiting to be redialed advertised them when it dropped.
    pub unclaimed: u32,
    /// What ends the run; `None`: the asked range ended first.
    pub stop: Option<PieceStop>,
    /// Live peers that have advertised at least one piece.
    pub live_peers: usize,
    /// Peers whose pieces are not known yet: queued, connecting, waiting to
    /// be redialed, or live with nothing advertised yet.
    pub unknown_peers: usize,
    /// Of `unknown_peers`, those not tried yet: queued or connecting, and
    /// never failed (a first dial still to come or under way). A peer that
    /// failed is not in here, also while it is redialed.
    pub untried_peers: usize,
}

/// RILLIO (Change 8): what ends a [`PiecePicture`]'s run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceStop {
    /// The piece is verified and on disk here.
    Had,
    /// A peer is known to have it.
    Claimed,
}

impl PiecePicture {
    /// Whether piece `first` is verified and on disk here.
    pub fn first_is_had(&self) -> bool {
        self.unclaimed == 0 && self.stop == Some(PieceStop::Had)
    }
}

/// RILLIO (Change 8): how long a search's own DHT lookup runs beside the
/// torrent's regular one. A lookup's first pass answers within seconds; two
/// minutes also covers a couple of its re-queries while the player waits
/// (the caller searches at most once per `MIN_SEARCH_INTERVAL`, 20 s, in
/// `crates/streaming-server/src/holes.rs`; each new search ends the previous
/// search's lookup, so at most one runs beside the regular one), and keeps a
/// torrent that was stuck once from running two lookups for the rest of its
/// life.
const SEARCH_DHT_LOOKUP_SPAN: std::time::Duration = std::time::Duration::from_secs(120);

/// RILLIO (Change 8): one peer search the peer adder took up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerSearchRound {
    /// The [`ManagedTorrent::search_peers_now`] generation it answers (and
    /// every earlier one: requests that arrive together are run as one).
    pub generation: u64,
    /// Whether anything searched: a new DHT lookup, or a first announce to
    /// trackers not announced to before. False: there was nothing to search
    /// with (no DHT, no new tracker), and the round must not count.
    pub ran: bool,
    pub at: std::time::Instant,
}

impl ManagedTorrent {
    /// RILLIO (Change 8): the piece picture from piece `pieces.start` on
    /// (clipped to the torrent), stopping at the first piece that is had or
    /// claimed. Fails unless the torrent is live: a paused or initializing
    /// torrent has no swarm to describe.
    pub fn piece_picture(&self, pieces: std::ops::Range<u32>) -> anyhow::Result<PiecePicture> {
        let live = self.live().context("torrent is not live")?;
        let total = self.with_metadata(|m| m.lengths.total_pieces())?;
        let pieces = pieces.start.min(total)..pieces.end.min(total);
        let first_had = self.with_chunk_tracker(|ct| {
            let have = ct.get_have_pieces().as_slice();
            let hi = (pieces.end as usize).min(have.len());
            let lo = (pieces.start as usize).min(hi);
            have[lo..hi].first_one().map(|i| pieces.start + i as u32)
        })?;
        let swarm = live.swarm_view(pieces.start..first_had.unwrap_or(pieces.end));
        let (end, stop) = match (swarm.first_claimed, first_had) {
            (Some(claimed), _) => (claimed, Some(PieceStop::Claimed)),
            (None, Some(had)) => (had, Some(PieceStop::Had)),
            (None, None) => (pieces.end, None),
        };
        Ok(PiecePicture {
            first: pieces.start,
            unclaimed: end - pieces.start,
            stop,
            live_peers: swarm.live_peers,
            unknown_peers: swarm.unknown_peers,
            untried_peers: swarm.untried_peers,
        })
    }

    /// RILLIO (Change 8): ask for a peer search now; returns the request's
    /// generation, which [`Self::peer_search_round`] reports once the peer
    /// adder took it up. A search starts a new DHT lookup and announces to
    /// the `extra_trackers` not announced to before (each then follows its
    /// own announce interval). It never re-announces to a tracker already
    /// announced to: the tracker's interval and min interval stand.
    ///
    /// Refused, with the reason, for a private torrent (it finds peers on its
    /// tracker's schedule only: no DHT, no other tracker), when whether the
    /// torrent is private is not known, when it is not live, and when no
    /// peer adder runs (a torrent started with no peer source).
    pub fn search_peers_now(&self, extra_trackers: &[url::Url]) -> anyhow::Result<u64> {
        let private = self
            .with_metadata(|m| m.info.private)
            .context("whether the torrent is private is not known")?;
        if private {
            anyhow::bail!("a private torrent finds peers on its tracker's schedule only");
        }
        self.live().context("the torrent is not live")?;
        if self.peer_search.receiver_count() == 0 {
            anyhow::bail!("the torrent has no peer adder to search with");
        }
        self.extra_trackers.write().extend(extra_trackers.iter().cloned());
        let mut asked = 0;
        self.peer_search.send_modify(|generation| {
            *generation += 1;
            asked = *generation;
        });
        Ok(asked)
    }

    /// RILLIO (Change 8): the latest search round the peer adder took up.
    pub fn peer_search_round(&self) -> Option<PeerSearchRound> {
        *self.peer_search_rounds.borrow()
    }

    /// RILLIO (Change 8): the trackers every peer stream of this torrent
    /// announces to (its own, then any a search added).
    pub(crate) fn announce_trackers(&self) -> Vec<url::Url> {
        let mut all: Vec<url::Url> = self.shared.trackers.iter().cloned().collect();
        for extra in self.extra_trackers.read().iter() {
            if !self.shared.trackers.contains(extra) {
                all.push(extra.clone());
            }
        }
        all
    }
}

impl ManagedTorrent {
    pub fn id(&self) -> TorrentId {
        self.shared.id
    }

    pub fn name(&self) -> Option<String> {
        if let Some(m) = &*self.metadata.load() {
            return m.name.clone().or_else(|| self.shared.magnet_name.clone());
        }
        self.shared.magnet_name.clone()
    }

    pub fn shared(&self) -> &ManagedTorrentShared {
        &self.shared
    }

    pub fn with_metadata<R>(
        &self,
        mut f: impl FnMut(&Arc<TorrentMetadata>) -> R,
    ) -> anyhow::Result<R> {
        let r = self.metadata.load();
        let r = r.as_ref().context("torrent is not resolved")?;
        Ok(f(r))
    }

    pub fn info_hash(&self) -> Id20 {
        self.shared.info_hash
    }

    pub fn only_files(&self) -> Option<Vec<usize>> {
        self.locked.read().only_files.clone()
    }

    pub fn with_state<R>(&self, f: impl FnOnce(&ManagedTorrentState) -> R) -> R {
        f(&self.locked.read().state)
    }

    pub(crate) fn with_state_mut<R>(&self, f: impl FnOnce(&mut ManagedTorrentState) -> R) -> R {
        f(&mut self.locked.write().state)
    }

    pub(crate) fn with_chunk_tracker<R>(
        &self,
        f: impl FnOnce(&ChunkTracker) -> R,
    ) -> anyhow::Result<R> {
        let g = self.locked.read();
        match &g.state {
            ManagedTorrentState::Paused(p) => Ok(f(&p.chunk_tracker)),
            ManagedTorrentState::Live(l) => Ok(f(l
                .lock_read("chunk_tracker")
                .get_chunks()
                .context("error getting chunks")?)),
            _ => bail!("no chunk tracker, torrent neither paused nor live"),
        }
    }

    /// Get the live state if the torrent is live.
    pub fn live(&self) -> Option<Arc<TorrentStateLive>> {
        let g = self.locked.read();
        match &g.state {
            ManagedTorrentState::Live(live) => Some(live.clone()),
            _ => None,
        }
    }

    fn stop_with_error(&self, error: anyhow::Error) {
        let mut g = self.locked.write();

        match g.state.take() {
            ManagedTorrentState::Live(live) => {
                if let Err(err) = live.pause() {
                    warn!(
                        "error pausing live torrent during fatal error handling: {:?}",
                        err
                    );
                }
            }
            ManagedTorrentState::Error(e) => {
                warn!("bug: torrent already was in error state when trying to stop it. Previous error was: {:?}", e);
            }
            ManagedTorrentState::None => {
                warn!("bug: torrent encountered in None state during fatal error handling")
            }
            _ => {}
        };

        self.state_change_notify.notify_waiters();

        g.state = ManagedTorrentState::Error(error)
    }

    /// peer_rx: the peer stream. If start_paused=false, must be set.
    /// start_paused: if set, the torrent will initialize (check file integrity), but will not start
    /// port_rx: RILLIO (Change 7), what the session announces and the port
    /// `peer_rx` was built with; a change of this torrent's port re-announces.
    pub(crate) fn start(
        self: &Arc<Self>,
        peer_rx: Option<PeerStream>,
        start_paused: bool,
        port_rx: PortWatch,
    ) -> anyhow::Result<()> {
        fn _start<'a>(
            t: &'a Arc<ManagedTorrent>,
            peer_rx: Option<PeerStream>,
            start_paused: bool,
            session: Arc<Session>,
            g: Option<parking_lot::RwLockWriteGuard<'a, ManagedTorrentLocked>>,
            token: CancellationToken,
            port_rx: PortWatch,
        ) -> anyhow::Result<()> {
            let mut g = g.unwrap_or_else(|| t.locked.write());

            match &g.state {
                ManagedTorrentState::Live(_) => {
                    bail!("torrent is already live");
                }
                ManagedTorrentState::Initializing(init) => {
                    let init = init.clone();
                    let t = t.clone();
                    let span = t.shared().span.clone();
                    let token = token.clone();

                    spawn_with_cancel(
                        error_span!(parent: span.clone(), "initialize_and_start"),
                        token.clone(),
                        async move {
                            let concurrent_init_semaphore =
                                session.concurrent_initialize_semaphore.clone();
                            let _permit = concurrent_init_semaphore
                                .acquire()
                                .await
                                .context("bug: concurrent init semaphore was closed")?;

                            match init.check().await {
                                Ok(paused) => {
                                    let mut g = t.locked.write();
                                    if let ManagedTorrentState::Initializing(_) = &g.state {
                                    } else {
                                        debug!("no need to start torrent anymore, as it switched state from initilizing");
                                        return Ok(());
                                    }

                                    g.state = ManagedTorrentState::Paused(paused);
                                    t.state_change_notify.notify_waiters();
                                    _start(&t, peer_rx, start_paused, session, Some(g), token, port_rx)
                                }
                                Err(err) => {
                                    let result = anyhow::anyhow!("{:?}", err);
                                    t.locked.write().state = ManagedTorrentState::Error(err);
                                    t.state_change_notify.notify_waiters();
                                    Err(result)
                                }
                            }
                        },
                    );
                    Ok(())
                }
                ManagedTorrentState::Paused(_) => {
                    if start_paused {
                        return Ok(());
                    }
                    let paused = g.state.take().assert_paused();
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    let live = TorrentStateLive::new(paused, tx, token.clone())?;
                    g.state = ManagedTorrentState::Live(live.clone());
                    t.state_change_notify.notify_waiters();

                    spawn_fatal_errors_receiver(t, rx, token);
                    if let Some(peer_rx) = peer_rx {
                        // RILLIO (Change 7): re-announce when the session's
                        // listening port changes.
                        let reannounce = Reannounce {
                            port_rx,
                            // RILLIO (Change 8): subscribing marks the current
                            // generation seen, so only searches asked for from
                            // now on start one.
                            search_rx: t.peer_search.subscribe(),
                            session: Arc::downgrade(&session),
                            torrent: Arc::downgrade(t),
                        };
                        spawn_peer_adder(&live, peer_rx, reannounce);
                    }
                    Ok(())
                }
                ManagedTorrentState::Error(_) => {
                    let metadata = t.metadata.load_full().expect("TODO");
                    let initializing = Arc::new(TorrentStateInitializing::new(
                        t.shared.clone(),
                        metadata.clone(),
                        g.only_files.clone(),
                        t.shared
                            .storage_factory
                            .create_and_init(t.shared(), &metadata)?,
                        true,
                    ));
                    g.state = ManagedTorrentState::Initializing(initializing.clone());
                    t.state_change_notify.notify_waiters();

                    // Recurse.
                    _start(t, peer_rx, start_paused, session, Some(g), token, port_rx)
                }
                ManagedTorrentState::None => bail!("bug: torrent is in empty state"),
            }
        }

        let session = self
            .shared
            .session
            .upgrade()
            .context("session is dead, cannot start torrent")?;
        let mut g = self.locked.write();
        g.paused = start_paused;
        let cancellation_token = session.cancellation_token().child_token();

        _start(
            self,
            peer_rx,
            start_paused,
            session,
            Some(g),
            cancellation_token,
            port_rx,
        )
    }

    pub fn is_paused(&self) -> bool {
        self.locked.read().paused
    }

    /// Pause the torrent if it's live.
    pub(crate) fn pause(&self) -> anyhow::Result<()> {
        let mut g = self.locked.write();
        match &g.state {
            ManagedTorrentState::Live(live) => {
                let paused = live.pause()?;
                g.state = ManagedTorrentState::Paused(paused);
                g.paused = true;
                self.state_change_notify.notify_waiters();
                Ok(())
            }
            ManagedTorrentState::Initializing(_) => {
                bail!("torrent is initializing, can't pause");
            }
            ManagedTorrentState::Paused(_) => {
                bail!("torrent is already paused");
            }
            ManagedTorrentState::Error(_) => {
                bail!("can't pause torrent in error state")
            }
            ManagedTorrentState::None => bail!("bug: torrent is in empty state"),
        }
    }

    /// Get stats.
    pub fn stats(&self) -> TorrentStats {
        use stats::TorrentStatsState as S;
        let mut resp = TorrentStats {
            total_bytes: self
                .metadata
                .load()
                .as_ref()
                .map(|r| r.lengths.total_length())
                .unwrap_or_default(),
            file_progress: Vec::new(),
            state: S::Error,
            error: None,
            progress_bytes: 0,
            uploaded_bytes: 0,
            finished: false,
            live: None,
        };

        self.with_state(|s| {
            match s {
                ManagedTorrentState::Initializing(i) => {
                    resp.state = S::Initializing;
                    resp.progress_bytes = i.checked_bytes.load(Ordering::Relaxed);
                }
                ManagedTorrentState::Paused(p) => {
                    resp.state = S::Paused;
                    let hns = p.hns();
                    resp.total_bytes = hns.total();
                    resp.progress_bytes = hns.progress();
                    resp.finished = hns.finished();
                    resp.file_progress = p.chunk_tracker.per_file_have_bytes().to_owned();
                }
                ManagedTorrentState::Live(l) => {
                    resp.state = S::Live;
                    let live_stats = LiveStats::from(l.as_ref());
                    let hns = l.get_hns().unwrap_or_default();
                    resp.total_bytes = hns.total();
                    resp.progress_bytes = hns.progress();
                    resp.finished = hns.finished();
                    resp.uploaded_bytes = l.get_uploaded_bytes();
                    resp.file_progress = l
                        .lock_read("file_progress")
                        .get_chunks()
                        .ok()
                        .map(|c| c.per_file_have_bytes().to_owned())
                        .unwrap_or_default();
                    resp.live = Some(live_stats);
                }
                ManagedTorrentState::Error(e) => {
                    resp.state = S::Error;
                    resp.error = Some(format!("{:?}", e))
                }
                ManagedTorrentState::None => {
                    resp.state = S::Error;
                    resp.error = Some("bug: torrent in broken \"None\" state".to_string());
                }
            }
            resp
        })
    }

    #[inline(never)]
    pub fn wait_until_initialized(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        async move {
            // TODO: rewrite, this polling is horrible
            loop {
                let done = self.with_state(|s| match s {
                    ManagedTorrentState::Initializing(_) => Ok(false),
                    ManagedTorrentState::Error(e) => bail!("{:?}", e),
                    ManagedTorrentState::None => bail!("bug: torrent state is None"),
                    _ => Ok(true),
                })?;
                if done {
                    return Ok(());
                }
                let _ = timeout(Duration::from_secs(1), self.state_change_notify.notified()).await;
            }
        }
        .boxed()
    }

    #[inline(never)]
    pub fn wait_until_completed(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        async move {
            // TODO: rewrite, this polling is horrible
            let live = loop {
                let live = self.with_state(|s| match s {
                    ManagedTorrentState::Initializing(_) | ManagedTorrentState::Paused(_) => {
                        Ok(None)
                    }
                    ManagedTorrentState::Live(l) => Ok(Some(l.clone())),
                    ManagedTorrentState::Error(e) => bail!("{:?}", e),
                    ManagedTorrentState::None => bail!("bug: torrent state is None"),
                })?;
                if let Some(live) = live {
                    break live;
                }
                let _ = timeout(Duration::from_secs(1), self.state_change_notify.notified()).await;
            };

            live.wait_until_completed().await;
            Ok(())
        }
        .boxed()
    }

    // Returns true if needed to unpause torrent.
    // This is just implementation detail - it's easier to pause/unpause than to tinker with internals.
    pub(crate) fn update_only_files(&self, only_files: &HashSet<usize>) -> anyhow::Result<()> {
        let metadata = self.metadata.load();
        let metadata = metadata.as_ref().context("torrent is not resolved")?;
        let file_count = metadata.file_infos.len();
        for f in only_files.iter().copied() {
            if f >= file_count {
                anyhow::bail!("only_files contains invalid value {f}")
            }
        }

        // if live, need to update chunk tracker
        // - if already finished: need to pause, then unpause (to reopen files etc)
        // if paused, need to update chunk tracker

        let mut g = self.locked.write();
        match &mut g.state {
            ManagedTorrentState::Initializing(_) => bail!("can't update initializing torrent"),
            ManagedTorrentState::Error(_) => {}
            ManagedTorrentState::None => {}
            ManagedTorrentState::Paused(p) => {
                p.update_only_files(only_files)?;
            }
            ManagedTorrentState::Live(l) => {
                l.update_only_files(only_files)?;
            }
        };

        g.only_files = Some(only_files.iter().copied().collect());
        Ok(())
    }
}

pub type ManagedTorrentHandle = Arc<ManagedTorrent>;

fn spawn_fatal_errors_receiver(
    state: &Arc<ManagedTorrent>,
    rx: tokio::sync::oneshot::Receiver<anyhow::Error>,
    token: CancellationToken,
) {
    let span = state.shared.span.clone();
    let state = Arc::downgrade(state);
    spawn_with_cancel(
        error_span!(parent: span, "fatal_errors_receiver"),
        token,
        async move {
            let e = match rx.await {
                Ok(e) => e,
                Err(_) => return Ok(()),
            };
            if let Some(state) = state.upgrade() {
                state.stop_with_error(e);
            } else {
                warn!("tried to stop the torrent with error, but couldn't upgrade the arc");
            }
            Ok(())
        },
    );
}

/// RILLIO (vendor/README-RILLIO.md, Change 7): a subscription to what the
/// session announces, and the port the torrent's current peer stream was
/// built with (read from that same subscription, so no change is missed).
pub(crate) struct PortWatch {
    pub(crate) rx: tokio::sync::watch::Receiver<crate::rillio_incoming::Announced>,
    pub(crate) announced: Option<u16>,
}

/// RILLIO (vendor/README-RILLIO.md, Change 7): what a peer adder needs to
/// replace its peer stream when this torrent's announced port changes.
struct Reannounce {
    port_rx: PortWatch,
    /// RILLIO (Change 8): [`ManagedTorrent::search_peers_now`]'s requests.
    search_rx: tokio::sync::watch::Receiver<u64>,
    session: std::sync::Weak<Session>,
    torrent: std::sync::Weak<ManagedTorrent>,
}

fn spawn_peer_adder(live: &Arc<TorrentStateLive>, mut peer_rx: PeerStream, mut reannounce: Reannounce) {
    live.spawn(
        error_span!(parent: live.torrent().span.clone(), "external_peer_adder"),
        {
            let live = live.clone();
            async move {
                let live = {
                    let weak = Arc::downgrade(&live);
                    drop(live);
                    weak
                };
                // RILLIO (Change 8): what searches turned up, beside the
                // main stream. The DHT lookup of the latest search (an older
                // one ends when a new one starts, via its stop sender), and
                // the tracker streams of trackers first announced to by a
                // search (kept: each announces on its own interval).
                let mut searched = futures::stream::SelectAll::<PeerStream>::new();
                let mut stop_dht_lookup: Option<tokio::sync::oneshot::Sender<()>> = None;
                // Trackers this adder's streams announce to already.
                let mut announcing: HashSet<url::Url> = reannounce
                    .torrent
                    .upgrade()
                    .map(|t| t.announce_trackers().into_iter().collect())
                    .unwrap_or_default();
                let add_peer = |peer: SocketAddr| -> anyhow::Result<bool> {
                    trace!(?peer, "received peer from peer_rx");
                    let Some(live) = live.upgrade() else {
                        return Ok(false);
                    };
                    live.add_peer_if_not_seen(peer).context("torrent closed")?;
                    Ok(true)
                };
                loop {
                    let next = tokio::select! {
                        changed = reannounce.port_rx.rx.changed() => {
                            if changed.is_err() {
                                // The session is gone.
                                return Ok(());
                            }
                            let (Some(session), Some(torrent)) =
                                (reannounce.session.upgrade(), reannounce.torrent.upgrade())
                            else {
                                return Ok(());
                            };
                            let port = reannounce.port_rx.rx.borrow_and_update().port_for(&torrent.info_hash());
                            if port == reannounce.port_rx.announced {
                                // Another torrent's change, or none at all:
                                // this one's announces stay as they are.
                                continue;
                            }
                            match session.make_peer_rx_managed_torrent(&torrent, port) {
                                Some(rx) => {
                                    debug!(?port, "announced port changed, re-announcing");
                                    // Dropping the old stream stops its
                                    // tracker and DHT announces.
                                    peer_rx = rx;
                                    reannounce.port_rx.announced = port;
                                    // RILLIO (Change 8): the new stream covers
                                    // every tracker a search added, and runs
                                    // its own DHT lookup.
                                    searched = futures::stream::SelectAll::new();
                                    drop(stop_dht_lookup.take());
                                    announcing = torrent.announce_trackers().into_iter().collect();
                                }
                                None => debug!(?port, "announced port changed, no peer source to re-announce on"),
                            }
                            continue;
                        }
                        // RILLIO (Change 8): a search was asked for: a new DHT
                        // lookup, and a first announce to trackers a search
                        // added that no stream announces to yet. Never a
                        // re-announce ahead of a tracker's interval.
                        asked = reannounce.search_rx.changed() => {
                            if asked.is_err() {
                                // The torrent is gone.
                                return Ok(());
                            }
                            let generation = *reannounce.search_rx.borrow_and_update();
                            let (Some(session), Some(torrent)) =
                                (reannounce.session.upgrade(), reannounce.torrent.upgrade())
                            else {
                                return Ok(());
                            };
                            let new_trackers: Vec<url::Url> = torrent
                                .announce_trackers()
                                .into_iter()
                                .filter(|t| !announcing.contains(t))
                                .collect();
                            let ran = match session.make_search_rx(&torrent, reannounce.port_rx.announced, new_trackers.clone()) {
                                Ok((dht, trackers)) => {
                                    let ran = dht.is_some() || trackers.is_some();
                                    if let Some(dht) = dht {
                                        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
                                        // Dropping the old sender ends the
                                        // older lookup; a lookup also ends
                                        // after SEARCH_DHT_LOOKUP_SPAN.
                                        drop(stop_dht_lookup.replace(stop));
                                        let ends = async move {
                                            tokio::select! {
                                                _ = stopped => {}
                                                () = tokio::time::sleep(SEARCH_DHT_LOOKUP_SPAN) => {}
                                            }
                                        };
                                        searched.push(futures::StreamExt::boxed(futures::StreamExt::take_until(dht, ends)));
                                    }
                                    if let Some(trackers) = trackers {
                                        announcing.extend(new_trackers);
                                        searched.push(trackers);
                                    }
                                    if ran {
                                        debug!(generation, "peer search taken up");
                                    } else {
                                        warn!(generation, "peer search asked for, no DHT and no new tracker to search with");
                                    }
                                    ran
                                }
                                Err(e) => {
                                    warn!(generation, "peer search asked for, nothing to search with: {e:#}");
                                    false
                                }
                            };
                            torrent.peer_search_rounds.send_replace(Some(PeerSearchRound {
                                generation,
                                ran,
                                at: std::time::Instant::now(),
                            }));
                            continue;
                        }
                        Some(peer) = searched.next(), if !searched.is_empty() => {
                            if !add_peer(peer)? {
                                return Ok(());
                            }
                            continue;
                        }
                        next = timeout(Duration::from_secs(5), peer_rx.next()) => next,
                    };
                    match next {
                        Ok(Some(peer)) => {
                            if !add_peer(peer)? {
                                return Ok(());
                            }
                        }
                        Ok(None) => {
                            debug!("peer_rx closed, closing peer adder");
                            return Ok(());
                        }
                        // If timeout, check if the torrent is live.
                        Err(_) if live.strong_count() == 0 => {
                            debug!("timed out waiting for peers, torrent isn't live, closing peer adder");
                            return Ok(());
                        }
                        Err(_) => continue,
                    }
                }
            }
        },
    );
}
