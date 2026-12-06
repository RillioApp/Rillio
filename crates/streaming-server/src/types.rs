//! Response bodies. Field names and shapes mirror what `crates/core` and
//! `packages/video` deserialize; verified against the reference container and
//! `crates/core/src/types/streaming_server/`.

use serde::{Deserialize, Serialize};

/// `GET /settings` - the master endpoint. If core cannot deserialize this, its
/// whole streaming-server model cascades to "server down"
/// (streaming_server.rs:293-315), so every required field must be present.
#[derive(Serialize)]
pub struct SettingsResponse {
    pub options: Vec<SettingsOption>,
    pub values: SettingsValues,
    #[serde(rename = "baseUrl")]
    pub base_url: String,
}

#[derive(Serialize)]
pub struct SettingsOption {
    pub id: &'static str,
    pub label: &'static str,
    #[serde(rename = "type")]
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub selections: Vec<SettingsSelection>,
}

#[derive(Serialize)]
pub struct SettingsSelection {
    pub name: String,
    pub val: serde_json::Value,
}

/// The `values` object. Core's `Settings` struct
/// (types/streaming_server/settings.rs) reads a subset; the rest match the
/// container so an oracle diff on the fixed fields is clean. `remoteHttps` MUST
/// serialize as `""` not `null` (core's `empty_string_as_null`).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsValues {
    pub server_version: String,
    pub app_path: String,
    pub cache_root: String,
    pub cache_size: Option<f64>,
    pub bt_max_connections: u64,
    pub bt_handshake_timeout: u64,
    pub bt_request_timeout: u64,
    // f64 (not u64): core reads these as f64 and the "soft" profile uses a
    // fractional B/s value, so u64 truncation would make the UI show "custom".
    pub bt_download_speed_soft_limit: f64,
    pub bt_download_speed_hard_limit: f64,
    pub bt_min_peers_for_stable: u64,
    pub remote_https: String,
    pub local_addon_enabled: bool,
    pub transcode_horsepower: f64,
    pub transcode_max_bit_rate: u64,
    pub transcode_concurrency: u64,
    pub transcode_track_concurrency: u64,
    pub transcode_hardware_accel: bool,
    pub transcode_profile: Option<String>,
    pub all_transcode_profiles: Vec<serde_json::Value>,
    pub transcode_max_width: u64,
    pub proxy_streams_enabled: bool,
}

/// `GET /network-info` - `{availableInterfaces:[...]}` (non-internal IPv4).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkInfo {
    pub available_interfaces: Vec<String>,
}

/// `GET /device-info`. The container returns `false` (not `[]`) when no
/// hardware acceleration is probed; core's `DefaultOnError` accepts either, so
/// we emit `false` to match the oracle byte-for-byte. Real hwaccel probing is
/// deferred to M6.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub available_hardware_accelerations: serde_json::Value,
}

/// `{success:true}` - used by POST `/settings` and `/heartbeat`.
#[derive(Serialize)]
pub struct Success {
    pub success: bool,
}

impl Success {
    pub fn ok() -> Self {
        Self { success: true }
    }
}

/// Incoming connections for a user who never chose: OFF (owner 2026-12-06;
/// offered on the player's slow-download screen and in Settings). Why:
/// - the gain is unmeasured on the owner's network (firewall and no UPnP);
/// - Windows Firewall prompts on first use;
/// - exposure: anyone in the swarm can connect and download from this
///   machine, and upload is uncapped.
///
/// The one place this default lives; [`TorrentSettings::listen_on`] is the
/// one reader.
pub const INCOMING_DEFAULT: bool = false;

/// The persisted torrent preferences (`torrent-settings.json` in the cache
/// root; see `engine::read_torrent_settings` for the file format and how a
/// file from an older version is read). Rillio-specific, not part of the
/// Stremio `/settings` schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TorrentSettings {
    /// The user's answer to "accept incoming connections": `None` until they
    /// choose, which means [`INCOMING_DEFAULT`].
    pub listen_choice: Option<bool>,
    /// Streaming mode: watched, un-kept streams are cleaned up from the cache
    /// automatically (the ephemeral sweeper in engine.rs). Defaults ON.
    pub streaming_mode: bool,
    /// Colour probing: before playing, check the format (HDR, Dolby Vision,
    /// ...) of the few streams a title's list cannot tell apart by name, by
    /// reading the head of the file. A real privacy cost: a probe joins the
    /// stream's swarm, which shows the viewer's IP to the peers of streams
    /// they never chose to play. The default is [`PROBE_COLOUR_DEFAULT`]; a
    /// settings file written before this field reads as that default.
    pub probe_colour: bool,
}

