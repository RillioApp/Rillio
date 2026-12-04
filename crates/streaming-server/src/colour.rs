//! The colour store: what colour format a torrent file IS (SDR, HDR10,
//! HDR10+, HLG, Dolby Vision), as learnt from the file itself, remembered per
//! file so the stream picker and the Cache window can use it before the next
//! play.
//!
//! Two kinds of evidence land here, both classified by the shell from what
//! libmpv reports for the file's frames (`video-params`, the track's Dolby
//! Vision profile): MEASURED while the user played it, and PROBED by the
//! opt-in prober before playing. Measured is the stronger of the two and is
//! never replaced by a probe. The release name is NOT stored: it is the web's
//! weakest evidence and it is always at hand (common/colourKind.js).
//!
//! Why here, in the streaming server's cache root:
//! - the key is the torrent file (infohash + file index), which this crate
//!   owns, and the web reaches it through the same IPC/HTTP router as
//!   everything else about the cache;
//! - it is NOT one of the per-torrent sidecars: those are cleared when a
//!   torrent is removed, and streaming mode removes every watched torrent an
//!   hour later. The point of remembering is to outlive the bytes;
//! - it is NOT the WebView's Local Storage, which is the user's only copy of
//!   their profile (two wipe incidents). A corrupt colour store must not be
//!   able to touch that, and nothing here is profile data: it is a cache of
//!   facts about files, re-learnt by playing them.
//!
//! Failure is loud and contained: a store that cannot be read (corrupt JSON,
//! a version this build does not know, an unreadable file) is logged as an
//! error, every lookup answers that error (the route turns it into a 500 the
//! web logs), nothing is written over the file (it stays for inspection),
//! and nothing else in the server depends on it: the cache list and playback
//! run on without colour answers.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// Filename of the store, under the cache root.
pub const COLOUR_FILE: &str = "colour-kinds.json";

/// The on-disk format's version. A file of any other version is refused as
/// unreadable (loudly), never half-read.
const FORMAT_VERSION: u32 = 1;

/// How many files the store remembers; past it the oldest record goes.
///
/// Derived from what one record costs and what it is for. A record is about
/// 90 bytes of JSON and the whole file is rewritten per record, so 4096
/// records is a ~370 KB rewrite, well under a disk's noise at the rate
/// records arrive (once per file played, at most `PROBES_PER_TITLE` = 4 per
/// title browsed with probing on). A record pays off when its stream shows up
/// in a list again; 4096 covers more than a year of a heavy viewer's plays
/// (about 10 files a day) or a thousand probed titles, and what falls off the
/// end is the least recently learnt, which is the least likely to be listed.
pub const MAX_ENTRIES: usize = 4096;

/// What the file's frames are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColourKind {
    #[serde(rename = "sdr")]
    Sdr,
    #[serde(rename = "hdr10")]
    Hdr10,
    #[serde(rename = "hdr10plus")]
    Hdr10Plus,
    #[serde(rename = "hlg")]
    Hlg,
    #[serde(rename = "dv")]
    DolbyVision,
}

/// Where a record's answer came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Evidence {
    /// mpv reported it while the user played this file.
    Measured,
    /// mpv reported it for a headless probe of the file's head.
    Probed,
}

/// One remembered answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColourRecord {
    pub kind: ColourKind,
    /// The Dolby Vision profile when mpv reported one (5, 7, 8; 8.1 and 8.4
    /// are both 8 in mpv's report). Absent for every other kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dv_profile: Option<u8>,
    pub source: Evidence,
    /// When it was learnt, unix epoch milliseconds. Orders eviction.
    pub at: u64,
}

#[derive(Serialize, Deserialize)]
struct StoreFile {
    version: u32,
    entries: HashMap<String, ColourRecord>,
}

/// The key of one torrent file: `<40 lowercase hex>/<index>`, where the
/// index may be `-1`: the stream that names no file, which the player opens
/// as `/<ih>/-1` and the engine resolves to the torrent's main file. A record
/// is written under the resolved index AND that alias, so a stream listed
/// without an index finds it too.
pub fn key(info_hash: &str, file: i64) -> Option<String> {
    let ih = info_hash.to_ascii_lowercase();
    let valid = ih.len() == 40 && ih.bytes().all(|b| b.is_ascii_hexdigit()) && file >= -1;
    valid.then(|| format!("{ih}/{file}"))
}

/// Whether `text` is a well-formed key (see [`key`]).
pub fn is_key(text: &str) -> bool {
    let Some((ih, file)) = text.split_once('/') else {
        return false;
    };
    match file.parse::<i64>() {
        // `-01`, `+1` and `1 ` parse or not, but none is the canonical form.
        Ok(n) => key(ih, n).as_deref() == Some(text),
        Err(_) => false,
    }
}

