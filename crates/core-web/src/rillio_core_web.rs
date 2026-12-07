use std::sync::RwLock;

use futures::{future, try_join, StreamExt};
use gloo_utils::format::JsValueSerdeExt;
use once_cell::sync::Lazy;
use serde::Serialize;
use tracing::{error, info, Level};
use tracing_wasm::WASMLayerConfigBuilder;
use wasm_bindgen::{prelude::wasm_bindgen, JsValue, UnwrapThrowExt};

use rillio_core::addon_transport::AddonTransport;
use rillio_core::{
    constants::STREAM_RESOURCE_NAME,
    constants::{
        LIBRARY_RECENT_STORAGE_KEY, LIBRARY_STORAGE_KEY, NOTIFICATIONS_STORAGE_KEY,
        PROFILE_STORAGE_KEY, SEARCH_HISTORY_STORAGE_KEY, STREAMING_SERVER_URLS_STORAGE_KEY,
        STREAMS_STORAGE_KEY,
    },
    models::common::Loadable,
    runtime::{msg::Action, Env, EnvError, Runtime, RuntimeAction},
    types::{
        addon::{ResourcePath, ResourceResponse},
        library::LibraryBucket,
        notifications::NotificationsBucket,
        profile::Profile,
        resource::{Stream, StreamSource},
        search_history::SearchHistoryBucket,
        server_urls::ServerUrlsBucket,
        streams::StreamsBucket,
    },
};

use crate::{
    env::WebEnv,
    model::{WebModel, WebModelField},
};

#[allow(clippy::type_complexity)]
static RUNTIME: Lazy<RwLock<Option<Loadable<Runtime<WebEnv, WebModel>, EnvError>>>> =
    Lazy::new(Default::default);

#[derive(Debug, Clone, Serialize)]
pub enum DispatchError {
    #[serde(rename_all = "camelCase")]
    Action { error: String, json: String },
    #[serde(rename_all = "camelCase")]
    Field { error: String, json: Option<String> },
    #[serde(rename_all = "camelCase")]
    State(State),
}

