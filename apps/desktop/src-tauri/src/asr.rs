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
    /// The model's language name ("English"), when it named one. None both
    /// for its own "language None" (its answer for no speech) and for a
    /// decode that named no language at all: `qwen3_asr::text::parse_output`
    /// reads the two the same, and keeps any text written after either.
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

    /// The model's log-probability of naming each of `languages` (model
    /// language names) as this region's language, all from ONE pass of the
    /// model over the region (encoder and prefill, `prefill_logits`) however
    /// many names: the distribution over the token after "language" (the
    /// model's own first word), read at each name's first token. Each of the
    /// model's 30 names begins with a token of its own (checked with the
    /// tokenizer, 2026-12-07: 28 are one token, Macedonian and Cantonese two),
    /// so that token is the choice of language; what follows it (a name's
    /// second token, the text tag) is the output format, near-certain once
    /// the name has begun. Two names sharing a first token are an error: this
    /// score could not tell them apart. Comparable between languages for the
    /// same audio. (It replaced a teacher-forced pass per language, each
    /// re-running the encoder: review 0.1.55 P2-2.) The measurements use it;
    /// the tag's prior decides with [`Engine::language_log_odds`], which
    /// takes any two names the model writes.
    pub fn language_logprobs(&mut self, wav16k: &[f32], languages: &[&str]) -> Result<Vec<f32>, String> {
        use qwen3_asr::Recognizer as _;
        let model = self.model.as_mut().ok_or("asr: the engine was released")?;
        let mut firsts: Vec<u32> = Vec::with_capacity(languages.len());
        for (i, language) in languages.iter().enumerate() {
            let ids = model
                .tokenizer()
                .encode(&format!(" {language}"))
                .map_err(|e| format!("asr: tokenizing the language name {language}: {e:#}"))?;
            let first = *ids.first().ok_or_else(|| format!("asr: the language name {language:?} has no tokens"))?;
            if let Some(j) = firsts.iter().position(|&f| f == first).filter(|&j| !languages[j].eq_ignore_ascii_case(language)) {
                return Err(format!("asr: {} and {language} begin with the same token: one pass cannot score them apart (pair {j}, {i})", languages[j]));
            }
            firsts.push(first);
        }
        let request = qwen3_asr::Request { prefix: "language".into(), ..Default::default() };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| model.prefill_logits(wav16k, &request)));
        let logits = match result {
            Ok(Ok((_ids, logits))) => logits,
            Ok(Err(e)) => return Err(format!("asr: scoring the language failed: {e:#}")),
            Err(_) => {
                self.release();
                return Err("asr: the graphics driver failed while scoring the language".into());
            }
        };
        token_logprobs(&logits, &firsts)
    }

    /// How much likelier the model is to name `a` than `b` as this region's
    /// language: the log-odds of the two names, read where their token
    /// sequences (" Name<asr_text>", what the model writes after
    /// "language") part. Names with first tokens of their own (any two of
    /// the model's 30) part at once: ONE pass over the region
    /// (`prefill_logits`), as `language_logprobs`. Names the model is not
    /// limited to can share a start ("Malayalam" is Malay + alam, review
    /// 0.1.55 round 2 P3-5): then the shared tokens are forced and the
    /// distribution after them is read (`forced_logits`, one pass too, rare).
    /// Either way the shared tokens' probability cancels, and what follows
    /// the parting token is the output format, near-certain once the name
    /// has parted.
    pub fn language_log_odds(&mut self, wav16k: &[f32], a: &str, b: &str) -> Result<f32, String> {
        use qwen3_asr::Recognizer as _;
        let model = self.model.as_mut().ok_or("asr: the engine was released")?;
        let (tokens_a, tokens_b) = (name_tokens(model.tokenizer(), a)?, name_tokens(model.tokenizer(), b)?);
        let Some(part) = parting(&tokens_a, &tokens_b).map_err(|e| format!("asr: {a} and {b}: {e}"))? else {
            return Ok(0.0);
        };
        let request = qwen3_asr::Request { prefix: "language".into(), ..Default::default() };
        let shared = &tokens_a[..part.at];
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if shared.is_empty() {
                model.prefill_logits(wav16k, &request).map(|(_ids, logits)| logits)
            } else {
                // Rows: one per forced token and the one after the last;
                // the last is the distribution after the shared tokens.
                model.forced_logits(wav16k, &request, shared).map(|(logits, _encoded)| {
                    let vocab = logits.len() / (shared.len() + 1);
                    logits[shared.len() * vocab..].to_vec()
                })
            }
        }));
        let row = match result {
            Ok(Ok(row)) => row,
            Ok(Err(e)) => return Err(format!("asr: scoring the language failed: {e:#}")),
            Err(_) => {
                self.release();
                return Err("asr: the graphics driver failed while scoring the language".into());
            }
        };
        let lps = token_logprobs(&row, &[part.a, part.b])?;
        Ok(lps[0] - lps[1])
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

