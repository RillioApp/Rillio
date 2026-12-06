//! The speech recognizer AI subtitles run (`transcribe.rs`): NeuraWeave's
//! Qwen3-ASR-0.6B engine (crates/neuraweave), GPU inference on CubeCL over
//! wgpu, the all-q8 checkpoint.
//!
//! - THE MODEL is a component: the files of `asr_component.json` (path, bytes,
//!   sha256 each; NeuraWeave's install manifest, pinned in this binary), about
//!   853 MB. Downloaded only on the viewer's yes ([`install`]), from the
//!   Hugging Face repo at a pinned commit ([`MODEL_BASE_URL`]), every file
//!   verified against its sha256 before it takes its final name. A dev shell
//!   reads it from `RILLIO_MODELS_DIR` instead (the component's root, e.g.
//!   E:\ml-tools\qwen-asr-q\hf-repo\component-v1), checked the same way.
//! - THE GPU: no usable adapter is a refusal with a message, never a CPU
//!   fallback (Rillio 0.1.52 crashed in whisper's CPU code). Vulkan first, as
//!   NeuraWeave runs it; a CPU "adapter" (WARP, llvmpipe) does not count.
//! - THE ENGINE ([`Engine`]) lives for one run of the worker: dropping it
//!   gives every device buffer back and asks the pools to release their pages,
//!   so a stopped run leaves the video memory to mpv.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Where the model's files are fetched from: the component's folder in the
/// Hugging Face repo, at a pinned commit (a later upload cannot change what an
/// installed app downloads; the sha256s below must match it anyway). Each
/// manifest path follows.
pub const MODEL_BASE_URL: &str =
    "https://huggingface.co/NeuraWeave/Qwen3-ASR-0.6B-quantised/resolve/22f2aa82255d36b8ad221f5032faca07ed9ed976/component-v1/";

/// The install manifest, as in the repo (`component-v1/component.json`).
const MANIFEST: &str = include_str!("asr_component.json");

/// A dev shell's model: the component's root folder.
pub const MODELS_DIR_ENV: &str = "RILLIO_MODELS_DIR";

/// The prefix of the start's refusal when the model is not installed; the
/// rest is its size in bytes. The web asks the viewer and starts again with
/// the download allowed.
pub const MODEL_MISSING: &str = "model-missing";

/// The refusal without a GPU that can run the recognizer. The `no-gpu:`
/// prefix lets the web keep an automatic start quiet (modelMissing.js
/// noGpuMessage) and show the rest when the viewer picked AI.
pub const NO_GPU: &str = "no-gpu:AI subtitles need a graphics card (Vulkan or DirectX 12), and none was found on this computer.";

/// Rillio 0.1.52's whisper model under `<app data>\models` (about 190 MB) and
/// its partial downloads (`<name>.<generation>.part`). Nothing reads them now.
const WHISPER_MODEL_FILE: &str = "ggml-small-q5_1.bin";

#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub name: String,
    pub version: u32,
    pub recipe: String,
    pub files: Vec<ManifestFile>,
}

#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ManifestFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

impl Manifest {
    pub fn embedded() -> Self {
        // The file is part of this binary: a parse failure is a build bug,
        // caught by the tests.
        serde_json::from_str(MANIFEST).expect("asr_component.json parses")
    }

    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.bytes).sum()
    }

    /// Names the installed model (its folder, and the transcript cache's
    /// model key: a different model never reuses another's lines).
    pub fn id(&self) -> String {
        format!("qwen3-asr-0.6b-{}-{}-v{}", self.recipe, self.name, self.version)
    }

    /// The files not on disk at their manifest size under `root`.
    pub fn missing<'a>(&'a self, root: &Path) -> Vec<&'a ManifestFile> {
        self.files
            .iter()
            .filter(|f| std::fs::metadata(root.join(&f.path)).map_or(true, |m| m.len() != f.bytes))
            .collect()
    }
}

/// Where the model lives: `RILLIO_MODELS_DIR` when set (a dev shell), else
/// the app's data folder.
pub fn model_root(app_data_dir: &Path, manifest: &Manifest) -> ModelRoot {
    match std::env::var_os(MODELS_DIR_ENV).filter(|v| !v.is_empty()) {
        Some(dir) => ModelRoot { path: PathBuf::from(dir), dev: true },
        None => ModelRoot { path: app_data_dir.join("models").join(manifest.id()), dev: false },
    }
}

