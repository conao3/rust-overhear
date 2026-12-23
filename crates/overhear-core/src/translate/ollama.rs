//! Local translation via Ollama (default translation strategy).
//!
//! Keeps subtitle text completely local by default so system and meeting audio
//! never leaves the host unless the user explicitly chooses a cloud engine.

use std::time::Duration;

use anyhow::Context as _;
use async_trait::async_trait;
use serde::Deserialize;

use super::{
    Availability, TranslateError, TranslateRequest, Translator, TranslatorCapabilities,
    language_name,
};

const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:11434";
const DEFAULT_MODEL: &str = "qwen3:8b";
/// Keep loaded weights resident across natural pauses in long-running sessions.
const DEFAULT_KEEP_ALIVE: &str = "30m";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const TAGS_TIMEOUT: Duration = Duration::from_secs(5);
const GENERATE_TIMEOUT: Duration = Duration::from_secs(90);

fn model_matches(installed: &str, requested: &str) -> bool {
    installed == requested
        || (!requested.contains(':') && installed == format!("{requested}:latest"))
}

pub struct OllamaTranslator {
    endpoint: String,
    /// Active Ollama model tag, mutable at runtime from Settings.
    model: std::sync::RwLock<String>,
    keep_alive: String,
    /// Optional inference thread cap (`None` lets Ollama choose automatically).
    num_thread: Option<u32>,
    tags_timeout: Duration,
    generate_timeout: Duration,
    client: reqwest::Client,
}

#[derive(Deserialize)]
struct GenerateResponse {
    response: String,
}

#[derive(Deserialize)]
struct TagsResponse {
    models: Vec<TagModel>,
}

#[derive(Deserialize)]
struct TagModel {
    name: String,
}

impl OllamaTranslator {
    pub fn from_env() -> anyhow::Result<Self> {
        let num_thread =
            match std::env::var("OVERHEAR_OLLAMA_NUM_THREAD") {
                Ok(value) => Some(value.parse::<u32>().with_context(|| {
                    format!("OVERHEAR_OLLAMA_NUM_THREAD が数値でない: {value}")
                })?),
                Err(_) => None,
            };
        Ok(Self {
            endpoint: std::env::var("OVERHEAR_OLLAMA_ENDPOINT")
                .unwrap_or_else(|_| DEFAULT_ENDPOINT.to_string()),
            model: std::sync::RwLock::new(
                std::env::var("OVERHEAR_OLLAMA_MODEL")
                    .unwrap_or_else(|_| DEFAULT_MODEL.to_string()),
            ),
            keep_alive: std::env::var("OVERHEAR_OLLAMA_KEEP_ALIVE")
                .unwrap_or_else(|_| DEFAULT_KEEP_ALIVE.to_string()),
            num_thread,
            tags_timeout: TAGS_TIMEOUT,
            generate_timeout: GENERATE_TIMEOUT,
            client: reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        })
    }

    #[cfg(test)]
    fn with_endpoint_and_timeout(endpoint: String, timeout: Duration) -> Self {
        Self {
            endpoint,
            model: std::sync::RwLock::new(DEFAULT_MODEL.to_string()),
            keep_alive: DEFAULT_KEEP_ALIVE.to_string(),
            num_thread: None,
            tags_timeout: timeout,
            generate_timeout: timeout,
            client: reqwest::Client::builder()
                .connect_timeout(timeout)
                .build()
                .unwrap(),
        }
    }

    pub fn model(&self) -> String {
        self.model.read().map(|m| m.clone()).unwrap_or_default()
    }

    pub fn set_model(&self, model: &str) -> anyhow::Result<()> {
        let mut current = self
            .model
            .write()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        *current = model.to_string();
        Ok(())
    }

