# Vendored crates

## librqbit 8.1.1 (Apache-2.0, https://github.com/ikatson/rqbit)

The published crate, copied from the crates.io package as it is, with the
changes listed below. `[patch.crates-io]` in `crates/streaming-server/Cargo.toml` and in
`apps/desktop/src-tauri/Cargo.toml` points both workspaces at this copy.

### Change 11: the session's keep-alive interval reaches every torrent's peers

`src/torrent_state/mod.rs`, `src/session.rs`, `src/torrent_state/live/mod.rs`.
Ours. 8.1.1 merges `PeerConnectionOptions::keep_alive_interval` into a
torrent's peer options at add and then drops it (`ManagedTorrentOptions`
carried only the connect and read/write timeouts), so every peer
connection kept the 120 s default (upstream main does the same,
2026-12-18). `ManagedTorrentOptions::peer_keep_alive_interval` now carries
it to both the outgoing and the incoming connection.

Why it matters here: the engine drops a connection silent for 60 s
(`PEER_READ_WRITE_TIMEOUT` in `src/engine.rs`), so two engines with
nothing to ask of each other dropped their connection every 60 s, and an
incoming peer dropped that way is never redialed. The engine now sends a
keep-alive every 30 s (`PEER_KEEP_ALIVE`). Test:
`crates/streaming-server/tests/idle_peers_stay_connected.rs` (an idle
connection watched for 90 s: dead with one error before, live after).

Also in `src/peer_connection.rs` (review round 3): the writer waited for
its next message under a fresh `timeout(keep_alive_interval, ..)` each time
round its loop, and a Have the peer does not need (it has the piece) went
round the loop without writing anything, restarting the wait. While pieces
completed more often than the interval, a peer that has them (a seeder we
are not asking anything of) heard nothing at all and dropped us. The
keep-alive is now due an interval after the last write (`sleep_until`),
whatever woke the writer meanwhile. Test:
`crates/streaming-server/tests/keep_alive_under_haves.rs` (a bare peer
that has every piece, while about a piece a second completes from another:
silent 45 s of 45 s before, longest silence 30.0 s after).

### Change 10: a piece completed after its reservation was released is still checked

`src/torrent_state/live/mod.rs` (`write_to_disk`), `src/rillio_probe.rs`.
Ours; upstream main has the same return (read 2026-12-18).

