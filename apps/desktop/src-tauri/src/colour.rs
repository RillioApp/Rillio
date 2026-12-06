//! What libmpv reports about a stream's colour, read ONCE, here: the names
//! mpv uses in `video-params`, the parse of that report, and the stream's
//! colour KIND (SDR, HDR10, HDR10+, HLG, Dolby Vision) that the colour store
//! remembers per torrent file ([`rillio_streaming_server::colour`]).
//!
//! Two readers, one classification of mpv's names: the trickplay shadow
//! (`thumbs::conversion_for`, what a frame needs to become an SDR thumbnail)
//! and [`kind_of`] (what the stream is). Both refuse a name they do not know
//! instead of guessing, so a name a later mpv adds fails loud rather than
//! slipping through as SDR. The player records [`kind_of`] for every file it
//! plays (measured); the prober ([`crate::probe`]) does the same for a file's
//! head before it is played (probed).

use rillio_streaming_server::colour::ColourKind;

// The names below are mpv's (`video-params`), and every one mpv can report is
// listed on exactly one side of each pair.

/// The colour matrix mpv reports for frames that carry a Dolby Vision RPU.
pub(crate) const DOLBY_VISION_MATRIX: &str = "dolbyvision";
/// The Dolby Vision profile with no backward-compatible base layer (IPTPQc2,
/// signal compatibility id 0). Profiles 7 and 8.x carry a real HDR10 / HLG
/// base layer that is a correct picture even when the RPU is missing; profile
/// 5 frames without their RPU are no picture at all.
pub(crate) const DV_PROFILE_WITHOUT_BASE_LAYER: u8 = 5;
/// Colour systems the software path decodes: plain YCbCr and RGB.
pub(crate) const SOFTWARE_MATRICES: &[&str] =
    &["bt.601", "bt.709", "smpte-240m", "bt.2020-ncl", "ycgco", "ycgco-re", "ycgco-ro", "rgb"];
/// Colour systems only libplacebo decodes.
pub(crate) const LIBPLACEBO_MATRICES: &[&str] =
    &[DOLBY_VISION_MATRIX, "bt.2020-cl", "bt.2100-pq", "bt.2100-hlg", "xyz"];
/// SDR transfer curves: the software path shows them as they are.
pub(crate) const SDR_TRANSFERS: &[&str] = &[
    "bt.1886", "srgb", "linear", "gamma1.8", "gamma2.0", "gamma2.2", "gamma2.4", "gamma2.6",
    "gamma2.8", "prophoto", "st428",
];
/// HDR transfer curves: only libplacebo tone maps them to SDR.
pub(crate) const HDR_TRANSFERS: &[&str] = &["pq", "hlg", "v-log", "s-log1", "s-log2", "scrgb"];
/// The BT.709 family of primaries, close enough that the software path has
/// always shown them without gamut mapping.
pub(crate) const NARROW_PRIMARIES: &[&str] = &["bt.709", "bt.601-525", "bt.601-625", "bt.470m", "ebu3213"];
/// Primaries wider than BT.709.
pub(crate) const WIDE_PRIMARIES: &[&str] = &[
    "bt.2020", "apple", "adobe", "prophoto", "cie1931", "dci-p3", "display-p3", "v-gamut",
    "s-gamut", "film-c", "aces-ap0", "aces-ap1",
];

/// The `video-params` key mpv fills from a frame's HDR10+ dynamic metadata
/// (SMPTE ST 2094-40), alongside `scene-max-g`, `scene-max-b` and
/// `scene-avg`. Static HDR10 metadata (MaxCLL, mastering display) has keys of
/// its own (`max-cll`, `max-luma`), and a Dolby Vision RPU's L1 shows as
/// `max-pq-y` / `avg-pq-y`, so this key is HDR10+'s alone.
const HDR10PLUS_KEY: &str = "scene-max-r";