/// The store. Cheap to share (`Arc` it); every method takes the one lock.
pub struct ColourStore {
    path: PathBuf,
    /// `Err` holds why the file could not be read; the store then refuses
    /// every operation with it (see the module doc).
    state: Mutex<Result<HashMap<String, ColourRecord>, String>>,
}

impl ColourStore {
    /// Read the store from `cache_root`. An absent file is an empty store.
    pub fn open(cache_root: &Path) -> Self {
        let path = cache_root.join(COLOUR_FILE);
        let state = read(&path);
        if let Err(reason) = &state {
            tracing::error!("colour store: {reason}; colour answers are off until it is dealt with (the file is left as it is)");
        }
        Self { path, state: Mutex::new(state) }
    }

    /// The records for those keys that have one.
    pub fn lookup(&self, keys: &[String]) -> Result<HashMap<String, ColourRecord>, String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entries = state.as_ref().map_err(Clone::clone)?;
        Ok(keys
            .iter()
            .filter_map(|k| entries.get(k).map(|record| (k.clone(), record.clone())))
            .collect())
    }

    /// One key's record.
    pub fn get(&self, key: &str) -> Result<Option<ColourRecord>, String> {
        Ok(self.lookup(&[key.to_owned()])?.remove(key))
    }

    /// Remember `record` under every key in `keys` (a file's index and its
    /// `-1` alias). A probe never replaces a measurement; anything else
    /// replaces what was there. Persists before returning.
    pub fn record(&self, keys: &[String], record: ColourRecord) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entries = state.as_mut().map_err(|reason| reason.clone())?;
        let mut changed = false;
        for k in keys {
            if !is_key(k) {
                return Err(format!("colour store: {k:?} is not a torrent file key"));
            }
            let keep = matches!(
                entries.get(k),
                Some(old) if old.source == Evidence::Measured && record.source == Evidence::Probed
            );
            if !keep && entries.get(k) != Some(&record) {
                entries.insert(k.clone(), record.clone());
                changed = true;
            }
        }
        if !changed {
            return Ok(());
        }
        while entries.len() > MAX_ENTRIES {
            let oldest = entries
                .iter()
                .min_by(|a, b| a.1.at.cmp(&b.1.at).then_with(|| a.0.cmp(b.0)))
                .map(|(k, _)| k.clone())
                .expect("a store over its bound is not empty");
            entries.remove(&oldest);
        }
        write(&self.path, entries)
    }
}

fn read(path: &Path) -> Result<HashMap<String, ColourRecord>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(e) => return Err(format!("reading {} failed: {e}", path.display())),
    };
    let file: StoreFile = serde_json::from_slice(&bytes)
        .map_err(|e| format!("{} is not a colour store this build can read: {e}", path.display()))?;
    if file.version != FORMAT_VERSION {
        return Err(format!(
            "{} is format version {}, this build reads version {FORMAT_VERSION}",
            path.display(),
            file.version
        ));
    }
    if let Some(bad) = file.entries.keys().find(|k| !is_key(k)) {
        return Err(format!("{} holds a malformed key {bad:?}", path.display()));
    }
    Ok(file.entries)
}

