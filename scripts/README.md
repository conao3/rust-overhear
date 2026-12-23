# Verification Scripts

Run these scripts inside `nix develop`. Save any generated logs or connection files to a temporary directory outside the repository.

## Recording and Summarizing Subtitles

Save the startup JSON (`WebsocketUrl` and `Token`) emitted by `overhear-server server start-server` to a private file, then record and summarize updates:

```sh
node scripts/record-segments.mjs --connection /tmp/overhear-conn.json --output /tmp/segments.jsonl --seconds 30
python3 scripts/summarize-segments.py /tmp/segments.jsonl
```

The recorder captures arrival time (ms since start), segment id, status, ASR engine, source text, audio span, tokens, and translations. It exits non-zero on auth errors, connection errors, or zero received events.

## Mock AnkiConnect Server

```sh
python3 scripts/mock-anki.py --port 8799 --output /tmp/anki-requests.jsonl
```

Prints the listening URL on startup. Use `--port 0` to bind an ephemeral port. Point the server at it with `OVERHEAR_ANKI_ENDPOINT`.

`createDeck` returns a deck id and `addNote` returns a unique note id per call; other actions return an error response. Requests are logged as JSONL. Stop with Ctrl-C.

## Build Cache Benchmark

Run `python3 scripts/benchmark-build.py` to verify Nix cache boundaries. Pass `--build` to measure incremental rebuild times and `--output-dir <path>` to choose where logs are stored.

## April ASR Stub Library

`sh scripts/build-april-stub.sh <output-dir>` compiles a minimal stub `libaprilasr.so` used by `make ci` to lint default-feature FFI code when the native April ASR runtime library is unavailable.
