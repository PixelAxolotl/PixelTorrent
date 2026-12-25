# WIP / TODO

Open items that are wanted but not built yet. Shipped work and past plans are summarised in `docs/PLANS.md`.

## Bigger features

- **Tidy library (PT-03)**: organize finished episodes into `Show/Season 01/`. A first version is on local branch `feat/round-2-library` (`6440164`), not merged: removing, moving or repairing could still lose library files in rare cases, because torrents and library files may share folders.
  - Next step: design it so they never share. A library folder may not equal, contain or lie inside a download, move or torrent folder, and adding, moving and Locate refuse library folders, current and former. Data deletes check that short folder list and refuse if it cannot be read.
  - Moves need an exclusive staging file, publishing without replacing, and a rollback that only removes files the move created.
  - Settle first: what happens for people whose library would be inside their download folder.
- **Creating v2 / hybrid torrents**: Create torrent makes v1 only.
- **Fast extension (BEP 6) and LEDBAT for uTP**: optional. An earlier version was lost with rqbit commit `c949afb`; the plan is still on local branch `feat/protocol-support`.
- **Codec preference prompt on Follow**: undecided.
- **Calendar follow-ups**: Sub/Dub labels (AniList has no such data); matching releases that number a later season when the show is not followed yet (only season 1 or no season is matched).

## Known small issues

- Hybrid torrents list their `.pad` padding files among the files.
- A hybrid already added from its `.torrent` or `btih` link is not recognised as a duplicate when added again from a `btmh`-only magnet.
- BitTorrent v2 has not been tried in the running app or against other clients' swarms.
- Quitting can lose up to 16 MB of progress per unfinished torrent, which is then downloaded again: rqbit saves its list of finished pieces only every 16 MB. Older than round 3.
- Locate looks up the folder of every other torrent with no time limit, so a drive that is offline holds up Locate and Download again.
- Changing a feed's address does not update shows that are limited to that feed.
- A removed torrent that is brought back gets its tags again, but not its speed group.
- An episode of a batch that has its own earlier, removed download can stay listed as "Removed before it finished".
- A file of the same size that is put in place of a torrent's own file before Delete data is confirmed is deleted with it.
- Links that wait for the Add window are saved as plain text, also with the app lock on, and lose their chosen folder, ticks and speed group at a restart.
- With a fixed listen port that another program holds, uTP can be off without a message.
- `--screenshots` does not include the Add window or the Backup and Restore buttons.

## Not tested yet

- VPN kill switch: cutting off a live transfer with real peers, packet capture, RSS checks during a drop. DNS lookups are not bound to the adapter.
- The Calendar tab inside the running app against the real AniList service (the client's search, season list, air times and poster download were checked on their own), through a proxy, and on Windows and macOS.
- Downloads from real internet peers, and importing a real qBittorrent library.
- The window on Linux and macOS (CI only builds the app and runs the tests there).
- Locking when the window is minimized on macOS and Linux with X11, and whether the old content shows for a moment there when it is restored.
- "Start at login" and opening `.torrent` files and magnet links from Windows.
- A real network drive that is slow or goes offline (only simulated), and Windows shutting down during a delete.
- Upgrading a profile written by the version before round 3 in the running app (only covered by tests).

## Housekeeping for Pixel

- Do not go back to a version before round 3 after using it: the old version drops skips and removal marks when it saves the history file.
- Try the new build with real data, then delete the backup in `%LOCALAPPDATA%\PixelTorrent-backup-2026-12-24`.

## Suggested order

1. Try the round 3 build with real data.
2. Fix the progress lost at quit.
3. Design tidy library (PT-03).
