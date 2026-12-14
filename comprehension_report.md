# Stage 6 — Comprehension Test

*   Target: `docs/designs/pixeltorrent.md`
*   FeatureRange: 1..85, DetailedRange: 86..187
*   GoldfishContext: none (Stage 6 reads document alone)
*   Date: 2026-12-14

## What this proposes

PixelTorrent is a desktop torrent client. User adds `.torrent` files or magnet links directly, or defines RSS feeds with name filters that auto-start matching downloads. Downloads use many parallel peer connections via libtorrent core, with Tauri Rust backend plus web view, supporting pause/resume/remove and per-download status.

## How the existing system works, per this document

Per this document there is no existing PixelTorrent system, only current practice it replaces. People track shows/releases/datasets by checking sites by hand or with single-download tools. RSS feeds solve polling but existing clients fetch slowly with few connections or need manual magnet adds.

## Findings

### 1. Major — "many connections" not quantified

*   Affected scope: Goals line 25, Technical Plan line 64 and line 70, Open Question 1 line 44.
*   Gap: "many parallel peer connections" never quantified. Limits cite per-torrent cap and total cap plus queue cap with no numbers, defaults, or where set. Core goal cannot be tested without numbers. Q1 admits gap, still blocks implementation.

### 2. Major — `job` vs `download` undefined

*   Affected scope: Intake line 60, commands line 90, UI lines 147-148 — term `job`.
*   Gap: Doc mixes `download` and `job`, `job id`, `job shape`. Intake defines job shape as info-hash, name, save path, but commands use `job id`, `list_jobs`, `remove(id)`. No definition of job lifecycle, id source, or if job equals download. Reader cannot trace add to list to remove.

### 3. Major — RSS dedupe inconsistent

*   Affected scope: RSS match line 62 and line 122 vs State on disk line 68, store lines 124-127.
*   Gap: Dedupe path unclear. Line 62 says skip items already added, line 122 says skip ids already added and record last-seen item per feed, lines 68 and 127 say `rss.json` holds feeds, filters, last-seen. Unclear if dedupe is by seen-id set or single last-seen pointer, what `id` is (feed item GUID vs info-hash), and how restart handles history. RSS re-add behavior undefined.

### 4. Major — Disk schema missing

*   Affected scope: State on disk line 68, store lines 124-127, settings line 90 `save_settings(caps, paths)`, Open Question 3 line 46.
*   Gap: `settings.json` said to hold caps, save path, poll time but caps list undefined: per-torrent cap, total cap, active and queue cap, poll interval per feed or global. `rss.json` fields and resume file format and naming undefined. App-data folder path undefined. Q3 admits location open, schema gap remains.

### 5. Major — libtorrent crate not named

*   Affected scope: `src-tauri/Cargo.toml` lines 94-97, `build.rs` lines 104-107, engine lines 114-118.
*   Gap: libtorrent dependency unidentified. Doc says "libtorrent link crate" with no crate name, version, or link. Build script says find and link C++ lib on Windows with no method, path, or version. Reader cannot set up build. README line 177 promises install steps but target files give no crate to install.

### 6. Major — Queue rules missing

*   Affected scope: Queue behavior line 70, engine line 117.
*   Gap: "Queue caps active downloads; the rest wait" states no ordering, waiting UX, or auto-start rule. Unclear if queue is FIFO, if paused jobs count, if RSS adds bypass queue. Cannot build cap logic from this.

### 7. Nit — `Shell` label undefined

*   Affected scope: Detailed Plan line 88 — term `Shell: Tauri`.
*   Gap: `Shell` used as heading for Tauri plus libtorrent choice with no definition. Means app shell, UI shell, or OS shell unclear. One-word label carries architecture weight.

### 8. Nit — Command shapes vague

*   Affected scope: commands line 90 `remove(id, delete_data flag)`, `save_settings(caps, paths)`.
*   Gap: Command signatures vague. Flag type, default, and caps and paths object shape undefined. Input checks listed for add paths but not for settings or remove.

### 9. Nit — Tauri and Cargo terms assume knowledge

*   Affected scope: `tauri.conf.json` lines 99-103, `Cargo.toml` line 97 "as features".
*   Gap: Assumes Tauri and Cargo knowledge without link. "Allow save-path and app-data paths" implies Tauri allowlist but gives no capability name. "as features" implies Cargo features but gives no feature names. Fresh reader cannot follow setup steps.
