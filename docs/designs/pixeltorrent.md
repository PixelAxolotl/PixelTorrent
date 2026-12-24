# PixelTorrent — Torrent/Magnet Downloader

*   **Author:** PixelAxolotl
*   **Status:** Draft
*   **Date:** 2026-12-14

---

## Overview

PixelTorrent downloads files from torrent files and magnet links. It watches RSS feeds for new items and starts downloads that match user rules. It opens many parallel peer connections, up to the per-torrent and total caps.

## The Problem

People who follow shows, releases, or data sets through torrents check sites by hand or use tools that only handle one download at a time. RSS feeds fix the checking part, but fetching can stall on few connections and each magnet needs manual steps to add.

PixelTorrent fixes this by accepting `.torrent` files and magnet links, watching RSS feeds and matching items by name, and pulling pieces over peer links in parallel, finding peers via trackers and DHT.

## Goals

*   User can add a `.torrent` file or paste a magnet link and start a download.
*   User can add one or more RSS feeds with a name filter and structured smart rules (quality, source, codecs, version, group), and matching items start on their own.
*   Client uses many parallel peer connections per torrent and across torrents to use available bandwidth.
*   User can pause, resume, and remove downloads. Paused data stays on disk.
*   User sees status per download: size, progress, speed, peers, ETA.
*   User can choose which files to download before starting, and change the choice later.
*   User can follow anime series with quality/group preferences, readable release badges, library organization, and tags.
*   User can import existing qBittorrent torrents and keep seeding from the existing data.

Implementation status: release parsing, series matching/polling, qBittorrent import, organizer, and tag storage exist as backend modules with tests. The desktop UI exposes readable release badges, tags, flat/folder layout controls, Open/Show in folder, General/Peers/Trackers/Files details, Follow preview/confirmation, why-wasn't-this-downloaded explanations, Force recheck and Set location. The qBittorrent import screen and organizer wiring into completed downloads are still pending UI integration.

## Non-Goals (v1 only, see Future Improvements for later)

