//! Query / Mutation / Subscription。
//!
//! Subscription が本体で、interim → final の差し替えも同じ id の更新として
//! `segmentUpdates` に流れる。フロントは Apollo の正規化キャッシュで受ける。

use std::sync::Arc;

use async_graphql::{Context, ID, Object, Schema, Subscription};
use futures_util::{Stream, StreamExt};
use overhear_core::Overhear;
use tokio_stream::wrappers::{BroadcastStream, WatchStream};

use crate::types::{
    AnkiExportFailure, AnkiExportResult, ApiKeyState, AudioDevice, CaptureState, DictEntry,
    Preferences, RubySettings, Segment, TranslationEngineInfo, VocabItem, clamp_i64_to_i32,
    clamp_u32_to_i32, clamp_u64_to_i32, clamp_usize_to_i32,
};

pub type OverhearSchema = Schema<QueryRoot, MutationRoot, SubscriptionRoot>;

fn engine(ctx: &Context<'_>) -> Arc<Overhear> {
    ctx.data_unchecked::<Arc<Overhear>>().clone()
}

fn capture_state(overhear: &Overhear) -> CaptureState {
    let (captured_ms, buffered_ms) = overhear
        .ring
        .lock()
        .map(|r| {
            (
                clamp_u64_to_i32(r.total_ms()),
                clamp_u64_to_i32(r.buffered_ms()),
            )
        })
        .unwrap_or((0, 0));
    CaptureState {
        running: overhear.is_capturing(),
        sample_rate: clamp_u32_to_i32(overhear.config.sample_rate),
        ring_seconds: clamp_usize_to_i32(overhear.config.ring_seconds),
        captured_ms,
        buffered_ms,
        asr_engine: match overhear.config.engine {
            overhear_core::EngineChoice::April => "april".into(),
            overhear_core::EngineChoice::Mock => "mock".into(),
        },
        target_lang: overhear.target_lang(),
        muted: overhear.is_muted(),
        refiner: overhear
            .refinement_ready()
            .then(|| "whisper.cpp".to_string()),
        capture_target: overhear.capture_target(),
        translation_backlog: clamp_usize_to_i32(overhear.translation_backlog()),
    }
}

pub struct QueryRoot;

#[Object]
impl QueryRoot {
    async fn ruby_settings(&self, ctx: &Context<'_>) -> RubySettings {
        (*engine(ctx).ruby_updates.borrow()).into()
    }

    /// 直近の segment を古い順に返す。
    async fn segments(&self, ctx: &Context<'_>, limit: Option<i32>) -> Vec<Segment> {
        let overhear = engine(ctx);
        let limit = limit.unwrap_or(50).clamp(1, 500) as usize;
        overhear
            .recent(limit)
            .into_iter()
            .map(Segment::from)
            .collect()
    }

    async fn segment(&self, ctx: &Context<'_>, id: ID) -> Option<Segment> {
        let overhear = engine(ctx);
        let id = id.parse::<u64>().ok()?;
        overhear.segment(id).map(Segment::from)
    }

    async fn capture_state(&self, ctx: &Context<'_>) -> CaptureState {
        capture_state(&engine(ctx))
    }

    /// 音声の入出力ノード。どこの音を拾うかを選ばせる。
    async fn audio_devices(&self, ctx: &Context<'_>) -> Vec<AudioDevice> {
        engine(ctx)
            .audio_devices()
            .into_iter()
            .map(AudioDevice::from)
            .collect()
    }

    /// 単語を辞書で引く。活用は見出し語へ解かれる。
    async fn lookup(&self, ctx: &Context<'_>, word: String) -> Vec<DictEntry> {
        engine(ctx)
            .lookup(&word)
            .into_iter()
            .map(DictEntry::from)
            .collect()
    }

    /// Return saved vocabulary items in reverse chronological order.
    async fn vocab(
        &self,
        ctx: &Context<'_>,
        limit: Option<i32>,
        offset: Option<i32>,
    ) -> async_graphql::Result<Vec<VocabItem>> {
        let overhear = engine(ctx);
        let limit = limit.unwrap_or(100).clamp(1, 1000) as usize;
        let offset = offset.unwrap_or(0).max(0) as usize;
        let items = tokio::task::spawn_blocking(move || overhear.vocab.list(limit, offset))
            .await
            .map_err(|e| async_graphql::Error::new(e.to_string()))?
            .map_err(|e| async_graphql::Error::new(e.to_string()))?;
        Ok(items.into_iter().map(VocabItem::from).collect())
    }

    /// Return the total count of saved vocabulary items.
    async fn vocab_count(&self, ctx: &Context<'_>) -> async_graphql::Result<i32> {
        let overhear = engine(ctx);
        let count = tokio::task::spawn_blocking(move || overhear.vocab.count())
            .await
            .map_err(|e| async_graphql::Error::new(e.to_string()))?
            .map_err(|e| async_graphql::Error::new(e.to_string()))?;
        Ok(clamp_i64_to_i32(count))
    }

