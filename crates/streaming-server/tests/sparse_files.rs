//! Data files are sparse on Windows (vendor/README-RILLIO.md, Change 5).
//!
//! A non-sparse file sized with set_len makes NTFS zero-fill everything below
//! the first write far into it, synchronously, and no piece of that file
//! verifies until it is done. The stream route's tail prefetch writes the
//! last 8 MiB first, so every fresh stream paid it. Measured 2026-12-04:
//! 15.8-22.9 s from live to first byte on 2.9-3.3 GB files (QLC SATA), 0.5-1.9 s
//! without the tail write; a single write at 2.5 GiB took 23.6 s non-sparse
//! and 0.04 s sparse.
//!
//! Offline: a session with no DHT, no trackers, no listener.

#![cfg(windows)]

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use librqbit::{AddTorrent, AddTorrentOptions, Session, SessionOptions};
use librqbit_sha1_wrapper::{ISha1, Sha1};

const PIECE: usize = 16_384;
/// winnt.h FILE_ATTRIBUTE_SPARSE_FILE.
const FILE_ATTRIBUTE_SPARSE_FILE: u32 = 0x200;

fn make_torrent(name: &str, data: &[u8]) -> Vec<u8> {
    let mut info = Vec::new();
    info.extend_from_slice(format!("d6:lengthi{}e", data.len()).as_bytes());
    info.extend_from_slice(format!("4:name{}:{name}", name.len()).as_bytes());
    info.extend_from_slice(format!("12:piece lengthi{PIECE}e").as_bytes());
    let n = data.len().div_ceil(PIECE);
    info.extend_from_slice(format!("6:pieces{}:", n * 20).as_bytes());
    for chunk in data.chunks(PIECE) {
        let mut h = Sha1::new();
        h.update(chunk);
        info.extend_from_slice(&h.finish());
    }
    info.extend_from_slice(b"e");
    let mut t = b"d4:info".to_vec();
    t.extend_from_slice(&info);
    t.extend_from_slice(b"e");
    t
}

/// A directory of this process's own (the pid keeps parallel runs apart),
/// removed when the test ends.
struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fresh_dir(tag: &str) -> Scratch {
    let dir = std::env::temp_dir().join(format!("rillio-sparse-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

/// Adds the torrent over `dir`, waits for initialization (check + sizing)
/// and returns the bytes found present.
async fn add_and_initialize(dir: &Path, torrent: Vec<u8>) -> u64 {
    let session = Session::new_with_opts(
        dir.to_owned(),
        SessionOptions {
            disable_dht: true,
            disable_dht_persistence: true,
            persistence: None,
            listen_port_range: None,
            enable_upnp_port_forwarding: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let handle = session
        .add_torrent(
            AddTorrent::from_bytes(torrent),
            Some(AddTorrentOptions {
                overwrite: true,
                paused: true,
                output_folder: Some(dir.to_str().unwrap().to_owned()),
                ..Default::default()
            }),
        )
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    handle.wait_until_initialized().await.unwrap();
    let have = handle.stats().progress_bytes;
    session.stop().await;
    have
}

fn is_sparse(path: &Path) -> bool {
    std::fs::metadata(path).unwrap().file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE != 0
}

#[tokio::test]
async fn a_new_data_file_is_sized_sparse() {
    let dir = fresh_dir("new");
    let data = vec![3u8; 64 * PIECE];
    assert_eq!(add_and_initialize(&dir, make_torrent("new.bin", &data)).await, 0);
    let file = dir.join("new.bin");
    assert_eq!(std::fs::metadata(&file).unwrap().len(), data.len() as u64, "sized to the full length");
    assert!(is_sparse(&file), "sized without reserving (and later zero-filling) the whole length");
}

/// A file an older version preallocated without the flag: its data is
/// found as before and the file becomes sparse (measured on NTFS: marking an
/// existing preallocated file keeps its data and skips the zero-fill too).
#[tokio::test]
async fn an_old_preallocated_file_keeps_its_data_and_becomes_sparse() {
    let dir = fresh_dir("old");
    let data: Vec<u8> = (0..64 * PIECE).map(|i| (i % 253) as u8).collect();
    let file = dir.join("old.bin");
    {
        let f = std::fs::File::create(&file).unwrap();
        f.set_len(data.len() as u64).unwrap();
        use std::os::windows::fs::FileExt;
        f.seek_write(&data[..PIECE], 0).unwrap();
    }
    assert!(!is_sparse(&file), "precondition: the old way, not sparse");
    assert_eq!(add_and_initialize(&dir, make_torrent("old.bin", &data)).await, PIECE as u64);
    assert!(is_sparse(&file));
    assert_eq!(std::fs::read(&file).unwrap()[..PIECE], data[..PIECE], "existing data untouched");
}
