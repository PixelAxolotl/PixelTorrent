# AGENTS.md

Repo guide for agents working on PixelTorrent. Remote `origin` is https://github.com/PixelAxolotl/PixelTorrent.git.

## What this is

Desktop torrent/magnet downloader in Rust + Slint. Watches RSS feeds, matches items by name filter, downloads with many parallel peer connections via `librqbit`. Windows, Linux and macOS (see README for experimental Unix builds and data paths).

## Layout

- `app/` — the entire Rust crate (`pixeltorrent`)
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
- `docs/PLANS.md` — plans and history; `docs/WIP-TODO.md` — open items
- `app/gen/` — generated Slint/Tauri schemas, do not hand-edit
- `tools/build-and-copy.ps1` — release build, stops a running copy, copies `PixelTorrent.exe`/`.pdb` to the repo root

## Build, run, test

Run from `app/`:

```powershell
cargo build
cargo run
cargo test
cargo fmt --check
cargo clippy --all-targets
```

Release build + root copy: `powershell -ExecutionPolicy Bypass -File .\tools\build-and-copy.ps1` (builds release to `PixelTorrent.exe` in repo root).

Build profiles (`app/Cargo.toml`): `release` is the everyday build, tuned for compile speed (opt-level s, no LTO, 16 codegen units, incremental, panic=abort, strip). `dist` adds fat LTO and 1 codegen unit for the smallest exe but compiles much slower; build it with `build-and-copy.ps1 -Dist` (output `app\target\dist\`) only when shipping. `dev` uses line-tables-only debug info and opt-level 1 for dependencies. The script runs `-j 1` by default (paging-file limit on small machines); pass `-Jobs N` for faster builds when RAM allows. Do not turn on LTO or raise opt-level in `release`, and don't rely on `catch_unwind` (panic=abort). Size reference from a Linux cross-build: old release 65 MB, new release 30 MB, dist 18 MB.

Cargo lives at `%USERPROFILE%\.cargo\bin\cargo.exe` and may not be on `PATH`; call it by full path if `cargo` is not found. Rust 1.100.1 is the current toolchain here. `app/target/` is build output and is gitignored.

### Working rules

- New features and fixes must support Linux as well as Windows. Keep OS-specific calls behind platform boundaries, include Linux tests for platform differences, and keep both CI jobs passing. Preserve macOS support in shared code.

- Make changes in the root checkout, not a new git worktree, unless the user says "worktree".
- Test with debug builds (`cargo build`, `cargo test`); they compile much faster. Use a release build only for a final check or when shipping. Debug builds are slow at piece hashing, so don't judge download speed from one.
- To see the UI, run `PixelTorrent.exe --screenshots` (it forwards to the running copy). It saves a PNG of every tab, settings section, feed view and the RSS Downloader to `%APPDATA%\pixeltorrent\screenshots\<time>\` (the folder is named in `screenshots\latest.txt`). The screen list is read from `ui/main.slint`, so new tabs are included automatically; `tests/screenshot_plan.rs` fails if a new tab-like property needs wiring into `src/screenshot.rs`.
- Never close the running `PixelTorrent.exe` without telling the user; debug builds go to `app/target` and leave it alone.

### Agent efficiency

- `.codegraph/` is already indexed here. Ask `codegraph explore "<symbol or question>"` (MCP: `codegraph_codegraph_explore`) before grep or file reads, and treat its returned source as already read — don't re-open those files or line ranges. Never run `codegraph init` in this repo.
- Shell calls are rewritten by RTK only when POSIX-style: use `rg -n "pattern" path`, `cat <file>`, `ls`, `git status --short`, `git diff --stat`, `git diff <file>`, and `cargo test` directly. PowerShell cmdlets/pipelines (`Get-Content`, `Select-String`, `Select-Object`, `foreach`) and `sed`/`head`/`tail` (not on PATH in PowerShell) pass through untrimmed, so avoid them. For large files use `rtk read --level aggressive --max-lines 80 <file>` or `rtk read --head-lines 40 <file>`. `cargo` is on PATH here — call `cargo test` directly, and set the shell tool `workdir` to `app/` instead of prefixing `cd`.

## Standards

- Keep logic in the lib modules and `main.rs` as glue. New behavior gets a command in `commands.rs` (or the owning module), not in a UI callback.
- Errors: typed enums per module (`StoreError`, `EngineError`), converted to `CmdError { code, message }` at the command layer; Display impls carry context. No `unwrap()` on user input or I/O in request paths. `fatal()`/`expect()` only for unrecoverable startup failures.
- Lock order is `engine` then `store`; no lock is held across a network fetch (see the comment at the top of `src/main.rs`). Keep it that way.
- Threads: the worker thread owns HTTP; UI updates go through `slint::invoke_from_event_loop`.
- Tests: integration tests in `app/tests/`, one file per area, no network in tests. Run `cargo test` before committing.
- Dependencies: Rust edition 2021; `slint` for UI, `librqbit` for torrents. Do not add a crate for something the std or an existing dependency covers.
- Persistence is plain JSON files under `%APPDATA%\pixeltorrent`; keep `Store::open` paths and the `StoreError::Corrupt` handling intact.
- Docs: product changes update `docs/designs/pixeltorrent.md`; open work goes in `docs/WIP-TODO.md`; when it ships, summarise it in `docs/PLANS.md` instead of keeping a long plan file.
- Git: push to `origin` only when the user asks. `third-party/rqbit` is a submodule of the fork https://github.com/PixelAxolotl/rqbit; when the gitlink moves to a new fork commit, push that commit to the fork first (on a named branch), then push PixelTorrent, so a fresh clone can fetch it. Commit messages: Conventional Commits (`feat(scope): summary`), authored as Pixel, no AI attribution trailers.

## Git ignored

`app/target/`, `node_modules/`, `dist/`, `.superpowers/`
