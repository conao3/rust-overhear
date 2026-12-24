//! No-op translation strategy (`none`).
//!
//! Models source-only subtitle viewing as a standard [`Translator`] implementation
//! rather than special-case branching across the pipeline.

use async_trait::async_trait;

use super::{Availability, TranslateError, TranslateRequest, Translator, TranslatorCapabilities};

pub struct NullTranslator;

#[async_trait]
impl Translator for NullTranslator {
    fn id(&self) -> &'static str {
        "none"
    }

    fn display_name(&self) -> &str {
        "No translation"
    }

    fn capabilities(&self) -> TranslatorCapabilities {
        TranslatorCapabilities {
            sends_data_externally: false,
            supported_target_langs: vec![],
            max_chars_per_request: usize::MAX,
        }
    }

    async fn availability(&self) -> Availability {
        Availability::ok()
    }

    async fn translate(&self, _req: &TranslateRequest) -> Result<String, TranslateError> {
        Ok(String::new())
    }
}
