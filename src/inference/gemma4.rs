//! Embedded in-process Gemma 4 engine powered by `mistralrs` (pure Rust / Candle).
//!
//! Eliminates external daemon setup (`ollama serve`, `llama-server`, Python).
//! Discovers local GGUF or Hugging Face cached weights before touching any network
//! and supports instant in-RAM model unloading on idle or panic-wipe.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
#[cfg(feature = "embedded-gemma4")]
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

use crate::inference::{InferenceError, StreamEvent};
#[cfg(feature = "embedded-gemma4")]
use crate::telemetry_lab::StageTimer;

pub const DEFAULT_GEMMA4_MODEL_ID: &str = "google/gemma-4-E2B-it";

/// Discovered local weight source for Gemma 4.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "path")]
pub enum LocalModelSource {
    GgufFile { dir: PathBuf, filename: String },
    LocalDir(PathBuf),
    CachedHubRepo(String),
    NotCached,
}

/// Live readiness status surfaced to the Dynamic Island UI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Gemma4Status {
    pub model_id: String,
    pub feature_enabled: bool,
    pub loaded_in_memory: bool,
    pub local_source: LocalModelSource,
    pub cache_dir: PathBuf,
}

/// Returns the app-managed local model/cache directory (`%LOCALAPPDATA%\untraceable\models` on Windows).
pub fn default_models_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local_app_data)
            .join("untraceable")
            .join("models");
    }

    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("untraceable")
            .join("models");
    }

    PathBuf::from("models")
}

/// Checks if a Hugging Face repo ID is already cached under `HF_HOME` / `~/.cache/huggingface/hub`.
fn find_hf_cached_repo(model_id: &str) -> Option<String> {
    let hub_folder = format!("models--{}", model_id.replace('/', "--"));
    let mut candidates = Vec::new();

    if let Ok(hf_home) = std::env::var("HF_HOME") {
        candidates.push(PathBuf::from(hf_home).join("hub").join(&hub_folder));
    }
    candidates.push(default_models_dir().join("hf_cache").join("hub").join(&hub_folder));

    if let Ok(user_profile) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        candidates.push(
            PathBuf::from(user_profile)
                .join(".cache")
                .join("huggingface")
                .join("hub")
                .join(&hub_folder),
        );
    }

    for repo_dir in candidates {
        let snapshots = repo_dir.join("snapshots");
        if let Ok(entries) = std::fs::read_dir(snapshots) {
            for snap in entries.flatten() {
                let p = snap.path();
                if p.is_dir() && snapshot_has_weights(&p) {
                    return Some(model_id.to_string());
                }
            }
        }
    }
    None
}

fn snapshot_has_weights(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
            if ext.eq_ignore_ascii_case("safetensors")
                || ext.eq_ignore_ascii_case("uqff")
                || ext.eq_ignore_ascii_case("gguf")
            {
                if let Ok(meta) = std::fs::metadata(&p) {
                    if meta.len() > 1024 * 1024 {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn inspect_model_path(path: &Path) -> Option<LocalModelSource> {
    if path.is_file() {
        let is_gguf = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("gguf"))
            .unwrap_or(false);
        if is_gguf {
            let dir = path.parent()?.to_path_buf();
            let filename = path.file_name()?.to_string_lossy().to_string();
            return Some(LocalModelSource::GgufFile { dir, filename });
        }
        return None;
    }

    if path.is_dir() {
        if path.join("config.json").is_file() {
            return Some(LocalModelSource::LocalDir(path.to_path_buf()));
        }
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("gguf"))
                        .unwrap_or(false)
                {
                    let name = p.file_name()?.to_string_lossy().to_string();
                    return Some(LocalModelSource::GgufFile {
                        dir: path.to_path_buf(),
                        filename: name,
                    });
                }
                if p.is_dir() && p.join("config.json").is_file() {
                    return Some(LocalModelSource::LocalDir(p));
                }
            }
        }
    }
    None
}

/// Discovers locally available Gemma 4 weights without making any network requests.
pub fn discover_local_gemma4(model_id: &str) -> LocalModelSource {
    if let Ok(explicit) = std::env::var("UNTRACEABLE_MODEL_PATH") {
        if let Some(found) = inspect_model_path(Path::new(&explicit)) {
            return found;
        }
    }

    let search_dirs = [PathBuf::from("models"), default_models_dir()];
    for dir in &search_dirs {
        if let Some(found) = inspect_model_path(dir) {
            return found;
        }
    }

    if let Some(repo) = find_hf_cached_repo(model_id) {
        return LocalModelSource::CachedHubRepo(repo);
    }

    LocalModelSource::NotCached
}