/// The colour description mpv reports for the open video stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VideoParams {
    pub colormatrix: String,
    pub primaries: String,
    /// mpv's name for the transfer function.
    pub gamma: String,
    pub dolby_vision_profile: Option<u8>,
    /// Whether this frame carried HDR10+ dynamic metadata ([`HDR10PLUS_KEY`]).
    pub hdr10plus: bool,
}

impl VideoParams {
    /// `video_params` is mpv's JSON for the `video-params` property (the
    /// decoded frames after mpv's own guessing); `dolby_vision_profile` is
    /// `current-tracks/video/dolby-vision-profile`, which mpv only has for a
    /// Dolby Vision track.
    ///
    /// `Ok(None)` until the colour is reported: mpv fills `video-params` in two
    /// steps, the size from the container first (`{"w":3840,"h":1920}`), the
    /// full description with the first decoded frame.
    pub fn parse(video_params: &str, dolby_vision_profile: Option<&str>) -> Result<Option<Self>, String> {
        let json: serde_json::Value = serde_json::from_str(video_params)
            .map_err(|e| format!("mpv video-params is not JSON ({e}): {video_params}"))?;
        if json.get("colormatrix").is_none() {
            return Ok(None);
        }
        let field = |name: &str| {
            json.get(name)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("mpv video-params has no {name}: {video_params}"))
        };
        let dolby_vision_profile = dolby_vision_profile
            .map(|profile| {
                profile
                    .trim()
                    .parse::<u8>()
                    .map_err(|e| format!("mpv dolby-vision-profile {profile:?}: {e}"))
            })
            .transpose()?;
        Ok(Some(Self {
            colormatrix: field("colormatrix")?,
            primaries: field("primaries")?,
            gamma: field("gamma")?,
            dolby_vision_profile,
            hdr10plus: json.get(HDR10PLUS_KEY).is_some(),
        }))
    }

    /// Refuse a name no side of mpv's tables lists (see the module doc).
    pub fn check_known(&self) -> Result<(), String> {
        for (what, value, sides) in [
            ("colour matrix", &self.colormatrix, [SOFTWARE_MATRICES, LIBPLACEBO_MATRICES]),
            ("transfer", &self.gamma, [SDR_TRANSFERS, HDR_TRANSFERS]),
            ("primaries", &self.primaries, [NARROW_PRIMARIES, WIDE_PRIMARIES]),
        ] {
            if !sides.iter().any(|side| side.contains(&value.as_str())) {
                return Err(format!("mpv reports {what} {value:?}, which no classification here knows"));
            }
        }
        Ok(())
    }
}

/// THE colour kind of a stream, from what mpv reports for its frames.
///
/// - Dolby Vision: the frames carry an RPU (`colormatrix=dolbyvision`), or
///   the track is a Dolby Vision track (mpv reports its profile). The second
///   covers a decoder or VO that leaves the RPU unapplied (`vo=null`, which
///   the prober uses): the stream is still Dolby Vision. The profile comes
///   with it when mpv has one.
/// - HLG: the HLG transfer.
/// - HDR10+: the PQ transfer with HDR10+ dynamic metadata on the frame
///   ([`HDR10PLUS_KEY`]). Absence on the first frame is read as plain HDR10:
///   that is what a frame without it is, and nothing better is known.
/// - HDR10: the PQ transfer.
/// - SDR: an SDR transfer, whatever the gamut.
/// - Anything else (camera log curves, scRGB) has no kind here: refused.
///
/// An HDR10+ stream that is ALSO Dolby Vision reads as Dolby Vision (the
/// stronger format, the one the player renders); the HDR10+ beside it is not
/// recorded.
pub(crate) fn kind_of(params: &VideoParams) -> Result<(ColourKind, Option<u8>), String> {
    params.check_known()?;
    if params.colormatrix == DOLBY_VISION_MATRIX || params.dolby_vision_profile.is_some() {
        return Ok((ColourKind::DolbyVision, params.dolby_vision_profile));
    }
    Ok(match params.gamma.as_str() {
        "hlg" => (ColourKind::Hlg, None),
        "pq" if params.hdr10plus => (ColourKind::Hdr10Plus, None),
        "pq" => (ColourKind::Hdr10, None),
        gamma if SDR_TRANSFERS.contains(&gamma) => (ColourKind::Sdr, None),
        other => return Err(format!("mpv reports transfer {other:?}, which is HDR but none of SDR, HDR10, HDR10+, HLG or Dolby Vision")),
    })
}

