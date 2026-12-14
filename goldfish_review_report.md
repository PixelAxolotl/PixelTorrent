# Goldfish Annotated Review Report

Status: resolved — Round 3 (Stage 7 R2 findings, all 7 accepted and applied; re-verified against TargetFile lines 11, 15, 17, 32, 54, 60, 62, 76-78, 84-85)

**Target:** `C:\Users\thorz\OneDrive\Desktop\PixelTorrent\docs\designs\pixeltorrent.md` (`86..187`)

## Prioritized Findings & AI Suggestions

### Issue 1 [readiness-codebase] - Severity: Blocker
*   **Affected Scope:** Lines 88-90, engine, rss, store, commands, main.ts (DetailedRange API)
*   **Discrepancy Description:** No shared data shapes. `list_jobs`, `save_settings`, `add_feed` name fields only. Job id type open. Frontend and backend will diverge.
*   **Rationale:** Zero-Decision Rule fail. Every file invents its own shape without Job, Settings, and Feed structs.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Blocks all 17 files. Fix lives in DetailedRange, so no design-range weeds.
*   ***Proposed Edit:***
    *   Location: after line 90, new `### Data shapes` block
    *   Change: add `Job { id: String (info-hash hex), name: String, size_bytes: u64, progress: f32, down_speed: u64, up_speed: u64, peers: u32, eta_secs: Option<u64>, state: queued|active|paused|done|error, error: Option<String> }`, `Settings { per_torrent_cap: u32 default 50, total_cap: u32 default 200, max_active: u32 default 5, save_path: String, poll_secs: u64 default 300 }`, `Feed { id: String, url: String, filter: String, last_seen: Option<String> }`, plus one JSON example per struct.

### Issue 2 [readiness-codebase] - Severity: Blocker
*   **Affected Scope:** Lines 94-97 Cargo, 104-107 build.rs, engine 114-118 (DetailedRange deps)
*   **Discrepancy Description:** No crate names or versions. "rss crate" and "libtorrent link crate" force implementer to pick binding, RSS parser, tokio features, and Tauri v1 vs v2.
*   **Rationale:** Standard bars leaving dependency choice to implementer.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Needs exact pins. Values below are concrete and author can adjust in gate.
*   ***Proposed Edit:***
    *   Location: `src-tauri/Cargo.toml` entry lines 94-97
    *   Change: pin `tauri 2`, `tokio { version 1, features [macros, rt-multi-thread, sync, time] }`, `serde 1 with derive`, `serde_json 1`, `feed-rs 2`, and libtorrent bind `librqbit 3` as managed Rust core with no C++ toolchain; drop `build.rs` C++ lookup, keep `build.rs` only for `tauri-build`. If author keeps C++ libtorrent, replace with `libtorrent-sys 2` plus vcpkg source and link name `torrent-rasterbar`.

### Issue 3 [readiness] - Severity: Blocker
*   **Affected Scope:** Lines 109-112 main.rs, engine, rss, store, commands (DetailedRange threads)
*   **Discrepancy Description:** "Start engine and RSS loop" says nothing about tasks, shared state, or lock order.
*   **Rationale:** Implementer must design thread-safety.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Small text, big ambiguity.
*   ***Proposed Edit:***
    *   Location: main.rs entry lines 109-112
    *   Change: state held in `tauri::State<AppState>` where `AppState { engine: tokio::sync::Mutex<Engine>, store: tokio::sync::Mutex<Store> }`; spawn two tokio tasks at startup (engine event loop, rss poll loop); all store writes go through store task via channel; lock order store then engine, never reverse.

### Issue 4 [readiness-codebase] - Severity: Blocker
*   **Affected Scope:** Lines 114-117 engine.rs, Q1 line 44, limits line 70 (DetailedRange caps)
*   **Discrepancy Description:** No cap numbers, queue rule, pause vs remove meaning, resume key, or close-time save order.
*   **Rationale:** Engine is the main-goal part and cannot be coded without numbers.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Use Stage 5 defaults so tests can size.
*   ***Proposed Edit:***
    *   Location: engine.rs entry lines 114-117
    *   Change: defaults per-torrent 50, total 200, max active 5, queue FIFO, paused excluded from active count, RSS adds go through same queue, pause keeps data and peers stopped, remove deletes data only when flag true plus resume file, resume keyed by info-hash hex, save on pause and on graceful close in that order.

