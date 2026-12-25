use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;

use crate::types::profile::UID;
use crate::types::resource::MetaItem;
use crate::types::streams::{StreamItemState, StreamsItem, SubtitleChoice};

/// How many episodes back [`StreamsBucket::last_stream_item`] looks for the
/// stream an episode continues from.
const LAST_STREAM_WINDOW: usize = 30;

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
                    meta_item.videos[max_index.saturating_sub(LAST_STREAM_WINDOW)..=max_index]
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

    /// [`Self::last_stream_item`] for every video of `meta_item`, in its
    /// order, in one pass over the videos (the per-video call is a search
    /// per video, quadratic on a long-running show's thousand episodes).
    pub fn last_stream_items(&self, meta_item: &MetaItem) -> Vec<Option<&StreamsItem>> {
        let mut last: Option<(usize, &StreamsItem)> = None;
        meta_item
            .videos
            .iter()
            .enumerate()
            .map(|(index, video)| {
                if let Some(item) = self.items.get(&StreamsItemKey {
                    meta_id: meta_item.preview.id.to_string(),
                    video_id: video.id.to_string(),
                }) {
                    last = Some((index, item));
                }
                last.filter(|(at, _)| index - at <= LAST_STREAM_WINDOW)
                    .map(|(_, item)| item)
            })
            .collect()
    }

    /// The stream the viewer played last anywhere in a title: its newest
    /// item by `mtime` (loading a stream refreshes it, update_streams
    /// `StreamLoaded`). The anchor of the episode list's Preload, which picks
    /// the next stream as the player does for the next episode
    /// (`next_stream_update`: the same addon, [`Stream::is_binge_match`]).
    /// Unlike [`Self::last_stream_item`] it does not look for the nearest
    /// earlier episode: the player continues from what is playing now.
    ///
    /// [`Stream::is_binge_match`]: crate::types::resource::Stream::is_binge_match
    pub fn last_played_item(&self, meta_id: &str) -> Option<&StreamsItem> {
        self.items
            .values()
            .filter(|item| item.meta_id == meta_id)
            .max_by_key(|item| item.mtime)
    }

    /// The viewer's newest explicit subtitle, audio and playback speed choices
    /// anywhere in a series, each from the most recently modified item that
    /// carries one (going back to 1x is saved as a speed of 1, a choice too).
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
            playback_speed: newest(|state| state.playback_speed.is_some())
                .and_then(|state| state.playback_speed),
        }
    }

    /// Records an explicit audio language choice made outside the player
    /// (the streams page's language picker) as the series' newest audio
    /// choice, on the title's newest item ([`Self::last_played_item`], so
    /// the binge anchor stays the same item) with `now` as its `mtime`:
    /// [`Self::series_choices`] then returns it, exactly as if the viewer
    /// had picked a track in that language in the player. The item's saved
    /// track id is dropped, as [`SeriesChoices::apply`] drops one picked
    /// under an older choice. Returns whether anything changed; a title
    /// never played has no item and keeps nothing (the global audio
    /// language is then the whole answer).
    pub fn record_series_audio_language(
        &mut self,
        meta_id: &str,
        audio_language: &str,
        now: DateTime<Utc>,
    ) -> bool {
        if self.series_choices(meta_id).audio_language.as_deref() == Some(audio_language) {
            return false;
        }
        let Some(key) = self.last_played_item(meta_id).map(|item| StreamsItemKey {
            meta_id: item.meta_id.to_owned(),
            video_id: item.video_id.to_owned(),
        }) else {
            return false;
        };
        let item = self
            .items
            .get_mut(&key)
            .expect("the newest item was just found under its own key");
        let mut state = item.state.take().unwrap_or_default();
        state.audio_language = Some(audio_language.to_owned());
        state.audio_track = None;
        item.state = Some(state);
        item.mtime = now;
        true
    }
}