*   No built-in search site or index. RSS and direct magnet/file input only.
*   No built-in VPN or anonymizer. User handles network privacy outside the app.
*   No media player or file conversion. Files land on disk as-is.
*   Windows desktop plus experimental Linux and macOS builds. No mobile app. Unix builds share the Slint UI and torrent engine; see [platform setup and limitations](../../README.md#linux-and-macos).

## Future Improvements

*   **Built-in search**: search index inside the app so users add torrents without leaving PixelTorrent.
*   **Media player**: play downloaded video/audio in the app.
*   **Network anonymizer**: planned privacy layer for peer traffic.

## Technical Plan (Architecture)

PixelTorrent has four parts: intake, RSS watch, engine, and view. Intake takes a file or magnet. RSS watch polls feeds and passes matches to intake. Engine talks to peers and writes to disk. View shows progress and controls pause/resume.

```text
[RSS feeds] --poll--> [RSS match] --magnet--> [Intake]
[User file/magnet] -------------> [Intake] --add--> [Engine] <---> [Peer swarm]
                                                    [Engine] --write--> [Disk]
                                                    [Engine] --state--> [View]
[Settings file] --> [Intake, RSS match, Engine, View]
```

Intake: parses `.torrent` files and magnet links into one job record with info-hash, name, and save path. Magnet must start with `magnet:?xt=`, file must end in `.torrent`, names stay inside the save path. Rejects bad links with a named error.

File selection: `.torrent` files list their files before the job is added, so the
add dialog offers checkboxes (all on; single-file torrents skip the dialog). Magnets
carry no file list until peers deliver metadata, so the job is added first and the
dialog fills in when metadata arrives. Confirming applies the selection; a per-job
Files button re-opens the dialog later with the current selection checked.

RSS match: stores feed URL and optional display name per feed (rss.json); download rules are a separate list (rules.json) independent of feeds, each with enable flag, show name, episode spec, must/must-not substrings, structured smart-rule fields, save directory, content layout (default/setting, original, subfolder, no-subfolder), and use-regex plus ignore-subsequent-matches-days. On each poll it fetches the feed (10s timeout, 1MB cap), parses every new release title into canonical tags (resolution plus quality bucket where 720p/1080p are HD and 2160p is UHD; source WEB-DL/WEBRip/BluRay/HDTV/DVDRip; video codec HEVC/H.264/AV1; audio codec plus channels; version OV/DUB/DUAL/MULTI; release group; service; container; episodes/batch/year), and keeps items that match any enabled rule applying to that feed (a rule with no feed list only replaces the legacy per-feed match for its own feed). Rule fields inside one category are a comma-separated OR list (empty skips the field); minimum quality stays a floor. Matching links go to intake and are skipped when already added. Old per-feed rule fields migrate into one rule per feed on first load. Tracker announces are capped at 3 attempts per source per job start; the 300s poll is the RSS backoff. Dedupe key is info-hash; the seen-set is pruned when its job is removed. Fetched items are cached per feed (`search_cache.json`) so the Feeds view can browse and filter releases between polls; feeds carry read/unread item state.

Series automation: the release parser in `release.rs` turns raw titles into group, title, season/episode (including absolute numbering and batches), version, resolution, source, codecs, audio, subtitles, and container tags. `series.rs` stores per-series episode matching, quality profiles, preferred/avoided groups, folder, monitor flag, and last episode; `series_poll.rs` polls feeds on a timer and stages matching releases through the same intake path. Releases are compared by episode and preferred version rather than raw title substring, and a pending decision can wait for a preferred group before committing. `rss.rs` still serves legacy feeds and caches feed entries. Series definitions live in `series.json`; following from the UI uses the preview/confirm flow in `following.rs` and shows the approved selection in the RSS Downloader.

qBittorrent import and organizer: `qbimport.rs` reads qBittorrent's `BT_backup` (`.torrent` plus `.fastresume` bencode), previews existing hashes, save paths, categories/tags, paused state and missing-data warnings, and skips already-present hashes. Imported torrents point at the existing data and keep seeding. `organize.rs` places completed multi-file downloads in the library layout (for example `Library/Series/Season 01/Series - S01E07.ext`) with collision-safe handling; flat downloads keep their files directly in the chosen folder. Both modules are backend-only right now: there is no import screen or automatic organizer hook yet.

Engine: uses a managed Rust torrent core (no C++ toolchain). It holds the peer set per download and across downloads. It asks trackers and DHT for peers, opens parallel peer links up to a per-torrent cap and a total cap, requests different pieces over different links, and writes pieces to disk as they arrive. It saves resume data so pause/close keeps progress. A per-job `layout` (ContentLayout: original, subfolder, no-subfolder; serde default subfolder) selects whether multi-file torrents keep their root folder, always get a folder named after the torrent, or land directly in the target folder; single-file torrents under original also land directly. The resume file remembers the effective folder for older jobs, and the delete path treats no-subfolder jobs (and single-file original jobs) as flat so sibling data is never removed.

<View: desktop window with a tab bar (Torrents, Feeds, Search, Settings), a feeds-only Feeds workspace (provider list with All/Unread plus per-feed counts, cached releases with plain-language badges, unread dots, double-click download, and release metadata), Settings tab is a sectioned page (Downloads, Connection, Speed, BitTorrent, RSS, Seeding) exposing every librqbit-honored option above. The top-right speed pill shows the active mode: left-click toggles Normal/Reduced (alt limits), right-click opens a menu with both presets (editable down/up KiB/s, 0 = unlimited), a turtle marker when Reduced, and a jump to Speed settings. A separate RSS Downloader view holds the download-rule list (enable/add/rename/duplicate/remove), the rule editor (simple tick-box mode built from parsed facets plus advanced raw fields, feed checklist, live per-feed preview of matching articles), and search supports multi-word order-free matching plus tick-box facets. Badges show resolution (1080p) rather than the coarse quality bucket; the source badge shows a display label (Web for WEB-DL/WEBRip/Web, Blu-ray for BluRay, DVD for DVDRip) while smart-rule filters match parsed values. Badge meanings come from the release-tag tips, exposed through each badge's accessible description. Settings fields and checkboxes carry hover tips through a Slint `Tooltip` (mirrored in `accessible-description`). The subscription modal edits only URL and display name; the modal body scrolls while its footer actions stay visible. It reads engine state once per second. No file play or convert.

Torrent table: compact table view is the default. A top nav bar switches tabs (Torrents, Feeds, Search, Settings); under it a top control bar holds the magnet box, Add magnet, Add .torrent, name filter, and selection actions (Pause/Resume, Files, Move up/down when sorted by Queue, Remove, Delete data, Compact toggle). A left sidebar holds STATUS library filters with live counts (All, Downloading, Seeding, Finished, Needs attention); right-clicking any status row opens a bulk menu with Start (N), Stop (N) and Remove (N)… for the torrents visible under that clicked row intersected with the current text and tag filters, with disabled entries carrying an inline reason. Right-clicking the torrent table header opens a menu with SORT BY presets (Queue, Name, Status, Size, Progress, Down, Up, Peers, ETA, Ratio, Added) plus Ascending/Descending, and COLUMNS toggles (Status, Progress, Size, Down speed, Up speed, Peers, ETA, Ratio, Added; default shows Status, Progress, Down, Up, ETA, Ratio); the menu stays open while toggling and refuses to hide the last visible column (reason `Keep one column`). In compact view the menu also has Resize columns (autofit to content) and Reset columns; Drag a compact column header to move it, or click it to sort. Column widths and order persist in `settings.json` under `ui.col_widths` and `ui.col_order`. Reset columns restores the default order as well as visibility and widths. In expanded view the COLUMNS section is hidden (columns don't apply there) and a slim sort bar shows the current sort field and direction: left-click cycles direction, right-click opens the same menu. Compact rows are single-line with no inline action buttons; expanded rows show name/state/progress/info. Tags appear as chips in compact rows and in the General details text; the job context menu opens a scrollable Tags submenu for toggling assignments and creating new tags. Right-clicking a row also opens the context menu with the row actions, a Copy submenu (Name, Info hash, Magnet link, Content path), `Show in folder`, and `Remove from list…` / `Delete data…`; double-clicking a completed video or folder job opens it in the system player/Explorer. Every removal entry point (row menu, toolbar Remove / Delete data, Delete / Shift+Delete, status-row Remove) opens one shared confirmation dialog: the title names the torrent or count, Cancel is focused so Enter cancels and Escape closes, the action button names the outcome (`Remove from list` or `Delete files`), and `Also delete files on disk` (pre-ticked by Shift+Delete) switches between them. Keyboard shortcuts on the Torrents tab: Ctrl+F focuses and selects the name filter and Esc clears then blurs it; Ctrl+O opens a .torrent file; Ctrl+P / Ctrl+S / Ctrl+M pause, resume or force-start the selection; Enter runs the double-click action; Delete removes the selection and Shift+Delete pre-ticks file deletion. Menus share one rule: disabled entries keep their label plus an inline right-aligned reason (also a tooltip and accessible description), and entries are keyboard-accessible buttons. Selecting a row opens the details drawer under the table with tabs General, Peers, Trackers, and Files; Peers lists address, port, connection, flags, client, progress, speeds, transferred bytes and relevance, while Trackers lists URL, tier, protocol, status, peers/seeds/leeches, downloaded, message and next announce. The tracker header and rows share column widths and scroll horizontally together. Tracker status reads Unknown and unavailable qBittorrent-only columns show `—` because librqbit does not expose that per-tracker/per-peer state. The Add window has a content-layout dropdown (Original / Create subfolder / Don't create subfolder) defaulting from Settings, and the same default lives in Settings. View preferences (`compact_view`, `status_filter`, `sort_by`, `sort_desc`, column toggles, `content_layout`) persist in `settings.json` under `ui`; old settings without `ui` load compact defaults, and the name filter stays session-only. Query helpers (`status_counts`, `query_jobs`) are pure functions in `commands.rs`: status filter plus case-insensitive name substring, sorted by queue order (manual order, reversible) or any column, with ETA-less jobs sinking; ties break by name then id. `Job` also carries `uploaded_total`, `ratio`, and `added_at` (resume-defaults to 0 for older files) so ratio and date-added sort work for paused/queued jobs too. Text fields and checkboxes use custom dark, theme-matched controls instead of the default Fluent widgets, so all fields follow the palette and never impose a minimum width that pushes the control bar or table columns off-screen.

State on disk: one app-data folder (`%APPDATA%/pixeltorrent/` on Windows v1) with `settings.json` (caps, save path, poll time, view preferences including the content-layout default), `rss.json` (feeds: id, url, display name; per-feed rule fields stay readable as legacy), `rules.json` (download rules with feed lists), `series.json` (followed series and preferences), `tags.json` (job tags), `queue.json` (manual queue order), `search_cache.json` (cached feed entries per feed), and resume files per download. Missing optional files load as empty/default; a corrupt main file falls back to its `.bak` copy. Downloads go to the user save path or a per-job folder. Settings changes apply immediately or on restart as documented by their command. JSON files write via tmp plus rename under one mutex hold, with a one-generation `.bak` backup; resume backup lives at `resumes/<infohash>.bak`, one generation, used when the main file is corrupt. The qBittorrent importer only reads `BT_backup`; it never writes to qBittorrent's files.

Diagnostic logs: `logging.rs` writes `logs/pixeltorrent.log` beside the state files with local-time timestamps, level, module, and message; the file passes 5 MiB rolls to `pixeltorrent.log.1` (one backup kept). The default level is info for `pixeltorrent` modules and warn for dependencies; set `PIXELTORRENT_LOG` (for example `debug` or `pixeltorrent=debug`) to change it. Startup, store recovery and save failures, worker problems, command errors, tracker/feed failures, and panics are logged; URL userinfo, paths, queries, and magnet links are redacted before writing so tracker passkeys and feed tokens do not reach disk. librqbit itself uses `tracing` and is not captured by this filter.

Networking and safety: Settings gains a NETWORKING & SAFETY card (`listen_port`, `upnp_enabled`, `natpmp_enabled`, `proxy_url`, `proxy_all`, `blocklist_enabled`, `blocklist_path`, `blocklist_url`, `geoip_enabled`, `geoip_db_path`); all default off/empty and older `settings.json` files load unchanged. Port mapping: librqbit's UPnP forwarding stays on the listener when enabled; NAT-PMP (`net.rs`, RFC 6886) discovers the IPv4 default gateway and refreshes a TCP mapping in a background task, reporting gateway/external IP/mapped port/error through `natpmp_status`. Proxy: `net.rs::proxy_plan(proxy_url, proxy_all)` parses SOCKS5/SOCKS5H/HTTP/HTTPS URLs and decides coverage; SOCKS5 covers peers plus HTTP, HTTP covers only trackers/feeds. Under route-all (`proxy_all`, default true) an HTTP-only proxy is rejected and a SOCKS5 proxy makes the session strict: DHT, trackers, local discovery, and the incoming listener are all disabled, and an unreachable proxy fails the request instead of falling back to a direct connection. Blocklists: `blocklist.rs` parses PeerGuardian `.p2p`, eMule DAT (`label:start-end` and decimal), plain IP/CIDR lists, gzip, and merges ranges; startup normalizes to a `blocklist.normalized.txt` loaded by librqbit via `file://`, and a load failure writes a deny-all list so an enabled blocklist fails closed. `blocklist_enabled` is the only switch: stored path/URL fields are inert while it is off, and legacy URL-only settings are not auto-enabled. Speed caps are KiB/s (×1024 bytes/s). Normal adds adopt existing files through librqbit's overwrite/hash-check path, clean up empty files created by a failed add, and suffix a folder name with the infohash prefix when another job already uses it; flat jobs collide only when their listed files overlap (an unknown file list does not collide), and restored jobs keep the destination saved in their resume instead of re-running the guard at startup. Settings form edits survive periodic refresh (only the speed pill and caps text refresh; the form reloads at startup and after a successful save). Removing torrents always goes through the shared confirmation dialog (single or bulk), which can also delete files on disk; queued jobs keep their pause state across restarts. `geoip.rs` reads MaxMind `.mmdb` (24/28/32-bit records, IPv4 in IPv6) and fills the Peers tab country column (`-` when unknown). Resume files also store `paused`, `only_files`, and `file_priorities`; a paused job restores paused until explicitly resumed, and selection/priority changes persist live. File deletes are symlink-safe: flat deletes canonicalize each target and skip anything outside the save root or claimed by another job; folder deletes reject non-normal components and canonicalize-contain the target. Writes use a synced temp file and rename, with a one-generation `.bak` fallback. Parser tests include deterministic randomized fuzz-style inputs for blocklists, GeoIP databases, NAT-PMP responses, proxy URLs, episode specs, and torrent bytes; opt-in `tests/live_net.rs` (`--ignored`) exercises the live network paths.

Limits: per-torrent cap 50 and total cap 200 guard CPU and home routers. Queue caps active downloads at 5; the rest wait in FIFO order. Speed is capped by seed supply and bandwidth, not peer count. Starting defaults; confirm with a load test before release.

### Look and layout (redesign slice 1)

This replaces the matching parts of the UI description above. Light (default) and dark themes are chosen in Settings, Appearance, and stored as `ui.dark_theme`; the brand accent is pink `#F0829C` with dark text on it. The logo is a pixel P drawn from squares with a pink top-right corner. The add box shows an "Open torrent file…" menu, and an "Open torrent…" button sits beside Add. The details pane spans the window below the list and sidebar, with tabs Overview, Chunks (placeholder), Files, Peers and Trackers. qBittorrent import lives in Settings, Import: find or choose the folder, review the counts, then import; torrents with missing files are only included when ticked.

### Following, tags and chunks (redesign slice 2)

- **Following** (was Feeds): a feed needs no filter. Every item is listed and sorted into shows by parsing the release name. Following a show creates a series that matches that name exactly; episodes already listed are marked as out, so only newer ones download. Following from a release copies its version, source, audio codec, audio channels and resolution ceiling as strict settings, but its video codec only as a soft preference: the preferred codec wins when a show's episode comes in several codecs (inside the show's wait window it can replace or upgrade a release in another codec), and an episode that only exists in another codec still downloads. Audio channels (2.0, 5.1, 6.1, 7.1), like version, source and audio codec, are strict: when set, releases whose parsed channels do not match (or carry no channel tag) are rejected; the video codec is the only soft preference. The RSS Downloader editor labels the field "Audio channels". The RSS Downloader editor for a followed show has an "Only this codec" toggle to make the codec strict again. Items that cannot be placed sit under "Not recognised", where a show can be picked once and is remembered (`picks.json`). The add-a-feed dialog sets the quality ceiling (best, 1080p, 720p) and the save folder for followed shows. "All items" keeps the previous item list and the RSS Downloader rules.
- When several releases of an episode arrive together, the highest quality one is tried first.
- **Tags**: the Torrents sidebar filters by tag. Shows can be tagged too; their downloads get the same tags, and Search can narrow to a tag.
- **Search**: results are grouped by show and episode with a recommended release; filters are chips.
- **Chunks**: a square per piece (or group of pieces) showing downloaded, partly downloaded and still needed.
### Automation and transfer options (rustorrent parity)

