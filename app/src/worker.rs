//! The background worker: once a second it advances the engine, runs the
//! automation, polls the feeds when they are due, and hands the results to the
//! window. Locks are taken briefly, in the documented order, never across I/O.

use super::*;
use pixeltorrent::library_folders::LibraryFolders;
use std::collections::HashSet;
use std::sync::mpsc::Receiver;

/// Seconds between two tries to fetch the file list of one magnet link.
const MAGNET_RETRY_SECS: u64 = 15;
/// Failed tries before a queued magnet link is marked as an error.
const MAGNET_TRIES: u32 = 8;

/// What the worker's own fetch threads report back.
enum WorkerEvent {
    DialogResolved {
        generation: u64,
        result: Result<Vec<ListedFile>, String>,
    },
    JobResolved {
        id: String,
        result: Result<(), String>,
    },
    HitFetched {
        link: String,
        result: Result<Vec<u8>, String>,
        layout: Option<ContentLayout>,
    },
    Polled(PollResult),
}

/// What one poll of the feeds came to.
#[derive(Default)]
struct PollResult {
    /// The manual refresh it answers.
    answers: Option<u64>,
    refreshed: Option<String>,
    problems: Vec<String>,
}

/// The feed poll, which runs on a thread of its own: slow feeds must not hold
/// up the torrent list. One at a time.
#[derive(Default)]
struct PollThread {
    running: bool,
    /// Asked for, and not started yet.
    wanted: bool,
    answers: Option<u64>,
    /// Finished, and not shown yet.
    done: Option<PollResult>,
}

/// What the thread that fills the tidy library shares with the worker.
#[derive(Default)]
pub struct LibraryThread {
    busy: AtomicBool,
    /// The library folder was not there.
    waiting: AtomicBool,
    notes: Mutex<Vec<String>>,
}

/// Metadata prefetch state for one queued job without a backend handle.
#[derive(Default)]
struct JobTry {
    inflight: bool,
    next_tick: u64,
    fails: u32,
}

/// Metadata fetches for the magnet staged in the Add window.
#[derive(Default)]
struct DialogTry {
    /// Generation of the staged magnet last asked about.
    asked: u64,
    inflight: bool,
    next_tick: u64,
}

/// The speed schedule as last applied.
#[derive(Default)]
struct ScheduleState {
    on: bool,
    /// Caps last pushed (None while it is idle).
    applied: Option<(u32, u32)>,
}

struct Worker {
    shared: Arc<Shared>,
    window: slint::Weak<Main>,
    requests: Receiver<WorkerRequest>,
    event_tx: Sender<WorkerEvent>,
    event_rx: Receiver<WorkerEvent>,
    /// Seconds since the worker started, one per round.
    tick: u64,
    dialog: DialogTry,
    job_tries: HashMap<String, JobTry>,
    last_stats_at: Option<Instant>,
    quiet: QuietState,
    schedule: ScheduleState,
    awake: power::KeepAwake,
    poll: PollThread,
    /// Links whose .torrent download is still running, so a second click
    /// does not fetch and offer the same torrent twice.
    hit_links: HashSet<String>,
    /// Reduced mode was on for a while in the last round. True at the start, so
    /// one that ended while the app was closed gets cleared.
    temporary_limits: bool,
}

/// The torrent list and the selected torrent as the window shows them.
/// What only an open window shows.
struct ListView {
    rows: Vec<JobRow>,
    /// The torrent of each row.
    jobs: Vec<Job>,
    presets: PresetRows,
    detail: Option<(DetailView, String)>,
}

struct Snapshot {
    /// `None` while the window is hidden or minimized.
    list: Option<ListView>,
    summary: String,
    /// Total download and upload rates of every torrent.
    speeds: (u64, u64),
    counts: StatusCounts,
    tray_tip: String,
    all_paused: bool,
    /// Only Windows has a taskbar button to show it on.
    #[cfg_attr(not(windows), allow(dead_code))]
    taskbar: pixeltorrent::taskbar::Progress,
}

/// Everything one round hands to the window.
struct Update {
    snapshot: Snapshot,
    stats: StatsLines,
    /// The file list of the staged magnet arrived, or was given up on.
    files_ready: bool,
    /// The manual refresh this round answers, and its result.
    answers: Option<u64>,
    refreshed: Option<String>,
    poll_errors: Vec<String>,
    problems: Vec<String>,
}

