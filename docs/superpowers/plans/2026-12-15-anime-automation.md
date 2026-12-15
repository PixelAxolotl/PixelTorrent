# Anime automation integration plan

Date: 2026-12-15. Status: Phase 1 shipped, Phases 2 to 4 backend done and unwired, Phase 5 unstarted. This doc orders only the remaining integration work.

## Goal

Wire existing backends (`series.rs`, `qbimport.rs`, `library.rs`, `organize.rs`) into the RSS poll, engine, settings, and Slint UI so anime downloads run automatically, qB seeding imports work, and finished files get organized without breaking seeding.

## Architecture

Series matcher decides in the worker. Engine stays UI agnostic. `main.rs` stays glue. Store owns `series.json` with atomic write plus backup. Organize runs off lock after Done flips, exactly once per job.

## Tech Stack

Rust 2021, Slint 1, librqbit 9.1, existing deps only. No new crates.

## Spec

Done and verified (137 tests, fmt plus clippy clean):
- Phase 1: `app/src/release.rs` (`parse`, `badges`, `badge_tip`, `episode_label`, `matches_rule`) with UI badges in Feeds and Search. Tests: `app/tests/smart_feeds.rs`.
- Phase 2 backend: `app/src/series.rs` (`BatchPolicy`, `QualityProfile`, `EpisodeState`, `Series::new`, `episode_key`, `title_matches_series`, `evaluate_candidate`, `record_episode`, `candidate_score`); `app/src/store.rs` (`load_series`, `upsert_series`, `remove_series`, `save_series`, `migrate_feeds_to_series`); `app/src/commands.rs` (`SeriesInput`, `add_series`, `update_series`, `remove_series`, `migrate_feeds_to_series_cmd`). Tests: `app/tests/series_model.rs` (18 tests).
- Phase 3 planner: `app/src/qbimport.rs` (`parse_fastresume`, `scan_backup_dir`, `ImportPlan`, `ImportEntry`, `FastResume`, `ImportIssue`). Tests: `app/tests/qbimport.rs` (11 tests).
- Phase 4 core: `app/src/library.rs` (`DEFAULT_TEMPLATE`, `TemplateVars`, `OrganizeMode`, `render_relative_path`, `sanitize_component`, `plan_destination`); `app/src/organize.rs` (`PostDownloadMode`, `pick_primary_video`, `organize_file`, `organize_path`). Tests: `app/tests/library.rs`, `app/tests/organize.rs`.

## Global Constraints

- Logic in lib modules, glue in `app/src/main.rs`. Typed errors per module converted to `CmdError`. No `unwrap` on user input or I/O paths.
- Lock order engine then store. No lock held across network fetch. Worker thread owns HTTP. UI updates via `slint::invoke_from_event_loop`.
- Integration tests in `app/tests`, one file per area, no network. Run `cargo test`, `cargo fmt --check`, `cargo clippy --all-targets` before each commit.
- Local git only, no remotes or push. Plain imperative commit messages.
- Overlapping file work goes through separate branches or worktrees with review before merge.

## Review Focus

- Series held-candidate expiry: expired Hold entries must not block a later Add or Upgrade for the same key.
- Absolute numbering season hint: `last_episode` hint must not misassign a new season. Batch packs must not starve single episodes.
- qB layout double nesting: single-file qB layouts vs engine `output_dir/<folder>` from `data_folder_name(name, infohash)`.
- Organizer exactly once: Done edge in `engine.rs` tick (lines 973 to 1007) needs persisted completion state in `ResumeFile` so restart never double copies.
- Organizer never overwrite: `plan_destination` plus `create_new` copy must hold under races. Source never moved or deleted.
- UI thread and lock rules: no Slint types in engine or commands, no network under lock.
- Import duplicate guard: skip info hashes already in engine before add.

## Tasks

### 1. Wire series matching into RSS poll worker

Files: `app/src/rss.rs`, `app/src/main.rs`, `app/src/commands.rs`.

Interfaces: `series::evaluate_candidate(&Series, &str, u64)`, `series::record_episode(&mut Series, &CandidateMatch, job_id, title, link, now)`, `store::load_series`, `store::upsert_series`.

