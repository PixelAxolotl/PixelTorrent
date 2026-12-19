# PixelTorrent bug-hunt and fix plan (review draft)

Status: **DRAFT — awaiting your review**. No application source files were changed for this plan. Baseline test suite passes before any fix (see below).

## Goal

Make every implemented PixelTorrent feature work correctly under real use, not just at MVP level. Fix the three reported problems, then fix the verified defects found across the rest of the app. Each bug below lists where it is, how to reproduce it, what fix is proposed, and which test proves it.

## Architecture and tech stack

- Windows desktop BitTorrent client: Rust 2021 crate in `app/` (`pixeltorrent` library + thin `app/src/main.rs` Slint glue), Slint UI in `app/ui/main.slint`, `librqbit` fork in `third-party/rqbit`.
- State is JSON under `%APPDATA%\pixeltorrent` (`settings.json`, `feeds`/`rss.json`, `rules.json`, `series.json`, `queue.json`, `search_cache.json`, `picks.json`, `tags.json`, `stats.json`, `resumes/<hash>`). Writes are temp + rename with `.bak` copy.
- Build/test from `app/`: `cargo build`, `cargo test`, `cargo fmt --check`, `cargo clippy --all-targets`.
- No new crates unless approved. Hooks stay in the library/command modules (`commands.rs`, `rss.rs`, `series.rs`, `store.rs`, etc.); Slint stays UI + wiring.

## Review focus — how this audit was produced

| Area | Reviewer | Result |
|---|---|---|
| SubsPlease RSS / Following flow | Claude Opus 5.5 | Reproduced with the real live feed in a throwaway probe: HTTP 200, 50 items; root cause found in episode parser; verified fix snippet against real titles |
| Existing file / adopt behavior + engine | Claude Sonnet 5.5 | Reproduced against real `librqbit`: `overwrite=false` fails on any existing file and leaves 0-byte leftovers; `overwrite=true` adopts and hash-checks |
| Settings hover info + full Settings wiring | Muse 1.1 Ember | Hover info missing; Slint 1.19.1 native `Tooltip` available; wiring is complete but 9 settings bugs found |
| Remaining features (rules, stats, qBittorrent import, network, UI wiring, parser) | Muse 1.1 Ember | 15 ranked findings; code-traced and re-read directly during verification |

Baseline checks done on current working tree (`1008f02`):

- `cargo test` from `app/`: **all suites pass, 0 failed**.
- Live feed probe: `RealHttp` fetched `https://subsplease.org/rss/?r=1080` (HTTP 200, 61,216 bytes, 50 entries). First three non-season titles parsed and grouped normally. No source edits were kept; temp probe file removed; `git status --short` is clean.
- Not verified: real GUI rendering/hover, complete real magnet download, live proxy/tracker routing, real qBittorrent library scan, multi-instance store locking. Those are listed again in "Not checked yet" at the end.

---

## Part A — User-reported issues (fix first)

### A1. SubsPlease RSS: followed shows with `S2 - NN` titles never download

- **Where:** `app/src/rss.rs:224-286` (`extract_episodes`), consumed by `app/src/release.rs:689-712`, `app/src/series.rs:283-288`, `app/src/following.rs:227-261`.
- **What happens:** A title like `[SubsPlease] Hyouken no Majutsushi ga Sekai wo Suberu S2 - 11 (1080p) [146480AA].mkv` contains token `S2`.
  1. `extract_episodes` sees `S2`, emits a season-only sentinel `(Some(2), u32::MAX)`, and stops. The fallback dash scan (`" - 11"`) only runs `if out.is_empty()`, so it is skipped.
  2. `release::parse` drops the sentinel (`e != u32::MAX`), leaving `season = Some(2)`, `episodes = []`, `batch = true`.
  3. In `series.rs`, `evaluate_candidate` checks `if parsed.episodes.is_empty() { return Ignore("no-episode") }` before any batch handling. `mark_already_out` also inserts nothing (no episodes).
  4. Each new episode for the followed show is ignored; the item key was already committed to `feed.seen` in `rss::commit_results` (main.rs:4519-4520 `Ignore => {}`), so it never retries.
- **Live scope:** 7 of 50 shows in today's fetch have this shape: Ace of Diamond Act II S2, Ao Ashi S2, Hotel Inhumans S2, Hyouken no Majutsushi ga Sekai wo Suberu S2, Sasaki to Pii-chan S2, Tantei wa Mou Shindeiru. S2, Tensei Shitara Ken Deshita S2. Rules and legacy feed episode filters (`E11`, `S02E11`) also fail on these titles for the same reason.
- **Proposed fix (smallest, verified in a standalone copy):**
  - In `extract_episodes` (`rss.rs:270`): when every collected entry is a season-only sentinel, run the existing dash scan and attach the found season to `(Some(season), ep)`. Replace `out` only if the dash scan finds something, so real season packs such as `Show S02 [BD 1080p FLAC Batch]` stay packs.
  - Expected mapping: `S2 - 11` → `[(Some(2), 11)]`; `Show S02 [BD ...]` stays empty episodes/season-only; `S01E01-E04` and `Tougen Anki - ... - 12` unchanged by this step.
- **Also required to make the fix durable:**
  - Add parser tests with real title shapes; see "Tests".
  - Decide recovery for already-ignored episodes (see A1b below).
