# overhear

Turn any system audio on Linux into live, clickable subtitles for language learning, completely local by default.

## Problem

Watching videos, podcasts, or calls in a second language usually forces a choice between pausing every sentence to look up words manually, or sending your audio to cloud transcription services. Built-in caption overlays rarely support instant dictionary lookup, audio replay, or Anki export.

## Solution

Run `overhear` with one command:

```sh
nix run github:conao3/rust-overhear
```

## Before / After

| Workflow        | Before                               | After                                                     |
| --------------- | ------------------------------------ | --------------------------------------------------------- |
| Live subtitles  | App-specific or missing captions     | Always-on-top overlay for any PipeWire system audio       |
| Word lookup     | Pause, copy, switch to a dictionary  | Click any word for WordNet, EJDict, and IPA               |
| Review and Anki | Manual screenshots and typing        | One-click save with sentence, gloss, and WAV audio clip   |
| Privacy         | Cloud ASR and translation by default | Local `april-asr`, `whisper.cpp`, and `Ollama` by default |

## Table of Contents

- [Problem](#problem)
- [Solution](#solution)
- [Before / After](#before--after)
- [Architecture](#architecture)
- [When Translation Runs](#when-translation-runs)
- [Development](#development)
- [Build Cache](#build-cache)
- [CLI and Authentication](#cli-and-authentication)
- [Data and Privacy](#data-and-privacy)
- [License](#license)

## Architecture

- **`crates/overhear-core`**: PipeWire capture (`pw-record`), silence gate with `ClockMap` offset tracking, ring buffer, two-pass ASR (`april-asr` and `whisper.cpp`), dictionaries (WordNet 3.0, EJDict, IPA, Japanese WordNet ruby), translation strategies (Ollama, DeepL, Google Translate), SQLite vocabulary store, and AnkiConnect export.
- **`crates/overhear-server`**: Localhost-only (`127.0.0.1`) HTTP/WebSocket GraphQL server (`graphql-ws`). Reserves `stdout` strictly for startup connection JSON (`Announce`) and logs to `stderr`.
- **`crates/overhear-cli`**: Shared CLI grammar, parsers, and output formatters.
- **`src-tauri`**: Tauri desktop shell managing the `caption` overlay, `main` studio window, global shortcuts (`Ctrl+Alt+O`, `Ctrl+Alt+S`), tray icon, XDG autostart, and `Supervisor` restarts.
- **`src`**: React, TypeScript, Tailwind CSS, and Apollo Client frontend.

## When Translation Runs

Translation runs when you request it manually or when speech pauses long enough to translate the latest finalized line. Switch between local Ollama (default) and optional DeepL or Google Translate in Settings. API keys are stored in the OS Secret Service keyring and sent only via request headers.

## Development

```sh
nix develop
make dev-server   # Run overhear-server on 127.0.0.1:4747 with --no-auth --graphiql
make dev-web      # Run the Vite dev server
make test         # Run cargo test, tsc --noEmit, and pnpm test
make lint         # Run the Biome linter
make deny         # Check dependency advisories and licenses with cargo-deny
make ci           # Run formatting, linters, tests, and type checks
make fmt          # Run nix fmt
```

See `scripts/README.md` for subtitle recording, mock AnkiConnect testing, and build cache benchmarks.

## Build Cache

The Nix build splits dependencies (`rust-deps`), frontend (`frontend`), and the application (`default`) using Crane and `lib.fileset`. Run `python3 scripts/benchmark-build.py` to inspect cache boundaries, or build with:

```sh
nix build .#default --option cores 4 --max-jobs 1
```

## CLI and Authentication

- `overhear [app start-app [--autostart|--no-autostart]]`: Launch the desktop app. Global options such as `--debug` and `--output` work with or without a subcommand.
- `overhear-server server start-server [OPTIONS]`: Launch the GraphQL backend (`--port`, `--auth`/`--no-auth`, `--graphiql`/`--no-graphiql`, `--mock`/`--no-mock`, `--whisper`/`--no-whisper`, `--whisper-threads`, `--silence-threshold`, `--ring-seconds` max `86400`, `--target-lang`, `--translator`).

All `/graphql` and `/audio/{id}.wav` requests require `Authorization: Bearer <token>` unless `--no-auth` is passed. WebSocket subscriptions authenticate via `connectionParams.token`.

Every route also rejects requests with `403` unless `Host` is `127.0.0.1:<port>` or `localhost:<port>` and `Origin` is absent, the Tauri app, the Vite dev server on port `1420`, or `http://127.0.0.1:<port>`. Open GraphiQL at `http://127.0.0.1:<port>/`. Clients that send no `Origin`, such as `curl`, are allowed, so `--no-auth` leaves the server open to every local process and logs a warning.

## Data and Privacy

- Audio capture, ASR, dictionaries, and Ollama translation stay local by default.
- Data directories use Unix mode `0700`; `settings.json`, `db.sqlite`, `overhear.lock`, and `overhear.sock` use `0600`.
- If `settings.json` is invalid at startup, it is renamed to `settings.json.broken-<unix-seconds>` and default settings are used.
- Saved vocabulary items and audio clips remain local until exported to AnkiConnect or deleted.

## License

Licensed under the [GPL-3.0-only](LICENSE). Third-party notices are in [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt).
