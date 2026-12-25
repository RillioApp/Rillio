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
/// 90 bytes of JSON for the kind, up to ~1.5 KB with a file's facts (a
/// dozen audio and subtitle tracks), and the whole file is rewritten per
/// record, so 4096 records is at worst a ~6 MB rewrite (tens of ms), at the
/// rate records arrive: once per file played, once per info window read, at
/// most `PROBES_PER_TITLE` = 4 per title browsed with probing on. A record
/// pays off when its stream shows up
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// Everything else mpv read from the file when it was opened (the
    /// stream info window). Absent in records learnt without it (older
    /// records, a play whose track list was not yet reported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facts: Option<FileFacts>,
}

/// What mpv read from a file once it was open: the stream info window's
/// data, kept with the colour kind so it opens at once the next time. The
/// shell fills it from mpv's own properties (`track-list`, `video-params`,
/// `duration`, `file-format`, ...); nothing here parses a container.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileFacts {
    /// mpv's `file-format` (e.g. `mkv`, `mp4`), when it said.
    #[serde(default)]
    pub container: Option<String>,
    /// Seconds; absent for a stream mpv could not time.
    #[serde(default)]
    pub duration: Option<f64>,
    /// The demuxer's average bitrate over the file, bits per second.
    #[serde(default)]
    pub bitrate: Option<f64>,
    /// The video track mpv decodes; absent for a file with no video.
    #[serde(default)]
    pub video: Option<VideoFacts>,
    #[serde(default)]
    pub audio: Vec<TrackFacts>,
    #[serde(default)]
    pub subtitles: Vec<TrackFacts>,
    /// mpv's own values for the stats properties (the player's stats panel
    /// reads the same ones while playing), by mpv's names, as mpv gave them:
    /// the web's one row model formats both. Empty for an older record.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub stats: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoFacts {
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub codec: Option<String>,
    /// Bits per component, from the decoded pixel format.
    #[serde(default)]
    pub bit_depth: Option<u8>,
    #[serde(default)]
    pub fps: Option<f64>,
}

/// One audio or subtitle track as mpv lists it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackFacts {
    /// The track's language tag as the file gives it (`eng`, `fre`, ...).
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub codec: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    /// Audio only.
    #[serde(default)]
    pub channels: Option<u32>,
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub forced: bool,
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
    /// How many records it keeps: [`MAX_ENTRIES`]; a test opens a small one.
    bound: usize,
}

impl ColourStore {
    /// Read the store from `cache_root`. An absent file is an empty store.
    pub fn open(cache_root: &Path) -> Self {
        Self::open_bounded(cache_root, MAX_ENTRIES)
    }

