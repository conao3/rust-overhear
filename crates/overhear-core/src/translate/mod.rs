//! Pluggable translation engine strategy and registry.
//!
//! Defaults to local Ollama inference; users can opt into DeepL or Google Cloud
//! Translation without callers knowing which backend is active.

use std::sync::{Arc, RwLock};

use async_trait::async_trait;

use crate::model::Translation;
use crate::sync::RwLockExt;

pub mod deepl;
pub mod google;
pub mod null;
pub mod ollama;

#[derive(Debug, Clone)]
pub struct TranslatorCapabilities {
    /// Whether subtitle text leaves the host; used in UI badges to distinguish local vs cloud engines.
    pub sends_data_externally: bool,
    pub supported_target_langs: Vec<String>,
    pub max_chars_per_request: usize,
}

#[derive(Debug, Clone)]
pub struct Availability {
    pub available: bool,
    /// Human-readable reason the engine is unavailable (missing API key, unreachable daemon, etc.).
    pub reason: Option<String>,
}

impl Availability {
    pub fn ok() -> Self {
        Self {
            available: true,
            reason: None,
        }
    }

    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            available: false,
            reason: Some(reason.into()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TranslateRequest {
    pub text: String,
    pub source_lang: Option<String>,
    pub target_lang: String,
}

#[derive(Debug, thiserror::Error)]
pub enum TranslateError {
    #[error("translation engine unavailable: {0}")]
    Unavailable(String),
    #[error("translation failed: {0}")]
    Failed(String),
}

#[async_trait]
pub trait Translator: Send + Sync {
    fn id(&self) -> &'static str;
    fn display_name(&self) -> &str;
    fn capabilities(&self) -> TranslatorCapabilities;
    /// Check whether credentials and endpoints are ready; drives UI option enablement.
    async fn availability(&self) -> Availability;
    async fn translate(&self, req: &TranslateRequest) -> Result<String, TranslateError>;
    /// Preload model weights or connection state so the first translation does not stall.
    async fn warm_up(&self) -> Result<(), TranslateError> {
        Ok(())
    }
}

/// Map an ISO language code to its English language name for LLM prompts.
///
/// Smaller local models occasionally misinterpret bare codes like `ja` and reply
/// in the wrong language unless given the full language name.
pub fn language_name(code: &str) -> &str {
    match code.to_ascii_lowercase().split(['-', '_']).next() {
        Some("ja") => "Japanese",
        Some("en") => "English",
        Some("zh") => "Chinese",
        Some("ko") => "Korean",
        Some("es") => "Spanish",
        Some("fr") => "French",
        Some("de") => "German",
        Some("it") => "Italian",
        Some("pt") => "Portuguese",
        Some("ru") => "Russian",
        _ => code,
    }
}

/// Holds registered translation engines and tracks the active default engine.
pub struct TranslatorRegistry {
    engines: Vec<Arc<dyn Translator>>,
    /// Retained with its concrete type so the active Ollama model tag can be updated at runtime.
    ollama: Arc<ollama::OllamaTranslator>,
    /// Default engine ID, switchable at runtime from the UI.
    default_id: RwLock<String>,
}

impl TranslatorRegistry {
    /// Build the standard engine set with local `ollama` selected as default.
    pub fn with_defaults(keys: Arc<crate::secrets::ApiKeys>) -> anyhow::Result<Self> {
        let ollama = Arc::new(ollama::OllamaTranslator::from_env()?);
        let engines: Vec<Arc<dyn Translator>> = vec![
            ollama.clone(),
            Arc::new(deepl::DeeplTranslator::new(Arc::clone(&keys))),
            Arc::new(google::GoogleTranslator::new(keys)),
            Arc::new(null::NullTranslator),
        ];
        Ok(Self {
            engines,
            ollama,
            default_id: RwLock::new("ollama".to_string()),
        })
    }

    /// Switch the default translation engine; rejects unregistered engine IDs.
    pub fn set_default(&self, id: &str) -> anyhow::Result<()> {
        if self.get(id).is_none() {
            anyhow::bail!("translation engine {id} is not registered");
        }
        let mut default_id = self.default_id.write_recover();
        *default_id = id.to_string();
        Ok(())
    }

    pub fn default_id(&self) -> String {
        self.default_id.read_recover().clone()
    }

    pub fn list(&self) -> &[Arc<dyn Translator>] {
        &self.engines
    }

    /// Warm up the active default translation engine.
    pub async fn warm_up_default(&self) {
        let Some(engine) = self.get(&self.default_id()) else {
            return;
        };
        let started = std::time::Instant::now();
        match engine.warm_up().await {
            Ok(()) => tracing::info!(
                engine = engine.id(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "translation engine is ready"
            ),
            Err(err) => {
                tracing::warn!(engine = engine.id(), %err, "failed to prepare the translation engine")
            }
        }
    }

    pub fn ollama(&self) -> &ollama::OllamaTranslator {
        &self.ollama
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn Translator>> {
        self.engines.iter().find(|e| e.id() == id).cloned()
    }

    /// Translate with `preferred`, falling back to the default engine on failure
    /// and recording the original engine ID in `Translation::fallback_from`.
    ///
    /// Returns a human-readable error string on failure without stalling subtitle delivery.
    pub async fn translate(
        &self,
        engine_id: Option<&str>,
        req: &TranslateRequest,
    ) -> Result<Translation, String> {
        let default_id = self.default_id();
        let wanted = engine_id.unwrap_or(&default_id);
        let first_error = match self.get(wanted) {
            Some(engine) => match engine.translate(req).await {
                Ok(text) => {
                    return Ok(Translation {
                        engine_id: engine.id().to_string(),
                        text,
                        target_lang: req.target_lang.clone(),
                        fallback_from: None,
                    });
                }
                Err(err) => {
                    tracing::warn!(engine = wanted, %err, "translation failed; falling back");
                    format!("{wanted}: {err}")
                }
            },
            None => format!("translation engine {wanted} is not registered"),
        };

        if wanted == default_id {
            return Err(first_error);
        }
        let fallback = self
            .get(&default_id)
            .ok_or_else(|| format!("{first_error} / default engine {default_id} is missing"))?;
        match fallback.translate(req).await {
            Ok(text) => Ok(Translation {
                engine_id: fallback.id().to_string(),
                text,
                target_lang: req.target_lang.clone(),
                fallback_from: Some(wanted.to_string()),
            }),
            Err(err) => {
                tracing::warn!(%err, "the fallback translation also failed");
                Err(format!("{first_error} / {default_id}: {err}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_name_resolves_codes_and_regions() {
        assert_eq!(language_name("ja"), "Japanese");
        assert_eq!(language_name("en-US"), "English");
        assert_eq!(language_name("zh_TW"), "Chinese");
        assert_eq!(language_name("tlh"), "tlh");
    }

    #[test]
    fn default_engine_switches_only_to_registered_ids() {
        let keys = crate::secrets::ApiKeys::load(
            Box::new(crate::secrets::tests::MemoryBackend::default()),
            &[],
        )
        .unwrap();
        let registry = TranslatorRegistry::with_defaults(Arc::new(keys)).unwrap();
        assert_eq!(registry.default_id(), "ollama");
        registry.set_default("none").unwrap();
        assert_eq!(registry.default_id(), "none");
        assert!(registry.set_default("nope").is_err());
        assert_eq!(registry.default_id(), "none");
    }
}
