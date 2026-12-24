//! Cloud translation strategy backed by Google Cloud Translation API v2
//! for language pairs not covered by DeepL.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

use crate::secrets::ApiKeys;

use super::{Availability, TranslateError, TranslateRequest, Translator, TranslatorCapabilities};

const ENDPOINT: &str = "https://translation.googleapis.com/language/translate/v2";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

pub struct GoogleTranslator {
    keys: Arc<ApiKeys>,
    client: reqwest::Client,
    endpoint: String,
}

#[derive(Deserialize)]
struct GoogleResponse {
    data: GoogleData,
}

#[derive(Deserialize)]
struct GoogleData {
    translations: Vec<GoogleTranslation>,
}

#[derive(Deserialize)]
struct GoogleTranslation {
    #[serde(rename = "translatedText")]
    translated_text: String,
}

impl GoogleTranslator {
    pub fn new(keys: Arc<ApiKeys>) -> Self {
        Self::with_endpoint(keys, ENDPOINT)
    }

    pub fn with_endpoint(keys: Arc<ApiKeys>, endpoint: impl Into<String>) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            keys,
            client,
            endpoint: endpoint.into(),
        }
    }
}

#[async_trait]
impl Translator for GoogleTranslator {
    fn id(&self) -> &'static str {
        "google"
    }

    fn display_name(&self) -> &str {
        "Google Translate"
    }

    fn capabilities(&self) -> TranslatorCapabilities {
        TranslatorCapabilities {
            sends_data_externally: true,
            supported_target_langs: vec!["ja".into(), "en".into(), "ko".into(), "zh".into()],
            max_chars_per_request: 5000,
        }
    }

    async fn availability(&self) -> Availability {
        match self.keys.get(self.id()) {
            Some(_) => Availability::ok(),
            None => Availability::unavailable("API key is not set (add it in the Settings tab)"),
        }
    }

    async fn translate(&self, req: &TranslateRequest) -> Result<String, TranslateError> {
        let key = self
            .keys
            .get(self.id())
            .ok_or_else(|| TranslateError::Unavailable("API key is not set".into()))?;

        let mut body = serde_json::json!({
            "q": req.text,
            "target": req.target_lang,
            "format": "text",
        });
        if let Some(src) = &req.source_lang {
            body["source"] = serde_json::Value::String(src.clone());
        }

        let resp = self
            .client
            .post(&self.endpoint)
            .header("X-Goog-Api-Key", key)
            .json(&body)
            .send()
            .await
            .map_err(|e| TranslateError::Unavailable(e.without_url().to_string()))?;

        if !resp.status().is_success() {
            return Err(TranslateError::Failed(format!("HTTP {}", resp.status())));
        }
        let parsed: GoogleResponse = resp
            .json()
            .await
            .map_err(|e| TranslateError::Failed(e.without_url().to_string()))?;
        parsed
            .data
            .translations
            .into_iter()
            .next()
            .map(|t| t.translated_text)
            .ok_or_else(|| TranslateError::Failed("the translation was empty".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::tests::MemoryBackend;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn sends_api_key_in_header_not_query() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = r#"{"data":{"translations":[{"translatedText":"こんにちは"}]}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
            req
        });

        let keys = ApiKeys::load(Box::new(MemoryBackend::default()), &[]).unwrap();
        keys.set("google", Some("super-secret-key")).unwrap();
        let translator = GoogleTranslator::with_endpoint(
            Arc::new(keys),
            format!("http://{addr}/language/translate/v2"),
        );
        let out = translator
            .translate(&TranslateRequest {
                text: "Hello".into(),
                source_lang: Some("en".into()),
                target_lang: "ja".into(),
            })
            .await
            .unwrap();
        assert_eq!(out, "こんにちは");

        let req = server.await.unwrap();
        let lower = req.to_ascii_lowercase();
        let first_line = req.lines().next().unwrap_or("");
        assert!(!first_line.contains("super-secret-key"));
        assert!(!first_line.contains("key="));
        assert!(lower.contains("x-goog-api-key: super-secret-key"));
    }

    #[tokio::test]
    async fn unavailable_error_omits_url_and_key() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let keys = ApiKeys::load(Box::new(MemoryBackend::default()), &[]).unwrap();
        keys.set("google", Some("super-secret-key")).unwrap();
        let translator = GoogleTranslator::with_endpoint(
            Arc::new(keys),
            format!("http://{addr}/translate?key=super-secret-key"),
        );
        let err = translator
            .translate(&TranslateRequest {
                text: "Hello".into(),
                source_lang: None,
                target_lang: "ja".into(),
            })
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("super-secret-key"));
        assert!(!msg.contains(&format!("http://{addr}")));
    }
}