    fn open_bounded(cache_root: &Path, bound: usize) -> Self {
        let path = cache_root.join(COLOUR_FILE);
        let state = read(&path);
        if let Err(reason) = &state {
            tracing::error!("colour store: {reason}; colour answers are off until it is dealt with (the file is left as it is)");
        }
        Self { path, state: Mutex::new(state), bound }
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

    /// The audio track languages of every file of these torrents (40-hex
    /// infohashes, any case) whose facts were read: per torrent, one list per
    /// remembered file key (in key order), each its audio tracks' language
    /// tags as the file gives them (`None` for a track without one). A
    /// torrent with no such file is absent.
    ///
    /// What the stream picker uses when the file it lists was never read but
    /// another file of the same torrent was: a season pack shares one
    /// infohash, so one played episode tells the audio of the rest (the web
    /// judges how far to trust it, streamAudio.js).
    pub fn torrent_audio(&self, info_hashes: &[String]) -> Result<HashMap<String, Vec<Vec<Option<String>>>>, String> {
        let wanted: std::collections::HashSet<String> = info_hashes.iter().map(|ih| ih.to_ascii_lowercase()).collect();
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entries = state.as_ref().map_err(Clone::clone)?;
        let mut keys: Vec<&String> = entries
            .keys()
            .filter(|k| k.split_once('/').is_some_and(|(ih, _)| wanted.contains(ih)))
            .collect();
        keys.sort();
        let mut out: HashMap<String, Vec<Vec<Option<String>>>> = HashMap::new();
        for k in keys {
            let Some(facts) = entries[k].facts.as_ref() else { continue };
            let (ih, _) = k.split_once('/').expect("filtered on the separator");
            out.entry(ih.to_owned())
                .or_default()
                .push(facts.audio.iter().map(|track| track.lang.clone()).collect());
        }
        Ok(out)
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
            let merged = merge(entries.get(k), &record);
            if entries.get(k) != Some(&merged) {
                entries.insert(k.clone(), merged);
                changed = true;
            }
        }
        if !changed {
            return Ok(());
        }
        while entries.len() > self.bound {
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

/// What a key holds after `new` arrives over `old`. The kind: a probe never
/// replaces a measurement, anything else replaces what was there. The facts:
/// the newest read that has them (a record without facts keeps the old ones).
fn merge(old: Option<&ColourRecord>, new: &ColourRecord) -> ColourRecord {
    let Some(old) = old else { return new.clone() };
    let keep_kind = old.source == Evidence::Measured && new.source == Evidence::Probed;
    let mut merged = if keep_kind { old.clone() } else { new.clone() };
    merged.facts = new.facts.clone().or_else(|| old.facts.clone());
    if keep_kind && new.facts.is_some() {
        // The facts are this read's; the kind stays the measurement's.
        merged.at = merged.at.max(new.at);
    }
    merged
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
        ColourRecord { kind, dv_profile: None, source, at, facts: None }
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
        let r = ColourRecord { kind: ColourKind::DolbyVision, dv_profile: Some(8), source: Evidence::Measured, at: 5, facts: None };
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
    fn facts_ride_with_the_newest_read_and_a_read_without_them_keeps_the_old() {
        let d = dir("facts");
        let store = ColourStore::open(&d);
        let k = key(IH, 0).unwrap();
        let facts = |container: &str| FileFacts {
            container: Some(container.into()),
            duration: Some(60.0),
            bitrate: None,
            video: None,
            audio: vec![],
            subtitles: vec![],
            stats: serde_json::Map::new(),
        };
        // A measurement without facts, then an info read (a probe) with them:
        // the kind stays measured, the facts are the read's.
        store.record(&[k.clone()], rec(ColourKind::Hdr10, Evidence::Measured, 1)).unwrap();
        let read = ColourRecord { facts: Some(facts("mkv")), ..rec(ColourKind::Sdr, Evidence::Probed, 2) };
        store.record(&[k.clone()], read).unwrap();
        let got = store.get(&k).unwrap().unwrap();
        assert_eq!((got.kind, got.source, got.at), (ColourKind::Hdr10, Evidence::Measured, 2));
        assert_eq!(got.facts, Some(facts("mkv")));
        // A later play measured without its track list keeps those facts.
        store.record(&[k.clone()], rec(ColourKind::Hdr10, Evidence::Measured, 3)).unwrap();
        assert_eq!(store.get(&k).unwrap().unwrap().facts, Some(facts("mkv")));
        // A record written before facts existed reads as one without them.
        std::fs::write(
            d.join(COLOUR_FILE),
            format!(r#"{{"version":1,"entries":{{"{k}":{{"kind":"sdr","source":"probed","at":1}}}}}}"#),
        )
        .unwrap();
        assert_eq!(ColourStore::open(&d).get(&k).unwrap().unwrap().facts, None);
    }

    #[test]
    fn torrent_audio_lists_every_read_file_of_the_torrent() {
        let d = dir("torrent-audio");
        let store = ColourStore::open(&d);
        const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba98";
        let track = |lang: Option<&str>| TrackFacts {
            lang: lang.map(str::to_owned),
            codec: Some("aac".into()),
            title: None,
            channels: Some(2),
            default: false,
            forced: false,
        };
        let with_audio = |langs: &[Option<&str>]| FileFacts {
            container: Some("mkv".into()),
            duration: None,
            bitrate: None,
            video: None,
            audio: langs.iter().map(|lang| track(*lang)).collect(),
            subtitles: vec![],
            stats: serde_json::Map::new(),
        };
        // Episode 1 of a pack played (dual audio, one track untagged),
        // episode 2 read by an info window, episode 3 measured without its
        // track list (no facts), and another torrent.
        store
            .record(
                &[key(IH, 1).unwrap()],
                ColourRecord { facts: Some(with_audio(&[Some("jpn"), None])), ..rec(ColourKind::Sdr, Evidence::Measured, 1) },
            )
            .unwrap();
        store
            .record(
                &[key(IH, 2).unwrap()],
                ColourRecord { facts: Some(with_audio(&[Some("jpn"), Some("eng")])), ..rec(ColourKind::Sdr, Evidence::Probed, 2) },
            )
            .unwrap();
        store.record(&[key(IH, 3).unwrap()], rec(ColourKind::Sdr, Evidence::Measured, 3)).unwrap();
        store
            .record(
                &[key(OTHER, 0).unwrap()],
                ColourRecord { facts: Some(with_audio(&[Some("ita")])), ..rec(ColourKind::Sdr, Evidence::Measured, 4) },
            )
            .unwrap();

        let got = store.torrent_audio(&[IH.to_uppercase()]).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[IH],
            vec![vec![Some("jpn".to_owned()), None], vec![Some("jpn".to_owned()), Some("eng".to_owned())]]
        );
        assert!(store.torrent_audio(&["0".repeat(40)]).unwrap().is_empty());
    }

    #[test]
    fn torrent_audio_fails_loud_on_a_corrupt_store() {
        let d = dir("torrent-audio-corrupt");
        std::fs::write(d.join(COLOUR_FILE), b"{ not json").unwrap();
        assert!(ColourStore::open(&d).torrent_audio(&[IH.to_owned()]).unwrap_err().contains("not a colour store"));
    }

    #[test]
    fn the_bound_evicts_the_oldest() {
        // The same code path as the real bound, at a size that runs in
        // milliseconds (every record rewrites the file).
        const BOUND: usize = 16;
        let d = dir("bound");
        let store = ColourStore::open_bounded(&d, BOUND);
        for i in 0..(BOUND as i64 + 2) {
            store.record(&[key(IH, i).unwrap()], rec(ColourKind::Sdr, Evidence::Probed, i as u64)).unwrap();
        }
        let all: Vec<String> = (0..(BOUND as i64 + 2)).map(|i| key(IH, i).unwrap()).collect();
        let kept = store.lookup(&all).unwrap();
        assert_eq!(kept.len(), BOUND);
        assert!(!kept.contains_key(&key(IH, 0).unwrap()));
        assert!(!kept.contains_key(&key(IH, 1).unwrap()));
        assert!(kept.contains_key(&key(IH, BOUND as i64 + 1).unwrap()));
        // What was kept is what a reopen reads back.
        assert_eq!(ColourStore::open_bounded(&d, BOUND).lookup(&all).unwrap(), kept);
        assert_eq!(ColourStore::open(&d).lookup(&all).unwrap().len(), BOUND);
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
