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
//! in the desktop shell and the HTTP stream route in [`crate::stream`]), and
//! for the player's readers only ([`Role::Player`]; any other reader parks
//! like a plain `FileStream`):
//!
//! 1. RELEASE. The embedder releases the player's readers of a torrent
//!    ([`crate::Engine::release_player_reads`]) once the player has queued a
//!    seek that must reopen the stream. A release answers the read that is
//!    parked at that moment ([`ReadOutcome::Released`]), and any read again
//!    at that same offset for [`RELEASE_WINDOW`], so the demuxer thread comes
//!    back and runs the seek; once the reader seeks or moves, or the window
//!    is over, a read waits for its piece again. A reader that is not parked
//!    is not released, and a release never reaches another offset, so a seek
//!    that mpv answers without a stream seek (inside its stream buffer)
//!    cannot carry it to a later read. A read within [`JUMP_GRACE`] of the
//!    reader's last jump (such as MKV's index read on a first seek, which may
//!    span pieces) is released only once that is over: released, it would
//!    cost the player its index. Nothing is written to the cache and no piece is
//!    marked as had: what a released read hands out goes to that reader
//!    only, and the piece downloads normally if a peer with it shows up.
//! 2. LOOK HARDER. While a player's read is parked on a piece no peer is
//!    known to have, the engine asks for a peer search (vendored librqbit,
//!    Change 8): a new DHT lookup, and a first announce to the bundled public
//!    trackers not announced to yet. It never re-announces to a tracker ahead
//!    of the tracker's interval, and never searches a private torrent (it
//!    finds peers on its tracker's schedule only). At most once per
//!    [`MIN_SEARCH_INTERVAL`] per torrent.
//! 3. HOLE VERDICT. A hole is a run of missing pieces no peer is known to
//!    have (no live peer advertises them, no peer librqbit still retries
//!    advertised them when it dropped), judged only after the first search
//!    round that began after the piece became nobody's (the park, or the
//!    last holder going away) has run and had [`SEARCH_SETTLE`] to bring
//!    peers in, with every peer whose pieces are not known yet heard from
//!    (or [`DIALS_PATIENCE`] past, for peers dialed at least once). The
//!    verdict is re-made every [`WATCH_TICK`] while the read stays parked; a
//!    [`HoleEvent`] names the gap at the start of each run of hole verdicts,
//!    and [`crate::Engine::open_hole`] answers whether
//!    it is still one now. The embedder moves the player past it only when
//!    playback is actually stuck there; a read the embedder marked bypassed
//!    (its player answered a seek from its cache into data the read does not
//!    feed, [`crate::Engine::bypass_player_reads`]) is not where playback
//!    waits, and its hole is never reported or open until the player seeks
//!    back into its data ([`crate::Engine::unbypass_player_reads`]). Where a
//!    landing past a hole is stuck, [`crate::Engine::player_hole`] answers
//!    from the park's own verdict only. A piece some peer has (however slow
//!    or choked) is never a hole, nor is anything while no peer with known
//!    pieces is connected ("no peers"), nor a gap that runs to the end of
//!    the file (there is nothing to land on).
//!
//! Known limit: a super-seeding peer reveals its pieces one by one; once it
//! has revealed some, it looks like a peer that has only those. A live peer
//! that has revealed nothing yet counts as not known.

use std::collections::HashMap;
use std::io::SeekFrom;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use librqbit::{PiecePicture, PieceStop};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt};
use tokio::sync::{broadcast, Notify};

use crate::engine::Handle;

/// How often a parked player read re-reads the swarm picture. librqbit has
/// no signal for "a peer's bitfield changed", so the policy polls. One second
/// is an order of magnitude under [`SEARCH_SETTLE`], so polling adds at most
/// a second to any verdict; a picture is one walk of the peer table that
/// stops at the first piece some peer has.
pub const WATCH_TICK: Duration = Duration::from_secs(1);

/// How long a search round's results get before they count. A UDP tracker
/// answers an announce in well under a second; what takes time is a DHT
/// lookup and then dialing, handshaking and receiving the bitfield of what it
/// returns. Measured 2026-12-04 (vendor/README-RILLIO.md, Change 6): on a
/// 600-peer swarm, 40 live peers 8.1 s after the torrent went live; the first
/// byte about 1 s after live. Ten seconds covers that.
pub const SEARCH_SETTLE: Duration = Duration::from_secs(10);

/// How long past [`SEARCH_SETTLE`] the verdict waits for peers whose pieces
/// are not known yet (queued, being dialed, waiting to be redialed, or live
/// with nothing advertised). A dial that is never answered is dropped at the
/// engine's connect timeout (10 s, `PeerConnectionOptions::connect_timeout`),
/// and the dials run 128 at a time, so three connect timeouts lets a few
/// hundred queued addresses be tried. Past it the verdict is made on the
/// peers that are known, less those not dialed even once (they hold it until
/// they are tried): a swarm that keeps feeding dead addresses must not
/// freeze the player forever, which is the bug this module exists for. A
/// peer that advertised the piece when it dropped holds the verdict for as
/// long as librqbit retries it (its backoff gives up after a day), patience
/// or not: a holder that may come back is never a hole. Measured 2026-12-18
/// (tests/torrent_holes.rs): a loopback swarm holds such an unanswered
/// address (this side's own, which a seeder passes on by PEX), so a hole is
/// reported about SEARCH_SETTLE + DIALS_PATIENCE (40 s) after the read parks.
pub const DIALS_PATIENCE: Duration = Duration::from_secs(30);