pub fn spawn(window: &Main, shared: &Arc<Shared>, requests: Receiver<WorkerRequest>) {
    let window = window.as_weak();
    let shared = shared.clone();
    std::thread::spawn(move || {
        log::info!("worker thread started");
        let (event_tx, event_rx) = mpsc::channel();
        let mut worker = Worker {
            shared,
            window,
            requests,
            event_tx,
            event_rx,
            tick: 0,
            dialog: DialogTry::default(),
            job_tries: HashMap::new(),
            last_stats_at: Some(Instant::now()),
            quiet: QuietState::default(),
            schedule: ScheduleState::default(),
            awake: power::KeepAwake::default(),
            poll: PollThread::default(),
            hit_links: HashSet::new(),
            temporary_limits: true,
        };
        loop {
            std::thread::sleep(Duration::from_secs(1));
            worker.tick += 1;
            worker.round();
        }
    });
}

impl Worker {
    fn round(&mut self) {
        let mut problems: Vec<String> = Vec::new();
        self.take_requests();
        let files_ready = self.take_events(&mut problems);
        let stats = self.advance_engine();
        self.end_temporary_limits(&mut problems);
        self.run_automation(&mut problems);
        // After the automation: finished files are moved by now.
        self.watch_power();
        self.follow_system_theme();
        if self.tick.is_multiple_of(30) {
            save_stats_if_dirty(&self.shared);
        }
        quiet_tick(&self.shared, &mut self.quiet, self.tick);
        // A restart in the middle of a poll could lose what it found.
        if !self.poll.running {
            restart_for_vpn_when_idle(&self.shared);
        }
        let vpn_open = self.shared.vpn_gate.load(Ordering::SeqCst);
        let poll_secs = lock_store(&self.shared)
            .load_settings()
            .map(|s| s.poll_secs)
            .unwrap_or(300)
            .max(1);
        if self.tick.is_multiple_of(60) {
            if let Err(e) = lock_engine(&self.shared).save_all() {
                problems.push(format!("periodic save: {e}"));
            }
            refresh_trackers(&self.shared, &mut problems);
        }
        self.resolve_staged_magnet();
        self.resolve_queued_magnets(vpn_open);

        self.poll_feeds(poll_secs, &mut problems);
        let polled = self.poll.done.take().unwrap_or_default();
        for problem in problems.iter().chain(&polled.problems) {
            log_worker_notice(problem);
            if !is_info_notice(problem) {
                extras_ui::record(&self.shared, notices::Kind::Warning, "Problem", problem);
            }
        }
        let update = Update {
            // Taken last: the work above can take seconds.
            snapshot: {
                apply_tag_rules(&self.shared);
                snapshot(&self.shared)
            },
            stats,
            files_ready,
            answers: polled.answers,
            refreshed: polled.refreshed,
            poll_errors: polled.problems,
            problems,
        };
        let window = self.window.clone();
        let shared = self.shared.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = window.upgrade() {
                show_update(&w, &shared, update);
            }
        });
    }

    /// Start a poll of the feeds when one is due or asked for.
    fn poll_feeds(&mut self, poll_secs: u64, problems: &mut Vec<String>) {
        // Once shortly after launch instead of waiting a full interval, so a
        // new feed or a short session still gets fetched.
        let due = self.tick == 3 || self.tick.is_multiple_of(poll_secs);
        if self.poll.running {
            return;
        }
        if !std::mem::take(&mut self.poll.wanted) && !due {
            return;
        }
        let answers = self.poll.answers.take();
        // Without the VPN nothing is asked for; a manual refresh says so.
        if !self.shared.http.is_open() {
            if answers.is_some() {
                problems.push("waiting for VPN".to_owned());
                self.poll.done.get_or_insert_default().answers = answers;
            }
            return;
        }
        self.poll.running = true;
        let shared = self.shared.clone();
        let window = self.window.clone();
        let tx = self.event_tx.clone();
        std::thread::spawn(move || {
            let mut problems = Vec::new();
            let refreshed = feed_poll::poll(&shared, &mut problems);
            show_poll_result(&window, &shared);
            let _ = tx.send(WorkerEvent::Polled(PollResult {
                answers,
                refreshed,
                problems,
            }));
        });
    }

    /// Start what the UI asked for.
    fn take_requests(&mut self) {
        while let Ok(request) = self.requests.try_recv() {
            match request {
                WorkerRequest::FetchHit { link, layout } => {
                    if !self.hit_links.insert(link.clone()) {
                        continue;
                    }
                    let http = self.shared.torrent_http.clone();
                    let tx = self.event_tx.clone();
                    std::thread::spawn(move || {
                        let result = http.fetch_torrent(&link).map_err(|e| e.message);
                        let _ = tx.send(WorkerEvent::HitFetched {
                            link,
                            result,
                            layout,
                        });
                    });
                }
                WorkerRequest::PollFeeds(id) => {
                    self.poll.wanted = true;
                    self.poll.answers = id.or(self.poll.answers);
                }
            }
        }
    }

    /// Handle finished background fetches. True when the file list of the
    /// staged magnet is settled.
    fn take_events(&mut self, problems: &mut Vec<String>) -> bool {
        let mut files_ready = false;
        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                WorkerEvent::DialogResolved { generation, result } => {
                    files_ready |= self.dialog_resolved(generation, result, problems);
                }
                WorkerEvent::JobResolved { id, result } => self.job_resolved(&id, result),
                WorkerEvent::HitFetched {
                    link,
                    result: Ok(bytes),
                    layout,
                } => {
                    self.hit_links.remove(&link);
                    let last = self.hit_links.is_empty();
                    let name = commands::torrent_label(&link, &bytes);
                    let window = self.window.clone();
                    let shared = self.shared.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if last {
                            if let Some(w) = window.upgrade() {
                                if w.get_status() == commands::FETCHING_TORRENT {
                                    w.set_status("".into());
                                }
                            }
                        }
                        let source = PendingSource::Torrent { name, bytes };
                        offer_add(&shared, source, layout);
                    });
                }
                WorkerEvent::HitFetched {
                    link,
                    result: Err(e),
                    ..
                } => {
                    self.hit_links.remove(&link);
                    log::error!("worker: torrent download failed: {e}");
                    problems.push(format!("could not download the torrent file: {e}"));
                }
                WorkerEvent::Polled(result) => {
                    self.poll.running = false;
                    self.poll.done = Some(result);
                }
            }
        }
        files_ready
    }

    fn dialog_resolved(
        &mut self,
        generation: u64,
        result: Result<Vec<ListedFile>, String>,
        problems: &mut Vec<String>,
    ) -> bool {
        if generation == self.dialog.asked {
            self.dialog.inflight = false;
        }
        // Read before the files lock: store must not be taken while a leaf
        // lock is held.
        let settings = lock_store(&self.shared).load_settings().ok();
        let warn_risky = settings.as_ref().is_none_or(|s| s.quiet.warn_suspicious);
        let mut staged = lock_files(&self.shared);
        match add_flow::apply_resolved(staged.as_mut(), generation, result, warn_risky) {
            add_flow::Resolved::Listed => {
                if let (Some(state), Some(settings)) = (staged.as_mut(), &settings) {
                    settings.file_skip.untick(&state.files, &mut state.checked);
                }
                true
            }
            add_flow::Resolved::GaveUp(link) => {
                problems.push(format!(
                    "could not fetch file list for {link:.60}… — Add will download everything"
                ));
                true
            }
            add_flow::Resolved::Ignored => false,
        }
    }

    fn job_resolved(&mut self, id: &str, result: Result<(), String>) {
        let Some(entry) = self.job_tries.get_mut(id) else {
            return;
        };
        entry.inflight = false;
        entry.next_tick = self.tick + MAGNET_RETRY_SECS;
        let Err(e) = result else {
            entry.fails = 0;
            return;
        };
        entry.fails += 1;
        if entry.fails >= MAGNET_TRIES {
            log::error!("worker: metadata fetch failed for {id}: {e}");
            lock_engine(&self.shared).mark_error(id, format!("metadata fetch failed: {e}"));
        }
    }

    fn advance_engine(&mut self) -> StatsLines {
        let save_path = lock_store(&self.shared)
            .load_settings()
            .map(|s| s.save_path)
            .unwrap_or_default();
        let mut engine = lock_engine(&self.shared);
        engine.tick();
        automation_ui::queue_removed(&self.shared, &mut engine);
        let jobs = engine.jobs();
        let since = pixeltorrent::engine::whole_secs_since(&mut self.last_stats_at, Instant::now());
        update_stats(&self.shared, &jobs, since.min(30), &save_path)
    }

    /// Keep the computer awake while downloading, and start or stop the
    /// countdown of the after-download action.
    fn watch_power(&mut self) {
        let jobs = lock_engine(&self.shared).jobs();
        let keep = lock_store(&self.shared)
            .load_settings()
            .is_ok_and(|s| s.quiet.keep_awake);
        self.awake.set(keep && power::downloading(&jobs));

        let (action, state) = {
            let mut after = lock_after(&self.shared);
            if after.action == AfterAction::Nothing {
                return;
            }
            (after.action, after.watch.observe(&jobs))
        };
        if state == QueueState::Idle {
            return;
        }
        let window = self.window.clone();
        let shared = self.shared.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = window.upgrade() else { return };
            match state {
                QueueState::Finished => wiring::system::start_countdown(&w, &shared, action),
                // A new download: wait for that one too.
                _ => wiring::system::stop_countdown(&w),
            }
        });
    }

    /// Fill the tidy library on a thread of its own, as a copy to another
    /// drive takes long.
    fn run_library(&self, store: Store, problems: &mut Vec<String>) {
        let thread = self.shared.library_thread.clone();
        problems.append(&mut thread.notes.lock().unwrap_or_else(|e| e.into_inner()));
        // While the folder is away, look for it less often.
        if thread.waiting.load(Ordering::SeqCst) && !self.tick.is_multiple_of(15) {
            return;
        }
        let pending =
            LibraryFolders::load(&store).is_ok_and(|f| f.enabled && !f.pending.is_empty());
        if !pending || thread.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            let notes = autorun::run_library(&shared.engine, &store, &thread.waiting);
            let mut told = thread.notes.lock().unwrap_or_else(|e| e.into_inner());
            told.extend(notes);
            thread.busy.store(false, Ordering::SeqCst);
        });
    }

    /// When a temporary Reduced mode is over, go back to the schedule or the
    /// Normal limits.
    fn end_temporary_limits(&mut self, problems: &mut Vec<String>) {
        let now = rss::now_unix();
        let Ok(settings) = lock_store(&self.shared).load_settings() else {
            return;
        };
        let on = settings.temporary_until(now).is_some();
        let ended = std::mem::replace(&mut self.temporary_limits, on) && !on;
        if !ended {
            return;
        }
        apply_speed_limits(&self.shared, &settings);
        let cleared = commands::end_temporary_limits(&lock_store(&self.shared), now);
        if let Err(e) = cleared {
            problems.push(format!("speed limits: {}", e.message));
        }
        let window = self.window.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = window.upgrade() {
                push_caps_to_ui(&w, &settings);
            }
        });
    }

    fn follow_system_theme(&mut self) {
        if !self.tick.is_multiple_of(3) || !view_snapshot(&self.shared).prefs.follow_system_theme {
            return;
        }
        let Some(dark) = pixeltorrent::appearance::system_dark() else {
            return;
        };
        if view_snapshot(&self.shared).prefs.dark_theme == dark {
            return;
        }
        let window = self.window.clone();
        let shared = self.shared.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = window.upgrade() else { return };
            let prefs = {
                let mut view = lock_view(&shared);
                // Light or Dark may have been picked meanwhile.
                if !view.prefs.follow_system_theme {
                    return;
                }
                view.prefs.dark_theme = dark;
                view.prefs.clone()
            };
            wiring::system::apply_appearance(&w, &shared);
            persist_prefs(&shared, &w, &prefs);
        });
    }

    /// Speed schedule, speed groups, post-completion actions and the watch
    /// folder. No lock is held here; each helper takes the locks it needs.
    fn run_automation(&mut self, problems: &mut Vec<String>) {
        // The UI thread serializes this with form edits so neither overwrites
        // the other's automation settings.
        let window = self.window.clone();
        let ui_shared = self.shared.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = window.upgrade() {
                automation_ui::apply_pending_groups(&ui_shared, Some(&w));
            }
        });
        let shared = &self.shared;
        let auto = automation_ui::current(shared);
        self.schedule.apply(shared, &auto, self.tick);
        {
            let mut engine = lock_engine(shared);
            let running = engine.running_ids();
            engine.apply_torrent_limits(&auto.group_limits(&running));
        }
        let store = lock_store(shared).clone();
        problems.extend(autorun::handle_completions(&shared.engine, &store, &auto));
        if shared.library_backfill.swap(false, Ordering::SeqCst) {
            problems.extend(autorun::backfill_library(&shared.engine, &store));
        }
        self.run_library(store.clone(), problems);
        if auto.watch_enabled && self.tick.is_multiple_of(5) {
            let dir = PathBuf::from(auto.watch_dir.trim());
            for outcome in autorun::scan_watch_folder(&shared.engine, &shared.store, &dir) {
                match (&outcome.added, &outcome.error) {
                    (Some(_), None) => {
                        problems.push(format!("watch folder: added {}", outcome.file));
                    }
                    (_, Some(e)) => {
                        problems.push(format!("watch folder: {}: {e}", outcome.file));
                    }
                    (None, None) => {}
                }
            }
        }
    }

    /// Fetch the file list for the magnet in the Add window: at once, then
    /// every 15 s, up to 8 tries (~2 min); after that Add downloads everything.
    /// A newly staged magnet is asked about at once, even while the request for
    /// a cancelled one is still running.
    fn resolve_staged_magnet(&mut self) {
        let wanted = match lock_files(&self.shared).as_mut() {
            Some(state) if state.fetching => match &mut state.kind {
                FileDialogKind::NewMagnet {
                    link,
                    tries,
                    generation,
                    ..
                } if *generation != self.dialog.asked
                    || (!self.dialog.inflight && self.tick >= self.dialog.next_tick) =>
                {
                    *tries += 1;
                    Some((link.clone(), *generation))
                }
                _ => None,
            },
            _ => None,
        };
        let Some((link, generation)) = wanted else {
            return;
        };
        self.dialog = DialogTry {
            asked: generation,
            inflight: true,
            next_tick: self.tick + MAGNET_RETRY_SECS,
        };
        let backend = self.shared.backend.clone();
        let tx = self.event_tx.clone();
        std::thread::spawn(move || {
            let result = backend.resolve_files(&link).map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::DialogResolved { generation, result });
        });
    }

    /// Fetch the metadata of queued magnet jobs without a handle off the engine
    /// lock, so admission can attach from the cached torrent bytes instead of
    /// waiting on the network.
    fn resolve_queued_magnets(&mut self, vpn_open: bool) {
        let queued = if vpn_open {
            lock_engine(&self.shared).queued_sources()
        } else {
            Vec::new()
        };
        let queued_ids: HashSet<&str> = queued.iter().map(|(id, _)| id.as_str()).collect();
        self.job_tries
            .retain(|id, _| queued_ids.contains(id.as_str()));
        for (id, bytes) in queued {
            let entry = self.job_tries.entry(id.clone()).or_default();
            if entry.inflight || self.tick < entry.next_tick {
                continue;
            }
            let Ok(Source::Magnet { link }) = pixeltorrent::peersession::decode_source(&bytes)
            else {
                // Torrent bytes need no prefetch; admission attaches directly.
                continue;
            };
            entry.inflight = true;
            let backend = self.shared.backend.clone();
            let tx = self.event_tx.clone();
            std::thread::spawn(move || {
                let result = backend
                    .resolve_files(&link)
                    .map(|_| ())
                    .map_err(|e| e.to_string());
                let _ = tx.send(WorkerEvent::JobResolved { id, result });
            });
        }
    }
}

