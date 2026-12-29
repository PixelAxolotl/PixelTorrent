# PixelTorrent Documentation

This guide covers everything PixelTorrent does, the settings that control it, what to do when something goes wrong, and how to build, test, and work on the codebase. It describes the repository as it stands; if an older design note disagrees, the code wins.

## Table of Contents

- [Part 1 - User Reference](#part-1---user-reference)
  - [1.1 Launching and Saved Data](#11-launching-and-saved-data)
  - [1.2 The Workspace at a Glance](#12-the-workspace-at-a-glance)
  - [1.3 Adding Torrents](#13-adding-torrents)
  - [1.4 Downloads, Queue, and Speed](#14-downloads-queue-and-speed)
  - [1.5 Following Shows from RSS](#15-following-shows-from-rss)
  - [1.6 RSS Downloader Rules](#16-rss-downloader-rules)
  - [1.7 Search](#17-search)
  - [1.8 Tags](#18-tags)
  - [1.9 Torrent Details](#19-torrent-details)
  - [1.10 Settings](#110-settings)
  - [1.11 Importing from qBittorrent](#111-importing-from-qbittorrent)
  - [1.12 Network, Proxies, Blocklists, and GeoIP](#112-network-proxies-blocklists-and-geoip)
  - [1.13 Appearance, Statistics, and Saved Files](#113-appearance-statistics-and-saved-files)
- [Part 2 - Troubleshooting & Diagnostics](#part-2---troubleshooting--diagnostics)
- [Part 3 - Developer & Build Guide](#part-3---developer--build-guide)
  - [Requirements](#requirements)
  - [Getting the Source](#getting-the-source)
  - [Building and Running](#building-and-running)
  - [Testing and Checks](#testing-and-checks)
  - [Project Layout](#project-layout)
  - [Architecture and Module Map](#architecture-and-module-map)
  - [Invariants and Coding Rules](#invariants-and-coding-rules)
  - [Extending the App](#extending-the-app)
- [Part 4 - License](#part-4---license)

---

# Part 1 - User Reference

## 1.1 Launching and Saved Data

Run `PixelTorrent.exe`. For Linux and macOS, see the [source build instructions and data directories](README.md#linux-and-macos). Its one command-line flag is `--screenshots`, which forwards to the running copy and saves a PNG of every tab, Settings section, feed view, and the RSS Downloader to `%APPDATA%\pixeltorrent\screenshots\<time>\` (the folder name is in `screenshots\latest.txt`).

- **Data directory:** `%APPDATA%\pixeltorrent` (normally `C:\Users\<you>\AppData\Roaming\pixeltorrent`).
- **Default download folder:** `%APPDATA%\pixeltorrent\downloads`, used when no save path has been chosen yet. Change it under Settings > Downloads or per torrent in the Add window.
- **Closing the window** saves settings, torrent state, and statistics, and exits the app, unless `Keep running in the tray when I close the window` is on (use Quit in the tray menu to exit). Minimizing keeps the window on the taskbar.
- **Startup** loads settings, validates the save folder, prepares the proxy and optional blocklist/GeoIP data, restores torrent jobs, and resumes checking files. The bottom status line reports notices, such as recovering settings from a backup or a blocklist failure.
- **Resume cache:** `%APPDATA%\pixeltorrent\fastresume` stores known piece data so restarts do not have to re-hash everything from scratch.

Settings, feeds, tags, and jobs are stored as JSON files; see [1.13 Appearance, Statistics, and Saved Files](#113-appearance-statistics-and-saved-files) for the file list. Back up the data directory while the app is closed.

## 1.2 The Workspace at a Glance

The top bar has the PixelTorrent logo, five navigation tabs, and a speed pill on the right. Torrents and Following show count badges. The bottom status line displays confirmations, validation errors, startup notices, and import results.

### Torrents

The Torrents view is the main library and queue.

- **Add row:** paste a magnet link, the web address of a `.torrent` file or an info hash, or click `Open torrent.` to pick one or more `.torrent` files. Dropping a `.torrent` file on the window also opens the Add window.
- **Add several:** `Add several…` (or pasting more than one link into the add box) opens a review. Paste one link per line; each is marked as ready, already in your list, repeated or not usable. Untick any you do not want, choose the folder and `Start paused`, then add them together. Every file of each torrent is downloaded; use Files afterwards to change that. At most 500 links at once.
- **Toolbar:** filter by name (every word must be in it, in any order; eight or more characters of an info hash work too), pause or resume the selected torrent, open Files, move the selected job up or down when sorted by Queue, Remove it from the list, Delete its data, or toggle Compact view. With torrents selected it also shows how many, their size together and what is left to download.
- **Library sidebar:** All, Downloading, Paused (unfinished and stopped by you), Seeding, Finished, and Needs attention, each with a count.
- **Tags sidebar:** lists tags with counts. Click a tag to filter the table by it; click it again to clear the tag filter.
- **Table:** compact rows show a single summary line. Expanded rows show extra inline information. Sort from the header menu: Queue, Name, Status, Size, Progress, Down, Up, Peers, ETA, Ratio, or Added, ascending or descending. The same menu toggles columns: Status, Progress, Size, Down, Up, Peers, ETA, and Ratio. Name is always shown; Down and Up are shown by default, Size and Peers are hidden by default.
- **Default order:** Queue sort, with manual Move up / Move down controls available only in that mode. The order is saved.
- **Selecting several:** Ctrl+click toggles a row, Shift+click picks a range, Ctrl+A selects every shown torrent and Esc clears. Pause or Resume, recheck, tags, Remove and Delete data then act on the whole selection and report anything that failed. Single-torrent actions are disabled with a reason, and the details pane is hidden.
- **Context menu:** right-click a torrent for Open (when a completed video or folder can be opened), Show in folder, Resume or Pause, Force recheck, Set location…, Choose files., Priority and queue (also moves the selected torrents to the top or bottom of the queue), Move up, Move down, Copy or save (`Save .torrent file…` keeps a copy of the torrent, also of one added by magnet link), the tag toggles plus `+ New tag.`, Remove from list, and Delete data.
- **Speed graph:** the button beside the transfer summary shows total download and upload speed over the last minute, hour or day. History starts empty at each launch.
- **Command palette:** Ctrl+K searches actions, saved filters, column layouts and settings. An action that cannot run stays listed with the reason.
- **Saved filters:** save a mix of status, tags, part of the name, size range and "added in the last N days" to the sidebar. Right-click one to change it.
- **Column layouts:** save and switch between sets of columns, their order and widths from the table header menu.
- **Empty states:** with no torrents, the table says there is nothing yet and points at the add box; with a filter applied, it suggests changing the filter, status, or search text.

### Following

The Following view manages feeds and show automation.

- **Toolbar:** Add a feed, Update all, Mark items read, and RSS Downloader.
- **Feed sidebar:** select a feed to browse its items. Edit and Remove work on real feeds, not the built-in all/unread views.
- **View tabs:** All items (the default: raw cached releases), Unread, Following (shows you follow), All shows (every show recognised in the selected feed), and Not recognised (items without a show or episode). Sidebars can be resized by dragging their edges.
- **Show cards:** show the title, feed presence, followed state, tags, a Tags button, and Follow or Following. Following opens a preview where you choose all cached episodes, future episodes only, or a starting episode before confirming. Nothing is saved until Confirm.
- **Loose items:** for entries that could not be sorted into a show, Download grabs the release and Choose show assigns it to a show you have seen before. The app remembers your pick for similar future items.
- **All items:** a list of cached releases for the selected feed, each row showing the show name and tag bubbles. Press Follow series on a row to follow that show, or double-click a row or use the details panel to download it. Selecting a release shows its parsed title fields, every tag bubble, the source link, and a plain-words status of what the app will do with it (followed show, matching rule, or nothing). When the latest poll skipped, held, or failed a release, the banner also gives the deciding reason, such as an existing episode, codec mismatch, or preferred release still pending.

### Calendar

A week of episodes, Sunday to Saturday, in local time, with today highlighted, a "now" marker and a countdown for episodes less than three days away. It opens on **Bookmarked**: the shows on your list (added from AniList) and the shows you follow. **All** adds every other show AniList has airing that week (AniList must be on; adult titles are left out). Press the bookmark on a card to keep a show or take it off. Bookmarking downloads nothing, and taking the bookmark off a followed show only hides it: it stays followed. The arrows move a week; Today comes back.

- **AniList is off by default** and nothing is requested while it is off; only expected times of followed shows appear (faded, dashed, "est."), learned from past feed releases. Turning it on sends the names you search for and the shows on your list to AniList (anilist.co) for air times and posters (All also asks for everything airing in the shown week and fetches those posters), using the same proxy settings as feeds (a changed proxy applies after a restart). The button at the top turns it off again. Times are loaded from two weeks back to five weeks ahead and refreshed at most every 30 minutes while the tab is open; if a request fails, what was loaded before stays.
- **+ Add from AniList** lists this season's shows and searches by name. Add to calendar puts a show on your list; it downloads nothing.
- **Card labels:** a tick (downloaded), Downloading, "Out, held" (in a feed, not downloaded), "In your feeds" (out, not followed), Watching (on your list, not followed). The bookmark is filled for bookmarked shows.
- **Press an episode** to see which feeds carry it. Follow from this feed and Switch to this feed open the usual Follow preview; a switched show downloads from that feed only (the preview says when other feeds are dropped) and keeps its starting episode. Before an episode is out you can tick "Follow automatically when a feed has it" (that episode and later ones are downloaded; old releases of the same name in a feed are ignored) or Follow now (any feed). Remove from my list also unfollows; downloaded files stay.

### Search

Search is the cached-release browser. It searches titles and metadata from your feeds, not the internet. See [1.7 Search](#17-search).

### Settings

Settings is one long page with a sidebar that jumps to each section. See [1.10 Settings](#110-settings).

## 1.3 Adding Torrents

You can start an add in four ways:

1. Paste a magnet link, the web address of a `.torrent` file or an info hash into the Torrents add box and press Enter or click Add.
2. Click `Open torrent.` and choose a `.torrent` file.
3. Right-click in the add area and choose `Open torrent file.`
4. Drop a `.torrent` file from File Explorer onto the PixelTorrent window.

Only `.torrent` files can be dropped; other file types produce `Only .torrent files can be dropped here`. Only one Add window is open at a time.

### The Add Window

- **Download folder:** defaults to your last-used folder or the default save path. Use `Browse.` to choose another.
- **Content layout:** Original, Create subfolder, or Don't create subfolder.
- **Start paused:** adds the job paused so you can inspect it before transfer begins.
- **Files:** the `FILES (H = high, N = normal, L = low priority)` list shows included checkboxes and priorities. Click a checkbox to include or exclude a file; click the priority to cycle High, Normal, Low. Use Select all or Select none for bulk changes.

For a magnet link, PixelTorrent must receive metadata from peers before it can show the file list. While that is happening the window shows `Fetching file list from peers.` You can add the torrent anyway; open Files later once metadata has arrived to change selections. If metadata still cannot be fetched, the job can proceed as a full-torrent download.

### BitTorrent v2 and Hybrid Torrents

v1, v2-only and hybrid torrents can be added from a `.torrent` file or a magnet link (`btih`, `btmh` or both), downloaded and seeded. Copy magnet link gives `btmh` for a v2-only torrent and both hashes for a hybrid. A v2 magnet's piece layers come from peers along with its metadata; until they arrive, checking existing data reports that with a message instead of calling the data damaged. Create torrent makes v1 (the default), hybrid or v2 torrents.

### Content Layouts

| Layout | Result |
|---|---|
| **Original** | Keeps the torrent's own structure. A single-file torrent lands directly in the save folder; a multi-file torrent keeps its own top-level folder. |
| **Create subfolder** | Always wraps the content in a folder named after the torrent. |
| **Don't create subfolder** | Targets the save folder directly. Single-file torrents land directly in it; multi-file torrents still keep their internal folder layout because the torrent engine preserves their root. |

The layout is recorded per job. Delete data uses it to know which files and folders belong to the torrent and refuses unsafe paths rather than touching the shared save folder.

## 1.4 Downloads, Queue, and Speed

### Queue and Limits

- **Downloads at the same time** (default 5): additional torrents wait in line.
- **Connections per torrent** (default 50) and **Connections in total** (default 200) cap peer connections.
- Waiting jobs run in priority order, then queue order. Sort by Queue to use Move up and Move down in the toolbar or context menu. Top of the queue and Bottom of the queue (row menu, Priority and queue) work in every sort order and for several torrents; each stays among those of its own priority.
- **Priority** (row menu: Low, Normal, High, Urgent) decides which waiting torrent gets the next free slot. It does not interrupt running downloads and is separate from file priorities.
- **Smart queue** (off by default; Settings, Background: `Let a waiting torrent use the slot of a stalled one`): a stalled download keeps running but lends its slot to the next one. Paused and force-started torrents are left alone.
- **Adding a torrent you already have:** no second job is made. If the new copy has other trackers, PixelTorrent asks whether to add them, and never changes a private torrent.

### Stalled Downloads

A running download that has received nothing for five minutes is marked **stalled**, with what is known about why (no peers found, no one has everything, peers not sending). The mark goes away when data arrives. The interval is in Settings, Background; 0 turns the mark off.

### Force Recheck and Set Location

- **Force recheck** (row menu) hashes the selected files against the torrent's piece hashes and reports verified, missing, and damaged pieces. Run it on a complete file to confirm it; missing or damaged pieces start a repair. Pause state, queue position, file selection and priorities, per-torrent limits, and force-start are preserved. Shared pieces whose bytes in unselected files are absent or unreadable are reported as Skipped.
- **Set location…** (row menu) chooses a destination folder and one of two actions. **Move** copies selected files, verifies them, commits the move, then removes the copied originals. **Files are already here** accepts the destination only when the selected content fully verifies, leaving the old location untouched.
- Overlapping destinations, same-folder requests, file collisions, and incomplete destinations are rejected. Moves journal their progress in `relocation-journal.json`; startup recovery rolls back partial destinations or finishes cleanup. Paused jobs stay paused, and Force recheck is refused while a move is in flight.

### Missing Files

At startup PixelTorrent looks for each downloaded file. A torrent whose files were moved or changed length while the app was closed shows "missing files" or "partly missing" and is not downloaded again on its own. It is looked at again periodically and carries on when the files return. The row menu offers **Locate files…** (point at the folder that holds them) and **Download again** or **Download missing files**. Neither overwrites a complete file it finds.

### Pausing, Removing, and Deleting

- **Pause / Resume** acts on the selected torrent and is available from the toolbar and context menu.
- **Remove from list** takes the job off the list and leaves downloaded files in place.
- **Delete data** removes the job and its downloaded content. It asks for confirmation first: the toolbar button changes to **Confirm delete data**, and Cancel backs out. PixelTorrent only removes files it put data in: unticked files, replacements it noticed, links, files another torrent uses and files in the tidy library are kept, and the note says where. It will not delete the shared save folder or follow an unsafe folder path. The delete runs in the background, so a drive that does not answer cannot freeze the window.
- Files already in the target folder are adopted: PixelTorrent hash-checks them and reuses matching pieces instead of failing. A failed add removes empty partial files it created, and a job whose folder name collides with another job in the same save folder gets an infohash suffix.
- Pause state of queued jobs is saved and restored across restarts.

### Speed Modes and Limits

- Normal and Reduced modes each have a download cap and upload cap in KiB/s (1024 bytes per second); 0 means unlimited.
- The speed pill in the top-right corner shows the current mode and live speeds. Left-click toggles between Normal and Reduced. Right-click opens the speed preset popup, where all four caps can be edited. `Speed settings.` jumps to the Speed section of Settings; `Save presets` persists the edits.
- **Reduced for a while:** in the speed popup choose `15 min`, `1 hour`, or type a time such as `21:30` and click `Start`. The Reduced limits (as they read in the popup, and they are saved) apply until then, the pill shows the end time, and afterwards the schedule or the Normal limits apply, also if Reduced mode was on before. Clicking the pill or choosing Normal ends it early; choosing Reduced keeps it on. It survives a restart.
- Speed changes apply to running torrents immediately.
- Settings > Schedule can replace the Normal limits by day and time, and give named groups of torrents a shared speed budget; see [1.10](#110-settings).
- Settings > Speed keeps separate Normal and Reduced caps. The status text confirms whether Reduced mode is on or off.

### Seeding Goals

Settings > Seeding supports two optional stop conditions:

- **Stop seeding at ratio:** upload/download ratio goal. Default 0 disables it.
- **Or after this many minutes:** active seeding time goal. Default 0 disables it.
- **Whichever comes first** applies when both goals are set.
- When a goal is reached, the default action is to pause the torrent. Tick `Remove the torrent when a goal is met, instead of pausing it (files are kept)` to take it off the list instead. Neither action deletes files.

## 1.5 Following Shows from RSS

PixelTorrent turns RSS and Atom feeds into a browsable set of shows and episodes.

### Adding a Feed

Click Add a feed on Following. The dialog has:

- **Feed link:** the full RSS or Atom URL.
- **Display name (optional):** the label shown in the feed list.
- **Quality for shows you follow:** Best, 1080p, smaller, or 720p, small.
- **Save in folder (empty uses your download folder):** optional base folder for this feed.
- **Give each show its own folder:** default on. Keeps separate shows in subfolders inside the feed's save folder.

PixelTorrent starts caching items right after you add a feed; nothing downloads until you follow a show or download an item manually.

### Updating and Reading

- Feeds are polled automatically on the interval in Settings > Feeds (default 300 seconds). Worker polling respects this interval; Update all forces a check immediately.
- Feeds on different sites are fetched at the same time, those of one site one after another.
- An item can link to its magnet or `.torrent` directly, or to a web page with the torrent as an enclosure.
- Feeds are also polled shortly after launch, so a new feed is filled without waiting a full interval.
- Each feed keeps a cache of its newest 3000 entries, so a show followed later can still be backfilled from items the live feed has already dropped, plus a record of read/seen keys.
- Mark items read updates the read state for cached items so they leave the Unread tab.

### Following a Show

- Press Follow series on any item in All items, or Follow on a show card in All shows. A dialog opens for that exact show title.
- Choose **All cached episodes**, **Future episodes only**, or **Starting from episode** (accepts `3`, `03`, `S01E03`, or `1x03`). The preview updates as you change the choice and shows the releases that would enter the queue and the skipped count. Confirm saves the follow and queue; Cancel leaves both untouched.
- The starting point is remembered: later polls never add episodes before it, and a batch release crossing the cutoff is skipped. Episodes already downloaded are never fetched again.
- A new follow starts with the format of the release you pressed it on (version such as OV or DUB, codecs, source, resolution), so it keeps fetching what you chose. A show that is already followed keeps its settings.
- **Preferred codec** (No preference, HEVC, H.264, AV1) is a soft choice saved with the show: it wins between releases of equal quality, the other codec is skipped with a reason, and an episode that only exists in another codec still downloads. The dialog opens on the codec of the release you followed from; choose No preference to have none.
- The followed show also appears in the RSS Downloader as an editable entry; change its format there (see [1.6](#16-rss-downloader-rules)). Changes only affect future downloads. The resolution on a followed show is a ceiling, not an exact match.
- If several releases for the same new episode appear together, PixelTorrent tries the best-quality one first, respecting the feed's quality ceiling, and holds the remaining releases as fallbacks.
- Clicking Following next to a followed show asks whether to Keep in RSS Downloader (stop downloading new episodes but keep the entry so you can tweak it or follow again) or Remove from it too. It never removes existing torrents or cached entries.
- Click Tags on a show card to manage show tags. New automatic downloads of that show receive those tags.
- Each show can use its own folder inside the feed's configured folder.

### Episodes, Missing Episodes and Quality Presets

- **Episodes** (in the RSS Downloader, on a followed show) lists what was downloaded for the show, newest first, with release group, quality, date, last location and whether the files are still there. Records stay after a torrent is removed. Files that are gone can be found again with **Locate…**.
- **Missing episodes** are listed at the top of the same window, each with the reason (for example not in your feeds, waiting for a better release, failed or skipped) and any matching cached releases. **Download** queues one release, and **Skip** stops automatic single-episode downloads of that episode until you undo it.
- **Quality presets** are named sets of quality values. Save one from the show editor with **Save as preset…**, then use **Manage presets…** to assign it to several shows. Editing a preset updates every linked show; editing a show's quality directly unlinks it.

### Not Recognised Items and Show Picks

Items whose titles cannot be parsed into a show and episode appear under Not recognised. Each has a Download button and a Choose show button. PixelTorrent reduces an item title to a stem with tags and trailing numbers removed and saves the stem-to-show choice in `picks.json`, so matching items later resolve to the chosen show.

### All Items

All items is the raw cached-release browser for the selected feed. It shows each item's title, parsed badges, metadata, and read state. Selecting an item opens the ITEM DETAILS panel with parsed fields, the rule match banner if any, the source link, and a Download this release action. Double-clicking a row also downloads it.

The feed's filter box narrows this list. Clear the filter to see every item again.

### Editing and Removing Feeds

The sidebar Edit button reopens the feed dialog with its current link, name, quality ceiling, save folder, and per-show folder option, so a feed's URL can be changed in place. Remove deletes the feed from your list. Neither action automatically deletes torrents you have already downloaded.

### Feed Health

**Feed health** on the Following tab shows, for each feed, the last successful refresh, how many releases it brought, and recent failures. A refresh with nothing new counts as working. The number on the button is the feeds that are failing or had nothing new for 30 days.

### Names, seasons and feed lists

**Names** on a followed show's card adds other titles it is released under and limits it to some seasons; the list below shows what each release in your feeds would do. **Import** and **Export** on the Following tab exchange feeds with other readers as OPML. **Tag rules** in the Torrents sidebar tags torrents by feed, resolution, release group, codec or size.

**Downloads** on a followed show's card sets the speed group, seeding goals and queue priority of its new downloads, ranks its preferred release groups with a wait, and limits how many older episodes start each day. The Follow dialog has the daily limit too. **Stop catching up** drops the older episodes still waiting.

**History** on the Following tab lists what feed checks downloaded, skipped, held or failed on, newest first, with the reason given at the time. To be asked before a rule downloads, tick **Ask me before downloading** in the rule editor: its matches wait under **Approvals** until you choose **Download** or **Dismiss**.

### Episodes already on disk

**Episodes on disk…** on the Following tab looks through folders you choose for episodes of the shows you follow. The folders are only read: nothing is moved, renamed or changed. Files whose name says show and episode start ticked; unclear ones (no season number for a show with several seasons, a longer title, a number only) are marked **Check** and start unticked. Nothing counts until you press **Save**. A ticked episode is not downloaded again and is not listed as missing, also when the file is deleted later; untick it to get it again. Scan again after following a new show. Plain RSS rules that are not a followed show are not affected, and the list is not part of a backup.

## 1.6 RSS Downloader Rules

RSS Downloader adds automatic release picks on top of Feed Following. Open it with the RSS Downloader. button on Following. A rule can watch one, several, or all feeds and decide which newly cached releases match.

- **Followed shows do not need a rule.** They already download new episodes automatically, and each one is listed in the RSS Downloader as an editable entry whose format settings you can change. Rules are useful for extra filtering, quality constraints, regex matching, custom destinations, and automatic picks from feeds where you have not followed individual shows.
- **Rules run on releases received in later feed polls.** Releases already cached when you save a rule appear in the preview but are not grabbed retroactively. Use Download in All items for an older release.
- The right-hand preview works on releases already cached for the ticked feeds.
- Rules are stored in `rules.json`.

### Rule List

Use Add to create a rule, Duplicate to copy the selected one, and Delete to remove it. Each rule row has a checkbox that enables or disables it, plus its name. Clicking a rule loads it into the editor.

### Simple Mode

Simple mode builds a rule from checkboxes:

- **Rule name:** a label for your list.
- **Show name:** type to filter suggestions taken from parsed cached titles (for example, `Severance`).
- **Format bubbles:** click the bubbles to build the rule, grouped by category with labels such as `Quality: 1080p` or `Video: HEVC`. They are generated from cached feed titles in the feeds ticked for this rule.
- **Multiple ticks within one group mean OR.** Use several groups to narrow the match, and the Show name box to target one show.

Switch to Advanced at any time to see or edit the resulting full rule; ticking Simple mode switches back to the shorthand editor.

### Advanced Mode

Advanced mode exposes every rule field:

| Field | Purpose |
|---|---|
| **Rule name** | Label shown in the rule list. |
| **Must contain / Must not contain** | Text patterns that must or must not appear in the release title. Enable Use regex to treat patterns as regular expressions. |
| **Show name** | Restricts the rule to matching show titles. |
| **Episodes** | Episode pattern list, for example `S01E02`, `S01E02-E08`, `S01`, or `E02` (placeholder shows accepted shapes). |
| **Min quality** | Minimum tier: Any, SD, HD, or UHD. Acts as a floor. |
| **Resolution** | Any, SD, HD, UHD, 4K, 720p, 1080p, or 2160p. The SD/HD/UHD/4K options match by quality bucket; several checks are OR-ed rather than treated as a floor. On a followed show this is Max resolution, a ceiling. |
| **Source** | Any, WEB-DL, WEBRip, BluRay, HDTV, or DVDRip. |
| **Video codec** | Any, HEVC, H.264, or AV1. |
| **Audio codec** | Any, AAC, FLAC, EAC3, AC3, DTS, or Opus. |
| **Version** | Any, OV, DUB, DUAL, or MULTI. |
| **Release group (optional)** | Matches a named release group. |
| **Use regex** | Treats text pattern fields as regular expressions instead of plain matching. |
| **Ignore matches for N days** | After the rule matches, skips matching again during that window. 0 disables the wait. |

Both modes also have:

- **Save path (optional, overrides default):** destination folder for jobs this rule grabs.
- **Content layout:** Default, Original, Create subfolder, or Don't create subfolder.
- **Apply rule to feeds:** checklist of feeds. If no feed is ticked, the rule applies to every feed.
- **Save rule:** validates and stores the rule; errors appear under the form.

### Matching Articles Preview

The right panel previews cached releases that match the rule you are editing. It scans cached entries from the ticks under Apply rule to feeds (all feeds when none are ticked), sorts newest first, and shows up to 40 matching titles grouped under their feed's display name. If the feed has not been polled yet, press Update all and reopen the preview.

The preview also lists releases in the rule's feeds that do not match, under **Not matching**, with every condition each one failed. For a followed show it lists that show's releases its quality settings turn down. It uses the values in the editor, saved or not, and downloads nothing.

## 1.7 Search

Search is offline over cached feed releases.

- Type part of a release name into the search box and press Enter or click Search. The hint under the box explains that the search covers everything your feeds have already listed and needs no indexer.
- **Result groups:** matching releases are grouped by show and episode. Each group has one recommended release, marked with `Recommended.` and a short reason, plus a Download button. When other releases exist, expand them with the `N releases found` button or collapse them with Hide others.
- **Facet chips:**
  - **Quality:** resolutions such as 720p, 1080p, 2160p, or SD.
  - **Video:** codec values such as HEVC, H.264, or AV1.
  - **Audio:** codec values such as AAC, EAC3, or DTS.
  - **Source:** release source values such as WEB-DL, WEBRip, or BluRay.
  - **Group:** release groups.
  - **Tags:** starts as `Tags: any`. Open the menu to choose any tag or one tag; the list narrows to matching releases.
- Facets are built from all cached release titles. The Tags chip starts as `Tags: any`; choosing a tag keeps releases whose show has that show tag (the same show-tag assignments that automatic downloads inherit).
- **Query matching:** every word you type must appear in the release title, in any order and ignoring case.
- **Nothing found:** if the cache is empty, the app says so and tells you to add a feed on Following. If the cache has entries but none match, clear the query or filters.
- **Downloading:** each result's Download button hands the link to the download path. Magnet links open the Add window with the layout from a matching rule or the global default; HTTP(S) links are fetched by the background worker. Non-magnet, non-HTTP links are rejected.

## 1.8 Tags

Tags are short labels for grouping torrents across the library and Search.

- **Adding a tag to a torrent:** right-click the row, choose a tag from the TAGS section, or click `+ New tag.` to open the tag dialog. Enter `Tag name` and click Create.
- **Tag rules:** names are trimmed, must be 1 to 32 characters, cannot contain control characters, and are unique case-insensitively. The original spelling of an existing tag wins.
- **Filtering:** the Tags section of the Torrents sidebar lists tags with counts. Click to filter the torrent list, click again to clear. The Search view also has a Tags chip that filters releases by their show's show tags.
- **Torrent menus:** existing tags act as toggles; clicking one assigns or removes it from the selected torrent.
- **Show tags:** on Following, click Tags on a show card. Tick tags to apply to the show (or add a new one) and click Done. Future automatic downloads of that show get those tags copied onto the new torrent job. Existing torrents are not changed.
- **Persistence:** tag names and assignments are saved in `tags.json`. Tag names can remain in your tag list after torrents are removed; assignments for removed jobs are dropped.

## 1.9 Torrent Details

Selecting a torrent fills the details pane below the table. Its tabs are Overview, Chunks, Files (count), Peers (count), Trackers (count), and Activity.

### Overview

Shows the torrent name and state, size and percent complete, and current transfer summary. The remaining fields are grouped:

- **Transfer:** Time Active, Seeded For, ETA, Connections (`peers` with max peer limit), Downloaded and Uploaded total and this-session amounts, Seeds connected, Peers connected/seen, Download and Upload speeds plus averages, Download and Upload limits, Share Ratio, Wasted, and Popularity.
- **Information:** Total Size, Pieces (`count x piece size`, pieces you have), Created On, Added On, Completed On, Info Hash, Save Path, Created By, Comment, and any tags assigned to the torrent.
- **Progress:** a bar with percent and piece progress.

While metadata is still unknown or details have not arrived, some rows stay empty.

### Chunks

The Chunks tab draws one small square per piece in a wrapped map:

- Green: downloaded.
- Pink accent: partly downloaded.
- Outlined: still needed.

Before the torrent's details are available, the tab says `No chunks to show yet` and explains that the map appears once details are fetched.

### Files

Lists each file with an include checkbox and details. Toggling a checkbox takes effect live and is persisted with the job. While metadata is missing, the tab says `File list unavailable` and `Waiting for torrent metadata.`

The Files toolbar button and the context menu's Choose files. open a larger file picker window where you can toggle includes, cycle priority H / N / L, Select all / Select none, and Apply or Cancel.

### Peers

Connected peers are listed in a table: Country, IP address, Port, Connection type, Flags, Client, Progress, Down Speed, Up Speed, Downloaded, Uploaded, and Relevance. Country comes from GeoIP when configured and enabled; otherwise it shows `-`. With no peers, the tab shows `No connected peers` and notes that peer transfer stats appear while the torrent is active.

### Trackers

Shows each tracker's URL, Tier, Protocol, Status, Peers, Seeds, Leeches, Downloaded, Message, and Next Announce. With no trackers, or before announce data arrives, the tab shows the matching empty-state text.

### Activity

Lists when the torrent was added, checked, queued, paused, resumed, completed and seeded, up to 100 entries.

## 1.10 Settings

Settings is one long page with a search box above the sidebar (Ctrl+F) that jumps to a setting; the sidebar jumps to Downloads, Import, Feeds, Speed, Seeding, Appearance, Background, App lock, Statistics, Automation, Schedule, Transfers, Create torrent, and Advanced. Save settings applies the form fields and shows an error, leaving the stored settings unchanged, if something is invalid.

### Downloads

- **Default save path:** base destination for new torrents, with `Browse.` to pick a folder.
- **Default content layout:** Original, Create subfolder, or Don't create subfolder. The helper text explains that Original keeps the torrent's own folders and subfolder wraps content in a folder named after the torrent.
- **Start new downloads paused:** off by default.
- **Downloads at the same time:** concurrency cap, default 5.

### Import

The qBittorrent import controls. See [1.11 Importing from qBittorrent](#111-importing-from-qbittorrent).

### Feeds

- **Check feeds every (seconds):** feed polling interval, default 300. Shorter intervals surface new episodes sooner.
- **Manage your feeds:** jumps to Following.

### Speed

- **Download limit / Upload limit:** live caps in KiB/s for the active Normal mode (1024 bytes per second). 0 means no limit.
- **Reduced mode status:** shows whether reduced speed mode is on now or off now.
- **Download limit in Reduced mode / Upload limit in Reduced mode:** caps for Reduced mode in KiB/s (1024 bytes per second).
- The speed pill at the top right switches between the two modes.
- **On a metered network:** `Do nothing` (default), `Pause torrents` or `Use the Reduced limits`. It follows what the system says about the connection (Windows, or NetworkManager on Linux; not available on macOS). Paused torrents come back when the network is no longer metered; ones you paused stay paused. A torrent you resume or force start during the pause runs anyway. Feed checks still run.

### Seeding

See [1.4 Downloads, Queue, and Speed](#14-downloads-queue-and-speed) for how goals work. Controls are the ratio goal, the minutes goal, and the remove-instead-of-pause checkbox. Helper text explains ratio as uploaded divided by downloaded and that the goals use whichever comes first.

### Appearance

System, Light and Dark buttons and the accent color. The change saves immediately without pressing Save settings.

### Skipping files

Under Settings > Downloads, `Samples`, `Extras` (featurettes, trailers, creditless openings and endings) and `Other file types` are all off until you turn them on. The Add window shows matching files unticked. Torrents added without it (feeds, followed shows, the watch folder, several links at once) leave them out once their file list is known. A torrent whose files would all be left out keeps them all. Files already chosen for a torrent are never changed.

### Notices

The Notices tab keeps the last 100 finished downloads, warnings and errors, with `Mark all read` and `Clear`. Clicking an entry marks it read. The notification settings below decide what also shows on the desktop; the tab lists everything either way.

### Background

- **Portable mode:** off by default. Turning it on writes `portable.txt` beside the program; at the next start the profile is copied into `PixelTorrentData` beside it and used from there. The usual profile is not changed. Turning it off goes back to that older profile. If the folder cannot be written, the app says so and does not start.
- **Notifications:** tell me when a download finishes or fails, and warn about program files (`.exe`, `.msi`, `.bat` and similar), which are left unticked in the file list.
- **Tray and startup:** keep running in the tray when the window is closed, and start at login.
- **Keep the computer awake while downloading** (off by default): holds off idle sleep while something downloads; it does not stop you putting the computer to sleep. Linux needs `systemd-inhibit`.
- **When downloads finish:** Do nothing (default), Quit, Sleep, Hibernate (not on macOS) or Shut down. It is not saved: choose it again after a restart. It runs when the last download finishes; seeding does not hold it up, and a download that fails does not stop it as long as at least one completed. Pausing or removing what is left cancels nothing but does not trigger it either. A 60-second countdown with Cancel shows first.
- **Taskbar (Windows):** the taskbar button shows the progress of all running downloads together, red when a download failed and nothing is running, yellow when the unfinished ones are paused.
- **Disk space:** pause downloads when the drive has less free space than the limit you set.
- **Stalled downloads:** after how many minutes without data a download is marked stalled.
- **Blocklist:** use the recommended list and refresh it every so many days.
- **Opening links and files:** make PixelTorrent the default for magnet links and `.torrent` files.
- **Copied links:** `Offer to add magnet links I copy` is off until you turn it on. While on, the app looks at the clipboard once a second (not while locked), and offers to review a newly copied magnet link once per run. Text that is not only magnet links is ignored, and nothing is added without confirming.
- **Updates:** check GitHub once a day for a newer version (off by default), or press Check now. A newer release shows a notice beside the tabs: click it to open the release page, or close it to hide it until the next release. Nothing is installed for you.
- **Licenses:** `Show licenses…` writes the license of PixelTorrent and of everything built into it to `licenses.txt` in the data folder and opens it.
- **Backup:** save settings, feeds, rules, followed shows, release picks, tags, episode history and quality presets to one file, or restore from it. Torrents, the app lock and the library folder list are not included. The file holds your feed addresses, so keep it private.

### App Lock

Set a PIN or password to hide the window's contents. It locks at startup, when the window is minimized or hidden in the tray, and with **Lock now**. Downloads and feeds keep running, and links opened meanwhile wait until you unlock. It is a privacy screen, not encryption. Wayland does not tell apps about minimizing, so it does not lock then. If you forget the PIN, close the app and delete `lock.json` from the data folder.

### Statistics

**Disk space after the unfinished downloads** lists each drive with what is free, what is still to download and what will be left. A warning also shows at the top of the window when something will not fit.

Read-only lifetime and session statistics; see [1.13 Appearance, Statistics, and Saved Files](#113-appearance-statistics-and-saved-files).

### Automation

- **Watch folder:** `.torrent` files dropped into it are added with the default folder and layout, then renamed `.added` or `.failed`.
- **When a download finishes:** move it to another folder (it keeps seeding from there) and run a command. `%N` is the name, `%F` the folder, `%I` the info hash, `%Z` the size. Each is quoted for you; quotes of your own around one (`"%N"`) do no harm. A command can also read `PT_NAME`, `PT_PATH`, `PT_INFOHASH` and `PT_SIZE`; keep `"%PT_NAME%"` in quotes, as a torrent can have any name.
- **Tidy library** (off by default): finished episodes of followed shows also appear in a library folder as `Show/Season 01/Show - S01E02.mkv`. The torrent keeps its own files and goes on seeding. On the same drive both names are one file, so editing it in the library changes what is seeded; on another drive it is a copy. The library folder must not be, contain or sit inside a folder torrents use. Turning it on, or choosing another folder, also adds the finished episodes of torrents still in your list. A file holding neighbouring episodes is named like `Show - S01E01-E02.mkv`. `Copy episodes instead of linking them` (off by default) always makes copies. If the library folder is missing when a download finishes, the episodes are added when it is back, unless the torrent has left the list.

### Schedule

- **Speed schedule:** limits by day and time that replace the Normal limits. Reduced mode still wins, and the first matching window applies.
- **Speed groups:** a named group's limit is split between its running torrents.

### Transfers

Download order (sequential or not), super-seeding, web seeds, connection encryption (Disabled, Allow, Prefer, Require) and peer profiles that set the peer limits, active-torrent limit and discovery together. The Fast extension (BEP 6) is always on and has no setting.

### Create Torrent

Make a `.torrent` from a file or folder, with trackers, comment, web seeds, piece size, format and a private flag. The format is v1 (works everywhere, the default), Hybrid (v1 and v2 hashes) or v2 only. It is saved next to what you chose.

### Advanced

The note at the top reads: `You can ignore everything here. The defaults work for most people. Items marked * need a restart.`

**Connection**

| Setting | Default | Notes |
|---|---|---|
| `Let other people connect to you *` | On | Enables incoming connections. Restart required. |
| `Incoming port (0 = random) *` | 0 | 0 lets the system choose; a fixed port needs a restart. |
| `Open the port on your router automatically (UPnP) *` | Off | Restart required. |
| `Open the port with NAT-PMP *` | Off | Restart required. |
| `Use IPv4 only *` | Off | Restart required. |
| `Use the uTP protocol *` | Off | Restart required. |
| `Proxy (socks5:// or http://) *` | Empty | Accepted schemes include socks5, socks5h, http, and https. Restart required. See 1.12. |
| `Send all traffic through the proxy, and stop if it fails *` | On | Route-all mode; restart required. |
| `Only download while my VPN is connected *` | Off | See [VPN](#only-download-while-the-vpn-is-connected) in 1.12. Restart required. |
| `VPN connection *` | Auto-detect | The adapter to use. |
| `Pause feed checks too *` | On | Feeds and list downloads also go only through the VPN. |

**Finding peers**

| Setting | Default | Notes |
|---|---|---|
| `Connections per torrent` | 50 | Per-job peer cap. |
| `Connections in total` | 200 | Session peer cap. |
| `Find peers without a tracker (DHT) *` | On | Restart required. |
| `Find peers on your own network *` | On | Local peer discovery (LSD). Restart required. |
| `Ignore trackers on new downloads` | Off | Affects newly added torrents; no restart. |
| `Ask trackers again every (seconds, 0 = automatic)` | 0 | Announce interval for new downloads; 0 uses the engine automatic value. |
| `Extra tracker list (web address)` | `https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best.txt` | Added to new downloads. Changing it refetches on the next poll. |

**Blocking and countries**

| Setting | Default | Notes |
|---|---|---|
| `Block addresses from a blocklist *` | Off | Enables the blocklist for the session. Restart required. |
| `Blocklist file (optional)` | Empty | Local blocklist file, or an `http(s)://` URL entered in this field when no web address is set. |
| `Blocklist web address *` | Empty | Remote blocklist URL; when set, it takes precedence over the file field. |
| `Show which country peers are in *` | Off | Enables GeoIP country labels. Restart required. |
| `Own database file (.mmdb, optional) *` | Empty | Path to your own MaxMind country database. Empty uses the built-in DB-IP one. |

**When changes take effect**

- **Immediately after Save settings:** speed limits, seeding goals, concurrency caps, connection caps, feed poll interval, default save path, default content layout, start-paused default, ignore trackers / tracker interval on new downloads, and the tracker list URL.
- **For newly added torrents:** ignore-trackers, tracker interval, and extra tracker list.
- **After restart:** incoming connections, listen port, UPnP, NAT-PMP, IPv4 only, uTP, DHT, LSD, proxy fields, blocklist fields, and GeoIP fields. These are the items marked `*` in the interface.
- **Proxy requirement:** the URL must include an explicit port. Paths, query strings, and fragments are rejected. A password requires a username first.

## 1.11 Importing from qBittorrent

PixelTorrent can bring your existing qBittorrent jobs over without moving your data.

1. Close qBittorrent. Both apps must not work on the same downloaded files at once.
2. Open Settings > Import.
3. Click `Find my qBittorrent torrents` to scan the usual qBittorrent data location, or click `Choose a folder.` to pick the qBittorrent profile folder that contains `BT_backup` (the `BT_backup` folder itself works too).
4. Review the preview counts:
   - Torrents found
   - Ready to import
   - Missing some files
   - Already in PixelTorrent
   - Could not be read
5. If there are incomplete ones, decide whether to tick `Also import the ones with missing files (the missing parts download again)`. Without the tick, those jobs are left behind.
6. Click `Import N`. Success reports `Imported N torrents.` plus any problems.

How the import works:

- It reads qBittorrent `.torrent` metadata and, when present, `.fastresume` state from a `BT_backup` folder.
- It preserves the original save location and detects each torrent's layout so imported jobs point at the files already on disk and can seed them without copying.
- Torrents already present in PixelTorrent are skipped.
- If the scan finds no torrents in the usual location, use Choose a folder. to point at your qBittorrent profile.
- The import is planned as a dry run before changes are applied, and it never writes to qBittorrent's own files.
- Before adding each planned torrent, the execute pass rescans its data folder. Files that went missing or incomplete after the preview are skipped unless `Also import the ones with missing files` was ticked; a selected file set is honored as shown.
- The scan runs without holding the engine lock, so background polling can continue during a large scan.

## 1.12 Network, Proxies, Blocklists, and GeoIP

### Incoming Connections and Discovery

- **Incoming connections** are enabled by default. Port 0 picks a random port; setting a fixed port requires a restart.
- **UPnP** and **NAT-PMP** optionally ask your router to forward the listening port. PixelTorrent includes a NAT-PMP client alongside UPnP support. Both open the TCP port, and the UDP port too when uTP is on. Both require a restart to change.
- **DHT** and **LSD** are on by default and need a restart to toggle. They let you find peers without a tracker or on the local network.
- **uTP** is off by default and needs a restart. IPv4-only mode is also off by default. On a system with IPv6 turned off, the app uses IPv4 only by itself.

### Trackers

- Tracker lists are downloaded from a public best-trackers list, cached in `trackers.txt`, and refreshed about once a day. Failed downloads back off from 300 seconds up to an hour. Changing the tracker list URL resets the refresh schedule so the new list is fetched on the next poll; the field must be an `http(s)://` URL with a host.
- `Extra tracker list (web address)` adds custom trackers to newly added downloads.
- `Ignore trackers on new downloads` skips tracker URLs for newly added jobs.
- `Ask trackers again every (seconds, 0 = automatic)` overrides the announce interval for new downloads; 0 leaves the engine default.
- Under strict proxy mode, trackers are disabled entirely so tracker traffic cannot leak outside the proxy.

### Proxies

Set the proxy under Settings > Advanced in `Proxy (socks5:// or http://) *` and choose whether `Send all traffic through the proxy, and stop if it fails *` is ticked.

Supported URL forms:

- `socks5://host:port` or `socks5h://host:port` (socks5h resolves DNS through the proxy).
- `http://host:port` or `https://host:port` for HTTP(S) proxying.

Validation rules:

- The port must be explicit.
- A path, query string, or fragment is not allowed.
- If the URL includes a password, it must also include a username.

Routing behavior:

| Configuration | Peer traffic | Feeds / tracker HTTP | Side effects |
|---|---|---|---|
| No proxy | Direct | Direct | None. |
| SOCKS5 + Route all checked | Through the SOCKS proxy | Through the proxy | Strict mode: DHT, LSD, trackers, incoming listener, and port mapping are disabled so traffic stays inside the proxy. |
| SOCKS5 + Route all unchecked | Through the SOCKS proxy for peer TCP | Through the proxy | Not strict; discovery and incoming/listener behavior are not locked down. |
| HTTP/HTTPS + Route all checked | Rejected | Not started | Error: `HTTP proxies cannot carry peer traffic; uncheck "route all traffic" or use a socks5:// proxy`. |
| HTTP/HTTPS + Route all unchecked | Direct | Through the HTTP proxy | Peer connections and discovery bypass the proxy. |

Because strict proxy mode disables DHT, trackers, LSD, and incoming connections, it is intended for setups where every peer connection is expected to go through the proxy. If you clear Route all traffic to use an HTTP proxy, expect direct peer connections.

### Blocklist

- `Block addresses from a blocklist *` is the only switch. Turning it on requires a source: `Blocklist web address` or a local `Blocklist file (optional)` path. If a web address is filled in, it wins; otherwise the path is used. The path field can itself hold an `http://` or `https://` address. Saving with the switch on and both fields empty is rejected.
- At startup, the selected source is fetched or read and normalized into `%APPDATA%\pixeltorrent\blocklist.normalized.txt`. Supported inputs include PeerGuardian `.p2p`, eMule `.dat`, plain IP and CIDR lists (IPv4 and IPv6), and gzip-compressed versions.
- **Fail closed:** if blocking is on and the selected source cannot be fetched or parsed, or contains no usable ranges, PixelTorrent writes a deny-all list (`blocklist.deny-all.txt`, never over the saved download) for the session and reports `blocklist failed (...); all peers blocked`. Fix or clear the blocklist source and restart.
- Changing blocklist settings requires a restart to take effect. Saved blocklist fields have no effect while the switch is off; older settings that only kept a blocklist URL are not auto-enabled.

### GeoIP Peer Countries

- Turn on `Show which country peers are in *`. A DB-IP "IP to Country Lite" database is built into the program, and lookups happen on your computer.
- To use another database, point `Own database file (.mmdb, optional) *` at a MaxMind country database. PixelTorrent supports 24-bit, 28-bit, and 32-bit databases, including IPv4-mapped IPv6 lookups.
- If your file cannot be read, the built-in database is used and the status line reports the problem.
- The built-in data is from [DB-IP](https://db-ip.com) (IP Geolocation by DB-IP), licensed [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). It is as current as the release; `tools/update-geoip.ps1` replaces it with this month's before a build.
- Changes require a restart.

### What PixelTorrent Does Not Include

There is no bundled VPN, no built-in TUN/TAP driver, and no per-torrent proxy selector. The VPN option below, proxy, blocklist, and GeoIP features are meant to work with infrastructure you supply. Listen and peer traffic still reach other peers directly unless your VPN or proxy configuration routes it.

### Only Download While the VPN Is Connected

This binds torrent traffic (peers, DHT, trackers, web seeds and incoming connections) to your VPN's network adapter. If the VPN drops, downloads pause within a few seconds; when it returns they resume, and PixelTorrent may restart itself to reconnect (always on Windows). Torrents you paused yourself stay paused. Without a usable adapter the app starts offline and never falls back to the normal connection. On Windows this also turns off local peer discovery, and UPnP and NAT-PMP are off on every system. **Name lookups (DNS) still use the system resolver.**

## 1.13 Appearance, Statistics, and Saved Files

### Appearance

- **System**, **Light** or **Dark** is chosen under Settings > Appearance. System follows the desktop's light or dark setting and changes with it. The change saves immediately.
- **Accent color:** Pink (the default), Blue, Green, Orange or Violet, with Reset to go back to pink.
- **Themes** apply to the main window and open in-app dialogs. Native file dialogs keep the system look.
- Torrent view preferences (compact or expanded rows, chosen sort, visible columns, status filter, default content layout, and theme) are saved with your UI preferences. Name, tag, and feed text filters are session-only.

### Lifetime and Session Statistics

Settings > Statistics has a summary card and a table. Lifetime totals survive restarts and removal of individual torrents; session figures reset each launch.

- **Headline tiles:** Downloaded, Uploaded, Seed ratio, Free disk.
- **Current counts:** Torrents in list, Downloading, Paused, Seeding, Finished.
- **Lifetime totals:** Torrents added (lifetime), Torrents completed (lifetime), Data held by listed torrents, Disk total, Disk used, Uptime (lifetime), Launches, Peak download speed, Peak upload speed, Tracking since.
- **Session totals:** This session downloaded, This session uploaded, This session ratio, Uptime (this session).
- **Seed ratio:** uploaded divided by downloaded. It is undefined until at least some data has been downloaded. Free disk is measured for the drive holding the default save folder.
- Statistics are stored in `stats.json`. They are written every 30 seconds while the worker runs and again when the window closes.

### Saved Files

Everything lives under `%APPDATA%\pixeltorrent`.

| File or folder | What it holds |
|---|---|
| `settings.json` (with `.bak`) | Settings, UI preferences, speed modes, network options, and save path. If the main file is unreadable, the previous backup can be restored at startup with a notice. |
| `rss.json` | RSS feeds: name, URL, quality ceiling, save folder, and per-show folder option. |
| `rules.json` | RSS Downloader rules. |
| `read.json` | Seen/read item keys per feed, capped per feed. |
| `search_cache.json` | Cached feed releases per feed, newest 3000 kept. |
| `series.json` | Shows you follow, their episode/out-of-scope state, and saved follow cutoff. |
| `decisions.json` | Latest poll decision per cached feed item, used for the why-wasn't-this-downloaded message in Item Details. |
| `relocation-journal.json` | In-progress Set location move, used for crash recovery. |
| `picks.json` | Remembered loose-item show assignments. |
| `tags.json` | Tag names and torrent assignments. |
| `queue.json` | Manual queue order. |
| `stats.json` | Lifetime and statistics state. |
| `resumes\<infohash>.json` (with `.bak`) | Saved job details, layout, file choices, priorities, and resume metadata for each torrent. |
| `fastresume\` | Cached have-piece data for faster startup verification. |
| `automation.json` | Watch folder, finish actions, tidy library, schedule, groups and transfer options. |
| `episode_history.json` | What was downloaded for followed shows. |
| `quality_presets.json` | Named quality presets. |
| `calendar_watch.json`, `calendar_cache.json`, `posters\` | Your calendar list and cached AniList data. |
| `episodes_on_disk.json` | Folders of episodes already on disk and which files were confirmed. |
| `library_folders.json`, `library-journal.json` | Tidy library folders and copies in progress. |
| `lock.json` | App lock salt and hash (never the PIN). |
| `waiting-adds.json`, `waiting-adds.key` | Links and files waiting while locked, sealed with a local key. |
| `vpn-paused.json`, `vpn-restarts.json` | Torrents paused for a VPN drop, and recent automatic restarts. |
| `restore-journal.json` | Previous files while a backup restore is in progress. |
| `feed_health.json` | Last refresh and recent failures of each feed. |
| `decision_log.json`, `approvals.json` | Download history, and releases waiting for approval. |
| `notifications.json` | The Notices tab. |
| `dht.json` | Saved DHT state. |
| `pixeltorrent.log` | Log file. |
| `licenses.txt` | License notices, written when you open them from Settings. |
| `trackers.txt` | Cached downloaded tracker list. |
| `blocklist.normalized.txt` | Normalized blocklist from the last successful load. |
| `downloads\` | Default download folder (only if you keep the default). |

JSON files are written through temporary files and renamed into place. Settings and resume files keep a one-generation `.bak` that startup can fall back to if the main file is corrupt. Close the app before copying or editing these files.

---

# Part 2 - Troubleshooting & Diagnostics

| Symptom | Cause & Resolution |
|---|---|
| `Only .torrent files can be dropped here` | You dropped something other than a `.torrent` file. Use the file picker for magnets or open the `.torrent` itself. |
| A drop or add does nothing because an Add window is already open. | Only one Add window can be open. Finish or cancel it (`Finish the open Add window, then drop the next file`), then try again. |
| Following shows nothing after pressing Follow. | The follow preview may be set to Future episodes only or a later Starting from episode. Check the show's queue in the RSS Downloader, or unfollow and follow again with the earlier episodes selected. If the feed had no items yet, click Update all. |
| A show with `S2 - 11` titles still gets skipped after upgrading. | The fix applies to newly fetched items. Releases marked seen by an older build stay skipped; download one manually from All items, or remove and re-add the feed to clear its seen items. |
| Search is empty or misses a recent release. | Search only reads cached feed releases. Click Update all, then search again. Check that no facet chip or tag filter is active. |
| A rule does not match an item you expected. | Check the rule's enabled checkbox, its Save path/match fields, and its `Apply rule to feeds` ticks (no ticks means all feeds). Look at MATCHING ARTICLES after Update all. Remember Resolution is exact while Min quality is a floor. |
| A newly followed show's old episode downloads anyway. | Check which cached episodes were selected in the follow preview. Use Future episodes only or Starting from episode to skip earlier ones. Because the cutoff is remembered, a batch release crossing it is skipped as a whole. |
| A magnet shows `Fetching file list from peers.` indefinitely. | Metadata comes from peers. Check connections, proxy settings, and trackers; cancel and retry later, or add it and open Files once metadata arrives. A job with unknown metadata can still download the full torrent. |
| Feeds fail with `feed refused the request (HTTP 403) for ...` or another fetch error. | The server rejected the request or is unreachable. Verify the link in a browser, check proxy/network access, and try Update all again. Some sites block feed readers without a browser session. |
| Speed limits do not seem to apply. | The top-right pill may be in Reduced mode. Left-click to switch, right-click to inspect both presets; 0 means unlimited. Check that you pressed Save settings for Speed. Caps apply live to running jobs. |
| Port forwarding, DHT, LSD, uTP, proxy, blocklist, or GeoIP settings did nothing. | These are the Advanced items marked `*` and require a restart. Close the window completely and relaunch. |
| `HTTP proxies cannot carry peer traffic; uncheck "route all traffic" or use a socks5:// proxy` | You entered an HTTP/HTTPS proxy while Route all traffic is checked. Switch to a `socks5://` or `socks5h://` proxy, or uncheck route-all and accept that peer connections will be direct. |
| DHT and trackers are off even though they are ticked. | Strict proxy mode forces them off along with LSD, the incoming listener, and port mapping. Clear the proxy or route-all setting if that is not what you want. |
| `blocklist failed (...); all peers blocked` | Blocking is enabled but the file or URL could not be loaded. Fix the path/URL, clear the blocklist setting, or replace the file, then restart. Fail-closed behavior blocks all peer traffic on purpose. |
| Every peer country shows `-`. | GeoIP is off, or the app has not been restarted since it was turned on. An address the database does not know also shows `-`. |
| qBittorrent import says no torrents were found. | Close qBittorrent, then use `Choose a folder.` to select the qBittorrent profile folder that contains `BT_backup` (or the `BT_backup` folder itself). The default scan may not match a portable or custom profile location. |
| Import skips some torrents or flags missing files. | Jobs already in PixelTorrent are skipped. Jobs with missing files are skipped unless you tick `Also import the ones with missing files (the missing parts download again)`. Unreadable qB metadata is listed as Could not be read. |
| A torrent spends time checking files at startup. | Startup verifies existing data by default. Cached piece data in `fastresume` reduces re-hashing for jobs that were stopped cleanly. Let the check finish before judging speeds. |
| Show tags were not applied to an existing torrent. | Show tags only copy onto new automatic downloads created after you save the show's tags. Add the tag to existing torrents by hand from the context menu. |
| Remove left my files, or Delete data would not remove them. | Remove from list is designed to keep files; use Delete data to remove downloaded content. If Delete data refuses an unsafe recorded folder, the job is kept rather than deleting an unexpected directory. |
| Stats reset or free disk looks wrong. | Session figures always reset on launch; lifetime fields come from `stats.json`. Free disk follows the drive holding the current default save folder. Lifetime stats save every 30 seconds and on close, so a hard kill can lose the last few seconds. |

For diagnostics, the status line at the bottom of the window is the first place to look: it surfaces settings validation, blocklist, GeoIP, proxy, feed, and import messages without a separate log window.

---

# Part 3 - Developer & Build Guide

## Requirements

| Requirement | Notes |
|---|---|
| Windows 10 or 11, Linux, or macOS | The Windows instructions below use MSVC; see [Linux and macOS](README.md#linux-and-macos) for native builds. |
| Rust and Cargo | Developed and tested with Rust 1.100.1, edition 2021. Use an MSVC-target toolchain that can link a Windows executable. If `cargo` is not on `PATH`, use `%USERPROFILE%\.cargo\bin\cargo.exe`. |
| Git with submodules | The rqbit fork is a git submodule under `third-party/rqbit`. |
| PowerShell | Used for the release/copy script. |
| No Node or Python toolchain | The UI is Slint compiled from Rust by `slint-build`; fonts and images are embedded into the executable. |

## Getting the Source

Clone with the submodule:

```powershell
git clone --recurse-submodules https://github.com/PixelAxolotl/PixelTorrent.git
```

For an existing checkout:

```powershell
git submodule update --init --recursive
```

`third-party/rqbit` points at `https://github.com/PixelAxolotl/rqbit.git`. When moving the submodule gitlink to a new commit, push that commit to a named branch of the fork first so a fresh clone can fetch it.

## Building and Running

Run commands from `app/`:

```powershell
cargo build
cargo run
cargo test
cargo fmt --check
cargo clippy --all-targets
```

If needed, call Cargo by full path:

```powershell
& "$env:USERPROFILE\.cargo\bin\cargo.exe" build
```

### Profiles

`app/Cargo.toml` defines three profiles:

| Profile | Purpose | Settings |
|---|---|---|
| `dev` | Fast local iteration | Line-tables-only debug info; dependencies at opt-level 1. |
| `release` | Everyday build | opt-level `s`, no LTO, 16 codegen units, incremental on, `panic = abort`, stripped. |
| `dist` | Shipping build | Inherits release, adds fat LTO and 1 codegen unit; small executable, slower compile. |

Do not turn on LTO or raise opt-level inside `release`. Use `dist` when you want the smallest binary.

`.cargo/config.toml` in the repository root builds the C runtime into the Windows exe, so it runs without the Visual C++ redistributable. Setting `RUSTFLAGS` turns that off; CI checks it.

### Before a Release

1. Run `tools/update-geoip.ps1` to refresh the country database.
2. Run `python tools/licenses/update-licenses.py` and commit `THIRD-PARTY-LICENSES.txt` if it changed. It needs `cargo install cargo-about --locked --features cli`.
3. Run `python tools/make-source-zip.py` and attach the zip to the release. The source zip GitHub adds by itself leaves out the rqbit fork.
4. Start the **Windows UI test** workflow on GitHub (Actions tab, **Run workflow**). It builds the `dist` exe on Windows and clicks through the real app: links, closing, qBittorrent import, tray, app lock, portable mode, feeds and calendar. Look at its screenshots too. The steps are in `tools/windows-ui/run.py`. It changes settings of the Windows user it runs as, so do not run it on your own PC.

### Build Script

From the repository root:

```powershell
powershell -ExecutionPolicy Bypass -File .\tools\build-and-copy.ps1
```

What it does:

- Parameters: `-Dist` selects the `dist` profile; default is `release`. `-Jobs N` sets Cargo parallelism; default is 1 to avoid paging-file and RAM limits on small machines.
- Runs Cargo on `app\Cargo.toml` with linker override `rust-lld`.
- Stops any running `PixelTorrent.exe` from the repo root.
- Copies `app\target\<profile>\pixeltorrent.exe` to `PixelTorrent.exe` in the repository root, and the matching `.pdb` to `PixelTorrent.pdb`.

Examples:

```powershell
powershell -ExecutionPolicy Bypass -File .\tools\build-and-copy.ps1
powershell -ExecutionPolicy Bypass -File .\tools\build-and-copy.ps1 -Jobs 4
powershell -ExecutionPolicy Bypass -File .\tools\build-and-copy.ps1 -Dist
```

`app/target/` is build output and is gitignored. `app/gen/` is generated by the Slint build tooling; do not hand-edit it.

## Testing and Checks

Run the full suite from `app/`:

```powershell
cargo test
cargo fmt --check
cargo clippy --all-targets
```

Useful targeted commands:

```powershell
cargo test --lib engine::tests
cargo test --test rss_rules
cargo test --test store_roundtrip
cargo test --test ui_view
```

Integration tests live in `app/tests`, one file per area. Normal tests never touch the network. `live_net.rs` contains opt-in live-network checks marked ignored; run those explicitly only when you want to exercise real network paths.

Coverage groups include:

- Command validation, settings apply/migration, store round-trips, and backups (`commands_validate`, `settings_full`, `store_roundtrip`).
- Queue, caps, content layouts, folder safety, idempotent removal, and resume state (`engine_caps`, `slice3_queue`, `content_layout`, `remove_idempotent`, `fastresume`, `slice1_dirs`).
- Feed fetching, cookie handling, title parsing, matching, smart feeds, series selection, following, and picks (`rss_cookies`, `rss_matches`, `rss_rules`, `smart_feeds`, `series_model`, `series_poll`, `following`, `parser_fuzz`).
- Search, tags, lifetime statistics, tracker lists, qBittorrent import, and library helpers (`slice5_search`, `tags`, `lifetime_stats`, `trackers_list`, `qbimport`, `qbimport_execute`, `organize`, `library`).
- Details, peers, checking status, UI model/redesign behavior, picker paths, and glyph coverage (`details_enrichment`, `details_general`, `checking_status`, `peersession_sources`, `ui_redesign`, `ui_view`, `file_picker`, `slint_glyphs`, `audit_fixes`, `review_fixes`).

Two GitHub workflows run on pushes to `main` and on pull requests: `ci.yml` builds and runs the offline test suite on Windows and Ubuntu 24.04 (a lint job reports fmt/clippy without blocking), and `commit-message-check.yml` rejects AI-attribution trailers in commit messages. New features and fixes must work on Linux and Windows. Run the local checks before committing.

## Project Layout

```text
PixelTorrent/
├── app/
│   ├── src/
│   │   ├── main.rs            Startup, windows and shared UI helpers
│   │   ├── wiring/            Main window callbacks: torrents, feeds, downloader, settings
│   │   ├── worker.rs          Background worker: one-second round, automation, trackers
│   │   ├── feed_poll.rs       One feed poll: fetch, decide, download
│   │   ├── lib.rs             Library module list
│   │   ├── commands.rs        User-facing operations and CmdError mapping
│   │   ├── engine.rs          Job state, queue, caps, layouts, resumes, deletion
│   │   ├── peersession.rs     librqbit backend, peers, files, trackers
│   │   ├── store.rs           Settings schema and JSON persistence
│   │   ├── rss.rs             Feed fetching and seen/read keys
│   │   ├── release.rs         Release title parsing and badges
│   │   ├── rules.rs           RSS Downloader rules, simple facets, match preview, search facets
│   │   ├── following.rs       Show grouping, follows, show tags, loose-item picks
│   │   ├── screenshot.rs      `--screenshots` capture of every tab and feed view
│   │   ├── series.rs          Followed-series model
│   │   ├── series_poll.rs     Selecting and downloading new episodes
│   │   ├── tags.rs            Tag validation and assignments
│   │   ├── stats.rs           Lifetime/session statistics and disk free
│   │   ├── trackers.rs        Tracker list fetch, caching, retry schedule
│   │   ├── net.rs             Proxy URL validation and routing policy
│   │   ├── blocklist.rs       Blocklist parsing and normalization
│   │   ├── geoip.rs           .mmdb country lookup, built-in DB-IP data
│   │   ├── qbimport.rs        qBittorrent BT_backup planning and import
│   │   ├── library.rs         Library path templates and safe names
│   │   ├── library_folders.rs Library folder list, kept apart from torrent folders
│   │   ├── organize.rs        Tidy library: finished episodes into the library folder
│   │   ├── on_disk.rs         Episodes already on disk: scan, match, confirm
│   │   ├── automation.rs      Automation, schedule and transfer settings (with autorun.rs, automation_ui.rs)
│   │   ├── create.rs          Create torrent (v2 and hybrid: create_v2.rs)
│   │   ├── calendar*.rs       Calendar tab (with anilist.rs and schedule.rs)
│   │   ├── applock.rs         App lock (waiting links: add_flow.rs, sealed.rs)
│   │   ├── vpn.rs             VPN binding, drop and return
│   │   ├── history.rs         Episode history (missing episodes: missing.rs)
│   │   ├── quality_presets.rs Reusable quality presets
│   │   ├── verification.rs    Force recheck (with relocation.rs, reattach.rs, presence.rs)
│   │   ├── own_files.rs       Safe writes and deletes of torrent files
│   │   ├── backup.rs          Backup and restore
│   │   └── quiet.rs, tray.rs  Notifications, disk guard and tray
│   ├── ui/
│   │   ├── main.slint         All Slint windows and components
│   │   └── fonts/             Bundled OFL fonts and license texts
│   ├── tests/                 Integration tests, one file per area
│   ├── build.rs               Compiles main.slint and embeds resources
│   ├── Cargo.toml             Crate manifest and build profiles
│   └── gen/                   Generated files, do not edit
├── docs/
│   ├── designs/
│   │   └── pixeltorrent.md    Product/design notes (some sections historical)
│   ├── PLANS.md               What was planned and shipped
│   └── WIP-TODO.md            Open items
├── third-party/
│   └── rqbit/                 Git submodule: PixelAxolotl/rqbit fork
├── tools/
│   └── build-and-copy.ps1     Release/dist build and root copy
├── AGENTS.md                  Contributor rules
├── README.md
└── DOCS.md
```

## Architecture and Module Map

PixelTorrent is one Rust crate (`pixeltorrent`) with a library plus a thin binary.

### Runtime Shape

- **UI thread:** runs the Slint event loop and window callbacks from `wiring/`. Callbacks read inputs, call library functions, and refresh view properties.
- **Background worker:** `worker.rs` owns periodic HTTP work such as feed polling (`feed_poll.rs`), tracker-list refresh, and magnet metadata prefetch, plus a one-second engine tick. It posts UI updates through `slint::invoke_from_event_loop`.
- **Engine:** `engine.rs` manages job state, the waiting queue, concurrency and speed caps, seeding goals, file selection, content layout, resuming, and safe data deletion. It delegates actual torrent transfers to `peersession.rs`.
- **PeerSession:** owns the librqbit session and backend. It lists torrent files, exposes peer and tracker details, applies caps, and builds session options from settings (listening, DHT, LSD, proxy policy, tracker settings, fastresume).
- **Store:** `store.rs` owns JSON paths under `%APPDATA%\pixeltorrent`, loading and saving settings, feeds, rules, tags, stats, resumes, and other state.
- **Commands:** `commands.rs` turns settings form input, add requests, searches, and other intents into validated operations. Errors become `CmdError { code, message }`.

### Feature Ownership

| Feature | Core modules |
|---|---|
| Add torrents, files, priorities, content layout | `main.rs` (dialogs), `commands.rs`, `engine.rs`, `peersession.rs`, `store.rs` |
| Queue, caps, speeds, seeding | `engine.rs`, `commands.rs`, `peersession.rs`, `net.rs` (cap application) |
| RSS feeds, show recognition, follows | `rss.rs`, `release.rs`, `following.rs`, `series.rs`, `series_poll.rs` |
| RSS Downloader and Search | `rules.rs`, `rss.rs`, `following.rs`, `commands.rs`, `store.rs` |
| Tags, statistics, saved state | `tags.rs`, `stats.rs`, `store.rs` |
| Details, peers, chunks, trackers | `peersession.rs`, `geoip.rs`, `engine.rs`, `main.rs` |
| Network privacy | `net.rs`, `blocklist.rs`, `geoip.rs`, `trackers.rs`, `peersession.rs` |
| qBittorrent import | `qbimport.rs`, `commands.rs`, `engine.rs` |
| Calendar | `calendar.rs`, `calendar_model.rs`, `calendar_ui.rs`, `anilist.rs`, `schedule.rs` |
| Automation and tidy library | `automation.rs`, `autorun.rs`, `organize.rs`, `library_folders.rs` |

### Module Notes

- `release.rs` parses release titles into show, season, episode, resolution, source, codec, version, and group fields. Parsing tests and fuzz-style inputs live in the test suite.
- `rules.rs` holds the `DownloadRule` schema, simple-mode conversion and facets, title matching, and the search facet list. `ignore_days` with the rule's last-match timestamp implements the cooldown.
- `following.rs` groups parsed feed items into shows, tracks follow state through `series.rs`, copies show tags onto automatic downloads, and stores loose-item picks.
- `series_poll.rs` decides which new episodes are eligible, tries the best release among simultaneous arrivals, and holds lower-priority releases as fallbacks.
- `net.rs` validates proxy URLs and produces the proxy plan: scheme support, SOCKS peer routing, HTTP-only proxying, and strict mode. `peersession.rs` turns strict mode into disabled DHT/LSD/trackers/listener/port mapping.
- `blocklist.rs` parses `.p2p`, `.dat`, plain IP/CIDR, and gzip inputs, merges ranges, and writes the normalized file. Failure paths produce the explicit fail-closed deny-all list.
- `geoip.rs` reads `.mmdb` country databases without a network lookup: the built-in DB-IP one, or the user's file. An unreadable file falls back to the built-in one.
- `qbimport.rs` reads qBittorrent backup `.torrent` plus optional `.fastresume` files, plans the import as a dry run, and reuses existing data directories and layouts. It never modifies qBittorrent files.
- `organize.rs` puts finished episodes of followed shows into the library folder, with names from `library.rs`. `library_folders.rs` keeps that folder apart from every folder torrents use.

## Invariants and Coding Rules

These rules come from `AGENTS.md` and reflect how the code is structured:

- **Keep logic out of UI callbacks.** Business logic belongs in the library modules (`engine`, `store`, `commands`, and feature modules). `wiring/` and `main.rs` wire Slint properties and callbacks to those functions.
- **Typed errors per module.** Modules define typed errors such as `StoreError` and `EngineError`; the command layer converts them to `CmdError { code, message }`. Display implementations carry useful context. Do not use `unwrap()` on user input or I/O in request paths. Reserve `fatal()`/`expect()` for unrecoverable startup failures.
- **Lock order is engine, then store, then leaf state.** Leaf locks (view, selected, add window, files window, picker state) come after store. Never hold a lock across a network fetch.
- **The worker thread owns HTTP.** Periodic feed polling, tracker list downloads, and related fetches run off the UI thread. Marshal UI updates with `slint::invoke_from_event_loop`.
- **Persistence format is plain JSON under `%APPDATA%\pixeltorrent`.** Keep `Store::open` paths and `StoreError::Corrupt` handling intact. New persisted fields need serde defaults so old files load cleanly; legacy keys such as the old layout boolean and blocklist URL alias must keep migrating.
- **Tests avoid the network.** Put integration tests under `app/tests`, one file per area, and make live-network checks opt-in ignored tests. Run `cargo test` before committing.
- **No unnecessary dependencies.** Rust edition 2021. Use the standard library, existing crates, or existing house patterns before adding a crate.
- **Do not rely on `catch_unwind`.** Release profiles use `panic = abort`; failures should surface through `Result` and typed errors, not caught panics.
- **Keep `release` lean.** The fast release profile is intentional; reserve LTO and single codegen unit for `dist`.
- **Documentation follows changes.** Product behavior changes update `docs/designs/pixeltorrent.md`; open work goes in `docs/WIP-TODO.md` and finished work is summarised in `docs/PLANS.md`.
- **Git etiquette.** Push to `origin` only when asked. If the `third-party/rqbit` gitlink changes, push the fork commit to a named branch on `https://github.com/PixelAxolotl/rqbit` first. Use Conventional Commits (`feat(scope): summary`) with no AI attribution trailers.

### Persistence and Error Handling Flow

1. UI callback in `wiring/` reads form controls into plain values.
2. A `commands.rs` function validates input (paths, proxy URL, speed strings, feeds, tags, rules) using owning-module helpers and returns a typed error on failure.
3. On success, `commands.rs` updates `engine.rs` and/or `store.rs` inside the allowed lock order, releasing locks before any network work.
4. `store.rs` writes JSON through a temporary file and rename, keeping `settings.json` and resume `.bak` copies where supported. Corrupt or missing files are surfaced as `StoreError::Corrupt` or recovered from the backup with a startup notice.
5. The callback refreshes Slint properties and status text; invalid settings leave stored values unchanged.

## Extending the App

- **New user action:** add a command in `commands.rs` or the owning feature module, cover validation with an integration test, then call it from a callback in `wiring/`. Keep UI labels and logic separate.
- **New persisted setting:** add a serde field with a default in the right struct in `store.rs`, add migration handling if an older key exists, and test round-trips and legacy files in `settings_full` or `store_roundtrip`. Preserve existing `Store::open` behavior.
- **New RSS rule filter or parsed badge:** update `release.rs` and/or `rules.rs`, extend the Simple/Advanced mapping in `rules.rs`, add cases to `rss_rules`/`rss_matches`/`parser_fuzz`, and reflect the field in the RSS Downloader preview and Slint form.
- **New network option:** validate it in `net.rs` or the relevant module, apply it in `peersession.rs` session options, mark in the UI whether it needs a restart, and add tests around option building or validation. Never add network calls while holding engine or store locks.
- **UI changes:** edit `app/ui/main.slint` and wire new properties/callbacks in `app/src/wiring/`. The build compiles and embeds resources through `build.rs`; do not hand-edit `app/gen/`.
- **Run checks before committing:** `cargo test`, `cargo fmt --check`, and `cargo clippy --all-targets` from `app/`.

---

# Part 4 - License

PixelTorrent is free software licensed under the GNU General Public License v3.0 only (`GPL-3.0-only`). The full text is in `LICENSE` at the repository root; `app/Cargo.toml` declares the same license.

Third-party components retain their own licenses and terms:

- The rqbit fork in `third-party/rqbit` (a git submodule pointing at `https://github.com/PixelAxolotl/rqbit.git`), licensed under Apache-2.0.
- The Rust crates listed in `app/Cargo.toml`, including Slint (`GPL-3.0-only`), librqbit (`Apache-2.0`), tokio, serde, reqwest, rfd, windows-sys, and others.
- The bundled fonts in `app/ui/fonts` (DotGothic16 and Zen Kaku Gothic New), which ship with their SIL Open Font License files in the same folder.

`THIRD-PARTY-LICENSES.txt` lists all of them with their license texts. It is built into the app (Settings > Background > Show licenses), so the exe carries its notices with it.