/// The colour kind of mpv's report as the web reads it, `{kind, dvProfile}`
/// (the store's spelling): the player's stats panel shows it through the same
/// resolver as every other colour in the app. `None` before the first decoded
/// frame, and for a report [`kind_of`] refuses (the measurement of the load
/// logs that refusal once; this is polled every second while the panel is open).
pub(crate) fn colour_of(video_params: &str, dolby_vision_profile: Option<&str>) -> Option<serde_json::Value> {
    let params = match VideoParams::parse(video_params, dolby_vision_profile) {
        Ok(params) => params?,
        Err(e) => {
            tracing::debug!("colour: stats: {e}");
            return None;
        }
    };
    match kind_of(&params) {
        Ok((kind, dv_profile)) => Some(serde_json::json!({ "kind": kind, "dvProfile": dv_profile })),
        Err(e) => {
            tracing::debug!("colour: stats: {e}");
            None
        }
    }
}

/// The torrent file a player or probe url names, as the colour store keys
/// it: `rillio://<ih>/<idx>` (the in-process byte plane) or the local
/// streaming server's `http://<host>/<ih>/<idx>` route, where `idx` may be
/// `-1` (the stream that names no file). `None` for anything else: a direct
/// url is not a stable identity of content (debrid links are signed per
/// request; one url can serve other bytes), so it is not remembered.
pub(crate) fn torrent_file_of(url: &str) -> Option<(String, i64)> {
    let rest = url
        .strip_prefix("rillio://")
        .or_else(|| {
            let after = url.strip_prefix("http://")?;
            let host = after.split('/').next()?;
            // Only our own loopback server's route, never a remote one.
            let local = host.starts_with("127.0.0.1:") || host.starts_with("localhost:") || host == "127.0.0.1";
            local.then(|| &after[host.len()..])
        })?
        .trim_start_matches('/');
    let (path, query) = match rest.split('#').next()?.split_once('?') {
        Some((path, query)) => (path, query),
        None => (rest.split('#').next()?, ""),
    };
    // `f=` hints pick the file by name on the server, so the index in the
    // path does not say which file played: not an identity.
    if query.split('&').any(|pair| pair == "f" || pair.starts_with("f=")) {
        return None;
    }
    let mut parts = path.split('/');
    let ih = parts.next()?;
    let idx: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    rillio_streaming_server::colour::key(ih, idx).map(|_| (ih.to_ascii_lowercase(), idx))
}

/// The colour store keys of a torrent file: its index, and for the stream
/// that names no file (`-1`) also the file the engine streams for it, so the
/// Cache window (which keys by the real index) and a picker stream listed
/// without an index both find it.
fn keys_of(engine: &rillio_streaming_server::Engine, info_hash: &str, idx: i64) -> Vec<String> {
    use rillio_streaming_server::colour::key;
    let mut keys: Vec<String> = key(info_hash, idx).into_iter().collect();
    if idx == -1 {
        let main = engine.main_file(info_hash).and_then(|i| i64::try_from(i).ok());
        keys.extend(main.and_then(|i| key(info_hash, i)));
    }
    keys
}

/// The length in bytes of a torrent file the engine holds (`-1`: the file it
/// streams for the stream that names none).
pub(crate) fn file_len(engine: &rillio_streaming_server::Engine, info_hash: &str, idx: i64) -> Option<u64> {
    let handle = engine.get(info_hash)?;
    let idx = match usize::try_from(idx) {
        Ok(i) => i,
        Err(_) => engine.main_file(info_hash)?,
    };
    rillio_streaming_server::Engine::files(&handle).get(idx).map(|f| f.length)
}