#[derive(Debug, Clone)]
pub struct ModelRoot {
    pub path: PathBuf,
    /// Supplied by the developer: never downloaded into.
    pub dev: bool,
}

/// Downloads every missing file of `manifest` from `base_url` into `root`,
/// each verified against its sha256 before it takes its final name (a
/// mismatch is an error and leaves nothing of that file). `progress` gets
/// (bytes done, bytes total) over the whole component, files already in
/// place counted as done. An interrupted install resumes: complete pieces of
/// a partly fetched file are kept (download.rs).
pub async fn install(
    manifest: &Manifest,
    root: &Path,
    base_url: &str,
    progress: impl Fn(u64, u64) + Send + Sync,
) -> Result<(), String> {
    if let Some(bad) = manifest.files.iter().find(|f| f.path.split(['/', '\\']).any(|part| part == ".." || part.is_empty() || part.contains(':'))) {
        return Err(format!("asr: manifest path {:?} leaves the model folder", bad.path));
    }
    let total = manifest.total_bytes();
    let missing: Vec<ManifestFile> = manifest.missing(root).into_iter().cloned().collect();
    let mut done = total - missing.iter().map(|f| f.bytes).sum::<u64>();
    progress(done, total);
    for file in missing {
        let dest = root.join(&file.path);
        let url = format!("{base_url}{}", file.path);
        let before = done;
        crate::download::fetch(&url, &dest, file.bytes, &file.sha256, |got, _| progress(before + got, total))
            .await
            .map_err(|e| format!("asr: {}: {e}", file.path))?;
        done += file.bytes;
        tracing::info!("asr: installed {} ({} bytes)", file.path, file.bytes);
    }
    progress(total, total);
    Ok(())
}

/// Every file of `manifest` under `root` hashed against it (a dev folder is
/// trusted for nothing either). Fails loud on the first mismatch.
pub fn verify(manifest: &Manifest, root: &Path) -> Result<(), String> {
    for file in &manifest.files {
        let path = root.join(&file.path);
        let len = std::fs::metadata(&path).map_err(|e| format!("asr: {}: {e}", path.display()))?.len();
        if len != file.bytes {
            return Err(format!("asr: {} is {len} bytes, the manifest says {}", path.display(), file.bytes));
        }
        let got = crate::download::sha256_file(&path)?;
        if !got.eq_ignore_ascii_case(&file.sha256) {
            return Err(format!("asr: sha256 mismatch for {}: got {got}, expected {}", path.display(), file.sha256));
        }
    }
    Ok(())
}

/// A GPU the recognizer would open: (api, kind, name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adapter {
    pub api: String,
    pub kind: String,
    pub name: String,
}

/// The adapter to run on, from what wgpu lists: Vulkan before DirectX 12, a
/// discrete card before an integrated one. Virtual and CPU adapters (WARP,
/// llvmpipe) are no GPU: the refusal.
pub fn pick_adapter(adapters: &[Adapter]) -> Result<Adapter, String> {
    for api in ["vulkan", "dx12"] {
        for kind in ["discrete", "integrated"] {
            if let Some(a) = adapters.iter().find(|a| a.api == api && a.kind == kind) {
                return Ok(a.clone());
            }
        }
    }
    Err(NO_GPU.into())
}

/// The adapters wgpu sees (opens no device). A panic inside the graphics
/// stack is "no GPU", never a crash.
pub fn adapters() -> Vec<Adapter> {
    match std::panic::catch_unwind(qwen3_tts_gpu::engine::adapters) {
        Ok(list) => list.into_iter().map(|(api, kind, name)| Adapter { api, kind, name }).collect(),
        Err(_) => {
            tracing::warn!("asr: listing the GPUs panicked");
            Vec::new()
        }
    }
}

/// The adapters, listed once per process: listing loads the Vulkan drivers
/// and whatever layers overlay tools inject, which is not worth repeating on
/// every start (review 1 P3-2).
pub fn adapters_cached() -> Vec<Adapter> {
    static LISTED: std::sync::OnceLock<Vec<Adapter>> = std::sync::OnceLock::new();
    LISTED.get_or_init(adapters).clone()
}

