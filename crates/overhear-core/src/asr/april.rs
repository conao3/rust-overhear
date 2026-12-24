//! FFI bindings for `april-asr` (`april_api.h`).
//!
//! No official Rust bindings exist, so the public C API is declared directly.
//! In Nix builds, `libaprilasr.so` comes from the `livecaptions` package via
//! `APRIL_LIB_DIR`, and the model path comes from `APRIL_MODEL_PATH`.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::sync::Once;

use anyhow::{Context, Result, anyhow};
use tokio::sync::mpsc::UnboundedSender;

use super::{APRIL_TOKEN_LATENCY_MS, AsrEvent, AsrToken, Fed, Recognizer, tokens_to_text};

const APRIL_VERSION: c_int = 1;

const RESULT_RECOGNITION_PARTIAL: c_int = 1;
const RESULT_RECOGNITION_FINAL: c_int = 2;
const RESULT_ERROR_CANT_KEEP_UP: c_int = 3;
const RESULT_SILENCE: c_int = 4;

const LOG_LEVEL_ERROR: c_int = 3;

const TOKEN_FLAG_WORD_BOUNDARY: c_int = 0x0000_0001;
const TOKEN_FLAG_SENTENCE_END: c_int = 0x0000_0002;

/// Delegate processing to a background thread without time-stretching audio when behind.
///
/// `ASYNC_RT` (`0x1`) speeds up audio via sonic under CPU load, causing token timestamps
/// to advance only by the compressed duration and drift further behind real audio over time.
const CONFIG_FLAG_ASYNC_NO_RT: c_int = 0x0000_0002;

/// Re-exported latency constant for `april-asr` token timestamps.
pub const TOKEN_LATENCY_MS: u64 = APRIL_TOKEN_LATENCY_MS;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AprilSpeakerID {
    data: [u8; 16],
}

#[repr(C)]
struct AprilToken {
    token: *const c_char,
    logprob: f32,
    flags: c_int,
    time_ms: usize,
    reserved: *mut c_void,
}

type AprilResultHandler = extern "C" fn(*mut c_void, c_int, usize, *const AprilToken);

#[repr(C)]
struct AprilConfig {
    speaker: AprilSpeakerID,
    handler: Option<AprilResultHandler>,
    userdata: *mut c_void,
    flags: c_int,
}

unsafe extern "C" {
    static mut g_loglevel: c_int;
    fn aam_api_init(version: c_int);
    fn aam_create_model(model_path: *const c_char) -> *mut c_void;
    fn aam_get_sample_rate(model: *mut c_void) -> usize;
    fn aam_free(model: *mut c_void);
    fn aas_create_session(model: *mut c_void, config: AprilConfig) -> *mut c_void;
    fn aas_feed_pcm16(session: *mut c_void, pcm16: *mut i16, short_count: usize);
    fn aas_flush(session: *mut c_void);
    fn aas_free(session: *mut c_void);
}

static API_INIT: Once = Once::new();

struct Userdata {
    tx: UnboundedSender<AsrEvent>,
    /// Set synchronously inside `aas_feed_pcm16` when april drops the fed audio chunk.
    dropped: std::sync::atomic::AtomicBool,
}

/// Invoked from the `april-asr` background worker thread.
extern "C" fn on_result(
    userdata: *mut c_void,
    result: c_int,
    count: usize,
    tokens: *const AprilToken,
) {
    if userdata.is_null() {
        return;
    }
    // `AprilRecognizer` keeps `Userdata` alive longer than `session`.
    let ud = unsafe { &*(userdata as *const Userdata) };

    let event = match result {
        RESULT_SILENCE => AsrEvent::Silence,
        RESULT_ERROR_CANT_KEEP_UP => {
            ud.dropped.store(true, std::sync::atomic::Ordering::Relaxed);
            AsrEvent::CantKeepUp
        }
        RESULT_RECOGNITION_PARTIAL | RESULT_RECOGNITION_FINAL => {
            let parsed = unsafe { collect_tokens(count, tokens) };
            let text = tokens_to_text(&parsed);
            if result == RESULT_RECOGNITION_PARTIAL {
                AsrEvent::Partial {
                    text,
                    tokens: parsed,
                }
            } else {
                AsrEvent::Final {
                    text,
                    tokens: parsed,
                }
            }
        }
        _ => return,
    };

    // Do not block the ASR callback thread if the receiver has been dropped.
    let _ = ud.tx.send(event);
}

