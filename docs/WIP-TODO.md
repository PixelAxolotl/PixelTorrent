# WIP / TODO

Open items that are approved or wanted but not built yet. Shipped work and past plans are summarised in `docs/PLANS.md`.

- **VPN binding**: bind torrent traffic to a chosen VPN network adapter so nothing leaks when the VPN drops. Waiting on details from Pixel (which VPN/adapter, kill-switch behaviour).
- **App lock**: optional lock (PIN/password) to open the window or reveal downloads. Not designed yet.
- **BitTorrent v2 / hybrid torrents**: needs SHA-256 merkle hashing in the piece layer; wait for upstream rqbit.
- **Add-torrent speed group**: written on local branch `feat/add-speed-group`, not merged.
- **Codec preference prompt on Follow**: undecided.
- **Airing schedule / calendar**: later, after the app is solid (anime skips weeks, so it needs its own design).
- **Tidy library (PT-03)**: organize finished episodes into `Show/Season 01/`. A first version is on local branch `feat/round-2-library` (`6440164`), not merged: removing, moving or repairing could still lose library files in rare cases, because torrents and library files may share folders.
  - Next step: design it so they never share. A library folder may not equal, contain or lie inside a download, move or torrent folder, and adding, moving and Locate refuse library folders, current and former. Data deletes check that short folder list and refuse if it cannot be read.
  - Moves need an exclusive staging file, publishing without replacing, and a rollback that only removes files the move created.
  - Settle first: what happens for people whose library would be inside their download folder.
- **Missing episodes (PT-01)**: list gaps in followed shows and request single episodes. Built and tested on local branch `feat/round-2-missing` (`7745201`), not merged: one known problem is left.
  - `EpisodeHistory::record_download` adds new episode keys to an existing row for the same show and torrent. If that row is already completed, the new episodes count as downloaded at once, and stay so if the new attempt fails or is removed.
  - Next step: never add keys to a completed row; keep them on an unfinished record of the new attempt until it completes. Test: finish a torrent with E03, remove it, add it again with E04, remove it unfinished; E03 stays downloaded, E04 is missing. Then review that change and merge.
- **Logo in the app**: `logo.svg` / `logo-dark.svg` exist in the repo root but are not yet the app, tray, or README icon.

## Small issues found in the round 2 live check

- Create torrent without trackers writes an empty announce-list.
- An unticked file leaves an empty 0-byte file on disk.
- The sidebar counts complete torrents as Seeding, Statistics counts them as Finished.
- Set location leaves the empty old folder behind, or a small partial piece of an unticked file in it.
- Importing changes the modified time of complete files (content unchanged).
- The Shows list says "episodes 1 to 5" although one in between is not in the feed.
- The presets form can be taller than the window, and Close drops what was typed.
- Screenshots: the details shots are identical when no torrent is selected.
- A located torrent whose unticked kept file grew is hashed fully at every start.
- Restoring a backup can leave a mix of old and new files after a power cut: it needs a restore marker that startup finishes or rolls back.
- Delete data runs on the UI thread, so a disconnected network drive can freeze the window.
- A download rule deleted or turned off while a feed check is running can still add one torrent.
- Quitting while a finished torrent waits for another move to end skips its automatic move, finish command and history entry.
- After updating from a version before round 2, a finished and paused torrent with a file ticked later and still incomplete shows as missing files.
