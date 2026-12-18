//! Where a file's keyframes are, by the file's own index: the exact landing
//! past a hole ([`crate::Engine::keyframe_from`], used by the desktop shell's
//! hole skipper).
//!
//! - Matroska (and WebM): its Cues element lists the keyframes of the video
//!   track, each one's time and the start of the cluster that holds it. A
//!   player seeking to that time reads from that cluster on (mpv demux_mkv
//!   picks the cue at or before the target and seeks to its cluster), and the
//!   cluster holds every track's packets for its span.
//! - MP4: its sample tables (stts, stss, stsc, stsz, stco or co64) give each
//!   sample's decode time and offset. Its tracks are stored in interleaved
//!   chunks, and libavformat's mov demuxer seeks every track to the video
//!   keyframe's time and reads them by time, so a seek there reads from the
//!   earliest offset among the video keyframe and each other track's sample
//!   at or before it.
//!
//! So the first keyframe whose reads all start at or past a gap's end is the
//! earliest spot a seek can play from without touching the gap. Other
//! containers have no index here; the shell steps on measured points then.
//!
//! Only bytes this side has are read (`read` answers `None` for anything
//! else): an index that is not here yet is no index, never a wait.

/// One keyframe of the video track: its time, and where a seek to it starts
/// reading (file offset).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Keyframe {
    pub secs: f64,
    pub byte: u64,
}

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
const INFO: u32 = 0x1549_A966;
const TIMESTAMP_SCALE: u32 = 0x2AD7B1;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_TYPE: u32 = 0x83;
const TRACK_TYPE_VIDEO: u64 = 1;
const CLUSTER: u32 = 0x1F43_B675;
const CUES: u32 = 0x1C53_BB6B;
const CUE_POINT: u32 = 0xBB;
const CUE_TIME: u32 = 0xB3;
const CUE_TRACK_POSITIONS: u32 = 0xB7;
const CUE_TRACK: u32 = 0xF7;
const CUE_CLUSTER_POSITION: u32 = 0xF1;

/// Matroska's default TimestampScale: timestamps in milliseconds.
const DEFAULT_TIMESTAMP_SCALE_NS: u64 = 1_000_000;

/// The longest element header: a 4-byte id and an 8-byte size.
const MAX_HEADER: usize = 12;

/// The most top-level elements walked before the first cluster. Real files
/// have a handful (SeekHead, Info, Tracks, Tags, Chapters, Attachments,
/// Void); past this the file is not one we read.
const MAX_TOP_LEVEL: usize = 64;

/// The largest SeekHead, Info or Tracks read: they are a few KiB at most.
const MAX_META: u64 = 1 << 20;

/// The largest Cues read. A cue point takes about 20 bytes, so a two-hour
/// film with a keyframe every second has about 150 KiB of them; 16 MiB is
/// two orders of magnitude over any real file.
const MAX_CUES: u64 = 16 << 20;

/// An element id (its length marker kept, as the spec writes ids) and its
/// length.
fn id(b: &[u8]) -> Option<(u32, usize)> {
    let first = *b.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 4 || b.len() < len {
        return None;
    }
    Some((b[..len].iter().fold(0u32, |v, &x| v << 8 | x as u32), len))
}

/// An element size (`None` inside: unknown, all value bits set) and its
/// length.
fn size(b: &[u8]) -> Option<(Option<u64>, usize)> {
    let first = *b.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || b.len() < len {
        return None;
    }
    let marker = 0x80u8 >> (len - 1);
    let mut value = (first & (marker - 1)) as u64;
    let mut all_ones = value == (marker - 1) as u64;
    for &x in &b[1..len] {
        value = value << 8 | x as u64;
        all_ones &= x == 0xFF;
    }
    Some((if all_ones { None } else { Some(value) }, len))
}

fn uint(b: &[u8]) -> Option<u64> {
    (b.len() <= 8).then(|| b.iter().fold(0u64, |v, &x| v << 8 | x as u64))
}

