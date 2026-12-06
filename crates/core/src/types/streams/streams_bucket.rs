use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_with::serde_as;

use crate::types::profile::UID;
use crate::types::resource::MetaItem;
use crate::types::streams::{StreamItemState, StreamsItem, SubtitleChoice};

#[derive(Default, Debug, Clone, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamsItemKey {
    pub meta_id: String,
    pub video_id: String,
}

#[serde_as]
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamsBucket {
    pub uid: UID,
    #[serde_as(as = "Vec<(_, _)>")]
    pub items: HashMap<StreamsItemKey, StreamsItem>,
}

impl StreamsBucket {
    pub fn new(uid: UID) -> Self {
        StreamsBucket {
            uid,
            items: HashMap::new(),
        }
    }

    pub fn last_stream_item(&self, video_id: &str, meta_item: &MetaItem) -> Option<&StreamsItem> {
        match meta_item.videos.len() {
            0 => self.items.get(&StreamsItemKey {
                meta_id: meta_item.preview.id.to_string(),
                video_id: video_id.to_owned(),
            }),
            _ => meta_item
                .videos
                .iter()
                .position(|video| video.id == video_id)
                .and_then(|max_index| {
                    meta_item.videos[max_index.saturating_sub(30)..=max_index]
                        .iter()
                        .rev()
                        .find_map(|video| {
                            self.items.get(&StreamsItemKey {
                                meta_id: meta_item.preview.id.to_string(),
                                video_id: video.id.to_string(),
                            })
                        })
                }),
        }
    }

    /// The viewer's newest explicit subtitle and audio choices anywhere in a
    /// series, each from the most recently modified item that carries one.
    ///
    /// The choices are series-level, so they cannot come from
    /// [`Self::last_stream_item`] alone: that prefers the episode's OWN older
    /// item (opened once before any choice was made, its state empty or an
    /// older choice) over the episode where the viewer chose last. Recency is
    /// the item's `mtime`, which every state change refreshes
    /// (update_streams `StreamStateChanged`).
    pub fn series_choices(&self, meta_id: &str) -> SeriesChoices {
        let newest = |pick: fn(&StreamItemState) -> bool| {
            self.items
                .values()
                .filter(|item| item.meta_id == meta_id)
                .filter_map(|item| item.state.as_ref().map(|state| (item.mtime, state)))
                .filter(|(_, state)| pick(state))
                .max_by_key(|(mtime, _)| *mtime)
                .map(|(_, state)| state)
        };
        SeriesChoices {
            subtitle: newest(|state| state.subtitle_choice.is_some())
                .and_then(|state| state.subtitle_choice.clone()),
            audio_language: newest(|state| state.audio_language.is_some())
                .and_then(|state| state.audio_language.clone()),
        }
    }
}

/// See [`StreamsBucket::series_choices`].
#[derive(Default, Debug, Clone, PartialEq)]
pub struct SeriesChoices {
    pub subtitle: Option<SubtitleChoice>,
    pub audio_language: Option<String>,
}

