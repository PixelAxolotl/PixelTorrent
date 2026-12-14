# Slice 1: Save Picker + Smart Default — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every manual add goes through a dialog with a save-folder picker; the folder defaults to override → last-used → global save path.

**Architecture:** Smart-default resolution lives in commands (`resolve_save_dir`); the engine stores the chosen dir per job in the resume envelope; PeerSession passes it to librqbit's `AddTorrentOptions.output_folder`.

**Tech Stack:** Rust, librqbit 9.1 (`AddTorrentOptions.output_folder`), Slint 1 dialog, rfd 0.15 folder picker.

**Spec:** `docs/superpowers/specs/2026-12-15-pixeltorrent-growth-design.md` (slice 1 + builder answers 1–3, 10).

## Global Constraints

- No new dependencies beyond pins: slint 1, tokio 1, serde 1, feed-rs 2, librqbit 9.1, rfd 0.15.
- Windows v1 only. Engine stays UI-agnostic; Slint types never cross into engine/commands/rss/store.
- No git repo: no commit steps. Every task ends with gates: `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check` (cargo at `$env:USERPROFILE\.cargo\bin\cargo.exe`).
- No lock held across network; worker 1s refresh pattern stays.
- TDD: failing test first for every behavior.

## Review Focus

- Nonexistent folder chosen in dialog: intake creates it (`create_dir_all`), matching `save_settings` behavior — test in Task 4.
- Dialog cancel adds nothing and changes nothing — test in Task 4.
- Duplicate add keeps the ORIGINAL job's dir, not the new pick — test in Task 2.
- Legacy resume without `output_dir` falls back to `settings.save_path` on remove+data — test in Task 2.
- `output_folder` combined with `sub_folder` errors in librqbit: we never set `sub_folder`, assert no `sub_folder` use — no test, code inspection in Task 3 review.

---

### Task 1: Smart-default resolution + settings field

**Files:**
- Modify: `src-tauri/src/store.rs` (`Settings` struct ~line 51, `Default` ~line 59)
- Modify: `src-tauri/src/commands.rs` (append)
- Test: `src-tauri/tests/slice1_dirs.rs` (new)

**Interfaces:**
- Consumes: `Settings { save_path, .. }`, `CmdError`.
- Produces: `Settings.last_used_dir: String` (serde default `""`); `pub fn resolve_save_dir(settings: &Settings, override_dir: Option<&str>) -> String`.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn resolve_prefers_override_then_last_used_then_global() {
    let s = Settings { save_path: "g".into(), last_used_dir: "l".into(), ..Default::default() };
    assert_eq!(resolve_save_dir(&s, Some("o")), "o");
    assert_eq!(resolve_save_dir(&s, None), "l");
    let s2 = Settings { save_path: "g".into(), ..Default::default() };
    assert_eq!(resolve_save_dir(&s2, None), "g");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --test slice1_dirs`
Expected: FAIL (no such function / field).

- [ ] **Step 3: Implement `Settings.last_used_dir` and `resolve_save_dir(settings: &Settings, override_dir: Option<&str>) -> String`**

First non-empty of override, `last_used_dir`, `save_path`. Empty override counts as absent.

- [ ] **Step 4: Run tests + gates**

Run: `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check`.
Expected: all green.

### Task 2: Per-job dir through engine + resume envelope

**Files:**
- Modify: `src-tauri/src/engine.rs` (`ResumeFile` ~line 116, `JobEntry` ~line 121, `Engine::add` ~line 245, `admit_one` ~line 169, `remove` ~line 319)
- Modify: `src-tauri/tests/fakes.rs` (whatever fake Backend the suite uses — implement the new trait method as no-op recorder)
- Test: `src-tauri/tests/slice1_dirs.rs` (extend)

**Interfaces:**
- Consumes: `resolve_save_dir` output (plain `String`, already resolved by caller).
- Produces: `Backend::set_output_dir(&mut self, infohash: &str, dir: String)` (default no-op? No — trait has no defaults in this codebase; every impl writes it, fakes record it); `Engine::add(infohash: String, name: String, output_dir: String)`; `ResumeFile { output_dir: Option<String> }` (serde default `None` = legacy).

- [ ] **Step 1: Write failing tests**

```rust
#[test]
fn add_stores_output_dir_and_remove_uses_it() { /* add with dir "d", remove(delete_data=true) deletes under "d", not save_path */ }
#[test]
fn duplicate_add_keeps_original_dir() { /* add id with "d1", add same id with "d2" -> Ok, stored dir still "d1" */ }
#[test]
fn legacy_resume_without_dir_falls_back_to_save_path() { /* resume file without output_dir field restores; remove+data targets save_path */ }
```

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test --test slice1_dirs`. Expected: FAIL (signatures don't exist).

- [ ] **Step 3: Implement**

`JobEntry` gains `output_dir: String`. `add()` stores it, calls `backend.set_output_dir(id, dir)` before `admit()`. `admit_one` applies `file.output_dir` via `set_output_dir` before add/restore. `save_job_resume` writes it. `remove(delete_data=true)` targets `job.output_dir` if non-empty else `settings.save_path`. Update all existing `engine.add(` callers (commands + tests) to the 3-arg form.

- [ ] **Step 4: Run tests + gates**

Expected: full suite green (existing callers fixed).

### Task 3: PeerSession passes dir to librqbit

**Files:**
- Modify: `src-tauri/src/peersession.rs` (`PeerSession` ~line 24, `add_with_source` ~line 63)
- Test: existing `peersession` tests keep passing (no new test — librqbit session is real; assert `output_folder` is set by inspecting `handle.output_folder()` after add in the existing round-trip test file).

**Interfaces:**
- Consumes: `Backend::set_output_dir`.
- Produces: `AddTorrentOptions { output_folder: Some(dir), .. }` for the remembered dir; session default when none remembered.

- [ ] **Step 1: Extend the existing peersession round-trip test** to add with a dir and assert `handle.output_folder()` equals it. Run: FAIL.
- [ ] **Step 2: Implement** `pending_dirs: Mutex<HashMap<String, String>>`; `set_output_dir` inserts; `add_with_source` consumes the entry into `opts.output_folder`. Never set `sub_folder`.
- [ ] **Step 3: Run tests + gates.** Expected: green.

### Task 4: Add dialog + editable save path UI

**Files:**
- Modify: `src-tauri/ui/main.slint` (add `Dialog`: source line, folder row + Browse, start-paused checkbox, Add/Cancel; Settings save-path becomes `LineEdit` + Browse button)
- Modify: `src-tauri/src/main.rs` (new callbacks `show-add-dialog`, `browse-folder`, `add-confirm(source, dir, start_paused)`, `save-settings` extended with save path; RSS worker path passes `None` override and never opens the dialog)
- Test: commands-level test that `add_magnet` with resolved dir then `pause_job` composes (start-paused = add + pause); dialog cancel is UI-only, verified by inspection.

**Interfaces:**
- Consumes: `resolve_save_dir`, `Engine::add/3`, `save_settings` validation (`save_path` non-empty stays).
- Produces: dialog flow; `last_used_dir` persisted on manual confirm.

- [ ] **Step 1: Write failing commands test** for add-then-pause composition and `last_used_dir` persistence through `save_settings`/`load_settings` round-trip.
- [ ] **Step 2: Run to verify it fails.** Expected: FAIL.
- [ ] **Step 3: Implement** dialog, callbacks, folder creation on confirm (`create_dir_all`), `last_used_dir` update + save. RSS worker unchanged except passing `None` override into resolution.
- [ ] **Step 4: Run tests + gates** and launch the binary once to eyeball the dialog. Expected: green.