- **A1b. Already ignored items stay seen:** after the fix, new episodes work, but episodes ignored before the fix stay in `feed.seen`. Proposed default: document recovery (delete/re-add the feed, or download from All items cache). Optional code change: only for `Ignore` reason `"no-episode"`, add to `failed` so the next poll retries. Risk: genuine non-episode items retry every poll forever. **Decision needed.**
- **Tests:**
  - `release::parse("[SubsPlease] Hyouken... S2 - 11 (1080p) [146480AA].mkv")` → season `Some(2)`, episodes `[11]`; single-episode S2 title not `batch`.
  - `following` + `series_poll`: follow a show whose cache contains `Show S2 - 10`, poll a simulated `Show S2 - 11` with a base32 magnet → `plan_for_item` returns `Add`, not `Ignore("no-episode")`.
  - Keep a case for `Show S02 [BD 1080p FLAC Batch]` proving it is still a season pack (not parsed as episode 2).

### A2. File already exists → error instead of adopting the data

- **Where:** `app/src/peersession.rs:589-597` (`Backend::add_torrent` calls `add_with_source(..., false)`), option passed at `peersession.rs:496-525`; failure point in librqbit `storage/filesystem/fs.rs:141-162`.
- **What happens (reproduced against the real fork):**
  - With `allow_overwrite=false`, librqbit opens every torrent file with `create_new(true)`. If any target file already exists, the add fails with `error creating a new file (because allow_overwrite = false) ... Show\a.bin: The file exists. (os error 80)`.
  - Files initialized earlier in the list stay behind as 0-byte files. A Retry then fails on those files too.
  - It is timing-dependent: after a resume file is saved (~60 s or clean close), `restore_torrent` calls `add_with_source(..., true)`, or a qBittorrent import uses `overwrite=true`, and the same add works.
  - Normal adds reach this path through `add_with_options` (`engine.rs:799-855`), `admit_one` (`engine.rs:653-712`), all manual magnet/.torrent adds, RSS auto-add, and paused-then-resumed jobs. `add_with_options` records the job and returns `Ok` even if backend admission sets `JobState::Error`.
  - Real-librqbit check: `overwrite=false` on complete existing data fails; `overwrite=true` on the same data succeeds and reports finished (`170000/170000`); partial existing data plus missing file leaves the missing file at 0 bytes then retry false fails; retry true succeeds.
- **Proposed fix:**
  - Change normal add to adopt: `add_torrent` passes `true` so rqbit opens existing target files, hash-checks them, and reuses matching pieces instead of failing. `restore_torrent` and import already behave this way.
  - Safety guard: `overwrite=true` will overwrite mismatched/longer files (`ensure_file_length` can truncate). Before enabling it, check target paths; if a folder already belongs to a different job (e.g. two releases with the same show name and same default subfolder, `data_folder_name` uses name only, `engine.rs:291`), either keep the folder collision check by suffixing the infohash or only turn overwrite on for the expected torrent files. **Decision needed on policy** (recommend: adopt always + folder collision guard).
  - Secondary: clean up partially created 0-byte files on a failed add, so retries never fail on app-created leftovers.
- **Tests:**
  - `PeerSession` integration: pre-existing complete data, normal `add_torrent` → job reaches Done/seeding, no error, files adopted.
  - Partial data + missing file, normal add → no error and missing file downloads.
  - Engine test: a normal add over existing files does not end in `JobState::Error`.

### A3. Settings have no hover info

- **Where:** `app/ui/main.slint` has no `Tooltip`/`TooltipArea` anywhere. Comment `main.slint:786` says `// Slint has no hover tooltip widget.` — stale for pinned Slint 1.19.1. Only tip today is `FeedBadge` (`main.slint:782-789`) which sets `accessible-description` (screen reader only, not mouse hover).
- **Widgets:** `PtInput` (`main.slint:264-312`), `PtCheck` (`main.slint:356-397`), Settings panels `main.slint:4252-4790`. Most fields are bare label + control.
- **What is missing:** explanations for risky Settings fields (listen port, UPnP vs NAT-PMP, IPv4-only, uTP, DHT/LSD, proxy format and effect, per-torrent/total caps, tracker interval, blocklist formats, GeoIP database source) and constraints currently only in validation errors.
- **Native support in Slint 1.19.1:** `Tooltip` element exists (text or one custom content child), lowers to `TooltipArea` + transparent popup overlay; 500 ms hover delay, +8 px, mouse hover only (no focus/keyboard/touch), dragging cancels. Limits: at most one `Tooltip` per parent; cannot be direct child of `GridLayout` / `VerticalLayout` / `HorizontalLayout` / `FlexboxLayout`; `for ...: Tooltip` does not compile; placement is **unclamped** in this version, so fields at the right/bottom edge of the Settings ScrollView may overflow the window. Keep critical constraints (`*` restart markers, numeric ranges) inline.
- **Proposed fix:**
  - Add `in property <string> tip;` to `PtInput` and `PtCheck`.
  - Inside the widget's root `Rectangle` (not the layout): `if root.tip != "": Tooltip { text: root.tip; }` (or custom styled child if plain text looks off). Mirror the same string into `accessible-description`.
  - Add tips at all Settings call sites for fields listed above; move long explanations out of validation-only errors into hover text while leaving short hints visible.
  - Add a compile check and visually check edge fields (proxy, GeoIP, tracker URL) inside the ScrollView at 100% and 150% scaling; at least confirm tooltip renders on Windows and doesn't clip off-window. If edge overflow is real, shorten text or place `Tooltip` on the label rectangle toward the left.
