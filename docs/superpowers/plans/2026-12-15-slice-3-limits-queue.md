# Slice 3: Global Caps + Share Goals + Queue Ordering — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Global down/up speed caps, seed-to-ratio auto-pause, and manual queue ordering with persistence.

**Architecture:** Caps live in Settings and apply through `PeerSession` to librqbit's session `Limits`; upload accounting lives in the engine (`uploaded_total` per job, persisted in the resume envelope); order lives in a new `queue.json` via the store.

**Tech Stack:** Rust, librqbit 9.1 (`Limits::set_download_bps / set_upload_bps`, synchronous), Slint 1.

**Status:** Task 1 done (caps, suite 97 green). Task 2 done (share goal, suite 101 green). Task 3 done (queue order: move_up/down, resume keeps position, settings.queue_order persistence, Up/Down buttons, suite 105 green, app relaunched). Slice 4 untouched.

**Spec:** `docs/superpowers/specs/2026-12-15-pixeltorrent-growth-design.md` (slice 3 + builder answers 4–6).

## Global Constraints

- Same as slice 1 plan (pins, Windows, no git/commits, gates via `$env:USERPROFILE\.cargo\bin\cargo.exe`, engine UI-agnostic, no lock across network, TDD).

## Review Focus

- Cap 0 means unlimited; caps apply to in-flight torrents immediately, not just new adds — test in Task 1.
- Ratio uses `size_bytes`; zero-size jobs never auto-pause — test in Task 2.
- Disabling the goal never auto-resumes jobs it paused — test in Task 2.
- `resume()` keeps queue position (no more push-to-end) — test in Task 3.
- Restart preserves manual order; unknown ids append at end — test in Task 3.

---

### Task 1: Global speed caps

**Files:**
- Modify: `src-tauri/src/store.rs` (`Settings` gains `down_cap_kbps: u32`, `up_cap_kbps: u32`, default 0)
- Modify: `src-tauri/src/commands.rs` (`save_settings` validation `0..=1_000_000`)
- Modify: `src-tauri/src/peersession.rs` (`pub fn apply_caps(&self, down_kbps: u32, up_kbps: u32)` + call in `new`)
- Modify: `src-tauri/src/main.rs` (apply at startup + after settings save; Settings UI fields)
- Test: extend `src-tauri/tests/store_roundtrip.rs` (round-trip), new asserts in `slice3_limits.rs`.

**Interfaces:**
- Consumes: `Settings`.
- Produces: `PeerSession::apply_caps(&self, down_kbps: u32, up_kbps: u32)` — 0 → `None`, else `NonZeroU32`; synchronous.

- [ ] **Step 1: Write failing tests**

```rust
#[test]
fn caps_round_trip_and_validation() { /* 0 ok, 1_000_001 rejected with bad_settings */ }
```

- [ ] **Step 2: Run to verify they fail.** Expected: FAIL.
- [ ] **Step 3: Implement** fields, validation, `apply_caps` (convert, call both setters), wiring in main (startup + settings-save path).
- [ ] **Step 4: Run tests + gates.** Expected: green.

### Task 2: Share-goal auto-pause

**Files:**
- Modify: `src-tauri/src/engine.rs` (`Backend::session_uploaded`, `JobEntry.uploaded_total/last_up`, `tick` enforcement, `ResumeFile.uploaded_total`)
- Modify: `src-tauri/src/store.rs` (`Settings.share_ratio: f32`, default 0.0; validation `0.0..=100.0`)
- Modify: `src-tauri/src/peersession.rs` + test fakes
- Test: `src-tauri/tests/slice3_limits.rs` (new)

**Interfaces:**
- Consumes: `TorrentStats`, `Settings.share_ratio`.
- Produces: `fn session_uploaded(&self, handle: &Self::Handle) -> u64` (PeerSession: `stats().uploaded_bytes`; fakes: canned counter).

- [ ] **Step 1: Write failing tests**

```rust
#[test]
fn pauses_at_ratio_goal() { /* goal 2.0, size 1000, uploaded reaches 2000 -> Paused after tick */ }
#[test]
fn zero_size_never_auto_pauses() { /* size 0, goal set, uploaded huge -> still Active */ }
#[test]
fn disabling_goal_does_not_resume() { /* paused-by-goal, goal set 0, tick -> still Paused */ }
#[test]
fn uploaded_total_survives_save_load() { /* save_all -> load into fresh engine -> total preserved */ }
```

- [ ] **Step 2: Run to verify they fail.** Expected: FAIL.
- [ ] **Step 3: Implement.** `tick`: per handled job, `delta = up.saturating_sub(last_up.unwrap_or(up))`, `uploaded_total += delta`, `last_up = Some(up)`; if `share_ratio > 0 && size > 0 && uploaded_total as f32 / size as f32 >= goal && (Active|Done)` → `pause()` (which saves the resume, persisting the total). Goal read from a new `Engine::set_share_ratio` called from main on startup/settings-save (engine holds `share_ratio: f32`, default 0).
- [ ] **Step 4: Run tests + gates.** Expected: green.

### Task 3: Queue ordering + persistence

**Files:**
- Modify: `src-tauri/src/engine.rs` (`move_up`, `move_down`, `resume` keeps position, `load_resumes` honors saved order)
- Modify: `src-tauri/src/store.rs` (`save_queue(&[String])` / `load_queue() -> Vec<String>` → `queue.json`, atomic write, missing file → `vec![]`)
- Modify: `src-tauri/src/main.rs` (load queue at startup before `load_resumes`; save in `save_all` path; up/down buttons per row)
- Test: `src-tauri/tests/slice3_queue.rs` (new)

**Interfaces:**
- Consumes: `Engine.order`, `Store`.
- Produces: `pub fn move_up(&mut self, id: &str) -> Result<(), EngineError>` / `move_down` (swap with nearest Queued-or-any neighbor? No — swap with adjacent entry regardless of state; `UnknownId` for bad id; ends are no-ops returning Ok).

- [ ] **Step 1: Write failing tests**

```rust
#[test]
fn move_up_down_reorders_admission() { /* 3 queued, max_active 1, move last to top -> admitted first */ }
#[test]
fn resume_keeps_position() { /* pause mid-queue, resume -> same index, not end */ }
#[test]
fn order_survives_restart() { /* save_all, fresh engine + load_resumes -> same order; unknown id appends */ }
```

- [ ] **Step 2: Run to verify they fail.** Expected: FAIL.
- [ ] **Step 3: Implement.** `resume()` drops the retain+push (state → Queued in place). `load_resumes()`: read `store.load_queue()`, place known ids first in that order, append the rest. `save_all()` also writes `store.save_queue(&self.order)`. UI buttons call new commands `move_job_up`/`move_job_down` (map errors like other job commands).
- [ ] **Step 4: Run tests + gates** and launch once to try the buttons. Expected: green.