/// Classify `params` and remember the answer for `file` (see
/// [`torrent_file_of`]), with the file's facts when they were read.
pub(crate) fn remember(
    engine: &rillio_streaming_server::Engine,
    file: &(String, i64),
    params: &VideoParams,
    source: rillio_streaming_server::colour::Evidence,
    facts: Option<rillio_streaming_server::colour::FileFacts>,
) -> Result<rillio_streaming_server::colour::ColourRecord, String> {
    let (kind, dv_profile) = kind_of(params)?;
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| format!("the clock is before 1970: {e}"))?
        .as_millis();
    let record = rillio_streaming_server::colour::ColourRecord {
        kind,
        dv_profile,
        source,
        at: u64::try_from(at).map_err(|e| format!("timestamp {at}: {e}"))?,
        facts,
    };
    engine.colour().record(&keys_of(engine, &file.0, file.1), record.clone())?;
    Ok(record)
}

/// What the player has measured of the file it is playing: set by its
/// `loadfile`, consumed by the first full `video-params` of that load.
#[derive(Debug, Default)]
pub(crate) struct Measurement {
    /// The torrent file loaded and not yet measured; `None` once measured,
    /// for a direct url, or when nothing is loaded.
    pending: Option<(String, i64)>,
    /// The url of that load: a report counts only while mpv's `path` is it
    /// (a report of the previous file can still be queued behind the load).
    url: String,
}

impl Measurement {
    /// A new load: measure it if it is a torrent file.
    pub fn loaded(&mut self, url: &str) {
        self.pending = torrent_file_of(url);
        self.url = url.to_owned();
        if self.pending.is_none() {
            tracing::debug!("colour: {url} is not a torrent file of ours; its kind is not remembered");
        }
    }

    pub fn stopped(&mut self) {
        self.pending = None;
    }

    /// Whether a load is waiting to be measured (the caller reads the DV
    /// profile only then).
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// The player reported `video-params` (with the track's DV profile).
    /// Returns the file and its parameters to remember, once per load. A
    /// size-only report waits for the next; a malformed one is logged once
    /// and the load is not measured again.
    pub fn reported(
        &mut self,
        path: Option<&str>,
        video_params: &str,
        dv_profile: Option<&str>,
    ) -> Option<((String, i64), VideoParams)> {
        let file = self.pending.as_ref()?;
        if path != Some(self.url.as_str()) {
            return None;
        }
        match VideoParams::parse(video_params, dv_profile) {
            Ok(Some(params)) => Some((self.pending.take()?, params)),
            Ok(None) => None,
            Err(e) => {
                tracing::error!("colour: {}/{} not measured: {e}", file.0, file.1);
                self.pending = None;
                None
            }
        }
    }
}