- **Tests:** `cargo build` (Slint compile); no automated Slint UI test harness exists — manual hover check added to the release checklist.

---

## Part B — Additional verified bugs

Ordered by severity/impact. Numbered findings can be referred to as "fix A1", "fix B4", etc.

### B1. Empty "+ New rule" disables RSS downloading for every feed

- **Where:** `app/src/main.rs:3279-3299` creates `RuleInput { name: "New rule", enabled: true, ..Default::default() }`; `commands::add_rule` → `apply_rule_input` has no empty-filter check; `rules.rs:147-149` treats empty `feed_ids` as all feeds; `rss.rs:388,418-423` uses any applicable rule and drops the legacy fallback; `rules.rs:330-335` empty rule matches nothing.
- **Scenario:** open RSS Downloader, click `+`, close without filling. From then on every feed that previously downloaded by its own filter (`feed.filter`) downloads nothing, because the empty rule is "applicable" to all feeds and matches nothing.
- **Proposed fix:** exclude `DownloadRule::is_empty_filter()` rules from `applies_to` / `any_rule_matches_due` / `matching_rule_due`, and reject saving a rule with no usable filter (`show` or any simple/advanced/smart field). Either don't persist "New rule" until it has a filter (edit draft), or auto-disable empty rules while still showing them for editing. Keep rules that have only feed scope but no filter invalid.
- **Tests:** empty enabled rule + a legacy-filtered feed (`feed.filter = "Show"`) → matching title still downloads; saving an empty rule returns a `bad_rule` error.

### B2. Episode ranges and cross-season multi-episode titles lose the right episode keys

- **Where:** `app/src/rss.rs:224-286` (`extract_episodes`), `app/src/release.rs:689-720` (`parse`), `app/src/series.rs:292-313` (`evaluate_candidate`).
- **Problems:**
  - `Show S01E01-E04 1080p`: token `S01E01` → `(Some(1),1)`, token `E04` → `(None,4)`; E02/E03 are lost. Rule or series tracks E01 and "E04" with no season → later episodes re-download or are falsely treated as new.
  - `Show S01E01-04 1080p`: second half `04` is not an `E`/`S` token, so only `(Some(1),1)` survives.
  - `Show S01E12 S02E01`: `release::parse` keeps only the first season (`Some(1)`) and a flat `episodes = [12, 1]`; `series.rs` assigns both as `(Some(1), 12)` and `(Some(1), 1)`. Real S01E01 is wrongly considered already downloaded and S02E01 re-downloads.
  - Related: `E01v2` → episode list empty → `Ignore("no-episode")`; `E07.5` → E07.
- **Proposed fix:**
  - Change parsed episode data to a list of `(Option<u32>, u32)` pairs (season-aware) in `ParsedRelease` (keeping `episodes` accessor or adjusting all users).
  - In `extract_episodes`: expand ranges `S01E01-E04` / `S01E01-04` into all consecutive episodes carrying `Some(season)` (cap a sane max range, e.g. 100 episodes, to avoid bad input loops); handle `E01v2` by stripping trailing `v<digit>` before digit check; ignore fractional `.5` as an episode marker.
  - In `series::evaluate_candidate` and `following::mark_already_out`, use each pair's own season instead of overwriting with `parsed.season`.
- **Tests:** exact key lists for `S01E01-E04` → `S01E01..S01E04`; `S01E01-04` same; `S01E12 S02E01` → keys `S01E12`, `S02E01`; `E01v2` recognized; `E07.5` does not become E07. Add one `following` test that later single episodes don't re-download extra keys.

### B3. Pure season packs never download and `BatchPolicy` is dead for real packs

- **Where:** `app/src/rss.rs:253-255` sentinel emitted for `S02`; `release.rs:705-712` filters sentinel leaving `episodes=[]`, `batch=true`; `series.rs:286-288` returns `Ignore("no-episode")` before `profile_allows` (where `BatchPolicy::Skip/Only` lives at `series.rs:253-257`); `rss.rs:423` still counts an owning series as responsible and `Ignore` commits the item as seen.
- **Scenario:** follow show with `BatchPolicy::Only`, feed item `[Group] Show S02 Complete (1080p)` or `Show S02` pack → parsed `batch=true`, `episodes=[]` → `Ignore("no-episode")` forever, even though batches are requested. `BatchPolicy::Only` only ever catches multi-episode files that still list episodes (e.g. `S01E01E02`).
- **Proposed fix:** model a real season pack candidate:
  - When `parsed.batch && parsed.season.is_some() && parsed.episodes.is_empty()`, give it a season-pack key (e.g. `S02PACK`) and evaluate against `BatchPolicy`: `Skip` → Ignore `"batch-skipped"`, `Prefer/Only` → Add `"season-pack"` when that season has no downloaded episodes/pack, Hold/ignore when nothing better; record pack state so later single episodes in that season are recognized as covered and not re-downloaded (or allowed to upgrade according to profile). Document the chosen rule.
  - Keep `BatchPolicy::Only` rejecting single episodes.