/// The children of a master element's body, with known sizes; stops at the
/// first malformed one.
fn children(mut body: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    std::iter::from_fn(move || {
        let (eid, n) = id(body)?;
        let (len, m) = size(&body[n..])?;
        let start = n + m;
        let end = start.checked_add(usize::try_from(len?).ok()?)?;
        let child = body.get(start..end)?;
        body = &body[end..];
        Some((eid, child))
    })
}

fn child(body: &[u8], want: u32) -> Option<&[u8]> {
    children(body).find_map(|(eid, b)| (eid == want).then_some(b))
}

/// An element at `at`: its id, its size (`None`: unknown) and where its body
/// starts.
fn header(len: u64, at: u64, read: &mut impl FnMut(u64, usize) -> Option<Vec<u8>>) -> Option<(u32, Option<u64>, u64)> {
    let room = len.checked_sub(at)?.min(MAX_HEADER as u64) as usize;
    let h = read(at, room)?;
    let (eid, n) = id(&h)?;
    let (size, m) = size(&h[n..])?;
    Some((eid, size, at + (n + m) as u64))
}

/// The keyframes of a Matroska file of `len` bytes, by its Cues, in file
/// order. `read(at, n)` gives the file's `n` bytes at `at`, or `None` when
/// any of them is not here. `None`: not a Matroska file, no Cues, or a part
/// of what is needed is not here.
pub(crate) fn matroska(len: u64, mut read: impl FnMut(u64, usize) -> Option<Vec<u8>>) -> Option<Vec<Keyframe>> {
    let (eid, size, body) = header(len, 0, &mut read)?;
    if eid != EBML {
        return None;
    }
    let (eid, _, segment) = header(len, body + size?, &mut read)?;
    if eid != SEGMENT {
        return None;
    }
    let mut cues = None;
    let mut scale = DEFAULT_TIMESTAMP_SCALE_NS;
    let mut video = None;
    let mut at = segment;
    for _ in 0..MAX_TOP_LEVEL {
        if at >= len {
            break;
        }
        let (eid, size, body) = header(len, at, &mut read)?;
        // A child of unknown size (a live stream's cluster) ends the walk.
        let Some(size) = size else { break };
        let meta = |read: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>| (size <= MAX_META).then(|| read(body, size as usize)).flatten();
        match eid {
            SEEK_HEAD => {
                let b = meta(&mut read)?;
                for (_, seek) in children(&b).filter(|(e, _)| *e == SEEK) {
                    let names_cues = child(seek, SEEK_ID).and_then(|v| id(v)).is_some_and(|(e, _)| e == CUES);
                    if names_cues {
                        cues = child(seek, SEEK_POSITION).and_then(uint).map(|p| segment + p);
                    }
                }
            }
            INFO => {
                let b = meta(&mut read)?;
                if let Some(s) = child(&b, TIMESTAMP_SCALE).and_then(uint).filter(|&s| s > 0) {
                    scale = s;
                }
            }
            TRACKS => {
                let b = meta(&mut read)?;
                video = children(&b).filter(|(e, _)| *e == TRACK_ENTRY).find_map(|(_, entry)| {
                    let kind = child(entry, TRACK_TYPE).and_then(uint)?;
                    (kind == TRACK_TYPE_VIDEO).then(|| child(entry, TRACK_NUMBER).and_then(uint)).flatten()
                });
            }
            CUES => cues = Some(at),
            CLUSTER => break,
            _ => {}
        }
        at = body.checked_add(size)?;
    }
    let (eid, size, body) = header(len, cues?, &mut read)?;
    let size = size.filter(|&s| eid == CUES && s <= MAX_CUES)?;
    let b = read(body, size as usize)?;
    let mut keyframes: Vec<Keyframe> = children(&b)
        .filter(|(e, _)| *e == CUE_POINT)
        .filter_map(|(_, point)| {
            let time = child(point, CUE_TIME).and_then(uint)?;
            let cluster = children(point).filter(|(e, _)| *e == CUE_TRACK_POSITIONS).find_map(|(_, pos)| {
                let track = child(pos, CUE_TRACK).and_then(uint)?;
                video.is_none_or(|v| v == track).then(|| child(pos, CUE_CLUSTER_POSITION).and_then(uint)).flatten()
            })?;
            Some(Keyframe { secs: time as f64 * scale as f64 / 1e9, byte: segment + cluster })
        })
        .collect();
    keyframes.sort_by(|a, b| a.byte.cmp(&b.byte).then(a.secs.total_cmp(&b.secs)));
    (!keyframes.is_empty()).then_some(keyframes)
}