Settings gains four sections. Their values live in `automation.json` (struct `Automation`, kept apart from `Settings` so existing settings files are untouched); logic is in `automation.rs`, `autorun.rs` and `create.rs`, UI wiring in `automation_ui.rs`.

- **Automation**: a watch folder (new `.torrent` files older than two seconds are added with the default save path and renamed `.added`, or `.failed`), move-on-complete (finished content is moved to a folder, never overwriting, then the torrent keeps seeding from there), and run-a-command-on-completion (`%N` name, `%F` path, `%I` info hash, `%Z` size; also `PT_*` environment variables; runs hidden through `cmd /C`).
- **Schedule**: speed windows by day and time (overnight windows allowed) that replace the base caps while live; the manual Reduced mode still wins. Named speed groups cap a set of torrents together, splitting the group cap across its running members.
- **Transfers**: sequential download on or off (off starts each peer at a random point in the queue), super-seeding (BEP 16; per peer one piece offered at a time, the next only once it shows up elsewhere), web seeds (BEP 19), connection encryption (Disabled, Allow, Prefer, Require) and peer-profile presets (Balanced, Light, Fast, Private; Custom once the numbers no longer match).
- **Create torrent**: builds a `.torrent` from a file or folder with trackers, piece size, comment, private flag and optional web seeds (`url-list`).