/// Push fresh cached entries and rule matches to the Feeds tab.
fn show_poll_result(window: &slint::Weak<Main>, shared: &Arc<Shared>) {
    let weak = window.clone();
    let shared = shared.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if shared.is_locked() {
            return;
        }
        let Some(w) = weak.upgrade() else { return };
        {
            let engine = lock_engine(&shared);
            let store = lock_store(&shared);
            refresh(&w, &shared, &engine, &store);
        }
        w.global::<Cal>().invoke_refresh();
        // The poll may have changed the selected show's missing count
        // (downloads, failures).
        let selected = w.get_dl_selected_id();
        let Some(series_id) = selected.strip_prefix(DL_SERIES_PREFIX) else {
            return;
        };
        spawn_missing_count(weak.clone(), shared.clone(), series_id.to_owned());
        // An open dialog for that show refreshes too.
        if w.get_episode_history_open() && w.get_episode_history_series_id().as_str() == series_id {
            spawn_episode_dialog(weak.clone(), shared.clone(), series_id.to_owned(), false);
        }
    });
}

impl ScheduleState {
    fn apply(&mut self, shared: &Arc<Shared>, auto: &Automation, tick: u64) {
        if !auto.schedule_enabled && !self.on {
            return;
        }
        let settings = lock_store(shared).load_settings();
        let Ok(settings) = settings else { return };
        if !auto.schedule_enabled {
            // Turning the schedule off re-applied the base caps.
            *self = Self::default();
            return;
        }
        let (weekday, minute) = automation::local_time_now();
        let caps = automation::effective_caps_at(&settings, auto, weekday, minute);
        // Re-assert now and then: a manual speed change in between would
        // otherwise stick.
        if self.applied != Some(caps) || tick.is_multiple_of(10) {
            shared.backend.apply_caps(caps.0, caps.1);
            self.applied = Some(caps);
        }
        self.on = true;
    }
}