/// The most top-level MP4 boxes walked looking for `moov` (ftyp, free, mdat,
/// moov, udta and the like: a handful in real files).
const MAX_MP4_TOP_LEVEL: usize = 32;

/// The largest `moov` read. Its sample tables take about 4 bytes a sample
/// for sizes and a few per chunk: a two-hour film at 24 fps with 48 kHz AAC
/// has about half a million samples, about 3 MiB of tables. 64 MiB is an
/// order of magnitude over that.
const MAX_MOOV: u64 = 64 << 20;

/// An MP4 box at the start of `b`: its type, its body, and its whole length.
fn mp4_box(b: &[u8]) -> Option<([u8; 4], &[u8], usize)> {
    let size = u32::from_be_bytes(b.get(..4)?.try_into().ok()?) as u64;
    let kind: [u8; 4] = b.get(4..8)?.try_into().ok()?;
    let (head, size) = match size {
        0 => (8, b.len() as u64),
        1 => (16, u64::from_be_bytes(b.get(8..16)?.try_into().ok()?)),
        s => (8, s),
    };
    let size = usize::try_from(size).ok().filter(|&s| s >= head)?;
    Some((kind, b.get(head..size)?, size))
}

fn mp4_boxes(mut b: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let (kind, body, len) = mp4_box(b)?;
        b = &b[len..];
        Some((kind, body))
    })
}

fn mp4_child<'a>(b: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    path.iter().try_fold(b, |b, want| mp4_boxes(b).find_map(|(kind, body)| (&kind == *want).then_some(body)))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// A full box's table: its entry count and entries of `width` bytes, after
/// `skip` bytes past version and flags.
fn table(b: &[u8], skip: usize, width: usize) -> Option<(u32, &[u8])> {
    let count = be32(b, 4 + skip)?;
    let start = 8 + skip;
    let entries = b.get(start..start.checked_add((count as usize).checked_mul(width)?)?)?;
    Some((count, entries))
}

/// One track of an MP4: each sample's decode time (seconds) and file
/// offset, in sample order; whether it is video; its sync samples
/// (`None`: every sample is one).
struct Track {
    video: bool,
    samples: Vec<(f64, u64)>,
    sync: Option<Vec<usize>>,
}