Library side (`third-party/rqbit` fork): `mse.rs` implements message stream encryption (768-bit DH, RC4 with the first 1024 bytes dropped, hand-rolled big-int, no new crate). The connecting side offers RC4 (and plaintext unless Require); the listening side sniffs the first byte, so plain and encrypted peers share one port. It is tested against itself only, so interop with other clients is unverified. Web seeds are registered on the session per info hash (the app reads `url-list` from the torrent bytes); each URL gets a fetcher that reserves pieces like a peer, pulls them with HTTP range requests (single-file, multi-file and padding files handled) and feeds the normal write and hash-check path. Up to two URLs per torrent; a URL that fails four times in a row rests ten minutes. Magnet `ws=` links and `httpseeds` (BEP 17) are not read.

Not built: BitTorrent v2 / hybrid torrents (BEP 52). The fork has no SHA-256 merkle tree hashing, hash requests or v2 info-hash handling, which is a rewrite of the piece layer rather than a feature. The web UI, terminal UI and remote CLI were left out on purpose.

## Alternatives Considered

Kept: managed Rust torrent core for direct peer-cap and queue control with no C++ toolchain.

### Alternative A: Reuse Transmission core

*   **Pros**: Tested download logic. Less new code for piece handling.
*   **Cons**: Hard to tune peer caps and queue the way this plan needs. UI and RSS still need new code.
*   **Reason for Rejection**: Needs deep changes for peer-cap and queue tuning, the main goal.

### Alternative B: Pure TypeScript torrent stack

*   **Pros**: One language across the stack.
*   **Cons**: Expected slower piece path. Peer counts past ~100 raise CPU use. DHT and edge cases less proven at this scale.
*   **Reason for Rejection**: Risks failing the many-connection goal under load (CPU and DHT risk past ~100 peers).

## Risks & Mitigations

*   Disk-full mid-write: tmp plus rename keeps partial files out; error surfaces, no silent resume.
*   Resume corruption: error plus backup kept, never silent reset.
*   Tracker or DHT outage: discovery stalls, current peers continue; announces capped at 3 attempts per source per job start; status shows it, no retry storm in v1.
*   RSS fetch fail: old state kept, row error shown; the 300s poll is the backoff in v1.
*   Bad torrent or magnet: intake rejects with a named error; names stay inside the save path.
*   IP exposure: swarm shows user IP to peers and trackers; users can route traffic through a SOCKS5 proxy (strict mode disables DHT/trackers/LSD/listener) or restrict peers with IP blocklists; the app does not bundle a VPN.

## Detailed Implementation Plan

Shell: Tauri plus managed Rust torrent core (author choice; no bundled browser runtime). Rust backend owns engine, RSS, and store. Web view owns display only.

Tauri commands (backend API for the view): `add_magnet(link) -> job id`, `add_file(path) -> job id`, `pause(id)`, `resume(id)`, `remove(id, delete_data flag)`, `list_jobs() -> progress per job`, `add_feed(url, filter)`, `remove_feed(id)`, `get_settings()`, `save_settings(caps, paths)`. View polls `list_jobs` once per second with skip-overlap: if a poll is still running, skip that tick and show a row error on fail.

### Data shapes

Shared by backend and view. Job id is the info-hash hex string. No UUIDs.

