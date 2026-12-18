//! Holes in a playing torrent: the one owner of "the player's read is parked
//! on a missing piece, what now".
//!
//! A librqbit `FileStream` read parks until the piece under it is verified,
//! with no bound. A player reads from ONE thread (mpv's demuxer thread), and a
//! seek is executed by that same thread after the read in flight returns
//! (mpv demux.c `thread_work`: a queued seek runs before the next packet read;
//! nothing interrupts a read, and `cancel_fn` fires only when the stream is
//! closed). So a read parked on a piece nobody can send holds playback AND
//! every seek hostage until the stream is closed (2026-12-18: a torrent at
//! 99.8% with one peer, playback frozen, seeks ignored, exit-and-return
//! resumed from the skipped-to spot).
//!
//! Three things live here, for both transports (the `rillio://` byte plane
//! in the desktop shell and the HTTP stream route in [`crate::stream`]):
//!
//! 1. RELEASE. [`PlayerReader`] wraps the `FileStream`. A released reader
//!    answers a read of a missing piece at once ([`ReadOutcome::Released`])
//!    instead of parking, until its next [`PlayerReader::seek`]. The embedder
//!    releases the player's readers ([`crate::Engine::release_player_reads`])
//!    once the player has queued a seek that must reopen the stream, so the
//!    demuxer thread comes back and executes it. Nothing is written to the
//!    cache and no piece is marked as had: what a released read hands out
//!    goes to that reader only, and the piece downloads normally if a peer
//!    with it ever shows up.
//! 2. LOOK HARDER. While a player's read is parked and no connected peer
//!    advertises the piece (or one does but it has not arrived in
//!    [`SLOW_PIECE_SEARCH_AFTER`]), the engine searches for peers now: every
//!    tracker of the torrent is announced to again, the bundled public
//!    trackers are added, and a new DHT search starts (vendored librqbit,
//!    Change 8). At most once per [`MIN_SEARCH_INTERVAL`] per torrent.
//! 3. HOLE VERDICT. A hole is a missing piece that NO connected peer
//!    advertises once a search round has had [`SEARCH_SETTLE`] to bring
//!    peers in and the peers it turned up are no longer being dialed (or
//!    [`DIALS_PATIENCE`] has passed). Then a [`HoleEvent`] names the gap
//!    (the run of such pieces) and where it ends; the embedder moves the
//!    player past it. A piece some peer has but sends slowly is never a hole,
//!    nor is anything while no peer is connected at all (that is "no peers",
//!    which the player's slow-download screen already covers), nor a gap
//!    that runs to the end of the file (there is nothing to land on).

use std::collections::HashMap;
use std::io::SeekFrom;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use librqbit::PiecePicture;
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt};
use tokio::sync::{broadcast, Notify};

use crate::engine::Handle;

/// How often a parked player read re-reads the swarm picture. librqbit has
/// no signal for "a peer's bitfield changed", so the policy polls. One second
/// is an order of magnitude under [`SEARCH_SETTLE`], so polling adds at most
/// a second to any verdict, and a picture costs one walk of at most 128 live
/// peers' bitfields.
pub const WATCH_TICK: Duration = Duration::from_secs(1);

/// How long a search round's results get before they count. A UDP tracker
/// answers an announce in well under a second; what takes time is a DHT
/// lookup and then dialing, handshaking and receiving the bitfield of what it
/// returns. Measured 2026-12-04 (vendor/README-RILLIO.md, Change 6): on a
/// 600-peer swarm, 40 live peers 8.1 s after the torrent went live; the first
/// byte about 1 s after live. Ten seconds covers that.
pub const SEARCH_SETTLE: Duration = Duration::from_secs(10);

/// How long past [`SEARCH_SETTLE`] the verdict waits for peers still being
/// dialed. A dial that is never answered is dropped at the engine's connect
/// timeout (10 s, `PeerConnectionOptions::connect_timeout`), and the dials run
/// 128 at a time, so three connect timeouts lets a few hundred queued
/// addresses be tried. Past it the verdict is made on the peers that did
/// connect: a swarm that keeps feeding dead addresses must not freeze the
/// player forever, which is the bug this module exists for.
pub const DIALS_PATIENCE: Duration = Duration::from_secs(30);

/// A piece some connected peer has, still missing after this long, also
/// triggers a search (for more or faster peers); it is never a hole. Longer
/// than one 4 MiB piece (a common size for video torrents) takes from a single
/// peer at 1 MB/s, so a healthy swarm never trips it.
pub const SLOW_PIECE_SEARCH_AFTER: Duration = Duration::from_secs(10);

