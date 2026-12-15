# UI Compact Table, Top Controls, Right-Click Menu, and Left Sidebar — Implementation Plan

**Goal:** Rework the Torrents tab into a compact table with a top control bar, left status/sort/columns sidebar, toggled stat columns, right-click row menu, and persisted view preferences.

**Architecture:** Rust owns filtering/sorting/prefs. `UiPrefs` lives in `Settings` (`#[serde(default)]`), `Job` carries `uploaded_total`, `ratio`, and `added_at`; pure `commands::{status_counts, query_jobs, save_ui_prefs}` plus a leaf `ViewState` lock in `main.rs`. Slint renders the table from `JobRow` values and emits preference/status/sort/column/compact callbacks; a single root-level `PopupWindow` renders the context menu.

**Tech Stack:** Rust, Slint 1. No new crates.

## Global Constraints

- Reuse the existing workspace and theme; preserve Rust/Slint architecture and lock order (`engine` then `store` then leaf locks). Never hold a lock across network work.
- No new crates. Local git only.
- Existing `settings.json` and resume files must keep loading (serde defaults).
- Keep `main.rs` as glue; logic lives in library modules.

## Review Focus

- Preferences round-trip and legacy settings load with compact defaults — `tests/ui_view.rs`.
- Filter/sort/query logic is pure and covered: status counts, queue order + reversal, name/ETA ordering (ETA `None` sinks), combined filter/sort.
- One view pipeline drives `refresh()`, callbacks, and the worker tick; paused/resume state stays fresh.
- Right-click menu is a single root `PopupWindow`; row layout has no inline action buttons in compact mode.
- Lock order remains valid: view lock is a leaf, cloned before taking engine/store; prefs save takes store only.

---

### Task 1: Persist UI preferences and extend job stats

**Files:**
- Modify: `app/src/store.rs` (`UiPrefs` + `Settings.ui` with serde defaults)
- Modify: `app/src/engine.rs` (`Job.uploaded_total/ratio/added_at`, resume `added_at` default, `jobs()` fills values for non-active states)
- Test: `app/tests/store_roundtrip.rs`, `app/tests/ui_view.rs`

- [x] Add `UiPrefs` defaults (compact view, queue sort, status/progress/down/up/ETA/ratio columns on).
- [x] Extend `Job` and resume persistence; older resumes default `added_at` to 0.
- [x] Round-trip prefs through `settings.json` and keep unrelated settings intact.

### Task 2: Pure view query helpers and prefs save

**Files:**
- Modify: `app/src/commands.rs` (`StatusFilter`, `SortField`, `StatusCounts`, `status_counts`, `query_jobs`, `save_ui_prefs`)
- Test: `app/tests/ui_view.rs`

- [x] Status filter with counts for all states.
- [x] Queue order preserved (reversed on descending); column sorts with deterministic tie-breaks; ETA `None` sinks.
- [x] Case-insensitive name substring filter combined with status and sort.
- [x] Save prefs via store load-modify-save so form validation is bypassed.

### Task 3: Rewire `main.rs` view state and callbacks

**Files:**
- Modify: `app/src/main.rs`

- [x] Replace `filter` lock with leaf `ViewState { prefs, filter }`; initialize from loaded settings.
- [x] `job_row` fills all `JobRow` fields (`size`, `down`, `up`, `peers`, `eta`, `ratio` text; dashes when inactive/unknown).
- [x] `apply_view` filters/sorts and pushes rows, summary, counts, prefs flags, and `selected_paused`.
- [x] Unify `refresh()`, filter/status/sort/column/compact callbacks, and worker tick through `query_jobs`; persist prefs through `save_ui_prefs`.
- [x] Clear stale selected details when the selected job is gone.

### Task 4: Slint Torrents tab layout and context menu

**Files:**
- Modify: `app/ui/main.slint` (`JobRow` fields, `SidebarItem`, `ToggleItem`, `ColumnHeader`, `MenuEntry`, `PtButton.enabled`, Torrents tab, root `PopupWindow`)

- [x] Top control bar: magnet row plus filter, Pause/Resume, Files, Move up/down (Queue sort only), Remove, Delete data, Compact toggle.
- [x] Left sidebar: STATUS library with counts, SORT BY presets + direction, COLUMNS toggles.
- [x] Compact table default with selectable/toggleable columns and sortable column headers; expanded rows remain available.
- [x] Details drawer under the table for the selected row.
- [x] Root-level right-click `PopupWindow` positioned at pointer, clamped to window.
- [x] Preserve Feeds, Search, Settings tabs, dialogs, and dark theme.

### Task 5: Docs and verification

**Files:**
- Update `docs/designs/pixeltorrent.md`
- Run from `app/`: `cargo fmt --check`, `cargo clippy --all-targets`, `cargo test`, `cargo build`

- [x] Gates green; report UI visual check limits (no automated screenshot pass).
- [x] Design refinement pass: custom dark `PtInput`/`PtBox`/`PtCheck` controls, compact aligned control bar and sidebar grids, shared column widths so headers and rows line up, softer details tabs and footer.