/// Manages an in-process `mistralrs::Model` lifecycle (lazy load, streaming, instant unload).
pub struct EmbeddedGemma4Engine {
    #[cfg(feature = "embedded-gemma4")]
    loaded: Mutex<Option<(String, Arc<mistralrs::Model>)>>,
    #[cfg(not(feature = "embedded-gemma4"))]
    loaded: Mutex<Option<String>>,
}

impl Default for EmbeddedGemma4Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl EmbeddedGemma4Engine {
    pub fn new() -> Self {
        Self {
            loaded: Mutex::new(None),
        }
    }

    pub async fn status(&self, model_id: &str) -> Gemma4Status {
        let loaded_in_memory = self.loaded.lock().await.is_some();
        Gemma4Status {
            model_id: model_id.to_string(),
            feature_enabled: cfg!(feature = "embedded-gemma4"),
            loaded_in_memory,
            local_source: discover_local_gemma4(model_id),
            cache_dir: default_models_dir(),
        }
    }

    /// Immediately drops the loaded model from memory (freeing weights & KV cache).
    pub async fn unload(&self) {
        let mut guard = self.loaded.lock().await;
        *guard = None;
    }

    /// Ensures the Gemma 4 model is loaded in RAM.
    /// When `allow_download` is false (default `local_only` inference path), refuses to
    /// download weights over the network if no local copy is present.
    pub async fn ensure_loaded(
        &self,
        model_id: &str,
        allow_download: bool,
    ) -> Result<(), InferenceError> {
        #[cfg(not(feature = "embedded-gemma4"))]
        {
            let _ = (model_id, allow_download);
            Err(InferenceError::EngineUnavailable(
                "compiled without 'embedded-gemma4' feature".into(),
            ))
        }

        #[cfg(feature = "embedded-gemma4")]
        {
            use mistralrs::{DeviceMapSetting, GgufModelBuilder, IsqBits, ModelBuilder};

            let mut guard = self.loaded.lock().await;
            if let Some((loaded_id, _)) = guard.as_ref() {
                if loaded_id == model_id {
                    return Ok(());
                }
            }

            let source = discover_local_gemma4(model_id);
            let cache_root = default_models_dir().join("hf_cache");
            let _ = std::fs::create_dir_all(&cache_root);
            if std::env::var_os("HF_HOME").is_none() {
                std::env::set_var("HF_HOME", &cache_root);
            }

            let model = match source {
                LocalModelSource::GgufFile { dir, filename } => {
                    std::env::set_var("HF_HUB_OFFLINE", "1");
                    GgufModelBuilder::new(dir.to_string_lossy().as_ref(), vec![filename])
                        .build()
                        .await
                        .map_err(|e| InferenceError::EngineLoad(e.to_string()))?
                }
                LocalModelSource::LocalDir(dir) => {
                    std::env::set_var("HF_HUB_OFFLINE", "1");
                    ModelBuilder::new(dir.to_string_lossy().as_ref())
                        .with_force_cpu()
                        .with_device_mapping(DeviceMapSetting::dummy())
                        .with_auto_isq(IsqBits::Four)
                        .build()
                        .await
                        .map_err(|e| InferenceError::EngineLoad(e.to_string()))?
                }
                LocalModelSource::CachedHubRepo(repo) => {
                    std::env::set_var("HF_HUB_OFFLINE", "1");
                    ModelBuilder::new(&repo)
                        .with_force_cpu()
                        .with_device_mapping(DeviceMapSetting::dummy())
                        .with_auto_isq(IsqBits::Four)
                        .build()
                        .await
                        .map_err(|e| InferenceError::EngineLoad(e.to_string()))?
                }
                LocalModelSource::NotCached => {
                    if !allow_download {
                        return Err(InferenceError::ModelNotCached(format!(
                            "Gemma 4 ('{model_id}') is not cached locally yet. Click 'Fetch Gemma 4 (Once)' in the island or place a GGUF/Safetensors folder under {}",
                            default_models_dir().display()
                        )));
                    }
                    std::env::remove_var("HF_HUB_OFFLINE");
                    let built = ModelBuilder::new(model_id)
                        .with_force_cpu()
                        .with_device_mapping(DeviceMapSetting::dummy())
                        .with_auto_isq(IsqBits::Four)
                        .build()
                        .await
                        .map_err(|e| InferenceError::EngineLoad(e.to_string()))?;
                    std::env::set_var("HF_HUB_OFFLINE", "1");
                    built
                }
            };

            *guard = Some((model_id.to_string(), Arc::new(model)));
            Ok(())
        }
    }