/// Removes 0.1.52's whisper model and its partial downloads from
/// `<app_data_dir>\models`, and nothing else there. Returns how many files
/// went. A file that will not go is logged and left.
pub fn remove_whisper_leftovers(app_data_dir: &Path) -> usize {
    let models = app_data_dir.join("models");
    let Ok(entries) = std::fs::read_dir(&models) else { return 0 };
    let part_prefix = format!("{WHISPER_MODEL_FILE}.");
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let generation = name.strip_prefix(&part_prefix).and_then(|rest| rest.strip_suffix(".part"));
        let ours = name == WHISPER_MODEL_FILE || generation.is_some_and(|g| !g.is_empty() && g.bytes().all(|b| b.is_ascii_digit()));
        if !ours || !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => removed += 1,
            Err(e) => tracing::warn!("asr: removing the old whisper model {}: {e}", entry.path().display()),
        }
    }
    if removed > 0 {
        tracing::info!("asr: removed {removed} file(s) of the old whisper model from {}", models.display());
    }
    removed
}

/// What one region was heard as.
#[derive(Debug, Clone, Default)]
pub struct Heard {
    /// The model's language name ("English"), when it named one.
    pub language: Option<String>,
    pub text: String,
}

/// The loaded recognizer. Dropping it releases its video memory.
pub struct Engine {
    model: Option<qwen3_asr_gpu::model::GpuAsr>,
    pub device: String,
}

impl Engine {
    /// Opens `adapter` and loads the model under `root` onto it. Any failure,
    /// a panic in the GPU stack included, is an error naming the adapter.
    pub fn load(adapter: &Adapter, root: &Path) -> Result<Self, String> {
        let paths = qwen3_asr::AsrPaths { model_dir: root.join("model"), tokenizer: root.join("tokenizer.json") };
        let (api, kind) = (adapter.api.clone(), adapter.kind.clone());
        let loaded = std::panic::catch_unwind(move || -> anyhow::Result<_> {
            let device = qwen3_asr_gpu::model::wgpu_device(&api, &kind)?;
            qwen3_asr_gpu::model::GpuAsr::load(&device, &paths)
        });
        let cannot = |why: String| format!("AI subtitles cannot run on {} ({}): {why}", adapter.name, adapter.api);
        match loaded {
            Ok(Ok(model)) => Ok(Self { device: model.gpu.name(), model: Some(model) }),
            Ok(Err(e)) => Err(cannot(format!("{e:#}"))),
            Err(_) => Err(cannot("the graphics driver failed while loading the model".into())),
        }
    }

    /// Recognizes one region of 16 kHz mono audio. `language` (a model
    /// language name) forces the language; `None` lets the model name it.
    pub fn recognize(&mut self, wav16k: &[f32], language: Option<&str>) -> Result<Heard, String> {
        use qwen3_asr::Recognizer as _;
        let model = self.model.as_mut().ok_or("asr: the engine was released")?;
        let request = qwen3_asr::Request { language: language.map(str::to_owned), ..Default::default() };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| model.transcribe(wav16k, &request)));
        match result {
            Ok(Ok(transcript)) => {
                let parsed = transcript.parsed;
                let language = Some(parsed.language).filter(|l| !l.is_empty());
                Ok(Heard { language, text: parsed.text })
            }
            Ok(Err(e)) => Err(format!("asr: recognition failed: {e:#}")),
            Err(_) => {
                // A half-run decode leaves the device state unknown: drop it.
                self.release();
                Err("asr: the graphics driver failed during recognition".into())
            }
        }
    }

    /// Drops the model (its buffers and recorded decode step) and asks the
    /// device's pools to give the freed pages back to the driver.
    fn release(&mut self) {
        let Some(model) = self.model.take() else { return };
        let client = model.gpu.client.clone();
        // Dropping frees device buffers through the GPU stack, which can
        // panic like any of its calls.
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(model))).is_err() {
            tracing::warn!("asr: dropping the model panicked");
        }
        let cleaned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| client.memory_cleanup()));
        match cleaned {
            Ok(Ok(())) => tracing::info!("asr: engine released"),
            Ok(Err(e)) => tracing::warn!("asr: releasing the video memory: {e:?}"),
            Err(_) => tracing::warn!("asr: releasing the video memory panicked"),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.release();
    }
}

/// The ISO 639-1 code (639-3 for Cantonese) of a model language name, what
/// the web labels the track with.
pub fn language_code(name: &str) -> Option<&'static str> {
    LANGUAGES.iter().find(|(_, n)| n.eq_ignore_ascii_case(name)).map(|(code, _)| *code)
}