- **Tests:** pack evaluation for `Skip` / `Prefer` / `Only`; following a show, a `S02 Complete` pack in `Only` mode produces `Add`; a later `S02E01` single is not downloaded again; `S02E01` single in `Only` mode is rejected.

### B4. Corrupt `queue.json`, `picks.json`, `search_cache.json` ignore `.bak` backups

- **Where:** `app/src/store.rs`: `load_queue` 683-690, `load_cache_map` 722-729, `load_picks` 886-893 return `StoreError::Corrupt` on bad JSON. Unlike settings/feeds/rules/read/tags/stats, they never try `.bak` or heal.
- **Scenario:** crash during write or partial disk error leaves `search_cache.json` invalid; every poll then records `"cache: Corrupt data in ..."` and no feed cache updates until the user manually deletes the file. Corrupt `picks.json` makes `follow` fail; corrupt `queue.json` silently resets manual queue order (load error swallowed via `unwrap_or_default`).
- **Proposed fix:** shared helper (e.g. `load_json_with_backup<T>(path)`) used by all JSON stores: parse main; on failure parse `.bak`; if backup parses, heal main via `write_synced` and return it; if both fail, return `Corrupt` (or empty for derived cache/queue). Keep existing settings/feeds/rules behavior consistent.
- **Tests:** corrupt main + valid `.bak` recovers for each of queue/cache/picks and heals the main file; corrupt both returns empty/error by documented choice.

### B5. HTTP-only proxy leaves tracker announces direct (privacy leak)

- **Where:** `app/src/net.rs:16-130` (`proxy_plan`: HTTP proxy → `peers:false, http:true`), `app/src/peersession.rs:285-289` passes only `peer_proxy_url()` into librqbit `ConnectionOptions.proxy_url`; librqbit's tracker HTTP client reuses that same field (`third-party/rqbit/crates/librqbit/src/session.rs:711-728`). Docs in `net.rs:77-79` say HTTP announces are proxied.
- **Scenario:** Settings proxy `http://127.0.0.1:8080`, route-all off → `RealHttp` (RSS, blocklists) is proxied, but HTTP tracker announces/peer traffic for librqbit go direct; user believes all HTTP traffic is proxied.
- **Proposed fix (fork submodule):** split proxy config in the fork: `ConnectionOptions { proxy_url: Option<String> /* peer TCP, SOCKS only */, http_proxy_url: Option<String> /* reqwest clients, RSS/trackers */, .. }` or a separate `TrackerProxy`; pass `proxy_plan.http_proxy_url()` to reqwest and `proxy_plan.peer_proxy_url()` to peer connections. Push fork commit to a named branch on `PixelAxolotl/rqbit` first, then update PixelTorrent gitlink per `AGENTS.md`.
- **Tests (fork + app):** unit test options builder; live-network ignored test verifying tracker HTTP fetch through a local HTTP proxy and no direct connection. If local proxy harness is too heavy, at least an options-level test.

### B6. Peer caps are only read at add time; changing caps doesn't affect active torrents

- **Where:** `app/src/engine.rs:767-785` (`rebalance` calls `backend.set_peer_limit`); `app/src/peersession.rs:639-643` only stores in `limits` map; read at `add_with_source` (`:464-467,512`); librqbit `peer_limit` consumed only when creating torrent (`session.rs:825,1388`).
- **Scenario:** defaults 50 per torrent / 200 total / 5 active → 250 peers can be live. Lower caps in Settings; existing torrents keep old peer limits until removed/re-added/restarted. `Engine::rebalance` is meant to enforce caps immediately, so behavior contradicts UI.
- **Proposed fix (fork or engine):** fork: expose a resize method on the per-torrent peer semaphore (`ManagedTorrent`/peer state) and call it from `set_peer_limit`; then `rebalance` works live. Fallback without fork: remove/re-add active torrents when limit changes (poor UX, re-hash). Prefer fork.
- **Tests:** engine test asserting backend received updated limits for active handles and fake backend records/asserts call; fork runtime test lowering limit actually reduces accepted peers (optional heavy).

### B7. Lifetime statistics double-count bytes already on disk when restored/imported jobs start

- **Where:** `app/src/stats.rs:102-149` (`StatsTracker::observe`: baseline only first snapshot globally; a job first seen later gets `downloaded_bytes += now.downloaded`), restored jobs `engine.rs:1733` start with `TorrentStats::default()` and `downloaded_total` from resume; import jobs with complete data similar.
- **Scenario:** job paused at 9 GB/10 GB before close. On restart it is restored with no handle (0 bytes stats); later resumed/admitted, backend reports 9 GB downloaded → StatsTracker sees new job with 9 GB and credits +9 GB lifetime downloaded + session downloaded. qBittorrent import of complete files also jumps lifetime stats. A fresh download that completes normally should credit; existing bytes should not.
- **Proposed fix:** track a per-job baseline: on first observation of a job, credit nothing (record its current downloaded/uploaded bytes as baseline) unless it was created fresh this session; or carry `downloaded_total` into the snapshot and compare per-job against persisted engine total. For qB imports and restored jobs, explicit "seed baseline" from on-disk progress (e.g. `h.total_bytes * progress` or hash-checked bytes). Session bytes for resumed jobs should also start from zero for this session. Add fields to `Job` snapshot if needed (`downloaded_session_start`).
- **Tests:** simulate two `observe` snapshots: first job unseen baseline skipped; add restored job showing 9 GB after resume → no lifetime credit; fresh job downloaded 1 GB → +1 GB; complete import → no credit.

