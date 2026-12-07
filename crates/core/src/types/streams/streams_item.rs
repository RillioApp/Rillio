use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use url::Url;

use crate::types::resource::Stream;

#[serde_as]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamsItem {
    pub stream: Stream,
    pub r#type: String,
    pub meta_id: String,
    pub video_id: String,
    pub meta_transport_url: Url,
    pub stream_transport_url: Url,
    pub state: Option<StreamItemState>,
    /// Modification time
    #[serde(rename = "_mtime")]
    pub mtime: DateTime<Utc>,
}

/// StreamItemState is to be used when user intentionally changes some values from the defaults,
/// so that they would be persisted and restored when returning to the same stream,
/// or some of them reapplied when moving to the next video/stream.
#[derive(Default, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamItemState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_track: Option<SubtitleTrack>,
    /// In milliseconds
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_delay: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Subtitles size, platform dependent units
    pub subtitle_size: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Vertical offset of the subtitles, platform dependent units
    pub subtitle_offset: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_track: Option<AudioTrack>,
    /// In milliseconds
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_delay: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_speed: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_type: Option<String>,
    /// The viewer's last EXPLICIT subtitle choice in this series: off, or a
    /// track described by its traits (language, forced, SDH, embedded or
    /// addon, title words) rather than by its id, so the next episode, even
    /// from another source, can pick the closest track it has. Series-level
    /// like `playback_speed`: carried to every later episode by
    /// [`StreamsItem::adjusted_state`]. `None` = no explicit choice yet (the
    /// global subtitles language applies). A stored value that does not parse
    /// (an older or damaged shape) reads as `None`, logged, never an error:
    /// it must not cost the viewer the rest of the streams bucket.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_choice"
    )]
    pub subtitle_choice: Option<SubtitleChoice>,
    /// The language of the viewer's last EXPLICIT audio track choice in this
    /// series, carried across episodes the same way as `subtitle_choice`.
    /// A pick of a track without a language is recorded as "und" (ISO 639-2
    /// undetermined), so an older language does not outlive it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_choice"
    )]
    pub audio_language: Option<String>,
}

/// A subtitle choice that outlives the stream it was made on (see
/// [`StreamItemState::subtitle_choice`]). The web player owns the matching
/// (routes/Player/subtitleChoice.js); the core only keeps the record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SubtitleChoice {
    /// "No subtitles" was chosen: a choice, not the absence of one.
    Off,
    #[serde(rename_all = "camelCase")]
    Track {
        /// The track's language as the player reported it (any spelling),
        /// `None` for a track that carries no language code.
        #[serde(default)]
        language: Option<String>,
        /// Embedded in the file (true) or an addon/local track (false).
        #[serde(default)]
        embedded: bool,
        /// A forced (partial: signs, foreign lines) track.
        #[serde(default)]
        forced: bool,
        /// An SDH / hearing-impaired track.
        #[serde(default)]
        hearing_impaired: bool,
        /// The distinguishing words of the track's title, lowercased.
        #[serde(default)]
        title_words: Vec<String>,
    },
    /// AI subtitles (recognized on the device from the audio), from the
    /// audio track in `audio_language`: the next episode generates from its
    /// track in that language.
    #[serde(rename_all = "camelCase")]
    Ai {
        /// The language of the audio track the transcript was made from, as
        /// the player reported it; `None` for a track that carries none.
        #[serde(default)]
        audio_language: Option<String>,
    },
}