### Issue 5 [readiness-codebase] - Severity: Blocker
*   **Affected Scope:** Lines 124-127 store.rs, line 68 state on disk, Q3 (DetailedRange store)
*   **Discrepancy Description:** No dirs, schemas, atomic-write rule, corrupt-file rule, or folder list.
*   **Rationale:** Two implementers pick two layouts.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Closes Q3 for v1.
*   ***Proposed Edit:***
    *   Location: store.rs entry lines 124-127
    *   Change: dir `%APPDATA%/pixeltorrent/` on Windows v1 (Tauri app-data dir), files `settings.json`, `rss.json`, `resumes/<infohash>.json`; write via tmp plus rename; corrupt JSON means error and keep backup, never silent reset; create dirs on first run.

### Issue 6 [readiness-codebase] - Severity: Blocker
*   **Affected Scope:** Lines 90, 129-132 commands.rs (DetailedRange commands)
*   **Discrepancy Description:** No Rust signatures, magnet check rule, or error shape the UI parses. Remove path and resume cleanup open.
*   **Rationale:** Frontend-backend binding cannot be written.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Signatures are cheap text.
*   ***Proposed Edit:***
    *   Location: commands.rs entry lines 129-132 plus line 90 list
    *   Change: `async fn add_magnet(link: String, state: State<AppState>) -> Result<String, CmdError>` where magnet must start with `magnet:?xt=`, `.torrent` path must end in `.torrent`, feed url must parse as http or https; `CmdError { code: String, message: String }`; remove deletes save path only when flag true and always deletes resume file.

### Issue 7 [readiness-codebase] - Severity: Major
*   **Affected Scope:** Lines 99-107 tauri.conf and build.rs, 159-162 package.json (DetailedRange configs)
*   **Discrepancy Description:** Window size, app id, bundle targets, frontend scripts, and toolchain versions missing. Build lib source and link name missing.
*   **Rationale:** Setup-clarity goal stated but not actionable.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Copy-paste values unblock setup.
*   ***Proposed Edit:***
    *   Location: entries lines 99-107 and 159-162
    *   Change: `productName pixeltorrent`, id `com.pixeltorrent.app`, window 1100x700, `frontendDist ../src`, Windows bundle only for v1; scripts `dev`, `build`, `check`; pin Node 22, TypeScript 5, Tauri CLI 2; build.rs only runs `tauri-build`, no C++ lookup when managed core is used.

### Issue 8 [readiness-codebase] - Severity: Major
*   **Affected Scope:** Lines 119-122 rss.rs, test 164-167 (DetailedRange RSS)
*   **Discrepancy Description:** Case rule, trim rule, empty-filter rule, dedupe key, last-seen vs seen-set conflict, and poll failure path open.
*   **Rationale:** Tests cannot be written without input and expected pairs.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. One-line rules plus pairs close it.
*   ***Proposed Edit:***
    *   Location: rss.rs entry lines 119-122 and rss test lines 164-167
    *   Change: substring match case-insensitive after trim, empty filter matches nothing, dedupe by info-hash set plus feed last-seen pointer, restart reloads set from disk, fetch fail keeps old state and surfaces row error with no backoff in v1; tests: match, no-match, dupe skip, bad feed, restart reload.

### Issue 9 [readiness] - Severity: Major
*   **Affected Scope:** Lines 139-157 main.ts, downloads.ts, rss.ts, styles.css (DetailedRange UI)
*   **Discrepancy Description:** No function names, poll-error path, formatter rules, or DOM and event wiring.
*   **Rationale:** View work left to implementer.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Small contract text.
*   ***Proposed Edit:***
    *   Location: UI entries lines 139-157
    *   Change: `renderJobs(jobs)`, `renderFeeds(feeds)`, poll `list_jobs` each second with skip-overlap and row error on fail, bytes base 1024 with one decimal, ETA hidden when speed is 0, progress 0-100 one decimal.