/// The model's 30 languages (qwen3_asr::text::SUPPORTED_LANGUAGES) by code.
const LANGUAGES: &[(&str, &str)] = &[
    ("ar", "Arabic"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("de", "German"),
    ("el", "Greek"),
    ("en", "English"),
    ("es", "Spanish"),
    ("fa", "Persian"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("hi", "Hindi"),
    ("hu", "Hungarian"),
    ("id", "Indonesian"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("mk", "Macedonian"),
    ("ms", "Malay"),
    ("nl", "Dutch"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("sv", "Swedish"),
    ("th", "Thai"),
    ("tl", "Filipino"),
    ("tr", "Turkish"),
    ("vi", "Vietnamese"),
    ("yue", "Cantonese"),
    ("zh", "Chinese"),
];

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::{Arc, Mutex};

    use axum::extract::{Path as UrlPath, State};
    use axum::http::{header, HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::Router;
    use sha2::{Digest as _, Sha256};

    fn adapter(api: &str, kind: &str) -> Adapter {
        Adapter { api: api.into(), kind: kind.into(), name: format!("{api} {kind}") }
    }

    #[test]
    fn the_embedded_manifest_is_the_all_q8_component() {
        let m = Manifest::embedded();
        assert_eq!(m.recipe, "all-q8");
        assert_eq!(m.total_bytes(), 853_484_700);
        let paths: Vec<&str> = m.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["model/config.json", "model/model.safetensors", "tokenizer.json"]);
        assert!(m.files.iter().all(|f| f.sha256.len() == 64));
        assert!(MODEL_BASE_URL.ends_with('/') && MODEL_BASE_URL.starts_with("https://huggingface.co/"));
    }

    /// Review 1 P3-5: the 0.1.52 whisper model and its partial downloads are
    /// removed from `models\`; nothing else there is touched.
    #[test]
    fn the_old_whisper_model_is_removed_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("rillio-asr-whisper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let models = dir.join("models");
        std::fs::create_dir_all(models.join("qwen3-asr-0.6b-all-q8-x-v1")).unwrap();
        for name in ["ggml-small-q5_1.bin", "ggml-small-q5_1.bin.3.part", "ggml-small-q5_1.bin.17.part", "ggml-small-q5_1.bin.keep", "other.bin"] {
            std::fs::write(models.join(name), b"x").unwrap();
        }
        let removed = remove_whisper_leftovers(&dir);
        assert_eq!(removed, 3);
        let mut left: Vec<String> = std::fs::read_dir(&models).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["ggml-small-q5_1.bin.keep", "other.bin", "qwen3-asr-0.6b-all-q8-x-v1"]);
        assert_eq!(remove_whisper_leftovers(&dir.join("absent")), 0, "no models folder is nothing to do");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// No GPU, or only a CPU / virtual adapter: the refusal, with its message.
    #[test]
    fn without_a_gpu_the_start_is_refused() {
        assert_eq!(pick_adapter(&[]), Err(NO_GPU.to_string()));
        assert_eq!(pick_adapter(&[adapter("dx12", "cpu"), adapter("vulkan", "cpu"), adapter("vulkan", "virtual")]), Err(NO_GPU.to_string()));
        // Vulkan first, discrete before integrated.
        let all = [adapter("dx12", "discrete"), adapter("vulkan", "integrated"), adapter("vulkan", "discrete")];
        assert_eq!(pick_adapter(&all).unwrap(), adapter("vulkan", "discrete"));
        assert_eq!(pick_adapter(&all[..2]).unwrap(), adapter("vulkan", "integrated"));
        assert_eq!(pick_adapter(&all[..1]).unwrap(), adapter("dx12", "discrete"));
    }

    #[test]
    fn language_names_map_to_codes() {
        assert_eq!(language_code("English"), Some("en"));
        assert_eq!(language_code("japanese"), Some("ja"));
        assert_eq!(language_code("Klingon"), None);
        for name in qwen3_asr::text::SUPPORTED_LANGUAGES {
            assert!(language_code(name).is_some(), "{name} has no code");
        }
    }

    // ---- install ---------------------------------------------------------

    struct Repo {
        files: Vec<(String, Vec<u8>)>,
        requests: Mutex<Vec<String>>,
    }

    async fn serve(State(repo): State<Arc<Repo>>, UrlPath(path): UrlPath<String>, headers: HeaderMap) -> Response {
        repo.requests.lock().unwrap().push(path.clone());
        let Some((_, body)) = repo.files.iter().find(|(p, _)| *p == path) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).expect("ranged requests only");
        let (start, end) = range
            .strip_prefix("bytes=")
            .and_then(|r| r.split_once('-'))
            .map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()))
            .unwrap();
        let end = end.min(body.len() - 1);
        (
            StatusCode::PARTIAL_CONTENT,
            [(header::CONTENT_RANGE, format!("bytes {start}-{end}/{}", body.len()))],
            body[start..=end].to_vec(),
        )
            .into_response()
    }

    async fn start_repo(repo: Arc<Repo>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().route("/c/{*path}", get(serve)).with_state(repo);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://127.0.0.1:{port}/c/")
    }

    fn manifest_of(files: &[(String, Vec<u8>)]) -> Manifest {
        Manifest {
            name: "test".into(),
            version: 1,
            recipe: "all-q8".into(),
            files: files
                .iter()
                .map(|(path, body)| ManifestFile {
                    path: path.clone(),
                    bytes: body.len() as u64,
                    sha256: Sha256::digest(body).iter().map(|b| format!("{b:02x}")).collect(),
                })
                .collect(),
        }
    }

    fn fresh_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rillio-asr-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn files() -> Vec<(String, Vec<u8>)> {
        vec![
            ("model/config.json".into(), b"{\"x\":1}".to_vec()),
            ("model/model.safetensors".into(), (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect()),
            ("tokenizer.json".into(), b"tokens".to_vec()),
        ]
    }

    /// Every file lands at its manifest path, verified; files already in
    /// place are not fetched again; progress ends at the component's total.
    #[tokio::test(flavor = "multi_thread")]
    async fn install_fetches_what_is_missing_and_verifies_it() {
        let files = files();
        let manifest = manifest_of(&files);
        let repo = Arc::new(Repo { files: files.clone(), requests: Mutex::new(Vec::new()) });
        let base = start_repo(repo.clone()).await;
        let root = fresh_dir("install");
        // The tokenizer is already there (an earlier, interrupted install).
        std::fs::write(root.join("tokenizer.json"), b"tokens").unwrap();
        assert_eq!(manifest.missing(&root).len(), 2);

        let last = Arc::new(Mutex::new((0, 0)));
        let sink = last.clone();
        install(&manifest, &root, &base, move |done, total| *sink.lock().unwrap() = (done, total)).await.unwrap();

        for (path, body) in &files {
            assert_eq!(&std::fs::read(root.join(path)).unwrap(), body, "{path}");
        }
        assert!(manifest.missing(&root).is_empty());
        verify(&manifest, &root).unwrap();
        assert_eq!(*last.lock().unwrap(), (manifest.total_bytes(), manifest.total_bytes()));
        assert!(!repo.requests.lock().unwrap().iter().any(|p| p == "tokenizer.json"), "a file in place is not fetched");
    }

    /// A file whose bytes do not hash to the manifest's sha256 fails loud
    /// and never takes its final name.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hash_mismatch_fails_loud_and_installs_nothing() {
        let files = files();
        let mut manifest = manifest_of(&files);
        manifest.files[1].sha256 = "0".repeat(64);
        let repo = Arc::new(Repo { files, requests: Mutex::new(Vec::new()) });
        let base = start_repo(repo).await;
        let root = fresh_dir("mismatch");

        let err = install(&manifest, &root, &base, |_, _| {}).await.unwrap_err();

        assert!(err.contains("model/model.safetensors") && err.contains("sha256 mismatch"), "{err}");
        assert!(!root.join("model/model.safetensors").exists());
        assert_eq!(manifest.missing(&root).len(), 2, "only the file before it is in place");
    }

    /// A dev folder (or a file changed after install) is checked against the
    /// hashes too.
    #[test]
    fn verify_names_the_file_that_differs() {
        let files = files();
        let manifest = manifest_of(&files);
        let root = fresh_dir("verify");
        for (path, body) in &files {
            let dest = root.join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(dest, body).unwrap();
        }
        verify(&manifest, &root).unwrap();
        let mut changed = files[2].1.clone();
        changed[0] ^= 1;
        std::fs::write(root.join("tokenizer.json"), changed).unwrap();
        let err = verify(&manifest, &root).unwrap_err();
        assert!(err.contains("tokenizer.json") && err.contains("sha256 mismatch"), "{err}");
    }

    #[test]
    fn a_manifest_path_cannot_leave_the_model_folder() {
        let mut manifest = manifest_of(&files());
        manifest.files[0].path = "../evil.json".into();
        let root = fresh_dir("escape");
        let err = tauri::async_runtime::block_on(install(&manifest, &root, "http://127.0.0.1:9/", |_, _| {})).unwrap_err();
        assert!(err.contains("leaves the model folder"), "{err}");
    }
}