/// Fetch the tracker list when it is due: read the address under the store
/// lock, fetch with no lock, then save under the store lock.
fn refresh_trackers(shared: &Arc<Shared>, problems: &mut Vec<String>) {
    if !shared.http.is_open() {
        return;
    }
    let now = rss::now_unix();
    let stale = trackers::stale_url(&lock_store(shared), now);
    let url = match stale {
        Ok(Some(url)) => url,
        Ok(None) => return,
        Err(e) => {
            problems.push(format!("trackers: {e}"));
            return;
        }
    };
    let fetched = shared.http.fetch_bytes(&url);
    let store = lock_store(shared);
    let saved = fetched.and_then(|raw| {
        let count = trackers::apply_fetch_if_url(&store, &url, &raw, now)?;
        Ok(count.map(|count| (count, raw)))
    });
    match saved {
        Ok(Some((count, raw))) => {
            shared
                .backend
                .set_trackers(trackers::parse_tracker_list(&raw));
            problems.push(format!("trackers: refreshed {count}"));
        }
        // The address was changed during the fetch.
        Ok(None) => {}
        Err(e) => match trackers::record_failure_if_url(&store, &url, now) {
            Ok(Some(_)) => problems.push(format!("trackers: {e}")),
            Ok(None) => {}
            Err(save) => problems.push(format!("trackers: save: {save}")),
        },
    }
}

