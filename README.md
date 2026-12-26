<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="logo-dark.svg">
    <img src="logo.svg" alt="PixelTorrent logo" width="96">
  </picture>
</p>

# PixelTorrent

**A desktop torrent client that follows your shows and downloads new episodes for you.**

PixelTorrent handles `.torrent` files and magnet links with a multi-connected Rust engine built on rqbit, wrapped in a pixel-styled Slint interface. It is made for the way a lot of people actually use BitTorrent: subscribe to RSS feeds, pick the shows you care about, and let the next episode arrive without hunting through listings every week.

It also works as a straightforward everyday client. You get a queue with speed limits, file selection, seeding goals, tags, search across everything your feeds have already listed, detailed peer and piece views, optional proxy and blocklist controls, and an importer for moving your torrents over from qBittorrent.

> **Platforms:** Windows 10 and 11 (64-bit), plus experimental Linux and macOS source builds. PixelTorrent is an early development build, so features, settings, and saved data can change between updates.

> **Network Safety Note:** PixelTorrent connects directly to BitTorrent peers, trackers, and (when enabled) the DHT, so your IP address is visible to the swarm. Optional proxy, blocklist, and country lookup settings are available, but the app does not include a VPN (it can limit torrent traffic to one you already run, in Settings > Advanced). Download only material you have the right to download.

---

## What You Can Do

- **Download magnets and `.torrent` files.** Paste a magnet link, pick a `.torrent` file, or drop one onto the window. Choose a destination, content layout, start-paused, and file priorities (H / N / L), and change included files later.
- **Line up a queue and control speed.** Pick how many downloads run at once, reorder waiting torrents, set per-torrent and total connection limits, and cap upload and download speeds. A speed pill in the top bar switches between Normal and Reduced presets.
- **Seed on your own terms.** Stop seeding at a share ratio, after a number of minutes, or whichever comes first. A goal can pause the torrent, or remove it from the list while keeping its files.
- **Follow shows from RSS feeds.** Add one or more feeds, let PixelTorrent sort items into shows, and press Follow. A preview lets you pick all cached episodes, future episodes only, or a starting episode before confirming. After that, new episodes download automatically, with an optional quality ceiling, per-show folders, and tags.
- **See what airs when.** A weekly calendar shows your bookmarked and followed shows, or everything airing that week, with optional air times and posters from AniList (off until you turn it on).
- **Keep track of episodes.** See what was downloaded, spot gaps, fetch or skip missing episodes, share quality presets between shows, and optionally have finished episodes appear in a tidy `Show/Season` library.
- **Automate picks with RSS Downloader rules.** Build simple checkbox rules or advanced rules with show names, episode patterns, quality, source, codecs, release group, include/exclude text, regex, custom save path, and layout. A live preview shows which cached releases match.
- **Search what your feeds already found.** Search is offline against your cached feed releases. Results group by show and episode, highlight a recommended release, and let you narrow by quality, video, audio, source, group, and tag.
- **Inspect a torrent from the inside.** Select a torrent to see progress, speeds, connections, share ratio, piece map, file list, connected peers with optional country data, and tracker status. Force recheck verifies files and repairs missing or damaged pieces; Set location moves data or points a torrent at files already moved.
- **Tag torrents and shows.** Add tags to individual torrents or to a followed show so new automatic downloads inherit them. Tags filter the torrent sidebar, and show tags filter Search results.
- **Stay in control of the queue.** Priorities, a smart queue that works around stalled downloads, saved filters and column layouts, a speed graph, a command palette (Ctrl+K) and a settings search.
- **Fine-tune following.** Rank release groups, catch up on older episodes a few per day, set per-show download settings and other names, skip episodes you already have on disk, review a download history, and have chosen rules ask before downloading.
- **Bring your torrents over from qBittorrent.** Preview an import from qBittorrent's backup data, keep your files in place, and skip what PixelTorrent already has.
- **Tune connections, privacy, and looks.** Control listening, UPnP, NAT-PMP, IPv4-only, uTP, DHT, LSD, tracker behavior, SOCKS/HTTP proxy routing, blocklists, and optional GeoIP country lookup. Follow the system theme or pick light or dark, choose an accent color and follow lifetime statistics.
- **Lock the screen.** Optionally set a PIN or password in Settings > App lock to hide the window's contents. It is a privacy screen, not encryption; downloads and feeds keep running.
- **Download only over your VPN.** Bind torrent traffic to your VPN adapter; downloads pause if it drops. DNS lookups are not bound.
- **Use newer and automated features.** BitTorrent v2 and hybrid torrents, a watch folder, actions on completion, speed schedules and groups, torrent creation, backup and restore.

