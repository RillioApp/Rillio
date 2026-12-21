use std::iter;

use crate::model::deep_links_ext::DeepLinksExt;

use either::Either;
use itertools::Itertools;
use serde::Serialize;
use url::Url;
#[cfg(feature = "wasm")]
use {gloo_utils::format::JsValueSerdeExt, rillio_core::runtime::Env, wasm_bindgen::JsValue};

use rillio_core::runtime::EnvError;
use rillio_core::{
    constants::META_RESOURCE_NAME,
    deep_links::{MetaItemDeepLinks, StreamDeepLinks, VideoDeepLinks},
    models::{
        common::{Loadable, ResourceError, ResourceLoadable},
        ctx::Ctx,
        meta_details::{MetaDetails, Selected as MetaDetailsSelected},
        streaming_server::StreamingServer,
    },
    types::{library::LibraryItem, rating::RatingInfo},
};

mod model {
    use super::*;
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct ManifestPreview<'a> {
        pub id: &'a String,
        pub name: &'a String,
        pub logo: &'a Option<Url>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct DescriptorPreview<'a> {
        pub manifest: ManifestPreview<'a>,
        pub transport_url: &'a Url,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct Stream<'a> {
        #[serde(flatten)]
        pub stream: &'a rillio_core::types::resource::Stream,
        /// Watch progress percentage
        pub progress: Option<f64>,
        pub deep_links: StreamDeepLinks,
        /// Whether or not this is a stream the user has already played
        /// Only 1 stream can be the last used one!
        ///
        /// Find out more about how we select it from the StreamsBucket in the core's model.
        pub last_used: Option<bool>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct Video<'a> {
        #[serde(flatten)]
        pub video: &'a rillio_core::types::resource::Video,
        pub upcoming: bool,
        pub watched: bool,
        // Watch progress percentage
        pub progress: Option<f64>,
        pub scheduled: bool,
        pub deep_links: VideoDeepLinks,
        /// The torrent this title was last played from, at or before this
        /// video: the infoHash of the StreamsBucket's `last_stream_item`, the
        /// same stream `last_stream` below names once this video is the
        /// selected one. The episode list's Preload ranks with it exactly as
        /// the streams page does when Watch opens that episode (the web
        /// ranking's continuity term), without loading the episode's streams
        /// into this model. `None` when nothing was played yet or the last
        /// stream is not a torrent.
        pub last_stream_info_hash: Option<String>,
    }
    /// The stream this title was played with last, and where it came from.
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct BingeAnchor<'a> {
        pub video_id: &'a String,
        pub stream: &'a rillio_core::types::resource::Stream,
        /// The addon that listed it (the player asks the same one for the
        /// next episode's streams).
        pub stream_transport_url: &'a Url,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct MetaItem<'a> {
        #[serde(flatten)]
        pub meta_item: &'a rillio_core::types::resource::MetaItem,
        pub videos: Vec<Video<'a>>,
        pub trailer_streams: Vec<Stream<'a>>,
        pub in_library: bool,
        pub watched: bool,
        pub deep_links: MetaItemDeepLinks,
        /// The newest stream played in this title (StreamsBucket
        /// `last_played_item`): the episode list's Preload picks another
        /// episode's stream from it the way the player picks the next
        /// episode's (the same addon, the binge match). `None` when nothing
        /// of this title was played yet.
        pub binge_anchor: Option<BingeAnchor<'a>>,
        /// The language of the viewer's newest explicit audio choice in
        /// this title (StreamsBucket `series_choices`: a track picked in the
        /// player, or a language picked on the streams page), as recorded
        /// ("und" for a pick without a language). The web stream ranking
        /// wants this language first, the player picks its track. `None`
        /// when there is no choice yet.
        pub series_audio_language: Option<String>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct ResourceLoadable<'a, T> {
        pub content: Loadable<T, &'a ResourceError>,
        pub addon: DescriptorPreview<'a>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct MetaExtension<'a> {
        pub url: &'a Url,
        pub name: &'a String,
        pub addon: DescriptorPreview<'a>,
    }

    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct MetaDetails<'a> {
        pub selected: &'a Option<MetaDetailsSelected>,
        pub meta_item: Option<ResourceLoadable<'a, MetaItem<'a>>>,
        pub library_item: &'a Option<LibraryItem>,
        pub streams: Vec<ResourceLoadable<'a, Vec<Stream<'a>>>>,
        pub meta_extensions: Vec<MetaExtension<'a>>,
        pub title: Option<String>,
        pub rating_info: &'a Option<Loadable<RatingInfo, EnvError>>,
        /// The stream this title was last played from, at or before the
        /// selected video (the StreamsBucket's `last_stream_item`: for an
        /// episode, the nearest earlier episode the viewer played). The web
        /// stream ranking prefers streams from the same torrent (a season
        /// pack needs no new swarm). `None` when nothing was played yet.
        pub last_stream: Option<&'a rillio_core::types::resource::Stream>,
    }
}

/// A torrent stream's infoHash, lowercase hex as the stream serializes it;
/// `None` for any other source.
#[cfg(feature = "wasm")]
fn torrent_info_hash(stream: &rillio_core::types::resource::Stream) -> Option<String> {
    match &stream.source {
        rillio_core::types::resource::StreamSource::Torrent { info_hash, .. } => {
            Some(info_hash.iter().map(|byte| format!("{byte:02x}")).collect())
        }
        _ => None,
    }
}

/// For MetaDetails:
///
/// 1. If at least 1 item is ready we show the first ready item's data
/// 2. If all loaded resources have returned an error we show the first item's error
/// 3. We show a loading state
#[cfg(feature = "wasm")]
pub fn serialize_meta_details<E: Env + 'static>(
    meta_details: &MetaDetails,
    ctx: &Ctx,
    streaming_server: &StreamingServer,
) -> JsValue {
    let meta_item = meta_details
        .meta_items
        .iter()
        .find(|meta_item| matches!(&meta_item.content, Some(Loadable::Ready(_))))
        .or_else(|| {
            if meta_details
                .meta_items
                .iter()
                .all(|meta_item| matches!(&meta_item.content, Some(Loadable::Err(_))))
            {
                meta_details.meta_items.first()
            } else {
                meta_details
                    .meta_items
                    .iter()
                    .find(|meta_item| matches!(&meta_item.content, Some(Loadable::Loading)))
            }
        });

    let streams = if meta_details.meta_streams.is_empty() {
        meta_details.streams.iter()
    } else {
        meta_details.meta_streams.iter()
    };
    <JsValue as JsValueSerdeExt>::from_serde(&model::MetaDetails {
        selected: &meta_details.selected,
        meta_item: meta_item
            .and_then(|meta_item| {
                ctx.profile
                    .addons
                    .iter()
                    .find(|addon| addon.transport_url == meta_item.request.base)
                    .map(|addon| (meta_item, addon))
            })
            .map(|(meta_item, addon)| model::ResourceLoadable {
                content: match &meta_item {
                    ResourceLoadable {
                        request,
                        content: Some(Loadable::Ready(meta_item)),
                    } => Loadable::Ready(model::MetaItem {
                        meta_item,
                        videos: meta_item
                            .videos
                            .iter()
                            .zip(ctx.streams.last_stream_items(meta_item))
                            .map(|(video, last_stream_item)| model::Video {
                                video,
                                upcoming: meta_item.preview.behavior_hints.has_scheduled_videos
                                    && video.released > Some(E::now()),
                                watched: meta_details
                                    .watched
                                    .as_ref()
                                    .map(|watched| watched.get_video(&video.id))
                                    .unwrap_or_default(),
                                progress: ctx
                                    .library
                                    .items
                                    .get(&meta_item.preview.id)
                                    .filter(|library_item| {
                                        Some(video.id.to_owned()) == library_item.state.video_id
                                    })
                                    .map(|library_item| library_item.progress()),
                                scheduled: meta_item.preview.behavior_hints.has_scheduled_videos,
                                deep_links: VideoDeepLinks::from((
                                    video,
                                    request,
                                    &streaming_server.base_url,
                                    &ctx.profile.settings,
                                ))
                                .into_web_deep_links(),
                                last_stream_info_hash: last_stream_item
                                    .and_then(|item| torrent_info_hash(&item.stream)),
                            })
                            .collect::<Vec<_>>(),
                        trailer_streams: meta_item
                            .preview
                            .trailer_streams
                            .iter()
                            .map(|stream| model::Stream {
                                stream,
                                progress: None,
                                deep_links: StreamDeepLinks::from((
                                    stream,
                                    streaming_server.base_url.as_ref(),
                                    &ctx.profile.settings,
                                ))
                                .into_web_deep_links(),
                                last_used: None,
                            })
                            .collect::<Vec<_>>(),
                        in_library: ctx
                            .library
                            .items
                            .get(&meta_item.preview.id)
                            .map(|library_item| !library_item.removed)
                            .unwrap_or_default(),
                        watched: ctx
                            .library
                            .items
                            .get(&meta_item.preview.id)
                            .map(|library_item| library_item.watched())
                            .unwrap_or_default(),
                        deep_links: MetaItemDeepLinks::from((meta_item, request))
                            .into_web_deep_links(),
                        binge_anchor: ctx.streams.last_played_item(&meta_item.preview.id).map(
                            |item| model::BingeAnchor {
                                video_id: &item.video_id,
                                stream: &item.stream,
                                stream_transport_url: &item.stream_transport_url,
                            },
                        ),
                        series_audio_language: ctx
                            .streams
                            .series_choices(&meta_item.preview.id)
                            .audio_language,
                    }),
                    ResourceLoadable {
                        content: Some(Loadable::Loading),
                        ..
                    }
                    | ResourceLoadable { content: None, .. } => Loadable::Loading,
                    ResourceLoadable {
                        content: Some(Loadable::Err(error)),
                        ..
                    } => Loadable::Err(error),
                },
                addon: model::DescriptorPreview {
                    transport_url: &addon.transport_url,
                    manifest: model::ManifestPreview {
                        id: &addon.manifest.id,
                        name: &addon.manifest.name,
                        logo: &addon.manifest.logo,
                    },
                },
            }),
        library_item: &meta_details.library_item,
        streams: streams
            .filter_map(|streams| {
                ctx.profile
                    .addons
                    .iter()
                    .find(|addon| addon.transport_url == streams.request.base)
                    .map(|addon| (streams, addon))
            })
            .map(|(streams, addon)| model::ResourceLoadable {
                content: match streams {
                    ResourceLoadable {
                        request,
                        content: Some(Loadable::Ready(streams)),
                    } => Loadable::Ready(
                        streams
                            .iter()
                            .map(|stream| model::Stream {
                                stream,
                                progress: meta_details.library_item.as_ref().and_then(
                                    |library_item| {
                                        ctx.streams
                                            .items
                                            .values()
                                            .find(|item| {
                                                item.stream == *stream
                                                    && Some(&item.video_id)
                                                        == library_item.state.video_id.as_ref()
                                            })
                                            .map(|_| library_item.progress())
                                    },
                                ),
                                deep_links: meta_item
                                    .map_or_else(
                                        || {
                                            StreamDeepLinks::from((
                                                stream,
                                                streaming_server.base_url.as_ref(),
                                                &ctx.profile.settings,
                                            ))
                                        },
                                        |meta_item| {
                                            StreamDeepLinks::from((
                                                stream,
                                                request,
                                                &meta_item.request,
                                                streaming_server.base_url.as_ref(),
                                                &ctx.profile.settings,
                                            ))
                                        },
                                    )
                                    .into_web_deep_links(),
                                last_used: meta_details.last_used_stream.as_ref().and_then(
                                    |resource| match resource.content.as_ref() {
                                        Some(Loadable::Ready(Some(suggested_stream))) => {
                                            Some(suggested_stream == stream)
                                        }
                                        Some(Loadable::Ready(None)) => Some(false),
                                        _ => None,
                                    },
                                ),
                            })
                            .collect::<Vec<_>>(),
                    ),
                    ResourceLoadable {
                        content: Some(Loadable::Loading),
                        ..
                    }
                    | ResourceLoadable { content: None, .. } => Loadable::Loading,
                    ResourceLoadable {
                        content: Some(Loadable::Err(error)),
                        ..
                    } => Loadable::Err(error),
                },
                addon: model::DescriptorPreview {
                    transport_url: &addon.transport_url,
                    manifest: model::ManifestPreview {
                        id: &addon.manifest.id,
                        name: &addon.manifest.name,
                        logo: &addon.manifest.logo,
                    },
                },
            })
            .collect::<Vec<_>>(),
        meta_extensions: meta_details
            .meta_items
            .iter()
            .filter_map(|meta_item| {
                ctx.profile
                    .addons
                    .iter()
                    .find(|addon| addon.transport_url == meta_item.request.base)
                    .map(|addon| (meta_item, addon))
            })
            .flat_map(|(meta_item, addon)| match meta_item {
                ResourceLoadable {
                    content: Some(Loadable::Ready(meta_item)),
                    ..
                } => Either::Left(
                    meta_item
                        .preview
                        .links
                        .iter()
                        .filter(|link| link.category == META_RESOURCE_NAME)
                        .map(move |link| (link, addon)),
                ),
                _ => Either::Right(iter::empty()),
            })
            .unique_by(|(link, _)| &link.url)
            .map(|(link, addon)| model::MetaExtension {
                url: &link.url,
                name: &link.name,
                addon: model::DescriptorPreview {
                    transport_url: &addon.transport_url,
                    manifest: model::ManifestPreview {
                        id: &addon.manifest.id,
                        name: &addon.manifest.name,
                        logo: &addon.manifest.logo,
                    },
                },
            })
            .collect::<Vec<_>>(),
        title: meta_item
            .as_ref()
            .and_then(|meta_item| match meta_item {
                ResourceLoadable {
                    content: Some(Loadable::Ready(meta_item)),
                    ..
                } => Some(meta_item),
                _ => None,
            })
            .map(|meta_item| {
                meta_details
                    .selected
                    .as_ref()
                    .and_then(|selected| selected.stream_path.as_ref())
                    .and_then(|stream_path| {
                        match meta_item
                            .videos
                            .iter()
                            .find(|video| video.id == stream_path.id)
                        {
                            Some(video)
                                if meta_item.preview.behavior_hints.default_video_id.is_none() =>
                            {
                                match &video.series_info {
                                    Some(series_info) => Some(format!(
                                        "{} - {} ({}x{})",
                                        &meta_item.preview.name,
                                        &video.title,
                                        &series_info.season,
                                        &series_info.episode
                                    )),
                                    _ => Some(format!(
                                        "{} - {}",
                                        &meta_item.preview.name, &video.title
                                    )),
                                }
                            }
                            _ => None,
                        }
                    })
                    .unwrap_or_else(|| meta_item.preview.name.to_owned())
            }),
        rating_info: &meta_details.rating_info,
        last_stream: meta_item
            .and_then(|meta_item| match &meta_item.content {
                Some(Loadable::Ready(meta_item)) => Some(meta_item),
                _ => None,
            })
            .zip(
                meta_details
                    .selected
                    .as_ref()
                    .and_then(|selected| selected.stream_path.as_ref()),
            )
            .and_then(|(meta_item, stream_path)| {
                ctx.streams.last_stream_item(&stream_path.id, meta_item)
            })
            .map(|item| &item.stream),
    })
    .expect("JsValue from model::MetaDetails")
}