/// Tag torrents that newly meet a tag rule (names and sizes arrive late).
fn apply_tag_rules(shared: &Arc<Shared>) {
    if lock_tags(shared).rules.is_empty() {
        return;
    }
    let jobs = lock_engine(shared).jobs();
    let store = lock_store(shared);
    match commands::apply_tag_rules(&store, &jobs) {
        Ok(Some(tags)) => *lock_tags(shared) = tags,
        Ok(None) => {}
        Err(e) => log::warn!("tag rules: {}", e.message),
    }
}

fn snapshot(shared: &Arc<Shared>) -> Snapshot {
    // Read from disk before the engine is locked.
    let mode = lock_store(shared)
        .load_settings()
        .map(|s| reduced_label(&s))
        .unwrap_or_default();
    let engine = lock_engine(shared);
    let all_jobs = engine.jobs();
    let list = (!shared.list_hidden.load(Ordering::SeqCst)).then(|| {
        let view = view_snapshot(shared);
        let tags = lock_tags(shared).clone();
        let now = rss::now_unix();
        let filtered =
            commands::view_jobs(&all_jobs, &view.filter, &tags, &view.tag, &view.prefs, now);
        // Details for the selected id only: peer snapshots stay bounded.
        let selected = lock_selected(shared).detail.clone();
        ListView {
            rows: job_rows(&filtered, &tags, &[]),
            presets: preset_rows(&all_jobs, &tags, &view.prefs, now),
            detail: selected.and_then(|id| Some((detail_view(&engine, &tags, &id)?, id))),
            jobs: filtered,
        }
    });
    Snapshot {
        list,
        speeds: commands::total_speeds(&all_jobs),
        summary: summary_text(&all_jobs, &mode),
        counts: commands::status_counts(&all_jobs),
        tray_tip: commands::tray_tooltip(&all_jobs),
        all_paused: commands::all_jobs_paused(&all_jobs),
        taskbar: pixeltorrent::taskbar::progress(&all_jobs),
    }
}