impl SeriesChoices {
    /// Puts the series' newest choices into a freshly built stream state.
    /// Where a choice is newer than the one the state was built with, the
    /// state's id-based track for that kind is dropped too: it was picked
    /// under the older choice and would otherwise outrank the new one (the
    /// web player applies a saved track id before the series choice).
    pub fn apply(self, state: Option<StreamItemState>) -> Option<StreamItemState> {
        if self.subtitle.is_none() && self.audio_language.is_none() {
            return state;
        }
        let mut state = state.unwrap_or_default();
        if self.subtitle.is_some() && state.subtitle_choice != self.subtitle {
            state.subtitle_choice = self.subtitle;
            state.subtitle_track = None;
        }
        if self.audio_language.is_some() && state.audio_language != self.audio_language {
            state.audio_language = self.audio_language;
            state.audio_track = None;
        }
        Some(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::resource::{Stream, StreamBehaviorHints, StreamSource};
    use crate::types::streams::SubtitleTrack;
    use chrono::{TimeZone, Utc};

    fn item(
        video: &str,
        minute: u32,
        state: Option<StreamItemState>,
    ) -> (StreamsItemKey, StreamsItem) {
        let key = StreamsItemKey {
            meta_id: "tt1".to_owned(),
            video_id: video.to_owned(),
        };
        let item = StreamsItem {
            stream: Stream {
                source: StreamSource::Url {
                    url: format!("https://example.com/{video}.mkv").parse().unwrap(),
                },
                name: None,
                description: None,
                thumbnail: None,
                subtitles: vec![],
                behavior_hints: StreamBehaviorHints::default(),
            },
            r#type: "series".to_owned(),
            meta_id: "tt1".to_owned(),
            video_id: video.to_owned(),
            meta_transport_url: "https://addon.example/manifest.json".parse().unwrap(),
            stream_transport_url: "https://addon.example/manifest.json".parse().unwrap(),
            state,
            mtime: Utc.with_ymd_and_hms(2026, 12, 6, 12, minute, 0).unwrap(),
        };
        (key, item)
    }

    fn sdh() -> SubtitleChoice {
        SubtitleChoice::Track {
            language: Some("eng".to_owned()),
            embedded: true,
            forced: false,
            hearing_impaired: true,
            title_words: vec!["english".to_owned()],
        }
    }

    #[test]
    fn the_newest_choice_wins_over_an_episodes_own_older_item() {
        // Episode 2 was opened first (no choice), then SDH was chosen on
        // episode 1: episode 2 must get SDH, not its own empty state.
        let bucket = StreamsBucket {
            uid: None,
            items: [
                item("tt1:1:2", 0, None),
                item(
                    "tt1:1:1",
                    5,
                    Some(StreamItemState {
                        subtitle_choice: Some(sdh()),
                        ..Default::default()
                    }),
                ),
            ]
            .into_iter()
            .collect(),
        };
        let choices = bucket.series_choices("tt1");
        assert_eq!(choices.subtitle, Some(sdh()));
        let state = choices.apply(None).unwrap();
        assert_eq!(state.subtitle_choice, Some(sdh()));
    }

    #[test]
    fn a_newer_off_replaces_an_older_track_and_its_saved_id() {
        let bucket = StreamsBucket {
            uid: None,
            items: [
                item(
                    "tt1:1:1",
                    0,
                    Some(StreamItemState {
                        subtitle_choice: Some(sdh()),
                        audio_language: Some("jpn".to_owned()),
                        ..Default::default()
                    }),
                ),
                item(
                    "tt1:1:2",
                    9,
                    Some(StreamItemState {
                        subtitle_choice: Some(SubtitleChoice::Off),
                        ..Default::default()
                    }),
                ),
            ]
            .into_iter()
            .collect(),
        };
        // Episode 1's own state, rebuilt on reopening: same source, so it kept
        // its track id, which was picked under the older SDH choice.
        let own = StreamItemState {
            subtitle_track: Some(SubtitleTrack {
                id: "EMBEDDED_3".to_owned(),
                embedded: true,
                language: Some("eng".to_owned()),
            }),
            subtitle_choice: Some(sdh()),
            audio_language: Some("jpn".to_owned()),
            playback_speed: Some(1.25),
            ..Default::default()
        };
        let state = bucket.series_choices("tt1").apply(Some(own)).unwrap();
        assert_eq!(state.subtitle_choice, Some(SubtitleChoice::Off));
        assert_eq!(state.subtitle_track, None);
        // Untouched: the audio choice is still the newest one, and the rest.
        assert_eq!(state.audio_language, Some("jpn".to_owned()));
        assert_eq!(state.playback_speed, Some(1.25));
    }

    #[test]
    fn no_choice_in_the_series_leaves_the_state_alone() {
        let bucket = StreamsBucket {
            uid: None,
            items: [item("tt1:1:1", 0, None)].into_iter().collect(),
        };
        assert_eq!(bucket.series_choices("tt1"), SeriesChoices::default());
        assert_eq!(bucket.series_choices("tt1").apply(None), None);
    }
}