*   `Job { id: String, name: String, size_bytes: u64, progress: f32 0-100, one decimal place, down_speed: u64 bytes/sec, up_speed: u64 bytes/sec, peers: u32, eta_secs: Option<u64>, state: queued|active|paused|done|error, error: Option<String> }` — progress rounds in display formatting. ETA is remaining bytes divided by down speed, hidden when speed is 0.
<*   `Settings { per_torrent_cap: u32 default 50 range 1-1000, total_cap: u32 default 200 range 1-1000 and >= per_torrent_cap, max_active: u32 default 5 range 1-50, save_path: String non-empty created if missing, poll_secs: u64 default 300 range 60-86400, down_cap_kbps/up_cap_kbps: u32 default 0 (unlimited) range 0-1000000, speed_reduced: bool default false, alt_down_cap_kbps/alt_up_cap_kbps: u32 default 0 range 0-1000000, enable_incoming: bool default true (off disables the listener entirely), listen_port: u16 default 0 (random), upnp/ipv4_only/utp_enabled/dht_enabled/lsd_enabled: bool defaults true/true/false(true utp)/true/true, disable_trackers: bool default false, tracker_interval_secs: u64 default 0 (0 = default, else 60-86400), blocklist_url: String default empty (http/https only), start_paused: bool default false, seed_time_mins: u64 default 0 range 0-525600, seed_remove: bool default false (pause vs remove on share-ratio/seed-time goal), tracker_list_url, share_ratio }` — old settings.json files load via serde defaults. Listener/DHT/LSD/IPv4/blocklist changes need an app restart; everything else applies live. The content-layout default lives in `ui` prefs (`content_layout`, migrated from legacy `save_in_folder`).
*   `Feed { id: String, url: String, name: String, filter: String, episodes: String, must: String, must_not: String, rule_dir: String, min_quality: String, source: String, video_codec: String, audio_codec: String, version: String, group: String, last_seen: Option<u64>, seen: Vec<String> }` - id is hex of FNV-1a hash of the url, stable across restarts, used as the rss.json key and the remove_feed arg. New fields use serde defaults so older rss.json files load unchanged. The per-feed rule fields are legacy: on load they migrate into one `DownloadRule` per feed in rules.json and no longer gate matching once a rule with an explicit feed list exists. Cached entries live in `search_cache.json` keyed by feed id as `{ title, link, time, key }`.
*   `CmdError { code: String, message: String }` — codes: `bad_magnet` (link missing `magnet:?xt=`), `bad_file` (path missing `.torrent`), `bad_url` (feed url not http/https), `bad_settings` (out-of-range field, message names the field), `not_found` (unknown id on pause/resume/remove/remove_feed), `store_fail` (disk errors on list/get/save).

Example job: `{"id":"abc123","name":"example","size_bytes":1500000000,"progress":42.5,"down_speed":8000000,"up_speed":500000,"peers":37,"eta_secs":120,"state":"active","error":null}`.

### Phases

*   Phase 1: store.rs plus tests/store_roundtrip.rs. Gate: `cargo test` green.
*   Phase 2: engine.rs plus tests/engine_caps.rs (fake session trait). Gate: `cargo test` green.
*   Phase 3: commands.rs plus tests/commands_validate.rs. Gate: `cargo test` green.
*   Phase 4: rss.rs plus tests/rss_match.rs. Gate: `cargo test` green.
*   Phase 5: UI plus bundle. Gate: `npm run build` then `cargo build` then Tauri bundle for Windows succeeds.

### Target Files to Create/Modify

#### 1. `src-tauri/Cargo.toml` (Create)

*   **Type / Scope**: Rust build config.
*   **Proposed Changes**: Pin `tauri 2`, `tauri-build 2`, `tokio 1` with features `macros, rt-multi-thread, sync, time`, `serde 1` with `derive`, `serde_json 1`, `feed-rs 2`, and managed torrent core `librqbit 9` (no C++ toolchain). Peer-cap defaults as listed in Data shapes so tests use stated caps; tests override caps via constructor args.

#### 2. `src-tauri/tauri.conf.json` (Create)

*   **Type / Scope**: App config.
*   **Proposed Changes**: Set `productName pixeltorrent`, id `com.pixeltorrent.app`, window 1100 by 700, Windows bundle for v1, `frontendDist ../dist` (build outputs to `../dist`, dev serves `../src`). Capabilities: fs read/write scoped to the save path and the app-data dir, dialog for the add-file picker. Point frontend to `../src/index.html`.

#### 3. `src-tauri/build.rs` (Create)

*   **Type / Scope**: Build script.
*   **Proposed Changes**: Run `tauri-build` only. No C++ lookup while the managed core is used. If the C++ path returns later, this file gains the lib lookup with source, version, and link name documented.

#### 4. `src-tauri/src/main.rs` (Create)

*   **Type / Scope**: Rust entry.
*   **Proposed Changes**: Start Tauri, load store, spawn two tokio tasks (engine event loop, RSS poll loop), hold shared state in `tauri::State<AppState>` with `AppState { engine, store }` behind async mutexes. Commands lock `Mutex<Store>` directly. Lock order is store then engine, never reverse. No channel, no message type. Register commands from `commands.rs`. No torrent logic here, only wiring.

#### 5. `src-tauri/src/engine.rs` (Create)

*   **Type / Scope**: Rust torrent engine over managed core.
*   **Proposed Changes**: Hold session with per-torrent cap 50, total cap 200, max 5 active. Queue is FIFO, paused jobs excluded from the active count, RSS adds go through the same queue. Handle add, pause, resume, remove, and per-second status. Pause stops peers and keeps data. Remove deletes data only when the flag is true and always deletes the resume file. Resume keyed by info-hash hex. Save on pause and on graceful close in that order.

#### 6. `src-tauri/src/rss.rs` (Create)

*   **Type / Scope**: Rust RSS watch.
*   **Proposed Changes**: Poll each feed every `poll_secs` (default 300). Parse titles and links. Accepted link forms are magnet links and `.torrent` URLs only: magnet gives info-hash from the `xt=urn:btih:` param; torrent URL is fetched (10s timeout, 1MB cap) and hashed. Anything else is skipped with a row error and never blocks the feed. Match titles by substring filter, case-insensitive after trim. Empty filter matches nothing. Dedupe authority is the info-hash set reloaded from disk on restart; per-feed last-seen pointer is display plus resume hint. Fetch fail keeps old state and surfaces a row error; no backoff in v1. Hand new magnets to the engine. Record last-seen item per feed.

#### 7. `src-tauri/src/store.rs` (Create)

*   **Type / Scope**: Rust disk state.
*   **Proposed Changes**: Dir is the Tauri app-data dir (`%APPDATA%/pixeltorrent/` on Windows v1). Files are `settings.json`, `rss.json`, and `resumes/<infohash>.json`. Write via tmp file plus rename. Corrupt JSON returns an error and keeps a backup copy; never silently reset. Create dirs on first run.

#### 8. `src-tauri/src/commands.rs` (Create)

*   **Type / Scope**: Rust Tauri command layer.
*   **Proposed Changes**: Expose the backend API listed above to the web view. Every command returns `Result<T, CmdError>`: `add_magnet(link: String) -> Result<String, CmdError>`, `add_file(path: String) -> Result<String, CmdError>`, `pause(id: String) -> Result<(), CmdError>`, `resume(id: String) -> Result<(), CmdError>`, `remove(id: String, delete_data: bool) -> Result<(), CmdError>`, `list_jobs() -> Result<Vec<Job>, CmdError>`, `add_feed(url: String, filter: String) -> Result<String, CmdError>`, `remove_feed(id: String) -> Result<(), CmdError>`, `get_settings() -> Result<Settings, CmdError>`, `save_settings(s: Settings) -> Result<(), CmdError>`. Magnet must start with `magnet:?xt=`. File must end in `.torrent`. Feed url must parse as http or https. Pause, resume, remove, and remove_feed on a missing id return not_found. Errors name the bad field. No engine logic here.