/// The least time between two searches of one torrent. A search re-announces
/// to every tracker ahead of the interval the tracker asked for (often many
/// minutes); once a minute while the playhead is stuck is the pace of a
/// person pressing "force re-announce" in a desktop client, and keeps the DHT
/// queries modest.
pub const MIN_SEARCH_INTERVAL: Duration = Duration::from_secs(60);

/// How many hole events wait for a slow subscriber before the oldest is
/// dropped (the subscriber is told it lagged). A player reports at most one
/// per parked read.
const HOLE_EVENTS_CAPACITY: usize = 32;

/// Who opened a reader. Only the player's readers are ever released: a
/// released read is answered without the piece, which is right for a read the
/// player is about to abandon for a seek and wrong for anything else (a seek
/// preview, the colour prober, an external player on the HTTP route).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Player,
    Other,
}

/// A hole the player's read is parked on, as file offsets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HoleEvent {
    /// The reader parked on it ([`PlayerReader::id`]).
    pub reader: u64,
    pub info_hash: String,
    pub file_idx: usize,
    /// Where the read is parked.
    pub at: u64,
    /// The gap: from the start of the first missing piece (clipped to the
    /// file) to the start of the first piece after it that this side has or a
    /// connected peer advertises.
    pub gap_start: u64,
    pub gap_end: u64,
    pub file_len: u64,
    /// Connected peers when the verdict was made; none of them has the gap.
    pub live_peers: usize,
}

/// What a read gave.
#[derive(Debug, PartialEq, Eq)]
pub enum ReadOutcome {
    /// `n` bytes of the file, from the swarm or the cache.
    Data(usize),
    /// The reader is released and the piece under it is missing: up to `n`
    /// bytes (to the end of that piece, at most the buffer) are NOT there. The
    /// reader has not moved; the transport either hands out a stand-in for
    /// them and calls [`PlayerReader::advance_released`], or fails the read.
    Released(usize),
    /// End of file.
    Eof,
}

/// What the policy decides about a parked read, from one swarm picture.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Judgement {
    /// Keep waiting; nothing to do.
    Wait,
    /// Keep waiting, and search for peers (rate-limited by the caller).
    Search,
    /// A hole: pieces `gap` (absolute indices) are missing and advertised by
    /// no connected peer; `gap.end` is had or advertised.
    Hole { gap: Range<u32> },
    /// No connected peer has the piece and nothing after it in the file is
    /// had or advertised: there is no place to land, keep waiting.
    NoLanding,
}

/// The clocks the verdict reads: how long the read has been parked on this
/// piece, and how long ago the latest search round of the torrent began.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Clocks {
    pub parked_for: Duration,
    pub round_age: Option<Duration>,
}

/// The policy, pure: `picture` starts at the parked piece and runs to the
/// file's last piece.
pub(crate) fn judge(picture: &PiecePicture, clocks: Clocks) -> Judgement {
    let (Some(&have), Some(&holders)) = (picture.have.first(), picture.holders.first()) else {
        return Judgement::Wait;
    };
    if have {
        // Arrived between the park and the picture.
        return Judgement::Wait;
    }
    if holders > 0 {
        // A connected peer has it: slow, not a hole.
        return if clocks.parked_for >= SLOW_PIECE_SEARCH_AFTER { Judgement::Search } else { Judgement::Wait };
    }
    // Nobody connected has it. Search, and judge only once a round settled.
    let Some(round_age) = clocks.round_age else {
        return Judgement::Search;
    };
    if picture.live_peers == 0 || round_age < SEARCH_SETTLE {
        return Judgement::Search;
    }
    if picture.dialing > 0 && round_age < SEARCH_SETTLE + DIALS_PATIENCE {
        return Judgement::Search;
    }
    let run = picture.have.iter().zip(&picture.holders).take_while(|(have, holders)| !**have && **holders == 0).count();
    if run == picture.have.len() {
        return Judgement::NoLanding;
    }
    Judgement::Hole { gap: picture.first..picture.first + run as u32 }
}

/// A file's place in its torrent's pieces.
#[derive(Debug, Clone, Copy)]
struct Geometry {
    /// The file's offset in the torrent.
    offset: u64,
    len: u64,
    piece_len: u64,
}

impl Geometry {
    fn piece_at(&self, pos: u64) -> u32 {
        ((self.offset + pos) / self.piece_len) as u32
    }

    /// Where piece `piece` starts, in file offsets (clipped to the file).
    fn piece_start(&self, piece: u32) -> u64 {
        (piece as u64 * self.piece_len).saturating_sub(self.offset).min(self.len)
    }

    fn piece_end(&self, piece: u32) -> u64 {
        self.piece_start(piece + 1)
    }

