# WIP / TODO

Open items that are wanted but not built yet. Shipped work and past plans are summarised in `docs/PLANS.md`.

## Bigger features

- **LEDBAT for uTP**: optional. `librqbit-utp` 0.7 (a crates.io crate, not part of the fork) only has CUBIC, and its controllers cannot be replaced from outside. It needs a fork of that crate, or support upstream. An earlier version was lost with rqbit commit `c949afb`. Neither that commit nor its plan branch `feat/protocol-support` is in the repositories any more, so it starts from scratch.
- **Calendar follow-ups**: Sub/Dub labels (AniList has no such data). A later season is read from its AniList name ("2nd Season", "Season 3", "II"); one without such a marker, split into parts, or released with numbers counting on from season 1 is not matched before the show is followed.

## Engine faults to fix in the rqbit fork

Each needs a commit in the fork first.

- A preview opened within a fraction of a second after the download of the selected files ends can find its only seeder gone for good ("peer was in a wrong state Queued, ignoring it forever" in the log). Seen in a scripted test (2026-12-26); an older fault.

## Ideas

- An "Ask trackers again now" button.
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

The Windows UI test (`tools/windows-ui`, passed on `48eff99`, 2027-01-01) clicks through opening links and `.torrent` files from Windows, closing and Windows shutdown while downloading, qBittorrent import with a made-up library, the title bar and System theme, tray, Start at login, app lock, portable mode, feeds with the tidy library, and calendar bookmarks. What it does not cover:

- The engine fixes of 2026-12-26 against a real tracker (announced amounts, announce interval) and the UDP port mapping of UPnP against a real router; both only against local stand-ins.
- The audit round of 2026-12-26: NAT-PMP with a real router (checked against a stand-in and libnatpmp's constants), the completion command and the file dialogs on Windows by hand, UDP reachability for uTP.
- The features built on 2026-12-25 have not been tried by hand on Windows. Most were tried on Linux under a virtual display or by tests only. In particular:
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
- Taskbar progress, keep awake, Sleep, Hibernate and Shut down on Windows. The Windows UI test only screenshots the taskbar progress and checks none of it.
- Metered networks on a real metered connection (Windows or NetworkManager); tested with a stand-in `busctl`.
- Portable mode from a USB drive.
- On Windows by hand: window look, minimizing without the app lock, a real sign-out and login with Start at login.
- The fixes made after testing (calendar views and bookmarks, the Add window in `--screenshots`, Follow, tidy library, layout and wording) on Windows.
- Clicking the bookmark of a followed show in the running app.
- The Fast extension (BEP 6) with clients other than libtorrent 2.1 (local peers, and a few real downloads).
- VPN kill switch: packet capture on Windows (a Mullvad disconnect paused and resumed downloads, checked by sampling), RSS checks during a drop. DNS lookups are not bound to the adapter.
- The tidy library with a real second drive or one without hard links (only simulated).
- The Calendar tab through a proxy, and on macOS; with real AniList data it was tried in the running app on Linux.
- Importing a real qBittorrent library.
- The window on a real Linux desktop (tried only on a virtual display) and on macOS.
- Locking when the window is minimized on macOS and Linux with X11, and whether the old content shows for a moment there when it is restored.
- A real network drive that is slow or goes offline (only simulated), and Windows shutting down during a delete.

## Housekeeping for Pixel

- Do not go back to a version before round 3 after using it: the old version drops skips and removal marks when it saves the history file.

## Suggested order

1. Check by hand on Windows what is listed under Not tested yet.
