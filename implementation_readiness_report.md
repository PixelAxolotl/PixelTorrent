# Stage 9 — Implementation Readiness Test, Round 2 (re-audit, DetailedRange 86..206)

*   Target: `docs/designs/pixeltorrent.md` lines 86..206
*   GoldfishContext: none (greenfield)
*   Date: 2026-12-14 (re-audit after 12 fixes applied)

Verdict: FAIL, but narrow. Round 1 blockers on structs, crates, caps, paths, and build values are closed. Left: identity, returns, and wiring details below. No further re-audit allowed for Stage 9 (max 1 used).

## Closed in Round 2

*   Structs present: Job, Settings, Feed, CmdError with fields, defaults, codes, and one JSON example.
*   Crates pinned: tauri 2, tauri-build 2, tokio 1 with features, serde 1 derive, serde_json 1, feed-rs 2, librqbit 3, no C++ toolchain.
*   Caps set: 50 per torrent, 200 total, 5 active, FIFO, paused out, RSS in same queue.
*   Store set: app-data dir, settings.json, rss.json, resumes per info-hash, tmp plus rename, corrupt keeps backup and errors.
*   Build set: productName, id, 1100x700, Windows v1, Node 22, TS 5, CLI 2, 5 phases with gates.
*   Style Round 1 major fixed: no lightweight/fast claim.

## Still open

### Blocker 1 — Feed id and last_seen shape

*   Scope: Feed struct line 98, rss line 141, commands line 151.
*   Gap: Job id is info-hash hex. Feed id derivation open (hash of url, counter, other), stability across restarts open, remove_feed and rss.json keying open. last_seen string stores what (GUID, link, date) and which structure rules dedupe open.
*   Fix: state id formula plus stability, define last_seen value format and which store is authoritative.

### Blocker 2 — Command returns and settings bounds

*   Scope: commands line 151, CmdError line 99.
*   Gap: pause, resume, remove, remove_feed list no return type. list_jobs and get_settings list no failure mode though store_fail exists. save_settings bad_settings bounds open: caps zero legal, total below per-torrent, empty save_path, poll_secs zero. remove not_found vs idempotent open.
*   Fix: full `-> Result<T, CmdError>` per command, map each code to its trigger, list numeric bounds.

### Major 3 — Store task vs mutex conflict

*   Scope: main.rs line 131.
*   Gap: Two designs in one sentence: shared async mutexes with lock order plus all writes through store task. No channel or message type defined.
*   Fix: pick one — define channel and message types, or drop store-task sentence and lock mutexes directly.

### Major 4 — Magnet to info-hash extraction open

*   Scope: rss line 141.
*   Gap: Dedupe needs info-hash but RSS gives titles and links. No rule for magnet urn parse, torrent URL fetch and hash, or non-magnet links. Failure mapping to bad_url vs row error open.
*   Fix: accepted link forms, extraction rule, unparseable-link behavior.

### Major 5 — UI contract open

*   Scope: index.html, main.ts, downloads.ts, rss.ts lines 153-171.
*   Gap: Zero element ids listed though ids must match. renderJobs and renderFeeds lack types and targets. delete_data flag has no UI source. Empty, loading, and error-clear states open.
*   Fix: exact ids, signatures with types, flag source, empty and loading rendering.

### Major 6 — Test files missing for required tests

*   Scope: verification lines 200-204 vs target files lines 183-191.
*   Gap: Plan requires store round-trip and command validation tests but lists only rss_match and engine_caps files.
*   Fix: add store_roundtrip and commands_validate files with cases, or place as unit modules in store.rs and commands.rs.

### Major 7 — Dist path inconsistent plus settings and scripts open

*   Scope: tauri.conf lines 118-121, package lines 178-181, save_settings.
*   Gap: frontendDist points at source `../src` while build runs TypeScript output. Real dist path unknown. Capability names for fs access missing. Settings ranges and script bodies open.
*   Fix: real dist dir matching build output, exact capability entries, settings bounds, script commands.

### Nits (style re-audit, 0 blockers)

*   Line 116 "so tests use small caps" is wrong (defaults 50/200). Use "so tests use stated caps".
*   Line 203 "dupe" is jargon. Use "duplicate".
*   Line 204 pass block: "Pass limits" should be "Pass criteria", size the two large jobs, replace "no silent failures" with a check, name measure method.
*   Line 96 progress phrasing. Use "0–100, one decimal place".
*   Line 109 "bundle for Windows green". Use "succeeds".