/// The least time between two searches of one torrent. A search is a DHT
/// lookup (and a first announce to trackers not announced to yet), and a
/// new one ends the previous lookup, so one runs at a time. A verdict needs
/// a search that began after its read parked, so this is also the longest a
/// new park (the viewer seeked back to the same gap) waits for its search:
/// twice SEARCH_SETTLE keeps that wait short while a stuck playhead costs at
/// most three lookups a minute.
pub const MIN_SEARCH_INTERVAL: Duration = Duration::from_secs(20);

/// How long a release holds for reads at the offset it was granted at. A
/// demuxer may read the released offset more than once before it gets back
/// to the queued seek: measured 2026-12-18 (desktop stream_cb
/// `measure_release_arms_on_mkv_and_mp4`), MKV reads it three times in all
/// before it runs the seek, and a release that answered only one read left
/// the second parked with the seek still queued behind it (MP4 seeked after
/// one). With this window a seek past the gap played in 221-231 ms, also
/// with the release 300 ms before the seek, and one back inside mpv's
/// stream buffer played and then parked at the gap again (no end of file
/// anywhere). The demuxer rereads at once, so half a second is a wide margin;
/// it is short so that a seek mpv answers without a stream seek (inside its
/// stream buffer) cannot carry the release far: past it, or once the reader
/// seeks or moves, a read waits for its piece again.
pub const RELEASE_WINDOW: Duration = Duration::from_millis(500);

/// How long after a reader's jump (its open, or a seek that moved it) a seek
/// waits before it releases the reader's parked read. A read soon after a
/// jump is usually the demuxer's own: MKV reads its index
/// (Cues, at the end of the file) on its first seek, and when that read is
/// released mpv drops the index for the whole load and builds one by reading
/// every cluster from the first up to each seek target (on a torrent, every
/// piece in between). Measured 2026-12-18 (desktop hole_skip
/// `measure_a_quick_double_seek_before_the_index_arrived`): a second seek
/// 150 ms after the first released exactly that read, and mpv logged
/// "Expected element 0x1c53bb6b not found" and "creating index until TC
/// 30016000000". A piece some peer has arrives about a second after it is
/// asked for on a live swarm (the measurement behind [`SEARCH_SETTLE`]), so
/// five seconds lets an index read finish on a working swarm, while a seek
/// past a read that cannot finish (its piece is nobody's, or its one peer
/// stalls) still runs within it: the viewer's seek always works. The grace
/// runs from the jump, not from the park, and holds whether or not data
/// flowed since: an index that spans two pieces, the first had and the
/// second not, reads data and then parks, and that read is the index's too
/// (review round 3). A read at a hole while playing is long past its jump
/// and is released at once.
pub const JUMP_GRACE: Duration = Duration::from_secs(5);

/// How many hole events wait for a slow subscriber before the oldest is
/// dropped (the subscriber is told it lagged). A player reports at most one
/// per parked read.
const HOLE_EVENTS_CAPACITY: usize = 32;

/// Who opened a reader. Only the player's readers are watched and released:
/// a released read is answered without the piece, which is right for a read
/// the player is about to abandon for a seek and wrong for anything else (a
/// seek preview, the colour prober, an external player on the HTTP route).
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
    /// file) to the start of the first piece after it that this side has or
    /// a peer is known to have.
    pub gap_start: u64,
    pub gap_end: u64,
    pub file_len: u64,
    /// Live peers with known pieces when the verdict was made; none of them
    /// has the gap.
    pub live_peers: usize,
}

/// What a read gave.
#[derive(Debug, PartialEq, Eq)]
pub enum ReadOutcome {
    /// `n` bytes of the file, from the swarm or the cache.
    Data(usize),
    /// The read was parked and got released: up to `n` bytes (to the end of
    /// that piece, at most the buffer) are NOT there. The reader has not
    /// moved; the transport either hands out a stand-in for them and calls
    /// [`PlayerReader::advance_released`], or fails the read. The next read
    /// waits for its piece again.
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
    /// A hole: pieces `gap` (absolute indices) are missing and no peer is
    /// known to have them; `gap.end` is had or claimed.
    Hole { gap: Range<u32> },
    /// No peer is known to have the piece and nothing after it in the file
    /// is had or claimed: there is no place to land; keep waiting.
    NoLanding,
}

