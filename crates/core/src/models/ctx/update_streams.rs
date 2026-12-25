use enclose::enclose;
use futures::FutureExt;
use std::collections::hash_map::Entry;

use crate::constants::STREAMS_STORAGE_KEY;
use crate::models::common::{Loadable, ResourceLoadable};
use crate::models::ctx::{CtxError, CtxStatus};
use crate::runtime::msg::{Action, ActionCtx, CtxAuthResponse, Event, Internal, Msg};
use crate::runtime::{Effect, EffectFuture, Effects, Env, EnvFutureExt};
use crate::types::streams::{StreamsBucket, StreamsItem, StreamsItemKey};

pub fn update_streams<E: Env + 'static>(
    streams: &mut StreamsBucket,
    status: &CtxStatus,
    msg: &Msg,
) -> Effects {
    match msg {
        Msg::Internal(Internal::Logout(_)) => {
            let next_streams = StreamsBucket::default();
            if *streams != next_streams {
                *streams = next_streams;
                Effects::msg(Msg::Internal(Internal::StreamsChanged(false)))
            } else {
                Effects::none().unchanged()
            }
        }
        Msg::Internal(Internal::Disconnect) => {
            // Keep the stream history, drop the owner tag.
            if streams.uid.is_some() {
                streams.uid = None;
                Effects::msg(Msg::Internal(Internal::StreamsChanged(false)))
            } else {
                Effects::none().unchanged()
            }
        }
        Msg::Internal(Internal::StreamLoaded {
            stream,
            stream_request: Some(stream_request),
            meta_item:
                ResourceLoadable {
                    request: meta_request,
                    content: Some(meta_content),
                },
        }) if !meta_content.is_loading() => {
            let meta_id = &meta_request.path.id;
            let video_id = &stream_request.path.id;

            let key = StreamsItemKey {
                meta_id: meta_id.to_owned(),
                video_id: video_id.to_owned(),
            };
            let last_stream_item = match meta_content {
                Loadable::Ready(meta_item) => streams.last_stream_item(video_id, meta_item),
                _ => streams.items.get(&key),
            };
            let last_stream_state = last_stream_item.and_then(|item| item.adjusted_state(stream));
            // The subtitle, audio and speed choices follow the series' NEWEST
            // choice, not the nearest episode's (see
            // StreamsBucket::series_choices).
            let last_stream_state = streams.series_choices(meta_id).apply(last_stream_state);

            let streams_item = StreamsItem {
                stream: stream.to_owned(),
                r#type: meta_request.path.r#type.to_owned(),
                meta_id: meta_id.to_owned(),
                video_id: video_id.to_owned(),
                meta_transport_url: meta_request.base.to_owned(),
                stream_transport_url: stream_request.base.to_owned(),
                state: last_stream_state,
                mtime: E::now(),
            };

            streams.items.insert(key, streams_item);
            Effects::msg(Msg::Internal(Internal::StreamsChanged(false)))
        }
        Msg::Internal(Internal::StreamStateChanged {
            state,
            stream_request: Some(stream_request),
            meta_request: Some(meta_request),
        }) => {
            let meta_id = &meta_request.path.id;
            let video_id = &stream_request.path.id;

            let key = StreamsItemKey {
                meta_id: meta_id.to_owned(),
                video_id: video_id.to_owned(),
            };
            let entry = streams.items.entry(key).and_modify(|item| {
                item.state = Some(state.to_owned());
                // `mtime` is the modification time: a state change is a
                // modification, and series_choices reads recency from it.
                item.mtime = E::now();
            });
            match entry {
                Entry::Occupied(_) => Effects::msg(Msg::Internal(Internal::StreamsChanged(false))),
                _ => Effects::none().unchanged(),
            }
        }
        Msg::Action(Action::Ctx(ActionCtx::SetSeriesAudioLanguage {
            meta_id,
            audio_language,
        })) => {
            if streams.record_series_audio_language(meta_id, audio_language, E::now()) {
                Effects::msg(Msg::Internal(Internal::StreamsChanged(false)))
            } else {
                Effects::none().unchanged()
            }
        }
        Msg::Internal(Internal::StreamsChanged(persisted)) if !persisted => {
            Effects::one(push_streams_to_storage::<E>(streams)).unchanged()
        }
        Msg::Internal(Internal::CtxAuthResult(auth_request, result)) => match (status, result) {
            (CtxStatus::Loading(loading_auth_request), Ok(CtxAuthResponse { auth, .. }))
                if loading_auth_request == auth_request =>
            {
                let next_streams = StreamsBucket::new(Some(auth.user.id.to_owned()));
                if *streams != next_streams {
                    *streams = next_streams;
                    Effects::msg(Msg::Internal(Internal::StreamsChanged(false)))
                } else {
                    Effects::none().unchanged()
                }
            }
            _ => Effects::none().unchanged(),
        },
        _ => Effects::none().unchanged(),
    }
}