/// Draw one round's results. Runs on the UI thread.
fn show_update(w: &Main, shared: &Arc<Shared>, update: Update) {
    let Update {
        snapshot,
        stats,
        files_ready,
        answers,
        refreshed,
        mut poll_errors,
        mut problems,
    } = update;
    // Recorded even while locked, so the graph has no hole.
    shared.speed.lock().unwrap_or_else(|e| e.into_inner()).push(
        rss::now_unix(),
        snapshot.speeds.0,
        snapshot.speeds.1,
    );
    let hidden = shared.is_locked() || !on_screen(w);
    shared.list_hidden.store(hidden, Ordering::SeqCst);
    if hidden {
        let mut held = lock_held(shared);
        for text in problems.drain(..).chain(poll_errors.drain(..)) {
            held.hold(text);
        }
    }
    if shared.is_locked() {
        lock_tray();
        #[cfg(windows)]
        wiring::system::show_taskbar(w, pixeltorrent::taskbar::Progress::Hidden);
        return;
    }
    let (headline, lines) = stats;
    w.set_stats_headline(stat_rows(headline));
    w.set_stats_rows(stat_rows(lines));
    show_snapshot(w, shared, snapshot);
    if w.get_graph_open() {
        wiring::palette_tools::show_graph(w, shared);
    }
    if files_ready {
        show_staged_files(shared);
        clear_fetch_status(w);
    }
    let line =
        lock_refresh(shared).after_poll(&w.get_status(), answers, refreshed, poll_errors, problems);
    if let Some(line) = line {
        w.set_status(line.into());
    }
    show_held(w, shared);
}