#[cfg(test)]
mod tests {
    use super::model;
    use rillio_core::{
        deep_links::VideoDeepLinks,
        types::resource::{Stream, Video},
    };

    // The web reads these by name (apps/web VideosList: lastStreamInfoHash on
    // each video, bingeAnchor on the meta item); a rename here must fail a
    // test, not the episode list's Preload in silence.
    #[test]
    fn the_preload_fields_serialize_under_the_names_the_web_reads() {
        let video: Video = serde_json::from_value(serde_json::json!({ "id": "tt1:1:2" })).unwrap();
        let serialized = serde_json::to_value(model::Video {
            video: &video,
            upcoming: false,
            watched: false,
            progress: None,
            scheduled: false,
            deep_links: VideoDeepLinks {
                meta_details_videos: String::new(),
                meta_details_streams: String::new(),
                player: None,
                external_player: None,
            },
            last_stream_info_hash: Some("ab".repeat(20)),
        })
        .unwrap();
        assert_eq!(serialized["lastStreamInfoHash"], "ab".repeat(20));

        let stream: Stream = serde_json::from_value(serde_json::json!({
            "infoHash": "ab".repeat(20),
            "fileIdx": 3,
            "behaviorHints": { "bingeGroup": "addon|1080p" },
        }))
        .unwrap();
        let video_id = "tt1:1:1".to_owned();
        let transport_url: url::Url = "https://addon.example/manifest.json".parse().unwrap();
        let anchor = serde_json::to_value(model::BingeAnchor {
            video_id: &video_id,
            stream: &stream,
            stream_transport_url: &transport_url,
        })
        .unwrap();
        assert_eq!(anchor["videoId"], "tt1:1:1");
        assert_eq!(
            anchor["streamTransportUrl"],
            "https://addon.example/manifest.json"
        );
        assert_eq!(
            anchor["stream"]["behaviorHints"]["bingeGroup"],
            "addon|1080p"
        );
        assert_eq!(anchor["stream"]["infoHash"], "ab".repeat(20));
    }

    // The web's stream ranking and Preload read the series' audio choice by
    // this name (apps/web MetaDetails: metaItem.seriesAudioLanguage).
    #[test]
    fn the_series_audio_language_serializes_under_the_name_the_web_reads() {
        use rillio_core::{deep_links::MetaItemDeepLinks, types::resource::MetaItem};
        let meta_item: MetaItem = serde_json::from_value(
            serde_json::json!({ "id": "tt1", "type": "series", "name": "Show" }),
        )
        .unwrap();
        let serialized = |series_audio_language: Option<String>| {
            serde_json::to_value(model::MetaItem {
                meta_item: &meta_item,
                videos: vec![],
                trailer_streams: vec![],
                in_library: false,
                watched: false,
                deep_links: MetaItemDeepLinks {
                    meta_details_videos: None,
                    meta_details_streams: None,
                    player: None,
                },
                binge_anchor: None,
                series_audio_language,
            })
            .unwrap()
        };
        assert_eq!(
            serialized(Some("jpn".to_owned()))["seriesAudioLanguage"],
            "jpn"
        );
        assert!(serialized(None)["seriesAudioLanguage"].is_null());
    }
}