    /// 設定タブの値。
    async fn preferences(&self, ctx: &Context<'_>) -> Preferences {
        preferences(&engine(ctx)).await
    }

    /// 登録済み翻訳ストラテジーの一覧と利用可否。
    async fn translation_engines(&self, ctx: &Context<'_>) -> Vec<TranslationEngineInfo> {
        translation_engines(&engine(ctx)).await
    }
}

async fn translation_engines(overhear: &Overhear) -> Vec<TranslationEngineInfo> {
    let default_id = overhear.translators.default_id();
    let mut out = Vec::new();
    for engine in overhear.translators.list() {
        let caps = engine.capabilities();
        let availability = engine.availability().await;
        out.push(TranslationEngineInfo {
            id: ID(engine.id().to_string()),
            display_name: engine.display_name().to_string(),
            available: availability.available,
            unavailable_reason: availability.reason,
            sends_data_externally: caps.sends_data_externally,
            supported_target_langs: caps.supported_target_langs,
            is_default: engine.id() == default_id,
        });
    }
    out
}

/// 設定できる API キーのエンジン。
const API_KEY_ENGINES: &[&str] = &["deepl", "google"];

async fn preferences(overhear: &Overhear) -> Preferences {
    let ollama = overhear.translators.ollama();
    Preferences {
        refinement_enabled: overhear.refinement_enabled(),
        refinement_available: overhear.refinement_available(),
        refinement_ready: overhear.refinement_ready(),
        refinement_error: overhear.refinement_error(),
        target_lang: overhear.target_lang(),
        ollama_model: ollama.model(),
        ollama_models: ollama.installed_models().await.unwrap_or_default(),
        api_keys: API_KEY_ENGINES
            .iter()
            .map(|id| ApiKeyState {
                engine_id: ID(id.to_string()),
                configured: overhear.has_api_key(id),
            })
            .collect(),
    }
}

pub struct MutationRoot;

#[Object]
impl MutationRoot {
    async fn set_ruby_settings(
        &self,
        ctx: &Context<'_>,
        enabled: bool,
        known_words: i32,
        size: i32,
    ) -> async_graphql::Result<RubySettings> {
        let overhear = engine(ctx);
        let ruby = overhear_core::settings::RubySettings {
            enabled,
            known_words,
            size,
        };
        overhear
            .set_ruby_settings(ruby)
            .map_err(|e| async_graphql::Error::new(e.to_string()))?;
        Ok(ruby.into())
    }

    async fn set_refinement_enabled(
        &self,
        ctx: &Context<'_>,
        enabled: bool,
    ) -> async_graphql::Result<Preferences> {
        let overhear = engine(ctx);
        overhear
            .set_refinement_enabled(enabled)
            .await
            .map_err(|e| async_graphql::Error::new(e.to_string()))?;
        Ok(preferences(&overhear).await)
    }

    /// 拾う先を切り替える。deviceId を省くと既定シンクに戻る。
    async fn set_capture_device(
        &self,
        ctx: &Context<'_>,
        device_id: Option<ID>,
    ) -> async_graphql::Result<CaptureState> {
        let overhear = engine(ctx);
        overhear
            .set_capture_device(device_id.as_ref().map(|d| d.as_str()))
            .map_err(|e| async_graphql::Error::new(e.to_string()))?;
        Ok(capture_state(&overhear))
    }

    /// 自動翻訳に使うエンジンを切り替える。次の起動にも持ち越す。
    async fn set_default_translator(
        &self,
        ctx: &Context<'_>,
        engine_id: ID,
    ) -> async_graphql::Result<Vec<TranslationEngineInfo>> {
        let overhear = engine(ctx);
        overhear
            .set_default_translator(engine_id.as_str())
            .map_err(|e| async_graphql::Error::new(e.to_string()))?;
        Ok(translation_engines(&overhear).await)
    }

    /// 訳す先の言語を切り替える。次の起動にも持ち越す。
    async fn set_target_lang(
        &self,
        ctx: &Context<'_>,
        lang: String,
    ) -> async_graphql::Result<Preferences> {
        let overhear = engine(ctx);
        overhear
            .set_target_lang(&lang)
            .map_err(|e| async_graphql::Error::new(e.to_string()))?;
        Ok(preferences(&overhear).await)
    }

    /// Ollama のモデルを切り替える。次の起動にも持ち越す。
    async fn set_ollama_model(
        &self,
        ctx: &Context<'_>,
        model: String,
    ) -> async_graphql::Result<Preferences> {
        let overhear = engine(ctx);
        overhear
            .set_ollama_model(&model)
            .map_err(|e| async_graphql::Error::new(e.to_string()))?;
        Ok(preferences(&overhear).await)
    }