---

## Linux and macOS

Install stable Rust with [rustup](https://rustup.rs/). On Ubuntu 24.04, install the build and desktop dependencies with:

```sh
sudo apt install build-essential cmake pkg-config libssl-dev libxkbcommon-x11-0 libgl1-mesa-dri libx11-xcb1 xdg-utils libnotify-bin libglib2.0-bin
```

On macOS, install the Xcode command line tools with `xcode-select --install`. On either platform, from the repository root:

```sh
git submodule update --init --recursive
cd app
cargo run --locked
```

Use `cargo build --release --locked` for normal download speeds. Run `target/release/pixeltorrent` from its permanent location before enabling login startup or registering Linux default handlers. On macOS, open torrents inside the app or paste magnets; the standalone binary does not register as a default app.

Linux stores data in `$XDG_DATA_HOME/pixeltorrent` (default `~/.local/share/pixeltorrent`); macOS uses `~/Library/Application Support/pixeltorrent`. Downloads default to the `downloads` subfolder. On Linux, tray mode needs a StatusNotifier host and `gdbus`. Without one, closing saves and exits, and login startup shows the window.

## The Windows SmartScreen Warning

PixelTorrent is not code-signed, so Windows may say "Windows protected your PC" the first time you open a downloaded copy. That means Microsoft does not know the file yet, not that something was found in it. If you downloaded it from this repository, choose **More info**, then **Run anyway**. You can also [build it yourself](DOCS.md#building-and-running).

## Quick Start

1. **Launch PixelTorrent.** On Windows, run `PixelTorrent.exe` from the repository root or your build output. Settings and state live under `%APPDATA%\pixeltorrent`, and the default download folder is `%APPDATA%\pixeltorrent\downloads` unless you change it in Settings > Downloads. Closing the window saves your queue, settings, and statistics (or keeps the app in the tray, if you turn that on).

2. **Add your first download.** On the Torrents tab, paste a magnet link into the box at the top and press Enter or click Add. To use a `.torrent` file, click `Open torrent.`, or drop the file from your file manager onto the window.
   - In the Add window, choose the download folder, content layout and files, and optionally tags, priority and seeding goals.
   - Tick Start paused if you want to review it before it runs.
   - Expand the file list to untick files or click priorities to cycle H (high), N (normal), and L (low).
   - Click Add torrent. For a magnet, the file list fills in once peers return metadata; you can also choose files later with the Files button.

3. **Follow a show.** Open Following and click Add a feed.
   - Paste the RSS or Atom feed URL, optionally give it a display name, pick a quality ceiling, and choose whether each show gets its own folder.
   - Click Add feed, then Update all. Press Follow series on any item of a show you want.
   - Check the preview: choose all cached episodes, future episodes only, or a starting episode, then Confirm. Cancel leaves the show untouched.
   - Following queues the releases shown in the preview, then newer episodes download on their own. Specials can be assigned by hand under Not recognised.
   - Click Tags on a show card to give future downloads of that show tags.

4. **Set speed and seeding.** Click the speed pill in the top right to toggle between Normal and Reduced modes, or right-click it to edit both presets. In Settings > Speed and Settings > Seeding, choose caps in KiB/s (0 means no limit) and optional seeding goals.
   - Seeding stops when either the ratio or the minutes goal is reached, whichever comes first.
   - Tick the remove option to take a finished torrent off the list at its goal while keeping the files.

5. **Import from qBittorrent (optional).** Close qBittorrent first so both apps do not write to the same files at once. Go to Settings > Import, click `Find my qBittorrent torrents` (or `Choose a folder.`), check the preview, tick the missing-file option if you want those too, and click Import.

---

## Tour of the Workspace

The top bar switches between five views. The Torrents and Following tabs carry count badges, and the bottom status line shows errors, notices, and import results.

| Area | What it is for |
|---|---|
| **Torrents** | The main download list. Paste or drop torrents at the top, filter by name, pause or resume, open Files, reorder the queue, Remove or Delete data, and switch between compact and expanded rows. The left sidebar filters by All, Downloading, Seeding, Finished, or Needs attention, plus tags. Sort by any column from the menu and show or hide columns. |
| **Following** | Your RSS feeds and everything they contain. Tabs: All items (the raw cached releases, the default), Unread, Following (shows you follow), All shows (everything found in the feed), and Not recognised (items without a show or episode). Manage feeds, follow or unfollow shows, assign loose items with Choose show, and open RSS Downloader. |
| **Calendar** | A week of episodes: your bookmarked and followed shows, or everything airing. |
| **Search** | Offline search over cached feed releases. Results are grouped by show and episode with a Recommended pick and an expandable list of other releases. Chips filter by Quality, Video, Audio, Source, Group, and Tags. |
| **Settings** | One long page: downloads, import, feeds, speed and seeding, appearance, background behaviour, app lock, statistics, automation, schedule, transfers, torrent creation and advanced network options. |

The details pane sits below the torrent table and has five tabs:

| Tab | What it shows |
|---|---|
| **Overview** | State, size and progress, transfer times, connections, speeds and limits, totals, share ratio, wasted data, popularity, piece count, dates, info hash, save path, creator, comment, and tags. |
| **Chunks** | A square-by-square piece map with downloaded, partly downloaded, and still-needed states. |
| **Files** | Files inside the torrent with live include/exclude checkboxes and priorities. |
| **Peers** | Connected peers with address, connection type, flags, client, progress, speeds, totals, and optional country. |
| **Trackers** | Tracker URLs with tier, protocol, status, peer counts, downloaded count, message, and next announce time. |

---

## Everyday Tips & Shortcuts

- **Use the add box for everything fast.** Paste a magnet link and press Enter to stage it without reaching for a button. The `Open torrent.` button and the context menu's `Open torrent file.` both launch the `.torrent` picker.
- **Drop one `.torrent` at a time.** Dropping a `.torrent` on the main window opens the Add window. Only `.torrent` files are accepted; finish or cancel the open Add window before dropping another.
- **Start paused for big or messy torrents.** You can inspect included files, exclude unwanted extras, and set L priority on files you do not need quickly before the download starts.
- **Change files after adding.** Select a torrent and click the Files button, or right-click it and choose Choose files. Toggles take effect live.
- **Pick the right content layout.** Original keeps the torrent's own layout (single files land in the save folder, multi-file torrents keep their named folder). Create subfolder always wraps the content in a folder named after the torrent. Don't create subfolder targets the save folder itself; for multi-file torrents the engine still preserves the torrent's internal folder layout.
- **Reordering starts with Queue sort.** The Move up and Move down buttons are enabled only when the list is sorted by Queue. Waiting torrents run in that order as active slots open up.
- **Use the speed pill often.** Left-click toggles Normal and Reduced. Right-click edits the four preset caps; 0 means unlimited. Changes save as soon as you click `Save presets`.
- **Remove keeps files; Delete data does not.** Remove from list or the context menu's Remove from list leaves downloaded data alone. Delete data asks for confirmation, then removes the torrent's downloaded content safely using its recorded folder and layout. Existing files in the target folder are hash-checked and adopted instead of causing a duplicate-file error.
- **Follow is the automatic switch.** A show in All shows does not download just because it appears in a feed. Press Follow, pick the starting point in the preview, and confirm to make new episodes download automatically. Use show Tags so each new automatic download inherits them.
- **Read why a release was skipped.** Select it in All items and check the status banner in ITEM DETAILS. It shows the deciding reason, such as an existing episode, codec mismatch, or a preferred release still pending.
- **Repair or relocate with the row menu.** Force recheck verifies selected files and repairs missing or damaged pieces; Set location moves data safely or points at files already moved. Paused jobs stay paused, and partial moves recover on restart.
- **Rules are optional when you follow.** A followed show downloads new episodes without a rule. RSS Downloader rules are for extra control, for filtering releases, or for automatic grabs when you are not following the show individually.
- **Search only sees cached entries.** If Search is empty, click Update all on Following to poll your feeds. Search does not contact an indexer or the open internet.
- **Back up while closed.** Copy `%APPDATA%\pixeltorrent` with the app closed if you want a full backup of settings, feeds, tags, and resume state.
- **Select several at once.** Ctrl+click toggles a row, Shift+click picks a range, Ctrl+A selects every shown torrent and Esc clears the selection. Toolbar and right-click actions then apply to all of them; single-torrent actions stay disabled with a reason.
- **Forgot your app lock PIN or password.** Close PixelTorrent and delete `lock.json` from the data folder (`%APPDATA%\pixeltorrent` on Windows, `~/.local/share/pixeltorrent` on Linux, `~/Library/Application Support/pixeltorrent` on macOS). Your torrents and settings stay; only the lock is turned off.

---

## Common Troubleshooting

| Issue | What to try |
|---|---|
| I followed a show but an episode listed in the feed did not download. | The follow preview may have been set to future episodes only or a later starting episode. Check the show's queue in the RSS Downloader, or unfollow and follow again with the earlier episodes selected. You can also download one manually from All items. |
| A feed never finds new shows or episodes. | Press Update all. Check the feed link in your browser, confirm the poll interval in Settings > Feeds, and look at the status line for fetch errors. |
| A magnet's file list stays on "Fetching file list from peers." | Metadata has to come from peers. You can add it now and open Files later, or cancel and try again once peers or trackers are reachable. |
| An HTTP proxy fails when "Route all traffic" is on. | HTTP and HTTPS proxies cannot carry peer traffic. Use a `socks5://` or `socks5h://` proxy, or uncheck `Send all traffic through the proxy, and stop if it fails *` so only HTTP traffic uses the proxy. |
| All peers are blocked after startup. | The blocklist could not be fetched or parsed, so PixelTorrent denies everything to stay safe. Fix or clear the blocklist file or URL, then restart. |
| DHT and trackers turned off by themselves. | Strict proxy mode disables DHT, LSD, trackers, incoming connections, and port mapping. Check the proxy fields under Settings > Advanced. |
| My port forwards, proxy, or DHT change did nothing. | Fields marked `*` in Settings > Advanced apply after a restart. Save settings, close PixelTorrent, and open it again. |
| Speed stays low or ignores my limit. | Check the speed pill for Reduced mode, then right-click it to inspect both presets. A limit of 0 means unlimited. Also check the per-torrent and total connection caps in Advanced. |
| Import finds no qBittorrent torrents. | Close qBittorrent, then click `Choose a folder.` and point it at the qBittorrent profile folder (the one containing `BT_backup`) or at `BT_backup` itself. |
| GeoIP country column shows `-` everywhere. | Turn on `Show which country peers are in *` and restart. A country database is built in. |

---

## Detailed Documentation & Developer Guide

- [**Full Documentation**](DOCS.md) covers every settings section, RSS Downloader fields, network and proxy rules, qBittorrent import details, saved files, troubleshooting, build commands, tests, and architecture.
- [**Design Notes**](docs/designs/pixeltorrent.md) contains the product and redesign notes. Some early sections are historical; the current code is the source of truth.
- [**Plans and history**](docs/PLANS.md) summarises what was planned and shipped; open items are in [`docs/WIP-TODO.md`](docs/WIP-TODO.md).
- [**AGENTS.md**](AGENTS.md) lists the contributor rules and invariants for changing the codebase.

---

## License

PixelTorrent is free software licensed under the GNU General Public License v3.0 only (`GPL-3.0-only`). See [`LICENSE`](LICENSE) for the full text.

Third-party components keep their own terms. That includes the rqbit fork under `third-party/rqbit` (Apache-2.0), the Rust crates listed in `app/Cargo.toml`, and the bundled fonts under `app/ui/fonts` (their SIL Open Font License texts are included alongside the font files). The built-in peer country database is [IP Geolocation by DB-IP](https://db-ip.com), licensed [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). [`THIRD-PARTY-LICENSES.txt`](THIRD-PARTY-LICENSES.txt) lists them all with their license texts; the app shows the same list under Settings > Background > Show licenses.