### B8. Unsaved Settings edits are overwritten by periodic refresh

- **Where:** `app/src/main.rs:2425-2497` `refresh()` re-sets every Settings UI property from store; called after every poll (`:4670-4676`), speed preset/toggle (`:3797`), job actions, and after Save (`:3750`).
- **Scenario:** edit Advanced proxy or listen port; wait for poll (default 300 s, min 60 s) or toggle speed mode; fields snap back to stored values with no warning before Save. Clicks Save afterwards save old values.
- **Proposed fix:** split `refresh()`: remove the `store.load_settings()` settings-form assignment block from `refresh()`. Add `push_settings_to_ui(window, &settings)` called at startup (after window creation) and after successful `apply_settings` (and when opening Settings overlay if needed). Keep dynamic labels (`caps_text`, `speed_reduced`) updated separately where mode changes. Ensure speed preset dialog explicitly refreshes its editable fields on open/save.
- **Tests:** existing UI view tests plus a small helper test if logic moved into library; manually reproduce poll while editing → fields preserved.

### B9. "Default save path" is still overridden by old `last_used_dir`

- **Where:** `app/src/commands.rs:98-105` `resolve_save_dir` checks override, then `settings.last_used_dir`, then `settings.save_path`; manual adds record `last_used_dir` (`main.rs:1239,1656-1659`). Automated feed/rule downloads call `resolve_save_dir` (`main.rs:4457,4531,4588,4622`); dialog prefill uses it at `1218,1386`.
- **Scenario:** add one manual torrent to `D:\old` (sets `last_used_dir`). Later change Settings "Default save path" to `E:\new`, save. New RSS downloads/auto rules and dialog prefill still go to `D:\old`.
- **Proposed fix:** either clear `last_used_dir` in `apply_settings` when `save_path` changes, and/or split directory selection: `resolve_save_dir(settings, override)` = override → `save_path` (automated/manual commits default), `dialog_start_dir(settings)` = `last_used_dir` → `save_path` only for prefilling the Add dialog. Preferred: split helper; keep `last_used_dir` as convenience only.
- **Tests:** `resolve_save_dir` unit tests for override/save_path/last_used_dir; scenario test that changing save_path changes automated target.

### B10. Blocklist settings disagree with what actually runs

- **Where:**
  - Startup `app/src/main.rs:2760`: `blocklist_active = settings.blocklist_enabled || !settings.blocklist_url.trim().is_empty()`.
  - Save validation `app/src/commands.rs:1542-1548`: when blocklist enabled and URL field empty, `blocklist_path` must be an existing local file, even though `blocklist::prepare` accepts `http(s)://` in the path field and DOCS recommends it.
- **Scenarios:**
  - Uncheck "Block addresses from a blocklist", leave web URL, Save, restart → blocklist still prepared (`prepare(true, ...)`), peers still blocked; if network fetch fails, fail-closed deny-all though user asked off.
  - Enable blocklist, paste `https://example.com/list.txt` into "Blocklist file (optional)" with URL field empty, Save → `blocklist_path: file not found`; nothing saved.
- **Proposed fix:** make active = `settings.blocklist_enabled` only (add one-time migration for old URL-only installs if needed: default enabled was probably implicit; document). In save validation, if path starts `http://`/`https://`, validate URL has host instead of requiring local file metadata, matching `blocklist::prepare`; clarify precedence: URL field vs URL in path field (one should win; DOCS says).
- **Tests:** validation accepts URL in file field and rejects malformed URL; disabled blocklist with leftover URL produces `blocklist_path=None`; enabled blocklist with URL in either field works.

### B11. Tracker list URL change doesn't take effect for up to 24 h and isn't validated

- **Where:** `app/src/commands.rs:347` saves `tracker_list_url` only; worker fetches tracker list only when stale (`app/src/trackers.rs:46-55,11-13`; `main.rs:4257-4270`); `trackers_updated_at`/`trackers_retry_at` never reset; no URL validation.
- **Scenario:** replace default list URL in Advanced, Save, expect immediate refresh; app keeps old list until 24 h stale; invalid/empty string saved silently causes fetch errors/backoff loops.
- **Proposed fix:** in `apply_settings`, if `tracker_list_url` changed, set `trackers_updated_at = 0` and `trackers_retry_at = 0`; validate non-empty `http(s)` URL with host (or allow empty to restore default if designed). Fix DOCS if needed.
- **Tests:** apply_settings resets stamps when URL changes and leaves them when unchanged; invalid tracker URL returns `bad_settings` or falls back as documented.

### B12. Speed caps: "KiB/s" labels but ×1000 math; other Settings polish