impl TorrentSettings {
    /// Whether the user wants incoming connections (whether they are open
    /// right now is `engine::incoming_wanted`).
    pub fn listen_on(&self) -> bool {
        self.listen_on_with(INCOMING_DEFAULT)
    }

    /// [`TorrentSettings::listen_on`] for a given default, so the rule can be
    /// tested whatever the default is.
    pub fn listen_on_with(&self, default: bool) -> bool {
        self.listen_choice.unwrap_or(default)
    }
}

impl Default for TorrentSettings {
    fn default() -> Self {
        Self { listen_choice: None, streaming_mode: default_streaming_mode(), probe_colour: PROBE_COLOUR_DEFAULT }
    }
}

/// `GET /torrent-settings`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentSettingsView {
    /// The user's choice, the default (on) when they never chose.
    pub listen_enabled: bool,
    /// False while the choice is the default.
    pub listen_chosen: bool,
    pub streaming_mode: bool,
    /// Colour probing (see [`TorrentSettings::probe_colour`]).
    pub probe_colour: bool,
    /// What incoming connections are doing right now.
    pub incoming: IncomingView,
}

/// The truth about incoming connections, for the settings page.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IncomingView {
    /// `open` (listening now), `waiting` (on, nothing is downloading), `off`
    /// (the user turned it off), `proxy` (a SOCKS proxy keeps it off), or
    /// `failed` (no port could be opened; `error` says why).
    pub state: &'static str,
    pub port: Option<u16>,
    /// `off`, `searching`, `mapped`, `no-router` or `refused`.
    pub upnp: &'static str,
    /// The router's name for `mapped`, its answer for `refused`.
    pub upnp_detail: Option<String>,
    /// Peers that connected to us since the app started.
    pub peers_connected: u64,
    pub error: Option<String>,
}

pub fn default_streaming_mode() -> bool {
    true
}

/// THE default of colour probing (see [`TorrentSettings::probe_colour`]):
/// off, so nothing joins a swarm the viewer did not choose until they turn it
/// on. One named constant so the owner's call on the default is one edit.
pub const PROBE_COLOUR_DEFAULT: bool = false;

/// `POST /torrent-settings` body: every field optional so a caller updating one
/// toggle cannot silently reset the other to its default (the web's
/// incoming-connections toggle posts `{listenEnabled}` alone). A
/// `listenEnabled` here is the user's explicit choice and applies at once.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentSettingsPatch {
    pub listen_enabled: Option<bool>,
    pub streaming_mode: Option<bool>,
    pub probe_colour: Option<bool>,
}

// ---------------------------------------------------------------------------
// getStatistics (M1 create responses; shared with M2 stats routes).
// Field names/types mirror crates/core/src/types/streaming_server/statistics.rs
// EXACTLY - every field is required there (no serde defaults), so an omission
// makes core's `Option<Statistics>` deserialize to None (silent "no stats").
// ---------------------------------------------------------------------------

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct File {
    pub name: String,
    pub path: String,
    pub length: u64,
    pub offset: u64,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Growler {
    pub flood: u64,
    pub pulse: Option<u64>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PeerSearch {
    pub max: u64,
    pub min: u64,
    pub sources: Vec<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SwarmCap {
    pub max_speed: Option<f64>,
    pub min_peers: Option<u64>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    pub connections: Option<u64>,
    pub dht: bool,
    pub growler: Growler,
    pub handshake_timeout: Option<u64>,
    pub path: String,
    pub peer_search: PeerSearch,
    pub swarm_cap: SwarmCap,
    pub timeout: Option<u64>,
    pub tracker: bool,
    pub r#virtual: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Statistics {
    pub name: String,
    pub info_hash: String,
    pub files: Vec<File>,
    pub sources: Vec<serde_json::Value>,
    pub opts: Options,
    pub download_speed: f64,
    pub upload_speed: f64,
    pub downloaded: u64,
    pub uploaded: u64,
    pub unchoked: u64,
    pub peers: u64,
    pub queued: u64,
    pub unique: u64,
    pub connection_tries: u64,
    pub peer_search_running: bool,
    pub stream_len: u64,
    pub stream_name: String,
    pub stream_progress: f64,
    pub swarm_connections: u64,
    pub swarm_paused: bool,
    pub swarm_size: u64,
    // Rillio extensions (absent from the stremio server oracle; core ignores
    // unknown fields): the engine's torrent state and failure message, so the
    // player can tell the user WHY a stream failed (disk full, paused after a
    // write error, ...) instead of a bare 500.
    pub engine_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_error: Option<String>,
}

/// Create-route response: the full statistics object plus `guessedFileIdx`,
/// which video reads (createTorrent.js:68) and is not part of `Statistics`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateResponse {
    #[serde(flatten)]
    pub statistics: Statistics,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guessed_file_idx: Option<i64>,
}
