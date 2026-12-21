use crate::constants::STREAMS_STORAGE_KEY;
use crate::models::ctx::Ctx;
use crate::runtime::msg::{Action, ActionCtx};
use crate::runtime::{Env, Runtime, RuntimeAction};
use crate::types::library::LibraryBucket;
use crate::types::notifications::NotificationsBucket;
use crate::types::profile::Profile;
use crate::types::resource::{Stream, StreamBehaviorHints, StreamSource};
use crate::types::search_history::SearchHistoryBucket;
use crate::types::server_urls::ServerUrlsBucket;
use crate::types::streams::{StreamsBucket, StreamsItem, StreamsItemKey};
use crate::unit_tests::{TestEnv, STORAGE};
use rillio_derive::Model;

fn played_item() -> StreamsItem {
    StreamsItem {
        stream: Stream {
            source: StreamSource::Url {
                url: "https://source_url".parse().unwrap(),
            },
            name: None,
            description: None,
            thumbnail: None,
            subtitles: vec![],
            behavior_hints: StreamBehaviorHints::default(),
        },
        r#type: "series".to_owned(),
        meta_id: "tt1".to_owned(),
        video_id: "tt1:1:1".to_owned(),
        meta_transport_url: "https://addon.example/manifest.json".parse().unwrap(),
        stream_transport_url: "https://addon.example/manifest.json".parse().unwrap(),
        state: None,
        mtime: TestEnv::now(),
    }
}

// The web sends it as `{ action, args: { metaId, audioLanguage } }`
// (apps/web CuratedStreams' language picker).
#[test]
fn actionctx_set_series_audio_language_reads_the_webs_shape() {
    let action = serde_json::from_value::<ActionCtx>(serde_json::json!({
        "action": "SetSeriesAudioLanguage",
        "args": { "metaId": "tt1", "audioLanguage": "jpn" },
    }))
    .expect("the web's shape");
    assert!(matches!(
        action,
        ActionCtx::SetSeriesAudioLanguage { ref meta_id, ref audio_language }
            if meta_id == "tt1" && audio_language == "jpn"
    ));
}

#[test]
fn actionctx_set_series_audio_language_is_the_series_choice_and_persists() {
    #[derive(Model, Clone, Default)]
    #[model(TestEnv)]
    struct TestModel {
        ctx: Ctx,
    }
    let _env_mutex = TestEnv::reset().expect("Should have exclusive lock to TestEnv");
    let item = played_item();
    let mut streams = StreamsBucket::default();
    streams.items.insert(
        StreamsItemKey {
            meta_id: item.meta_id.to_owned(),
            video_id: item.video_id.to_owned(),
        },
        item,
    );
    let ctx = Ctx::new(
        Profile::default(),
        LibraryBucket::default(),
        streams,
        ServerUrlsBucket::new::<TestEnv>(None),
        NotificationsBucket::new::<TestEnv>(None, vec![]),
        SearchHistoryBucket::default(),
    );
    let (runtime, _rx) = Runtime::<TestEnv, _>::new(TestModel { ctx }, vec![], 1000);
    TestEnv::run(|| {
        runtime.dispatch(RuntimeAction {
            field: None,
            action: Action::Ctx(ActionCtx::SetSeriesAudioLanguage {
                meta_id: "tt1".to_owned(),
                audio_language: "jpn".to_owned(),
            }),
        })
    });
    assert_eq!(
        runtime
            .model()
            .unwrap()
            .ctx
            .streams
            .series_choices("tt1")
            .audio_language,
        Some("jpn".to_owned()),
        "the picked language is the series' audio choice in memory"
    );
    let stored = STORAGE
        .read()
        .unwrap()
        .get(STREAMS_STORAGE_KEY)
        .cloned()
        .expect("the streams bucket was written");
    let stored: StreamsBucket = serde_json::from_str(&stored).unwrap();
    assert_eq!(
        stored.series_choices("tt1").audio_language,
        Some("jpn".to_owned()),
        "and in storage"
    );
}