    fn last_piece(&self) -> u32 {
        self.piece_at(self.len.saturating_sub(1))
    }
}

/// One registered reader, as the hub sees it.
struct Slot {
    info_hash: String,
    role: Role,
    released: AtomicBool,
    /// Wakes the reader's park (a release).
    wake: Notify,
}

/// The engine-wide state: who reads what, when each torrent was last
/// searched, and the hole events.
pub(crate) struct HoleHub {
    readers: Mutex<HashMap<u64, Arc<Slot>>>,
    searches: Mutex<HashMap<String, Instant>>,
    events: broadcast::Sender<HoleEvent>,
    next_id: AtomicU64,
    /// The bundled public trackers a search adds (the engine's defaults).
    bundled: Vec<url::Url>,
}

impl HoleHub {
    pub(crate) fn new(bundled: &[&str]) -> Self {
        let bundled = bundled
            .iter()
            .map(|t| url::Url::parse(t).unwrap_or_else(|e| panic!("bundled tracker {t:?} is not a url: {e}")))
            .collect();
        Self {
            readers: Mutex::new(HashMap::new()),
            searches: Mutex::new(HashMap::new()),
            events: broadcast::channel(HOLE_EVENTS_CAPACITY).0,
            next_id: AtomicU64::new(1),
            bundled,
        }
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<HoleEvent> {
        self.events.subscribe()
    }

    /// Release every player reader of `info_hash`; returns how many there were.
    pub(crate) fn release_player_reads(&self, info_hash: &str) -> usize {
        let readers = self.readers.lock().unwrap_or_else(|e| e.into_inner());
        let mut released = 0;
        for slot in readers.values().filter(|s| s.role == Role::Player && s.info_hash == info_hash) {
            slot.released.store(true, Ordering::SeqCst);
            // A permit if the reader is not waiting right now.
            slot.wake.notify_one();
            released += 1;
        }
        released
    }

    /// Search `handle`'s swarm now unless it was searched less than
    /// [`MIN_SEARCH_INTERVAL`] ago. Returns when the latest round began.
    pub(crate) fn search(&self, handle: &Handle, info_hash: &str) -> Instant {
        let now = Instant::now();
        let mut searches = self.searches.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&at) = searches.get(info_hash) {
            if now.duration_since(at) < MIN_SEARCH_INTERVAL {
                return at;
            }
        }
        if handle.search_peers_now(&self.bundled) {
            tracing::info!("holes {info_hash}: the playing read is stuck, searching for peers now");
            searches.insert(info_hash.to_owned(), now);
            now
        } else {
            // Not live (paused, initializing): nothing searched. Not recorded,
            // so the next tick asks again.
            now
        }
    }

    /// When the latest search round of `info_hash` began, if any.
    fn last_round(&self, info_hash: &str) -> Option<Instant> {
        self.searches.lock().unwrap_or_else(|e| e.into_inner()).get(info_hash).copied()
    }

    fn register(&self, info_hash: &str, role: Role) -> (u64, Arc<Slot>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let slot = Arc::new(Slot {
            info_hash: info_hash.to_owned(),
            role,
            released: AtomicBool::new(false),
            wake: Notify::new(),
        });
        self.readers.lock().unwrap_or_else(|e| e.into_inner()).insert(id, Arc::clone(&slot));
        (id, slot)
    }

    fn unregister(&self, id: u64) {
        self.readers.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    }
}

/// The byte stream under a reader: librqbit's `FileStream` (not nameable
/// outside librqbit, hence the trait object).
trait ByteStream: AsyncRead + AsyncSeek + Send + Unpin {}
impl<T: AsyncRead + AsyncSeek + Send + Unpin> ByteStream for T {}

/// The read parked right now: on which piece, since when, and whether its
/// hole was already reported.
struct Park {
    piece: u32,
    since: Instant,
    reported: bool,
    no_landing_logged: bool,
}

/// A player's (or another reader's) view of one torrent file. See the module
/// doc. Reads and seeks come from one thread at a time, like mpv's.
pub struct PlayerReader {
    stream: Box<dyn ByteStream>,
    handle: Handle,
    hub: Arc<HoleHub>,
    id: u64,
    slot: Arc<Slot>,
    file_idx: usize,
    geometry: Geometry,
    pos: u64,
    park: Option<Park>,
}