/// The clocks the verdict reads.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Clocks {
    /// How long the read has been parked on this piece with no peer known to
    /// have it (a holder going away starts it again).
    pub parked_for: Duration,
    /// How long ago the first search round that was asked for at or after
    /// the start of `parked_for` was taken up, if one was and it ran (an
    /// older round, or one that found nothing to search with, does not
    /// count).
    pub round: Option<Duration>,
}

/// The policy, pure: `picture` starts at the parked piece and runs at most to
/// the file's last piece.
pub(crate) fn judge(picture: &PiecePicture, clocks: Clocks) -> Judgement {
    if picture.unclaimed == 0 {
        // Had, or some peer has it, or had it and is being redialed: slow,
        // choked or reconnecting, never a hole.
        return Judgement::Wait;
    }
    // Nobody is known to have it. Judge only after a round of our own.
    let Some(round) = clocks.round else {
        return Judgement::Search;
    };
    if clocks.parked_for < SEARCH_SETTLE || round < SEARCH_SETTLE {
        return Judgement::Wait;
    }
    if picture.live_peers == 0 {
        // No peer with known pieces at all: "no peers", not a hole.
        return Judgement::Search;
    }
    if picture.untried_peers > 0 {
        // Never dialed yet (queued behind the dial limit, say): it might
        // have the piece, and the patience below is for dials that were
        // tried. When unsure, do not skip.
        return Judgement::Wait;
    }
    if picture.unknown_peers > 0 && round < SEARCH_SETTLE + DIALS_PATIENCE {
        return Judgement::Wait;
    }
    match picture.stop {
        None => Judgement::NoLanding,
        Some(PieceStop::Had | PieceStop::Claimed) => Judgement::Hole { gap: picture.first..picture.first + picture.unclaimed },
    }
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

/// A player reader's park, as the hub sees it.
#[derive(Debug, Default)]
struct ParkFlags {
    /// Where the read is parked right now.
    at: Option<u64>,
    /// No release before this: [`JUMP_GRACE`] after the reader's last jump
    /// (its open, or a seek that moved it), whether or not data flowed since.
    hold_until: Option<Instant>,
    /// A release: reads at this offset are answered without their piece
    /// until the deadline ([`RELEASE_WINDOW`]), or until the reader seeks or
    /// moves. Granted only to a read parked at that offset.
    released: Option<(u64, Instant)>,
    /// A seek asked for a release that [`JUMP_GRACE`] held back: it is
    /// granted once the park is that old, unless the reader seeks first.
    release_wanted: bool,
    /// The gap, as file offsets, while the latest verdict on this park is a
    /// hole.
    hole: Option<Range<u64>>,
    /// Playback no longer waits on this read: the player answered a seek
    /// from its cache, into data this read does not feed
    /// ([`HoleHub::bypass_player_reads`]). Never reported or skipped as a
    /// hole; still released by a seek. Ends with the park, or when the
    /// player seeks back into the data it feeds
    /// ([`HoleHub::unbypass_player_reads`]).
    bypassed: bool,
    /// How many parks the reader has had: the current one's number while it
    /// is parked (a [`ParkId`]). Never reset.
    parks: u64,
}

/// One park of one player reader: which read a bypass marked, so that only
/// that same park (not a later one of the same reader) is ever unmarked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParkId {
    pub reader: u64,
    /// The reader's park count at that park.
    pub park: u64,
}

/// A player read parked on a gap its own latest verdict calls a hole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParkedHole {
    /// Where the read is parked (file offset).
    pub at: u64,
    /// The gap, as file offsets.
    pub gap: Range<u64>,
}

impl ParkFlags {
    /// A seek wants the parked read released: granted now when the reader's
    /// last jump is [`JUMP_GRACE`] old, otherwise remembered until then.
    /// Whether it was granted now.
    fn ask_release(&mut self, now: Instant) -> bool {
        let Some(at) = self.at else { return false };
        if self.hold_until.is_none_or(|t| now >= t) {
            self.released = Some((at, now + RELEASE_WINDOW));
            self.release_wanted = false;
            true
        } else {
            self.release_wanted = true;
            false
        }
    }

    /// Whether a read at `pos` is released now; drops a release that no
    /// longer applies.
    fn take_release(&mut self, pos: u64) -> bool {
        match self.released {
            Some((at, until)) if at == pos && Instant::now() < until => true,
            _ => {
                self.released = None;
                false
            }
        }
    }
}

/// One registered reader, as the hub sees it.
struct Slot {
    info_hash: String,
    file_idx: usize,
    role: Role,
    park: Mutex<ParkFlags>,
    /// Wakes the reader's park (a release).
    wake: Notify,
}

