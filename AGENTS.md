# AGENTS.md

Guidelines for coding agents working in `conao3/rust-overhear`.

## Layout

- `crates/overhear-core`: Audio capture, silence gate, `ClockMap`, ring buffer, ASR adapters (`april`, `mock`, `whisper`), dictionaries (`wordnet`, `ejdict`, `ruby`), translation strategies (`ollama`, `deepl`, `google`), SQLite vocabulary store, settings, and AnkiConnect export.
- `crates/overhear-server`: Localhost HTTP/WebSocket GraphQL server (`127.0.0.1`) with bearer token authentication and `/audio/{id}.wav` serving.
- `crates/overhear-cli`: Shared CLI grammar, argument parsers, and output formatters.
- `src-tauri`: Tauri desktop shell, `Supervisor` lifecycle manager, global shortcuts, tray icon, single-instance lock, and XDG autostart.
- `src`: React + TypeScript + Apollo Client frontend (`caption` overlay and `main` studio windows).
- `scripts`: Pure Node unit tests (`test-*.mjs`), subtitle recorder, mock AnkiConnect server, and build cache benchmark.
- `nix/package.nix`, `flake.nix`: Nix flake, crane Rust build, pnpm frontend build, and devShell.

## Verification Commands

Use low parallelism on shared hosts:

- Full CI check: `make ci`
- Tests only: `CARGO_BUILD_JOBS=2 cargo test --workspace -- --test-threads=2`, `pnpm exec tsc --noEmit`, `pnpm test`
- Formatting: `nix fmt`
- Nix build: `nix build .#default --option cores 4 --max-jobs 1`
- Require bundled dictionaries during tests: `OVERHEAR_REQUIRE_BUNDLED_DICTS=1`

## Architecture and Security Conventions

- `overhear-server` reserves `stdout` strictly for the leading startup connection JSON (`Announce`). All logs go to `stderr`.
- Child processes (`whisper-server`, `overhear-server`) are wrapped with `die_with_parent` (`PR_SET_PDEATHSIG` on Linux) to prevent orphans.
- Never leak API keys or URLs with credentials in logs or error messages (`reqwest::Error::without_url()`).
- Keep authentication tokens compared in constant time and passed via `Authorization: Bearer <token>` or WebSocket `connectionParams`.
- Bound external HTTP requests with explicit `connect_timeout` and `timeout`.
- Data directories use Unix mode `0700`; `settings.json`, `db.sqlite`, `overhear.lock`, and `overhear.sock` use `0600`.

## Writing Style

- Write code, comments, commit messages, README, and `AGENTS.md` in natural English.
- Avoid middle dots (`U+30FB`, `U+00B7`) and em dashes (`U+2014`) in code, comments, and documentation.
