//! Core runtime for `overhear`: system audio capture, speech recognition, dictionaries, and translation.
//!
//! Outer layers (GraphQL server and Tauri shell) act as thin projections over this crate.

pub mod anki;
pub mod asr;
pub mod audio;
pub mod child;
pub mod devices;
pub mod dict;
pub mod gate;
pub mod model;
pub mod pipeline;
pub mod ring;
pub mod secrets;
pub mod settings;
pub mod sync;
pub mod translate;
pub mod vocab;

pub use pipeline::{EngineChoice, Overhear, RuntimeConfig};

use std::path::PathBuf;

/// Persistent directory for vocabulary, saved audio clips, and `settings.json`.
///
/// Resolved in order: `OVERHEAR_DATA_DIR` -> `$XDG_DATA_HOME/overhear` -> `~/.local/share/overhear`.
pub fn data_dir() -> anyhow::Result<PathBuf> {
    std::env::var("OVERHEAR_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|_| std::env::var("XDG_DATA_HOME").map(|d| PathBuf::from(d).join("overhear")))
        .or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".local/share/overhear")))
        .map_err(|_| anyhow::anyhow!("could not determine the data directory"))
}