/// What the model writes for a language name after "language": the name's
/// tokens, then the text tag.
fn name_tokens(tokenizer: &qwen3_asr::text::AsrTokenizer, name: &str) -> Result<Vec<u32>, String> {
    tokenizer.encode(&format!(" {name}<asr_text>")).map_err(|e| format!("asr: tokenizing the language name {name}: {e:#}"))
}

/// Where two names' token sequences part: after `at` shared tokens, `a`
/// writes token `a`, `b` writes `b`.
#[derive(Debug, PartialEq, Eq)]
struct Parting {
    at: usize,
    a: u32,
    b: u32,
}

/// [`Parting`] of two sequences; None when they are the same (the same
/// name: no odds either way). One ending where the other goes on cannot
/// happen for two " Name<asr_text>" (both end with the tag), and fails loud.
fn parting(a: &[u32], b: &[u32]) -> Result<Option<Parting>, String> {
    let at = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    match (a.get(at), b.get(at)) {
        (Some(&ta), Some(&tb)) => Ok(Some(Parting { at, a: ta, b: tb })),
        (None, None) => Ok(None),
        _ => Err(format!("one name's tokens are a prefix of the other's ({a:?}, {b:?})")),
    }
}

/// The log-probability of each of `tokens` under one row of logits (a
/// vocabulary's worth): the row's log-softmax at each.
fn token_logprobs(row: &[f32], tokens: &[u32]) -> Result<Vec<f32>, String> {
    if row.is_empty() {
        return Err("asr: no logits".into());
    }
    let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let norm = row.iter().map(|&x| ((x - max) as f64).exp()).sum::<f64>().ln() + max as f64;
    tokens
        .iter()
        .map(|&token| {
            let logit = *row.get(token as usize).ok_or_else(|| format!("asr: token {token} is past the vocabulary of {}", row.len()))?;
            Ok((logit as f64 - norm) as f32)
        })
        .collect()
}

/// The ISO 639-1 code (639-3 for Cantonese) of a model language name, what
/// the web labels the track with.
pub fn language_code(name: &str) -> Option<&'static str> {
    LANGUAGES.iter().find(|(_, _, n)| n.eq_ignore_ascii_case(name)).map(|(code, _, _)| *code)
}

/// The model's name for the language an audio track is tagged with (mpv's
/// `lang`: ISO 639-2, bibliographic or terminological, or 639-1, sometimes
/// with a region, "en-US"). None for no tag, "und", or a language the model
/// does not know.
pub fn language_of_tag(tag: &str) -> Option<&'static str> {
    let base = tag.trim().split(['-', '_']).next()?.to_ascii_lowercase();
    LANGUAGES
        .iter()
        .find(|(one, others, _)| *one == base || others.contains(&base.as_str()))
        .map(|(_, _, name)| *name)
}