    /// Query installed Ollama model tags from `/api/tags`.
    pub async fn installed_models(&self) -> anyhow::Result<Vec<String>> {
        let tags: TagsResponse = self
            .client
            .get(format!("{}/api/tags", self.endpoint))
            .timeout(self.tags_timeout)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!(e.without_url().to_string()))
            .with_context(|| format!("{} に接続できない", self.endpoint))?
            .error_for_status()
            .map_err(|e| anyhow::anyhow!(e.without_url().to_string()))?
            .json()
            .await
            .map_err(|e| anyhow::anyhow!(e.without_url().to_string()))?;
        Ok(tags.models.into_iter().map(|m| m.name).collect())
    }

    /// Place source text first and instructions last so `qwen3` `think: false`
    /// templates appending ` /no_think` at the end do not bleed into the source text.
    fn prompt(text: &str, target_lang: &str) -> String {
        format!(
            "Text:\n{}\n\nTranslate the text above into {}. Output only the translation, \
             with no explanation, no quotes, and no preamble.",
            text,
            language_name(target_lang)
        )
    }

    async fn generate(&self, prompt: &str) -> Result<String, TranslateError> {
        let mut options = serde_json::json!({ "temperature": 0 });
        if let Some(n) = self.num_thread {
            options["num_thread"] = n.into();
        }
        let body = serde_json::json!({
            "model": self.model(),
            "prompt": prompt,
            "stream": false,
            "think": false,
            "keep_alive": self.keep_alive,
            "options": options,
        });
        let resp = self
            .client
            .post(format!("{}/api/generate", self.endpoint))
            .timeout(self.generate_timeout)
            .json(&body)
            .send()
            .await
            .map_err(|e| TranslateError::Unavailable(e.without_url().to_string()))?;

        if !resp.status().is_success() {
            return Err(TranslateError::Failed(format!("HTTP {}", resp.status())));
        }
        let parsed: GenerateResponse = resp
            .json()
            .await
            .map_err(|e| TranslateError::Failed(e.without_url().to_string()))?;
        Ok(parsed.response.trim().to_string())
    }
}

#[async_trait]
impl Translator for OllamaTranslator {
    fn id(&self) -> &'static str {
        "ollama"
    }

    fn display_name(&self) -> &str {
        "Ollama (ローカル)"
    }

    fn capabilities(&self) -> TranslatorCapabilities {
        TranslatorCapabilities {
            sends_data_externally: false,
            supported_target_langs: vec!["ja".into(), "en".into()],
            max_chars_per_request: 4000,
        }
    }

    async fn availability(&self) -> Availability {
        let model = self.model();
        match self.installed_models().await {
            Ok(models) if models.iter().any(|m| model_matches(m, &model)) => Availability::ok(),
            Ok(_) => Availability::unavailable(format!("モデル {model} が pull されていない")),
            Err(err) => Availability::unavailable(err.to_string()),
        }
    }

    async fn translate(&self, req: &TranslateRequest) -> Result<String, TranslateError> {
        self.generate(&Self::prompt(&req.text, &req.target_lang))
            .await
    }

    /// Preload model weights into memory so the first user-visible translation avoids cold-load latency.
    async fn warm_up(&self) -> Result<(), TranslateError> {
        self.generate(&Self::prompt("Hello.", "ja"))
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_names_the_language() {
        let prompt = OllamaTranslator::prompt("Hi.", "ja");
        assert!(prompt.starts_with("Text:\nHi.\n\n"));
        assert!(prompt.contains("into Japanese."));
    }

    #[test]
    fn model_matches_handles_tags_strictly() {
        assert!(model_matches("qwen3:latest", "qwen3"));
        assert!(model_matches("qwen3:latest", "qwen3:latest"));
        assert!(model_matches("llama3:8b", "llama3:8b"));
        assert!(!model_matches("llama3:8b-q4", "llama3:8b"));
        assert!(!model_matches("qwen3:8b", "qwen3"));
        assert!(!model_matches("qwen30:8b", "qwen3"));
    }

    #[tokio::test]
    async fn ollama_translator_times_out_on_stalled_server() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = tokio::spawn(async move {
            loop {
                let Ok((_stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });

        let translator = OllamaTranslator::with_endpoint_and_timeout(
            format!("http://{addr}"),
            Duration::from_millis(120),
        );
        let started = std::time::Instant::now();
        assert!(translator.installed_models().await.is_err());
        let err = translator
            .translate(&TranslateRequest {
                text: "Hello".into(),
                source_lang: Some("en".into()),
                target_lang: "ja".into(),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, TranslateError::Unavailable(_)));
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
