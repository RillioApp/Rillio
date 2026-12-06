//! The colour store over the wire: `POST /colour/lookup`, the `colour` field
//! of `/cache/list`, and a remembered kind outliving its cache entry.

use std::net::SocketAddr;

use rillio_streaming_server::colour::{self, ColourKind, ColourRecord, Evidence};
use rillio_streaming_server::{router, Config, Engine};
use serde_json::{json, Value};

/// Minimal single-file `.torrent` (bencode), one piece.
fn make_torrent(name: &str, len: u64) -> Vec<u8> {
    let mut t = Vec::new();
    t.extend_from_slice(format!("d4:infod6:lengthi{len}e4:name{}:{name}12:piece lengthi{len}e6:pieces20:", name.len()).as_bytes());
    t.extend_from_slice(&[0u8; 20]);
    t.extend_from_slice(b"ee");
    t
}

async fn spawn(tag: &str) -> (String, reqwest::Client, Engine) {
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    // Unique per run: two runs at once (or a stale dir) never share a store.
    let dir = std::env::temp_dir().join(format!("rillio-colour-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let engine = Engine::new(dir.clone()).await.unwrap();
    let app = router(Config::local(dir), engine.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, reqwest::Client::new(), engine)
}

async fn add(c: &reqwest::Client, base: &str, blob: Vec<u8>) -> String {
    let hex: String = blob.iter().map(|b| format!("{b:02x}")).collect();
    let created: Value = c.post(format!("{base}/create")).json(&json!({ "blob": hex })).send().await.unwrap().json().await.unwrap();
    created["infoHash"].as_str().expect("create returns an infoHash").to_owned()
}

async fn lookup(c: &reqwest::Client, base: &str, keys: Value) -> (u16, Value) {
    let resp = c.post(format!("{base}/colour/lookup")).json(&json!({ "keys": keys })).send().await.unwrap();
    (resp.status().as_u16(), resp.json().await.unwrap())
}

fn measured_dv() -> ColourRecord {
    ColourRecord { kind: ColourKind::DolbyVision, dv_profile: Some(8), source: Evidence::Measured, at: 1, facts: None }
}

#[tokio::test]
async fn a_remembered_kind_is_listed_and_outlives_its_cache_entry() {
    let (base, c, engine) = spawn("outlives").await;
    let ih = add(&c, &base, make_torrent("movie.mkv", 4096)).await;
    let keys = [colour::key(&ih, 0).unwrap(), colour::key(&ih, -1).unwrap()];
    engine.colour().record(&keys, measured_dv()).unwrap();

    let list: Vec<Value> = c.get(format!("{base}/cache/list")).send().await.unwrap().json().await.unwrap();
    assert_eq!(list[0]["colour"], json!({ "kind": "dv", "dvProfile": 8, "source": "measured", "at": 1 }));

    let removed = c.post(format!("{base}/{ih}/remove")).send().await.unwrap();
    assert!(removed.status().is_success(), "remove answered {}", removed.status());
    let list: Vec<Value> = c.get(format!("{base}/cache/list")).send().await.unwrap().json().await.unwrap();
    assert!(list.is_empty(), "the cache entry is gone");

    let (status, found) = lookup(&c, &base, json!(keys)).await;
    assert_eq!(status, 200);
    assert_eq!(found[&keys[0]]["kind"], "dv", "removing the download must not forget what it was: {found}");
    assert_eq!(found[&keys[1]]["kind"], "dv", "the no-index alias answers too");
}

#[tokio::test]
async fn an_unknown_file_is_absent_and_a_malformed_key_is_refused() {
    let (base, c, _engine) = spawn("lookup-shapes").await;
    let (status, found) = lookup(&c, &base, json!(["0123456789abcdef0123456789abcdef01234567/0"])).await;
    assert_eq!((status, found), (200, json!({})), "nothing remembered is no entry, never a guess");
    for bad in [json!(["https://cdn.example.com/a.mkv"]), json!(["0123/0"]), json!(["0123456789abcdef0123456789abcdef01234567/-2"])] {
        let (status, body) = lookup(&c, &base, bad.clone()).await;
        assert_eq!(status, 400, "{bad} was accepted: {body}");
        assert!(body["error"].is_string());
    }
    let too_many: Vec<String> = (0..=colour::MAX_ENTRIES).map(|i| format!("{:040x}/0", i)).collect();
    assert_eq!(lookup(&c, &base, json!(too_many)).await.0, 400);
}

#[tokio::test]
async fn the_probe_setting_is_off_until_posted_and_merges_alone() {
    let (base, c, engine) = spawn("probe-setting").await;
    let settings: Value = c.get(format!("{base}/torrent-settings")).send().await.unwrap().json().await.unwrap();
    assert_eq!(settings["probeColour"], false);
    let streaming_mode = settings["streamingMode"].clone();
    assert!(!engine.probing_enabled());
    let posted = c.post(format!("{base}/torrent-settings")).json(&json!({ "probeColour": true })).send().await.unwrap();
    assert!(posted.status().is_success());
    let settings: Value = c.get(format!("{base}/torrent-settings")).send().await.unwrap().json().await.unwrap();
    assert_eq!(settings["probeColour"], true);
    assert_eq!(settings["streamingMode"], streaming_mode, "a one-field post must not reset the others");
    assert!(engine.probing_enabled(), "the engine reads the change at once");
}
