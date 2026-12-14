# Slice 5: Feed Search — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Search tab over cached feed entries (title substring, newest first) with per-row Download routing through the slice-1 add dialog.

**Architecture:** Every poll caches all fetched items per feed (cap 200, evict oldest) in a new `search_cache.json`; search is a pure store query; Download prefills the add dialog.

**Tech Stack:** Rust, Slint 1. Substring match only, no regex.

**Spec:** `docs/superpowers/specs/2026-12-15-pixeltorrent-growth-design.md` (slice 5 + builder answer 8).

## Global Constraints

- Same as slice 1 plan (pins, Windows, no git/commits, gates via `$env:USERPROFILE\.cargo\bin\cargo.exe`, engine UI-agnostic, no lock across network, TDD).
- Depends on slice 1 (Download routes through the add dialog).

## Review Focus

- Cache write never fails a poll: cache errors are recorded as problems, items still process — test in Task 1.
- Cap enforced at write time (200/feed, oldest-by-time evicted), cache file stays small — test in Task 1.
- Entries without dates sort by fetch time, never lost — test in Task 1.
- Downloading a search hit follows the exact manual-add path (dialog, smart default, dedupe) — test in Task 2.
- Empty query returns nothing (not everything) — test in Task 2.

---

### Task 1: Entry cache in store + poll writes

**Files:**
- Modify: `src-tauri/src/store.rs` (`CachedEntry { title, link, time, key }`, `save_entry_cache(feed_id, &[CachedEntry])` merge+cap, `load_entry_cache(feed_id) -> Vec<CachedEntry>` → `search_cache.json` map, atomic write)
- Modify: `src-tauri/src/rss.rs` (`FetchedFeed` gains `all: Vec<NewLink>` — every supported-link item regardless of match; worker calls the cache save after commit)
- Test: `src-tauri/tests/slice5_search.rs` (new)

**Interfaces:**
- Consumes: `NewLink { feed_id, link, title, key }`, poll time `now: u64`.
- Produces: cache merge keyed by entry `key`, cap 200 per feed evicting smallest `time`, `time` = entry time or fetch `now`.

- [ ] **Step 1: Write failing tests**

```rust
#[test]
fn cache_keeps_non_matching_items() { /* poll with filter X, item without X still cached */ }
#[test]
fn cache_caps_at_200_evicting_oldest() { /* insert 250, 200 remain, newest kept */ }
#[test]
fn cache_write_failure_does_not_fail_poll() { /* poisoned dir -> items still process, error recorded */ }
```

- [ ] **Step 2: Run to verify they fail.** Expected: FAIL.
- [ ] **Step 3: Implement.** `poll_one` collects `all` alongside `fresh` (supported links only, before filter). Worker: after `commit_feed`, merge `all` into cache (dedupe by key, cap, save). Cache-save errors push into the existing `problems` vector, never abort the poll.
- [ ] **Step 4: Run tests + gates.** Expected: green.

### Task 2: Search query + UI tab

**Files:**
- Modify: `src-tauri/src/commands.rs` (`pub fn search_entries(store: &Store, query: &str) -> Result<Vec<CachedEntry>, CmdError>` — empty/blank query → `vec![]`; else case-insensitive substring over all feeds' caches, newest-first)
- Modify: `src-tauri/ui/main.slint` (Search tab: box + results list + per-row Download button → prefill add dialog from slice 1 with the link)
- Modify: `src-tauri/src/main.rs` (`search` callback → `search_entries`, errors to status; `download-search-hit` → dialog prefill path)
- Test: extend `src-tauri/tests/slice5_search.rs`.

- [ ] **Step 1: Write failing tests**

```rust
#[test]
fn empty_query_returns_nothing() { /* "" and "   " -> vec![] even with cached entries */ }
#[test]
fn results_newest_first_across_feeds() { /* entries in 2 feeds -> time-desc */ }
```

- [ ] **Step 2: Run to verify they fail.** Expected: FAIL.
- [ ] **Step 3: Implement** query, tab, and Download routing (same confirm path as manual adds: smart default dir, duplicate → Ok(id) existing behavior).
- [ ] **Step 4: Run tests + gates** and launch once to search and download. Expected: green.
