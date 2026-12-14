# Slice 2: Details on Selection + Peer List + List Search — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Selecting a torrent shows General / Peers / Files; the torrent list is filterable by name.

**Architecture:** Plain-data `JobDetails` built by the engine from three new `Backend` queries; PeerSession implements them via `handle.live()`, `with_metadata`, `stats()`; Slint shows a details pane for the selected id only.

**Tech Stack:** Rust, librqbit 9.1 (`TorrentStateLive::per_peer_stats_snapshot`, `ManagedTorrent::with_metadata`, `session.update_only_files`), Slint 1.

**Spec:** `docs/superpowers/specs/2026-12-15-pixeltorrent-growth-design.md` (slice 2 + builder answer 9).

## Global Constraints

- Same as slice 1 plan (pins, Windows, no git/commits, gates via `$env:USERPROFILE\.cargo\bin\cargo.exe`, engine UI-agnostic, no lock across network, TDD).

## Review Focus

- Unresolved metadata (magnet with no peers yet): details show name + zeros, no error — test in Task 2.
- `file_progress` longer/shorter than file list (race at completion): clamp by index, never panic — test in Task 2.
- `only_files == None` means all included; excluding the last remaining file is rejected with `EngineError::Backend` — test in Task 1.
- Peer snapshot cost bounded: worker queries details for the selected id only — inspection in Task 3.
- Toggling a file on a Paused/Queued job (no live state): allowed, applies on next start via stored `only_files` — test in Task 1.

---

### Task 1: Backend peer + file queries

**Files:**
- Modify: `src-tauri/src/engine.rs` (new structs + 3 trait methods)
- Modify: `src-tauri/src/peersession.rs` (implement them)
- Modify: test fakes (record + canned data)
- Test: `src-tauri/tests/slice2_details.rs` (new)

**Interfaces:**
- Consumes: `Backend::Handle`, `EngineError`.
- Produces:
  - `pub struct PeerRow { pub addr: String, pub client: String, pub down_speed: u64, pub up_speed: u64 }`
  - `pub struct FileInfo { pub index: usize, pub name: String, pub size: u64, pub progress: f32, pub included: bool }`
  - `fn peer_rows(&self, handle: &Self::Handle) -> Vec<PeerRow>`
  - `fn file_list(&self, handle: &Self::Handle) -> Result<Vec<FileInfo>, EngineError>`
  - `fn set_file_enabled(&mut self, handle: &Self::Handle, index: usize, enabled: bool) -> Result<(), EngineError>`

- [ ] **Step 1: Write failing tests**

```rust
#[test]
fn peer_rows_empty_without_live_state() { /* fake with no live -> vec![] */ }
#[test]
fn file_progress_clamped_to_file_list() { /* progress vec longer than files -> no panic, len matches files */ }
#[test]
fn cannot_exclude_last_included_file() { /* expect Err */ }
#[test]
fn toggle_persists_for_paused_job() { /* set on job with no handle state -> Ok, reflected after "start" */ }
```

- [ ] **Step 2: Run to verify they fail.** Run: `cargo test --test slice2_details`. Expected: FAIL.
- [ ] **Step 3: Implement.** PeerSession: `peer_rows` via `handle.live().map(|l| l.per_peer_stats_snapshot(PeerStatsFilter::default()))`, rows from the snapshot map (addr → client or "unknown", speeds from counters). `file_list` via `with_metadata` (names/sizes in metadata order) zipped with `stats().file_progress` clamped by index, `included` from `only_files()` (`None` = all true). `set_file_enabled` computes the new included set and calls `session.update_only_files`; refusing to empty the set. Unknown id → `EngineError::UnknownId` at the engine layer, not here.
- [ ] **Step 4: Run tests + gates.** Expected: green.

### Task 2: Engine details aggregate + command

**Files:**
- Modify: `src-tauri/src/engine.rs` (`pub fn details(&self, id: &str) -> Result<JobDetails, EngineError>`)
- Modify: `src-tauri/src/commands.rs` (`pub fn details_job<B: Backend>(engine: &Engine<B>, id: &str) -> Result<JobDetails, CmdError>`)
- Test: extend `src-tauri/tests/slice2_details.rs`.

**Interfaces:**
- Consumes: `Job`, `PeerRow`, `FileInfo`.
- Produces: `pub struct JobDetails { pub job: Job, pub peers: Vec<PeerRow>, pub files: Vec<FileInfo>, pub save_dir: String, pub uploaded_total: u64 }` (`uploaded_total` 0 until slice 3 wires it; `save_dir` from `JobEntry.output_dir`).

- [ ] **Step 1: Write failing tests**

```rust
#[test]
fn details_unknown_id_errors() { /* Err(UnknownId) */ }
#[test]
fn details_unresolved_magnet_shows_name_only() { /* job with no handle -> empty peers/files, name intact */ }
```

- [ ] **Step 2: Run to verify they fail.** Expected: FAIL.
- [ ] **Step 3: Implement** `details()` (look up job + handle; peers/files empty when no handle) and `details_job` (`UnknownId` → `not_found`, else `backend_fail`/`store_fail` per existing mapping).
- [ ] **Step 4: Run tests + gates.** Expected: green.

### Task 3: UI — filter box, selection, details tabs

**Files:**
- Modify: `src-tauri/ui/main.slint` (filter `LineEdit`; row `TouchArea` → `selected-id`; details pane with nested `TabWidget`: General / Peers / Files with checkboxes)
- Modify: `src-tauri/src/main.rs` (worker filters jobs by substring, builds details struct for `selected-id`, new callbacks `select-job`, `toggle-file`)
- Test: commands-level filter is pure string match — unit test in main.rs? Keep UI-only parts to inspection; add one test that `details_job` output survives a jobs-model rebuild (no loss of selected id when list re-sorts).

- [ ] **Step 1: Write the failing test** (selected id survives refresh rebuild).
- [ ] **Step 2: Run to verify it fails.** Expected: FAIL.
- [ ] **Step 3: Implement.** Worker: filter jobs by case-insensitive substring before setting the model; query `details_job` for selected id only; clear selection if the id vanishes. File checkbox → `toggle-file(id, index, enabled)` → engine `set_file_enabled` via new command; errors to status line.
- [ ] **Step 4: Run tests + gates** and launch once to eyeball tabs. Expected: green.