- [ ] Load monitored series once per poll tick, evaluate each new feed item, route Add and Upgrade through existing intake with series folder as output dir.
- [ ] Persist `record_episode` results via `upsert_series` off the network lock.
- [ ] Keep legacy feed filter path working until migration ships.
- [ ] Add test `app/tests/series_poll.rs`: new episode adds, duplicate ignored, preferred group upgrade inside `wait_hours`, expired wait ignored.
- [ ] Run `cargo test --test series_poll`, then `cargo test`, `cargo fmt --check`, `cargo clippy --all-targets`. Commit.

### 2. Series UI and feed migration

Files: `app/src/main.rs`, `app/ui/main.slint`, `app/src/commands.rs`.

Interfaces: `commands::SeriesInput`, `add_series`, `update_series`, `remove_series`, `migrate_feeds_to_series_cmd`.

- [ ] Add Series tab: list, Follow anime form (title, aliases, feeds, quality profile, groups, wait hours, batch policy, folder, monitored), edit and remove.
- [ ] Add one time migrate button calling `migrate_feeds_to_series_cmd`. Empty filter feeds are skipped by design.
- [ ] Show `last_episode` and per episode state. Hold entries show pending upgrade deadline.
- [ ] Add test `app/tests/series_commands.rs`: validation errors, duplicate title, migrate skips empty filters.
- [ ] Run full test plus lint set. Commit.

### 3. qBittorrent import execution path

Files: `app/src/engine.rs`, `app/src/commands.rs`, `app/src/main.rs`, `app/src/peersession.rs`, `app/ui/main.slint`.

Interfaces: `qbimport::scan_backup_dir(&Path, &str)`, `engine::data_folder_name(&str, &str)`, existing engine add with `overwrite=true`.

- [ ] Add folder override to engine add path so single file qB layouts land without double nesting. Default stays `output_dir/<data_folder_name>`.
- [ ] Add import commands: preview via `scan_backup_dir`, execute skips existing info hashes, adds with overwrite true so librqbit integrity check runs on start, sets paused state from `FastResume.paused`.
- [ ] Preview screen shows `MissingData`, `ShortData`, and `EngineLayoutMismatch` warnings with content root per entry.
- [ ] Add test `app/tests/qbimport_execute.rs`: duplicate skip, missing data flagged, save path mapping for save_path with name, save_path flat, and engine root cases.
- [ ] Run full test plus lint set. Commit.

### 4. Library organize on completion

Files: `app/src/store.rs`, `app/src/engine.rs`, `app/src/commands.rs`, `app/src/main.rs`, `app/ui/main.slint`.

Interfaces: `organize::organize_path`, `organize::pick_primary_video`, `library::render_relative_path`, `library::plan_destination`, settings template plus mode fields.

- [ ] Add settings fields: template string (default `DEFAULT_TEMPLATE`), `PostDownloadMode` Off, Copy, Hardlink. Validate template at save time.
- [ ] Add persisted per job completion flag in `ResumeFile` so post processing runs exactly once, including across restarts. Set flag only after successful copy or hardlink.
- [ ] Run organize off lock after Done edge: pick largest video via `pick_primary_video`, render vars from series match plus release parse, place with `organize_path` (copy or hardlink with copy fallback, never move, never overwrite).
- [ ] Add test `app/tests/organize_hook.rs`: Done triggers once, restart does not repeat, collision gets suffix, cross volume falls back to copy.
- [ ] Run full test plus lint set. Commit.

### 5. Phase 5 scope cut

Files: `docs/designs/pixeltorrent.md`, new follow up plan if needed.

- [ ] Ship AniList or TVDB lookup as metadata only: season and episode mapping, airing dates, missing episode view. No auto download changes.
- [ ] Defer indexer search. Keep search scoped to subscribed feeds.
- [ ] Per torrent and per series caps: only add time caps if librqbit exposes them; proxy and bind need session restart and stay restart applied with a clear label.
- [ ] Record decision in design doc. Commit doc change.

## Open decisions

- Held candidate expiry: auto add held title on expiry, or drop and wait for next feed item.
- Upgrade path for batch packs vs single episodes when both exist in window.
- Backfill: fill missing episodes on series creation, or only new items after creation.
- qB single file layout: folder override per import, or global engine option.
- Metadata source: AniList vs TVDB vs TMDB for absolute to season mapping.