fn push_streams_to_storage<E: Env + 'static>(streams: &StreamsBucket) -> Effect {
    EffectFuture::Sequential(
        E::set_storage(STREAMS_STORAGE_KEY, Some(&streams))
            .map(enclose!((streams.uid => uid) move |result| match result {
                Ok(_) => Msg::Event(Event::StreamsPushedToStorage { uid }),
                Err(error) => Msg::Event(Event::Error {
                    error: CtxError::from(error),
                    source: Box::new(Event::StreamsPushedToStorage { uid }),
                })
            }))
            .boxed_env(),
    )
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::addon::{ResourcePath, ResourceRequest};
    use crate::types::resource::{
        MetaItem, MetaItemPreview, Stream, StreamBehaviorHints, StreamSource, Video,
    };
    use crate::types::streams::StreamItemState;
    use crate::unit_tests::TestEnv;
    use chrono::Duration;

    const EPISODES: [&str; 2] = ["tt1:1:1", "tt1:1:2"];

    fn stream_of(video_id: &str) -> Stream {
        Stream {
            source: StreamSource::Url {
                url: format!("https://example.com/{video_id}.mkv")
                    .parse()
                    .unwrap(),
            },
            name: None,
            description: None,
            thumbnail: None,
            subtitles: vec![],
            behavior_hints: StreamBehaviorHints::default(),
        }
    }

    fn request(resource: &str, id: &str) -> ResourceRequest {
        ResourceRequest::new(
            "https://addon.example/manifest.json".parse().unwrap(),
            ResourcePath::without_extra(resource, "series", id),
        )
    }

    fn stream_loaded(video_id: &str) -> Msg {
        Msg::Internal(Internal::StreamLoaded {
            stream: stream_of(video_id),
            stream_request: Some(request("stream", video_id)),
            meta_item: ResourceLoadable {
                request: request("meta", "tt1"),
                content: Some(Loadable::Ready(MetaItem {
                    preview: MetaItemPreview {
                        id: "tt1".to_owned(),
                        ..Default::default()
                    },
                    videos: EPISODES
                        .iter()
                        .map(|id| Video {
                            id: id.to_string(),
                            ..Default::default()
                        })
                        .collect(),
                })),
            },
        })
    }

    #[test]
    fn stream_loaded_gives_an_episode_opened_before_the_series_newest_speed() {
        let _env_mutex = TestEnv::reset().expect("Should have exclusive lock to TestEnv");
        let item = |video_id: &str, minutes_ago: i64, state: Option<StreamItemState>| {
            (
                StreamsItemKey {
                    meta_id: "tt1".to_owned(),
                    video_id: video_id.to_owned(),
                },
                StreamsItem {
                    stream: stream_of(video_id),
                    r#type: "series".to_owned(),
                    meta_id: "tt1".to_owned(),
                    video_id: video_id.to_owned(),
                    meta_transport_url: request("meta", "tt1").base,
                    stream_transport_url: request("stream", video_id).base,
                    state,
                    mtime: TestEnv::now() - Duration::minutes(minutes_ago),
                },
            )
        };
        let mut streams = StreamsBucket {
            uid: None,
            items: [
                item(EPISODES[1], 9, None),
                item(
                    EPISODES[0],
                    1,
                    Some(StreamItemState {
                        playback_speed: Some(1.5),
                        ..Default::default()
                    }),
                ),
            ]
            .into_iter()
            .collect(),
        };
        let _ =
            update_streams::<TestEnv>(&mut streams, &CtxStatus::Ready, &stream_loaded(EPISODES[1]));
        let (key, _) = item(EPISODES[1], 0, None);
        let speed = streams.items[&key]
            .state
            .as_ref()
            .and_then(|state| state.playback_speed);
        assert_eq!(speed, Some(1.5));
    }
}