/// # Safety
/// `tokens` must point to `count` valid `AprilToken` elements, or may be null when `count == 0`.
/// Token string pointers are only valid for the duration of the callback and are copied here.
unsafe fn collect_tokens(count: usize, tokens: *const AprilToken) -> Vec<AsrToken> {
    if count == 0 || tokens.is_null() {
        return Vec::new();
    }
    // SAFETY: the caller guarantees `count` valid elements.
    let slice = unsafe { std::slice::from_raw_parts(tokens, count) };
    slice
        .iter()
        .map(|t| {
            let raw = if t.token.is_null() {
                String::new()
            } else {
                // SAFETY: april passes NUL-terminated strings that live through the callback.
                unsafe { CStr::from_ptr(t.token) }
                    .to_string_lossy()
                    .into_owned()
            };
            let surface = raw.trim().to_string();
            AsrToken {
                raw,
                surface,
                logprob: t.logprob,
                word_boundary: t.flags & TOKEN_FLAG_WORD_BOUNDARY != 0,
                sentence_end: t.flags & TOKEN_FLAG_SENTENCE_END != 0,
                // Raw ASR timestamp; TOKEN_LATENCY_MS is subtracted after ClockMap conversion.
                time_ms: t.time_ms as u64,
            }
        })
        .collect()
}

pub struct AprilRecognizer {
    model: *mut c_void,
    session: *mut c_void,
    /// Must outlive `session`; freed in `Drop` after `aas_free`.
    userdata: *mut Userdata,
    sample_rate: u32,
}

// Raw pointers are owned exclusively and driven from a single worker thread.
unsafe impl Send for AprilRecognizer {}

impl AprilRecognizer {
    /// Load the model specified by `APRIL_MODEL_PATH`.
    pub fn from_env(tx: UnboundedSender<AsrEvent>) -> Result<Self> {
        let path = std::env::var("APRIL_MODEL_PATH")
            .context("APRIL_MODEL_PATH is not set (run inside nix develop)")?;
        Self::new(path, tx)
    }

    pub fn new(model_path: impl AsRef<Path>, tx: UnboundedSender<AsrEvent>) -> Result<Self> {
        let path = model_path.as_ref();
        if !path.exists() {
            return Err(anyhow!("april model not found: {}", path.display()));
        }
        API_INIT.call_once(|| unsafe {
            aam_api_init(APRIL_VERSION);
            g_loglevel = LOG_LEVEL_ERROR;
        });

        let c_path = CString::new(path.to_string_lossy().as_bytes())
            .context("the model path contains a NUL byte")?;
        let model = unsafe { aam_create_model(c_path.as_ptr()) };
        if model.is_null() {
            return Err(anyhow!(
                "failed to load the april model: {}",
                path.display()
            ));
        }

        let sample_rate = unsafe { aam_get_sample_rate(model) } as u32;
        let userdata = Box::into_raw(Box::new(Userdata {
            tx,
            dropped: std::sync::atomic::AtomicBool::new(false),
        }));
        let config = AprilConfig {
            speaker: AprilSpeakerID::default(),
            handler: Some(on_result),
            userdata: userdata as *mut c_void,
            flags: CONFIG_FLAG_ASYNC_NO_RT,
        };
        let session = unsafe { aas_create_session(model, config) };
        if session.is_null() {
            unsafe {
                drop(Box::from_raw(userdata));
                aam_free(model);
            }
            return Err(anyhow!("failed to create an april session"));
        }

        tracing::info!(sample_rate, model = %path.display(), "initialized april-asr");
        Ok(Self {
            model,
            session,
            userdata,
            sample_rate,
        })
    }
}

impl Recognizer for AprilRecognizer {
    fn id(&self) -> &'static str {
        "april"
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn feed(&mut self, pcm: &[i16]) -> Result<Fed> {
        if pcm.is_empty() {
            return Ok(Fed::Accepted);
        }
        // `userdata` outlives `session`.
        let ud = unsafe { &*self.userdata };
        ud.dropped
            .store(false, std::sync::atomic::Ordering::Relaxed);
        unsafe {
            aas_feed_pcm16(self.session, pcm.as_ptr() as *mut i16, pcm.len());
        }
        // On internal buffer overflow, april synchronously emits CANT_KEEP_UP and drops the chunk.
        if ud.dropped.load(std::sync::atomic::Ordering::Relaxed) {
            Ok(Fed::Dropped)
        } else {
            Ok(Fed::Accepted)
        }
    }

    fn flush(&mut self) -> Result<()> {
        unsafe { aas_flush(self.session) };
        Ok(())
    }
}

impl Drop for AprilRecognizer {
    fn drop(&mut self) {
        unsafe {
            // Release in reverse dependency order: session -> model -> userdata.
            aas_free(self.session);
            aam_free(self.model);
            drop(Box::from_raw(self.userdata));
        }
    }
}
