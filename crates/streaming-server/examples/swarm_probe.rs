//! Stream-speed measurement harness: an Engine built exactly as the app
//! builds it, the stream route's add path, a sequential reader standing in
//! for the player, and the vendored librqbit's probe events (README-RILLIO,
//! Change 3) written as JSONL. A developer tool, never run by tests or CI;
//! it joins real swarms, so point it at legal torrents only.
//! Method and analysis scripts: .claude/journal-read/stream-speed/.
//!
//! swarm_probe run --out DIR --cache DIR --label L --deadline S --window S
//!     --torrent IH[:IDX|:largest][+tr=URL...]  (repeatable; run in order, one session)
//!     [--honor-tr] [--fast-mode-at S] [--profile soft|ultra] [--first-mib N]
//! swarm_probe trackers --out FILE --ih IH --tr URL...
//! swarm_probe trproof --out FILE --cache DIR
//!
//! Environment the app itself reads (set by the runner): RILLIO_DOWNLOAD_LIMIT_KBPS,
//! RILLIO_UPLOAD_LIMIT_KBPS, RILLIO_TORRENT_LISTEN. Measurement-only:
//! RILLIO_PROBE_BIND_IP (direct arm: dials leave by that address's route),
//! PROBE_TAIL (also read the file's last 8 MiB at start, as the stream
//! route's tail prefetch does), PROBE_LOG (tracing filter).

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Context;
use librqbit::rillio_probe::{PeerSource, ProbeEvent};
use rillio_streaming_server::engine::{BtProfile, Engine, FileRef};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

static T0: OnceLock<Instant> = OnceLock::new();
fn ms() -> u64 {
    T0.get_or_init(Instant::now).elapsed().as_millis() as u64
}

type Out = Arc<Mutex<std::io::BufWriter<std::fs::File>>>;

fn write_line(out: &Out, v: serde_json::Value) {
    let mut g = out.lock().unwrap();
    let _ = writeln!(g, "{v}");
}

fn source_name(s: PeerSource) -> &'static str {
    match s {
        PeerSource::Dht => "dht",
        PeerSource::Tracker => "tracker",
        PeerSource::Initial => "initial",
        PeerSource::Pex => "pex",
        PeerSource::Incoming => "incoming",
    }
}

fn event_json(e: &ProbeEvent) -> serde_json::Value {
    let t = ms();
    match e {
        ProbeEvent::Discovered { info_hash, addr, source } => {
            json!({"t":t,"ev":"disc","ih":info_hash.as_string(),"addr":addr.to_string(),"src":source_name(*source)})
        }
        ProbeEvent::PermitAcquired { info_hash, addr, waited, available_after, live_available } => json!({"t":t,"ev":"permit","ih":info_hash.as_string(),"addr":addr.to_string(),"wait_ms":waited.as_millis() as u64,"avail":available_after,"live_avail":live_available}),
        ProbeEvent::DialSyscall { addr, slot_wait, syscall, slots_available_after } => json!({"t":t,"ev":"syscall","addr":addr.to_string(),"slot_wait_ms":slot_wait.as_millis() as u64,"syscall_us":syscall.as_micros() as u64,"slots_avail":slots_available_after}),
        ProbeEvent::TcpConnected { info_hash, addr, elapsed } => json!({"t":t,"ev":"tcp","ih":info_hash.as_string(),"addr":addr.to_string(),"ms":elapsed.as_millis() as u64}),
        ProbeEvent::Handshaked { info_hash, addr, incoming } => json!({"t":t,"ev":"hs","ih":info_hash.as_string(),"addr":addr.to_string(),"incoming":incoming}),
        ProbeEvent::Unchoked { info_hash, addr } => json!({"t":t,"ev":"unchoke","ih":info_hash.as_string(),"addr":addr.to_string()}),
        ProbeEvent::Choked { info_hash, addr } => json!({"t":t,"ev":"choke","ih":info_hash.as_string(),"addr":addr.to_string()}),
        ProbeEvent::Died { info_hash, addr, incoming, error, fetched_bytes } => json!({"t":t,"ev":"died","ih":info_hash.as_string(),"addr":addr.to_string(),"incoming":incoming,"err":error,"fetched":fetched_bytes}),
    }
}