impl Slot {
    fn park(&self) -> std::sync::MutexGuard<'_, ParkFlags> {
        self.park.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Clears a reader's park when its read returns or is dropped mid-park (a
/// cancelled read, a closed HTTP response). A release outlives it (it ends
/// on its own terms, see [`ParkFlags::released`]).
struct Unparked(Arc<Slot>);

impl Drop for Unparked {
    fn drop(&mut self) {
        let mut park = self.0.park();
        park.at = None;
        park.hold_until = None;
        park.release_wanted = false;
        park.hole = None;
        park.bypassed = false;
    }
}

/// A search asked for.
struct Search {
    asked: Instant,
    /// The request's generation; `None` when it was refused.
    generation: Option<u64>,
}

/// The engine-wide state: who reads what, when each torrent was last
/// searched, and the hole events.
pub(crate) struct HoleHub {
    readers: Mutex<HashMap<u64, Arc<Slot>>>,
    searches: Mutex<HashMap<String, Search>>,
    events: broadcast::Sender<HoleEvent>,
    next_id: AtomicU64,
    /// The public trackers a search adds (the engine's bundled list).
    bundled: Vec<url::Url>,
}

impl HoleHub {
    pub(crate) fn new<S: AsRef<str>>(bundled: &[S]) -> Self {
        let bundled = bundled
            .iter()
            .map(|t| {
                let t = t.as_ref();
                url::Url::parse(t).unwrap_or_else(|e| panic!("bundled tracker {t:?} is not a url: {e}"))
            })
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

    /// Release the parked read of every player reader of `info_hash`, at
    /// once where the reader's last jump is [`JUMP_GRACE`] old, otherwise
    /// once it is; returns how many were released at once.
    pub(crate) fn release_player_reads(&self, info_hash: &str) -> usize {
        let readers = self.readers.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let mut released = 0;
        for slot in readers.values().filter(|s| s.role == Role::Player && s.info_hash == info_hash) {
            let mut park = slot.park();
            let Some(at) = park.at else { continue };
            // Wakes the read either way: to return, or to wait for the grace.
            slot.wake.notify_one();
            if park.ask_release(now) {
                released += 1;
                tracing::debug!("holes {info_hash}: released the player's read parked at byte {at}");
            } else {
                tracing::debug!("holes {info_hash}: the player's read at byte {at} follows a jump; released {JUMP_GRACE:?} after it");
            }
        }
        released
    }

    /// The gap reader `reader` is parked on at `at`, while the verdict on it
    /// is a hole (re-made every [`WATCH_TICK`]); `None` once the read moved
    /// on, got its piece, or the verdict changed.
    pub(crate) fn open_hole(&self, reader: u64, at: u64) -> Option<Range<u64>> {
        let slot = Arc::clone(self.readers.lock().unwrap_or_else(|e| e.into_inner()).get(&reader)?);
        let park = slot.park();
        if park.at != Some(at) || park.bypassed {
            return None;
        }
        park.hole.clone()
    }

    /// The player answered a seek from its cache into data its parked read
    /// of `info_hash` does not feed (review round 3, F1: a seek back into an
    /// older cached range). Playback then stalls at the end of that range,
    /// not at the parked read, so the read's hole must not be skipped from
    /// there: every parked player read of the torrent is marked bypassed
    /// until it returns (or [`Self::unbypass_player_reads`]). Returns the
    /// parks marked.
    pub(crate) fn bypass_player_reads(&self, info_hash: &str) -> Vec<ParkId> {
        let readers = self.readers.lock().unwrap_or_else(|e| e.into_inner());
        let mut bypassed = Vec::new();
        for (&reader, slot) in readers.iter().filter(|(_, s)| s.role == Role::Player && s.info_hash == info_hash) {
            let mut park = slot.park();
            if let Some(at) = park.at {
                park.bypassed = true;
                park.hole = None;
                bypassed.push(ParkId { reader, park: park.parks });
                tracing::info!("holes {info_hash}: playback left the player's read parked at byte {at} (a seek answered from the cache); its hole is not skipped");
            }
        }
        bypassed
    }

    /// The player seeked back, from its cache, into the data the reads of
    /// `parks` feed (review round 4, B6): playback waits on them again, so
    /// they are unmarked, but only if every one of them is still that same
    /// park, still bypassed. Otherwise nothing changes and the answer is
    /// false: a read that returned since may have been followed by one that
    /// feeds other data.
    pub(crate) fn unbypass_player_reads(&self, info_hash: &str, parks: &[ParkId]) -> bool {
        let readers = self.readers.lock().unwrap_or_else(|e| e.into_inner());
        let slots: Option<Vec<&Arc<Slot>>> = parks
            .iter()
            .map(|id| {
                let slot = readers.get(&id.reader).filter(|s| s.role == Role::Player && s.info_hash == info_hash)?;
                let park = slot.park();
                (park.at.is_some() && park.parks == id.park && park.bypassed).then_some(slot)
            })
            .collect();
        let Some(slots) = slots.filter(|s| !s.is_empty()) else { return false };
        for slot in slots {
            slot.park().bypassed = false;
        }
        tracing::info!("holes {info_hash}: playback is back in the data of {} bypassed player read(s); their holes count again", parks.len());
        true
    }

    /// Where the player's read of `info_hash`'s file `file_idx` is parked,
    /// and on which gap, while that park's own latest verdict is a hole
    /// (review round 4, B3: never on a picture alone; the verdict holds for
    /// a peer still to try, a search still settling, and "no peers"). Never a
    /// bypassed read. The newest such reader when there are several.
    pub(crate) fn player_hole(&self, info_hash: &str, file_idx: usize) -> Option<ParkedHole> {
        let readers = self.readers.lock().unwrap_or_else(|e| e.into_inner());
        readers
            .iter()
            .filter(|(_, s)| s.role == Role::Player && s.info_hash == info_hash && s.file_idx == file_idx)
            .filter_map(|(&reader, slot)| {
                let park = slot.park();
                let gap = park.hole.clone().filter(|_| !park.bypassed)?;
                Some((reader, ParkedHole { at: park.at?, gap }))
            })
            .max_by_key(|(reader, _)| *reader)
            .map(|(_, hole)| hole)
    }

    /// Ask for a search of `handle`'s swarm unless one was asked for less
    /// than [`MIN_SEARCH_INTERVAL`] ago.
    fn search(&self, handle: &Handle, info_hash: &str) {
        let now = Instant::now();
        let mut searches = self.searches.lock().unwrap_or_else(|e| e.into_inner());
        if searches.get(info_hash).is_some_and(|s| now.duration_since(s.asked) < MIN_SEARCH_INTERVAL) {
            return;
        }
        let generation = match handle.search_peers_now(&self.bundled) {
            Ok(generation) => {
                tracing::info!("holes {info_hash}: the playing read is stuck, searching for peers (round {generation})");
                Some(generation)
            }
            Err(e) => {
                tracing::warn!("holes {info_hash}: the playing read is stuck and no peer search can run: {e:#}");
                None
            }
        };
        searches.insert(info_hash.to_owned(), Search { asked: now, generation });
    }

    /// When the latest search round of `info_hash` was taken up, if it was
    /// asked for at or after `since` and it ran.
    fn round_since(&self, handle: &Handle, info_hash: &str, since: Instant) -> Option<Instant> {
        let asked = {
            let searches = self.searches.lock().unwrap_or_else(|e| e.into_inner());
            let search = searches.get(info_hash)?;
            if search.asked < since {
                return None;
            }
            search.generation?
        };
        let round = handle.peer_search_round()?;
        (round.generation >= asked && round.ran).then_some(round.at)
    }

    fn register(&self, info_hash: &str, file_idx: usize, role: Role) -> (u64, Arc<Slot>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let slot = Arc::new(Slot {
            info_hash: info_hash.to_owned(),
            file_idx,
            role,
            park: Mutex::new(ParkFlags::default()),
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

/// The read parked right now: on which piece, since when the piece has been
/// nobody's, and whether its hole was already reported.
struct Park {
    piece: u32,
    /// Since when no peer is known to have the piece: the park, or the last
    /// look that saw it had or claimed. A holder that goes away (an incoming
    /// peer that dropped is never redialed) starts the clock again, so the
    /// verdict always rests on a search round asked for after the piece
    /// became nobody's (review round 2).
    nobodys_since: Instant,
    /// When the first search round that counts for this park (asked for at
    /// or after `nobodys_since`, and it ran) was taken up. Kept once seen
    /// while the piece stays nobody's: a later round (no live peer for a
    /// moment, so a search was asked again) adds peers but does not restart
    /// the settle and the patience, or a swarm whose one peer keeps blipping
    /// would never get a verdict. Cleared with `nobodys_since`.
    round: Option<Instant>,
    /// The current run of hole verdicts was reported. Cleared by any other
    /// verdict, so a hole that stops being one (the embedder drops its
    /// report) and becomes one again is reported again.
    reported: bool,
    no_landing_logged: bool,
}

/// What one look at the swarm made of a park.
#[derive(Debug, PartialEq, Eq)]
struct Look {
    judgement: Judgement,
    /// A hole verdict to report now (the first of its run).
    report: bool,
}

impl Park {
    fn new(piece: u32, now: Instant) -> Self {
        Self { piece, nobodys_since: now, round: None, reported: false, no_landing_logged: false }
    }

    /// Fold one swarm picture taken at `now` into the park and judge it.
    /// `round_since(t)`: when the first search round asked for at or after
    /// `t` was taken up, if one was and it ran.
    fn look(&mut self, picture: &PiecePicture, now: Instant, round_since: impl FnOnce(Instant) -> Option<Instant>) -> Look {
        if picture.unclaimed == 0 {
            self.nobodys_since = now;
            self.round = None;
        } else if self.round.is_none() {
            self.round = round_since(self.nobodys_since);
        }
        let clocks = Clocks {
            parked_for: now.saturating_duration_since(self.nobodys_since),
            round: self.round.map(|at| now.saturating_duration_since(at)),
        };
        let judgement = judge(picture, clocks);
        let hole = matches!(judgement, Judgement::Hole { .. });
        let report = hole && !self.reported;
        self.reported = hole;
        Look { judgement, report }
    }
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
    /// When the reader last jumped: its open, or a seek that moved it
    /// ([`JUMP_GRACE`]).
    jumped_at: Instant,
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
        let (id, slot) = hub.register(&info_hash, file_idx, role);
        Ok(Self {
            stream: Box::new(stream),
            handle: Arc::clone(handle),
            hub: Arc::clone(hub),
            id,
            slot,
            file_idx,
            geometry,
            pos: 0,
            jumped_at: Instant::now(),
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

    /// Reposition.
    pub async fn seek(&mut self, pos: u64) -> std::io::Result<u64> {
        let at = self.stream.seek(SeekFrom::Start(pos)).await?;
        if at != self.pos {
            // A jump (a seek to where the reader already is is none).
            self.jumped_at = Instant::now();
        }
        self.pos = at;
        self.park = None;
        // The seek a release was for ran: it ends here (also one still held
        // back by JUMP_GRACE).
        let mut flags = self.slot.park();
        flags.released = None;
        flags.release_wanted = false;
        Ok(at)
    }

    /// Step over `n` bytes a [`ReadOutcome::Released`] said are missing, after
    /// the transport handed out a stand-in for them.
    pub async fn advance_released(&mut self, n: usize) -> std::io::Result<()> {
        let to = (self.pos + n as u64).min(self.geometry.len);
        // The FileStream follows, so its piece priority window follows too.
        self.stream.seek(SeekFrom::Start(to)).await?;
        // The stand-in went out as the stream's data: no jump.
        self.pos = to;
        Ok(())
    }

    fn got(&mut self, n: usize) -> ReadOutcome {
        self.pos += n as u64;
        self.park = None;
        if n == 0 {
            ReadOutcome::Eof
        } else {
            ReadOutcome::Data(n)
        }
    }

    /// Read at the current position. Parks while the piece under it is
    /// missing; a player's read searches and judges while it does (as the
    /// module doc says) and returns early if it is released.
    pub async fn read(&mut self, buf: &mut [u8]) -> std::io::Result<ReadOutcome> {
        use futures_util::FutureExt;
        if self.pos >= self.geometry.len {
            return Ok(ReadOutcome::Eof);
        }
        if buf.is_empty() {
            return Ok(ReadOutcome::Data(0));
        }
        if self.slot.role != Role::Player {
            let n = self.stream.read(buf).await?;
            return Ok(self.got(n));
        }
        // The piece is there: FileStream answers in this one poll.
        if let Some(read) = self.stream.read(buf).now_or_never() {
            return Ok(self.got(read?));
        }
        let _unparked = Unparked(Arc::clone(&self.slot));
        self.slot.park().parks += 1;
        loop {
            let piece = self.geometry.piece_at(self.pos);
            let release_due;
            {
                let now = Instant::now();
                let mut flags = self.slot.park();
                flags.at = Some(self.pos);
                flags.hold_until = Some(self.jumped_at + JUMP_GRACE);
                if flags.release_wanted {
                    flags.ask_release(now);
                }
                // When a held-back release falls due (the loop wakes for it).
                release_due = flags.release_wanted.then_some(flags.hold_until).flatten();
                if flags.take_release(self.pos) {
                    drop(flags);
                    if let Some(park) = &mut self.park {
                        // Waited for again: a later verdict reports again.
                        park.reported = false;
                    }
                    let to_piece_end = self.geometry.piece_end(piece) - self.pos;
                    return Ok(ReadOutcome::Released((to_piece_end as usize).min(buf.len())));
                }
            }
            if self.park.as_ref().map(|p| p.piece) != Some(piece) {
                self.park = Some(Park::new(piece, Instant::now()));
            }
            self.watch(piece);
            let notified = self.slot.wake.notified();
            let tick = Instant::now() + WATCH_TICK;
            let wake_at = release_due.map_or(tick, |due| due.min(tick));
            let read = tokio::select! {
                read = self.stream.read(buf) => Some(read?),
                () = notified => None,
                () = tokio::time::sleep_until(wake_at.into()) => None,
            };
            if let Some(n) = read {
                return Ok(self.got(n));
            }
        }
    }

    /// One look at the swarm for the parked piece: search, judge, report.
    fn watch(&mut self, piece: u32) {
        let info_hash = self.slot.info_hash.clone();
        let verdict = match self.handle.piece_picture(piece..self.geometry.last_piece() + 1) {
            Ok(picture) => {
                let park = self.park.as_mut().expect("a parked read has a park");
                let (hub, handle) = (&self.hub, &self.handle);
                let look = park.look(&picture, Instant::now(), |since| hub.round_since(handle, &info_hash, since));
                Some((look, picture.live_peers))
            }
            // Paused or initializing: no swarm to judge; the read waits.
            Err(_) => None,
        };
        let hole = match &verdict {
            Some((Look { judgement: Judgement::Hole { gap }, .. }, _)) => {
                Some(self.geometry.piece_start(gap.start)..self.geometry.piece_start(gap.end))
            }
            _ => None,
        };
        let bypassed = {
            let mut flags = self.slot.park();
            flags.hole = hole.clone().filter(|_| !flags.bypassed);
            flags.bypassed
        };
        let Some((Look { judgement, report }, live_peers)) = verdict else {
            return;
        };
        let park = self.park.as_mut().expect("a parked read has a park");
        if bypassed {
            // Not reported while bypassed, so the first hole verdict once
            // playback is back on this read is reported (review round 4,
            // B6).
            park.reported = false;
        }
        match judgement {
            Judgement::Wait => {}
            Judgement::Search => self.hub.search(&self.handle, &info_hash),
            Judgement::NoLanding => {
                // Still look for peers; nothing to skip to yet.
                self.hub.search(&self.handle, &info_hash);
                if !park.no_landing_logged {
                    park.no_landing_logged = true;
                    tracing::warn!(
                        "holes {info_hash}#{}: piece {piece} is missing and nothing after it is had or claimed \
                         ({live_peers} live peers); waiting",
                        self.file_idx,
                    );
                }
            }
            Judgement::Hole { gap } => {
                // A bypassed read's hole is not where playback waits.
                if !report || bypassed {
                    return;
                }
                let bytes = hole.expect("a hole verdict has a gap");
                let event = HoleEvent {
                    reader: self.id,
                    info_hash: info_hash.clone(),
                    file_idx: self.file_idx,
                    at: self.pos,
                    gap_start: bytes.start,
                    gap_end: bytes.end,
                    file_len: self.geometry.len,
                    live_peers,
                };
                tracing::warn!(
                    "holes {info_hash}#{}: no peer is known to have pieces {gap:?} (bytes {}..{} of {}), {live_peers} live peers",
                    self.file_idx,
                    event.gap_start,
                    event.gap_end,
                    event.file_len,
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

    /// From piece 10: `unclaimed` pieces nobody is known to have, then
    /// `stop`.
    fn picture(unclaimed: u32, stop: Option<PieceStop>, live_peers: usize, unknown_peers: usize) -> PiecePicture {
        PiecePicture { first: 10, unclaimed, stop, live_peers, unknown_peers, untried_peers: 0 }
    }

    fn clocks(parked_for: Duration, round: Option<Duration>) -> Clocks {
        Clocks { parked_for, round }
    }

    const LONG: Duration = Duration::from_secs(3600);

    #[test]
    fn a_piece_some_peer_has_is_never_a_hole() {
        // The first piece is claimed: a live holder that is slow or chokes
        // us, or a holder that dropped and is being redialed (the vendored
        // picture counts both). Whatever the clocks say.
        let claimed = picture(0, Some(PieceStop::Claimed), 3, 0);
        for c in [clocks(Duration::ZERO, None), clocks(LONG, Some(LONG)), clocks(LONG, None)] {
            assert_eq!(judge(&claimed, c), Judgement::Wait, "{c:?}");
        }
        let had = picture(0, Some(PieceStop::Had), 3, 0);
        assert_eq!(judge(&had, clocks(LONG, Some(LONG))), Judgement::Wait);
    }

    #[test]
    fn nobody_has_it_searches_first_and_judges_only_after_its_own_round_settles() {
        let p = picture(1, Some(PieceStop::Had), 1, 0);
        // No round since the park (a round before it is not counted: the
        // caller passes None), however long the read has been parked.
        assert_eq!(judge(&p, clocks(Duration::ZERO, None)), Judgement::Search);
        assert_eq!(judge(&p, clocks(LONG, None)), Judgement::Search);
        // A round of its own, not settled yet.
        assert_eq!(judge(&p, clocks(SEARCH_SETTLE, Some(SEARCH_SETTLE - Duration::from_millis(1)))), Judgement::Wait);
        assert_eq!(judge(&p, clocks(SEARCH_SETTLE, Some(SEARCH_SETTLE))), Judgement::Hole { gap: 10..11 });
    }

    #[test]
    fn an_old_round_never_settles_a_new_park() {
        // round > parked_for: the round began before the park. The caller
        // never passes one (round_since), and if it did the park's own clock
        // still holds the verdict.
        let p = picture(1, Some(PieceStop::Had), 1, 0);
        assert_eq!(judge(&p, clocks(Duration::from_millis(5), Some(LONG))), Judgement::Wait);
        assert_eq!(judge(&p, clocks(SEARCH_SETTLE - Duration::from_millis(1), Some(LONG))), Judgement::Wait);
    }

    #[test]
    fn no_peer_with_known_pieces_is_not_a_hole() {
        let p = picture(1, Some(PieceStop::Had), 0, 0);
        assert_eq!(judge(&p, clocks(LONG, Some(LONG))), Judgement::Search);
        let only_unknown = picture(1, Some(PieceStop::Had), 0, 4);
        assert_eq!(judge(&only_unknown, clocks(LONG, Some(LONG))), Judgement::Search);
    }

    #[test]
    fn peers_not_heard_from_hold_the_verdict_until_the_patience_runs_out() {
        // Queued, connecting, waiting to be redialed, or live with nothing
        // advertised yet.
        let p = picture(1, Some(PieceStop::Had), 1, 5);
        assert_eq!(judge(&p, clocks(SEARCH_SETTLE, Some(SEARCH_SETTLE))), Judgement::Wait);
        let just_before = SEARCH_SETTLE + DIALS_PATIENCE - Duration::from_millis(1);
        assert_eq!(judge(&p, clocks(just_before, Some(just_before))), Judgement::Wait);
        let late = SEARCH_SETTLE + DIALS_PATIENCE;
        assert_eq!(judge(&p, clocks(late, Some(late))), Judgement::Hole { gap: 10..11 });
    }

    #[test]
    fn a_peer_not_tried_yet_holds_the_verdict_past_the_patience() {
        // Review round 2, N3: past the patience only peers that were tried
        // and failed stop holding the verdict. One never dialed yet (queued
        // behind the dial limit, say) might have the piece.
        let untried = PiecePicture { untried_peers: 1, ..picture(1, Some(PieceStop::Had), 1, 3) };
        assert_eq!(judge(&untried, clocks(LONG, Some(LONG))), Judgement::Wait);
        let all_tried = PiecePicture { untried_peers: 0, ..untried };
        assert_eq!(judge(&all_tried, clocks(LONG, Some(LONG))), Judgement::Hole { gap: 10..11 });
    }

    /// A search asked for at `asked` and taken up at once, as the hub's
    /// `round_since` answers for a park whose clock started at `since`.
    fn one_round(asked: Instant) -> impl Fn(Instant) -> Option<Instant> {
        move |since| (asked >= since).then_some(asked)
    }

    #[test]
    fn a_piece_whose_holder_goes_away_starts_its_clock_again() {
        // Review round 2, N2: a holder (here incoming, never redialed) holds
        // the piece for a long time, slowly, then drops. The piece is
        // nobody's from then on, and that is when its clock starts: a search
        // of its own must be asked and settle before any verdict.
        let t0 = Instant::now();
        let mut park = Park::new(10, t0);
        let nobodys = picture(1, Some(PieceStop::Had), 1, 0);
        let held = picture(0, Some(PieceStop::Claimed), 1, 0);
        let first_search = one_round(t0);
        assert_eq!(park.look(&nobodys, t0, &first_search).judgement, Judgement::Wait, "its round has not settled");
        assert_eq!(park.look(&held, t0 + WATCH_TICK, &first_search).judgement, Judgement::Wait, "a holder showed up");
        assert_eq!(park.look(&held, t0 + LONG, &first_search).judgement, Judgement::Wait, "slow, still held");
        let gone = t0 + LONG + WATCH_TICK;
        assert_eq!(
            park.look(&nobodys, gone, &first_search).judgement,
            Judgement::Search,
            "the holder went: a search older than that does not count"
        );
        let second_search = one_round(gone);
        assert_eq!(park.look(&nobodys, gone + SEARCH_SETTLE - Duration::from_millis(1), &second_search).judgement, Judgement::Wait);
        assert_eq!(park.look(&nobodys, gone + SEARCH_SETTLE, &second_search).judgement, Judgement::Hole { gap: 10..11 });
    }

    #[test]
    fn a_hole_that_stopped_being_one_is_reported_again() {
        // Review round 2, N5: a report the embedder dropped because the
        // verdict changed (the only peer blipped) is sent again once the
        // verdict is a hole again.
        let t0 = Instant::now();
        let mut park = Park::new(10, t0);
        let search = one_round(t0);
        let nobodys = picture(1, Some(PieceStop::Had), 1, 0);
        let settled = t0 + SEARCH_SETTLE;
        assert_eq!(park.look(&nobodys, settled, &search), Look { judgement: Judgement::Hole { gap: 10..11 }, report: true });
        assert_eq!(park.look(&nobodys, settled + WATCH_TICK, &search).report, false, "reported once per run");
        let blip = picture(1, Some(PieceStop::Had), 0, 0);
        assert_eq!(park.look(&blip, settled + WATCH_TICK * 2, &search).judgement, Judgement::Search, "no peer: not a hole");
        assert_eq!(
            park.look(&nobodys, settled + WATCH_TICK * 3, &search),
            Look { judgement: Judgement::Hole { gap: 10..11 }, report: true },
            "a hole again: reported again"
        );
    }

    #[test]
    fn the_gap_runs_to_the_first_piece_had_or_claimed() {
        // 10, 11, 12 unclaimed; 13 claimed by a peer.
        let p = picture(3, Some(PieceStop::Claimed), 2, 0);
        assert_eq!(judge(&p, clocks(SEARCH_SETTLE, Some(SEARCH_SETTLE))), Judgement::Hole { gap: 10..13 });
    }

    #[test]
    fn a_gap_to_the_end_of_the_file_has_no_landing() {
        let p = picture(2, None, 2, 0);
        assert_eq!(judge(&p, clocks(SEARCH_SETTLE, Some(SEARCH_SETTLE))), Judgement::NoLanding);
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