/// The model's 30 languages (qwen3_asr::text::SUPPORTED_LANGUAGES): the code
/// the web labels with, the other codes a track may be tagged with (ISO
/// 639-2/T, 639-2/B where it differs, 639-3), the model's name.
const LANGUAGES: &[(&str, &[&str], &str)] = &[
    ("ar", &["ara"], "Arabic"),
    ("cs", &["ces", "cze"], "Czech"),
    ("da", &["dan"], "Danish"),
    ("de", &["deu", "ger"], "German"),
    ("el", &["ell", "gre"], "Greek"),
    ("en", &["eng"], "English"),
    ("es", &["spa"], "Spanish"),
    ("fa", &["fas", "per"], "Persian"),
    ("fi", &["fin"], "Finnish"),
    ("fr", &["fra", "fre"], "French"),
    ("hi", &["hin"], "Hindi"),
    ("hu", &["hun"], "Hungarian"),
    ("id", &["ind"], "Indonesian"),
    ("it", &["ita"], "Italian"),
    ("ja", &["jpn"], "Japanese"),
    ("ko", &["kor"], "Korean"),
    ("mk", &["mkd", "mac"], "Macedonian"),
    ("ms", &["msa", "may"], "Malay"),
    ("nl", &["nld", "dut"], "Dutch"),
    ("pl", &["pol"], "Polish"),
    ("pt", &["por"], "Portuguese"),
    ("ro", &["ron", "rum"], "Romanian"),
    ("ru", &["rus"], "Russian"),
    ("sv", &["swe"], "Swedish"),
    ("th", &["tha"], "Thai"),
    ("tl", &["tgl", "fil"], "Filipino"),
    ("tr", &["tur"], "Turkish"),
    ("vi", &["vie"], "Vietnamese"),
    ("yue", &[], "Cantonese"),
    ("zh", &["zho", "chi", "cmn"], "Chinese"),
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

    /// An audio track's tag, as files carry it, names the model's language.
    #[test]
    fn track_tags_map_to_model_languages() {
        assert_eq!(language_of_tag("eng"), Some("English"));
        assert_eq!(language_of_tag("jpn"), Some("Japanese"));
        assert_eq!(language_of_tag("ja"), Some("Japanese"));
        assert_eq!(language_of_tag("ger"), Some("German"));
        assert_eq!(language_of_tag("deu"), Some("German"));
        assert_eq!(language_of_tag("en-US"), Some("English"));
        assert_eq!(language_of_tag("pt_BR"), Some("Portuguese"));
        assert_eq!(language_of_tag(" FRE "), Some("French"));
        assert_eq!(language_of_tag("und"), None);
        assert_eq!(language_of_tag("heb"), None, "Hebrew is not one of the model's languages");
        assert_eq!(language_of_tag(""), None);
        for name in qwen3_asr::text::SUPPORTED_LANGUAGES {
            let code = language_code(name).unwrap();
            assert_eq!(language_of_tag(code), Some(name), "{code}");
        }
    }

    /// Each token's log-probability: the row's log-softmax at it.
    #[test]
    fn a_row_scores_each_token() {
        let ln = |x: f64| x.ln();
        let row = [0.0, ln(3.0) as f32, 0.0];
        let lps = token_logprobs(&row, &[1, 2]).unwrap();
        let expected = [ln(3.0 / 5.0), ln(1.0 / 5.0)];
        for (lp, want) in lps.iter().zip(expected) {
            assert!((*lp as f64 - want).abs() < 1e-5, "{lp} vs {want}");
        }
        assert!(token_logprobs(&row, &[3]).is_err(), "a token past the vocabulary");
        assert!(token_logprobs(&[], &[0]).is_err(), "no logits");
    }

    /// Review 0.1.55 round 2 P3-5: two names are scored where their tokens
    /// part. The model's own names part at the first token; a name outside
    /// them can share a start with one of them ("Malayalam" = Malay + alam)
    /// and parts later, which used to end the whole transcription with an
    /// error ("begin with the same token").
    #[test]
    fn two_names_are_scored_where_their_tokens_part() {
        const TAG: u32 = 900;
        let malay = [77, TAG];
        let malayalam = [77, 12, TAG];
        assert_eq!(parting(&malayalam, &malay), Ok(Some(Parting { at: 1, a: 12, b: TAG })));
        assert_eq!(parting(&[5, TAG], &[6, TAG]), Ok(Some(Parting { at: 0, a: 5, b: 6 })));
        assert_eq!(parting(&malay, &malay), Ok(None), "the same name");
        assert!(parting(&[77], &[77, 12]).is_err(), "a sequence without the tag fails loud");
    }

    /// The same with the model's own tokenizer (ignored: needs the model
    /// folder, CPU only): every pair of the model's 30 names parts at the
    /// first token; names outside them that the model may still write, and
    /// that share a first token with one of the 30, part later and are
    /// scored, not refused.
    ///   RILLIO_MODELS_DIR=<component-v1> cargo test --lib asr::tests::real_names_part -- --ignored
    #[test]
    #[ignore]
    fn real_names_part() {
        let dir = std::env::var(MODELS_DIR_ENV).expect(MODELS_DIR_ENV);
        let tokenizer = qwen3_asr::text::AsrTokenizer::load(&std::path::Path::new(&dir).join("tokenizer.json"), 151_676).unwrap();
        let tokens = |name: &str| name_tokens(&tokenizer, name).unwrap();
        let own = qwen3_asr::text::SUPPORTED_LANGUAGES;
        for a in own {
            for b in own.iter().filter(|b| **b != a) {
                assert_eq!(parting(&tokens(a), &tokens(b)).unwrap().map(|p| p.at), Some(0), "{a} / {b}");
            }
        }
        let mut later = Vec::new();
        for other in ["Malayalam", "Hebrew", "Ukrainian", "Tamil", "Bengali", "Urdu", "Catalan", "Norwegian", "Slovak", "Serbian", "Croatian", "Bulgarian", "Latvian", "Lithuanian", "Swahili", "Tagalog", "Mandarin", "Portuguese (Brazil)", "Indonesian Malay"] {
            for name in own {
                let part = parting(&tokens(other), &tokens(name)).unwrap().expect("different names");
                if part.at > 0 {
                    later.push(format!("{other}/{name}@{}", part.at));
                }
            }
        }
        eprintln!("names that part after the first token: {later:?}");
        assert!(later.iter().any(|p| p.starts_with("Malayalam/Malay@")), "{later:?}");
    }

    /// `language_log_odds` on a real GPU (ignored, through gpu-go), review
    /// 0.1.55 round 2 P3-5: per clip, for a pair that parts at once and one
    /// that shares a first token, the pair's log-odds against the full
    /// teacher-forced " Name<asr_text>" of each (one forced pass per name).
    /// They differ only by the tokens after the parting one.
    ///   RILLIO_MODELS_DIR=<component-v1> RILLIO_LANG_CLIPS=<path TAB language per line>
    ///   cargo test --lib asr::tests::pair_odds_on_real_clips -- --ignored --nocapture
    #[test]
    #[ignore]
    fn pair_odds_on_real_clips() {
        use qwen3_asr::Recognizer as _;
        let list = std::fs::read_to_string(std::env::var("RILLIO_LANG_CLIPS").expect("RILLIO_LANG_CLIPS")).unwrap();
        let manifest = Manifest::embedded();
        let root = model_root(&std::env::temp_dir(), &manifest);
        assert!(root.dev, "set {MODELS_DIR_ENV}");
        verify(&manifest, &root.path).unwrap();
        let mut engine = Engine::load(&pick_adapter(&adapters()).unwrap(), &root.path).unwrap();
        let full = |engine: &mut Engine, audio: &[f32], language: &str| -> f32 {
            let model = engine.model.as_mut().unwrap();
            let forced = name_tokens(model.tokenizer(), language).unwrap();
            let request = qwen3_asr::Request { prefix: "language".into(), ..Default::default() };
            let (logits, _) = model.forced_logits(audio, &request, &forced).unwrap();
            let vocab = logits.len() / (forced.len() + 1);
            forced.iter().enumerate().map(|(i, &t)| token_logprobs(&logits[i * vocab..(i + 1) * vocab], &[t]).unwrap()[0]).sum()
        };
        let mut worst = [0.0f32; 2];
        for line in list.lines().filter(|l| !l.trim().is_empty()).step_by(6) {
            let (path, _) = line.split_once('\t').expect("path TAB language");
            let audio = qwen3_asr_gpu::load_wav16k(std::path::Path::new(path)).unwrap();
            for (i, (a, b)) in [("Japanese", "English"), ("Malayalam", "Malay")].into_iter().enumerate() {
                let pair = engine.language_log_odds(&audio, a, b).unwrap();
                let whole = full(&mut engine, &audio, a) - full(&mut engine, &audio, b);
                assert!(pair.is_finite() && whole.is_finite());
                worst[i] = worst[i].max((pair - whole).abs());
                eprintln!("{path}\t{a}/{b}\tpair {pair:.3}\tfull {whole:.3}");
            }
        }
        eprintln!("RESULT largest |pair - full|: parting at once {:.4}, parting later {:.4}", worst[0], worst[1]);
    }

    /// THE SCORING COST on a real GPU (ignored, through gpu-go), review
    /// 0.1.55 P2-2: per clip, interleaved so a shared card's load falls on
    /// both alike, the two teacher-forced passes the prior used to cost (one
    /// per language, " Name<asr_text>" forced, each re-running the encoder)
    /// against one `language_logprobs`, for Japanese against English; and
    /// both ways' log-odds. One TSV row per clip to `$RILLIO_LANG_OUT`.
    ///   RILLIO_MODELS_DIR=<component-v1> RILLIO_LANG_CLIPS=<path TAB language per line>
    ///   RILLIO_LANG_OUT=<out.tsv> cargo test --lib asr::tests::scoring_cost_on_real_clips -- --ignored --nocapture
    #[test]
    #[ignore]
    fn scoring_cost_on_real_clips() {
        use qwen3_asr::Recognizer as _;
        use std::time::Instant;
        let list = std::fs::read_to_string(std::env::var("RILLIO_LANG_CLIPS").expect("RILLIO_LANG_CLIPS")).unwrap();
        let manifest = Manifest::embedded();
        let root = model_root(&std::env::temp_dir(), &manifest);
        assert!(root.dev, "set {MODELS_DIR_ENV}");
        verify(&manifest, &root.path).unwrap();
        let mut engine = Engine::load(&pick_adapter(&adapters()).unwrap(), &root.path).unwrap();
        let forced_pass = |engine: &mut Engine, audio: &[f32], language: &str| -> f32 {
            let model = engine.model.as_mut().unwrap();
            let forced = model.tokenizer().encode(&format!(" {language}<asr_text>")).unwrap();
            let request = qwen3_asr::Request { prefix: "language".into(), ..Default::default() };
            let (logits, _) = model.forced_logits(audio, &request, &forced).unwrap();
            let vocab = logits.len() / (forced.len() + 1);
            forced.iter().enumerate().map(|(i, &t)| token_logprobs(&logits[i * vocab..(i + 1) * vocab], &[t]).unwrap()[0]).sum()
        };
        let mut rows = vec!["clip\ttrue\tforced_ms\tone_pass_ms\tforced_logodds\tone_pass_logodds".to_owned()];
        for (n, line) in list.lines().filter(|l| !l.trim().is_empty()).enumerate() {
            let (path, truth) = line.split_once('\t').expect("path TAB language");
            let audio = qwen3_asr_gpu::load_wav16k(std::path::Path::new(path)).unwrap();
            let forced = |engine: &mut Engine| {
                let t = Instant::now();
                let ja = forced_pass(engine, &audio, "Japanese");
                let en = forced_pass(engine, &audio, "English");
                (t.elapsed().as_secs_f64() * 1000.0, ja - en)
            };
            let one_pass = |engine: &mut Engine| {
                let t = Instant::now();
                let s = engine.language_logprobs(&audio, &["Japanese", "English"]).unwrap();
                (t.elapsed().as_secs_f64() * 1000.0, s[0] - s[1])
            };
            // Alternate which goes first, so neither always meets a warm or a busy card.
            let ((forced_ms, forced_odds), (one_ms, one_odds)) = if n % 2 == 0 {
                let f = forced(&mut engine);
                (f, one_pass(&mut engine))
            } else {
                let o = one_pass(&mut engine);
                (forced(&mut engine), o)
            };
            let name = std::path::Path::new(path).file_name().unwrap().to_string_lossy().into_owned();
            let row = format!("{name}\t{truth}\t{forced_ms:.1}\t{one_ms:.1}\t{forced_odds:.3}\t{one_odds:.3}");
            eprintln!("{row}");
            rows.push(row);
        }
        if let Ok(out) = std::env::var("RILLIO_LANG_OUT") {
            std::fs::write(out, rows.join("\n") + "\n").unwrap();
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