#### 9. `src/index.html` (Create)

*   **Type / Scope**: Web UI shell.
*   **Proposed Changes**: Layout with add box, download list, and RSS rule list. Element ids: `add-input`, `add-btn`, `job-list`, `feed-list`, `feed-url`, `feed-filter`, `settings-form`. Load `main.ts` and `styles.css`. No logic in HTML.

#### 10. `src/main.ts` (Create)

*   **Type / Scope**: Web UI bootstrap.
*   **Proposed Changes**: Functions `renderJobs(jobs: Job[])` into `job-list` and `renderFeeds(feeds: Feed[])` into `feed-list`. Wire buttons to commands, poll `list_jobs` each second with skip-overlap, and render download and RSS views. Show size, progress, speed, peers, ETA, and errors. Empty lists render one placeholder row, loading shows a spinner row. Row error on poll fail, cleared on next success.

#### 11. `src/ui/downloads.ts` (Create)

*   **Type / Scope**: Web UI list part.
*   **Proposed Changes**: Draw one row per job with pause, resume, and remove controls; remove carries a per-row confirm checkbox for delete_data (unchecked default). Format bytes base 1024 with one decimal, speed the same way, ETA hidden when speed is 0, progress 0-100 with one decimal.

#### 12. `src/ui/rss.ts` (Create)

*   **Type / Scope**: Web UI RSS part.
*   **Proposed Changes**: Draw feed rows with URL, filter, and last match. Handle add and remove feed forms. Show fetch errors inline per row.

#### 13. `src/styles.css` (Create)

*   **Type / Scope**: Web UI style.
*   **Proposed Changes**: Layout for list, add box, and RSS panel. Use default system font; no webfont download.

#### 14. `package.json` (Create)

*   **Type / Scope**: Frontend build config.
*   **Proposed Changes**: Scripts: `dev` runs tauri dev, `build` runs tsc plus tauri build, `check` runs tsc --noEmit. Pin Node 22, TypeScript 5, Tauri CLI 2. Tauri CLI as dev tool. No torrent logic in JS.

#### 15. `src-tauri/tests/rss_match.rs` (Create)

*   **Type / Scope**: Rust test.
*   **Proposed Changes**: Cover filter match, no-match, dupe skip, bad feed shape, and restart reload of the seen set. Uses fake feed items, no network access. Example: item "Show S01E01" with filter "show" matches; filter "movie" does not; same info-hash twice counts once.

#### 16. `src-tauri/tests/engine_caps.rs` (Create)

*   **Type / Scope**: Rust test.
*   **Proposed Changes**: Cover per-torrent cap, total cap, queue order FIFO, and resume save and load with a fake session trait. No live peers. Example: caps 2 per torrent and 5 total with three jobs means third waits; corrupt resume returns an error.

#### 17. `src-tauri/tests/store_roundtrip.rs` (Create)

*   **Type / Scope**: Rust test.
*   **Proposed Changes**: Cover settings save and load round-trip, rss.json feed add and remove round-trip, resume write and read round-trip, and corrupt file returning an error with backup kept. No network access.

#### 18. `src-tauri/tests/commands_validate.rs` (Create)

*   **Type / Scope**: Rust test.
*   **Proposed Changes**: Cover bad magnet, bad file suffix, bad feed url, out-of-range settings, and not_found on unknown id. No network access.

#### 19. `README.md` (Create)

*   **Type / Scope**: Docs.
*   **Proposed Changes**: State what the app does, how to install deps on Windows (Rust toolchain, Node 22, no C++ lib needed with managed core), how to run dev and build, where `settings.json` and `rss.json` live, and how to run tests.

### Verification Plan

*   **Compilation/Build**: `npm run build` for the view, then `cargo build` in `src-tauri`, then Tauri bundle for Windows.
*   **Unit Tests**: `cargo test` must pass for store round-trip, command validation, RSS match, and engine caps.
*   **Static Analysis & Linting**: `cargo clippy`, `cargo fmt --check`, and frontend type check.
*   **Test Coverage Requirement**: Full branch cover for `rss.rs` filter and duplicate logic. Cap logic covered for one, many, and over-limit cases. Error paths covered: bad magnet, missing save path, feed fetch fail, disk-full, corrupt resume.
*   **E2E/Integration**: Manual pass: add magnet, add `.torrent`, add RSS feed with filter, hit caps with two 1GB+ jobs, pause and restart app and check resume. Pass criteria: caps reached, resume works, no unreported errors, peers stay within caps.

*Drafted with EGM*

### Matching the approved mock

The Torrents sidebar filters by All, Downloading, Seeding, Finished and Needs attention; every torrent is in exactly one of the last four, and unfinished paused torrents count as Downloading. Settings sections are Downloads, Import, Feeds, Speed, Seeding, Appearance and Advanced; connection, peer and blocklist options live in Advanced. A .torrent file dropped on the window opens the Add window. Fonts: Zen Kaku Gothic New (Regular and Bold) is the UI font and DotGothic16 is used for the wordmark only. Both are bundled inside the exe from `app/ui/fonts/` and are licensed under the SIL Open Font License 1.1; the license texts (`OFL-*.txt`) sit next to the font files and must stay with them. Not built from the mock: the Feeds options for waiting on a preferred group and replacing with a better release.