impl PlayerReader {
    pub(crate) fn open(hub: &Arc<HoleHub>, handle: &Handle, file_idx: usize, role: Role) -> anyhow::Result<Self> {
        let metadata = handle.metadata.load_full().ok_or_else(|| anyhow::anyhow!("torrent metadata is not resolved"))?;
        let file = metadata
            .file_infos
            .get(file_idx)
            .ok_or_else(|| anyhow::anyhow!("no file {file_idx} in the torrent"))?;
        let geometry = Geometry {
            offset: file.offset_in_torrent,
            len: file.len,
            piece_len: metadata.lengths.default_piece_length() as u64,
        };
        let stream = Arc::clone(handle).stream(file_idx)?;
        let info_hash = handle.info_hash().as_string();
        let (id, slot) = hub.register(&info_hash, role);
        Ok(Self {
            stream: Box::new(stream),
            handle: Arc::clone(handle),
            hub: Arc::clone(hub),
            id,
            slot,
            file_idx,
            geometry,
            pos: 0,
            park: None,
        })
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn len(&self) -> u64 {
        self.geometry.len
    }

    pub fn is_empty(&self) -> bool {
        self.geometry.len == 0
    }

    pub fn position(&self) -> u64 {
        self.pos
    }

    /// Reposition. Ends a release: what the player reads from here on is
    /// waited for again.
    pub async fn seek(&mut self, pos: u64) -> std::io::Result<u64> {
        let at = self.stream.seek(SeekFrom::Start(pos)).await?;
        self.pos = at;
        self.park = None;
        self.slot.released.store(false, Ordering::SeqCst);
        Ok(at)
    }

    /// Step over `n` bytes a [`ReadOutcome::Released`] said are missing, after
    /// the transport handed out a stand-in for them.
    pub async fn advance_released(&mut self, n: usize) -> std::io::Result<()> {
        let to = (self.pos + n as u64).min(self.geometry.len);
        // The FileStream follows, so its piece priority window follows too.
        self.stream.seek(SeekFrom::Start(to)).await?;
        self.pos = to;
        Ok(())
    }

    /// Read at the current position. Parks while the piece under it is
    /// missing (searching and judging as the module doc says) unless the
    /// reader is or gets released.
    pub async fn read(&mut self, buf: &mut [u8]) -> std::io::Result<ReadOutcome> {
        use futures_util::FutureExt;
        if self.pos >= self.geometry.len {
            return Ok(ReadOutcome::Eof);
        }
        if buf.is_empty() {
            return Ok(ReadOutcome::Data(0));
        }
        loop {
            // The piece is there: FileStream answers in this one poll.
            if let Some(read) = self.stream.read(buf).now_or_never() {
                let n = read?;
                self.pos += n as u64;
                self.park = None;
                return Ok(if n == 0 { ReadOutcome::Eof } else { ReadOutcome::Data(n) });
            }
            let piece = self.geometry.piece_at(self.pos);
            if self.slot.released.load(Ordering::SeqCst) {
                let to_piece_end = self.geometry.piece_end(piece) - self.pos;
                return Ok(ReadOutcome::Released((to_piece_end as usize).min(buf.len())));
            }
            if self.park.as_ref().map(|p| p.piece) != Some(piece) {
                self.park = Some(Park { piece, since: Instant::now(), reported: false, no_landing_logged: false });
            }
            self.watch(piece);
            let notified = self.slot.wake.notified();
            tokio::select! {
                read = self.stream.read(buf) => {
                    let n = read?;
                    self.pos += n as u64;
                    self.park = None;
                    return Ok(if n == 0 { ReadOutcome::Eof } else { ReadOutcome::Data(n) });
                }
                () = notified => {}
                () = tokio::time::sleep(WATCH_TICK) => {}
            }
        }
    }

    /// One look at the swarm for the parked piece: search, report a hole.
    fn watch(&mut self, piece: u32) {
        let info_hash = self.slot.info_hash.clone();
        let picture = match self.handle.piece_picture(piece..self.geometry.last_piece() + 1) {
            Ok(p) => p,
            // Paused or initializing: no swarm to judge; the read waits.
            Err(_) => return,
        };
        let park = self.park.as_mut().expect("a parked read has a park");
        let now = Instant::now();
        let clocks = Clocks {
            parked_for: now.duration_since(park.since),
            round_age: self.hub.last_round(&info_hash).map(|at| now.duration_since(at)),
        };
        match judge(&picture, clocks) {
            Judgement::Wait => {}
            Judgement::Search => {
                self.hub.search(&self.handle, &info_hash);
            }
            Judgement::NoLanding => {
                // Still look for peers; nothing to skip to yet.
                self.hub.search(&self.handle, &info_hash);
                if !park.no_landing_logged {
                    park.no_landing_logged = true;
                    tracing::warn!(
                        "holes {info_hash}#{}: piece {piece} is missing and nothing after it is had or advertised \
                         ({} live peers); waiting",
                        self.file_idx,
                        picture.live_peers
                    );
                }
            }
            Judgement::Hole { gap } => {
                if park.reported || self.slot.role != Role::Player {
                    return;
                }
                park.reported = true;
                let event = HoleEvent {
                    reader: self.id,
                    info_hash: info_hash.clone(),
                    file_idx: self.file_idx,
                    at: self.pos,
                    gap_start: self.geometry.piece_start(gap.start),
                    gap_end: self.geometry.piece_start(gap.end),
                    file_len: self.geometry.len,
                    live_peers: picture.live_peers,
                };
                tracing::warn!(
                    "holes {info_hash}#{}: no connected peer has pieces {gap:?} (bytes {}..{} of {}), {} live peers",
                    self.file_idx,
                    event.gap_start,
                    event.gap_end,
                    event.file_len,
                    event.live_peers
                );
                // No subscriber is not an error: nobody to move a player.
                let _ = self.hub.events.send(event);
            }
        }
    }
}

impl Drop for PlayerReader {
    fn drop(&mut self) {
        self.hub.unregister(self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(have: &[bool], holders: &[u32], live_peers: usize, dialing: usize) -> PiecePicture {
        PiecePicture { first: 10, have: have.to_vec(), holders: holders.to_vec(), live_peers, dialing }
    }

    fn settled() -> Clocks {
        Clocks { parked_for: SEARCH_SETTLE, round_age: Some(SEARCH_SETTLE) }
    }

    #[test]
    fn a_piece_some_peer_has_is_never_a_hole() {
        let p = picture(&[false, false], &[1, 0], 3, 0);
        assert_eq!(judge(&p, Clocks { parked_for: Duration::ZERO, round_age: None }), Judgement::Wait);
        assert_eq!(judge(&p, Clocks { parked_for: Duration::from_secs(3600), round_age: Some(Duration::from_secs(3600)) }), Judgement::Search, "slow: look for more peers, never skip");
    }

    #[test]
    fn nobody_has_it_searches_first_and_judges_only_after_the_round_settles() {
        let p = picture(&[false, true], &[0, 0], 1, 0);
        assert_eq!(judge(&p, Clocks { parked_for: Duration::ZERO, round_age: None }), Judgement::Search);
        assert_eq!(judge(&p, Clocks { parked_for: Duration::ZERO, round_age: Some(SEARCH_SETTLE - Duration::from_millis(1)) }), Judgement::Search);
        assert_eq!(judge(&p, settled()), Judgement::Hole { gap: 10..11 });
    }

    #[test]
    fn no_connected_peer_at_all_is_not_a_hole() {
        let p = picture(&[false, true], &[0, 0], 0, 0);
        assert_eq!(judge(&p, Clocks { parked_for: Duration::from_secs(600), round_age: Some(Duration::from_secs(600)) }), Judgement::Search);
    }

    #[test]
    fn peers_still_being_dialed_hold_the_verdict_until_the_patience_runs_out() {
        let p = picture(&[false, true], &[0, 0], 1, 5);
        assert_eq!(judge(&p, settled()), Judgement::Search);
        let late = Clocks { parked_for: SEARCH_SETTLE + DIALS_PATIENCE, round_age: Some(SEARCH_SETTLE + DIALS_PATIENCE) };
        assert_eq!(judge(&p, late), Judgement::Hole { gap: 10..11 });
    }

    #[test]
    fn the_gap_runs_to_the_first_piece_had_or_advertised() {
        // 10, 11, 12 missing and unadvertised; 13 advertised.
        let p = picture(&[false, false, false, false, true], &[0, 0, 0, 2, 0], 2, 0);
        assert_eq!(judge(&p, settled()), Judgement::Hole { gap: 10..13 });
    }

    #[test]
    fn a_gap_to_the_end_of_the_file_has_no_landing() {
        let p = picture(&[false, false], &[0, 0], 2, 0);
        assert_eq!(judge(&p, settled()), Judgement::NoLanding);
    }

    #[test]
    fn geometry_clips_pieces_to_the_file() {
        // A file starting 100 bytes into piece 0 of 1000-byte pieces, 2500 long.
        let g = Geometry { offset: 100, len: 2500, piece_len: 1000 };
        assert_eq!(g.piece_at(0), 0);
        assert_eq!(g.piece_start(0), 0, "the first piece starts before the file: clipped");
        assert_eq!(g.piece_end(0), 900);
        assert_eq!(g.piece_start(1), 900);
        assert_eq!(g.last_piece(), 2);
        assert_eq!(g.piece_end(2), 2500, "the last piece ends at the file's end");
    }
}