fn mp4_track(trak: &[u8]) -> Option<Track> {
    let mdia = mp4_child(trak, &[b"mdia"])?;
    let mdhd = mp4_child(mdia, &[b"mdhd"])?;
    let timescale = match mdhd.first()? {
        0 => be32(mdhd, 12)?,
        1 => be32(mdhd, 20)?,
        _ => return None,
    };
    if timescale == 0 {
        return None;
    }
    let video = mp4_child(mdia, &[b"hdlr"]).and_then(|h| h.get(8..12)) == Some(b"vide");
    let stbl = mp4_child(mdia, &[b"minf", b"stbl"])?;
    // Sizes (stsz; the compact stz2 is not read).
    let stsz = mp4_child(stbl, &[b"stsz"])?;
    let fixed = be32(stsz, 4)?;
    let count = be32(stsz, 8)? as usize;
    let sizes: Vec<u64> = if fixed != 0 {
        vec![fixed as u64; count]
    } else {
        let (_, e) = table(stsz, 4, 4)?;
        e.chunks_exact(4).map(|c| u32::from_be_bytes(c.try_into().unwrap()) as u64).collect()
    };
    // Chunk offsets.
    let chunks: Vec<u64> = if let Some(stco) = mp4_child(stbl, &[b"stco"]) {
        table(stco, 0, 4)?.1.chunks_exact(4).map(|c| u32::from_be_bytes(c.try_into().unwrap()) as u64).collect()
    } else {
        table(mp4_child(stbl, &[b"co64"])?, 0, 8)?.1.chunks_exact(8).map(|c| u64::from_be_bytes(c.try_into().unwrap())).collect()
    };
    // Samples per chunk, in runs from a first chunk (1-based) on.
    let runs: Vec<(usize, usize)> = table(mp4_child(stbl, &[b"stsc"])?, 0, 12)?
        .1
        .chunks_exact(12)
        .map(|c| (u32::from_be_bytes(c[..4].try_into().unwrap()) as usize, u32::from_be_bytes(c[4..8].try_into().unwrap()) as usize))
        .collect();
    let mut offsets = Vec::with_capacity(count);
    for (r, &(first, per_chunk)) in runs.iter().enumerate() {
        let last = runs.get(r + 1).map_or(chunks.len(), |&(next, _)| next.saturating_sub(1));
        for chunk in first.max(1)..=last {
            let mut at = *chunks.get(chunk - 1)?;
            for _ in 0..per_chunk {
                let size = *sizes.get(offsets.len())?;
                offsets.push(at);
                at += size;
            }
        }
    }
    if offsets.len() != count {
        return None;
    }
    // Decode times.
    let mut times = Vec::with_capacity(count);
    let mut dts = 0u64;
    for c in table(mp4_child(stbl, &[b"stts"])?, 0, 8)?.1.chunks_exact(8) {
        let (n, delta) = (u32::from_be_bytes(c[..4].try_into().unwrap()), u32::from_be_bytes(c[4..].try_into().unwrap()) as u64);
        for _ in 0..n {
            times.push(dts as f64 / timescale as f64);
            dts += delta;
        }
    }
    if times.len() != count {
        return None;
    }
    let sync = match mp4_child(stbl, &[b"stss"]) {
        Some(stss) => Some(
            table(stss, 0, 4)?
                .1
                .chunks_exact(4)
                .map(|c| (u32::from_be_bytes(c.try_into().unwrap()) as usize).saturating_sub(1))
                .filter(|&i| i < count)
                .collect(),
        ),
        None => None,
    };
    Some(Track { video, samples: times.into_iter().zip(offsets).collect(), sync })
}

/// The keyframes of an MP4 file of `len` bytes, by its sample tables: each
/// sync sample of the video track at its decode time, with the earliest
/// offset any track reads from after a seek there (each track's sample at or
/// before that time: libavformat's mov demuxer seeks every stream to it and
/// reads them interleaved). `read` as for [`matroska`]. `None`: not an MP4
/// with its sample tables here (a fragmented MP4 has none in `moov`).
pub(crate) fn mp4(len: u64, mut read: impl FnMut(u64, usize) -> Option<Vec<u8>>) -> Option<Vec<Keyframe>> {
    let mut at = 0u64;
    let mut moov = None;
    for n in 0..MAX_MP4_TOP_LEVEL {
        if at + 8 > len {
            break;
        }
        let h = read(at, (len - at).min(16) as usize)?;
        let kind: [u8; 4] = h.get(4..8)?.try_into().ok()?;
        if n == 0 && &kind != b"ftyp" {
            return None;
        }
        let (head, size) = match be32(&h, 0)? {
            0 => (8, len - at),
            1 => (16, be64(&h, 8)?),
            s => (8, s as u64),
        };
        if size < head {
            return None;
        }
        if &kind == b"moov" {
            moov = Some((at + head, size - head));
            break;
        }
        at = at.checked_add(size)?;
    }
    let (body_at, body_len) = moov?;
    if body_len > MAX_MOOV {
        return None;
    }
    let moov = read(body_at, body_len as usize)?;
    let tracks: Vec<Track> = mp4_boxes(&moov).filter(|(k, _)| k == b"trak").filter_map(|(_, t)| mp4_track(t)).collect();
    let video = tracks.iter().find(|t| t.video && !t.samples.is_empty())?;
    let keys: Vec<usize> = video.sync.clone().unwrap_or_else(|| (0..video.samples.len()).collect());
    let mut keyframes: Vec<Keyframe> = keys
        .into_iter()
        .map(|i| {
            let (secs, own) = video.samples[i];
            // Every other track's sample at or before that time.
            let byte = tracks
                .iter()
                .filter_map(|t| {
                    let before = t.samples.partition_point(|&(s, _)| s <= secs);
                    before.checked_sub(1).map(|j| t.samples[j].1)
                })
                .fold(own, u64::min);
            Keyframe { secs, byte }
        })
        .collect();
    keyframes.sort_by(|a, b| a.byte.cmp(&b.byte).then(a.secs.total_cmp(&b.secs)));
    (!keyframes.is_empty()).then_some(keyframes)
}

