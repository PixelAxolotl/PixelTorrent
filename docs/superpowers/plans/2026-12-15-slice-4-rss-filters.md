# Slice 4: RSS Episode Filters — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Per-feed filters with show match, episode specs (`S01E02`, ranges, season packs), must/must-not words, and an optional rule download dir.

**Architecture:** Flat string fields on `Feed` (codebase style); pure matching functions in rss.rs; worker passes the rule dir into slice 1's `resolve_save_dir` as the override.

**Tech Stack:** Rust, feed-rs 2 (unchanged entry reading), Slint 1.

**Spec:** `docs/superpowers/specs/2026-12-15-pixeltorrent-growth-design.md` (slice 4 + builder answer 7).

## Global Constraints

- Same as slice 1 plan (pins, Windows, no git/commits, gates via `$env:USERPROFILE\.cargo\bin\cargo.exe`, engine UI-agnostic, no lock across network, TDD).
- Depends on slice 1 (rule dir feeds `resolve_save_dir`); implement after slice 1.

## Review Focus

- Invalid episode spec fails closed with a visible feed error, never matches — test in Task 1.
- Legacy `filter` string keeps working exactly as today when new fields are empty — test in Task 1.
- Multi-episode titles (`S01E02E03`) match overlapping ranges — test in Task 1.
- Non-matching items still advance nothing and never re-trigger downloads — existing baseline tests must stay green (Task 2).
- Rule dir applies to RSS intake only, manual adds unaffected — test in Task 2.

---

### Task 1: Spec parsing + matching (pure)

**Files:**
- Modify: `src-tauri/src/store.rs` (`Feed` gains `episodes: String`, `must: String`, `must_not: String` (comma-separated words), `rule_dir: String`; all serde-defaulted `""`; `Feed::new` sets them empty)
- Modify: `src-tauri/src/rss.rs` (new fns + use in `poll_one`)
- Test: `src-tauri/tests/rss_matches.rs` (extend) or unit tests in rss.rs (follow the file's existing pattern).

**Interfaces:**
- Consumes: `Feed`, entry title/link.
- Produces:
  - `pub enum EpisodeSpec { Any, Single { s: u32, e: u32 }, Range { s: u32, a: u32, b: u32 }, Season(u32) }`
  - `pub fn parse_episode_spec(s: &str) -> Result<EpisodeSpec, String>` — `""` → `Any`; accepts `S01E02`, `S1E2`, `E02` (any season), `S01E02-E08`, `S01E02-08`, `S01`; anything else → `Err`.
  - `pub fn title_matches(feed: &Feed, title: &str) -> bool` — legacy substring when `filter` set and `episodes` empty; else show = `filter` substring (empty show = any) AND episode spec AND must-words AND NOT must-not-words.

- [ ] **Step 1: Write failing tests**

```rust
#[test]
fn episode_spec_forms() { /* all accepted forms + "garbage" -> Err */ }
#[test]
fn legacy_filter_unchanged_when_new_fields_empty() { /* old behavior byte-for-byte */ }
#[test]
fn multi_episode_title_matches_overlap() { /* "Show S01E02E03" vs E01-E02 -> true */ }
#[test]
fn invalid_spec_matches_nothing() { /* poll_one with bad spec -> fresh empty, no error */ }
#[test]
fn must_and_must_not_words() { /* 1080p required, CAM excluded */ }
```

- [ ] **Step 2: Run to verify they fail.** Expected: FAIL.
- [ ] **Step 3: Implement.** Title episode extraction: scan for `SnnEnn(-Enn)?`, `Enn`, `Snn` (case-insensitive), and `YYYY-MM-DD` (matches only `Any`/empty spec in v1 — note the deviation). Invalid spec in a feed → treat as match-nothing AND surface `feed {id}: bad episode spec` via the existing fetch-error problem channel (return the error from `fetch_one`, not silent).
- [x] **Step 4: Run tests + gates.** Expected: green (all pre-existing rss tests still pass).

**Status:** Task 1 done (spec parsing + matching, rss_matches 18/18). Task 2 done (add_feed 7 fields, worker rule-dir override, Feeds tab fields + spec summary, suite 111 green, clippy clean, app relaunched on new binary). Slice 4 complete.

### Task 2: Worker rule-dir + UI fields

**Files:**
- Modify: `src-tauri/src/main.rs` (worker intake: `resolve_save_dir(settings, rule_dir_or_none)`; `add-feed` callback gains 4 params)
- Modify: `src-tauri/src/commands.rs` (`add_feed` gains the 4 fields)
- Modify: `src-tauri/ui/main.slint` (Feeds tab add-row: episodes / must / must-not / dir fields; feed row text shows compact spec summary)
- Test: worker-level rule-dir routing is covered by a commands test (`add_feed` stores fields; resolution tested in slice 1).

- [ ] **Step 1: Write failing test** for `add_feed` storing the new fields + feed row text containing the spec.
- [ ] **Step 2: Run to verify it fails.** Expected: FAIL.
- [ ] **Step 3: Implement** fields, worker routing (rule dir wins over last-used/global via override position), UI row.
- [ ] **Step 4: Run tests + gates** and launch once to add a filtered feed. Expected: green.