fn show_snapshot(w: &Main, shared: &Arc<Shared>, snapshot: Snapshot) {
    w.set_summary_text(snapshot.summary.into());
    update_tray_status(&snapshot.tray_tip, snapshot.all_paused);
    #[cfg(windows)]
    wiring::system::show_taskbar(w, snapshot.taskbar);
    let counts = snapshot.counts;
    w.set_count_all(counts.all as i32);
    w.set_count_downloading(counts.downloading as i32);
    w.set_count_paused(counts.paused as i32);
    w.set_count_seeding(counts.seeding as i32);
    w.set_count_finished(counts.finished as i32);
    w.set_count_attention(counts.attention as i32);
    match snapshot.list {
        Some(list) => show_list(w, shared, list),
        // Just restored: these rows are old, so make them now.
        None if on_screen(w) => {
            let engine = lock_engine(shared);
            let store = lock_store(shared);
            refresh(w, shared, &engine, &store);
        }
        None => {}
    }
}

fn show_list(w: &Main, shared: &Arc<Shared>, list: ListView) {
    let mut rows = list.rows;
    // The user may have clicked since the rows were made.
    let shown: Vec<String> = rows.iter().map(|r| r.id.to_string()).collect();
    let selection = prune_selection(shared, &shown);
    let chosen: HashSet<&str> = selection.ids.iter().map(String::as_str).collect();
    for (row, id) in rows.iter_mut().zip(&shown) {
        row.selected = chosen.contains(id.as_str());
    }
    let jobs = list.jobs.iter();
    let selected: Vec<&Job> = jobs.filter(|j| chosen.contains(j.id.as_str())).collect();
    let selected_paused = commands::all_user_paused(selected.iter().map(|j| Some(*j)));
    w.set_selected_size(commands::selection_size(selected.into_iter()).into());
    show_jobs(w, rows);
    set_preset_rows(w, list.presets);
    w.set_selected_count(selection.ids.len() as i32);
    w.set_selected_paused(selected_paused);
    if let Some((view, id)) = list
        .detail
        .filter(|(_, id)| selection.detail.as_ref() == Some(id))
    {
        show_details(w, &id, view);
    }
    sync_details(w, shared, &selection);
}

/// Put the staged file list into the window it belongs to, if that is open.
fn show_staged_files(shared: &Arc<Shared>) {
    let add = lock_add_window(shared).clone().and_then(|w| w.upgrade());
    let files = lock_files_window(shared).clone().and_then(|w| w.upgrade());
    let staged = lock_files(shared);
    let Some(state) = staged.as_ref() else {
        return;
    };
    match state.kind {
        FileDialogKind::NewFile { .. } | FileDialogKind::NewMagnet { .. } => {
            if let Some(add) = add {
                push_files_to_add(&add, state);
            }
        }
        FileDialogKind::Edit { .. } => {
            if let Some(files) = files {
                push_files_to_ui(&files, state);
            }
        }
    }
}
