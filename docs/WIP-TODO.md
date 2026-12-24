# WIP / TODO

Open items that are wanted but not built yet. Shipped work and past plans are summarised in `docs/PLANS.md`.

## Bigger features

- **VPN binding**: bind torrent traffic to a chosen VPN network adapter so nothing leaks when the VPN drops. Waiting on details from Pixel (which VPN/adapter, kill-switch behaviour).
  - rqbit has `bind_device_name`, but `librqbit-dualstack-sockets` 0.7 returns `BindDeviceNotSupported` on Windows, so Windows support has to be added there first. Feed downloads and name lookups need their own handling.
- **Tidy library (PT-03)**: organize finished episodes into `Show/Season 01/`. A first version is on local branch `feat/round-2-library` (`6440164`), not merged: removing, moving or repairing could still lose library files in rare cases, because torrents and library files may share folders.
  - Next step: design it so they never share. A library folder may not equal, contain or lie inside a download, move or torrent folder, and adding, moving and Locate refuse library folders, current and former. Data deletes check that short folder list and refuse if it cannot be read.
  - Moves need an exclusive staging file, publishing without replacing, and a rollback that only removes files the move created.
  - Settle first: what happens for people whose library would be inside their download folder.
- **BitTorrent v2 / hybrid torrents**: wait for upstream rqbit (decided 2026-12-24).
- **Fast extension (BEP 6) and LEDBAT for uTP**: optional. An earlier version was lost with rqbit commit `c949afb`; the plan is still on local branch `feat/protocol-support`.
- **Codec preference prompt on Follow**: undecided.
- **Airing schedule / calendar**: later, after the app is solid (anime skips weeks, so it needs its own design).

## Known small issues

- Quitting can lose up to 16 MB of progress per unfinished torrent, which is then downloaded again: rqbit saves its list of finished pieces only every 16 MB. Older than round 3.
- Locate looks up the folder of every other torrent with no time limit, so a drive that is offline holds up Locate and Download again.
- Changing a feed's address does not update shows that are limited to that feed.
- A removed torrent that is brought back gets its tags again, but not its speed group.
- An episode of a batch that has its own earlier, removed download can stay listed as "Removed before it finished".
- A file of the same size that is put in place of a torrent's own file before Delete data is confirmed is deleted with it.
- Links that wait for the Add window are saved as plain text, also with the app lock on, and lose their chosen folder, ticks and speed group at a restart.
- `--screenshots` does not include the Add window or the Backup and Restore buttons.

## To decide

- Should minimizing to the taskbar lock the app when "minimize to tray" is off? Today it does not; Settings says when it locks.

## Not tested yet

- Downloads from real internet peers, and importing a real qBittorrent library.
- The window on Linux and macOS (CI only builds the app and runs the tests there).
- "Start at login" and opening `.torrent` files and magnet links from Windows.
- A real network drive that is slow or goes offline (only simulated), and Windows shutting down during a delete.
- Upgrading a profile written by the version before round 3 in the running app (only covered by tests).

## Housekeeping for Pixel

- Do not go back to a version before round 3 after using it: the old version drops skips and removal marks when it saves the history file.
- Try the new build with real data, then delete the backup in `%LOCALAPPDATA%\PixelTorrent-backup-2026-12-24`.
- After round 3 is merged: merge `fix/round-3` into the rqbit fork's `main`, then delete local branches `feat/add-speed-group`, `feat/round-2-missing` and `feat/round-3*`. Keep `feat/round-2-library` and `feat/protocol-support`.
- Drop the stash `settings-scroll-backup`: checked, all of it is already in the app.

## Suggested order

1. Try the round 3 build with real data.
2. Fix the progress lost at quit.
3. VPN binding, then design tidy library (PT-03).