### Issue 10 [readiness-codebase] - Severity: Major
*   **Affected Scope:** Lines 92-178 whole plan, 179-185 verification (DetailedRange phases)
*   **Discrepancy Description:** Flat 17-file list. No buildable steps, no order, no per-phase gate. Fake session needs a design never given. Tests list commands but no assertions.
*   **Rationale:** Direct phasing rule fail.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Order is cheap and unblocks first build.
*   ***Proposed Edit:***
    *   Location: before `### Target Files`, new `### Phases` block
    *   Change: Phase 1 store plus schemas and round-trip tests, Phase 2 engine with fake session trait plus cap tests, Phase 3 commands plus validation tests, Phase 4 RSS plus match tests, Phase 5 UI plus bundle; each phase ends with `cargo test` and `npm run build` green; add store, command-validation, and error-path tests plus E2E pass limits (caps reached, resume works, no silent failures).

### Issue 11 [style] - Severity: Major
*   **Affected Scope:** Line 88 "lightweight and fast" (DetailedRange shell)
*   **Discrepancy Description:** Relative perf claim with no metric or baseline.
*   **Rationale:** Outruns proof.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. One-line calibrate.
*   ***Proposed Edit:***
    *   Location: line 88
    *   Change: "Shell: Tauri plus managed Rust torrent core (author choice; no bundled browser runtime)."

### Issue 12 [style] - Severity: Nit
*   **Affected Scope:** Lines 88, 107, 132, 156-157, 167, 172 (DetailedRange wording)
*   **Discrepancy Description:** Double author-choice aside, "clear" without rule, "Basic", "for speed", "no net" and "No real peers".
*   **Rationale:** Noise only, no behavior change.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid and trivial. Worth the small churn.
*   ***Proposed Edit:***
    *   Location: same lines
    *   Change: keep one author-choice phrase, "fail build with message naming missing lib and install step", "return errors naming bad field", drop "Basic", "use default system font; no webfont download", "no network access", "no live peers".

## Round 2 — Re-audit findings (DetailedRange 86..206)

Round 1 items 1-12 applied and verified closed except where noted. New gaps below, all PROPOSE FIX, no contests.

### R2-1 [readiness-codebase] - Severity: Blocker
*   **Affected Scope:** Feed struct line 98, rss line 141, commands line 151
*   **Discrepancy Description:** Feed id derivation open (hash of url, counter, other), stability across restarts open, remove_feed and rss.json keying open. last_seen string stores what (GUID, link, date) and which structure rules dedupe open.
*   **Rationale:** Implementer must invent identity and pointer scheme.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Small text, blocks RSS and store interop.
*   ***Proposed Edit:***
    *   Location: Data shapes Feed line plus rss.rs entry
    *   Change: Feed id is hex of FNV-1a hash of the feed url, stable across restarts, used as rss.json key and remove_feed arg. last_seen stores the feed item GUID (fallback: link URL); dedupe authoritative store is the info-hash set, last_seen is display plus resume hint only.

### R2-2 [readiness-codebase] - Severity: Blocker
*   **Affected Scope:** commands line 151, CmdError line 99
*   **Discrepancy Description:** pause, resume, remove, remove_feed list no return type. list_jobs and get_settings list no failure mode though store_fail exists. bad_settings bounds open: caps zero legal, total below per-torrent, empty save_path, poll_secs zero. remove not_found vs idempotent open.
*   **Rationale:** Frontend-backend binding cannot be written.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Signatures are cheap text.
*   ***Proposed Edit:***
    *   Location: commands.rs entry plus Data shapes CmdError
    *   Change: every command returns `Result<T, CmdError>` — pause/resume/remove/remove_feed return `Result<(), CmdError>`, list_jobs `Result<Vec<Job>, CmdError>`, get_settings `Result<Settings, CmdError>`. Bounds: caps 1-1000, total_cap >= per_torrent_cap, max_active 1-50, save_path non-empty (created if missing), poll_secs 60-86400. remove and pause on missing id return not_found. Map each code: bad_magnet/bad_file/bad_url on add paths, bad_settings on out-of-range save, not_found on unknown id, store_fail on disk errors.

