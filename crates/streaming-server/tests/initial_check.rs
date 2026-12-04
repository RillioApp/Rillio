//! The initial check must not claim data the disk does not hold, and must
//! not hash a torrent it has no data for.
//!
//! On Windows the vendored librqbit 8.1.1 read a file with one `seek_read`
//! and ignored the count (vendor/README-RILLIO.md, Change 4). A short or
//! empty file therefore "read" successfully, with the buffer left as it was.
//! Measured on 2026-12-04: a fresh 2.9 GB stream sat in "initializing" for
//! 5.7-39.8 s while it SHA1-hashed nothing, 75-85% of its time to first byte.
//! The same bug marks a piece as present when its bytes are missing but equal
//! the previous piece's, which these tests use to make it visible.
//!
//! Offline: a session with no DHT, no trackers and no listener; synthetic
//! torrents with real piece hashes.

use std::path::{Path, PathBuf};

use librqbit::{AddTorrent, AddTorrentOptions, Session, SessionOptions};
use librqbit_sha1_wrapper::{ISha1, Sha1};

const PIECE: usize = 16_384;

/// Single-file `.torrent` over `data` (keys in bencode order), real hashes.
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
    let dir = std::env::temp_dir().join(format!("rillio-initial-check-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

/// Adds the torrent over `dir` (where its file may already be) and returns
/// the bytes the initial check found present, once it has finished.
async fn checked_bytes(dir: &Path, torrent: Vec<u8>) -> u64 {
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
    // The gate: initialization (the check) has completed.
    handle.wait_until_initialized().await.unwrap();
    let have = handle.stats().progress_bytes;
    session.stop().await;
    have
}

#[test]
fn the_storage_read_fails_on_a_short_or_empty_file() {
    let dir = fresh_dir("read");
    let open = |name: &str, contents: &[u8]| {
        let p = dir.join(name);
        std::fs::write(&p, contents).unwrap();
        std::fs::File::open(p).unwrap()
    };
    let empty = open("empty", b"");
    let mut buf = [0xAAu8; 16];
    assert!(
        librqbit::storage::filesystem::rillio_pread_exact(&empty, 0, &mut buf).is_err(),
        "a read from a 0-byte file must fail, not leave the buffer looking like data"
    );
    let short = open("short", b"0123456789");
    assert!(
        librqbit::storage::filesystem::rillio_pread_exact(&short, 0, &mut buf).is_err(),
        "10 bytes on disk cannot fill 16"
    );
    let mut crossing = [0u8; 4];
    assert!(
        librqbit::storage::filesystem::rillio_pread_exact(&short, 8, &mut crossing).is_err(),
        "a read crossing the end of the file must fail"
    );
    let mut inside = [0u8; 6];
    librqbit::storage::filesystem::rillio_pread_exact(&short, 2, &mut inside).unwrap();
    assert_eq!(&inside, b"234567");
}

/// The write side (upstream 9.1.0): a positional write that writes less than
/// asked must be continued from where it stopped. The writer here writes at
/// most 3 bytes a call into an in-memory "file"; the loop must end with every
/// byte at its own offset.
#[test]
fn a_short_write_continues_where_it_stopped() {
    let data: Vec<u8> = (0u8..20).collect();
    let mut file = vec![0xEEu8; 32];
    let mut calls = Vec::new();
    librqbit::storage::filesystem::rillio_pwrite_all_with(5, &data, |buf, offset| {
        calls.push((offset, buf.len()));
        let n = buf.len().min(3);
        file[offset as usize..offset as usize + n].copy_from_slice(&buf[..n]);
        Ok(n)
    })
    .unwrap();
    assert_eq!(&file[5..25], &data[..], "every byte at its own offset");
    assert_eq!(&file[..5], &[0xEE; 5], "nothing written before the offset");
    assert_eq!(&file[25..], &[0xEE; 7], "nothing written past the end");
    assert_eq!(calls.first(), Some(&(5, 20)));
    assert_eq!(calls.last(), Some(&(23, 2)), "the last call writes the tail at the end");
    assert_eq!(calls.len(), 7);
}

/// A writer that makes no progress is an error, not an endless loop.
#[test]
fn a_write_of_zero_bytes_is_an_error() {
    let err = librqbit::storage::filesystem::rillio_pwrite_all_with(0, b"abc", |_, _| Ok(0)).unwrap_err();
    let io = err.downcast_ref::<std::io::Error>().expect("an io error");
    assert_eq!(io.kind(), std::io::ErrorKind::WriteZero);
}

/// A fresh torrent whose content is all zeros: nothing is on disk, so the
/// check must find nothing. Before the fix the check "read" every piece of
/// the empty file as the zeroed read buffer and declared the torrent complete.
#[tokio::test]
async fn a_fresh_torrent_has_nothing() {
    let dir = fresh_dir("fresh");
    let data = vec![0u8; 8 * PIECE];
    assert_eq!(checked_bytes(&dir, make_torrent("zeros.bin", &data)).await, 0);
}

/// Real data on disk is still checked and found.
#[tokio::test]
async fn data_on_disk_is_found() {
    let dir = fresh_dir("full");
    let data: Vec<u8> = (0..4 * PIECE).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.join("full.bin"), &data).unwrap();
    assert_eq!(checked_bytes(&dir, make_torrent("full.bin", &data)).await, data.len() as u64);
}

/// A file cut short: only the pieces that exist are present. Pieces 0 and 1
/// are identical, and only piece 0 is on disk; before the fix piece 1
/// "verified" from the stale read buffer.
#[tokio::test]
async fn a_partial_file_has_only_what_exists() {
    let dir = fresh_dir("partial");
    let data = vec![7u8; 2 * PIECE];
    std::fs::write(dir.join("partial.bin"), &data[..PIECE]).unwrap();
    assert_eq!(checked_bytes(&dir, make_torrent("partial.bin", &data)).await, PIECE as u64);
}