A chunk write passes the steal check (the piece is still this peer's) and
then marks its chunk. If the peer dies in between, Change 9's
`on_peer_died` releases the piece: out of `inflight_pieces`, back to the
queue, chunk bits reset. When the write then marked the chunk that
completed the piece, it found no reservation and returned without checking
the piece. The piece was left with every chunk bit set, not had, not
checked: each later copy of it was "done by someone else, ignoring", so it
never downloaded, and a stream stalled on it for good. Now a completed
piece is always checked; the reservation, if any (another peer may have
taken it in the meantime), is removed as before, and the download time is
counted only when the reservation said when it started.

Seen once in review round 2 as the setup of
`tests/torrent_holes.rs::a_holder_being_redialed_is_never_a_hole` losing
one piece. The probe event `ProbeEvent::ChunkWriteStarting` (emitted after
the steal check, compiled out without the probe feature) lets
`crates/streaming-server/tests/completed_piece_is_checked.rs` hold that
window open: 3 runs of 3 lost the piece before, 3 of 3 pass after.

Also in `src/chunk_tracker.rs` (`mark_piece_downloaded`, review round 3):
the release put the piece back in the download queue, and the late check
marked it had without taking it out, so another peer downloaded it again,
and that copy was counted, timed and announced (Have) a second time. Now a
had piece leaves the queue, `mark_piece_downloaded` says whether the piece
was new, and `write_to_disk` counts and announces only a new one. The same
test checks that no peer downloads the piece again (piece 7 was downloaded
again from the second seeder before, not after).

### Change 9: a dead or finished peer no longer strands a piece (upstream 9.x semantics)

`src/torrent_state/live/mod.rs`, `src/torrent_state/live/peers/mod.rs`.
The behaviour of upstream rqbit 9.x (read on main, 2026-12-18; there the
code moved into `PieceTracker`), ported onto 8.1.1's layout. Three bugs,
all seen together on one loopback swarm (`tests/torrent_holes.rs`, step d)
and all on the path of a torrent stuck on its last pieces:

- `on_peer_died`: a live peer's entries in `inflight_pieces` were left
  behind (only its chunk requests were reset). A streamed piece stayed
  reserved by a dead peer, so no live peer could take it through the
  stream's priority list. Now the dead peer's pieces leave
  `inflight_pieces` and go back to the queue (upstream
  `release_pieces_owned_by`).
- `try_steal_old_slow_piece` took the oldest in-flight piece without
  asking whether the stealing peer has it, and then requested it from
  that peer. A librqbit peer answers a request for a piece it lacks by
  hanging up ("got request for a chunk that is not ready to upload"):
  measured on the loopback swarm, the steal of the stranded piece cost
  the torrent its only other peer. Now it steals only a piece its own
  bitfield shows (upstream `peer_has_piece`). The bitfield is copied
  before the state lock, keeping the lock order Change 1 relies on.
- `task_peer_chunk_requester`: a finished torrent hung up on any peer that
  was not (yet) interested. A leecher sends its bitfield before its
  `interested`, so a librqbit seeder hung up on every leecher, at once,
  and never dialed it again. Now it hangs up only on a peer that is not
  interested AND has every piece (upstream
  `is_peer_not_interested_and_has_full_torrent`).

Before this change step d of `tests/torrent_holes.rs` failed: the full
seeder that dialed in was hung up on at once, and the steal then dropped
the other peer. After it, the missing piece arrives 62 ms after the seeder
starts.

### Change 8: what the swarm holds, and a peer search on demand

`src/torrent_state/mod.rs`, `src/torrent_state/live/mod.rs`,
`src/torrent_state/live/peer/mod.rs`, `src/session.rs`, `src/lib.rs`.
Ours, not an upstream port.

The engine needs two things 8.1.1 does not offer, to tell a hole (a piece
no peer is known to have) from a slow piece, and to look harder for peers
while the player waits on one (`crates/streaming-server/src/holes.rs`):

- `ManagedTorrent::piece_picture(pieces)` -> `PiecePicture`: from the
  first piece of the range, how many pieces in a row are neither had here
  nor claimed by a peer (`unclaimed`), what ends that run (`PieceStop::Had`,
  `PieceStop::Claimed`, or the range's end), how many peers are live with
  known pieces and how many are not known yet. One walk of the peer table
  (`TorrentStateLive::swarm_view`) that scans each bitfield only up to the
  earliest claimed piece found so far, and stops at the first piece had,
  so a parked read pays for its gap, not for the rest of the file.
  Read-only; an error when the torrent is not live.
  - Claimed: a live peer's bitfield has it, or a peer that librqbit will
    redial advertised it the last time it was live (`Peer::last_advertised`,
    set in `on_peer_died` when a retry is scheduled, kept across redials
    that fail, cleared when the peer is no longer needed, gone with the
    peer when its backoff gives up after a day). So a holder that chokes,
    is slow, or keeps dropping and reconnecting is never taken for nobody.
  - Not known yet: live with an empty bitfield (no bitfield yet, or a
    super-seeder that revealed nothing; one that revealed some pieces
    looks like a peer with only those, a known limit), queued, being
    dialed, or an outgoing peer waiting out its backoff. An incoming peer
    that died is never redialed and does not count.
  - Not tried yet (`untried_peers`, a part of the above, added in review
    round 2): queued or being dialed and never failed (librqbit's per-peer
    `errors` is 0). holes.rs waits for these however long it takes; only a
    peer that was tried and failed stops holding the verdict after the
    patience.
- `ManagedTorrent::search_peers_now(extra_trackers) -> Result<u64>`: asks
  the peer adder (`spawn_peer_adder`, which now also selects on
  `peer_search`) for a search and returns the request's generation. It
  fails, and nothing is asked, when the torrent is private, when whether
  it is private is not known (fail closed), when it is not live, or when no
  peer adder runs. A search is NOT a re-announce: the adder starts a new
  DHT lookup (the previous search's lookup ends; each ends after
  `SEARCH_DHT_LOOKUP_SPAN`, two minutes, at the latest) and a first announce to
  those of the extra trackers that no stream of this torrent announces to
  yet (`Session::make_search_rx`); each of those then keeps its own
  interval. Trackers already announced to are left on their schedule, so
  no tracker is announced to ahead of its interval or min interval, and a
  private torrent finds peers on its tracker's schedule only. In the app
  the extras are the bundled public trackers, which every add already
  announces to, so a search is in practice the DHT lookup.
- `ManagedTorrent::peer_search_round()` -> `PeerSearchRound { generation,
  ran, at }`: the adder's answer to the latest request it took up
  (requests that arrive together are run as one, under the latest
  generation). `ran` is false when there was nothing to search with (no
  DHT, no new tracker: logged as a warning). holes.rs counts a round only
  if its generation answers a request made after the read parked and it
  ran, so a search that did not run cannot settle a verdict.

The rate of searches is the caller's (`MIN_SEARCH_INTERVAL` in holes.rs).
Tests: `crates/streaming-server/tests/torrent_holes.rs` (the torrent's own
UDP tracker answers with a 1800 s interval and hears nothing more after the
park; a search tracker hears one first announce; a holder that serves a
corrupt piece and is redialed is never a hole while watched past the
patience).

### Change 7: incoming connections open and close on a live session

`src/rillio_incoming.rs` (new), `src/session.rs`, `src/torrent_state/mod.rs`,
`src/torrent_state/streaming.rs`, `src/torrent_state/live/mod.rs`,
`src/lib.rs`. Ours, not an upstream port.

8.1.1 decided incoming connections once, at `Session` construction: a
`listen_port_range` meant a listener (and, with
`enable_upnp_port_forwarding`, a UPnP forwarder) for the session's whole
life and for every torrent, none meant never. The owner's rule (2026-12-04)
is "reachable only for what is being downloaded, only while it is", which
needs both directions on a running session and a per-torrent scope. Those
two options are now refused at construction (an error naming
`set_incoming`), rather than half-honoured.

Default (owner 2026-12-06): OFF for a user who never chose
(`INCOMING_DEFAULT` in the server's types.rs), offered on the player's
slow-download screen and in Settings. Why: the gain is unmeasured on the
owner's network; Windows Firewall prompts on first use; anyone in the
swarm can connect and download, with upload uncapped. The mechanism below
is unchanged; it runs once the user turns incoming on.

`Session::set_incoming(Some(IncomingConfig) | None, open_for)` moves the
session between two states:

- closed: no listener, no UPnP, no torrent announces a port (trackers get
  port 0, DHT gets no announce);
- open: a listener on the first free port of `IncomingConfig::ports` at
  `IncomingConfig::bind` (port 0 asks the system for any free one), a task
  accepting on it, optionally a UPnP task, and that port announced by the
  torrents in `open_for` only.

An incoming handshake for a torrent outside `open_for` is refused
(`check_incoming_connection`), so the rest of a cache is neither announced
nor served. Asking for the state it is in changes nothing; with the same
config and another `open_for`, only the set changes (no rebind). Opening
binds first and fails with the reason (the state stays closed) if no port
of the range is free. Closing cancels the run's token: the accept task
ends and drops the listener (the port closes at once), the UPnP task
deletes its mapping. Connections already accepted stay up; they end the
usual way.

Re-announce: the session publishes what the torrents hear (`Announced`:
the port and `open_for`) on a watch channel, with `send_if_modified`, so a
pass that changes nothing (a bind failing again every few seconds) wakes
no one. Each torrent reads its port (`Announced::port_for`) from the same
subscription its peer adder will watch (`PortWatch`, at add and unpause),
and builds its peer stream with that port. The peer adder
(`spawn_peer_adder`) wakes on a change and compares the torrent's new port
with the one its stream was built with: equal (another torrent's change)
costs nothing; different replaces the torrent's peer stream
(`make_peer_rx_managed_torrent`, which now takes the port instead of
upstream's "announce the session's port" flag): the new stream announces
the new port to every tracker and starts a DHT search that announces it;
dropping the old one stops its announces. So the swarm hears a new port, or
its absence, at once rather than at the next tracker interval (often 30
minutes), and only the torrents whose port changed re-announce.

Incoming handshakes are bounded (review 2026-12-04, F9): at most
`MAX_PENDING_INCOMING` (the live-peer limit, 128) wait at once across all
torrents, one more is closed on accept; and each waits at most the dial
side's connect timeout (`PeerConnectionOptions::connect_timeout`, 10 s in
the engine and by default) instead of upstream's 60 s read/write timeout.
`add_incoming_peer` now says whether the peer became a live peer, so the
count of accepted peers no longer includes peers dropped at the limit.

File streams: `ManagedTorrent::stream` signals the session each time a
stream opens (`Session::subscribe_streams_opened`), and
`ManagedTorrent::open_streams()` counts the readers librqbit already tracks
for piece priority. The engine reads both to decide what is wanted.

UPnP (`upnp_task`): librqbit-upnp 1.0.0's forwarder only logs and never
ends, so this keeps its discovery and its numbers (a 60 s lease renewed at
half of it, a 10 s search) and adds a status a UI can show:
`Searching`, `Mapped { gateway }`, `NoRouter`, `Refused { reason }` (the
router's SOAP error), `Off`. Each change is logged once; none is an error
to the user. With no router mapped it searches again every 60 s. Every
request to a router is bounded by `UPNP_REQUEST_TIMEOUT` (the search's
10 s), so a router that never answers cannot keep a closed run's task
alive. Statuses carry the run's generation, so a late answer from a closed
run cannot describe the current one. Known edge: a closing run's
DeletePortMapping (bounded at 3 s) can land after a new run on the same
port has mapped it; the new run's next renewal (at most 30 s later) maps it
again.

`Session::incoming_status()` (port, UPnP status, incoming peers taken as
live peers since start, handshakes pending now) and `subscribe_incoming()`
are what the engine and its tests read.

Who decides: the engine (`incoming_wanted`, `Engine::wanted_now` and
`Engine::apply_incoming` in `src/engine.rs`). Tests: `tests/incoming.rs`
(two engines on loopback: the port opens for a reader, data crosses a
connection the engine accepted, the port closes when the torrent finishes;
a restored download nobody reads keeps it closed, a reader or a pin opens
it; only the wanted torrent is announced and a handshake for another is
refused; a bind that keeps failing wakes no torrent; a user's "off", a
damaged settings file and a proxy keep it closed; a local UDP tracker hears
the real port, then port 0 when closed, then the new port when reopened,
each at once) and `tests/incoming_flood.rs` (one connection past the
pending bound is closed on accept; a silent connection is closed at the
handshake deadline).

### Change 6: a dial in flight does not hold a live-peer slot

`src/torrent_state/live/mod.rs`. Ours, not an upstream port.

8.1.1 took one of a torrent's 128 live-peer permits (`peer_semaphore`)
before dialing and kept it until the attempt ended. Measured 2026-12-04
(swarm probe, `.claude/journal-read/stream-speed`): 13-15% of dialed
peers ever finish the handshake, and a dead one holds its permit for
10 s (the connect timeout, or a filter that accepts every SYN and then
says nothing until the handshake times out). On a 600-peer swarm the
permits sat at 0 with hundreds of peers queued while live peers were
far below 128.

Now there are two stages, each with its own bound:

- dial: `dial_semaphore`, `MAX_DIALS_IN_FLIGHT` (= `MAX_LIVE_PEERS`,
  128) attempts per torrent, held from the dial to the handshake. The
  adder waits for a free live slot first (acquire and drop), so it does
  not dial while the torrent is full.
- live: `peer_semaphore`, `MAX_LIVE_PEERS` (128, 8.1.1's own number),
  taken with `try_acquire` in `on_handshake` for an outgoing peer. If
  the slots filled while it was dialing, the connection is refused
  ("the live-peer limit is reached") and ends like any failed handshake
  (librqbit's usual retry backoff). The dial permit is released at the handshake.

Both permits live on the `PeerHandler` and are released when it drops.
connect() itself still runs off the async workers, bounded by Change 2's
dial slots. An incoming peer takes a live permit when it is handed over
(`try_acquire`, dropped when none is free; unchanged) and never a dial
permit.

Measured (3 reps each, interleaved, 3 MiB/s cap, tail read on), from
the torrent going live: on ubuntu-26.04 (about 600 peers seen) the live
peers peak at 128 instead of 78-104, and 40 live peers arrive in 8.1 s
instead of 11.0 s (80 in 13.7 s instead of 31.4 s; one rep of each
never reached 80). Time to first byte (about 1 s after live) and to
the first 10 MiB do not change: the cap and the first unchoked peers
bound them. On a 22-peer swarm (tos) nothing changes. Test:
`tests/dial_permits.rs` (holds every dial, gates on the dial permits
handed out: each finds all 128 live slots free, the 128th leaves 0).

### Change 5: data files are sparse on Windows (upstream bd62a3213ddc, ced42663a422)

`src/storage/filesystem/sparse.rs` (new): `FSCTL_SET_SPARSE` through
`DeviceIoControl` (`windows-sys` 0.61, a Windows-only dependency in
`Cargo.toml`). `opened_file.rs`: `OpenedFile::mark_sparse_once`, tried
once per handle. `fs.rs` calls it before `set_len` in `ensure_file_length`
and before the first `pwrite_all`. This is upstream's "windows: set files
as sparse" (bd62a3213ddc, 2025-06-10). It includes ced42663a422's lesson:
upstream first called the mark INSIDE a `debug!` argument, so with debug
logging off the file was never marked. Here the call is a statement of
its own, and a refusal (FAT32/exFAT have no sparse files) is logged once
at warn. The mark is made under the file's write lock and the "tried" flag
set only after it, as upstream does; claiming the flag first let a second
writer go ahead before the file was sparse.

Why: `set_len` on a non-sparse file only moves the end of file. The first
write far into the file makes NTFS zero-fill everything below it,
synchronously, and no piece of that file verifies until it finishes. The
stream route's tail prefetch writes the last 8 MiB on every fresh stream.
Measured 2026-12-04: live -> first byte 15.8-22.9 s on 2.9-3.3 GB files
(QLC SATA) against 0.5-1.9 s without the tail write; one 16 KiB write at
2.5 GiB took 23.6 s non-sparse, 0.04 s sparse (NVMe: 1.9-2.1 s vs 0.6 ms).

Consequences checked:
- A file from an older version (sized without the flag) is converted on
  its next `set_len`/write. Measured on NTFS: marking an existing
  preallocated file keeps its data and also skips the zero-fill
  (`tests/sparse_files.rs` pins both).
- Running out of space now fails a WRITE (`os error 112`), not the
  sizing. It did before as well: a failed `set_len` was only a warning
  (`initializing.rs`), and the write failure reaches `stats.error` the same
  way, so the player's disk-full message still applies. What changes is
  that space is no longer reserved up front, so another program can take it
  while a stream runs.
- Nothing in Rillio reads a file's size as "bytes we have": `/cache/list`,
  `/cache/files` and the cache-cap sweeper use piece have-bytes. Windows
  Explorer shows the full length as Size and the real allocation as "Size
  on disk".
- Non-Windows: no change (the calls are `cfg(windows)`).

### Change 4: a short read is an error on Windows (upstream f39a27a2252b)

`src/storage/filesystem/fs.rs`, `pread_exact` on Windows now goes through
`pread_exact_windows`, which loops until the buffer is full and treats a
0-byte read (end of file) as `UnexpectedEof`. This is upstream's own fix,
"fix windows pread_exact (#625)", commit f39a27a2252b (2026-08-15, in 9.0.0),
ported onto 8.1.1's code layout. `rillio_pread_exact` (hidden, re-exported
from `storage::filesystem`) is the same call, exposed so the contract can be
tested from `crates/streaming-server/tests/initial_check.rs`.

Why: the published code called `seek_read` once and ignored the count. A
short or empty file "read" successfully, with the buffer left as it was:
- the initial check of a fresh torrent (every file 0 bytes) SHA1-hashed
  every piece of the WHOLE torrent instead of skipping the empty files.
  Measured 2026-12-04 (.claude/journal-read/stream-speed): 2.9 GB in 9.7 s
  median [5.7-39.8], 4.7 GB in 12.2 s [7.6-17.7], 75-85% of a fresh
  stream's time to first byte;
- a missing piece whose bytes equal the previous piece's "verified" from the
  stale buffer, and an all-zero torrent was declared complete with nothing
  on disk (both pinned by the test above);
- fastresume validation, which drops a bitfield only on a read ERROR, could
  not notice a data file that had been deleted and recreated empty.

The write side had the mirror bug, fixed upstream in 9.1.0 and ported the
same way: `pwrite_all` on Windows looped `remaining -= seek_write(buf,
offset)` without advancing either, so a short write wrote the buffer's head
again at the same offset and the tail never. It now goes through
`rillio_pwrite_all_with` (hidden, re-exported from `storage::filesystem`),
which advances both and treats 0 bytes written as `WriteZero`; pinned by
`crates/streaming-server/tests/initial_check.rs` with a writer that writes
short on purpose.

### Change 3: measurement hooks (compiled out of the app)

`src/rillio_probe.rs` (new, `pub mod rillio_probe` in `src/lib.rs`): a
process-wide event sink and `emit(|| ...)` calls at the points that tell
where a stream's peers and seconds go: where a peer address came from
(`session.rs` make_peer_rx: DHT, tracker, initial; `live/mod.rs`: PEX,
incoming), the live-peer permit wait, the dial slot wait and connect()
duration (`stream_connect.rs`), TCP connected, handshake, choke/unchoke and
death with its error.

All of it is behind the `rillio-probe` cargo feature (`Cargo.toml`), which
the streaming server's `probe` feature turns on and only
`examples/swarm_probe.rs` and `tests/dial_permits.rs` require. Without it
`install` does not exist, `emit` is an empty inline function and
`bind_ip()` returns `None` without reading anything.

With the feature, `rillio_probe::bind_ip()` reads `RILLIO_PROBE_BIND_IP`
once; when set, peer dials and the DHT socket bind that source address (the
"direct" arm that compared dialing through a tunnel with dialing past it).

`SessionOptions::dht_listen_ip` (new, `None` = upstream's all interfaces):
the address the non-persistent DHT socket binds. The engine passes the
address it receives incoming peers on, so a local-only engine (every test)
binds the DHT to loopback. The probe's bind, when set, wins.

### Change 2: outgoing dials do not issue `connect()` from a runtime worker

`src/stream_connect.rs`, `StreamConnector::connect` now goes through
`dial_off_the_workers`: the first poll of tokio's connect future, the one that
issues the non-blocking `connect()` system call, runs on the blocking pool
(bounded by `DIAL_SLOTS`, a quarter of the pool); the future is then awaited
on the worker as before. `src/lib.rs` re-exports `stream_connect::test_hooks`
as `rillio_test_hooks` (hidden), which lets a test hold every dial the way a
filter does.

Why: a kernel socket filter can hold that call. Measured on a user's machine
(2026-10-13, AdGuard's socket driver `adgnetworksockdrv` with its service
running): 20,007 ms for an address nobody answers, then `WSAEWOULDBLOCK`;
0.1 ms with the service stopped. tokio issues the call from whichever worker
polls the future, a live torrent dials up to 128 peers, most of them dead, so
all 28 workers of the runtime were parked inside the kernel
(`Wait:Executive`, CPU near zero). `/heartbeat` took up to 10 s or never
answered, and in the desktop shell, where the engine shared Tauri's runtime,
every window command waited too.

`tests/held_connect.rs` fails (a timer 48 s late on a two-worker runtime) if
the call goes back onto the workers; `tests/live_dial.rs` pins that a dial
still reaches a listening peer with a handshake.

What this does NOT do, and what was tried (same machine, same day, the
service running): a thread inside the held call cannot be got out of it.
`CancelSynchronousIo`, `CancelIoEx` and closing the socket from another thread
all left it held its full 20 s. An overlapped `ConnectEx` is held exactly the
same (20,004 to 20,016 ms before it returns "pending", on a completion port,
with an event, blocking or non-blocking socket), so switching the call buys
nothing; a build that did so was measured and reverted. And a process does not
finish exiting while it has threads in the call (8 held dials: gone 20,088 ms
after `ExitProcess`). So with such a filter the dials still occupy pool
threads (at most `DIAL_SLOTS`) and the process can still take up to 20 s to
disappear after it exits; what the change guarantees is that the runtime's
workers are never among the held threads.

### Change 1: the selection deadlock

`src/torrent_state/live/mod.rs`, `TorrentStateLive::update_only_files`: the
live-state write lock is released before the peer table is walked.

Upstream held the lock across `reconnect_all_not_needed_peers` (a DashMap
`iter_mut`, which takes every shard's write lock in turn). Peer handlers take
the same two locks in the opposite order: `PeerHandler::on_peer_died` holds the
peer's table entry and then calls `is_finished_and_no_active_streams`, which
takes the live-state lock. A file-selection change racing a dying peer
connection deadlocked, permanently, with the torrent's state lock held: every
later request for that torrent's state blocked behind it.

In Rillio a selection change is "play another episode of a season pack" or the
next-episode preload, and connections die constantly in a real swarm, so this
was reachable in ordinary use (since v0.1.45, the first release to change the
selection of a live torrent). It surfaced as a hung CI test on Linux; the
stacks of the two threads and the regression test are in
`tests/selection_vs_peer_churn.rs`.

### Keeping it honest

- Do not edit anything else in this copy. If another fix is needed, add it to
  this file with the same care.
- When upgrading librqbit, check whether upstream still holds the lock there.
  If it does not, drop the vendored copy and the two `[patch]` sections.
- `tests/selection_vs_peer_churn.rs` fails within a minute if the lock order
  comes back.
