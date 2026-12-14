# PixelTorrent growth slice — design

Date: 2026-12-15. Author's partner asked for qBittorrent/Deluge parity pieces; approach A picked (vertical slices, smallest first); search scoped to RSS feeds plus the torrent list.

## Intent and why

PixelTorrent adds torrents but gives no control over where they land and almost no
visibility into what they do. The why: the partner's words were "ask save dir" and
"show more data when the download is being pressed", then a list of seven named
features. Success is each slice usable on its own the day it lands.

## Goals

1. Per-add save picker plus smart default path (slice 1).
2. Details on selection: General, Peers, Files (slice 2).
3. Searchable torrent list by name (slice 2, small).
4. Global speed caps (slice 3).
5. Share goals: seed to ratio, then pause (slice 3).
6. Queue ordering with up/down controls (slice 3).
7. RSS episode filters (slice 4).
8. Feed search across subscribed feeds (slice 5).

## Non-goals

- Per-torrent bandwidth caps (librqbit 9.1 exposes no public setter; verified).
- Site search / scraper plugins (scoped out; feeds only).
- Scheduler, watched folders, plugins, remote/web UI, move-on-complete.
- Trackers tab (librqbit tracker introspection is thin; revisit later).

## Anti-goals

- A slice that lands dead UI waiting on a later slice's backend.
- New dependencies beyond the pinned set (slint 1, tokio 1, serde 1, feed-rs 2,
  librqbit 9.1, rfd 0.15, Node 22, TS 5 are the pins; rfd already covers pickers).
- Breaking the no-lock-across-network rule or the 1s worker refresh pattern.

## Constraints

- Windows v1 only. Store all new persisted state in store.json / resume envelopes
  (atomic save plus backup pattern stays).
- Engine stays UI-agnostic and tested headless; Slint types never cross into
  engine/commands/rss/store.
- Every slice: tests first, clippy plus fmt clean, reviewer pass before done.

## Approaches considered

- A. Vertical slices, smallest first (picked): save path, details, limits/goals/
  queue, RSS filters, feed search. Each ships alone; nothing later reworks earlier.
- B. UI shell first: rejected, lands dead UI and doubles review.
- C. Riskiest first (search/RSS before the two asked-for features): rejected,
  delays what was asked for.

## The design, slice by slice

### Slice 1 — save picker plus smart default

- Adding a torrent opens a small dialog (Slint): source line (file path or magnet,
  prefilled from the picker/input), save-folder row with Browse (rfd folder picker),
  Add/Cancel. Start-paused checkbox included (cheap, qB parity).
- Smart default resolution, first hit wins: per-feed rule dir (slice 4 may set it;
  until then skipped), last-used dir (stored in settings), global save path.
- Settings tab: save path becomes editable with a Browse button; last-used dir is
  internal state, not shown.
- Persist last-used dir in settings.json via the existing atomic-save path.

### Slice 2 — details on selection plus list search

- Torrents tab gains a filter box above the list (substring match on name).
- Below the list, a details pane for the selected torrent with three tabs:
  General (size, progress, down/up speed, ETA, uploaded, ratio, save path, added
  date), Peers (aggregate counts plus per-peer rows: address, client, down/up
  speed from `handle.live().per_peer_stats_snapshot()`; empty state when
  unresolved), Files (name, size, progress from `stats.file_progress` aligned by
  index, include/exclude checkbox mapped to `update_only_files`).
- Worker populates a details struct on each tick for the selected id only;
  per-peer snapshot cost is bounded to the visible torrent.
- File list comes from `with_metadata`; before metadata resolves, show name only.

### Slice 3 — caps, share goals, queue order

- Settings: global down/up caps in KiB/s, 0 means unlimited. Applied at startup
  and on change via `session.ratelimits.set_download_bps / set_upload_bps`.
  PeerSession exposes a setter; engine owns the values.
- Share goal: global "seed to ratio" in Settings (0 disables). Resume envelope
  gains `uploaded_total`; engine accumulates session uploaded bytes into it and
  pauses the job when ratio is met. Ratio uses total bytes; zero-size edge stays
  running (builder: keep the current division-by-zero guard style).