/// See [`StreamsBucket::series_choices`].
#[derive(Default, Debug, Clone, PartialEq)]
pub struct SeriesChoices {
    pub subtitle: Option<SubtitleChoice>,
    pub audio_language: Option<String>,
    pub playback_speed: Option<f32>,
}

impl SeriesChoices {
    /// Puts the series' newest choices into a freshly built stream state.
    /// Where a choice is newer than the one the state was built with, the
    /// state's id-based track for that kind is dropped too: it was picked
    /// under the older choice and would otherwise outrank the new one (the
    /// web player applies a saved track id before the series choice).
    pub fn apply(self, state: Option<StreamItemState>) -> Option<StreamItemState> {
        if self == Self::default() {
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
        state.playback_speed = self.playback_speed.or(state.playback_speed);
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

    fn at_speed(playback_speed: f32) -> Option<StreamItemState> {
        Some(StreamItemState {
            playback_speed: Some(playback_speed),
            ..Default::default()
        })
    }

    #[test]
    fn series_choices_give_the_newest_speed_over_an_episodes_own_empty_item() {
        // Episode 2 was opened first (no choice), then 1.5x was picked on
        // episode 1: episode 2 plays at 1.5x.
        let bucket = StreamsBucket {
            uid: None,
            items: [item("tt1:1:2", 0, None), item("tt1:1:1", 5, at_speed(1.5))]
                .into_iter()
                .collect(),
        };
        assert_eq!(bucket.series_choices("tt1").apply(None), at_speed(1.5));
    }

    #[test]
    fn series_choices_give_a_newer_normal_speed_over_an_older_one() {
        // Back to 1x is a choice, not the absence of one.
        let bucket = StreamsBucket {
            uid: None,
            items: [
                item("tt1:1:1", 0, at_speed(1.5)),
                item("tt1:1:2", 5, at_speed(1.0)),
            ]
            .into_iter()
            .collect(),
        };
        assert_eq!(
            bucket.series_choices("tt1").apply(at_speed(1.5)),
            at_speed(1.0)
        );
    }

    #[test]
    fn series_choices_without_a_speed_leave_the_speed_alone() {
        let bucket = StreamsBucket {
            uid: None,
            items: [item(
                "tt1:1:1",
                0,
                Some(StreamItemState {
                    subtitle_choice: Some(SubtitleChoice::Off),
                    ..Default::default()
                }),
            )]
            .into_iter()
            .collect(),
        };
        let choices = bucket.series_choices("tt1");
        let state = choices.clone().apply(at_speed(1.25)).unwrap();
        assert_eq!(state.playback_speed, Some(1.25));
        assert_eq!(choices.apply(None).unwrap().playback_speed, None);
    }

    #[test]
    fn the_last_played_item_is_the_newest_of_the_title_whatever_the_episode() {
        let mut other = item("tt2:1:1", 30, None);
        other.0.meta_id = "tt2".to_owned();
        other.1.meta_id = "tt2".to_owned();
        let bucket = StreamsBucket {
            uid: None,
            items: [
                item("tt1:1:3", 2, None),
                item("tt1:1:1", 7, None),
                item("tt1:1:2", 4, None),
                // Newer, but another title.
                other,
            ]
            .into_iter()
            .collect(),
        };
        let last = bucket.last_played_item("tt1").expect("an item of tt1");
        assert_eq!(last.video_id, "tt1:1:1");
        assert!(bucket.last_played_item("tt3").is_none());
    }

    #[test]
    fn last_stream_items_is_last_stream_item_for_every_video_in_one_pass() {
        use crate::types::resource::{MetaItem, MetaItemPreview, Video};
        // 80 episodes; items on a few, spaced so some videos are more than
        // 30 episodes past the last item (no item), some within.
        let videos: Vec<Video> = (1..=80)
            .map(|n| Video {
                id: format!("tt1:1:{n}"),
                ..Default::default()
            })
            .collect();
        let meta_item = MetaItem {
            preview: MetaItemPreview {
                id: "tt1".to_owned(),
                ..Default::default()
            },
            videos,
        };
        let bucket = StreamsBucket {
            uid: None,
            items: [
                item("tt1:1:3", 0, None),
                item("tt1:1:5", 1, None),
                item("tt1:1:40", 2, None),
            ]
            .into_iter()
            .collect(),
        };
        let one_pass = bucket.last_stream_items(&meta_item);
        assert_eq!(one_pass.len(), meta_item.videos.len());
        for (video, found) in meta_item.videos.iter().zip(one_pass.iter()) {
            assert_eq!(
                found.map(|item| &item.video_id),
                bucket
                    .last_stream_item(&video.id, &meta_item)
                    .map(|item| &item.video_id),
                "video {}",
                video.id
            );
        }
        // Spot checks: before any item, within 30, and past the window.
        assert!(one_pass[1].is_none());
        assert_eq!(
            one_pass[34].map(|item| item.video_id.as_str()),
            Some("tt1:1:5")
        );
        assert!(one_pass[35].is_none());
        assert_eq!(
            one_pass[69].map(|item| item.video_id.as_str()),
            Some("tt1:1:40")
        );
        assert!(one_pass[70].is_none());
    }

    #[test]
    fn a_language_picked_outside_the_player_becomes_the_series_choice() {
        let mut bucket = StreamsBucket {
            uid: None,
            items: [
                item(
                    "tt1:1:1",
                    0,
                    Some(StreamItemState {
                        audio_language: Some("jpn".to_owned()),
                        ..Default::default()
                    }),
                ),
                // The newest item, opened without any choice yet.
                item("tt1:1:2", 9, None),
            ]
            .into_iter()
            .collect(),
        };
        let now = Utc.with_ymd_and_hms(2026, 12, 6, 13, 0, 0).unwrap();
        assert!(bucket.record_series_audio_language("tt1", "eng", now));
        assert_eq!(
            bucket.series_choices("tt1").audio_language,
            Some("eng".to_owned())
        );
        // Written on the newest item: the binge anchor does not move.
        let last = bucket.last_played_item("tt1").unwrap();
        assert_eq!(last.video_id, "tt1:1:2");
        assert_eq!(last.mtime, now);
        // The same choice again changes nothing.
        assert!(!bucket.record_series_audio_language("tt1", "eng", now));
    }

    #[test]
    fn a_picked_language_drops_the_newest_items_saved_audio_track() {
        use crate::types::streams::AudioTrack;
        let mut bucket = StreamsBucket {
            uid: None,
            items: [item(
                "tt1:1:1",
                0,
                Some(StreamItemState {
                    audio_track: Some(AudioTrack {
                        id: "EMBEDDED_2".to_owned(),
                        language: Some("jpn".to_owned()),
                    }),
                    audio_language: Some("jpn".to_owned()),
                    playback_speed: Some(1.5),
                    ..Default::default()
                }),
            )]
            .into_iter()
            .collect(),
        };
        let now = Utc.with_ymd_and_hms(2026, 12, 6, 13, 0, 0).unwrap();
        assert!(bucket.record_series_audio_language("tt1", "ita", now));
        let state = bucket
            .last_played_item("tt1")
            .unwrap()
            .state
            .clone()
            .unwrap();
        assert_eq!(state.audio_language, Some("ita".to_owned()));
        assert_eq!(state.audio_track, None);
        assert_eq!(state.playback_speed, Some(1.5));
    }

    #[test]
    fn a_title_never_played_keeps_no_picked_language() {
        let mut bucket = StreamsBucket::default();
        let now = Utc.with_ymd_and_hms(2026, 12, 6, 13, 0, 0).unwrap();
        assert!(!bucket.record_series_audio_language("tt1", "eng", now));
        assert!(bucket.items.is_empty());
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