- **Where:** labels `main.slint:4429,4444,4471,4486` and speed popup `5252-5294` say KiB/s; `peersession.rs:579-587` `saturating_mul(1000)`, `fmt_limit_kbps` `main.rs:729-734` also /1000. Setting 1024 limits ~976.6 KiB/s (1,024,000 B/s vs intended 1,048,576 B/s).
- **Proposed fix:** use `saturating_mul(1024)` in `apply_caps` and format/parse consistently (or relabel everywhere to KB/s). Keep caps display consistent with what user typed.
- **Tests:** unit test for limit conversion; UI text check.
- **Related Settings polish (group here):**
  - C7 labels/docs: Blocklist file missing `*` (`main.slint:4744`), Speed header "Changes apply as soon as you save" only true for active mode (`:4421`), tracker interval "new downloads only" (`:4698`), DOCS tracker default vs actual URL (`store.rs:199-200,287-289`), `fmt_bytes` uses 1024 but "kB" (`stats.rs:174-187`).
  - C8 validation errors use field-code names (`poll_secs`, `per_torrent_cap`, etc.); map to human labels and/or highlight field. Not a behavior bug but makes errors actionable.
  - C9 speed popup closes on "Save presets" even if save fails (`main.slint:5322-5327`, callback returns no result); return success bool and close only on success, preserving typed values on error.

### B13. RSS Downloader rule editor / matching bugs (three related defects)

- **Where/symptoms:**
  1. **Facet ticks leak across rules** (`main.rs:2266-2285`, `2289-2324`, `3428-3443`, `2383-2412`): opening rule B keeps facet checkboxes ticked from rule A because `load_dl_editor` never re-seeds ticks from B's fields; toggling any facet rewrites B's resolution/video/audio/source/group text from all checked rows. Example: A has WEBRip; open B whose source text is BluRay (WEBRip still ticked in grid); toggle any facet → B source becomes WEBRip and gets saved.
  2. **Feed scope inverted at extremes** (`rules.rs:147-149`, `main.rs:2318`, `2191-2198`): empty `feed_ids` means all feeds. UI shows all feeds checked when list is empty. Unchecking all and saving stores `[]` → rule applies to ALL feeds. Saving with all feeds checked stores explicit ids → future new feeds silently excluded. Zero checked should be invalid (or explicit "none"); all-checked should store `[]` canonical "all".
  3. **`ignore_days` bypassed within one poll** (`main.rs:4374-4387` snapshot, `4445-4447` `rule_for`, `4449-4495` loop, `4481-4493` stored update): cooldown is updated only in the stored copy after a successful legacy download, not in the local immutable `rules`; several matching titles in one poll all download despite `ignore_days`. The series-owned Add path never records rule cooldown at all (`4452-4577`).
- **Proposed fixes:**
  - On rule load/new, rebuild facet rows seeding `checked` from the loaded rule's simple facets (`resolution/video_codec/audio_codec/source/group` split by comma) rather than previous UI state; only preserve ticks when toggling a feed scope within the same rule.
  - Reject zero checked feed rows on save (e.g. error "select at least one feed, or use All feeds"); when every current feed is checked, store empty `feed_ids` (and treat empty as All, display all checked). Note: rules that intentionally pin a subset must stay explicit; only canonicalize when all checked.
  - Maintain a `fired_rules` set during the tick's download loop, checked by `rule_for` alongside `rule_due`, and update both local rules and store once a matching item is accepted; apply cooldown bookkeeping on series-owned downloads too (where a rule matched the release) so `ignore_days` works with followed shows.
- **Tests:** rule editor state helper tests; `apply_rule_input` rejects zero feeds; all-checked canonicalizes to empty; engine-simulated poll with `ignore_days=7` and 3 matching titles adds only one; series path updates cooldown.

### B14. Pause/resume state of queued jobs is lost on crash/kill

- **Where:** `app/src/engine.rs:1013-1025` (`pause` on `Queued` skips `save_job_resume` if no handle); `:1044-1048` (`resume` skips save if no handle); `save_job_resume` 938-945 supports no handle via `backend.source_data`; state only persisted every 60 s (`main.rs:4245-4251`) or clean close.
- **Scenario:** pause a queued job (no handle yet), kill/force-close app within 60 s → resume file still says unpaused; next start resumes/downloading. Same for resuming error/paused queued job then crash.
- **Proposed fix:** remove `has_handle`/`job.handle.is_some()` conditions and always call `save_job_resume` after any state flip in pause/resume (it already falls back to source bytes when no handle). Guard errors so state change still reported appropriately.
- **Tests:** fake backend without handle: pause queued → resume file written with `paused: true`; resume → false.

### B15. qBittorrent import can import files that went missing after preview; scan holds locks

- **Where:** `commands.rs:1799-1805` `qb_selection` filters incomplete rows at preview/Run click; `qb_import_execute` 1896-1940 re-scans and filters only by selected hashes/infohash, never re-checks `qb_incomplete`; preview/Run invoked with engine+store locks held (`main.rs:2578-2584`, `2662-2675`) and `scan_backup_dir` reads all `.torrent`/fastresume files synchronously (`qbimport.rs:520-528`).
- **Scenario:** untick "include missing", press Run; between preview and Run a file is deleted/shortened; re-scan now shows incomplete but import proceeds (librqbit will download missing pieces, not "skip"). Also large qBittorrent libraries block UI/worker while holding both locks.
- **Proposed fix:** pass `include_incomplete: bool` into `qb_import_execute`; after re-scan, if `!include_incomplete && qb_incomplete(&plan)` skip it and add summary problem; UI wording. Move scan work (file reads/parsing) outside engine/store locks: take snapshots needed (known hashes, save_path), scan in a worker thread or before locking, then lock only to add jobs.
- **Tests:** qB import execute test: preview clean then file removed before execute with include_incomplete=false → skipped, not added; lock-independence is structural (can add test with a fake slow scan if practical).