    /// API キーを Secret Service に保存する。key を省くと消す。
    async fn set_api_key(
        &self,
        ctx: &Context<'_>,
        engine_id: ID,
        key: Option<String>,
    ) -> async_graphql::Result<Preferences> {
        if !API_KEY_ENGINES.contains(&engine_id.as_str()) {
            return Err(async_graphql::Error::new(format!(
                "{} は API キーを使わない",
                engine_id.as_str()
            )));
        }
        let overhear = engine(ctx);
        let id = engine_id.to_string();
        // Secret Service は D-Bus の同期呼び出しなので、ランタイムを止めない。
        let result = tokio::task::spawn_blocking({
            let overhear = Arc::clone(&overhear);
            move || overhear.set_api_key(&id, key.as_deref())
        })
        .await
        .map_err(|e| async_graphql::Error::new(e.to_string()))?;
        result.map_err(|e| async_graphql::Error::new(e.to_string()))?;
        Ok(preferences(&overhear).await)
    }

    /// segment の 1 語を語彙ストアへ保存する。
    ///
    /// 保存時点の文/訳/語義/音声を焼き付けるので、後から segment が
    /// 消えても残る。
    async fn save_vocab(
        &self,
        ctx: &Context<'_>,
        segment_id: ID,
        token_index: i32,
        source_text: String,
        surface: String,
    ) -> async_graphql::Result<VocabItem> {
        let overhear = engine(ctx);
        let id = segment_id
            .parse::<u64>()
            .map_err(|_| async_graphql::Error::new("segmentId must be a valid integer"))?;
        let idx = usize::try_from(token_index)
            .map_err(|_| async_graphql::Error::new("tokenIndex must be non-negative"))?;
        let item = tokio::task::spawn_blocking(move || {
            overhear.save_vocab(id, idx, &source_text, &surface)
        })
        .await
        .map_err(|e| async_graphql::Error::new(e.to_string()))?
        .map_err(|e| async_graphql::Error::new(e.to_string()))?;
        Ok(VocabItem::from(item))
    }

    async fn remove_vocab(&self, ctx: &Context<'_>, id: ID) -> async_graphql::Result<bool> {
        let overhear = engine(ctx);
        let id = id
            .parse::<i64>()
            .map_err(|_| async_graphql::Error::new("id must be a valid integer"))?;
        tokio::task::spawn_blocking(move || overhear.vocab.remove(id))
            .await
            .map_err(|e| async_graphql::Error::new(e.to_string()))?
            .map_err(|e| async_graphql::Error::new(e.to_string()))
    }

    /// 語彙を Anki へ送る。1 件ずつ失敗理由を返す。
    async fn export_to_anki(
        &self,
        ctx: &Context<'_>,
        vocab_ids: Vec<ID>,
        deck: Option<String>,
    ) -> AnkiExportResult {
        let overhear = engine(ctx);
        let mut ids = Vec::new();
        let mut invalid_failures = Vec::new();
        for raw_id in &vocab_ids {
            match raw_id.parse::<i64>() {
                Ok(id) => ids.push(id),
                Err(_) => invalid_failures.push(AnkiExportFailure {
                    vocab_id: raw_id.clone(),
                    reason: "invalid vocab id".to_string(),
                }),
            }
        }
        let mut result: AnkiExportResult =
            overhear.export_to_anki(&ids, deck.as_deref()).await.into();
        result.failures.extend(invalid_failures);
        result
    }

    /// 指定時間だけ入力を無音として扱う。
    ///
    /// 聞き直しの再生音は既定シンクの monitor に戻ってくるため、
    /// フロントは再生の前後をこれで挟む。
    async fn mute_capture(&self, ctx: &Context<'_>, ms: i32) -> CaptureState {
        let overhear = engine(ctx);
        overhear.mute_for(ms.clamp(0, 60_000) as u64);
        capture_state(&overhear)
    }

    /// segment の翻訳を待ち行列に積む。訳は segmentUpdates で届く。
    async fn request_translation(
        &self,
        ctx: &Context<'_>,
        segment_id: ID,
    ) -> async_graphql::Result<bool> {
        let id = segment_id
            .parse::<u64>()
            .map_err(|_| async_graphql::Error::new("segmentId が数値でない"))?;
        engine(ctx).request_translation(id);
        Ok(true)
    }

    /// 任意のエンジンで翻訳を引き直す。結果は translations に追加される。
    async fn retranslate(
        &self,
        ctx: &Context<'_>,
        segment_id: ID,
        engine_id: Option<ID>,
    ) -> Option<Segment> {
        let overhear = engine(ctx);
        let id = segment_id.parse::<u64>().ok()?;
        overhear
            .translate_segment(id, engine_id.as_ref().map(|e| e.as_str()))
            .await
            .map(Segment::from)
    }
}

pub struct SubscriptionRoot;

#[Subscription]
impl SubscriptionRoot {
    async fn ruby_settings_updates(&self, ctx: &Context<'_>) -> impl Stream<Item = RubySettings> {
        WatchStream::new(engine(ctx).ruby_updates.subscribe()).map(RubySettings::from)
    }

    /// 新規 segment と差し替えの両方がここに流れる。
    async fn segment_updates(&self, ctx: &Context<'_>) -> impl Stream<Item = Segment> {
        let overhear = engine(ctx);
        BroadcastStream::new(overhear.updates.subscribe())
            .filter_map(|res| async move { res.ok().map(Segment::from) })
    }
}