/// Remember what the player measured (see [`Measurement::reported`]); every
/// failure is logged, none reaches playback.
pub(crate) fn remember_measured(
    engine: Option<&rillio_streaming_server::Engine>,
    file: &(String, i64),
    params: &VideoParams,
    report: &crate::file_facts::MpvReport,
) {
    let Some(engine) = engine else {
        tracing::error!("colour: {}/{} not remembered: the streaming server is not up", file.0, file.1);
        return;
    };
    // The track list is mpv's by the first frame; a report without it
    // records the kind alone (facts stay as an earlier read left them).
    let facts = report
        .tracks()
        .map(|_| crate::file_facts::facts_from(report, file_len(engine, &file.0, file.1)));
    match remember(engine, file, params, rillio_streaming_server::colour::Evidence::Measured, facts) {
        Ok(record) => tracing::info!(
            "colour: {}/{} measured as {:?} (DV profile {:?})",
            file.0, file.1, record.kind, record.dv_profile
        ),
        Err(e) => tracing::error!("colour: {}/{} not remembered: {e}", file.0, file.1),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // `video-params` exactly as the shipped libmpv (libmpv-20260610) reported
    // it for each sample on 2026-10-25 (see thumbs.rs, where these were
    // recorded). DV_P81 is a 45 s cut of a web release whose frames carry
    // HDR10+ dynamic metadata beside the DV RPU (scene-max-*).
    pub(crate) const DV_P81: &str = r#"{"pixelformat":"yuv420p10","w":3840,"h":1920,"colormatrix":"dolbyvision","colorlevels":"limited","primaries":"bt.2020","gamma":"pq","sig-peak":4.929080,"light":"display","max-cll":808.000000,"max-fall":138.000000,"scene-max-r":154.399994,"scene-max-g":139.100006,"scene-max-b":128.800003,"scene-avg":2.500000,"max-pq-y":0.520391,"avg-pq-y":0.300122}"#;
    const HDR10_LIGHT_LEVELS: &str = r#"{"pixelformat":"yuv420p10","w":1920,"h":960,"colormatrix":"bt.2020-ncl","colorlevels":"limited","primaries":"bt.2020","gamma":"pq","sig-peak":4.926108,"light":"display","min-luma":0.005000,"max-luma":1000.000000,"max-cll":808.000000,"max-fall":138.000000}"#;
    const HLG: &str = r#"{"pixelformat":"yuv420p10","w":1920,"h":960,"colormatrix":"bt.2020-ncl","colorlevels":"limited","primaries":"bt.2020","gamma":"hlg","light":"hlg"}"#;
    const SDR_BT709: &str = r#"{"pixelformat":"yuv420p","w":1920,"h":960,"colormatrix":"bt.709","colorlevels":"limited","primaries":"bt.709","gamma":"bt.1886"}"#;

    fn kind(json: &str, profile: Option<&str>) -> Result<(ColourKind, Option<u8>), String> {
        kind_of(&VideoParams::parse(json, profile)?.expect("a full report"))
    }

    fn with(json: &str, key: &str, value: &str) -> String {
        let mut v: serde_json::Value = serde_json::from_str(json).unwrap();
        v[key] = serde_json::Value::String(value.into());
        v.to_string()
    }

    fn without(json: &str, key: &str) -> String {
        let mut v: serde_json::Value = serde_json::from_str(json).unwrap();
        v.as_object_mut().unwrap().remove(key);
        v.to_string()
    }

    #[test]
    fn each_kind_from_its_sample() {
        assert_eq!(kind(DV_P81, Some("8")), Ok((ColourKind::DolbyVision, Some(8))));
        assert_eq!(kind(HDR10_LIGHT_LEVELS, None), Ok((ColourKind::Hdr10, None)));
        assert_eq!(kind(HLG, None), Ok((ColourKind::Hlg, None)));
        assert_eq!(kind(SDR_BT709, None), Ok((ColourKind::Sdr, None)));
    }

    #[test]
    fn hdr10plus_is_pq_with_dynamic_metadata() {
        // The DV sample's own frame, with the RPU taken away: what is left is
        // PQ with HDR10+ scene metadata.
        let hdr10plus = with(DV_P81, "colormatrix", "bt.2020-ncl");
        assert_eq!(kind(&hdr10plus, None), Ok((ColourKind::Hdr10Plus, None)));
        assert_eq!(kind(&without(&hdr10plus, "scene-max-r"), None), Ok((ColourKind::Hdr10, None)));
    }

    #[test]
    fn a_dv_track_is_dv_even_when_its_rpu_is_not_applied() {
        // vo=null (the prober) leaves the RPU unapplied: the frames read as
        // their HDR10 base layer, the track still reports its profile.
        assert_eq!(kind(HDR10_LIGHT_LEVELS, Some("8")), Ok((ColourKind::DolbyVision, Some(8))));
        assert_eq!(kind(&with(DV_P81, "colormatrix", "bt.2020-ncl"), Some("5")), Ok((ColourKind::DolbyVision, Some(5))));
        // The RPU applied without a profile reported still names DV.
        assert_eq!(kind(DV_P81, None), Ok((ColourKind::DolbyVision, None)));
    }

    #[test]
    fn wide_gamut_sdr_is_sdr() {
        assert_eq!(kind(&with(SDR_BT709, "primaries", "bt.2020"), None), Ok((ColourKind::Sdr, None)));
    }

    #[test]
    fn unknown_and_unclassified_names_are_refused() {
        assert!(kind(&with(SDR_BT709, "gamma", "auto"), None).is_err());
        assert!(kind(&with(SDR_BT709, "colormatrix", "ipt-c2-of-the-future"), None).is_err());
        assert!(kind(&with(HLG, "gamma", "v-log"), None).unwrap_err().contains("v-log"));
    }

    #[test]
    fn a_size_only_report_is_not_yet_a_report() {
        assert_eq!(VideoParams::parse(r#"{"w":3840,"h":1920}"#, Some("5")), Ok(None));
    }

    const IH: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_load_is_measured_once_from_its_first_full_report() {
        let mut m = Measurement::default();
        let url = format!("rillio://{IH}/2");
        m.loaded(&url);
        assert!(m.is_pending());
        // A report of the file before, still queued behind the load: not this one.
        assert!(m.reported(Some("rillio://previous/0"), SDR_BT709, None).is_none());
        // mpv's first report is the container size: not yet.
        assert!(m.reported(Some(&url), r#"{"w":1920,"h":960}"#, None).is_none());
        let (file, params) = m.reported(Some(&url), HLG, None).expect("the first full report is measured");
        assert_eq!(file, (IH.to_owned(), 2));
        assert_eq!(kind_of(&params), Ok((ColourKind::Hlg, None)));
        // Later reports of the same load (a seek, a VO reconfigure) are not.
        assert!(m.reported(Some(&url), SDR_BT709, None).is_none());
        // The next load is its own.
        let next = format!("http://127.0.0.1:11470/{IH}/-1");
        m.loaded(&next);
        assert_eq!(m.reported(Some(&next), SDR_BT709, None).map(|(f, _)| f), Some((IH.to_owned(), -1)));
    }

    #[test]
    fn direct_urls_stopped_loads_and_malformed_reports_are_not_measured() {
        let mut m = Measurement::default();
        let direct = "https://cdn.example.com/movie.mkv";
        m.loaded(direct);
        assert!(m.reported(Some(direct), HLG, None).is_none());
        let url = format!("rillio://{IH}/0");
        m.loaded(&url);
        m.stopped();
        assert!(m.reported(Some(&url), HLG, None).is_none());
        m.loaded(&url);
        assert!(m.reported(Some(&url), "not json", None).is_none());
        assert!(!m.is_pending(), "a malformed report ends the load's measurement (logged once)");
    }

    #[test]
    fn torrent_files_are_named_by_the_byte_plane_and_the_local_route_only() {
        assert_eq!(torrent_file_of(&format!("rillio://{IH}/3")), Some((IH.into(), 3)));
        assert_eq!(torrent_file_of(&format!("http://127.0.0.1:11470/{IH}/0")), Some((IH.into(), 0)));
        assert_eq!(torrent_file_of(&format!("http://127.0.0.1:52811/{}/-1?tr=x", IH.to_uppercase())), Some((IH.into(), -1)));
        assert_eq!(torrent_file_of(&format!("http://localhost:11470/{IH}/2")), Some((IH.into(), 2)));
        // Not ours, not a torrent file, or not one file.
        assert_eq!(torrent_file_of(&format!("http://seedbox.example:11470/{IH}/0")), None);
        assert_eq!(torrent_file_of(&format!("https://127.0.0.1:11470/{IH}/0")), None);
        assert_eq!(torrent_file_of("https://cdn.example.com/movie.mkv"), None);
        assert_eq!(torrent_file_of(&format!("rillio://{IH}/0/extra")), None);
        assert_eq!(torrent_file_of(&format!("http://127.0.0.1:11470/{IH}/-1?f=S01E02")), None);
        assert_eq!(torrent_file_of(&format!("http://127.0.0.1:11470/{IH}/1?tr=x&f=a.mkv")), None);
        assert_eq!(torrent_file_of(&format!("rillio://{IH}/-2")), None);
        assert_eq!(torrent_file_of("rillio://abc/0"), None);
    }
}
