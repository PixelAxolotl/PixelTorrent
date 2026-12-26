# WIP / TODO

Open items that are wanted but not built yet. Shipped work and past plans are summarised in `docs/PLANS.md`.

## Bigger features

- **LEDBAT for uTP**: optional. `librqbit-utp` 0.7 (a crates.io crate, not part of the fork) only has CUBIC, and its controllers cannot be replaced from outside. It needs a fork of that crate, or support upstream. An earlier version was lost with rqbit commit `c949afb`; the plan is on branch `feat/protocol-support`.
- **Calendar follow-ups**: Sub/Dub labels (AniList has no such data). A later season is read from its AniList name ("2nd Season", "Season 3", "II"); one without such a marker, split into parts, or released with numbers counting on from season 1 is not matched before the show is followed.

## Engine faults to fix in the rqbit fork

Found by reading the fork and open upstream reports (2026-12-26); not reproduced here. Each needs a commit in the fork first.

- `piece_tracker.rs` `into_chunks`: a piece whose last block arrived just before a pause is not queued again (upstream #773), so the torrent stops short of 100% until a recheck.
- `torrent_state/live/mod.rs` `pause`: the list of finished pieces is not saved, up to 16 MiB is fetched again after a crash (upstream #735).
- `tracker_comms.rs`: HTTP trackers are asked every `min interval` instead of every `interval` (upstream #730). Private trackers may object.
- `streaming.rs`: about eight open preview streams that wait for data can hold up every disk write (upstream PR 777).
- `tracker_comms.rs` and `session.rs`: tracker answers and `.torrent` addresses are read without a size limit (upstream PR 775 and 776). `magnet.rs` expands `so=` ranges without one; the app refuses such links itself.
- `upnp`: only TCP is mapped, so uTP peers cannot connect in.
- `session.rs`: data already on disk is announced to trackers as downloaded (upstream #793), which can hurt the ratio of imported torrents on a private tracker.

## Ideas

- An "Ask trackers again now" button; no table refresh while the window is hidden.
- Delete to the recycle bin or trash; a seeding limit by idle time; renaming a tag; a mark on torrents whose trackers all fail; taking a PROPER or REPACK over the first release.

## Known small issues

- A hybrid added twice by magnet links of its two hashes before either has fetched its metadata is listed twice.

- Tag rules by feed miss a download released after a preferred-group wait, and one added by hand from a feed.

## Seen in testing, to check again

Real downloads on Windows (2026-12-25) showed a v2 torrent stuck at 98.4% for about 90 seconds, a lot of discarded data (up to 49.7 MB of 254.7 MB) and no upload at all. Two faults in the engine that can cause these were then found with scripted local peers and fixed (see `docs/PLANS.md`). None of it has been measured again on a real swarm:

- Upload: a short test on a well-seeded torrent may also simply find nobody to upload to, and with a VPN that does not forward ports (Mullvad) other peers cannot connect to us.
- Discarded data: pieces taken over from a slow peer still throw away the blocks that were on their way, so some is expected.
- A stall near the end: rqbit has no endgame mode (asking several peers for the last blocks), so a slow peer can still hold up the last pieces for a while.

## Not tested yet

- The audit round of 2026-12-26: NAT-PMP with a real router (checked against a stand-in and libnatpmp's constants), the completion command and the file dialogs on Windows by hand, UDP reachability for uTP.
- The backlog features (PT numbers in `docs/tba plan.md`) built on 2026-12-25 have not been tried by hand on Windows. Most were tried on Linux under a virtual display or by tests only. In particular:
  - Stall flag and disk space forecast (the Windows drive and file-size calls).
  - Priorities, tracker question, Activity tab, and the smart queue with really stalled torrents.
  - Speed graph, command palette, saved filters, column layouts, settings search.
  - Several magnet links, copied-link offers (Windows has its own clipboard code) and temporary speed limits.
  - File skipping and the Notices tab.
  - Show names and seasons, tag rules, OPML import and export.
  - Download history, rule testing and approvals, also with a real feed.
  - Per-show download settings, ranked groups, catch-up and episodes already on disk.
- Hybrid and v2 torrent creation in the running app and with other clients (the v2 info hash was checked against libtorrent 2).
- Tidy library follow-ups (retry, multi-episode files, copy setting) in the running app.
- Calendar later-season matching against real feeds.
- Taskbar progress, keep awake, Sleep, Hibernate, Shut down and the System theme on Windows (they compile in CI; only Quit, its countdown and Cancel were tried, on Linux).
- Metered networks on a real metered connection (Windows or NetworkManager); tested with a stand-in `busctl`.
- Portable mode on Windows and from a USB drive.
- On Windows by hand: window look, tray, minimizing, lock on minimize, Start at login and the tidy library.
- The fixes made after testing (calendar views and bookmarks, the Add window in `--screenshots`, Follow, tidy library, layout and wording) on Windows.
- Clicking the bookmark of a followed show in the running app.
- The Fast extension (BEP 6) with clients other than libtorrent 2.1 (local peers, and a few real downloads).
- VPN kill switch: packet capture on Windows (a Mullvad disconnect paused and resumed downloads, checked by sampling), RSS checks during a drop. DNS lookups are not bound to the adapter.
- The tidy library with a real second drive or one without hard links (only simulated).
- The Calendar tab through a proxy, and on macOS; with real AniList data it was tried in the running app on Linux.
- Importing a real qBittorrent library.
- The window on a real Linux desktop (tried only on a virtual display) and on macOS.
- Locking when the window is minimized on macOS and Linux with X11, and whether the old content shows for a moment there when it is restored.
- "Start at login" and opening `.torrent` files and magnet links from Windows.
- A real network drive that is slow or goes offline (only simulated), and Windows shutting down during a delete.

## Housekeeping for Pixel

- Do not go back to a version before round 3 after using it: the old version drops skips and removal marks when it saves the history file.
- Try the new build with real data, then delete the three backups in `%LOCALAPPDATA%`: `PixelTorrent-backup-2026-12-24`, `PixelTorrent-backup-before-round-3` and `PixelTorrent-backup-before-minimize-lock`.

## Suggested order

1. Check by hand on Windows what is listed under Not tested yet.
