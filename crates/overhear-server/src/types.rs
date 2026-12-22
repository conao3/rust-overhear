//! GraphQL schema types projecting `overhear-core` domain models.

use async_graphql::{ComplexObject, Context, Enum, ID, SimpleObject};
use overhear_core::devices as core_devices;
use overhear_core::dict as core_dict;
use overhear_core::model as core;
use overhear_core::pipeline as core_pipeline;
use overhear_core::vocab as core_vocab;

pub fn clamp_u64_to_i32(value: u64) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

pub fn clamp_usize_to_i32(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

pub fn clamp_u32_to_i32(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

pub fn clamp_i64_to_i32(value: i64) -> i32 {
    if value <= 0 {
        0
    } else {
        i32::try_from(value).unwrap_or(i32::MAX)
    }
}

#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(remote = "core::SegmentStatus")]
pub enum SegmentStatus {
    /// Interim ASR hypothesis; later updates replace the same id.
    Interim,
    /// Finalized ASR segment; text may still be refined once by Whisper if enabled.
    Final,
}

#[derive(SimpleObject, Clone)]
#[graphql(complex)]
pub struct Token {
    pub index: i32,
    pub surface: String,
    pub start_ms: i32,
    pub word_boundary: bool,
    pub sentence_end: bool,
}

#[derive(SimpleObject, Clone)]
pub struct WordRuby {
    /// Absent when a learning word has no Japanese translation.
    pub text: Option<String>,
    pub rank: i32,
}

#[ComplexObject]
impl Token {
    async fn ruby(&self, ctx: &Context<'_>) -> Option<WordRuby> {
        let overhear = ctx.data_unchecked::<std::sync::Arc<overhear_core::Overhear>>();
        let dictionaries = &overhear.dictionaries;
        dictionaries
            .ruby
            .lookup(dictionaries, &self.surface)
            .map(|ruby| WordRuby {
                text: ruby.text,
                rank: ruby.rank,
            })
    }
}

#[derive(SimpleObject)]
pub struct RubySettings {
    pub enabled: bool,
    pub known_words: i32,
    pub size: i32,
}

impl From<overhear_core::settings::RubySettings> for RubySettings {
    fn from(settings: overhear_core::settings::RubySettings) -> Self {
        Self {
            enabled: settings.enabled,
            known_words: settings.known_words,
            size: settings.size,
        }
    }
}

#[derive(SimpleObject, Clone)]
pub struct Translation {
    pub engine_id: ID,
    pub text: String,
    pub target_lang: String,
    /// 指定エンジンが失敗して代替した場合の元エンジン。
    pub fallback_from: Option<ID>,
}

#[derive(SimpleObject, Clone)]
pub struct Segment {
    pub id: ID,
    pub start_ms: i32,
    pub end_ms: i32,
    pub status: SegmentStatus,
    pub source_text: String,
    pub tokens: Vec<Token>,
    /// Translations keyed by engine id; retranslate replaces an existing engine entry or adds a new one.
    pub translations: Vec<Translation>,
    /// 直近の翻訳が失敗した理由。訳が付けば消える。
    pub translation_error: Option<String>,
    pub asr_engine: String,
    /// 音声の実体。GraphQL にバイナリは載せない。
    pub audio_url: String,
}

#[derive(SimpleObject, Clone)]
pub struct TranslationEngineInfo {
    pub id: ID,
    pub display_name: String,
    pub available: bool,
    pub unavailable_reason: Option<String>,
    pub sends_data_externally: bool,
    pub supported_target_langs: Vec<String>,
    pub is_default: bool,
}

#[derive(SimpleObject, Clone)]
pub struct CaptureState {
    pub running: bool,
    pub sample_rate: i32,
    pub ring_seconds: i32,
    pub captured_ms: i32,
    pub buffered_ms: i32,
    pub asr_engine: String,
    pub target_lang: String,
    /// 聞き直しの再生中は入力を無音として扱っている。
    pub muted: bool,
    /// two-pass ASR の後段が有効か。
    pub refiner: Option<String>,
    /// 拾っているノード。None なら既定シンク。
    pub capture_target: Option<String>,
    /// 翻訳を待っている segment の数。
    pub translation_backlog: i32,
}

impl From<core::Token> for Token {
    fn from(t: core::Token) -> Self {
        Self {
            index: clamp_usize_to_i32(t.index),
            surface: t.surface,
            start_ms: clamp_u64_to_i32(t.start_ms),
            word_boundary: t.word_boundary,
            sentence_end: t.sentence_end,
        }
    }
}

impl From<core::Translation> for Translation {
    fn from(t: core::Translation) -> Self {
        Self {
            engine_id: ID(t.engine_id),
            text: t.text,
            target_lang: t.target_lang,
            fallback_from: t.fallback_from.map(ID),
        }
    }
}

impl From<core::Segment> for Segment {
    fn from(s: core::Segment) -> Self {
        Self {
            audio_url: format!("/audio/{}.wav", s.id),
            id: ID(s.id.to_string()),
            start_ms: clamp_u64_to_i32(s.start_ms),
            end_ms: clamp_u64_to_i32(s.end_ms),
            status: s.status.into(),
            source_text: s.source_text,
            tokens: s.tokens.into_iter().map(Token::from).collect(),
            translations: s.translations.into_iter().map(Translation::from).collect(),
            translation_error: s.translation_error,
            asr_engine: s.asr_engine,
        }
    }
}

#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(remote = "core_dict::Pos")]
pub enum Pos {
    Noun,
    Verb,
    Adjective,
    Adverb,
}

#[derive(SimpleObject, Clone)]
pub struct DictSense {
    pub definition: String,
    /// 同じ synset に属する語。
    pub synonyms: Vec<String>,
    pub examples: Vec<String>,
}

#[derive(SimpleObject, Clone)]
pub struct DictEntry {
    /// 活用を解いた見出し語。
    pub lemma: String,
    /// 品詞。辞書によっては持たない (英和など)。
    pub pos: Option<Pos>,
    pub pos_label: Option<String>,
    pub ipa_us: Option<String>,
    pub senses: Vec<DictSense>,
    pub source: String,
}

#[derive(SimpleObject, Clone)]
pub struct VocabItem {
    pub id: ID,
    pub lemma: String,
    pub surface: String,
    /// 保存した時点の文。元の segment が消えても読める。
    pub sentence: String,
    pub translation: Option<String>,
    pub definition: Option<String>,
    /// 焼き付けた音声があるか。実体は Anki 書き出し時に使う。
    pub has_audio: bool,
    pub created_at: String,
    pub anki_note_id: Option<String>,
}

#[derive(SimpleObject, Clone)]
pub struct AnkiExportFailure {
    pub vocab_id: ID,
    pub reason: String,
}

#[derive(SimpleObject, Clone)]
pub struct AnkiExportResult {
    pub exported: Vec<ID>,
    pub failures: Vec<AnkiExportFailure>,
}

impl From<core_dict::DictSense> for DictSense {
    fn from(s: core_dict::DictSense) -> Self {
        Self {
            definition: s.definition,
            synonyms: s.synonyms,
            examples: s.examples,
        }
    }
}

impl From<core_dict::DictEntry> for DictEntry {
    fn from(e: core_dict::DictEntry) -> Self {
        Self {
            pos_label: e.pos.map(|p| p.label().to_string()),
            lemma: e.lemma,
            ipa_us: e.ipa_us,
            pos: e.pos.map(Pos::from),
            senses: e.senses.into_iter().map(DictSense::from).collect(),
            source: e.source,
        }
    }
}

impl From<core_vocab::VocabItem> for VocabItem {
    fn from(v: core_vocab::VocabItem) -> Self {
        Self {
            id: ID(v.id.to_string()),
            lemma: v.lemma,
            surface: v.surface,
            sentence: v.sentence,
            translation: v.translation,
            definition: v.definition,
            has_audio: v.audio_path.is_some(),
            created_at: v.created_at,
            anki_note_id: v.anki_note_id.map(|n| n.to_string()),
        }
    }
}

impl From<core_pipeline::AnkiExportResult> for AnkiExportResult {
    fn from(r: core_pipeline::AnkiExportResult) -> Self {
        Self {
            exported: r
                .exported
                .into_iter()
                .map(|id| ID(id.to_string()))
                .collect(),
            failures: r
                .failures
                .into_iter()
                .map(|f| AnkiExportFailure {
                    vocab_id: ID(f.vocab_id.to_string()),
                    reason: f.reason,
                })
                .collect(),
        }
    }
}

#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(remote = "core_devices::DeviceKind")]
pub enum DeviceKind {
    /// 再生側。monitor を掴めばシステム音声になる。
    Sink,
    /// 録音側。マイクなど。
    Source,
}

#[derive(SimpleObject, Clone)]
pub struct AudioDevice {
    pub id: ID,
    pub name: String,
    pub description: String,
    pub kind: DeviceKind,
    pub is_default: bool,
}

impl From<core_devices::AudioDevice> for AudioDevice {
    fn from(d: core_devices::AudioDevice) -> Self {
        Self {
            id: ID(d.id),
            name: d.name,
            description: d.description,
            kind: d.kind.into(),
            is_default: d.is_default,
        }
    }
}

/// スタジオの設定タブで変えられる値。
#[derive(SimpleObject)]
pub struct Preferences {
    pub refinement_enabled: bool,
    pub refinement_available: bool,
    pub refinement_ready: bool,
    pub refinement_error: Option<String>,
    pub target_lang: String,
    pub ollama_model: String,
    /// pull 済みの Ollama モデル。Ollama に繋がらなければ空。
    pub ollama_models: Vec<String>,
    pub api_keys: Vec<ApiKeyState>,
}

/// キーそのものは返さない。入っているかどうかだけ。
#[derive(SimpleObject)]
pub struct ApiKeyState {
    pub engine_id: ID,
    pub configured: bool,
}
