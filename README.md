<p align="center"><img src="docs/assets/banner.png" alt="overhear: Turn Linux system audio into live clickable subtitles for language learning" width="880"></p>
<p align="center"><strong>Turn Linux system audio into live, clickable subtitles for language learning, local by default</strong></p>
<p align="center"><a href="https://github.com/conao3/rust-overhear/actions/workflows/ci.yml"><img src="https://github.com/conao3/rust-overhear/actions/workflows/ci.yml/badge.svg?branch=master" alt="CI"></a> <a href="LICENSE"><img src="https://img.shields.io/github/license/conao3/rust-overhear" alt="License: GPL-3.0-only"></a> <a href="https://github.com/conao3/rust-overhear/stargazers"><img src="https://img.shields.io/github/stars/conao3/rust-overhear?style=flat" alt="GitHub stars"></a></p>
<p align="center"><a href="#quick-start">Quick start</a> | <a href="#screenshots">Screenshots</a> | <a href="#capabilities">Capabilities</a> | <a href="#license">License</a></p>
<h1>overhear</h1>

Studying a language from Linux desktop audio, videos, or livestreams usually means pausing playback to look up words by hand or sending audio streams to third-party cloud services. `overhear` captures Linux system audio locally and renders live, clickable dual subtitles in a Tauri 2 desktop app backed by a Rust workspace. Look up words immediately, replay spoken segments, build a vocabulary list, and export flashcards to Anki with no cloud upload required.

## Quick start

`overhear` is distributed as a Nix flake packaging the Tauri 2 desktop application and CLI tools:

```bash
nix run github:conao3/rust-overhear
```

## Screenshots

### Live caption bar

<p align="center"><img src="images/caption-bar.png" alt="overhear live clickable dual subtitle caption bar" width="820"></p>

### Instant dictionary lookup

<p align="center"><img src="images/dictionary.png" alt="overhear instant dictionary lookup popup" width="820"></p>

### Vocabulary studio

<p align="center"><img src="images/vocab.png" alt="overhear vocabulary studio and Anki export" width="820"></p>

## Capabilities

| Capability                        | Details                                                                                                  |
| --------------------------------- | -------------------------------------------------------------------------------------------------------- |
| Local system audio capture        | Listens directly to Linux system audio with local processing by default and zero required cloud uploads. |
| Clickable dual subtitles          | Displays live source and translated captions where every word can be clicked during playback.            |
| Instant dictionary lookup         | Opens definitions in context directly from the caption bar without leaving the video or stream.          |
| Audio replay                      | Replays recent spoken lines so you can re-check pronunciation and phrasing.                              |
| Vocabulary studio and Anki export | Saves encountered words with context and exports ready-to-study decks to Anki.                           |

### Workspace layout

- `overhear-core`: core audio, transcription, and domain logic.
- `overhear-server`: local backend service coordinating live captioning and vocabulary state.
- `overhear-cli`: command-line interface for running and controlling `overhear`.
- `src-tauri`: Tauri 2 desktop shell for the floating caption bar, dictionary popup, and vocabulary studio.

## License

Licensed under **GPL-3.0-only**. See [LICENSE](LICENSE) for full terms and [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt) for third-party component notices.