### B16. Destructive actions have no confirmation

- **Where:** Delete data button `app/ui/main.slint:1681-1686` → `main.rs:2932-2935` immediately deletes files; Remove job/feed/rule similarly one click (`main.slint` buttons reported around `1679, 2716-2722, 3528`; verify each during implementation).
- **Scenario:** accidental click on "Delete data" immediately removes downloaded files (engine only removes directories it created and checks containment, but still irreversible).
- **Proposed fix:** at minimum, two-step inline confirmation for "Delete data" (first click changes label to "Confirm delete data" with cancel/auto-reset after a few seconds); optionally require confirmation for Remove job with data and remove rule/feed if they delete user config. No modal framework needed; a small Slint state property.
- **Tests:** manual/UI; keep deletion command behavior covered by existing tests.

### B17. Low-severity parser / polish / hardening bundle

Grouped so the top list stays readable; each is a concrete code change with a test:

- **A3 CRC `[E1234567]` parsed as episode 1234567:** `rss.rs:258-266` E-branch accepts any length; cap E-number length to 4 digits (or bound by sane episode max) so CRC tokens aren't episodes. Test `[E1234567]` CRC ignored, `E1234` still works.
- **A4 `07v2` re-release not recognized:** dash scan `rss.rs:272-282` only digits; strip trailing `v<digit>` before digit check and treat `^\d{1,4}V\d$` as metadata in `release::metadata_token`. Test `Show - 07v2` → episode 7 + title clean.
- **A5 show name ending in tag word:** `Yowaki Max - 11` becomes title `Yowaki` because `MAX` is a service tag stripped as trailing metadata (`release.rs:227,738`); stop stripping service/quality tags that precede a removed `- NN` marker (or preserve tokens before episode marker). Test title stays `Yowaki Max`.
- **4-digit absolute episodes in rules:** `extract_episodes` dash scan allows only 1..=3 digits (`rss.rs:275`) while `release::parse` handles `One Piece - 1150` via `trailing_absolute`; rule episode filters miss 4-digit absolute episodes. Decide bound (e.g. 1..=4 with sane max) and test both paths agree.
- **Caps hardening:** `EngineCaps::from` / `rebalance` (`engine.rs:170-177,779`) should clamp `per_torrent`, `total`, `max_active` to valid ranges (>=1, total>=per_torrent, respecting UI limits) so hand-edited/corrupt `settings.json` cannot stall admission (`max_active=0`) or produce zero-peer torrents. Test deserialized bad settings still admits.
- **Title edge `"The 100 S01E01"` → `"The"`** (`release.rs:747-749,892-903`): avoid stripping the show-name number before season marker; add regression test.
- **`fmt_bytes` unit naming** (`stats.rs:174-187`): use KiB/MiB/GiB if 1024-based or divide by 1000; low cosmetic.

### B18. Organizer is implemented but not wired; latent defects if wired later

- **Where:** `app/src/organize.rs`, `app/src/library.rs` — no production callers (grep shows only module itself and `tests/organize.rs`); `docs/designs/pixeltorrent.md:30,69` and older plan say post-download hook pending. `organize.rs` already has no-overwrite hardlink/copy logic and tests.
- **Latent issues reported by the audit:**
  - Re-running organize on an already organized file chooses `name (2).ext` instead of adopting/no-op (`organize.rs:215-224`).
  - `copy_new` publishes by `fs::hard_link` (`:319`), so Copy mode fails on FAT/exFAT/network shares that don't support hardlinks; only cross-device hardlink error falls back to copy (`is_cross_device_error`).
  - Windows `ERROR_NOT_SUPPORTED` for hardlink is not treated as a fallback trigger.
- **Decision needed:** Do you want post-download organizing (Off/Copy/Hardlink + template) wired now as part of this batch? It is a feature gap, not a regression; docs list it as pending. Recommended: finish core bug fixes first, then a separate slice to wire organizer + fix the three defects + tests. If you want it now, add settings fields and call after download completion in a later phase of this plan.

---

## Part C — Implementation phases and checklist

Do not start code edits until you approve this plan and the decisions below.

### Phase 0 — Baseline (done)

- [x] Run `cargo test` from `app/` (all green).
- [x] Reproduce SubsPlease flow on real feed with throwaway probe; reproduce existing-file failure with real librqbit; remove temp repo test; confirm clean git tree.

### Phase 1 — User-blocking fixes

- [ ] **A1** Fix `extract_episodes` season-tagged titles (`S2 - NN`) + tests with real titles + follow/poll test. Apply A1b recovery decision.
- [ ] **A2** Adopt existing files on normal add (`peersession.rs` overwrite=true or guarded adopt per decision) + cleanup partial files + tests against real librqbit path (session-less engine fake + real PeerSession test) + folder collision guard.
- [ ] **A3** Add `tip` to `PtInput`/`PtCheck` with Slint `Tooltip`; annotate all Settings fields; mirror accessible-description; build; manual hover check including ScrollView edges.

### Phase 2 — Core correctness (high impact)

