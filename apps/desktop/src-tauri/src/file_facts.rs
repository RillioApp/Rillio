//! A file's facts ([`FileFacts`]) from what libmpv reports once it has the
//! file open: `track-list`, `video-params`, `duration`, `file-format`. mpv
//! read the container; nothing here parses one. Fields mpv did not report
//! stay absent (`None`, an empty track list), never guessed.

use rillio_streaming_server::colour::{FileFacts, TrackFacts, VideoFacts};
use serde_json::{Map, Value};

/// THE stats properties: what the player's stats panel and the stream info
/// window show of a file (the web's one row model, common/mediaStats). The
/// player observes them while it plays; the prober while it reads.
pub(crate) const STATS_PROPS: &[&str] = &[
    "video-codec",
    "video-format",
    "audio-codec",
    "audio-codec-name",
    "audio-params",
    "container-fps",
    "estimated-vf-fps",
    "video-bitrate",
    "audio-bitrate",
    "hwdec-current",
    "file-format",
    "width",
    "height",
];

/// The frame and track properties the same rows read. The player has them
/// already (the web player observes them); the prober observes them itself.
pub(crate) const STATS_FRAME_PROPS: &[&str] = &["video-params", "track-list"];

/// The stats kept with a file's facts, from mpv's property values by name
/// (the player's cache, or the prober's): the stats properties alone, each
/// track without its `metadata` (container tags the rows never read, and
/// most of a track list's size).
pub(crate) fn kept_stats(props: &Map<String, Value>) -> Map<String, Value> {
    STATS_PROPS
        .iter()
        .chain(STATS_FRAME_PROPS)
        .filter_map(|name| {
            let value = props.get(*name)?;
            if value.is_null() {
                return None;
            }
            let value = match (*name, value) {
                ("track-list", Value::Array(tracks)) => Value::Array(
                    tracks
                        .iter()
                        .map(|track| match track {
                            Value::Object(fields) => {
                                Value::Object(fields.iter().filter(|(k, _)| *k != "metadata").map(|(k, v)| (k.clone(), v.clone())).collect())
                            }
                            other => other.clone(),
                        })
                        .collect(),
                ),
                (_, other) => other.clone(),
            };
            Some(((*name).to_owned(), value))
        })
        .collect()
}

/// mpv's raw report for one open file.
#[derive(Debug, Default, Clone)]
pub(crate) struct MpvReport {
    /// mpv's values of the stats properties by name (see [`kept_stats`]).
    pub stats: Map<String, Value>,
    /// `track-list`, mpv's JSON.
    pub track_list: Option<String>,
    /// `video-params`, mpv's JSON.
    pub video_params: Option<String>,
    /// `duration`, seconds as mpv prints them.
    pub duration: Option<String>,
    /// `file-format`.
    pub file_format: Option<String>,
}

impl MpvReport {
    /// Read the report from a live mpv; `stats` are the values the caller
    /// observed (mpv's property events, the same ones for both callers).
    pub fn read(mpv: &crate::mpv::Mpv, stats: Map<String, Value>) -> Self {
        Self {
            stats,
            track_list: mpv.get_property_string("track-list"),
            video_params: mpv.get_property_string("video-params"),
            duration: mpv.get_property_string("duration"),
            file_format: mpv.get_property_string("file-format"),
        }
    }

    /// The tracks mpv listed, once it listed any (`None` before the file is
    /// open, or for a report that is not mpv's JSON).
    pub fn tracks(&self) -> Option<Vec<Value>> {
        match serde_json::from_str::<Value>(self.track_list.as_deref()?) {
            Ok(Value::Array(tracks)) => Some(tracks),
            Ok(other) => {
                tracing::error!("mpv track-list is not a list: {other}");
                None
            }
            Err(e) => {
                tracing::error!("mpv track-list is not JSON ({e})");
                None
            }
        }
    }
}