/// Deserializes an optional value, reading anything that does not parse as
/// `None` (with a warning) instead of failing the whole record.
fn lenient_choice<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| match serde_json::from_value::<T>(value.clone()) {
        Ok(parsed) => Some(parsed),
        Err(error) => {
            tracing::warn!(%error, %value, "ignoring an unreadable stored track choice");
            None
        }
    }))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleTrack {
    /// Id of the subtitle track
    pub id: String,
    /// Flag indicating whether this is an embedded subtitles or an addon subtitle
    pub embedded: bool,
    /// Optional string indicating subtitle language.
    /// This value should be used when playing next stream with the same bingeGroup
    /// and user had selected an embedded subtitle previously, as next stream in the same bingeGroup
    /// usually will have the same embedded subtitle tracks, but might be the case that
    /// they are not in the same order, and just checking based on id might select an incorrect track.
    /// Thus when setting the embedded subtitle based on stream state,
    /// we should set it based on id and language.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrack {
    /// Id of the audio track
    pub id: String,
    /// Optional string indicating audio language.
    /// This value should be used when playing next stream with the same bingeGroup
    /// and user had selected an audio track previously, as next stream in the same bingeGroup
    /// usually will have the same audio tracks, but might be the case that they are not
    /// in the same order, and just checking based on id might select an incorrect track.
    /// Thus when setting the audio track based on stream state,
    /// we should set it based on id and language.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

impl StreamsItem {
    /// Retrieve adjusted stream state based on given stream:
    ///     If stream source is the same we want to retain the same state;
    ///     If stream binge group matches we want to retain same state except
    ///         for subtitle and audio delay, as these are not relevant when playing
    ///         a stream for next binge video as audio/subtitle sync might be different,
    ///         but we want to retain track ids as next binge group might have
    ///         the same embedded tracks with same ids;
    ///     Otherwise retain only playback speed, player type and the viewer's subtitle and
    ///         audio choices as these should not change regardless of the video, since you
    ///         usually want to maintain these throughout the whole series (the choices are
    ///         described by traits, not track ids, so they apply to any source);
    #[inline]
    pub fn adjusted_state(&self, new_stream: &Stream) -> Option<StreamItemState> {
        self.state.clone().map(|state| {
            let is_source_match = self.stream.is_source_match(new_stream);
            let is_binge_match = self.stream.is_binge_match(new_stream);
            if is_source_match {
                return state;
            } else if is_binge_match {
                return StreamItemState {
                    subtitle_track: state.subtitle_track.filter(|track| track.embedded),
                    subtitle_delay: None,
                    audio_delay: None,
                    ..state
                };
            }
            StreamItemState {
                playback_speed: state.playback_speed,
                player_type: state.player_type,
                subtitle_choice: state.subtitle_choice,
                audio_language: state.audio_language,
                ..Default::default()
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::resource::{StreamBehaviorHints, StreamSource};

    fn url_stream(url: &str) -> Stream {
        Stream {
            source: StreamSource::Url {
                url: url.parse().unwrap(),
            },
            name: None,
            description: None,
            thumbnail: None,
            subtitles: vec![],
            behavior_hints: StreamBehaviorHints::default(),
        }
    }

    fn item_with(state: StreamItemState) -> StreamsItem {
        StreamsItem {
            stream: url_stream("https://example.com/s01e01.mkv"),
            r#type: "series".to_owned(),
            meta_id: "tt1".to_owned(),
            video_id: "tt1:1:1".to_owned(),
            meta_transport_url: "https://addon.example/manifest.json".parse().unwrap(),
            stream_transport_url: "https://addon.example/manifest.json".parse().unwrap(),
            state: Some(state),
            mtime: Utc::now(),
        }
    }

    #[test]
    fn choices_follow_the_series_to_another_source() {
        let state = StreamItemState {
            subtitle_track: Some(SubtitleTrack {
                id: "EMBEDDED_3".to_owned(),
                embedded: true,
                language: Some("eng".to_owned()),
            }),
            subtitle_choice: Some(SubtitleChoice::Off),
            audio_language: Some("jpn".to_owned()),
            ..Default::default()
        };
        let adjusted = item_with(state)
            .adjusted_state(&url_stream("https://other.example/s01e02.mkv"))
            .unwrap();
        // The id-based track is specific to the old source; the choices are not.
        assert_eq!(adjusted.subtitle_track, None);
        assert_eq!(adjusted.subtitle_choice, Some(SubtitleChoice::Off));
        assert_eq!(adjusted.audio_language, Some("jpn".to_owned()));
    }

    #[test]
    fn a_track_choice_round_trips() {
        let json = serde_json::json!({
            "subtitleChoice": {
                "kind": "track",
                "language": "eng",
                "embedded": false,
                "forced": false,
                "hearingImpaired": true,
                "titleWords": ["sdh"],
            }
        });
        let state: StreamItemState = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(
            state.subtitle_choice,
            Some(SubtitleChoice::Track {
                language: Some("eng".to_owned()),
                embedded: false,
                forced: false,
                hearing_impaired: true,
                title_words: vec!["sdh".to_owned()],
            })
        );
        assert_eq!(serde_json::to_value(&state).unwrap(), json);
    }

    /// "AI from the English audio" is a series choice like any other: it
    /// round-trips and follows the series to another source.
    #[test]
    fn an_ai_choice_round_trips_and_follows_the_series() {
        let json = serde_json::json!({ "subtitleChoice": { "kind": "ai", "audioLanguage": "eng" } });
        let state: StreamItemState = serde_json::from_value(json.clone()).unwrap();
        let ai = SubtitleChoice::Ai { audio_language: Some("eng".to_owned()) };
        assert_eq!(state.subtitle_choice, Some(ai.clone()));
        assert_eq!(serde_json::to_value(&state).unwrap(), json);
        let adjusted = item_with(state)
            .adjusted_state(&url_stream("https://other.example/s01e02.mkv"))
            .unwrap();
        assert_eq!(adjusted.subtitle_choice, Some(ai));
    }

    #[test]
    fn an_unreadable_choice_reads_as_none_and_keeps_the_rest() {
        let json = serde_json::json!({
            "subtitleChoice": { "kind": "shouting" },
            "audioLanguage": 42,
            "playbackSpeed": 1.5,
        });
        let state: StreamItemState = serde_json::from_value(json).unwrap();
        assert_eq!(state.subtitle_choice, None);
        assert_eq!(state.audio_language, None);
        assert_eq!(state.playback_speed, Some(1.5));
    }

    #[test]
    fn an_old_record_without_choices_still_reads() {
        let json = serde_json::json!({ "subtitleTrack": { "id": "1", "embedded": true } });
        let state: StreamItemState = serde_json::from_value(json).unwrap();
        assert_eq!(state.subtitle_choice, None);
        assert_eq!(state.audio_language, None);
        assert!(state.subtitle_track.is_some());
    }
}