struct Args {
    rest: Vec<String>,
}
impl Args {
    fn get(&self, k: &str) -> Option<String> {
        self.rest.iter().position(|a| a == k).and_then(|i| self.rest.get(i + 1).cloned())
    }
    fn all(&self, k: &str) -> Vec<String> {
        let mut v = Vec::new();
        let mut i = 0;
        while i < self.rest.len() {
            if self.rest[i] == k {
                if let Some(x) = self.rest.get(i + 1) {
                    v.push(x.clone());
                }
                i += 2;
            } else {
                i += 1;
            }
        }
        v
    }
    fn has(&self, k: &str) -> bool {
        self.rest.iter().any(|a| a == k)
    }
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    ms();
    let argv: Vec<String> = std::env::args().collect();
    let cmd = argv.get(1).cloned().unwrap_or_default();
    let args = Args { rest: argv[2..].to_vec() };
    match cmd.as_str() {
        "run" => run(args).await,
        "trackers" => trackers(args).await,
        "trproof" => trproof(args).await,
        _ => anyhow::bail!("usage: run | trackers | trproof"),
    }
}

// ---------------------------------------------------------------------------
// run
// ---------------------------------------------------------------------------

struct TorrentSpec {
    ih: String,
    idx: Option<usize>,
    trackers: Vec<String>,
}

fn parse_spec(s: &str) -> TorrentSpec {
    let mut parts = s.split('+');
    let head = parts.next().unwrap();
    let trackers = parts.filter_map(|p| p.strip_prefix("tr=").map(str::to_owned)).collect();
    let (ih, idx) = match head.split_once(':') {
        Some((ih, "largest")) => (ih.to_owned(), None),
        Some((ih, i)) => (ih.to_owned(), Some(i.parse().unwrap())),
        None => (head.to_owned(), None),
    };
    TorrentSpec { ih: ih.to_lowercase(), idx, trackers }
}

