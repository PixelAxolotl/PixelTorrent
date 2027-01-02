# Plans and history

What was planned, what shipped, and what is still open. The detailed per-slice plans, review reports, and the bug-hunt plan that used to live in the repo were removed once their work landed; they remain in git history (before the `docs: clean up plans and update docs` commit). The PT-01 to PT-48 feature backlog (`docs/tba plan.md`) went the same way once all 48 had shipped; the PT numbers in the table and in code comments refer to it.

## Shipped

| Date | Work | Where to read about it now |
|---|---|---|
| 2026-12-14 | Product design draft and review rounds | `docs/designs/pixeltorrent.md` (some sections are historical) |
| 2026-12-15 | Growth slices: save-folder picker with smart default, torrent details and peer list, global caps/share goals/queue order, RSS episode filters, feed search | `DOCS.md` 1.3 to 1.7 |
| 2026-12-15 | File picker (choose files at add time and later), RSS smart feeds and release parser, compact Torrents table with sidebar | `DOCS.md` 1.2, 1.3, 1.6 |
| 2026-12-15 | Anime automation: series matching in the RSS poll, qBittorrent import, library/organize helpers | `DOCS.md` 1.5, 1.11 |
| 2026-12-18 | Following, tags, chunk map, grouped search | `DOCS.md` 1.5, 1.8, 1.9 |
| 2026-12-18 | Rustorrent parity: automation, schedule, transfers, create torrent, encryption policy, web seeds, super-seeding | `DOCS.md` 1.10 |
| 2026-12-18 | Quiet background: notices, tray, disk guard, risky-file warning, single instance, backup, blocklist preset | `DOCS.md` 1.10, 1.12 |
| 2026-12-20 | RSS rework: All items default, Unread tab, tag bubbles, Follow backfills earlier episodes and shows up in the RSS Downloader, `--screenshots` | `DOCS.md` 1.5, 1.6 |
| 2026-12-20 | Bug-hunt audit fixes across RSS, rules, engine, stats, settings, qBittorrent import | commit `533053e` |
| 2026-12-20 | qBittorrent-style menu polish: shared menu rules (disabled reasons, accessible buttons), row Copy submenu, keyboard shortcuts, sticky tag menu, tray toggle/menu/tooltip/Pause all, resizable + resettable compact columns with last-column lock, status-row bulk Start/Stop/Remove menu, one shared removal confirmation dialog | `docs/designs/pixeltorrent.md` (Torrent table, Quiet background) |
| 2026-12-21 | Scrollable torrent Tags submenu, saved drag-to-reorder columns, aligned Trackers table | `docs/designs/pixeltorrent.md` (Torrent table) |
| 2026-12-20 | Experimental Linux and macOS builds, native storage, tray, startup, notifications and Linux file associations | [Platform notes](../README.md#linux-and-macos) |
| 2026-12-22 | Round 1: Follow customization and preview (PT-02, PT-21), why-wasn't-this-downloaded explanations (PT-05), Force recheck (PT-11), Set location with verified move and recovery journal (PT-12) | `docs/designs/pixeltorrent.md` (Round 1) |
| 2026-12-23 | Round 2: episode download history (PT-04), reusable quality presets (PT-07), missing files ("missing files" / "partly missing" status when files moved while the app was closed, Locate, Download again, bringing back a removed episode), safer Delete data (removes only files with data this app downloaded) | `docs/designs/pixeltorrent.md` (Round 2) |
| 2026-12-24 | Round 3: missing episodes (PT-01), app lock, selecting several torrents, speed group in the Add window, crash-safe backup restore, background Delete data with file checks, finish actions that survive a quit, Locate for hand-added torrents, Windows notices that stay in the notification list, macOS CI | `docs/designs/pixeltorrent.md` |
| 2026-12-24 | BitTorrent v2 and hybrid torrents: engine support ported into the rqbit fork from ikatson/rqbit PR 748, plus magnet intake, checking and copy link in the app | `docs/designs/pixeltorrent.md` |
| 2026-12-24 | VPN kill switch (PT-31): torrent traffic bound to the chosen adapter, downloads pause when it drops and resume when it returns | `docs/designs/pixeltorrent.md` (VPN) |
| 2026-12-24 | Safety fixes: finished pieces saved on pause, quit and every ten seconds, Delete data keeps a file that replaced the torrent's at the same size, waiting links saved sealed and with what was chosen for them | `docs/designs/pixeltorrent.md` (Round 3) |
| 2026-12-24 | Airing calendar (PT-08): Calendar tab, AniList schedule (off by default), my list, follow and auto-follow from the calendar | `DOCS.md` 1.2, `docs/designs/pixeltorrent.md` |
| 2026-12-25 | Tidy library (PT-03): finished episodes of followed shows get a place in a library folder that no torrent may use, by hard link or copy; replaces the draft on `feat/round-2-library` | `docs/designs/pixeltorrent.md` (Tidy library) |
| 2026-12-25 | Fast extension (BEP 6) in the rqbit fork: "have all" / "have none", rejects instead of disconnects, pieces a peer allows while it chokes us; works beside BitTorrent v2 | `docs/designs/pixeltorrent.md` |
| 2026-12-25 | Preferred codec choice in the Follow dialog | `DOCS.md` 1.5 |
| 2026-12-25 | Small fixes: Locate no longer held up by an offline drive, shows follow a feed whose address changed, speed group restored by Locate, running batches not listed as removed, message when uTP cannot start | `docs/WIP-TODO.md` for what is left |
| 2026-12-25 | Stalled download flag (PT-13), disk space forecast per drive (PT-18), Feed health view (PT-25) | `DOCS.md` 1.7, `docs/designs/pixeltorrent.md` |
| 2026-12-25 | Smart queue (PT-14), torrent priorities (PT-17), trackers from a second copy (PT-19), Activity tab (PT-44) | `docs/designs/pixeltorrent.md` |
| 2026-12-25 | Speed graph (PT-41), command palette (PT-42), saved filters (PT-43), column layouts (PT-48) | `docs/designs/pixeltorrent.md` |
| 2026-12-25 | A minimized window stays on the taskbar | `DOCS.md` 1.1 |
| 2026-12-25 | Settings search (PT-47), short release names in the torrent list, faster window close | `docs/designs/pixeltorrent.md` |
| 2026-12-25 | Hybrid and v2 torrent creation; tidy library follow-ups (retry, multi-episode files, copy instead of link); hybrid duplicates under either hash; calendar matches later seasons of shows not followed yet | `DOCS.md` 1.10, `docs/designs/pixeltorrent.md` |
| 2026-12-25 | Show aliases, season limits, tag rules, OPML import and export (PT-23, 24, 27, 30) | `DOCS.md` 1.5 |
| 2026-12-25 | Download history, RSS rule testing, approval inbox (PT-06, 26, 28) | `DOCS.md`, `docs/designs/pixeltorrent.md` |
| 2026-12-25 | Per-show download settings, ranked release groups, catch-up (PT-09, 22, 29); episodes already on disk (PT-10) | `DOCS.md` 1.5, `docs/designs/pixeltorrent.md` |
| 2026-12-25 | Calendar bookmarks with Bookmarked and All views; Follow "No preference" means none; the tidy library adds already finished episodes; layout and wording fixes | `DOCS.md` 1.2 and 1.5 |
| 2026-12-25 | System theme and accent colors, keep awake while downloading, after-download actions, Windows taskbar progress (PT-45, 46, 40, 34, 33) | `DOCS.md` 1.10 and 1.13 |
| 2026-12-25 | Engine: quiet peers are no longer dropped after 10 seconds (leechers with nothing to ask for yet, seeds that have not unchoked us), and a piece taken over from another peer keeps the blocks that had arrived; resuming just as the file check ends no longer breaks the download | rqbit fork, `tests/e2e_idle_peers.rs`, `tests/e2e_start_race.rs` |
| 2026-12-25 | Several magnet links at once (PT-15), offering copied magnet links, off by default (PT-36), Reduced mode for a while (PT-20) | `DOCS.md`, `docs/designs/pixeltorrent.md` |
| 2026-12-25 | Skipping samples, extras and file types (PT-16), portable mode (PT-35), Notices tab (PT-37), metered networks (PT-38), all off until turned on except the Notices tab | `DOCS.md`, `docs/designs/pixeltorrent.md` |
| 2026-12-26 | Update notice: a newer GitHub release shows beside the tabs until closed, and is listed under Notices | `DOCS.md` |
| 2026-12-26 | More Add window options: files listed on opening, tags, queue priority, seeding goals, pieces in order, free space | `docs/designs/pixeltorrent.md` |
| 2026-12-26 | Peer countries work with only the switch: a DB-IP Lite database is built in; an own `.mmdb` file still takes priority | `DOCS.md`, `docs/designs/pixeltorrent.md` |
| 2026-12-26 | Release preparation: Windows exe without the Visual C++ files, start without IPv6, license notices in the app, full source zip | `DOCS.md` Before a Release, 1.10 |
| 2026-12-26 | Audit round. Fixes: command injection through a torrent name in the Windows completion command, NAT-PMP asked for UDP instead of TCP, feeds that carry the torrent as an enclosure, `.torrent` files over 1 MiB, magnet links with an absurd file range, per-torrent limits off by 2.4%, active time and totals counted short. Faster: feeds fetched together and off the worker thread, no write without a change. New: web addresses and info hashes in the add box, several `.torrent` files at once, top and bottom of the queue, Save .torrent file, size of the selection, filter by words or info hash | `DOCS.md` 1.2 to 1.5, `docs/designs/pixeltorrent.md` |
| 2026-12-26 | Engine fixes in the rqbit fork: a piece being checked when a pause comes is fetched again instead of left missing, the list of finished pieces is saved on pause, waiting previews no longer block disk writes, HTTP trackers are asked at their normal interval, data already on disk is not announced as downloaded, size limits for tracker answers and `.torrent` addresses, UPnP opens the UDP port for uTP | `DOCS.md` 1.10, `docs/WIP-TODO.md` |
| 2026-12-26 | Names that would leave the download folder on Windows are refused; the title bar follows the app's theme | `docs/designs/pixeltorrent.md` |
| 2026-12-27 | Windows UI test: clicks through the real app on a GitHub Windows runner | `DOCS.md` Before a Release, `tools/windows-ui/` |
| 2026-12-29 | Less work every tick and while the window is hidden, `.torrent` files fetched side by side; paused selections, small sizes, seen releases, drive warnings and a stale port file corrected; a blocklist that failed to load no longer blocks every peer for good | `DOCS.md` |
| 2026-12-30 | Seeding torrents show upload speed and peers; licenses in an in-app window; Add window and feed refresh hardening; file choices and priorities of unopened torrents can be edited | `DOCS.md` |
| 2027-01-01 | Opening a torrent with several files asks which one on the Torrents tab too | `docs/designs/pixeltorrent.md` |

The anime-automation plan's TVDB metadata lookup and per-series caps were not built.

## Open

See `docs/WIP-TODO.md` for the live list.

## Decided against

- Indexer search: search stays scoped to your own feeds.
- Upgrade-on-better-release.
- A built-in player, a plugin marketplace, cloud accounts and sync, an embedded browser, AI recommendations and a full media server.