/// Write through a temporary file and a rename, so a crash mid-write leaves
/// the previous store, never half of one.
fn write(path: &Path, entries: &HashMap<String, ColourRecord>) -> Result<(), String> {
    let body = serde_json::to_vec(&StoreFile { version: FORMAT_VERSION, entries: entries.clone() })
        .map_err(|e| format!("colour store: serializing failed: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("colour store: writing {} failed: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const IH: &str = "0123456789abcdef0123456789abcdef01234567";

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rillio-colour-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn rec(kind: ColourKind, source: Evidence, at: u64) -> ColourRecord {
        ColourRecord { kind, dv_profile: None, source, at }
    }

    #[test]
    fn keys_are_canonical() {
        assert_eq!(key(&IH.to_uppercase(), 3).as_deref(), Some(&*format!("{IH}/3")));
        assert_eq!(key(IH, -1).as_deref(), Some(&*format!("{IH}/-1")));
        assert_eq!(key(IH, -2), None);
        assert_eq!(key("abc", 0), None);
        assert!(is_key(&format!("{IH}/0")));
        for bad in [format!("{IH}/01"), format!("{IH}/+1"), format!("{IH}/"), format!("{}/0", IH.to_uppercase()), IH.to_owned()] {
            assert!(!is_key(&bad), "{bad}");
        }
    }

    #[test]
    fn an_absent_store_is_empty_and_a_record_survives_a_reopen() {
        let d = dir("roundtrip");
        let store = ColourStore::open(&d);
        let k = key(IH, 0).unwrap();
        assert_eq!(store.get(&k).unwrap(), None);
        let r = ColourRecord { kind: ColourKind::DolbyVision, dv_profile: Some(8), source: Evidence::Measured, at: 5 };
        store.record(&[k.clone(), key(IH, -1).unwrap()], r.clone()).unwrap();
        let again = ColourStore::open(&d);
        assert_eq!(again.get(&k).unwrap(), Some(r.clone()));
        assert_eq!(again.get(&key(IH, -1).unwrap()).unwrap(), Some(r));
    }

    #[test]
    fn a_probe_never_replaces_a_measurement_but_a_measurement_replaces_a_probe() {
        let d = dir("order");
        let store = ColourStore::open(&d);
        let k = key(IH, 1).unwrap();
        store.record(&[k.clone()], rec(ColourKind::Hdr10, Evidence::Probed, 1)).unwrap();
        store.record(&[k.clone()], rec(ColourKind::Sdr, Evidence::Measured, 2)).unwrap();
        store.record(&[k.clone()], rec(ColourKind::Hlg, Evidence::Probed, 3)).unwrap();
        assert_eq!(store.get(&k).unwrap(), Some(rec(ColourKind::Sdr, Evidence::Measured, 2)));
    }

    #[test]
    fn the_bound_evicts_the_oldest() {
        let d = dir("bound");
        let store = ColourStore::open(&d);
        for i in 0..(MAX_ENTRIES as i64 + 2) {
            store.record(&[key(IH, i).unwrap()], rec(ColourKind::Sdr, Evidence::Probed, i as u64)).unwrap();
        }
        let all: Vec<String> = (0..(MAX_ENTRIES as i64 + 2)).map(|i| key(IH, i).unwrap()).collect();
        let kept = store.lookup(&all).unwrap();
        assert_eq!(kept.len(), MAX_ENTRIES);
        assert!(!kept.contains_key(&key(IH, 0).unwrap()));
        assert!(!kept.contains_key(&key(IH, 1).unwrap()));
        assert!(kept.contains_key(&key(IH, MAX_ENTRIES as i64 + 1).unwrap()));
    }

    #[test]
    fn a_corrupt_store_fails_loud_and_is_never_written_over() {
        let d = dir("corrupt");
        std::fs::write(d.join(COLOUR_FILE), b"{ not json").unwrap();
        let store = ColourStore::open(&d);
        assert!(store.lookup(&[key(IH, 0).unwrap()]).unwrap_err().contains("not a colour store"));
        assert!(store.record(&[key(IH, 0).unwrap()], rec(ColourKind::Sdr, Evidence::Measured, 1)).is_err());
        assert_eq!(std::fs::read(d.join(COLOUR_FILE)).unwrap(), b"{ not json");
    }

    #[test]
    fn an_old_or_future_shape_is_refused_not_half_read() {
        let d = dir("shape");
        // A bare map (no version), as an earlier draft might have written.
        std::fs::write(d.join(COLOUR_FILE), format!(r#"{{"{IH}/0":{{"kind":"sdr","source":"measured","at":1}}}}"#)).unwrap();
        assert!(ColourStore::open(&d).get(&key(IH, 0).unwrap()).is_err());
        std::fs::write(d.join(COLOUR_FILE), r#"{"version":2,"entries":{}}"#).unwrap();
        assert!(ColourStore::open(&d).get(&key(IH, 0).unwrap()).unwrap_err().contains("version 2"));
        // A record missing a field is a malformed store, too.
        std::fs::write(d.join(COLOUR_FILE), format!(r#"{{"version":1,"entries":{{"{IH}/0":{{"kind":"sdr"}}}}}}"#)).unwrap();
        assert!(ColourStore::open(&d).get(&key(IH, 0).unwrap()).is_err());
    }

    #[test]
    fn a_partial_record_set_reads_what_is_there() {
        let d = dir("partial");
        std::fs::write(
            d.join(COLOUR_FILE),
            format!(r#"{{"version":1,"entries":{{"{IH}/0":{{"kind":"hlg","source":"probed","at":1}}}}}}"#),
        )
        .unwrap();
        let store = ColourStore::open(&d);
        let got = store.lookup(&[key(IH, 0).unwrap(), key(IH, 1).unwrap()]).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[&key(IH, 0).unwrap()].kind, ColourKind::Hlg);
    }
}