async fn run(args: Args) -> anyhow::Result<()> {
    let out_dir = PathBuf::from(args.get("--out").context("--out")?);
    let cache = PathBuf::from(args.get("--cache").context("--cache")?);
    let label = args.get("--label").unwrap_or_default();
    let deadline = Duration::from_secs(args.get("--deadline").map(|s| s.parse().unwrap()).unwrap_or(180));
    let window = Duration::from_secs(args.get("--window").map(|s| s.parse().unwrap()).unwrap_or(30));
    let first_mib: u64 = args.get("--first-mib").map(|s| s.parse().unwrap()).unwrap_or(10);
    let honor_tr = args.has("--honor-tr");
    let fast_mode_at = args.get("--fast-mode-at").map(|s| Duration::from_secs(s.parse().unwrap()));
    let specs: Vec<TorrentSpec> = args.all("--torrent").iter().map(|s| parse_spec(s)).collect();
    std::fs::create_dir_all(&out_dir)?;

    // librqbit/upnp log lines into a file beside the events.
    {
        let log = std::fs::File::create(out_dir.join("tracing.log"))?;
        let filter = tracing_subscriber::EnvFilter::new(
            std::env::var("PROBE_LOG").unwrap_or_else(|_| "warn,librqbit_upnp=debug,librqbit::upnp_server_adapter=debug,librqbit::session=info".into()),
        );
        tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(Mutex::new(log)).init();
    }

    let events: Out = Arc::new(Mutex::new(std::io::BufWriter::new(std::fs::File::create(out_dir.join("events.jsonl"))?)));
    {
        let ev = events.clone();
        librqbit::rillio_probe::install(move |e| write_line(&ev, event_json(&e)));
    }
    let samples: Out = Arc::new(Mutex::new(std::io::BufWriter::new(std::fs::File::create(out_dir.join("samples.jsonl"))?)));

    write_line(&events, json!({"t":ms(),"ev":"meta","label":label,"honor_tr":honor_tr,
        "env":{"down":std::env::var("RILLIO_DOWNLOAD_LIMIT_KBPS").ok(),"up":std::env::var("RILLIO_UPLOAD_LIMIT_KBPS").ok(),
        "listen":std::env::var("RILLIO_TORRENT_LISTEN").ok(),"bind":std::env::var("RILLIO_PROBE_BIND_IP").ok()}}));

    std::fs::create_dir_all(&cache)?;
    let t_engine = ms();
    let engine = Engine::new(cache.clone()).await?;
    write_line(&events, json!({"t":ms(),"ev":"engine_up","took_ms":ms()-t_engine,"listen_port":engine.session().tcp_listen_port()}));
    if let Some(p) = args.get("--profile") {
        let profile = match p.as_str() {
            // The web's "soft" profile (useStreamingOptions TORRENT_PROFILES.soft).
            "soft" => BtProfile { max_connections: 35, handshake_timeout: 20_000, request_timeout: 4_000, download_speed_soft_limit: 1_677_721.6, download_speed_hard_limit: 1_677_721.6, min_peers_for_stable: 5 },
            _ => BtProfile::ULTRA_FAST,
        };
        engine.apply_bt_profile(profile);
        write_line(&events, json!({"t":ms(),"ev":"profile","name":p}));
    }

    // 1 s sampler over the whole session.
    let stop_sampler = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let engine = engine.clone();
        let samples = samples.clone();
        let stop = stop_sampler.clone();
        tokio::spawn(async move {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let dht = engine.session().get_dht().map(|d| serde_json::to_value(d.stats()).unwrap_or_default());
                let torrents: Vec<serde_json::Value> = engine
                    .all()
                    .iter()
                    .map(|h| {
                        let st = h.stats();
                        json!({"ih":h.info_hash().as_string(),"stats":serde_json::to_value(&st).unwrap_or_default()})
                    })
                    .collect();
                write_line(&samples, json!({"t":ms(),"dht":dht,"torrents":torrents}));
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
    }

    for (n, spec) in specs.iter().enumerate() {
        probe_one(&engine, spec, n, honor_tr, deadline, window, first_mib, fast_mode_at, &events).await;
    }

    stop_sampler.store(true, std::sync::atomic::Ordering::Relaxed);
    events.lock().unwrap().flush()?;
    samples.lock().unwrap().flush()?;
    engine.session().stop().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    write_line(&events, json!({"t":ms(),"ev":"end"}));
    events.lock().unwrap().flush()?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn probe_one(
    engine: &Engine,
    spec: &TorrentSpec,
    n: usize,
    honor_tr: bool,
    deadline: Duration,
    window: Duration,
    first_mib: u64,
    fast_mode_at: Option<Duration>,
    events: &Out,
) {
    let ih = spec.ih.clone();
    let start = Instant::now();
    write_line(events, json!({"t":ms(),"ev":"add_start","ih":ih,"n":n,"honor_tr":honor_tr,"trackers":spec.trackers}));

    // Watch for registration (metadata in hand) and Live without touching the add.
    {
        let engine = engine.clone();
        let events = events.clone();
        let ih = ih.clone();
        tokio::spawn(async move {
            let mut registered = false;
            let until = Instant::now() + Duration::from_secs(600);
            while Instant::now() < until {
                if let Some(h) = engine.get(&ih) {
                    if !registered {
                        registered = true;
                        write_line(&events, json!({"t":ms(),"ev":"registered","ih":ih}));
                    }
                    if matches!(h.stats().state, librqbit::TorrentStatsState::Live) {
                        write_line(&events, json!({"t":ms(),"ev":"live","ih":ih}));
                        return;
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
    }

    if let Some(at) = fast_mode_at {
        let engine = engine.clone();
        let events = events.clone();
        tokio::spawn(async move {
            tokio::time::sleep(at).await;
            // Exactly what the button's UpdateSettings ends in (routes -> apply_bt_profile).
            engine.apply_bt_profile(BtProfile::ULTRA_FAST);
            write_line(&events, json!({"t":ms(),"ev":"fast_mode"}));
        });
    }

    let largest = |files: &[rillio_streaming_server::types::File]| -> Option<usize> {
        files.iter().enumerate().max_by_key(|(_, f)| f.length).map(|(i, _)| i)
    };
    let add = async {
        if honor_tr && !spec.trackers.is_empty() {
            // What /create does with peerSearch tracker sources: the trackers ride in the magnet.
            let mut magnet = format!("magnet:?xt=urn:btih:{ih}");
            for t in &spec.trackers {
                magnet.push_str("&tr=");
                magnet.extend(form_urlencoded::byte_serialize(t.as_bytes()));
            }
            let pick_files;
            let decide = |files: &[rillio_streaming_server::types::File]| -> anyhow::Result<Vec<usize>> {
                Ok(vec![largest(files).context("no files")?])
            };
            let pick = match spec.idx {
                Some(i) => {
                    pick_files = vec![i];
                    rillio_streaming_server::engine::Pick::Files(pick_files)
                }
                None => rillio_streaming_server::engine::Pick::Decide(&decide),
            };
            engine.add_magnet(&magnet, pick).await?;
        }
        // The stream route's own call (a bare infohash + the defaults).
        let file_ref = match spec.idx {
            Some(i) => FileRef::Index(i),
            None => FileRef::Resolve(&largest),
        };
        engine.get_or_create_for_file(&ih, file_ref).await
    };
    let added = tokio::time::timeout(deadline, add).await;
    let (handle, idx) = match added {
        Ok(Ok(x)) => x,
        Ok(Err(e)) => {
            write_line(events, json!({"t":ms(),"ev":"add_failed","ih":ih,"err":format!("{e:#}")}));
            return;
        }
        Err(_) => {
            write_line(events, json!({"t":ms(),"ev":"add_timeout","ih":ih}));
            return;
        }
    };
    let files = Engine::files(&handle);
    write_line(events, json!({"t":ms(),"ev":"added","ih":ih,"idx":idx,"file_len":files[idx].length,"file":files[idx].path,"nfiles":files.len()}));

    // The stream route's tail prefetch (stream.rs spawn_tail_prefetch/warm_tail):
    // the last 8 MiB of a file larger than 16 MiB, read alongside the front.
    if std::env::var("PROBE_TAIL").is_ok() {
        const TAIL: u64 = 8 * 1024 * 1024;
        let len = files[idx].length;
        if len > TAIL * 2 {
            let handle = handle.clone();
            let events = events.clone();
            let ih = ih.clone();
            tokio::spawn(async move {
                write_line(&events, json!({"t":ms(),"ev":"tail_start","ih":ih}));
                let Ok(mut fs) = handle.stream(idx) else { return };
                if fs.seek(std::io::SeekFrom::Start(len - TAIL)).await.is_err() {
                    return;
                }
                let mut buf = vec![0u8; 256 * 1024];
                let mut read = 0u64;
                let mut first = true;
                while read < TAIL {
                    match fs.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(k) => {
                            if first {
                                first = false;
                                write_line(&events, json!({"t":ms(),"ev":"tail_first_byte","ih":ih}));
                            }
                            read += k as u64
                        }
                    }
                }
                write_line(&events, json!({"t":ms(),"ev":"tail_done","ih":ih,"read":read}));
            });
        }
    }

    // The player: a sequential reader from offset 0.
    let mut first_byte = None;
    let mut first_target = None;
    let mut window_end = None;
    let mut read_total: u64 = 0;
    let target = first_mib * 1024 * 1024;
    match handle.clone().stream(idx) {
        Ok(mut fs) => {
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                let left = match window_end {
                    Some(end) => end,
                    None => start + deadline,
                };
                let now = Instant::now();
                if now >= left || now >= start + deadline + window {
                    break;
                }
                match tokio::time::timeout(left - now, fs.read(&mut buf)).await {
                    Ok(Ok(0)) => {
                        write_line(events, json!({"t":ms(),"ev":"eof","ih":ih,"read":read_total}));
                        break;
                    }
                    Ok(Ok(k)) => {
                        read_total += k as u64;
                        if first_byte.is_none() {
                            first_byte = Some(ms());
                            write_line(events, json!({"t":ms(),"ev":"first_byte","ih":ih}));
                        }
                        if first_target.is_none() && read_total >= target {
                            first_target = Some(ms());
                            window_end = Some(Instant::now() + window);
                            write_line(events, json!({"t":ms(),"ev":"first_target","ih":ih,"mib":first_mib}));
                        }
                    }
                    Ok(Err(e)) => {
                        write_line(events, json!({"t":ms(),"ev":"read_err","ih":ih,"err":e.to_string()}));
                        break;
                    }
                    Err(_) => break,
                }
            }
        }
        Err(e) => write_line(events, json!({"t":ms(),"ev":"stream_err","ih":ih,"err":format!("{e:#}")})),
    }
    write_line(events, json!({"t":ms(),"ev":"read_done","ih":ih,"read":read_total}));

    // Final per-peer table (dead ones included).
    if let Some(live) = handle.live() {
        let filter = serde_json::from_str(r#"{"state":"All"}"#).unwrap();
        let snap = live.per_peer_stats_snapshot(filter);
        write_line(events, json!({"t":ms(),"ev":"peer_table","ih":ih,"peers":serde_json::to_value(&snap).unwrap_or_default()}));
    }
    // Stop this torrent's traffic before the next one (the warm-DHT torrent).
    match engine.remove(&ih).await {
        Ok(_) => write_line(events, json!({"t":ms(),"ev":"removed","ih":ih})),
        Err(e) => write_line(events, json!({"t":ms(),"ev":"remove_failed","ih":ih,"err":format!("{e:#}")})),
    }
}

// ---------------------------------------------------------------------------
// trackers: one direct announce per tracker (BEP 15 UDP / BEP 3 HTTP),
// left=0 (what a metadata-resolution announce sends) and left>0, port 0.
// ---------------------------------------------------------------------------

async fn udp_announce(url: &url::Url, ih: [u8; 20], peer_id: [u8; 20], left: u64) -> anyhow::Result<(u32, u32, Vec<SocketAddr>, u64)> {
    let host = url.host_str().context("host")?;
    let port = url.port().context("port")?;
    let started = Instant::now();
    let addr = tokio::net::lookup_host((host, port)).await?.find(|a| a.is_ipv4()).context("no v4 address")?;
    let sock = tokio::net::UdpSocket::bind("0.0.0.0:0").await?;
    sock.connect(addr).await?;
    let tid: u32 = rand_u32();
    let mut req = Vec::new();
    req.extend_from_slice(&0x41727101980u64.to_be_bytes());
    req.extend_from_slice(&0u32.to_be_bytes());
    req.extend_from_slice(&tid.to_be_bytes());
    sock.send(&req).await?;
    let mut buf = vec![0u8; 8192];
    let n = tokio::time::timeout(Duration::from_secs(10), sock.recv(&mut buf)).await.context("connect timeout 10 s")??;
    anyhow::ensure!(n >= 16 && buf[0..4] == 0u32.to_be_bytes(), "bad connect response");
    let conn_id = &buf[8..16].to_vec();
    let tid2 = rand_u32();
    let mut a = Vec::new();
    a.extend_from_slice(conn_id);
    a.extend_from_slice(&1u32.to_be_bytes());
    a.extend_from_slice(&tid2.to_be_bytes());
    a.extend_from_slice(&ih);
    a.extend_from_slice(&peer_id);
    a.extend_from_slice(&0u64.to_be_bytes()); // downloaded
    a.extend_from_slice(&left.to_be_bytes());
    a.extend_from_slice(&0u64.to_be_bytes()); // uploaded
    a.extend_from_slice(&2u32.to_be_bytes()); // started
    a.extend_from_slice(&0u32.to_be_bytes()); // ip
    a.extend_from_slice(&rand_u32().to_be_bytes()); // key
    a.extend_from_slice(&(-1i32).to_be_bytes()); // num_want
    a.extend_from_slice(&0u16.to_be_bytes()); // port 0, as Rillio announces with listen off
    sock.send(&a).await?;
    let n = tokio::time::timeout(Duration::from_secs(10), sock.recv(&mut buf)).await.context("announce timeout 10 s")??;
    anyhow::ensure!(n >= 20, "short announce response ({n} bytes): {:?}", String::from_utf8_lossy(&buf[8..n]));
    let action = u32::from_be_bytes(buf[0..4].try_into().unwrap());
    anyhow::ensure!(action == 1, "tracker error: {}", String::from_utf8_lossy(&buf[8..n]));
    let leechers = u32::from_be_bytes(buf[12..16].try_into().unwrap());
    let seeders = u32::from_be_bytes(buf[16..20].try_into().unwrap());
    let peers = buf[20..n]
        .chunks_exact(6)
        .map(|c| SocketAddr::from(([c[0], c[1], c[2], c[3]], u16::from_be_bytes([c[4], c[5]]))))
        .collect();
    Ok((seeders, leechers, peers, started.elapsed().as_millis() as u64))
}

fn bencode_int(body: &[u8], key: &str) -> Option<i64> {
    let k = format!("{}:{}i", key.len(), key);
    let pos = body.windows(k.len()).position(|w| w == k.as_bytes())? + k.len();
    let end = body[pos..].iter().position(|&b| b == b'e')? + pos;
    std::str::from_utf8(&body[pos..end]).ok()?.parse().ok()
}

async fn http_announce(url: &url::Url, ih: [u8; 20], peer_id: [u8; 20], left: u64) -> anyhow::Result<(u32, u32, Vec<SocketAddr>, u64)> {
    let started = Instant::now();
    let enc = |b: &[u8]| b.iter().map(|x| format!("%{x:02X}")).collect::<String>();
    let mut u = url.clone();
    let q = format!("info_hash={}&peer_id={}&port=0&uploaded=0&downloaded=0&left={left}&compact=1&event=started&numwant=200", enc(&ih), enc(&peer_id));
    u.set_query(Some(&q));
    let client = reqwest::Client::builder().timeout(Duration::from_secs(15)).build()?;
    let body = client.get(u).send().await?.bytes().await?;
    if let Some(p) = body.windows(14).position(|w| w == b"failure reason") {
        anyhow::bail!("tracker failure: {}", String::from_utf8_lossy(&body[p..body.len().min(p + 120)]));
    }
    let seeders = bencode_int(&body, "complete").unwrap_or(-1) as u32;
    let leechers = bencode_int(&body, "incomplete").unwrap_or(-1) as u32;
    let mut peers = Vec::new();
    if let Some(p) = body.windows(7).position(|w| w == b"5:peers") {
        let rest = &body[p + 7..];
        if let Some(colon) = rest.iter().position(|&b| b == b':') {
            if let Ok(len) = std::str::from_utf8(&rest[..colon]).unwrap_or("x").parse::<usize>() {
                let data = &rest[colon + 1..(colon + 1 + len).min(rest.len())];
                peers = data
                    .chunks_exact(6)
                    .map(|c| SocketAddr::from(([c[0], c[1], c[2], c[3]], u16::from_be_bytes([c[4], c[5]]))))
                    .collect();
            }
        }
    }
    Ok((seeders, leechers, peers, started.elapsed().as_millis() as u64))
}

fn rand_u32() -> u32 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(Instant::now().elapsed().as_nanos() ^ (ms() as u128));
    h.finish() as u32
}

async fn trackers(args: Args) -> anyhow::Result<()> {
    let out = PathBuf::from(args.get("--out").context("--out")?);
    let ih_hex = args.get("--ih").context("--ih")?;
    let mut ih = [0u8; 20];
    hex::decode_to_slice(&ih_hex, &mut ih)?;
    let peer_id = librqbit::generate_peer_id(b"-rQ0811-").0;
    let mut f = std::fs::File::create(&out)?;
    let mut tasks = Vec::new();
    for tr in args.all("--tr") {
        for left in [0u64, 1 << 30] {
            let tr = tr.clone();
            tasks.push(tokio::spawn(async move {
                let url = match url::Url::parse(&tr) {
                    Ok(u) => u,
                    Err(e) => return json!({"tracker":tr,"left":left,"err":e.to_string()}),
                };
                let r = match url.scheme() {
                    "udp" => udp_announce(&url, ih, peer_id, left).await,
                    "http" | "https" => http_announce(&url, ih, peer_id, left).await,
                    s => Err(anyhow::anyhow!("unsupported scheme {s}")),
                };
                match r {
                    Ok((s, l, peers, took)) => json!({"tracker":tr,"left":left,"seeders":s,"leechers":l,"npeers":peers.len(),"peers":peers.iter().map(|p| p.to_string()).collect::<Vec<_>>(),"ms":took}),
                    Err(e) => json!({"tracker":tr,"left":left,"err":format!("{e:#}")}),
                }
            }));
        }
    }
    for t in tasks {
        let v = t.await?;
        writeln!(f, "{v}")?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// trproof: does `?tr=` on the stream route reach the engine? Through the real
// router, against local UDP "trackers" that only record what they receive.
// ---------------------------------------------------------------------------

async fn trproof(args: Args) -> anyhow::Result<()> {
    use tower::ServiceExt;
    let out = PathBuf::from(args.get("--out").context("--out")?);
    let cache = PathBuf::from(args.get("--cache").context("--cache")?);
    std::fs::create_dir_all(&cache)?;
    let mut f = std::fs::File::create(&out)?;

    let stream_tracker = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
    let create_tracker = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
    let sp = stream_tracker.local_addr()?.port();
    let cp = create_tracker.local_addr()?.port();
    writeln!(f, "stream-route tracker 127.0.0.1:{sp}, /create tracker 127.0.0.1:{cp}")?;

    let engine = Engine::new(cache.clone()).await?;
    let router = rillio_streaming_server::router(rillio_streaming_server::Config::local(cache.clone()), engine.clone());

    // Two random infohashes nobody serves (metadata will never resolve; we only
    // watch which tracker gets an announce).
    let ih1 = format!("{:08x}{:08x}{:08x}{:08x}{:08x}", rand_u32(), rand_u32(), rand_u32(), rand_u32(), rand_u32());
    let ih2 = format!("{:08x}{:08x}{:08x}{:08x}{:08x}", rand_u32(), rand_u32(), rand_u32(), rand_u32(), rand_u32());

    // 1) The stream route, exactly as the core builds it for an addon stream with sources.
    let tr = format!("udp://127.0.0.1:{sp}/announce");
    let enc: String = form_urlencoded::byte_serialize(tr.as_bytes()).collect();
    let uri = format!("/{ih1}/0?tr={enc}");
    writeln!(f, "GET {uri}")?;
    let r1 = router.clone();
    let req1 = axum::http::Request::builder().uri(uri).body(axum::body::Body::empty())?;
    let stream_req = tokio::spawn(async move { r1.oneshot(req1).await.map(|r| r.status()) });

    // 2) /create with peerSearch, as stremio-video's createTorrent sends it.
    let body = json!({"torrent":{"infoHash":ih2},"peerSearch":{"sources":[format!("dht:{ih2}"),format!("tracker:udp://127.0.0.1:{cp}/announce")],"min":40,"max":200},"guessFileIdx":{}});
    let r2 = router.clone();
    let req2 = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/{ih2}/create"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))?;
    let create_req = tokio::spawn(async move { r2.oneshot(req2).await.map(|r| r.status()) });

    let mut buf = [0u8; 2048];
    let wait = Duration::from_secs(20);
    let s = tokio::time::timeout(wait, stream_tracker.recv_from(&mut buf)).await;
    writeln!(f, "stream-route tracker within {wait:?}: {}", match &s { Ok(Ok((n, from))) => format!("RECEIVED {n} bytes from {from} (first 16: {:02x?})", &buf[..(*n).min(16)]), Ok(Err(e)) => format!("error {e}"), Err(_) => "NOTHING".into() })?;
    let c = tokio::time::timeout(wait, create_tracker.recv_from(&mut buf)).await;
    writeln!(f, "/create tracker within {wait:?}: {}", match &c { Ok(Ok((n, from))) => format!("RECEIVED {n} bytes from {from} (first 16: {:02x?})", &buf[..(*n).min(16)]), Ok(Err(e)) => format!("error {e}"), Err(_) => "NOTHING".into() })?;
    stream_req.abort();
    create_req.abort();
    engine.session().stop().await;
    Ok(())
}
