# AGENTS.md

Repo guide for agents working on PixelTorrent. Local git only: no remote is set and nothing is pushed to GitHub.

## What this is

Windows desktop torrent/magnet downloader in Rust + Slint. Watches RSS feeds, matches items by name filter, downloads with many parallel peer connections via `librqbit`. Windows only by design (see `docs/designs/pixeltorrent.md`).

## Layout

- `src-tauri/` — the entire Rust crate (`pixeltorrent`)
  - `src/lib.rs` — module list: `commands`, `engine`, `peersession`, `rss`, `store`, `trackers`
  - `src/engine.rs` — job state, caps, queue, resume, saving
  - `src/peersession.rs` — librqbit backend, file listing, sources
  - `src/store.rs` — on-disk settings/feeds (JSON under `%APPDATA%\pixeltorrent`)
  - `src/rss.rs` — feed fetch, filter matching, seen-key staging
  - `src/commands.rs` — user-facing operations, `CmdError { code, message }`
  - `src/main.rs` — Slint window wiring only; no business logic beyond glue
  - `ui/main.slint` — UI, compiled by `build.rs`
  - `tests/` — integration tests, one file per area
- `docs/designs/` — product design (`pixeltorrent.md`)
- `docs/superpowers/` — plans, one file per slice
- `src-tauri/gen/` — generated Slint/Tauri schemas, do not hand-edit

## Build, run, test

Run from `src-tauri/`:

```powershell
cargo build
cargo run
cargo test
cargo fmt --check
cargo clippy --all-targets
```

Cargo lives at `%USERPROFILE%\.cargo\bin\cargo.exe` and may not be on `PATH`; call it by full path if `cargo` is not found. Rust 1.100.1 is the current toolchain here. `src-tauri/target/` is build output and is gitignored.

## Standards

- Keep logic in the lib modules and `main.rs` as glue. New behavior gets a command in `commands.rs` (or the owning module), not in a UI callback.
- Errors: typed enums per module (`StoreError`, `EngineError`), converted to `CmdError { code, message }` at the command layer; Display impls carry context. No `unwrap()` on user input or I/O in request paths. `fatal()`/`expect()` only for unrecoverable startup failures.
- Lock order is `engine` then `store`; no lock is held across a network fetch (see the comment at the top of `src/main.rs`). Keep it that way.
- Threads: the worker thread owns HTTP; UI updates go through `slint::invoke_from_event_loop`.
- Tests: integration tests in `src-tauri/tests/`, one file per area, no network in tests. Run `cargo test` before committing.
- Dependencies: Rust edition 2021; `slint` for UI, `librqbit` for torrents. Do not add a crate for something the std or an existing dependency covers.
- Persistence is plain JSON files under `%APPDATA%\pixeltorrent`; keep `Store::open` paths and the `StoreError::Corrupt` handling intact.
- Docs: product changes update `docs/designs/pixeltorrent.md`; multi-step work gets a plan in `docs/superpowers/`.
- Git: local repo only. Do not add remotes or push. Commit messages: plain imperative summary, no AI attribution trailers.

## Git ignored

`src-tauri/target/`, `node_modules/`, `dist/`, `.superpowers/`
