# PixelTorrent feature backlog

Use the **PT numbers** to assign work. They follow the original brainstorm and stay fixed when priorities change. Unchecked items are proposals. PT-39 is already available.

The three features I’d prioritize for people who follow shows are **PT-02** (choose where to start), **PT-01** (find missing episodes) and **PT-03** (organize completed downloads).

## Suggested order

| Round | Tasks | Why this order |
| --- | --- | --- |
| 1 | PT-02 + PT-21, PT-05, PT-11, PT-12 | Let users see what Follow will do, understand skipped releases and recover existing downloads. |
| 2 | PT-04, PT-01, PT-03, PT-07 | Keep a reliable episode history, use it to spot gaps and organize the results. |
| 3 | PT-31, PT-13, PT-14, PT-18 | Improve connection handling, queue throughput and disk planning. |
| Later | PT-10, PT-08 | Recognize existing libraries and show upcoming episodes once the underlying episode data is reliable. |

Other open tasks can be assigned independently where their scope allows. Effort estimates for the first ten ideas are preliminary.

## Assigning work

Copy this brief and fill in the task ID and owner.

> **Task** PT-__ · **Owner** ___  
> Read the task below, [AGENTS.md](../AGENTS.md) and the current implementation. Check for work already in progress. Own only the assigned scope and coordinate shared files with other agents. Use the checkbox description as the acceptance criteria. Report the files changed, tests run, results and any remaining decisions.

Keep assignments in the task tracker or agent chat so parallel agents don't all edit this file. When work ships, update the [product design](designs/pixeltorrent.md) and [history](PLANS.md), reconcile any matching [open work](WIP-TODO.md) and check off the original ID here.

### Work that overlaps

- **PT-02 + PT-21** belong together. The preview and the actual download must use the same episode selection. PT-29 can later pace those downloads.
- **PT-05, PT-06 and PT-26** should share the same explanations. PT-05 explains one release, PT-06 records past decisions and PT-26 tests unsaved rules.
- **PT-04, PT-01 and PT-10** need to distinguish a recorded download from a file known to exist on disk. Agree on how season numbers, absolute episode numbers and packs are represented.
- **PT-11 and PT-12** share file verification. **PT-13 and PT-14** share stall detection. Assign each pair together or agree on the shared behavior first.
- **PT-31 and PT-32** already appear in the open work list. Resolve the questions there before implementation. The airing calendar and feed health view were previously deferred.

## Following and episode management

- [ ] **PT-01 · Missing episode detection** (Medium) — Flag gaps between known episodes of a followed show. Offer matching releases from cached feeds and distinguish unavailable episodes from ones the user skipped.
- [x] **PT-02 · Follow customization** (Medium) — Offer all cached episodes, future episodes only or a starting episode. Remember the choice across restarts and avoid adding earlier episodes on later polls.
- [ ] **PT-03 · Automatic library organization** (Medium) — Preview a show and season path such as `Show/Season 01/Show - S01E03.mkv`. Organize completed episodes without overwriting files or interrupting seeding. Review the existing [library](../app/src/library.rs) and [organize](../app/src/organize.rs) helpers first.
- [x] **PT-04 · Episode download history** (Medium) — Keep release group, quality, date and last known location after a torrent leaves the queue. Show whether the file can still be found.
- [x] **PT-05 · Why wasn't this downloaded?** (Small) — Expand Item Details with the deciding reason, such as a codec mismatch, an existing episode, a preferred release still pending or another release winning. Reuse the [series matcher](../app/src/series.rs).
- [ ] **PT-06 · Download decision history** (Medium) — Show a chronological record of automatic adds, skips, holds and failures with the responsible show or rule. Preserve the original reason when preferences change.
- [x] **PT-07 · Reusable quality profiles** (Medium) — Save named presets such as Anime 1080p or HEVC Preferred, assign them to several shows and preview which shows an edit will affect.
- [ ] **PT-08 · Upcoming episodes calendar** (Large) — Show expected release dates for followed shows. Distinguish estimates from confirmed dates and handle skipped weeks, delays and unknown dates. Choose the schedule source before building.
- [ ] **PT-09 · Per-show download settings** (Medium) — Let future downloads inherit a show's speed group, seeding goals and queue priority. Show which settings fall back to global defaults.
- [ ] **PT-10 · Library awareness** (Large) — Scan user-selected folders for existing episodes. Preview matches, ask about ambiguous files and suppress duplicate downloads for confirmed matches without changing the originals.

## Torrent management

- [x] **PT-11 · Force recheck** — Verify local files on demand, report missing or damaged pieces and let the user resume to repair them. Preserve file selection and pause state.
- [x] **PT-12 · Set location** — Support moving torrent data and pointing a torrent at files already moved. Verify the destination, avoid overwrites and keep the original location recoverable on failure.
- [ ] **PT-13 · Stalled torrent detection** — Flag active downloads with no progress over a defined interval. Show observable causes when available and clear the flag when progress resumes.
- [ ] **PT-14 · Smart queue** — Optionally let another queued torrent use a stalled download's slot. Respect manual pauses, force starts and queue limits when the stalled torrent recovers.
- [ ] **PT-15 · Batch magnet import** — Accept multiple pasted links, flag invalid entries and duplicates, then let the user review and add the selected items together.
- [ ] **PT-16 · File selection presets** — Save exclusions for samples, extras or extensions. Preview the selected files once metadata arrives and allow per-torrent overrides.
- [ ] **PT-17 · Torrent priority levels** — Offer Low, Normal, High and Urgent for whole torrents. Preserve manual order within a priority and keep file priorities independent.
- [ ] **PT-18 · Disk space forecast** — Estimate free space per drive after queued and active downloads finish. Count remaining selected bytes and identify torrents whose size is still unknown.
- [ ] **PT-19 · Duplicate torrent handling** — When adding an existing torrent, preview new trackers and offer to merge them without creating a second job or changing private torrent behavior.
- [ ] **PT-20 · Temporary speed limits** — Apply reduced speeds for 15 minutes, an hour or until a chosen time. Show the expiry and return to the applicable schedule or preset afterward.

