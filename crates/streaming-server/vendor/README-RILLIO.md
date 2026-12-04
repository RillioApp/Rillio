# Vendored crates

## librqbit 8.1.1 (Apache-2.0, https://github.com/ikatson/rqbit)

The published crate, copied from the crates.io package as it is, with the
changes listed below. `[patch.crates-io]` in `crates/streaming-server/Cargo.toml` and in
`apps/desktop/src-tauri/Cargo.toml` points both workspaces at this copy.

### Change 7: incoming connections open and close on a live session

`src/rillio_incoming.rs` (new), `src/session.rs`, `src/torrent_state/mod.rs`,
`src/lib.rs`. Ours, not an upstream port.

8.1.1 decided incoming connections once, at `Session` construction: a
`listen_port_range` meant a listener (and, with
`enable_upnp_port_forwarding`, a UPnP forwarder) for the session's whole
life, none meant never. The owner's rule (2026-12-04) is "reachable only
while a torrent is downloading", which needs both directions on a running
session.

`Session::set_incoming(Some(IncomingConfig) | None)` moves the session
between two states:

- closed: no listener, no UPnP, the announced port is none (trackers get
  port 0, DHT gets no announce);
- open: a listener on the first free port of `IncomingConfig::ports` at
  `IncomingConfig::bind`, a task accepting on it, optionally a UPnP task,
  and that port announced.

Asking for the state it is in changes nothing. Opening binds first and
fails with the reason (the state stays closed) if no port of the range is
free. Closing cancels the run's token: the accept task ends and drops the
listener (the port closes at once), the UPnP task deletes its mapping.
Connections already accepted stay up; they end the usual way.

Re-announce: the session publishes the announced port on a watch channel
(`IncomingState`), each torrent subscribes BEFORE its peer stream is built
(add and unpause), and the peer adder (`spawn_peer_adder`) selects on it. A
change replaces the torrent's peer stream (`make_peer_rx_managed_torrent`):
the new stream announces the new port to every tracker and starts a DHT
search that announces it; dropping the old one stops its announces. So the
swarm hears a new port, or its absence, at once rather than at the next
tracker interval (often 30 minutes).

UPnP (`upnp_task`): librqbit-upnp 1.0.0's forwarder only logs and never
ends, so this keeps its discovery and its numbers (a 60 s lease renewed at
half of it, a 10 s search) and adds a status a UI can show:
`Searching`, `Mapped { gateway }`, `NoRouter`, `Refused { reason }` (the
router's SOAP error), `Off`. Each change is logged once; none is an error
to the user. With no router mapped it searches again every 60 s. Statuses
carry the run's generation, so a late answer from a closed run cannot
describe the current one. Known edge: a closing run's DeletePortMapping
(bounded at 3 s) can land after a new run on the same port has mapped it;
the new run's next renewal (at most 30 s later) maps it again.

`Session::incoming_status()` (port, UPnP status, incoming connections
handed to a torrent since start) and `subscribe_incoming_port()` are what
the engine and its tests read. A port range in `SessionOptions` still works
as before (the constructor calls `set_incoming` with it), so an embedder
that never calls `set_incoming` sees 8.1.1's behaviour.

Who decides: the engine (`incoming_wanted` and `Engine::apply_incoming` in
`src/engine.rs`). Tests: `tests/incoming.rs` (two engines on loopback: the
port opens for a download, data crosses a connection the engine accepted,
the port closes when idle; a user's "off" and a proxy keep it closed; a
local UDP tracker hears the real port, then port 0 when closed, then the
new port when reopened, each at once).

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
at warn.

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

### Change 3: measurement hooks (inert in the app)

`src/rillio_probe.rs` (new, `pub mod rillio_probe` in `src/lib.rs`): a
process-wide event sink and `emit(|| ...)` calls at the points that tell
where a stream's peers and seconds go: where a peer address came from
(`session.rs` make_peer_rx: DHT, tracker, initial; `live/mod.rs`: PEX,
incoming), the live-peer permit wait, the dial slot wait and connect()
duration (`stream_connect.rs`), TCP connected, handshake, choke/unchoke and
death with its error. With no sink installed each call is one atomic load;
only `crates/streaming-server/examples/swarm_probe.rs` installs one.

`rillio_probe::bind_ip()` reads `RILLIO_PROBE_BIND_IP` once; when set, peer
dials and the DHT socket bind that source address (the "direct" arm that
compared dialing through a tunnel with dialing past it). Unset in the app,
so nothing binds.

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