    /// Streams chat completion tokens directly from the embedded Rust Gemma 4 model.
    pub async fn stream_chat(
        &self,
        model_id: &str,
        system_prompt: &str,
        user_prompt: &str,
        tx: mpsc::UnboundedSender<StreamEvent>,
    ) -> Result<String, InferenceError> {
        #[cfg(not(feature = "embedded-gemma4"))]
        {
            let _ = (model_id, system_prompt, user_prompt, tx);
            Err(InferenceError::EngineUnavailable(
                "compiled without 'embedded-gemma4' feature".into(),
            ))
        }

        #[cfg(feature = "embedded-gemma4")]
        {
            use mistralrs::{Response, TextMessageRole, TextMessages};

            self.ensure_loaded(model_id, false).await?;

            let model = {
                let guard = self.loaded.lock().await;
                guard
                    .as_ref()
                    .map(|(_, m)| Arc::clone(m))
                    .ok_or_else(|| InferenceError::EngineLoad("model not loaded".into()))?
            };

            let timer = StageTimer::start();
            let mut ttft_ms: Option<u64> = None;
            let mut full_text = String::new();

            let messages = TextMessages::new()
                .add_message(TextMessageRole::System, system_prompt)
                .add_message(TextMessageRole::User, user_prompt);

            let mut stream = model
                .stream_chat_request(messages)
                .await
                .map_err(|e| InferenceError::EngineRun(e.to_string()))?;

            while let Some(resp) = stream.next().await {
                match resp {
                    Response::Chunk(chunk) => {
                        if let Some(choice) = chunk.choices.first() {
                            if let Some(content) = &choice.delta.content {
                                if !content.is_empty() {
                                    if ttft_ms.is_none() {
                                        ttft_ms = Some(timer.elapsed_ms());
                                    }
                                    full_text.push_str(content);
                                    let _ = tx.send(StreamEvent::Token(content.clone()));
                                }
                            }
                        }
                    }
                    Response::InternalError(err) => {
                        return Err(InferenceError::EngineRun(err.to_string()));
                    }
                    Response::ModelError(msg, _) => {
                        return Err(InferenceError::EngineRun(msg));
                    }
                    _ => {}
                }
            }

            let total_ms = timer.elapsed_ms();
            let _ = tx.send(StreamEvent::Done { ttft_ms, total_ms });
            Ok(full_text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspects_gguf_and_safetensors_dirs() {
        let base = std::env::temp_dir().join(format!(
            "untraceable_gemma4_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let gguf = base.join("gemma-4-E2B-it-Q4_K_M.gguf");
        std::fs::write(&gguf, b"GGUF").unwrap();

        let found_file = inspect_model_path(&gguf).unwrap();
        assert_eq!(
            found_file,
            LocalModelSource::GgufFile {
                dir: base.clone(),
                filename: "gemma-4-E2B-it-Q4_K_M.gguf".into(),
            }
        );

        let found_dir = inspect_model_path(&base).unwrap();
        assert_eq!(found_dir, found_file);

        let sf_dir = base.join("safetensors");
        std::fs::create_dir_all(&sf_dir).unwrap();
        std::fs::write(sf_dir.join("config.json"), b"{}").unwrap();
        assert_eq!(
            inspect_model_path(&sf_dir).unwrap(),
            LocalModelSource::LocalDir(sf_dir.clone())
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn engine_status_reports_not_loaded_by_default() {
        let engine = EmbeddedGemma4Engine::new();
        let st = engine.status(DEFAULT_GEMMA4_MODEL_ID).await;
        assert!(!st.loaded_in_memory);
        assert_eq!(st.model_id, DEFAULT_GEMMA4_MODEL_ID);
    }
}