### R2-3 [readiness] - Severity: Major
*   **Affected Scope:** main.rs entry (store task vs mutex)
*   **Discrepancy Description:** Two designs in one sentence: shared async mutexes with lock order plus all writes through store task. No channel or message type defined.
*   **Rationale:** Implementer must pick the concurrency design.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. One sentence resolves it.
*   ***Proposed Edit:***
    *   Location: main.rs entry
    *   Change: drop the store-task sentence. Commands lock `Mutex<Store>` directly with order store then engine, never reverse. No channel, no message type.

### R2-4 [readiness] - Severity: Major
*   **Affected Scope:** rss entry (link to info-hash)
*   **Discrepancy Description:** Dedupe needs info-hash but RSS gives titles and links. No rule for magnet urn parse, torrent URL fetch and hash, or non-magnet links. Failure mapping to bad_url vs row error open.
*   **Rationale:** RSS-to-engine handoff cannot be coded.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. One rule plus fallback.
*   ***Proposed Edit:***
    *   Location: rss.rs entry
    *   Change: accepted forms are magnet links and `.torrent` URLs only. Magnet: parse `xt=urn:btih:` for info-hash. Torrent URL: fetch (10s timeout, 1MB cap) and hash metadata. Anything else is skipped with a row error, never blocks the feed.

### R2-5 [readiness] - Severity: Major
*   **Affected Scope:** index.html, main.ts, downloads.ts, rss.ts entries
*   **Discrepancy Description:** Zero element ids listed though ids must match. renderJobs and renderFeeds lack types and targets. delete_data flag has no UI source. Empty, loading, and error-clear states open.
*   **Rationale:** View work left to implementer.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Small contract text.
*   ***Proposed Edit:***
    *   Location: UI entries
    *   Change: ids `add-input`, `add-btn`, `job-list`, `feed-list`, `feed-url`, `feed-filter`, `settings-form`. `renderJobs(jobs: Job[])` into job-list, `renderFeeds(feeds: Feed[])` into feed-list. delete_data comes from a per-row confirm checkbox (unchecked default). Empty lists render one placeholder row. Loading shows a spinner row. Poll fail shows row error, cleared on next success.

### R2-6 [readiness-codebase] - Severity: Major
*   **Affected Scope:** phases, verification plan, tauri.conf, package.json, store tests
*   **Discrepancy Description:** Phases lack file mapping. Verification requires store round-trip and command validation tests but Target Files lists only rss_match and engine_caps. frontendDist points at source `../src` while build runs TypeScript output. Capability names, settings ranges, and script bodies open.
*   **Rationale:** Implementer guesses layout, dist path, and perms.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Mapping and values unblock setup.
*   ***Proposed Edit:***
    *   Location: Phases block, Target Files, Verification Plan, tauri.conf and package entries
    *   Change: Phase 1 files store.rs plus tests/store_roundtrip.rs. Phase 2 engine.rs plus tests/engine_caps.rs. Phase 3 commands.rs plus tests/commands_validate.rs. Phase 4 rss.rs plus tests/rss_match.rs. Phase 5 UI plus bundle. Build outputs to `../dist`, frontendDist `../dist`, dev serves `../src`. Scripts: `dev` runs tauri dev, `build` runs tsc plus tauri build, `check` runs tsc --noEmit. Capabilities: fs read/write scoped to save-path and app-data dir, dialog for add-file picker. Test overrides: caps injected via constructor args, small values in tests only.