fn text(track: &Value, key: &str) -> Option<String> {
    track.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn flag(track: &Value, key: &str) -> bool {
    track.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn whole(value: Option<&Value>) -> Option<u32> {
    value.and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok())
}

/// Bits per component of mpv's pixel format name: `yuv420p10` (and `...le`),
/// `p010`, `p016`, the 8-bit planar/semi-planar ones (`yuv420p`, `nv12`).
/// `None` for a name not of those shapes.
pub(crate) fn bit_depth(pixelformat: &str) -> Option<u8> {
    let name = pixelformat
        .strip_suffix("le")
        .or_else(|| pixelformat.strip_suffix("be"))
        .unwrap_or(pixelformat);
    if let Some(depth) = name.strip_prefix('p') {
        // p010 / p016: the depth is the number.
        return depth.parse().ok();
    }
    if matches!(name, "nv12" | "nv21" | "yuyv422" | "uyvy422") {
        return Some(8);
    }
    if !name.starts_with("yuv") && !name.starts_with("gbr") {
        return None;
    }
    // `yuv420p10`: the digits after the last `p` are the depth; a name that
    // ends at its `p` (`yuv420p`) is 8-bit.
    let (_, after) = name.rsplit_once('p')?;
    if after.is_empty() {
        Some(8)
    } else {
        after.parse().ok()
    }
}

/// The file's facts from mpv's report. `file_len` (bytes, from the torrent's
/// file list) gives the average bitrate with the duration.
pub(crate) fn facts_from(report: &MpvReport, file_len: Option<u64>) -> FileFacts {
    let tracks = report.tracks().unwrap_or_default();
    let of_type = |kind: &'static str| tracks.iter().filter(move |t| t.get("type").and_then(Value::as_str) == Some(kind));
    let params: Option<Value> = report.video_params.as_deref().and_then(|p| serde_json::from_str(p).ok());
    let video_track = of_type("video")
        .find(|t| flag(t, "selected"))
        .or_else(|| of_type("video").next())
        // Cover art is a "video" track mpv lists for audio files; it is not video.
        .filter(|t| !flag(t, "albumart"));
    let video = video_track.map(|track| {
        let p = params.as_ref();
        VideoFacts {
            width: whole(p.and_then(|p| p.get("w"))).or_else(|| whole(track.get("demux-w"))),
            height: whole(p.and_then(|p| p.get("h"))).or_else(|| whole(track.get("demux-h"))),
            codec: text(track, "codec"),
            bit_depth: p.and_then(|p| p.get("pixelformat")).and_then(Value::as_str).and_then(bit_depth),
            fps: track.get("demux-fps").and_then(Value::as_f64).filter(|f| f.is_finite() && *f > 0.0),
        }
    });
    let track_facts = |track: &Value, audio: bool| TrackFacts {
        lang: text(track, "lang"),
        codec: text(track, "codec"),
        title: text(track, "title"),
        channels: if audio { whole(track.get("demux-channel-count")) } else { None },
        default: flag(track, "default"),
        forced: flag(track, "forced"),
    };
    let duration = report
        .duration
        .as_deref()
        .and_then(|d| d.trim().parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d > 0.0);
    FileFacts {
        container: report.file_format.clone().filter(|f| !f.is_empty()),
        duration,
        bitrate: match (file_len, duration) {
            (Some(len), Some(secs)) => Some(len as f64 * 8.0 / secs),
            _ => None,
        },
        video,
        audio: of_type("audio").map(|t| track_facts(t, true)).collect(),
        subtitles: of_type("sub").map(|t| track_facts(t, false)).collect(),
        stats: kept_stats(&report.stats),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Shaped as the shipped libmpv reports `track-list` (keys as mpv names
    // them; values from the dv-p81 sample with two audio and two sub tracks).
    const TRACKS: &str = r#"[
        {"id":1,"type":"video","src-id":0,"default":true,"forced":false,"codec":"hevc","demux-w":3840,"demux-h":1920,"demux-fps":23.976,"selected":true},
        {"id":1,"type":"audio","src-id":1,"lang":"eng","title":"Atmos","default":true,"forced":false,"codec":"eac3","demux-channel-count":6,"selected":false},
        {"id":2,"type":"audio","src-id":2,"default":false,"forced":false,"codec":"aac","demux-channel-count":2},
        {"id":1,"type":"sub","src-id":3,"lang":"eng","default":false,"forced":true,"codec":"subrip"},
        {"id":2,"type":"sub","src-id":4,"lang":"","title":"SDH","codec":"hdmv_pgs_subtitle"}
    ]"#;
    const PARAMS: &str = r#"{"pixelformat":"yuv420p10","w":3840,"h":1920,"colormatrix":"bt.2020-ncl","primaries":"bt.2020","gamma":"pq"}"#;

    fn report() -> MpvReport {
        MpvReport {
            stats: Map::new(),
            track_list: Some(TRACKS.into()),
            video_params: Some(PARAMS.into()),
            duration: Some("45.045000".into()),
            file_format: Some("mkv".into()),
        }
    }

    #[test]
    fn every_track_is_read_as_mpv_lists_it() {
        let facts = facts_from(&report(), Some(90_090_000));
        assert_eq!(facts.container.as_deref(), Some("mkv"));
        assert_eq!(facts.duration, Some(45.045));
        assert_eq!(facts.bitrate, Some(90_090_000.0 * 8.0 / 45.045));
        let video = facts.video.unwrap();
        assert_eq!((video.width, video.height, video.bit_depth), (Some(3840), Some(1920), Some(10)));
        assert_eq!(video.codec.as_deref(), Some("hevc"));
        assert_eq!(video.fps, Some(23.976));
        assert_eq!(facts.audio.len(), 2);
        assert_eq!(facts.audio[0].lang.as_deref(), Some("eng"));
        assert_eq!(facts.audio[0].channels, Some(6));
        assert!(facts.audio[0].default);
        // An unknown language is absent, not "und" or a guess.
        assert_eq!(facts.audio[1].lang, None);
        assert_eq!(facts.subtitles.len(), 2);
        assert!(facts.subtitles[0].forced);
        assert_eq!(facts.subtitles[1].lang, None);
        assert_eq!(facts.subtitles[1].title.as_deref(), Some("SDH"));
        assert_eq!(facts.subtitles[0].channels, None);
    }

    #[test]
    fn partial_reports_leave_what_is_missing_absent() {
        // Before the first frame: sizes from the container, no bit depth.
        let early = MpvReport { video_params: None, ..report() };
        let video = facts_from(&early, None).video.unwrap();
        assert_eq!((video.width, video.height, video.bit_depth), (Some(3840), Some(1920), None));
        // No duration, no file length: no bitrate.
        let untimed = MpvReport { duration: None, ..report() };
        assert_eq!(facts_from(&untimed, Some(1)).bitrate, None);
        assert_eq!(facts_from(&report(), None).bitrate, None);
        // Nothing listed yet.
        let empty = facts_from(&MpvReport::default(), None);
        assert_eq!((empty.video, empty.audio.len(), empty.subtitles.len()), (None, 0, 0));
    }

    #[test]
    fn a_file_with_no_video_has_none_and_cover_art_is_not_video() {
        let audio_only = MpvReport {
            track_list: Some(r#"[{"id":1,"type":"audio","codec":"flac","demux-channel-count":2},{"id":1,"type":"video","codec":"mjpeg","albumart":true}]"#.into()),
            video_params: None,
            ..report()
        };
        let facts = facts_from(&audio_only, None);
        assert_eq!(facts.video, None);
        assert_eq!(facts.audio.len(), 1);
    }

    #[test]
    fn the_stats_kept_are_the_stats_properties_without_track_tags() {
        let props: Map<String, Value> = serde_json::from_str(
            r#"{
                "video-codec": "HEVC",
                "container-fps": 23.976,
                "video-params": {"pixelformat": "yuv420p10", "gamma": "pq", "max-luma": 1000.603271484375},
                "track-list": [{"id": 1, "type": "audio", "codec": "eac3", "demux-samplerate": 48000, "metadata": {"handler_name": "x", "language": "eng"}}],
                "time-pos": 12.5,
                "osd-dimensions": {"w": 1600},
                "video-bitrate": null
            }"#,
        )
        .unwrap();
        let kept = kept_stats(&props);
        // Playback state (time-pos), the shell's own geometry and values mpv
        // has not given (null) are not stats of the file.
        let mut names: Vec<&str> = kept.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["container-fps", "track-list", "video-codec", "video-params"]);
        // Values stay exactly as mpv gave them.
        assert_eq!(kept["video-params"]["max-luma"], 1000.603271484375);
        let track = &kept["track-list"][0];
        assert_eq!(track["demux-samplerate"], 48000);
        assert!(track.get("metadata").is_none());
        // And they ride with the facts.
        let facts = facts_from(&MpvReport { stats: props, ..report() }, None);
        assert_eq!(facts.stats, kept);
    }

    #[test]
    fn bit_depths_of_mpv_pixel_formats() {
        for (name, depth) in [
            ("yuv420p", Some(8)),
            ("yuv420p10", Some(10)),
            ("yuv420p10le", Some(10)),
            ("yuv444p12", Some(12)),
            ("nv12", Some(8)),
            ("p010", Some(10)),
            ("p016", Some(16)),
            ("d3d11", None),
        ] {
            assert_eq!(bit_depth(name), depth, "{name}");
        }
    }
}