## RSS and automation

- [x] **PT-21 · Follow preview** — Show the episodes and release count that would enter the queue before the user confirms Follow. Update the preview as options change. Cancel leaves the show and queue untouched.
- [ ] **PT-22 · Release group preferences** — Let users rank preferred groups, set a wait window and see when a fallback release becomes eligible.
- [ ] **PT-23 · Show aliases editor** — Manage alternative titles and abbreviations for a followed show. Preview matching cached releases and warn when another show uses the same alias.
- [ ] **PT-24 · Season-specific following** — Restrict a follow to selected seasons. Show how releases without a season number will be handled.
- [ ] **PT-25 · Feed health dashboard** — Show last successful refresh, recent failures, new item counts and inactive feeds. Distinguish a successful refresh with no new releases from a failed refresh.
- [ ] **PT-26 · RSS rule testing** — Extend Matching Articles Preview to show rejected releases and the conditions they failed. Testing unsaved edits must leave downloads and read state unchanged.
- [ ] **PT-27 · Automatic tagging rules** — Apply tags based on feed, resolution, release group, codec or size. Preserve manual tags and avoid duplicates.
- [ ] **PT-28 · Download approval inbox** — Hold matches from selected rules for review. Allow approval or dismissal and remember the decision across refreshes.
- [ ] **PT-29 · Catch-up mode** — Limit how many older episodes enter the queue each day while allowing new releases through. Show how many are left and let the user stop the catch-up.
- [ ] **PT-30 · OPML import and export** — Exchange RSS subscriptions with other readers. Preview duplicate or invalid feeds and warn before exporting addresses that may contain private tokens.

## Windows integration and convenience

- [x] **PT-31 · VPN adapter binding** — Let users select an adapter and define what stops on disconnection and when transfers resume. Confirm traffic coverage and test adapter loss, startup without the adapter and reconnection.
- [ ] **PT-32 · App lock** — Offer an optional PIN or password before revealing downloads. Decide when to relock and what the tray and notifications may reveal while locked.
- [ ] **PT-33 · Taskbar progress** — Show aggregate download progress on the Windows taskbar and update it for paused, error and idle states.
- [ ] **PT-34 · After-download actions** — Offer sleep, hibernate, shutdown or quit when the queue finishes. Define how seeding and errors affect completion and provide a cancellable countdown.
- [ ] **PT-35 · Portable mode** — Keep settings and resume data beside the executable when explicitly enabled. Report unwritable locations and leave the existing AppData profile intact.
- [ ] **PT-36 · Clipboard magnet detection** — When enabled, offer to review a newly copied magnet once. Ignore unrelated clipboard content and never add a link without confirmation.
- [ ] **PT-37 · Notification center** — Keep recent completions, warnings and errors in one place with read and clear actions. Respect notification preferences.
- [ ] **PT-38 · Metered connections** — Let users choose whether to pause or reduce transfers on metered networks. Restore the previous mode without resuming manually paused jobs.
- [x] **PT-39 · Start with Windows** — Already available under Settings → Tray and startup. The [Windows registration code](../app/src/winreg.rs) supports starting minimized to the tray.
- [ ] **PT-40 · Prevent sleep during downloads** — Optionally keep Windows awake while downloads run and release the request when they pause, finish or the app exits.

## Interface improvements

- [ ] **PT-41 · Live speed graph** — Show upload and download rates over the last minute, hour or day with labeled units and time ranges.
- [ ] **PT-42 · Command palette** — Open a searchable list of actions and settings with Ctrl+K. Support keyboard navigation and explain unavailable commands.
- [ ] **PT-43 · Saved filters** — Save named combinations of status, tags, size and other conditions for quick access from the sidebar.
- [ ] **PT-44 · Torrent activity timeline** — Show when a torrent was added, checked, paused, resumed, completed and seeded. Keep this distinct from RSS decisions in PT-06.
- [ ] **PT-45 · System theme** — Add a System appearance option that responds to Windows theme changes while preserving explicit Light and Dark choices.
- [ ] **PT-46 · Accent colors** — Offer accessible accent choices in both themes, keep pink as the default and provide a reset action.
- [ ] **PT-47 · Settings search** — Filter the scrolling Settings page by setting or section name. Jump to a result without losing unsaved edits.
- [ ] **PT-48 · Column presets** — Save and switch between named torrent table layouts, including visible columns, order and widths. Retain the existing reset behavior.

## Outside the current scope

Keep search focused on the user's feeds. Leave a built-in player, public indexer search, plugin marketplace, cloud accounts and sync, embedded browser, AI recommendations and a full media server out of this backlog.