/// The first of `keyframes` (in file order) whose read starts at or past
/// byte `from`: the earliest spot a seek can play from without reading
/// anything before `from`.
pub(crate) fn first_from(keyframes: &[Keyframe], from: u64) -> Option<Keyframe> {
    keyframes.iter().filter(|k| k.byte >= from).min_by(|a, b| a.secs.total_cmp(&b.secs)).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An element: id bytes, a size of `len` bytes (8 to force the long
    /// form), the body.
    fn el(id: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.push(0x01); // an 8-byte size
        out.extend_from_slice(&(body.len() as u64).to_be_bytes()[1..]);
        out.extend_from_slice(body);
        out
    }

    fn uint_el(id: &[u8], v: u64) -> Vec<u8> {
        let mut out = id.to_vec();
        out.push(0x88);
        out.extend_from_slice(&v.to_be_bytes());
        out
    }

    /// A Matroska file: header, a segment with a SeekHead (naming Cues when
    /// `seek_cues`), Info with `scale`, Tracks (audio 1, video 2), clusters
    /// of `cluster_len` bytes each, then Cues for `cues` (track, time) at the
    /// clusters in order.
    fn file(scale: u64, cues: &[(u64, u64)], cluster_len: usize, seek_cues: bool) -> (Vec<u8>, u64) {
        let ebml = el(&[0x1A, 0x45, 0xDF, 0xA3], &uint_el(&[0x42, 0x86], 1));
        let info = el(&[0x15, 0x49, 0xA9, 0x66], &uint_el(&[0x2A, 0xD7, 0xB1], scale));
        let audio = el(&[0xAE], &[uint_el(&[0xD7], 1), uint_el(&[0x83], 2)].concat());
        let video = el(&[0xAE], &[uint_el(&[0xD7], 2), uint_el(&[0x83], 1)].concat());
        let tracks = el(&[0x16, 0x54, 0xAE, 0x6B], &[audio, video].concat());
        // The SeekHead's size does not depend on the position it names.
        let seek_head = |cues_pos: u64| {
            let entry = el(&[0x4D, 0xBB], &[el(&[0x53, 0xAB], &[0x1C, 0x53, 0xBB, 0x6B]), uint_el(&[0x53, 0xAC], cues_pos)].concat());
            el(&[0x11, 0x4D, 0x9B, 0x74], if seek_cues { &entry } else { &[] })
        };
        let lead = seek_head(0).len() + info.len() + tracks.len();
        let clusters: Vec<u8> = (0..cues.len()).flat_map(|_| el(&[0x1F, 0x43, 0xB6, 0x75], &vec![0u8; cluster_len - 12])).collect();
        let cluster_at = |i: usize| (lead + i * cluster_len) as u64;
        let points: Vec<u8> = cues
            .iter()
            .enumerate()
            .flat_map(|(i, &(track, time))| {
                let pos = el(&[0xB7], &[uint_el(&[0xF7], track), uint_el(&[0xF1], cluster_at(i))].concat());
                el(&[0xBB], &[uint_el(&[0xB3], time), pos].concat())
            })
            .collect();
        let cues_el = el(&[0x1C, 0x53, 0xBB, 0x6B], &points);
        let cues_pos = (lead + clusters.len()) as u64;
        let segment_body = [seek_head(cues_pos), info, tracks, clusters, cues_el].concat();
        let segment = el(&[0x18, 0x53, 0x80, 0x67], &segment_body);
        let segment_data = (ebml.len() + 12) as u64;
        ([ebml, segment].concat(), segment_data)
    }

    fn all(data: &[u8]) -> impl FnMut(u64, usize) -> Option<Vec<u8>> + '_ {
        |at, n| data.get(at as usize..at as usize + n).map(<[u8]>::to_vec)
    }

    #[test]
    fn the_cues_of_the_video_track_give_each_keyframes_time_and_cluster() {
        // Microsecond timestamps; the video track is 2; an audio cue too.
        let (data, segment) = file(1_000, &[(2, 0), (1, 1_000_000), (2, 2_000_000), (2, 4_500_000)], 100, true);
        let keys = matroska(data.len() as u64, all(&data)).expect("an index");
        let lead = keys[0].byte - segment;
        assert_eq!(
            keys,
            vec![
                Keyframe { secs: 0.0, byte: segment + lead },
                Keyframe { secs: 2.0, byte: segment + lead + 200 },
                Keyframe { secs: 4.5, byte: segment + lead + 300 },
            ],
            "the audio cue is left out"
        );
        assert_eq!(first_from(&keys, segment + lead + 1), Some(keys[1]), "the first whose cluster starts at or past the byte");
        assert_eq!(first_from(&keys, segment + lead + 200), Some(keys[1]));
        assert_eq!(first_from(&keys, segment + lead + 301), None, "none past the last");
    }

    #[test]
    fn no_index_without_every_byte_it_needs() {
        let (data, _) = file(1_000_000, &[(2, 0), (2, 2_000)], 100, true);
        let len = data.len() as u64;
        // The Cues (at the end) are not here.
        let cues_at = data.len() - 40;
        let without_end = |at: u64, n: usize| (at as usize + n <= cues_at).then(|| data[at as usize..at as usize + n].to_vec());
        assert_eq!(matroska(len, without_end), None);
        // No SeekHead entry for the Cues: they are not looked for past the
        // clusters.
        let (data, _) = file(1_000_000, &[(2, 0), (2, 2_000)], 100, false);
        assert_eq!(matroska(data.len() as u64, all(&data)), None);
        // Not Matroska.
        assert_eq!(matroska(8, |_, n| Some(vec![0u8; n])), None);
        assert_eq!(matroska(0, |_, _| None), None);
    }

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&(8 + body.len() as u32).to_be_bytes()[..], kind, body].concat()
    }

    /// A full box: version 0, no flags.
    fn full(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        bx(kind, &[&[0u8; 4][..], body].concat())
    }

    fn words(ws: &[u32]) -> Vec<u8> {
        ws.iter().flat_map(|w| w.to_be_bytes()).collect()
    }

    /// A track: handler `handler`, timescale 1000, samples of `size` bytes
    /// every `delta` ms, `per_chunk` to a chunk at `chunks`, sync samples
    /// `sync` (1-based; `None`: no stss).
    fn trak(handler: &[u8; 4], samples: u32, delta: u32, size: u32, per_chunk: u32, chunks: &[u32], sync: Option<&[u32]>) -> Vec<u8> {
        let mdhd = full(b"mdhd", &words(&[0, 0, 1000, samples * delta, 0]));
        let hdlr = full(b"hdlr", &[&[0u8; 4][..], handler, &[0u8; 13]].concat());
        let mut stbl = Vec::new();
        stbl.extend(full(b"stts", &words(&[1, samples, delta])));
        if let Some(sync) = sync {
            stbl.extend(full(b"stss", &words(&[&[sync.len() as u32][..], sync].concat())));
        }
        stbl.extend(full(b"stsc", &words(&[1, 1, per_chunk, 1])));
        stbl.extend(full(b"stsz", &words(&[size, samples])));
        stbl.extend(full(b"stco", &words(&[&[chunks.len() as u32][..], chunks].concat())));
        let minf = bx(b"minf", &bx(b"stbl", &stbl));
        bx(b"trak", &bx(b"mdia", &[mdhd, hdlr, minf].concat()))
    }

    #[test]
    fn an_mp4s_keyframes_read_from_the_earliest_track_at_their_time() {
        // Video: a sample a second, 100 bytes each, one to a chunk, sync
        // samples 1 and 3 (0 s and 2 s). Audio: a sample every half second,
        // 50 bytes, two to a chunk, each chunk 100 bytes before the video
        // chunk of its time.
        let video = trak(b"vide", 4, 1000, 100, 1, &[1000, 1300, 1600, 1900], Some(&[1, 3]));
        let audio = trak(b"soun", 8, 500, 50, 2, &[900, 1200, 1500, 1800], None);
        let data = [bx(b"ftyp", b"isom"), bx(b"moov", &[video, audio].concat())].concat();
        let keys = mp4(data.len() as u64, all(&data)).expect("an index");
        assert_eq!(keys, vec![Keyframe { secs: 0.0, byte: 900 }, Keyframe { secs: 2.0, byte: 1500 }], "the audio at the keyframe's time comes first");
        assert_eq!(first_from(&keys, 1000).map(|k| k.secs), Some(2.0));
        assert_eq!(first_from(&keys, 1501), None, "2 s reads its audio from 1500 on");
        // The sample tables not here: no index.
        let without_moov = |at: u64, n: usize| (at < 12).then(|| data[at as usize..at as usize + n].to_vec());
        assert_eq!(mp4(data.len() as u64, without_moov), None);
        // Not an MP4.
        let (mkv, _) = file(1_000_000, &[(2, 0)], 100, true);
        assert_eq!(mp4(mkv.len() as u64, all(&mkv)), None);
        assert_eq!(matroska(data.len() as u64, all(&data)), None);
    }

    #[test]
    fn sizes_and_ids_read_as_the_spec_writes_them() {
        assert_eq!(id(&[0x1A, 0x45, 0xDF, 0xA3]), Some((EBML, 4)));
        assert_eq!(id(&[0xBB]), Some((CUE_POINT, 1)));
        assert_eq!(id(&[0x00]), None, "no marker in the first byte");
        assert_eq!(size(&[0x81]), Some((Some(1), 1)));
        assert_eq!(size(&[0x40, 0x02]), Some((Some(2), 2)));
        assert_eq!(size(&[0xFF]), Some((None, 1)), "unknown");
        assert_eq!(size(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]), Some((None, 8)));
        assert_eq!(size(&[0x01, 0, 0, 0, 0, 0, 0x01, 0x00]), Some((Some(256), 8)));
    }

    /// The index of real files, as ffmpeg writes them: the desktop shell's
    /// test media (`hole_skip::test_media` there has the commands: a
    /// keyframe every 2 s exactly in vbr.mkv, every 2 s or at scene cuts in
    /// hole.mkv/.mp4), from the folder `RILLIO_HOLE_MEDIA` names. Every file
    /// has an index; its keyframes run in step with their bytes, and the
    /// first is at the start.
    #[test]
    #[ignore = "needs RILLIO_HOLE_MEDIA with hole.mkv, hole.mp4 and vbr.mkv"]
    fn the_index_of_files_ffmpeg_wrote() {
        let dir = std::path::PathBuf::from(std::env::var("RILLIO_HOLE_MEDIA").expect("RILLIO_HOLE_MEDIA"));
        for name in ["hole.mkv", "hole.mp4", "vbr.mkv"] {
            let data = std::fs::read(dir.join(name)).unwrap();
            let len = data.len() as u64;
            // As the engine reads: a read past the end is cut at the end.
            let read = |at: u64, n: usize| data.get(at as usize..(at as usize + n).min(data.len())).map(<[u8]>::to_vec);
            let keys = matroska(len, read).or_else(|| mp4(len, read)).unwrap_or_else(|| panic!("{name}: no index"));
            let gaps: Vec<f64> = keys.windows(2).map(|w| w[1].secs - w[0].secs).collect();
            eprintln!(
                "[keyframes] {name}: {} keyframes, first {:?}, last {:?}, intervals {:.3}..{:.3} s",
                keys.len(),
                keys.first(),
                keys.last(),
                gaps.iter().copied().fold(f64::INFINITY, f64::min),
                gaps.iter().copied().fold(0.0, f64::max)
            );
            assert!(keys.len() > 10, "{name}: a keyframe every few seconds");
            assert!(keys[0].secs.abs() < 0.1, "{name}: the first at the start: {:?}", keys[0]);
            assert!(keys.windows(2).all(|w| w[1].byte > w[0].byte && w[1].secs > w[0].secs), "{name}: time and bytes in step");
            assert!(gaps.iter().all(|g| *g <= 2.0 + 0.05), "{name}: no keyframe interval past the 2 s the commands ask for");
        }
    }
}