Lifetime stats: a Statistics section in Settings (between Appearance and Advanced) shows headline tiles (downloaded, uploaded, seed ratio, free disk on the save folder's volume) and a detail list (torrent counts, lifetime added/completed, data held by listed torrents, disk total/used, this-session and lifetime transfer, uptime, launches, peak speeds, tracking-since date). Totals live in `stats.json` (same tmp+rename write and `.bak` fallback as other files; a corrupt pair starts fresh with a stderr notice) and are saved every 30 s and on close. `stats.rs::StatsTracker` folds the once-per-second `Job` snapshots into monotonic deltas of `downloaded_bytes` and `uploaded_total`: the first snapshot of a run only sets baselines, torrents that appear later count from zero, and decreases (rechecks) never subtract, so removed torrents keep their contribution. Free space comes from `GetDiskFreeSpaceExW` on the nearest existing parent of the save path. Limitation: adding a torrent whose data is already on disk counts the verified bytes as downloaded once.

Quiet background (Settings > Background, `quiet.rs`, `tray.rs`, `instance.rs`, `winreg.rs`, `backup.rs`): the section holds the `quiet` block of `settings.json` (every field defaults, so older files load).

- Notices: a tray icon (Windows' stock application icon; the exe has no icon resource yet) shows balloon/toast notices when a download finishes or fails. `NoticeTracker` fires on state transitions only, never for jobs that were already finished when the app opened, and only when bytes were received.
- Tray: optionally closing or minimizing hides the window and keeps running. The tray menu has Open, Add file…, Add link… (shows the Torrents tab and focuses the magnet box), Pause all / Resume all (pauses and resumes every runnable job, hash-checking ones included), and Quit. Clicking the tray icon toggles the window: it hides only when the window is visible and in front (allowing for focus moving to the taskbar on click) and otherwise restores it; double-click opens it. The tray tooltip is `PixelTorrent` with no jobs, `PixelTorrent — Paused` when unfinished work is all paused, else live totals like `PixelTorrent — ↓ 1.2 MB/s · ↑ 0 B/s`. "Start with Windows" writes `HKCU\...\Run` with `--minimized`.
- Low disk guard: every 5 s the free space on the save drive is compared with a limit (default 2048 MB). Below it, running downloads go back to the queue and nothing new starts, with a plain status message; release needs 10% headroom so it does not flap. Force-started jobs ignore the hold.
- Risky files: `.exe .scr .bat .cmd .com .pif .lnk .msi .vbs .vbe .ps1 .hta` start unticked in the file picker and the completion notice names them. The user can still tick them.
- Single instance and handlers: the first copy listens on a loopback port (port and a random token in `instance.port`/`instance.token`); a second launch forwards its `magnet:` / `.torrent` arguments and exits, or just brings the window forward. "Make PixelTorrent the default" registers per-user ProgIds and opens Windows' Default apps page, because Windows keeps the final choice.
- Blocklist: one click sets the recommended list (Bluetack level 1) with automatic refresh. A saved copy younger than the interval is reused at startup, an older one is used when the refresh fails, and the list is refreshed in the background (effective at the next start). The URL is a preset constant and has not been fetched from this build's tests.
- Updates: optional once-a-day check of GitHub's latest-release endpoint; it only reports, it never downloads or installs.
- Per-torrent limits (row menu > Speed & ratio limits): download/upload KB/s and a seed ratio goal; 0 means global. librqbit fixes speed caps when a torrent is added, so changing them on a live torrent removes it from the session (data kept) and adds it back from its resume data.
- Force start (row menu): ignores the active-download limit and does not use up one of its slots; pausing returns the job to the normal queue.
- Backup (Settings > Background): one JSON file with settings, feeds, rules, followed shows, release picks, tags, episode history and quality presets. Restore validates the whole file first and asks before replacing; torrents are not included. The file holds feed addresses, so it should be kept private.

### Follow preview, explanations and job recovery (Round 1, 2026-12-22)

- **Follow customization and preview (PT-02, PT-21)**: the Follow button opens a dialog instead of adding directly. It offers all cached episodes, future episodes only, or a starting episode (`3`, `03`, `S01E03` or `1x03`), with an optional "starting from episode" field. A bare episode number resolves to that episode of the show's latest known season for a seasonal show, and to absolute numbering otherwise. The preview updates as options change and lists the releases that would enter the queue along with the selected count, counting skipped releases separately as before-start, mixed-numbering or alternate; Confirm stores the series with a persisted `follow_queue`, while Cancel leaves the show and queue untouched. Later polls never add earlier episodes: once a starting episode or future-only choice is saved, the series remembers the cutoff, and a batch release crossing that cutoff is skipped as a whole. A same-season pack is allowed only when the cutoff is at episode 1 (or a later season); mixing absolute and seasonal numbering with the saved cutoff is skipped as `mixed-numbering` instead of silently comparing incompatible numbers. The preview and the stored queue use the same shared selection function (`following::preview_from_series`). The legacy `follow`/`follow_release` helpers remain for backfill tests and callers.
- **Why wasn't this downloaded? (PT-05)**: Item Details expands with the deciding reason for the latest poll outcome of a feed item, such as a codec mismatch, an existing episode, a preferred release still pending, another release winning, or a waiting alternate. Decisions are stored per feed item (latest record wins) in `decisions.json` via `Store::load_decisions`/`save_decisions`, pruned to items still in the entry cache; explanations are pure functions in `decisions.rs` shared with future rule testing and history. This is the latest outcome per item only, not a chronological history, and a stored explanation is shown only for skipped/waiting/failed outcomes so old "will download" text never overrides a current decision.
- **Force recheck (PT-11)**: the row menu verifies selected files against the torrent's piece hashes using the pure-Rust SHA-1 in `verification.rs` (no new dependencies) and reports verified, missing and damaged pieces. Complete files need no repair. Missing or damaged pieces start a repair from the existing files; pause state, queue position, file selection, file priorities, per-torrent limits and force-start are preserved. Active repair starts right away, a paused job repairs and stays paused, and a queued job waits for a slot instead of bypassing the active limit. Re-admission uses the same resume/selection/priority data. A piece shared between selected and unselected files is checked against the unselected bytes when they are present; if those bytes are absent or unreadable the shared piece is reported as Skipped, and bytes in a Skipped piece are not hash-checked.
- **Set location (PT-12)**: the row menu supports Move (copy selected files to the destination, verify them against the torrent, commit, then clean up copied originals) and Point to existing files (accept a destination only when the selected content there fully verifies, leaving the old location untouched). Overlapping destinations, same-folder requests, collisions and incomplete destinations are rejected before the job changes. Moves write `relocation-journal.json` through phases Copying, Verified, Committing and Committed; startup recovery rolls back partial destinations, finishes cleaning copied originals using the recorded copied-file list (only selected files), and in the small Committing window compares the saved resume's `output_dir` to decide whether the move committed or must roll back. Padding files are skipped, a single-file torrent may move into a subfolder of its current output folder, paused jobs stay paused, and in-process moves are serialized so the single journal is never overwritten. Copy and verify run outside the engine and store locks; Force recheck is refused while a move is in flight, and Remove until the old files are cleaned up. A file is copied under a staging name of its own and gets its real name only if nothing has that name (hard link, or a second copy where the drive has none), so a move never replaces a file. The journal notes each file it made by identity, length and time; a roll back deletes only those, and only while the original is still there. An original is deleted only when its copy is there with the same length and it did not change since it was copied. The new location must be saved before that, and on Linux and macOS the folders, the resume and the journal are synced to disk first. Windows: std flushes each copy once more after it got its name, but has no documented way to flush a folder, so whether that name survives a power cut depends on NTFS and is not guaranteed on FAT or exFAT. Both ways of Set location refuse a ticked file that is longer than in the torrent, because opening it would cut it. Recovery deletes no originals when the moved torrent no longer uses the new place, or when another saved torrent has one of those files or a file list that is not known; every torrent is saved before a move starts, so that covers one added just now. It names files a roll back leaves at the new place. A new move first finishes a journal left behind, and is refused when that fails. A finished download never waits for another move: when it must move itself, or its own files are being moved, it is handled on a later tick, and a seeding goal waits for that. Journals of older versions still load; they do not say which files the move made, so there only the length is compared.
- Autorun completion moves now go through the same relocate/verify/commit path when torrent metadata is available; if metadata is missing the move is skipped safely with a note. Finish actions (move, command and notice) do not run for a torrent whose files were all there at the first check (an import, Locate): nothing was downloaded, so only the history is updated.
- Files that Locate, Download again or bring back find are opened read-only, except this torrent's own unfinished files; in another folder than the saved one, Locate continues an unfinished file only when every byte outside its matching pieces is zero, and refuses it otherwise. The ones without a full hash check are saved in the resume (`protected`) and stay read-only through restarts and Force recheck until every piece of them verifies. If one differs from what is downloaded, the torrent stops with an error that names it. If one is not there when the torrent opens, nothing is created in its place: the torrent is held as missing files, and the file is still protected when it returns. An unticked one may have any length, and is no longer looked for once a move has left it in the old folder. Known limit: if a kept file is away when the user runs Locate, Download again or bring back, the app creates its own file there. A file the user later puts over that one is not protected.

### Episode history, quality presets and missing files (Round 2, 2026-12-23)

- **Episode download history (PT-04)**: real downloads for followed shows are recorded in `episode_history.json` with episode keys, release title, group, resolution and quality, video codec, job id, added and completion times, last known location and video file paths; an upgrade adds a record beside the old one. The Episodes button in the RSS Downloader for a followed show opens a "Downloaded episodes" dialog, newest first, with the release details, location and a presence check: "Found" when every recorded video file is present, "Partly found" when some are, "Not found" when none are and "Unknown" before completion or without a recorded location. "Show in folder" opens or reveals a present file, and "Locate…" appears on a history row whose files are not found. Records stay after a torrent is removed or the show is unfollowed, follow Set location moves and late completions, and are seeded once from tracked episodes when the file is missing (one record per shared job id, skipping holds and the already-out marker). History writes are serialized transactions with a backup; an unreadable history file is never overwritten and is reported. Removing a torrent notes its location first and keeps the jobs if history cannot be saved.
- **Reusable quality presets (PT-07)**: the show editor's "Save as preset…" stores its quality values in `quality_presets.json` under a non-blank, case-insensitively unique name, and "Manage presets…" opens a manager to create, edit, delete and assign presets to shows. Assigning a preset copies its values into every chosen show and links it, while matching still reads only the show's profile. Editing a preset updates every linked show; a direct quality edit on a show unlinks it and makes it Custom, while folder and other non-quality edits keep the link. Saving an edit or deleting a preset asks first and names the linked shows; deleting unlinks them and they keep their values, and confirming rechecks the preset and its linked shows and asks again if they changed. A damaged preset file blocks edits until repaired from the spare copy or by starting with no presets, which unlinks affected shows first and keeps a copy of the damaged file aside.
- **Missing files, Locate and Download again**: at startup a background check looks for each downloaded file by file information only, on one worker per drive, and names files that moved or changed length while the app was closed. A held torrent shows "missing files" or "partly missing" with the missing names, is looked at again every 30 ticks, and leaves the hold when its files return. The row menu offers "Locate files…" and "Download again" (or "Download missing files" on a partly missing torrent). Locate checks a chosen folder, or the torrent's own subfolder inside it, and reopens the torrent only when required files are there and nothing present mismatches; Download again checks the recorded folder and downloads the files that are missing; a present file that does not match the torrent makes it refuse. Both keep file selection, priorities, pause state and force-start, refuse folders that overlap another torrent or its claims, and never truncate or overwrite a complete file they found; only this app's own unfinished files are written to. For a removed torrent, a kept copy of the resume and tags lets "Locate…" in the Episodes dialog verify a folder and bring the torrent back with its tags. Files found by Locate, Download again or bring back stay read-only and protected until their pieces verify (see the Round 1 notes).
- **Safer Delete data**: Delete data keeps files the app never put data in, such as unticked files and replacements the check noticed, links, padding entries, files another torrent claims and names a torrent without a readable file list could own, and the note names the folder they were kept in. A full-length file of an unfinished torrent that was never opened is kept with a note. A content folder that is a link or leads outside its base is left in place and named, and an unknown file list leaves the files in place with a note.
- **Speed limits below the piece size**: limits below the piece or chunk size work because rqbit takes a requested rate-limited amount in parts no larger than one burst and re-reads the limit between parts, so peer requests and web seed fetches are delayed instead of failing.

Known limits:
- Locate for a removed torrent covers only episodes a followed show downloaded.
- If an unticked kept file changed length and another file is missing, Locate and Download again refuse the folder until that file is moved away.
- A full check (Force recheck) downloads the original again over a file the user edited.
- Delete data can still remove a file the user put in place of a ticked one: any replacement made while the torrent is open, or one of exactly the same length when it is not.
- After a move, a file the user later puts at the name of an unticked file in the new folder is not protected.
- If an unfinished file of a torrent is hard linked elsewhere, the other name changes with it.
- On the first start after updating from a version that saved no progress, a finished file swapped for a shorter one is downloaded over.