- [ ] **B1** Empty rule cannot hijack feeds; reject empty filter save; add tests.
- [ ] **B2/B3** Episode model refactor (`Vec<(Option<u32>,u32)>`, range expansion, season-aware keys) and season-pack candidate + `BatchPolicy` behavior; tests listed in B2/B3.
- [ ] **B4** Backup recovery helper for queue/cache/picks; tests.
- [ ] **B7** Lifetime stats per-job / restored-import baseline; tests.
- [ ] **B8/B9** Settings form no longer reset by refresh; save-path precedence split; tests/manual check.

### Phase 3 — Network, engine and rules

- [ ] **B5** Fork: separate HTTP proxy for reqwest/announces vs SOCKS peer transport; push fork branch; update gitlink; tests.
- [ ] **B6** Fork: live peer-limit resize; wire `set_peer_limit`; tests.
- [ ] **B10/B11** Blocklist active/enable + URL file field; tracker URL reset/validation; tests.
- [ ] **B12** Speed unit ×1024 or relabel + label/docs/error text/ speed popup success bool; tests.
- [ ] **B13** Facet tick seeding on rule load; feed-scope validation/canonicalization; `ignore_days` single-poll + series cooldown; tests.
- [ ] **B14** Persist pause/resume for queued jobs; test.
- [ ] **B15** qB import recheck incomplete on execute; move scan IO outside locks; tests.
- [ ] **B16** Inline confirmation for Delete data (and other destructive actions as decided); manual check.

### Phase 4 — Low severity / polish / docs

- [ ] **B17** CRC-E length cap, `07v2`, `Yowaki Max`, 4-digit rule episodes, caps clamping, "The 100" title, `fmt_bytes` naming — each with a unit test.
- [ ] **B18** Decide organizer scope; if approved wire post-download organize and fix repeat/hardlink fallback defects; update docs/design pending status.
- [ ] Update docs (`README.md`, `DOCS.md`, `docs/designs/pixeltorrent.md`) where behavior or defaults changed (blocklist, speed units, pending features, tracker URL default).
- [ ] Final verification: `cargo fmt --check`, `cargo clippy --all-targets`, `cargo test`; manual smoke run of app (RSS add/Update all/follow, existing-file add, Settings hover, qB import, delete confirm).

---

## Decisions needed from you before coding

1. **Organizer scope (B18):** wire `organize.rs` now (adds new settings/behavior) or defer and keep docs marked pending? Recommendation: defer; fix bugs first.
2. **Existing-file adoption policy (A2):** always pass `overwrite=true` for normal adds (qBittorrent-like adopt/hash-check, may overwrite mismatched files) vs. only enable when the target belongs to this torrent / guard same-name folder collisions. Recommendation: adopt always + guard folder collisions.
3. **Previously ignored episodes after A1 fix (A1b):** leave as recovery docs (remove/re-add feed or download from All items cache) vs. auto-unstage `no-episode` ignores (retry loop risk for genuine non-episode items). Recommendation: docs only, no retry loop.
4. **Fork changes (B5, B6):** OK to commit/push two commits to `third-party/rqbit` fork (named branches) and update the submodule gitlink? They are needed for true live caps and full HTTP proxy coverage.
5. **Blocklist legacy migration (B10):** make `blocklist_enabled` the only switch; for old settings with URL and enabled=false, do we force enable once or simply turn off? Recommendation: off; document.
6. **qBittorrent import None selection:** keep as is (all selected); ensure `include_incomplete` flag is passed correctly.

## Not checked yet / risks

- No GUI launch during audit: hover tooltip rendering, Slint layout, actual click flows, visual edge clipping unverified.
- Real complete torrent download from a SubsPlease magnet not run; parser/follow/poll logic was verified via probe against real feed and lib functions.
- HTTP tracker proxy leak and live peer cap behavior verified by code trace + fork source; runtime network test requires fork changes.
- GeoIP decode file behavior, multi-instance store locking, fork runtime under 20 concurrent checks not tested.
- Some low-priority findings mentioned by the feature auditor were not re-read line-by-line: duplicate-rule rename/cooldown inheritance, NAT-PMP port 0, blocklist URL-over-file precedence; will confirm during B10/B11.
- Organizer defects are latent until B18 is wired.

## How to verify a finding yourself

From `app/` (PowerShell):

```powershell
# baseline
& "$env:USERPROFILE\.cargo\bin\cargo.exe" test
# targeted suites later, e.g.
& "$env:USERPROFILE\.cargo\bin\cargo.exe" test --test rss_matches
& "$env:USERPROFILE\.cargo\bin\cargo.exe" test --test following
& "$env:USERPROFILE\.cargo\bin\cargo.exe" test --test series_poll
& "$env:USERPROFILE\.cargo\bin\cargo.exe" test --test organize
```

Fastest manual repros after build:

- **A1:** follow any show whose title ends in `S2` on a `https://subsplease.org/rss/?r=1080` feed; see "No episodes in this feed", no new download for `Show S2 - NN`.
- **A2:** create file at expected output path (e.g. add same magnet twice with data present, or put a file in `<save_path>/<Name>/<file>`), add torrent; job goes Error `"The file exists. (os error 80)"`; Retry fails; after restart it works.
- **A3:** open Settings, hover fields such as proxy URL or listen port; no hover text appears.
- **B1:** click `+` in RSS Downloader, close; old filter-feed stops downloading.
- **B8:** type in Settings fields, press Update all/wait for poll; values revert.