### R2-7 [style] - Severity: Nit
*   **Affected Scope:** lines 116, 203-204, 96, 109 (wording)
*   **Discrepancy Description:** "small caps" wrong (defaults 50/200), "dupe" jargon, "Pass limits" wrong term with unsized jobs and unmeasurable claims, progress phrasing imprecise, "green" CI slang.
*   **Rationale:** Noise only, no behavior change.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid and trivial.
*   ***Proposed Edit:***
    *   Location: same lines
    *   Change: "so tests use stated caps", "duplicate", "Pass criteria: caps reached, resume works, no unreported errors; two 1GB+ jobs; peers stay within caps", "progress: f32 0-100, one decimal place", "succeeds".

## Round 3 — Stage 7 re-audit findings (FeatureRange 1..88)

Stage 7 Round 2 closed the blockers. Leftovers below, all small wording or one-line rules.

### R3-1 [design] - Severity: Major
*   **Affected Scope:** Limits (caps 50/200/5)
*   **Discrepancy Description:** No budget behind the numbers; 200 links can still strain home routers.
*   **Rationale:** Implementer and user need to know caps are untested.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. One clause, no new design.
*   ***Proposed Edit:***
    *   Location: Limits paragraph
    *   Change: append "Starting defaults; confirm with a load test before release."

### R3-2 [design] - Severity: Major
*   **Affected Scope:** RSS and tracker retry, dedup key
*   **Discrepancy Description:** No retry ceiling either side; dedup key and seen-set bound open in feature range.
*   **Rationale:** Risks section asserts calm with no mechanism.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Three one-line rules.
*   ***Proposed Edit:***
    *   Location: RSS match paragraph plus Risks bullets
    *   Change: tracker announces capped at 3 attempts per source per job start; 300s poll is the RSS backoff; dedup key is info-hash, seen-set pruned when its job is removed.

### R3-3 [design] - Severity: Nit
*   **Affected Scope:** State durability
*   **Discrepancy Description:** Atomicity and backup path stated for resumes only.
*   **Rationale:** One-line extension covers all three files.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid and trivial.
*   ***Proposed Edit:***
    *   Location: State on disk paragraph
    *   Change: all three JSON files write via tmp plus rename under one mutex hold; resume backup at `resumes/<infohash>.bak`, one generation, used when the main file is corrupt.

### R3-4 [style] - Severity: Major
*   **Affected Scope:** Problem line, tracker wording
*   **Discrepancy Description:** Trackers carry no pieces; contradicts engine paragraph.
*   **Rationale:** Factually wrong as written.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Rewrite the clause.
*   ***Proposed Edit:***
    *   Location: Problem fix line
    *   Change: "pull pieces over peer links in parallel, finding peers via trackers and DHT."

### R3-5 [style] - Severity: Major
*   **Affected Scope:** Problem line, "often slow"
*   **Discrepancy Description:** No scope or condition.
*   **Rationale:** Outruns proof.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. Narrow to the manual-step half plus a hedged fetch half.
*   ***Proposed Edit:***
    *   Location: Problem sentence
    *   Change: "but fetching can stall on few connections and each magnet needs manual steps to add."

### R3-6 [style] - Severity: Major
*   **Affected Scope:** Alternative B reason, certain failure
*   **Discrepancy Description:** "Fails" stated certain with no test.
*   **Rationale:** Must match the unproven threshold.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid. One word.
*   ***Proposed Edit:***
    *   Location: Alternative B reason
    *   Change: "Risks failing the many-connection goal under load (CPU and DHT risk past ~100 peers)."

### R3-7 [style] - Severity: Nit
*   **Affected Scope:** Lines 11, 17, 32, 76-77 (wording)
*   **Discrepancy Description:** Redundancy, grammar break, unmeasured adjectives, informal term, bare comparatives.
*   **Rationale:** Noise only.
*   ***AI Suggestion:*** PROPOSE FIX
*   ***Justification:*** Valid and trivial.
*   ***Proposed Edit:***
    *   Location: same lines
    *   Change: drop "at once", "by accepting", "mobile app", keep "One language" and drop "simple install, fast to change", scope comparatives as "expected slower piece path, less proven at scale" or leave as qualitative trade-off.