impl From<DispatchError> for JsValue {
    fn from(value: DispatchError) -> Self {
        <JsValue as JsValueSerdeExt>::from_serde(&value).expect("JsValue from DispatchError")
    }
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GetStateError {
    #[serde(rename_all = "camelCase")]
    Field { error: String, json: Option<String> },
    #[serde(rename_all = "camelCase")]
    State(State),
}

impl From<GetStateError> for JsValue {
    fn from(value: GetStateError) -> Self {
        <JsValue as JsValueSerdeExt>::from_serde(&value).expect("JsValue from GetStateError")
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    /// No runtime has been set yet.
    /// Please, initialize core first!
    RuntimeNotSet,
    /// Runtime is Loading or Error
    RuntimeNotReady,
    ModelReadFailed,
}

#[wasm_bindgen(start)]
pub fn start() {
    // print pretty errors in wasm https://github.com/rustwasm/console_error_panic_hook
    // This is not needed for tracing_wasm to work, but it is a common tool for getting proper error line numbers for panics.
    console_error_panic_hook::set_once();

    #[cfg(any(debug_assertions, feature = "log-trace"))]
    let max_level = Level::TRACE;
    #[cfg(all(not(debug_assertions), not(feature = "log-trace")))]
    let max_level = Level::ERROR;

    let config = WASMLayerConfigBuilder::default()
        .set_max_level(max_level)
        .build();
    // setup wasm tracing Subscriber on web console
    tracing_wasm::set_as_global_default_with_config(config);

    info!(?max_level, "Logging level");
}

#[wasm_bindgen]
pub async fn initialize_runtime(emit_to_ui: js_sys::Function) -> Result<(), JsValue> {
    if RUNTIME.read().expect("runtime read failed").is_some() {
        panic!("runtime initialization has already started");
    };

    *RUNTIME.write().expect("runtime write failed") = Some(Loadable::Loading);
    let env_init_result = WebEnv::init().await;
    match env_init_result {
        Ok(_) => {
            let storage_result = try_join!(
                WebEnv::get_storage::<Profile>(PROFILE_STORAGE_KEY),
                WebEnv::get_storage::<LibraryBucket>(LIBRARY_RECENT_STORAGE_KEY),
                WebEnv::get_storage::<LibraryBucket>(LIBRARY_STORAGE_KEY),
                WebEnv::get_storage::<StreamsBucket>(STREAMS_STORAGE_KEY),
                WebEnv::get_storage::<ServerUrlsBucket>(STREAMING_SERVER_URLS_STORAGE_KEY),
                WebEnv::get_storage::<NotificationsBucket>(NOTIFICATIONS_STORAGE_KEY),
                WebEnv::get_storage::<SearchHistoryBucket>(SEARCH_HISTORY_STORAGE_KEY),
            );
            match storage_result {
                Ok((
                    profile,
                    recent_bucket,
                    other_bucket,
                    streams_bucket,
                    server_urls_bucket,
                    notifications_bucket,
                    search_history_bucket,
                )) => {
                    let profile = profile.unwrap_or_default();
                    let mut library = LibraryBucket::new(profile.uid(), vec![]);
                    if let Some(recent_bucket) = recent_bucket {
                        library.merge_bucket(recent_bucket);
                    };
                    if let Some(other_bucket) = other_bucket {
                        library.merge_bucket(other_bucket);
                    };
                    let streams_bucket =
                        streams_bucket.unwrap_or_else(|| StreamsBucket::new(profile.uid()));
                    let server_urls_bucket =
                        server_urls_bucket
                            .unwrap_or(ServerUrlsBucket::new::<WebEnv>(profile.uid()));
                    let notifications_bucket = notifications_bucket
                        .unwrap_or(NotificationsBucket::new::<WebEnv>(profile.uid(), vec![]));
                    let search_history_bucket =
                        search_history_bucket.unwrap_or(SearchHistoryBucket::new(profile.uid()));
                    let (model, effects) = WebModel::new(
                        profile,
                        library,
                        streams_bucket,
                        server_urls_bucket,
                        notifications_bucket,
                        search_history_bucket,
                    );
                    let (runtime, rx) = Runtime::<WebEnv, _>::new(
                        model,
                        effects.into_iter().collect::<Vec<_>>(),
                        1000,
                    );
                    WebEnv::exec_concurrent(rx.for_each(move |event| {
                        emit_to_ui
                            .call1(&JsValue::NULL, &<JsValue as JsValueSerdeExt>::from_serde(&event).expect("Event handler: JsValue from Event"))
                            .expect("emit event failed");
                        future::ready(())
                    }));
                    *RUNTIME.write().expect("runtime write failed") =
                        Some(Loadable::Ready(runtime));
                    Ok(())
                }
                Err(error) => {
                    *RUNTIME.write().expect("runtime write failed") =
                        Some(Loadable::Err(error.to_owned()));
                    Err(<JsValue as JsValueSerdeExt>::from_serde(&error)
                        .expect("Storage: JsValue from Event"))
                }
            }
        }
        Err(error) => {
            *RUNTIME.write().expect("runtime write failed") = Some(Loadable::Err(error.to_owned()));
            Err(<JsValue as JsValueSerdeExt>::from_serde(&error).expect("JsValue from Event"))
        }
    }
}

#[wasm_bindgen]
#[cfg(debug_assertions)]
pub fn get_debug_state() -> JsValue {
    let runtime = RUNTIME.read().expect("runtime read failed");
    let runtime = runtime
        .as_ref()
        .expect("runtime is not ready")
        .as_ref()
        .expect("runtime is not ready");
    let model = runtime.model().expect("model read failed");
    <JsValue as JsValueSerdeExt>::from_serde(&*model).expect("JsValue from WebModel")
}

#[wasm_bindgen]
pub fn get_state(field: JsValue) -> Result<JsValue, JsValue> {
    let field_json = stringify(&field);

    let field: WebModelField =
        JsValueSerdeExt::into_serde(&field).map_err(|err| GetStateError::Field {
            error: err.to_string(),
            json: field_json,
        })?;
    let runtime = RUNTIME.read().expect("runtime read failed");
    let runtime = runtime
        .as_ref()
        .ok_or(GetStateError::State(State::RuntimeNotSet))?
        .ready()
        .ok_or(GetStateError::State(State::RuntimeNotReady))?;

    let model = runtime
        .model()
        .map_err(|_| GetStateError::State(State::ModelReadFailed))?;
    Ok(model.get_state(&field))
}

#[wasm_bindgen]
pub fn dispatch(action: JsValue, field: JsValue) -> Result<(), JsValue> {
    let action_json = stringify(&action).unwrap_or_default();

    let field_json = stringify(&field);

    let action: Action =
        JsValueSerdeExt::into_serde(&action).map_err(|err| DispatchError::Action {
            error: err.to_string(),
            json: action_json,
        })?;
    let field: Option<WebModelField> =
        JsValueSerdeExt::into_serde(&field).map_err(|err| DispatchError::Field {
            error: err.to_string(),
            json: field_json,
        })?;

    let runtime_action: RuntimeAction<WebEnv, WebModel> = RuntimeAction { action, field };
    Ok(dispatch_internal(runtime_action).map_err(|state_err| {
        error!(?state_err, "Failed to dispatch action due to");

        DispatchError::State(state_err)
    })?)
}

fn dispatch_internal(runtime_action: RuntimeAction<WebEnv, WebModel>) -> Result<(), State> {
    let runtime = RUNTIME.read().expect("runtime read failed");
    let runtime = runtime.as_ref().ok_or(State::RuntimeNotSet)?;

    let runtime = runtime.ready().ok_or(State::RuntimeNotReady)?;

    // if you need to add the tracing (as it's a bit verbose)
    // let runtime_action_clone: RuntimeAction<WebEnv, WebModel> = RuntimeAction {
    //     action: runtime_action.action.clone(),
    //     field: runtime_action.field.clone(),
    // };
    let _result = runtime.dispatch(runtime_action);
    // tracing::trace!(?runtime_action_clone, ?_result, "Runtime action dispatched");

    Ok(())
}

#[wasm_bindgen]
pub fn decode_stream(stream: JsValue) -> JsValue {
    let stream = stream
        .as_string()
        .map(|base64_string| Stream::<StreamSource>::decode(&base64_string));
    match stream {
        Some(Ok(stream)) => {
            <JsValue as JsValueSerdeExt>::from_serde(&stream).expect("JsValue from Stream")
        }
        _ => JsValue::NULL,
    }
}

#[wasm_bindgen]
pub fn encode_stream(stream: JsValue) -> JsValue {
    let stream: Result<Stream<StreamSource>, _> = JsValueSerdeExt::into_serde(&stream);
    match stream {
        Ok(stream) => match stream.encode() {
            Ok(encoded) => JsValue::from_str(&encoded),
            Err(_) => JsValue::NULL,
        },
        Err(_) => JsValue::NULL,
    }
}

/// The index of the first of `candidates` that continues `anchor` the way the
/// player picks the next episode's stream (models/player.rs
/// `next_stream_update`: the first stream for which
/// [`Stream::is_binge_match`] holds), or null when none does. The episode
/// list's Preload calls this so the rule has one implementation, the core's.
///
/// `anchor` is a stream as the core serializes it; `candidates` are streams
/// as an addon lists them. A candidate that is not a valid stream is no
/// match; an anchor that is not a valid stream is an error.
#[wasm_bindgen]
pub fn binge_match(anchor: JsValue, candidates: JsValue) -> Result<JsValue, JsValue> {
    let anchor: Stream = JsValueSerdeExt::into_serde(&anchor).map_err(|error| {
        JsValue::from_str(&format!("binge_match: the anchor is not a stream: {error}"))
    })?;
    let candidates: Vec<serde_json::Value> =
        JsValueSerdeExt::into_serde(&candidates).map_err(|error| {
            JsValue::from_str(&format!(
                "binge_match: the candidates are not a list: {error}"
            ))
        })?;
    Ok(candidates
        .into_iter()
        .position(|candidate| {
            serde_json::from_value::<Stream>(candidate)
                .map(|candidate| candidate.is_binge_match(&anchor))
                .unwrap_or(false)
        })
        .map(|index| JsValue::from_f64(index as f64))
        .unwrap_or(JsValue::NULL))
}

/// An addon's streams for one video, fetched and read by the core exactly as
/// the streams page gets them (Env::addon_transport: the HTTP transport, or
/// the legacy one for a legacy addon; ResourceResponse::Streams drops a
/// stream it cannot read), without loading them into any model: the episode
/// list's Preload asks for another episode's streams while the page shows
/// this one. Resolves the streams as the core serializes them.
#[wasm_bindgen]
pub async fn addon_streams(
    transport_url: String,
    r#type: String,
    id: String,
) -> Result<JsValue, JsValue> {
    let transport_url: url::Url = transport_url.parse().map_err(|error| {
        JsValue::from_str(&format!("addon_streams: not a transport url: {error}"))
    })?;
    let path = ResourcePath::without_extra(STREAM_RESOURCE_NAME, &r#type, &id);
    let response = WebEnv::addon_transport(&transport_url)
        .resource(&path)
        .await
        .map_err(|error| JsValue::from_str(&format!("addon_streams: {error}")))?;
    match response {
        ResourceResponse::Streams { streams } => {
            Ok(<JsValue as JsValueSerdeExt>::from_serde(&streams).expect("JsValue from Streams"))
        }
        _ => Err(JsValue::from_str(
            "addon_streams: the addon answered something other than streams",
        )),
    }
}

pub fn stringify(js_value: &JsValue) -> Option<String> {
    if js_value.is_undefined() {
        None
    } else {
        Some(
            js_sys::JSON::stringify(js_value)
                .map(String::from)
                .unwrap_throw(),
        )
    }
}