- Queue: each torrent row gets up/down buttons; engine keeps an explicit order
  list used by admission instead of pure FIFO. Persist order in store.

### Slice 4 — RSS episode filters

- Per-feed filter fields (flat strings on `Feed`: show lives in the legacy `filter`
  string, plus `episodes`, `must`, `must_not`, `rule_dir`) with qB-style episode
  spec (`S01E02`, ranges `E02-E08`, season packs `S01`) plus must-contain and
  must-not-contain words. First version: show match plus episode spec;
  builder may extend to date-based (YYYY-MM-DD) if the feed items carry dates.
- Matching items download to the feed's rule dir when set, else the smart default.
- Non-matching items still advance the baseline so they never re-trigger.

### Slice 5 — feed search

- Store keeps a per-feed entry cache (title, link, time; cap 200 per feed, evict
  oldest) written on every poll. This is new persisted state in store.json.
- New Search tab: one box, results across all feed caches newest-first, each row
  with a Download button that routes through the slice-1 add dialog (prefilled
  link, smart default dir).
- Search is substring over titles; no regex, no site plugins.

## Builder-check answers (2026-12-15, verified against code and librqbit 9.1)

1. Per-torrent dir: `AddTorrentOptions.output_folder: Option<String>` (session.rs:271;
   absolute path; cannot combine with `sub_folder`). `PeerSession::add_with_source`
   gains an output-folder parameter. Slice 1 stands as designed.
2. Global path change: no restart. Every intake resolves the smart default and
   passes `output_folder` explicitly; existing torrents stay where they are.
3. Resume schema: `ResumeFile` gains `output_dir: Option<PathBuf>` and
   `uploaded_total: u64` (both serde-defaulted, so old resumes load and fall back
   to `settings.save_path`). `remove(delete_data)` deletes from the stored dir.
4. Ratio: new `Backend::session_uploaded(id) -> u64` (PeerSession reads
   `stats().uploaded_bytes`); engine accumulates deltas into `uploaded_total`,
   denominator is `size_bytes`, size 0 is exempt, Done jobs keep counting, and
   hitting the goal pauses one-way (disabling the goal never auto-resumes).
5. Rate limits: `Limits::set_*_bps(&self, Option<NonZeroU32>)` are synchronous.
   Settings gains `down_cap_kbps / up_cap_kbps: u32`, 0 means unlimited, validated
   0..=1_000_000; applied at startup and on settings save.
6. Queue order: persisted as `order: Vec<String>` in settings.json (there is no
   store.json; files are settings.json, rss.json, resumes/). `resume()` becomes
   insert-if-absent so it never clobbers manual order; up/down swaps entries.
7. RSS filters: `Feed` gains a `FilterSpec` (show, episode spec, must/must-not
   words, rule dir) migrated from the legacy `filter` string on load. Invalid
   episode spec fails closed (matches nothing, feed error shown). Baseline logic
   is unchanged: the filter is deterministic so non-matches need no staging.
8. Feed cache: every poll caches ALL fetched items (title, link, time, key),
   cap 200 per feed evicting oldest by time, stored in rss.json; time falls back
   to fetch time when the entry has none.
9. Details APIs: `handle.live()` gives `Option<Arc<TorrentStateLive>>`;
   aggregates via `stats_snapshot()`, peer rows via
   `per_peer_stats_snapshot(PeerStatsFilter)`, files via `with_metadata`,
   include/exclude via `session.update_only_files` (live-applies). Empty states:
   unresolved metadata shows name only; no live state shows cached aggregates
   with zeroed speeds. Main.rs worker builds a plain-data Details struct for the
   selected id; the engine stays UI-agnostic.
10. RSS auto-add stays silent (smart default, auto-start); the add dialog and
    start-paused checkbox apply to manual adds only.

## Left to the builder

- Exact Slint layout and tab labels (follow the existing three-tab style).
- Test names and file placement (follow tests/ per-module pattern).
- Episode-spec edge cases (multi-episode files, absolute numbering): pick qB's
  behavior and note deviations in one line.
- Whether peer rows update every tick or every other tick: measure, then decide.
